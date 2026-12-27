//! Unpacking an engine package's zip into its staging folder (see
//! [`unpack`]). Split from `plugin.rs`, which keeps the install flow.

use super::*;

const MAX_UNPACKED_BYTES: u64 = 1024 * 1024 * 1024;
const MAX_ENTRIES: usize = 20_000;
const MAX_LINK_TARGET_BYTES: u64 = 1024;

/// Unpack the package zip (already checksum-checked) into `dest`: every
/// entry stays inside the folder, no device or pipe, links relative and made
/// after every file (so nothing is written through one), then each link must
/// resolve inside the folder. Size and count are bounded; macOS metadata
/// (`__MACOSX/`) is skipped. The manifest must be at the root.
pub(super) fn unpack(bytes: &[u8], dest: &Path) -> Result<(), &'static str> {
    let bad = |what: &str| {
        tracing::debug!(what, "computer-use release archive refused");
        say::BAD_ARCHIVE
    };
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes))
        .map_err(|error| traced(&error, "zip", bad("not a zip")))?;
    if archive.len() > MAX_ENTRIES {
        return Err(bad("too many entries"));
    }
    let mut links: Vec<(PathBuf, PathBuf)> = Vec::new();
    let mut written: u64 = 0;
    for index in 0..archive.len() {
        let mut entry = archive
            .by_index(index)
            .map_err(|error| traced(&error, "zip", bad("unreadable entry")))?;
        let Some(name) = entry.enclosed_name() else {
            return Err(bad("entry escapes the folder"));
        };
        let Some(Component::Normal(first)) = name.components().next() else {
            return Err(bad("entry has no name"));
        };
        if first == "__MACOSX" {
            continue;
        }
        let target = dest.join(&name);
        if entry.is_symlink() {
            let mut raw = Vec::new();
            (&mut entry)
                .take(MAX_LINK_TARGET_BYTES + 1)
                .read_to_end(&mut raw)
                .map_err(|error| traced(&error, "io", bad("unreadable link")))?;
            let link = PathBuf::from(
                String::from_utf8(raw)
                    .map_err(|error| traced(&error, "utf8", bad("link not text")))?,
            );
            if !link_stays_inside(&name, &link) {
                return Err(bad("link leaves the folder"));
            }
            links.push((name, link));
            continue;
        }
        if !plain_kind(entry.unix_mode()) {
            return Err(bad("special file"));
        }
        if entry.is_dir() {
            std::fs::create_dir_all(&target).map_err(|error| traced(&error, "io", say::STORAGE))?;
            continue;
        }
        written = written.saturating_add(entry.size());
        if written > MAX_UNPACKED_BYTES {
            return Err(bad("too large"));
        }
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(|error| traced(&error, "io", say::STORAGE))?;
        }
        let mut data = Vec::new();
        (&mut entry)
            .take(MAX_UNPACKED_BYTES + 1)
            .read_to_end(&mut data)
            .map_err(|error| traced(&error, "io", bad("unreadable data")))?;
        if data.len() as u64 != entry.size() {
            return Err(bad("size mismatch"));
        }
        let mode = entry.unix_mode().unwrap_or(0o644);
        write_file(&target, &data, mode).map_err(|error| {
            tracing::debug!(%error, "computer-use engine file not written");
            say::STORAGE
        })?;
    }
    for (name, target) in &links {
        let link = dest.join(name);
        if let Some(parent) = link.parent() {
            std::fs::create_dir_all(parent).map_err(|error| traced(&error, "io", say::STORAGE))?;
        }
        make_link(target, &link).map_err(|error| {
            tracing::debug!(%error, "computer-use package link not made");
            bad("link")
        })?;
    }
    // Every link resolves inside the folder (a dangling one fails).
    let root = ironclaw_host_os::file::real_path(dest)
        .map_err(|error| traced(&error, "io", say::STORAGE))?;
    for (name, _) in &links {
        let resolved = ironclaw_host_os::file::real_path(dest.join(name))
            .map_err(|error| traced(&error, "io", bad("dangling link")))?;
        if !resolved.starts_with(&root) {
            return Err(bad("link resolves outside the folder"));
        }
    }
    let manifest = std::fs::symlink_metadata(dest.join(MANIFEST_FILE));
    if !manifest.is_ok_and(|meta| meta.is_file()) {
        return Err(bad("no manifest at the root"));
    }
    Ok(())
}

/// A link at `name` (relative to the package root) pointing at `target`
/// stays inside the package: `target` is relative, and walking it from the
/// link's folder never climbs above the root.
pub(super) fn link_stays_inside(name: &Path, target: &Path) -> bool {
    let mut depth: usize = name.components().count().saturating_sub(1);
    let mut any = false;
    for component in target.components() {
        match component {
            Component::Normal(_) => {
                depth += 1;
                any = true;
            }
            Component::CurDir => {}
            Component::ParentDir => match depth.checked_sub(1) {
                Some(up) => depth = up,
                None => return false,
            },
            Component::RootDir | Component::Prefix(_) => return false,
        }
    }
    any
}

#[cfg(unix)]
fn make_link(target: &Path, link: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

/// Windows packages carry no links.
#[cfg(not(unix))]
fn make_link(_target: &Path, _link: &Path) -> std::io::Result<()> {
    Err(std::io::Error::other("links are not supported here"))
}

/// A zip entry's Unix type is a folder or a regular file (or not recorded):
/// never a device, pipe or socket. Links are handled before this.
pub(super) fn plain_kind(mode: Option<u32>) -> bool {
    const S_IFMT: u32 = 0o170_000;
    matches!(
        mode.map_or(0, |mode| mode & S_IFMT),
        0 | 0o100_000 | 0o040_000
    )
}

#[cfg(unix)]
fn write_file(path: &Path, data: &[u8], mode: u32) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    // Executable bits only, never setuid/setgid/sticky or group/other write.
    let mode = if mode & 0o111 != 0 { 0o755 } else { 0o644 };
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(path)?;
    file.write_all(data)
}

#[cfg(not(unix))]
fn write_file(path: &Path, data: &[u8], _mode: u32) -> std::io::Result<()> {
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    file.write_all(data)
}
