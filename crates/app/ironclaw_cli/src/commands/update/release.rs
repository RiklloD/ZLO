//! Prebuilt binary updates (`[update] method = "release"`): fetches
//! `manifest.json` from a GitHub Release, downloads the tarball matching this
//! host's `(InstallKind, OS, arch)`, verifies its SHA-256 digest, and unpacks
//! it into the same staging folder that `job::install_staged` already knows
//! how to swap in.

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::Context as _;
use chrono::{DateTime, Utc};
use ironclaw_config::ReleaseUpdateSettings;

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use super::git::is_full_hash;
use super::job::{InstallKind, LINUX_BACKEND, LINUX_WINDOW, STAGED_BINARY, STAGED_WINDOW};

const MANIFEST_TIMEOUT: Duration = Duration::from_secs(20);
const ARTIFACT_TIMEOUT: Duration = Duration::from_secs(300);
const MAX_MANIFEST_BYTES: usize = 512 * 1024;
/// Bound the text produced by the two archive-listing passes. Release
/// archives contain a small tree of binaries and assets, not an unbounded
/// directory listing.
const MAX_TAR_LISTING_BYTES: usize = 32 * 1024 * 1024;
const USER_AGENT: &str = concat!("zlo-updater/", env!("CARGO_PKG_VERSION"));

/// Hosts an artifact URL in `manifest.json` may point to in production.
const ALLOWED_RELEASE_HOSTS: &[&str] = &[
    "github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
];

/// `manifest.json` published alongside the prebuilt tarballs in a GitHub Release.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ReleaseManifest {
    /// Full git commit hash (40 or 64 lowercase hex chars) this release was built from.
    pub commit: String,
    #[serde(default)]
    pub version: String,
    pub published_at: DateTime<Utc>,
    /// Recent commit subjects (newest first).
    #[serde(default)]
    pub subjects: Vec<String>,
    /// Map from target key (e.g. `"macos-arm64-app"`) to downloadable tarball metadata.
    pub artifacts: BTreeMap<String, ReleaseArtifact>,
}

/// One downloadable tarball entry in [`ReleaseManifest::artifacts`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ReleaseArtifact {
    pub url: String,
    /// Lowercase 64-char SHA-256 hex digest of the tarball.
    pub sha256: String,
}

/// Artifact key for `(install_kind, os, arch)`.
pub(crate) fn artifact_key_for(
    install: &InstallKind,
    os: &str,
    arch: &str,
) -> Option<&'static str> {
    match (install, os, arch) {
        (InstallKind::Zlo { .. }, "macos", "aarch64") => Some("macos-arm64-app"),
        (InstallKind::LinuxApp { .. }, "linux", "x86_64") => Some("linux-x86_64-desktop"),
        (InstallKind::LinuxApp { .. }, "linux", "aarch64") => Some("linux-arm64-desktop"),
        (InstallKind::LinuxApp { .. }, "windows", "x86_64") => Some("windows-x86_64-desktop"),
        (InstallKind::Binary { .. }, "windows", "x86_64") => Some("windows-x86_64-backend"),
        (InstallKind::Binary { .. }, "linux", "x86_64") => Some("linux-x86_64-backend"),
        (InstallKind::Binary { .. }, "linux", "aarch64") => Some("linux-arm64-backend"),
        (InstallKind::Binary { .. }, "macos", "aarch64") => Some("macos-arm64-backend"),
        _ => None,
    }
}

/// Artifact key for this host's running installation.
pub(crate) fn current_artifact_key(install: &InstallKind) -> anyhow::Result<&'static str> {
    artifact_key_for(install, std::env::consts::OS, std::env::consts::ARCH).ok_or_else(|| {
        anyhow::anyhow!(
            "No prebuilt release artifact is defined for this platform ({}/{}).",
            std::env::consts::OS,
            std::env::consts::ARCH
        )
    })
}

/// GitHub Release download URL for `manifest.json`.
pub(crate) fn manifest_url(settings: &ReleaseUpdateSettings) -> String {
    format!(
        "https://github.com/{}/releases/download/{}/manifest.json",
        settings.repo, settings.tag
    )
}

