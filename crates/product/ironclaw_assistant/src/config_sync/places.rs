//! Where a profile's folder belongs on this computer: a synced drive or the
//! videos folder is elsewhere on another system, and a repository may
//! already be checked out here under another name.

use std::path::{Path, PathBuf};

use ironclaw_config::USER_HOME_TOKEN;

/// A drive whose own app brings its files to each computer.
#[derive(Clone, Copy)]
struct Drive {
    /// How macOS names it under `~/Library/CloudStorage`.
    mac: &'static str,
    /// Its folder in a home folder, as its apps and mounts name it, set
    /// apart by ` | `; the first is taken where none is there yet.
    names: &'static str,
}

impl Drive {
    fn names(self) -> impl Iterator<Item = &'static str> {
        self.names.split(" | ")
    }
}

/// The drives known here, one a line: `<macOS name>: <names>`.
fn drives() -> impl Iterator<Item = Drive> {
    include_str!("drives.txt")
        .lines()
        .filter_map(|line| line.split_once(": "))
        .map(|(mac, names)| Drive { mac, names })
}

/// The person's own files inside a drive's folder, in the languages its Mac
/// app writes it.
const MY_DRIVE: &[&str] = &[
    "My Drive",
    "Meine Ablage",
    "Mon Drive",
    "Il mio Drive",
    "Mi unidad",
];

const MAC_DRIVES: &str = "Library/CloudStorage";

/// Folders of a home that are not searched for checkouts: large, or guarded
/// by macOS, which would ask the person.
const NOT_SEARCHED: &[&str] = &[
    "Library",
    "Applications",
    "Desktop",
    "Documents",
    "Downloads",
    "Movies",
    "Music",
    "Pictures",
    "Public",
    "Videos",
    "node_modules",
];

/// A folder that arrived, as it is here.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Place {
    pub folder: String,
    /// It is on a synced drive: that drive brings the files, not sync.
    /// `Some(false)`: the drive is not on this computer.
    pub drive: Option<bool>,
}

/// `portable` (a folder with `$HOME` standing for the home folder) as it is
/// under `home`; `None` when nothing about it differs between systems.
pub(super) fn here(portable: &str, home: &Path, mac: bool) -> Option<Place> {
    let rest = portable
        .strip_prefix(USER_HOME_TOKEN)
        .or_else(|| portable.strip_prefix('~'))?
        .strip_prefix('/')?;
    if let Some((drive, rest)) = on_drive(rest) {
        let roots = roots(drive, home);
        let root = roots
            .iter()
            .find(|root| root.join(rest).is_dir())
            .or(roots.first());
        let folder = match root {
            Some(root) => root.join(rest),
            None => home.join(drive.names().next()?).join(rest),
        };
        return Some(Place {
            folder: written(&folder),
            drive: Some(root.is_some()),
        });
    }
    let (from, to) = if mac {
        ("Videos", "Movies")
    } else {
        ("Movies", "Videos")
    };
    let inner = rest.strip_prefix(from)?;
    if !(inner.is_empty() || inner.starts_with('/')) || home.join(rest).exists() {
        return None;
    }
    Some(Place {
        folder: written(&home.join(format!("{to}{inner}"))),
        drive: None,
    })
}

/// `folder` as this system writes it: a shared path has `/`, Windows has `\`.
fn written(folder: &Path) -> String {
    let folder: PathBuf = folder.components().collect();
    folder.display().to_string()
}

/// The drive `rest` (below the home folder) is on, and the folder in it.
fn on_drive(rest: &str) -> Option<(Drive, &str)> {
    let (first, below) = match rest
        .strip_prefix(MAC_DRIVES)
        .and_then(|r| r.strip_prefix('/'))
    {
        Some(rest) => split_first(rest),
        None => split_first(rest),
    };
    let in_library = rest.starts_with(MAC_DRIVES);
    let drive = drives().find(|d| {
        if in_library {
            first
                .strip_prefix(d.mac)
                .is_some_and(|r| r.is_empty() || r.starts_with('-'))
        } else {
            d.names().any(|name| name == first)
        }
    })?;
    let (next, inner) = split_first(below);
    Some((
        drive,
        if MY_DRIVE.contains(&next) {
            inner
        } else {
            below
        },
    ))
}

fn split_first(path: &str) -> (&str, &str) {
    path.split_once('/').unwrap_or((path, ""))
}

/// Where `drive` is in this home folder, each as its folder of own files.
fn roots(drive: Drive, home: &Path) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = std::fs::read_dir(home.join(MAC_DRIVES))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(drive.mac))
        .map(|e| e.path())
        .collect();
    found.sort();
    found.extend(drive.names().map(|name| home.join(name)));
    found
        .into_iter()
        .filter(|root| root.is_dir())
        .map(|root| {
            MY_DRIVE
                .iter()
                .map(|name| root.join(name))
                .find(|inner| inner.is_dir())
                .unwrap_or(root)
        })
        .collect()
}

