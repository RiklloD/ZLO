//! What each linked computer last showed, kept on this one: a laptop that
//! sleeps while ZLO starts here still has its work in the garden, drawn as
//! any computer's that is away. One small file for each, in the cache.

use std::path::{Path, PathBuf};
use std::time::Duration;

use zlo_client::mission::MissionMap;

/// How often a computer that is there has its map put down.
pub(super) const EVERY: Duration = Duration::from_secs(60);
/// A computer not heard of for longer says nothing about now.
const TOO_OLD: Duration = Duration::from_secs(14 * 24 * 60 * 60);

fn dir() -> Option<PathBuf> {
    Some(dirs::cache_dir()?.join("ZLO").join("maps"))
}

fn file(dir: &Path, computer: &str) -> PathBuf {
    let safe = |c: char| if c.is_ascii_alphanumeric() { c } else { '-' };
    dir.join(computer.chars().map(safe).collect::<String>() + ".json")
}

/// Put `map` down as the last of `computer`.
pub(super) fn keep(computer: &str, map: &MissionMap) {
    let writer = crate::persist::global();
    if writer.discards() {
        return;
    }
    match (dir(), serde_json::to_vec(map)) {
        (Some(dir), Ok(bytes)) => writer.write(file(&dir, computer), bytes),
        (_, Err(e)) => tracing::debug!(error = %e, "a computer's map was not kept"),
        (None, _) => {}
    }
}

/// `computer` is linked no more: nothing of it stays.
pub(crate) fn forget(computer: &str) {
    if let Some(dir) = dir() {
        crate::persist::global().remove(file(&dir, computer));
    }
}

/// What `computer` last showed, if that is not long ago.
pub(super) fn last(computer: &str) -> Option<MissionMap> {
    if crate::persist::global().discards() {
        return None;
    }
    read(&file(&dir()?, computer), TOO_OLD)
}

fn read(path: &Path, too_old: Duration) -> Option<MissionMap> {
    let written = std::fs::metadata(path).ok()?.modified().ok()?; // silent-ok: none was kept
    if written.elapsed().is_ok_and(|age| age > too_old) {
        return None;
    }
    let bytes = std::fs::read(path).ok()?; // silent-ok: as good as none kept
    match serde_json::from_slice(&bytes) {
        Ok(map) => Some(map),
        // Written by another version: the computer tells it anew.
        Err(e) => {
            tracing::debug!(error = %e, "a kept map does not read");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_map_comes_back_as_it_was_unless_it_is_old_or_broken() {
        let dir = tempfile::tempdir().expect("a folder");
        let path = file(dir.path(), "7a/../b c");
        assert_eq!(path.parent(), Some(dir.path()), "it stays in its folder");
        assert!(read(&path, TOO_OLD).is_none());
        let map = super::super::fixtures::day();
        std::fs::write(&path, serde_json::to_vec(&map).expect("json")).expect("written");
        assert_eq!(read(&path, TOO_OLD).as_ref(), Some(&map));
        assert!(read(&path, Duration::ZERO).is_none());
        std::fs::write(&path, b"{").expect("written");
        assert!(read(&path, TOO_OLD).is_none());
    }
}