fn is_valid_sha256_hex(raw: &str) -> bool {
    raw.len() == 64
        && raw
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn parse_artifact_url(raw: &str) -> anyhow::Result<reqwest::Url> {
    let url = reqwest::Url::parse(raw)
        .with_context(|| format!("invalid artifact URL in release manifest: {raw}"))?;
    if !url.username().is_empty() || url.password().is_some() {
        anyhow::bail!("artifact URL must not contain userinfo");
    }
    if url.host_str().is_none() {
        anyhow::bail!("artifact URL has no host: {raw}");
    }
    Ok(url)
}

fn validate_https_artifact_url(url: reqwest::Url, raw: &str) -> anyhow::Result<reqwest::Url> {
    let host = url
        .host_str()
        .ok_or_else(|| anyhow::anyhow!("artifact URL has no host: {raw}"))?;
    if url.scheme() != "https" {
        anyhow::bail!("refusing non-HTTPS release artifact URL: {raw}");
    }
    if !ALLOWED_RELEASE_HOSTS.contains(&host) {
        anyhow::bail!("refusing release artifact from untrusted host {host}");
    }
    Ok(url)
}

fn validate_artifact_url(raw: &str) -> anyhow::Result<reqwest::Url> {
    validate_https_artifact_url(parse_artifact_url(raw)?, raw)
}

/// Loopback HTTP is useful only for the hermetic download tests. Keeping this
/// alternative behind `cfg(test)` means a production build has no URL policy
/// that can authorize an HTTP artifact.
#[cfg(test)]
fn validate_artifact_url_for_test(raw: &str) -> anyhow::Result<reqwest::Url> {
    let url = parse_artifact_url(raw)?;
    if url.scheme() == "http"
        && url
            .host_str()
            .is_some_and(|host| matches!(host, "127.0.0.1" | "localhost" | "::1"))
    {
        return Ok(url);
    }
    validate_https_artifact_url(url, raw)
}

fn build_client(timeout: Duration) -> anyhow::Result<reqwest::Client> {
    reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            let url = attempt.url();
            if attempt.previous().len() >= 5
                || url.scheme() != "https"
                || !url
                    .host_str()
                    .is_some_and(|host| ALLOWED_RELEASE_HOSTS.contains(&host))
            {
                return attempt.error("untrusted release redirect");
            }
            attempt.follow()
        }))
        .timeout(timeout)
        .build()
        .context("build HTTP client for release updater")
}

fn run_async<F, T>(fut: F) -> anyhow::Result<T>
where
    F: std::future::Future<Output = anyhow::Result<T>>,
{
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("start release updater runtime")?;
    rt.block_on(fut)
}

/// Fetch and validate `manifest.json` from the configured GitHub Release.
pub(crate) fn fetch_manifest(
    settings: &ReleaseUpdateSettings,
    timeout: Option<Duration>,
) -> anyhow::Result<ReleaseManifest> {
    let url = manifest_url(settings);
    let manifest: ReleaseManifest = metadata(&url, timeout.unwrap_or(MANIFEST_TIMEOUT))?;
    anyhow::ensure!(is_full_hash(&manifest.commit), "Invalid release commit");
    // GitHub hosts unrelated repositories too. Bind each initial download
    // to this channel before following the release asset redirect.
    let prefix = format!(
        "https://github.com/{}/releases/download/{}/",
        settings.repo, settings.tag
    );
    for (key, asset) in &manifest.artifacts {
        anyhow::ensure!(
            is_valid_sha256_hex(&asset.sha256),
            "Invalid release checksum"
        );
        let suffix = asset
            .url
            .strip_prefix(&prefix)
            .context("Artifact outside the configured release")?;
        anyhow::ensure!(
            key.bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
                && (suffix == format!("zlo-{key}-{}.tar.gz", asset.sha256)
                    || suffix == format!("zlo-{key}.tar.gz")),
            "Release artifact name does not match its target"
        );
    }
    Ok(manifest)
}

/// Only transport outages and missing assets are eligible for fallback.
/// Parsing, redirect, layout and integrity errors must stop the update.
pub(super) fn unavailable(error: &anyhow::Error) -> bool {
    error.downcast_ref::<reqwest::Error>().is_some_and(|e| {
        e.is_timeout()
            || e.is_connect()
            || e.is_body()
            || e.status()
                .is_some_and(|s| s.is_server_error() || matches!(s.as_u16(), 404 | 410 | 429))
    })
}

pub(super) fn metadata<T: serde::de::DeserializeOwned>(
    url: &str,
    timeout: Duration,
) -> anyhow::Result<T> {
    let client = build_client(timeout)?;
    run_async(async move {
        let mut resp = client
            .get(url)
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(reqwest::Error::without_url)?;
        let mut body = Vec::new();
        while let Some(chunk) = resp.chunk().await? {
            anyhow::ensure!(
                body.len().saturating_add(chunk.len()) <= MAX_MANIFEST_BYTES,
                "Release metadata exceeds the size limit"
            );
            body.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&body).context("Invalid release metadata")
    })
}