/// The checkout of `remote` that is already here, in the home folder or one
/// folder below it; the one worked in last when there are several.
pub(super) fn checkout_of(remote: &str, home: &Path) -> Option<PathBuf> {
    let wanted = same_remote(remote);
    let mut found: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
    for near in folders_in(home) {
        for folder in std::iter::once(near.clone()).chain(folders_in(&near)) {
            if origin_url(&folder).is_some_and(|url| same_remote(&url) == wanted) {
                let used = [".git/index", ".git/HEAD"]
                    .iter()
                    .filter_map(|f| std::fs::metadata(folder.join(f)).ok()?.modified().ok()) // silent-ok: an unreadable checkout only ranks last
                    .max()
                    .unwrap_or(std::time::UNIX_EPOCH);
                found.push((used, folder));
            }
        }
    }
    found.into_iter().max().map(|(_, folder)| folder)
}

fn folders_in(folder: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter(|e| {
            let name = e.file_name();
            let name = name.to_string_lossy();
            !name.starts_with('.') && !NOT_SEARCHED.contains(&name.as_ref())
        })
        .map(|e| e.path())
        .collect()
}

/// A remote without what does not tell repositories apart: how it is
/// reached, who reaches it, and `.git`.
fn same_remote(url: &str) -> String {
    let url = url.trim();
    let bare = url.split_once("://").map_or(url, |(_, rest)| rest);
    let (host, path) = bare.split_once(['/', ':']).unwrap_or((bare, ""));
    let host = host.rsplit('@').next().unwrap_or(host);
    let path = path.trim_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    format!("{host}/{path}").to_ascii_lowercase()
}

/// The `origin` remote of the git checkout at `folder`.
pub(super) fn origin_url(folder: &Path) -> Option<String> {
    let config = std::fs::read_to_string(folder.join(".git/config")).ok()?; // silent-ok: a folder that is not a git checkout has no origin
    let mut in_origin = false;
    for line in config.lines().map(str::trim) {
        if line.starts_with('[') {
            in_origin = line == "[remote \"origin\"]";
        } else if in_origin
            && let Some((key, value)) = line.split_once('=')
            && key.trim() == "url"
        {
            return Some(value.trim().to_string());
        }
    }
    None
}

/// Whether nothing of the person's is at `folder` (or it is not there).
pub(super) fn is_bare(folder: &Path) -> bool {
    match std::fs::read_dir(folder) {
        Ok(entries) => entries.flatten().all(|e| e.file_name() == ".DS_Store"),
        Err(error) => error.kind() == std::io::ErrorKind::NotFound,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAC_THESIS: &str =
        "$HOME/Library/CloudStorage/GoogleDrive-ana@example.com/My Drive/Thesis";

    #[test]
    fn a_synced_drive_is_found_where_this_system_has_it() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let under = |home: &Path, p: &str| {
            let folder = p
                .split('/')
                .fold(home.to_path_buf(), |at, name| at.join(name));
            folder.display().to_string()
        };
        let at = |p: &str| under(home, p);
        assert_eq!(
            here(MAC_THESIS, home, false),
            Some(Place {
                folder: at("Google Drive/Thesis"),
                drive: Some(false)
            })
        );
        std::fs::create_dir_all(home.join("GoogleDrive/Thesis")).unwrap();
        assert_eq!(
            here(MAC_THESIS, home, false),
            Some(Place {
                folder: at("GoogleDrive/Thesis"),
                drive: Some(true)
            })
        );
        // And back, where the Mac's app has it.
        let mac = tempfile::tempdir().unwrap();
        let mine = "Library/CloudStorage/GoogleDrive-ana@example.com/My Drive";
        std::fs::create_dir_all(mac.path().join(mine)).unwrap();
        assert_eq!(
            here("$HOME/GoogleDrive/Thesis", mac.path(), true)
                .unwrap()
                .folder,
            under(mac.path(), &format!("{mine}/Thesis"))
        );
        assert_eq!(
            here("$HOME/Movies/cuts", home, false).unwrap().folder,
            at("Videos/cuts")
        );
        assert_eq!(here("$HOME/Dev/app", home, false), None);
        assert_eq!(here("$HOME/Moviesque", home, false), None);
    }

    #[test]
    fn the_checkout_worked_in_last_is_the_one_found() {
        let dir = tempfile::tempdir().unwrap();
        let make = |at: &str, url: &str, age: u64| {
            let git = dir.path().join(at).join(".git");
            std::fs::create_dir_all(&git).unwrap();
            std::fs::write(
                git.join("config"),
                format!("[remote \"origin\"]\n\turl = {url}\n"),
            )
            .unwrap();
            let head = std::fs::File::create(git.join("HEAD")).unwrap();
            head.set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(age))
                .unwrap();
        };
        make("old", "https://github.com/Ana/App.git", 9_000);
        make("Dev/app", "git@github.com:ana/app.git", 10);
        make("other", "https://github.com/ana/other", 0);
        assert_eq!(
            checkout_of("https://token@github.com/ana/app", dir.path()),
            Some(dir.path().join("Dev/app"))
        );
        assert_eq!(checkout_of("https://github.com/ana/x", dir.path()), None);
    }
}
