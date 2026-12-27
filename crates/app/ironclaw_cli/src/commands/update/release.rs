//! Prebuilt binary updates (`[update] method = "release"`): fetches
//! `manifest.json` from a GitHub Release, downloads the tarball matching this
//! host's `(InstallKind, OS, arch)`, verifies its SHA-256 digest, and unpacks
//! it into the same staging folder that `job::install_staged` already knows
//! how to swap in.

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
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

fn validate_artifact_url(raw: &str, allow_local_http: bool) -> anyhow::Result<reqwest::Url> {
    let url = reqwest::Url::parse(raw)
        .with_context(|| format!("invalid artifact URL in release manifest: {raw}"))?;
    let host = url
        .host_str()
        .ok_or_else(|| anyhow::anyhow!("artifact URL has no host: {raw}"))?;
    if allow_local_http
        && url.scheme() == "http"
        && matches!(host, "127.0.0.1" | "localhost" | "::1")
    {
        return Ok(url);
    }
    if url.scheme() != "https" {
        anyhow::bail!("refusing non-HTTPS release artifact URL: {raw}");
    }
    if !ALLOWED_RELEASE_HOSTS.contains(&host) {
        anyhow::bail!("refusing release artifact from untrusted host {host}");
    }
    Ok(url)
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
    download_and_stage_inner(manifest, install, staging, log, false)
}

fn download_and_stage_inner(
    manifest: &ReleaseManifest,
    install: &InstallKind,
    staging: &Path,
    log: &std::fs::File,
    allow_local_http: bool,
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
    let url = validate_artifact_url(&artifact.url, allow_local_http)?;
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

    let mut cmd = Command::new(tar_program());
    cmd.arg("-xzf")
        .arg(&archive_path)
        .arg("-C")
        .arg(staging)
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

fn verify_staged_layout(install: &InstallKind, staging: &Path) -> anyhow::Result<()> {
    match install {
        InstallKind::Zlo { .. } => {
            if !staging.join("ZLO.app/Contents/MacOS/zlo").is_file()
                || !staging.join("ZLO.app/Contents/MacOS/zlo-backend").is_file()
                || !staging.join("ZLO.app/Contents/Info.plist").is_file()
            {
                anyhow::bail!(
                    "Downloaded macOS release is missing its window, backend or Info.plist"
                );
            }
        }
        InstallKind::LinuxApp { .. } => {
            let window = staging.join(STAGED_WINDOW).join(LINUX_WINDOW);
            if !staging.join(LINUX_BACKEND).is_file() || !window.is_file() {
                anyhow::bail!(
                    "Downloaded desktop release did not contain {LINUX_BACKEND} and \
                     {STAGED_WINDOW}/{LINUX_WINDOW}"
                );
            }
        }
        InstallKind::Binary { .. } => {
            if !staging.join(STAGED_BINARY).is_file() {
                anyhow::bail!("Downloaded backend release did not contain {STAGED_BINARY}");
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn make_tar_gz(src_dir: &Path, entry: &str, out_path: &Path) -> String {
        let status = Command::new("tar")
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
                "https://github.com/RiklloD/ZLO/releases/download/zlo-latest/a.tar.gz",
                false
            )
            .is_ok()
        );
        assert!(validate_artifact_url("https://evil.example.com/a.tar.gz", false).is_err());
        assert!(
            validate_artifact_url(
                "http://github.com/RiklloD/ZLO/releases/download/zlo-latest/a.tar.gz",
                false
            )
            .is_err()
        );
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

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("rt");
        let (addr, server_handle) = rt.block_on(async {
            let bytes = archive_bytes.clone();
            let app = axum::Router::new().route(
                "/artifact.tar.gz",
                axum::routing::get(move || {
                    let bytes = bytes.clone();
                    async move { bytes }
                }),
            );
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind");
            let addr = listener.local_addr().expect("addr");
            let handle = tokio::spawn(async move {
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "test server is aborted on teardown"
                )]
                let _ = axum::serve(listener, app).await;
            });
            (addr, handle)
        });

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
                download_and_stage_inner(&manifest_ok, &install_ok, &staging_ok, &log_ok, true)
            })
            .await
            .expect("join")
        });
        assert!(res.is_ok(), "download should succeed: {res:?}");
        assert!(staging.join(STAGED_BINARY).is_file());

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
                download_and_stage_inner(&bad_manifest, &install, &bad_staging_c, &log, true)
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
        assert!(!bad_staging.join("zlo").exists());

        server_handle.abort();
    }
}