/// Download and verify a prebuilt release tarball into a fresh staging
/// folder and record it in `staged.json`.
pub(crate) fn stage_release(
    paths: &super::records::UpdatePaths,
    settings: &ironclaw_config::UpdateSettings,
    install: &InstallKind,
    running_commit: Option<&str>,
    manifest: &ReleaseManifest,
    log: &std::fs::File,
) -> anyhow::Result<()> {
    super::records::clear_staged(paths)?;
    let staging = paths.staged_dir();
    std::fs::create_dir_all(&staging).with_context(|| format!("create {}", staging.display()))?;
    download_and_stage(manifest, install, &staging, log)?;
    super::records::write_staged(
        paths,
        &super::records::StagedRecord {
            origin: Some(super::records::origin(settings)),
            commit: manifest.commit.clone(),
            staged_at: Utc::now(),
            base: running_commit.map(str::to_string),
            installed: false,
        },
    )
}

/// Download the platform's tarball from `manifest`, verify its SHA-256, and
/// unpack it into `staging` (leaving the exact layout `job::install_staged`
/// expects).
pub(crate) fn download_and_stage(
    manifest: &ReleaseManifest,
    install: &InstallKind,
    staging: &Path,
    log: &std::fs::File,
) -> anyhow::Result<()> {
    download_and_stage_inner(manifest, install, staging, log)
}

#[cfg(not(test))]
fn download_and_stage_inner(
    manifest: &ReleaseManifest,
    install: &InstallKind,
    staging: &Path,
    log: &std::fs::File,
) -> anyhow::Result<()> {
    download_and_stage_with_validator(manifest, install, staging, log, validate_artifact_url)
}

/// The test build may serve artifacts over loopback HTTP. Production builds
/// compile only the strict validator above.
#[cfg(test)]
fn download_and_stage_inner(
    manifest: &ReleaseManifest,
    install: &InstallKind,
    staging: &Path,
    log: &std::fs::File,
) -> anyhow::Result<()> {
    download_and_stage_with_validator(
        manifest,
        install,
        staging,
        log,
        validate_artifact_url_for_test,
    )
}

fn download_and_stage_with_validator(
    manifest: &ReleaseManifest,
    install: &InstallKind,
    staging: &Path,
    log: &std::fs::File,
    validate_url: fn(&str) -> anyhow::Result<reqwest::Url>,
) -> anyhow::Result<()> {
    let key = current_artifact_key(install)?;
    let artifact = manifest.artifacts.get(key).ok_or_else(|| {
        anyhow::anyhow!(
            "Release {} has no artifact for {key}.",
            super::job::short(&manifest.commit)
        )
    })?;
    if !is_valid_sha256_hex(&artifact.sha256) {
        anyhow::bail!("Release artifact {key} has an invalid SHA-256 checksum in manifest.json");
    }
    let url = validate_url(&artifact.url)?;
    let archive_path = staging.join("release.tar.gz");
    let client = build_client(ARTIFACT_TIMEOUT)?;
    let expected_sha = artifact.sha256.clone();
    let archive_for_dl = archive_path.clone();

    let actual_sha = run_async(async move {
        let mut resp = client
            .get(url.clone())
            .send()
            .await
            .with_context(|| format!("download release artifact {url}"))?;
        resp.error_for_status_ref()
            .map_err(reqwest::Error::without_url)?;
        let mut remaining = 1024 * 1024 * 1024usize;
        let mut file = std::fs::File::create(&archive_for_dl)
            .with_context(|| format!("create {}", archive_for_dl.display()))?;
        let mut hasher = Sha256::new();
        while let Some(chunk) = resp
            .chunk()
            .await
            .with_context(|| format!("read artifact stream from {url}"))?
        {
            remaining = remaining
                .checked_sub(chunk.len())
                .context("Release archive exceeds 1 GiB")?;
            hasher.update(&chunk);
            file.write_all(&chunk)
                .with_context(|| format!("write {}", archive_for_dl.display()))?;
        }
        file.flush()
            .with_context(|| format!("flush {}", archive_for_dl.display()))?;
        Ok(hex::encode(hasher.finalize()))
    })?;

    if actual_sha != expected_sha {
        if let Err(error) = std::fs::remove_file(&archive_path) {
            tracing::debug!(%error, "update: could not remove mismatched release archive");
        }
        anyhow::bail!("SHA-256 mismatch for {key}: expected {expected_sha}, got {actual_sha}");
    }

    let tar_bin = tar_program();
    if let Err(error) = validate_tar_archive(&tar_bin, &archive_path) {
        if let Err(cleanup_error) = std::fs::remove_file(&archive_path) {
            tracing::debug!(%cleanup_error, "update: could not remove rejected release archive");
        }
        return Err(error);
    }
    let mut cmd = Command::new(&tar_bin);
    cmd.arg("-xzf")
        .arg(&archive_path)
        .arg("-C")
        .arg(staging)
        .env("LC_ALL", "C")
        .env_remove("TAR_OPTIONS")
        .env_remove("GZIP")
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log.try_clone()?);
    if cfg!(target_os = "linux") {
        cmd.arg("--no-same-owner");
    }
    let status = cmd
        .status()
        .with_context(|| format!("extract {}", archive_path.display()))?;
    if let Err(error) = std::fs::remove_file(&archive_path) {
        tracing::debug!(%error, "update: could not remove extracted release archive");
    }
    if !status.success() {
        anyhow::bail!("tar exited with {status} while extracting {key}");
    }

    verify_staged_layout(install, staging)
}

/// The system's own `tar`. On Windows a `tar` on PATH is often Git's, which
/// takes `C:` for the name of another computer.
fn tar_program() -> PathBuf {
    let system = if cfg!(windows) {
        PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into()))
            .join(r"System32\tar.exe")
    } else {
        PathBuf::from("/usr/bin/tar")
    };
    if system.is_file() {
        system
    } else {
        "tar".into()
    }
}

/// Read one of tar's listing formats without allowing environment-supplied
/// tar options to change what the command does. Both GNU tar and BSD tar
/// support these two listing options; their verbose path columns differ, so
/// paths come from the non-verbose listing and only the type byte is taken
/// from the verbose listing.
fn tar_listing(tar_bin: &Path, archive_path: &Path, verbose: bool) -> anyhow::Result<String> {
    let option = if verbose { "-tvzf" } else { "-tzf" };
    let output = Command::new(tar_bin)
        .arg(option)
        .arg(archive_path)
        .env("LC_ALL", "C")
        .env_remove("TAR_OPTIONS")
        .env_remove("GZIP")
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("list release archive {}", archive_path.display()))?;
    anyhow::ensure!(
        output.status.success(),
        "tar {option} failed for {}: {}",
        archive_path.display(),
        String::from_utf8_lossy(&output.stderr).trim()
    );
    anyhow::ensure!(
        output.stdout.len() <= MAX_TAR_LISTING_BYTES,
        "release archive listing exceeds {MAX_TAR_LISTING_BYTES} bytes"
    );
    String::from_utf8(output.stdout).context("release archive listing is not UTF-8")
}

fn validate_archive_entry_name(name: &str) -> anyhow::Result<()> {
    anyhow::ensure!(
        !name.is_empty(),
        "release archive contains an empty entry name"
    );
    anyhow::ensure!(
        !name.chars().any(|c| c.is_control()),
        "release archive entry name contains control characters: {name:?}"
    );
    anyhow::ensure!(
        !name.contains('\\'),
        "release archive entry name contains a backslash: {name:?}"
    );
    let bytes = name.as_bytes();
    let has_drive_prefix = bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
    anyhow::ensure!(
        !has_drive_prefix,
        "release archive entry has a drive-qualified path: {name:?}"
    );
    let path = Path::new(name);
    anyhow::ensure!(
        !path.is_absolute() && !path.has_root(),
        "release archive entry is an absolute path: {name:?}"
    );
    anyhow::ensure!(
        !path.components().any(|component| matches!(
            component,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        )),
        "release archive entry escapes the staging directory: {name:?}"
    );
    Ok(())
}

/// Split tar stdout into entries. On Unix, split strictly on LF so a trailing
/// CR in a malicious entry name stays visible; on Windows, MSVC `tar.exe`
/// emits CRLF line endings (and NTFS forbids CR in filenames), so strip a
/// single trailing `\r` per line.
fn split_tar_listing(listing: &str) -> Vec<&str> {
    listing
        .split_terminator('\n')
        .map(|line| {
            if cfg!(windows) {
                line.strip_suffix('\r').unwrap_or(line)
            } else {
                line
            }
        })
        .collect()
}

/// Inspect the archive before tar is allowed to create anything. Release
/// inputs are built from regular files and directories only; rejecting every
/// link and special node avoids having to trust either GNU or BSD tar's
/// symlink-target rendering. The non-verbose listing supplies complete entry
/// names (including spaces), while the verbose listing supplies entry types.
fn validate_tar_archive(tar_bin: &Path, archive_path: &Path) -> anyhow::Result<()> {
    let verbose = tar_listing(tar_bin, archive_path, true)?;
    let listing = tar_listing(tar_bin, archive_path, false)?;
    let verbose_entries = split_tar_listing(&verbose);
    let entries = split_tar_listing(&listing);
    anyhow::ensure!(!entries.is_empty(), "release archive contains no entries");
    anyhow::ensure!(
        verbose_entries.len() == entries.len(),
        "tar listings disagree about the release archive entries"
    );
    for (name, verbose_entry) in entries.into_iter().zip(verbose_entries) {
        validate_archive_entry_name(name)?;
        let Some(kind) = verbose_entry.chars().next() else {
            anyhow::bail!("tar returned an empty verbose entry for {name:?}");
        };
        anyhow::ensure!(
            matches!(kind, '-' | 'd'),
            "release archive entry {name:?} has disallowed type {kind:?}"
        );
        anyhow::ensure!(
            !verbose_entry.contains(" -> ") && !verbose_entry.contains(" link to "),
            "release archive entry {name:?} is a link"
        );
        anyhow::ensure!(
            !verbose_entry.chars().any(|c| c.is_control()),
            "tar verbose listing contains control characters for {name:?}"
        );
    }
    Ok(())
}

/// Check a staged path without following links. Every parent must be a real
/// directory and the final component must be a real regular file; `Path::is_file`
/// alone would follow a symlink and accept one pointing outside staging.
fn require_staged_file(staging: &Path, relative: &str) -> anyhow::Result<()> {
    let mut current = staging.to_path_buf();
    let relative_path = Path::new(relative);
    let mut components = relative_path.components().peekable();
    anyhow::ensure!(components.peek().is_some(), "release staging path is empty");
    while let Some(component) = components.next() {
        let Component::Normal(part) = component else {
            anyhow::bail!("invalid staged path {}", relative_path.display());
        };
        current.push(part);
        let metadata = std::fs::symlink_metadata(&current)
            .with_context(|| format!("inspect staged path {relative}"))?;
        if components.peek().is_some() {
            anyhow::ensure!(
                metadata.is_dir(),
                "staged path parent is not a real directory: {relative}"
            );
        } else {
            anyhow::ensure!(
                metadata.file_type().is_file(),
                "staged path is not a regular file: {relative}"
            );
        }
    }
    Ok(())
}

fn verify_staged_layout(install: &InstallKind, staging: &Path) -> anyhow::Result<()> {
    let staging_metadata =
        std::fs::symlink_metadata(staging).context("inspect release staging directory")?;
    anyhow::ensure!(
        staging_metadata.is_dir(),
        "staging path is not a real directory"
    );
    let window_rel = format!("{STAGED_WINDOW}/{LINUX_WINDOW}");
    let desktop_message = format!(
        "Downloaded desktop release did not contain {LINUX_BACKEND} and {STAGED_WINDOW}/{LINUX_WINDOW}"
    );
    let binary_message = format!("Downloaded backend release did not contain {STAGED_BINARY}");
    let (files, message): (Vec<&str>, &str) = match install {
        InstallKind::Zlo { .. } => (
            vec![
                "ZLO.app/Contents/MacOS/zlo",
                "ZLO.app/Contents/MacOS/zlo-backend",
                "ZLO.app/Contents/Info.plist",
            ],
            "Downloaded macOS release is missing its window, backend or Info.plist",
        ),
        InstallKind::LinuxApp { .. } => (vec![LINUX_BACKEND, &window_rel], &desktop_message),
        InstallKind::Binary { .. } => (vec![STAGED_BINARY], &binary_message),
    };
    for file in files {
        require_staged_file(staging, file).with_context(|| message.to_string())?;
    }
    Ok(())
}

// Outside `src/`: the CLI's sources may not bind listeners, not even in tests
// (`reborn_product_api_crates_do_not_bind_http_ingress`).
#[cfg(test)]
#[path = "../../../tests/support/release_server.rs"]
mod release_server;

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn make_tar_gz(src_dir: &Path, entry: &str, out_path: &Path) -> String {
        let status = Command::new(tar_program())
            .args(["-czf"])
            .arg(out_path)
            .arg("-C")
            .arg(src_dir)
            .arg(entry)
            .status()
            .expect("tar");
        assert!(status.success(), "tar failed");
        let bytes = std::fs::read(out_path).expect("read tar");
        hex::encode(Sha256::digest(&bytes))
    }

    struct TestTarEntry<'a> {
        name: &'a str,
        kind: u8,
        link: &'a str,
        data: &'a [u8],
    }

    fn write_tar_bytes(field: &mut [u8], bytes: &[u8]) {
        assert!(bytes.len() <= field.len(), "tar string field overflow");
        field.fill(0);
        field[..bytes.len()].copy_from_slice(bytes);
    }

    fn write_tar_octal(field: &mut [u8], value: u64) {
        let text = format!("{:0width$o}", value, width = field.len() - 1);
        assert!(text.len() < field.len(), "tar numeric field overflow");
        field.fill(0);
        field[..text.len()].copy_from_slice(text.as_bytes());
    }

    /// Build a small ustar archive directly. This keeps malicious-name tests
    /// independent of the host tar's creation-time path sanitization.
    fn test_tar_header(entry: &TestTarEntry<'_>) -> [u8; 512] {
        let mut header = [0u8; 512];
        write_tar_bytes(&mut header[0..100], entry.name.as_bytes());
        write_tar_octal(&mut header[100..108], 0o755);
        write_tar_octal(&mut header[108..116], 0);
        write_tar_octal(&mut header[116..124], 0);
        write_tar_octal(&mut header[124..136], entry.data.len() as u64);
        write_tar_octal(&mut header[136..148], 0);
        header[148..156].fill(b' ');
        header[156] = entry.kind;
        write_tar_bytes(&mut header[157..257], entry.link.as_bytes());
        header[257..263].copy_from_slice(b"ustar\0");
        header[263..265].copy_from_slice(b"00");
        write_tar_bytes(&mut header[265..297], b"root");
        write_tar_bytes(&mut header[297..329], b"root");
        write_tar_octal(&mut header[329..337], 0);
        write_tar_octal(&mut header[337..345], 0);
        let checksum: u64 = header.iter().map(|byte| u64::from(*byte)).sum();
        let checksum_text = format!("{checksum:06o}");
        assert!(checksum_text.len() <= 6, "tar checksum overflow");
        header[148..154].copy_from_slice(checksum_text.as_bytes());
        header[154] = 0;
        header[155] = b' ';
        header
    }

    /// Minimal RFC 1952 gzip wrapper using uncompressed DEFLATE stored blocks.
    /// Keeps test archive generation independent of an external `gzip` binary
    /// (not on default Windows PATH).
    fn gzip_stored(data: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(data.len() + 32);
        out.extend_from_slice(&[0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 0xff]);
        let chunks: Vec<&[u8]> = if data.is_empty() {
            vec![&[]]
        } else {
            data.chunks(u16::MAX as usize).collect()
        };
        for (idx, chunk) in chunks.iter().enumerate() {
            let is_last = idx + 1 == chunks.len();
            out.push(u8::from(is_last));
            let len = chunk.len() as u16;
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(&(!len).to_le_bytes());
            out.extend_from_slice(chunk);
        }
        let mut crc: u32 = 0xffff_ffff;
        for &byte in data {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xedb8_8320 & mask);
            }
        }
        out.extend_from_slice(&(!crc).to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out
    }

    fn make_raw_tar_gz(entries: &[TestTarEntry<'_>], out_path: &Path) {
        let mut raw = Vec::new();
        for entry in entries {
            raw.extend_from_slice(&test_tar_header(entry));
            raw.extend_from_slice(entry.data);
            let padding = (512 - entry.data.len() % 512) % 512;
            raw.resize(raw.len() + padding, 0);
        }
        raw.resize(raw.len() + 1024, 0);
        std::fs::write(out_path, gzip_stored(&raw)).expect("write tar.gz");
    }

    #[test]
    fn artifact_keys_cover_supported_targets() {
        let zlo = InstallKind::Zlo {
            app: PathBuf::from("/Applications/ZLO.app"),
        };
        let linux_app = InstallKind::LinuxApp {
            dir: PathBuf::from("/home/u/.local/share/zlo/app"),
        };
        let binary = InstallKind::Binary {
            target: PathBuf::from("/home/u/.zlo/bin/zlo"),
        };
        assert_eq!(
            artifact_key_for(&zlo, "macos", "aarch64"),
            Some("macos-arm64-app")
        );
        assert_eq!(
            artifact_key_for(&linux_app, "linux", "x86_64"),
            Some("linux-x86_64-desktop")
        );
        assert_eq!(
            artifact_key_for(&binary, "linux", "x86_64"),
            Some("linux-x86_64-backend")
        );
        assert_eq!(
            artifact_key_for(&binary, "macos", "aarch64"),
            Some("macos-arm64-backend")
        );
        assert_eq!(artifact_key_for(&zlo, "linux", "x86_64"), None);
    }

    #[test]
    fn untrusted_artifact_hosts_are_rejected() {
        assert!(
            validate_artifact_url(
                "https://github.com/RiklloD/ZLO/releases/download/zlo-latest/a.tar.gz"
            )
            .is_ok()
        );
        assert!(validate_artifact_url("https://evil.example.com/a.tar.gz").is_err());
        assert!(
            validate_artifact_url(
                "http://github.com/RiklloD/ZLO/releases/download/zlo-latest/a.tar.gz"
            )
            .is_err()
        );
        assert!(
            validate_artifact_url(
                "https://user:pass@github.com/RiklloD/ZLO/releases/download/zlo-latest/a.tar.gz"
            )
            .is_err(),
            "embedded credentials must not be accepted"
        );
        assert!(
            validate_artifact_url("http://127.0.0.1/artifact.tar.gz").is_err(),
            "production URL validation never allows loopback HTTP"
        );
    }

    #[test]
    fn tar_archive_rejects_traversal_links_and_special_entries() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let cases = [
            (
                "parent traversal",
                TestTarEntry {
                    name: "../escape",
                    kind: b'0',
                    link: "",
                    data: b"x",
                },
            ),
            (
                "absolute path",
                TestTarEntry {
                    name: "/tmp/escape",
                    kind: b'0',
                    link: "",
                    data: b"x",
                },
            ),
            (
                "drive-qualified path",
                TestTarEntry {
                    name: "C:/escape",
                    kind: b'0',
                    link: "",
                    data: b"x",
                },
            ),
            (
                "backslash",
                TestTarEntry {
                    name: "bad\\name",
                    kind: b'0',
                    link: "",
                    data: b"x",
                },
            ),
            (
                "control character",
                TestTarEntry {
                    name: "bad\nname",
                    kind: b'0',
                    link: "",
                    data: b"x",
                },
            ),
            #[cfg(unix)]
            (
                "trailing carriage return",
                TestTarEntry {
                    name: "bad\r",
                    kind: b'0',
                    link: "",
                    data: b"x",
                },
            ),
            (
                "symlink",
                TestTarEntry {
                    name: "link",
                    kind: b'2',
                    link: "/tmp",
                    data: b"",
                },
            ),
            (
                "hardlink",
                TestTarEntry {
                    name: "hard",
                    kind: b'1',
                    link: "zlo",
                    data: b"",
                },
            ),
            (
                "fifo",
                TestTarEntry {
                    name: "fifo",
                    kind: b'6',
                    link: "",
                    data: b"",
                },
            ),
        ];
        for (label, entry) in cases {
            let archive = tmp
                .path()
                .join(format!("{}.tar.gz", label.replace(' ', "-")));
            make_raw_tar_gz(std::slice::from_ref(&entry), &archive);
            let result = validate_tar_archive(&tar_program(), &archive);
            assert!(result.is_err(), "{label} was accepted: {result:?}");
        }
        assert!(!tmp.path().join("escape").exists());
    }

    #[test]
    fn tar_archive_accepts_regular_files_and_directories() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let archive = tmp.path().join("valid.tar.gz");
        make_raw_tar_gz(
            &[
                TestTarEntry {
                    name: "zlo",
                    kind: b'0',
                    link: "",
                    data: b"binary",
                },
                TestTarEntry {
                    name: "window/",
                    kind: b'5',
                    link: "",
                    data: b"",
                },
                TestTarEntry {
                    name: "window/zlo",
                    kind: b'0',
                    link: "",
                    data: b"binary",
                },
                TestTarEntry {
                    name: "space name",
                    kind: b'0',
                    link: "",
                    data: b"asset",
                },
            ],
            &archive,
        );
        validate_tar_archive(&tar_program(), &archive).expect("valid release archive");
    }

    #[cfg(unix)]
    #[test]
    fn staged_layout_rejects_symlinked_files_and_parents() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let outside_file = tmp.path().join("outside-zlo");
        std::fs::write(&outside_file, b"outside").expect("write outside");
        let staging = tmp.path().join("staging");
        std::fs::create_dir_all(&staging).expect("mkdir staging");
        std::os::unix::fs::symlink(&outside_file, staging.join("zlo")).expect("symlink file");
        let binary = InstallKind::Binary {
            target: tmp.path().join("installed-zlo"),
        };
        assert!(verify_staged_layout(&binary, &staging).is_err());

        let outside_dir = tmp.path().join("outside-window");
        std::fs::create_dir_all(&outside_dir).expect("mkdir outside");
        std::fs::write(outside_dir.join("zlo"), b"outside").expect("write outside window");
        let linux_staging = tmp.path().join("linux-staging");
        std::fs::create_dir_all(&linux_staging).expect("mkdir linux staging");
        std::fs::write(linux_staging.join("zlo-backend"), b"backend").expect("write backend");
        std::os::unix::fs::symlink(&outside_dir, linux_staging.join("window"))
            .expect("symlink parent");
        let linux = InstallKind::LinuxApp {
            dir: tmp.path().join("installed-app"),
        };
        assert!(verify_staged_layout(&linux, &linux_staging).is_err());
    }

    #[test]
    fn download_verifies_sha256_and_extracts_binary() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let src = tmp.path().join("src");
        std::fs::create_dir_all(&src).expect("mkdir");
        std::fs::write(src.join(STAGED_BINARY), b"#!/bin/sh\necho hi\n").expect("write");
        let archive = tmp.path().join("artifact.tar.gz");
        let sha = make_tar_gz(&src, STAGED_BINARY, &archive);
        let archive_bytes = std::fs::read(&archive).expect("read");
        let escape_archive = tmp.path().join("escape.tar.gz");
        make_raw_tar_gz(
            &[TestTarEntry {
                name: "../escape",
                kind: b'0',
                link: "",
                data: b"escape",
            }],
            &escape_archive,
        );
        let escape_bytes = std::fs::read(&escape_archive).expect("read escape tar");
        let escape_sha = hex::encode(Sha256::digest(&escape_bytes));

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("rt");
        let (addr, server_handle) = rt.block_on(super::release_server::serve(vec![
            ("/artifact.tar.gz", archive_bytes),
            ("/escape.tar.gz", escape_bytes),
        ]));

        let install = InstallKind::Binary {
            target: tmp.path().join("installed-zlo"),
        };
        let key = current_artifact_key(&install).expect("key");
        let mut artifacts = BTreeMap::new();
        artifacts.insert(
            key.to_string(),
            ReleaseArtifact {
                url: format!("http://{addr}/artifact.tar.gz"),
                sha256: sha,
            },
        );
        let manifest = ReleaseManifest {
            commit: "a".repeat(40),
            version: "1.2.0".into(),
            published_at: Utc::now(),
            subjects: vec!["Fast updates".into()],
            artifacts,
        };

        let staging = tmp.path().join("staging");
        std::fs::create_dir_all(&staging).expect("mkdir");
        let log = tempfile::tempfile().expect("log");

        // Run download on a separate OS thread so `rt` keeps serving HTTP.
        let manifest_ok = manifest.clone();
        let install_ok = install.clone();
        let staging_ok = staging.clone();
        let log_ok = log.try_clone().expect("clone log");
        let res = rt.block_on(async move {
            tokio::task::spawn_blocking(move || {
                download_and_stage_inner(&manifest_ok, &install_ok, &staging_ok, &log_ok)
            })
            .await
            .expect("join")
        });
        assert!(res.is_ok(), "download should succeed: {res:?}");
        assert!(staging.join(STAGED_BINARY).is_file());

        // The same caller must reject a traversal archive before extraction.
        let mut escape_manifest = manifest.clone();
        if let Some(a) = escape_manifest.artifacts.get_mut(key) {
            a.url = format!("http://{addr}/escape.tar.gz");
            a.sha256 = escape_sha;
        }
        let escape_staging = tmp.path().join("escape-staging");
        std::fs::create_dir_all(&escape_staging).expect("mkdir escape staging");
        let escape_manifest_ok = escape_manifest;
        let install_escape = install.clone();
        let staging_escape = escape_staging.clone();
        let log_escape = log.try_clone().expect("clone escape log");
        let escape_res = rt.block_on(async move {
            tokio::task::spawn_blocking(move || {
                download_and_stage_inner(
                    &escape_manifest_ok,
                    &install_escape,
                    &staging_escape,
                    &log_escape,
                )
            })
            .await
            .expect("join")
        });
        assert!(
            escape_res.is_err(),
            "traversal archive should fail: {escape_res:?}"
        );
        assert!(!escape_staging.join("escape").exists());
        assert!(!tmp.path().join("escape").exists());

        // Corrupted checksum must fail closed.
        let mut bad_manifest = manifest;
        if let Some(a) = bad_manifest.artifacts.get_mut(key) {
            a.sha256 = "0".repeat(64);
        }
        let bad_staging = tmp.path().join("bad-staging");
        std::fs::create_dir_all(&bad_staging).expect("mkdir");
        let bad_staging_c = bad_staging.clone();
        let bad_res = rt.block_on(async move {
            tokio::task::spawn_blocking(move || {
                download_and_stage_inner(&bad_manifest, &install, &bad_staging_c, &log)
            })
            .await
            .expect("join")
        });
        let mismatch = bad_res.expect_err("bad checksum must fail");
        assert!(
            !unavailable(&mismatch),
            "integrity errors cannot start a source build"
        );
        let missing = rt
            .block_on(async move {
                tokio::task::spawn_blocking(move || {
                    metadata::<ReleaseManifest>(&format!("http://{addr}/missing"), MANIFEST_TIMEOUT)
                })
                .await
                .expect("join")
            })
            .expect_err("missing manifest");
        assert!(unavailable(&missing), "a missing release permits recovery");
        assert!(!bad_staging.join(STAGED_BINARY).exists());

        server_handle.abort();
    }
}
