//! `fs` for Windows: the same rules, asked of opened handles.
//!
//! Windows has no open relative to a folder's handle that also refuses
//! links, so a path is opened as written and the handle is then asked where
//! it really is (`GetFinalPathNameByHandleW`). Anything but exactly the
//! expected place below the root means a link was on the way, or was put
//! there meanwhile, and the open is refused. The handle that was asked is
//! the one that is read, so there is no gap between checking and reading.

use std::fs::File;
use std::path::{Component, Path, PathBuf};
use std::time::Instant;

use ironclaw_host_os::file as os_file;
use ironclaw_safety::sensitive_paths::is_sensitive_path_str;

use super::bounds::{HEAVY_DIRS, Limits, Listing, MAX_ROOTS, Want, is_session_name};

/// Folders below a drive that hold other people's or the system's files.
/// Compared without case.
const BROAD_ROOTS: &[&str] = &[
    "users",
    "windows",
    "program files",
    "program files (x86)",
    "programdata",
];

/// One vetted root: the path as the client sent it and its real path, which
/// every open below it is held against.
#[derive(Debug)]
pub(super) struct Root {
    sent: PathBuf,
    canonical: PathBuf,
    id: String,
    /// `sent` is a virtual alias (`/workspace`), not a path on this disk.
    alias: bool,
}

/// The vetted roots of one message.
#[derive(Debug, Default)]
pub(super) struct Roots(Vec<Root>);

/// An opened mention target: the handle to read and its real path.
pub(super) struct Opened {
    pub(super) fd: Handle,
    pub(super) path: PathBuf,
    /// How the mention named it: the alias path under the thread workspace,
    /// else the real path.
    pub(super) shown: PathBuf,
    pub(super) size: u64,
}

/// A file to read, or a folder to list with its checked path.
pub(super) struct Handle {
    file: File,
    path: PathBuf,
}

impl From<Handle> for File {
    fn from(handle: Handle) -> Self {
        handle.file
    }
}

impl Roots {
    /// See the Unix `vet`: `home` may not lie in a root, and `ours` are the
    /// host folders the aliases name, kept ahead of the client's roots.
    pub(super) fn vet(raw: &[String], home: Option<&Path>, ours: &[(&str, &Path)]) -> Self {
        let home = home.and_then(|h| os_file::real_path(h).ok()); // silent-ok: a home that is not there is in no root
        let mut out = Vec::new();
        out.extend(ours.iter().filter_map(|(alias, at)| host_root(alias, at)));
        for sent in raw.iter().take(MAX_ROOTS).map(PathBuf::from) {
            if !sent.is_absolute() {
                continue;
            }
            let Ok(canonical) = os_file::real_path(&sent) else {
                continue; // silent-ok: an unreadable root grants nothing
            };
            if too_broad(&canonical, home.as_deref()) {
                tracing::debug!("mention root refused");
                continue;
            }
            let Ok(id) = os_file::identity_at(&canonical) else {
                continue; // silent-ok: an unreadable root grants nothing
            };
            if !canonical.is_dir() {
                continue;
            }
            out.push(Root {
                sent,
                canonical,
                id,
                alias: false,
            });
        }
        Self(out)
    }

    /// Open `raw` (absolute, as the mention names it) below a root without
    /// following links.
    pub(super) fn open(&self, raw: &str, want: Want) -> Result<Opened, &'static str> {
        if self.0.is_empty() {
            return Err("no project folder was shared with this message");
        }
        let raw = Path::new(raw);
        let (root, rel) = self.locate(raw).ok_or("outside the project folder")?;
        let parts = names(rel).ok_or("outside the project folder")?;
        let below: PathBuf = parts.iter().collect();
        let path = if parts.is_empty() {
            root.canonical.clone()
        } else {
            root.canonical.join(&below)
        };
        let shown = if root.alias {
            // An alias path is spelled with slashes everywhere.
            let below = below.to_string_lossy().replace('\\', "/");
            let shown = format!("{}/{below}", root.sent.to_string_lossy());
            PathBuf::from(shown.trim_end_matches('/'))
        } else {
            path.clone()
        };
        if is_sensitive_path_str(&path.to_string_lossy()) {
            return Err("sensitive file");
        }
        let (fd, size) = open_exactly(&path, want)?;
        Ok(Opened {
            fd,
            path,
            shown,
            size,
        })
    }

    /// The root `raw` lies in, and the rest of `raw` below it: by its own
    /// spellings, then by which folder another spelling (case, short names)
    /// leads to.
    fn locate<'a>(&self, raw: &'a Path) -> Option<(&Root, &'a Path)> {
        if let Some(found) = self.0.iter().find_map(|root| {
            raw.strip_prefix(&root.sent)
                .or_else(|_| raw.strip_prefix(&root.canonical))
                .ok()
                .map(|rel| (root, rel))
        }) {
            return Some(found);
        }
        raw.ancestors()
            .filter(|a| a.is_absolute())
            .find_map(|ancestor| {
                let id = os_file::identity_at(ancestor).ok()?; // silent-ok: not there, so not a root
                let root = self.0.iter().find(|root| root.id == id)?;
                Some((root, raw.strip_prefix(ancestor).ok()?))
            })
    }
}

/// The plain names `rel` is made of. `None` when it leads anywhere else, or
/// names a stream or device (`a.txt:hidden`).
fn names(rel: &Path) -> Option<Vec<&str>> {
    rel.components()
        .map(|component| match component {
            Component::Normal(name) => name.to_str().filter(|name| !name.contains(':')),
            _ => None,
        })
        .collect()
}

/// `path`, opened and found to be exactly there: no link on the way, of the
/// kind that is wanted, under one name only.
fn open_exactly(path: &Path, want: Want) -> Result<(Handle, u64), &'static str> {
    let opened = match want {
        Want::Dir => os_file::open_dir(path),
        Want::File => {
            let mut options = std::fs::OpenOptions::new();
            os_file::no_follow(options.read(true)).open(path)
        }
    };
    let file = opened.map_err(|_| "not found, or reached through a link")?;
    let real = os_file::path_of(&file).map_err(|_| "unreadable")?;
    if !same_place(&real, path) {
        return Err("not found, or reached through a link");
    }
    let meta = file.metadata().map_err(|_| "unreadable")?;
    match want {
        Want::Dir if !meta.is_dir() => return Err("not a folder"),
        Want::File if !meta.is_file() => return Err("not a regular file"),
        Want::File if os_file::links(&file).map_err(|_| "unreadable")? > 1 => {
            return Err("hard-linked file");
        }
        _ => {}
    }
    let size = meta.len();
    Ok((Handle { file, path: real }, size))
}

/// Whether two spellings name one place: Windows compares names without case.
fn same_place(a: &Path, b: &Path) -> bool {
    let fold = |path: &Path| path.to_string_lossy().replace('/', "\\").to_lowercase();
    fold(a) == fold(b)
}

/// The root of an alias: `folder` (host-chosen), named `alias` by mentions.
/// `None` when it does not exist yet or is not a folder.
fn host_root(alias: &str, folder: &Path) -> Option<Root> {
    let canonical = os_file::real_path(folder).ok()?; // silent-ok: a workspace not created yet grants nothing
    if depth(&canonical) < 2
        || !canonical.is_dir()
        || is_sensitive_path_str(&canonical.to_string_lossy())
    {
        tracing::debug!("workspace mention root refused");
        return None;
    }
    let id = os_file::identity_at(&canonical).ok()?; // silent-ok: gone since it was resolved
    Some(Root {
        sent: PathBuf::from(alias),
        canonical,
        id,
        alias: true,
    })
}

fn depth(path: &Path) -> usize {
    path.components()
        .filter(|c| matches!(c, Component::Normal(_)))
        .count()
}

/// The two files of one triage session, see the Unix `open_triage_session`.
/// Who may read them is decided by the person's profile folder here, which
/// the sessions folder has to be in.
pub(super) fn open_triage_session(
    sessions: &Path,
    raw: &str,
    prompt_name: &str,
    context_name: &str,
) -> Result<[Opened; 2], &'static str> {
    let canonical = os_file::real_path(sessions).map_err(|_| "no triage sessions here")?;
    let raw = Path::new(raw);
    let rel = raw
        .strip_prefix(sessions)
        .or_else(|_| raw.strip_prefix(&canonical))
        .map_err(|_| "not a triage session")?;
    let parts = names(rel).ok_or("not a triage session")?;
    let [session, file] = parts.as_slice() else {
        return Err("not a triage session");
    };
    if *file != prompt_name || !is_session_name(session) {
        return Err("not a triage session");
    }
    let folder = canonical.join(session);
    open_exactly(&folder, Want::Dir)?;
    let open = |name: &str| -> Result<Opened, &'static str> {
        let path = folder.join(name);
        let (fd, size) = open_exactly(&path, Want::File)?;
        Ok(Opened {
            fd,
            shown: path.clone(),
            path,
            size,
        })
    };
    Ok([open(prompt_name)?, open(context_name)?])
}

/// The files below an opened folder, depth first. Links are seen as links
/// and not entered or listed; hidden and build folders are skipped.
pub(super) fn list(dir: &Handle, limits: Limits) -> Listing {
    let mut walk = Walk {
        limits,
        visited: 0,
        out: Listing {
            complete: true,
            ..Listing::default()
        },
    };
    walk.visit(&dir.path, "", 0);
    walk.out
}

struct Walk {
    limits: Limits,
    visited: usize,
    out: Listing,
}

impl Walk {
    /// Whether a bound is hit; marks the listing cut when so.
    fn spent(&mut self) -> bool {
        let spent = self.visited >= self.limits.max_visited
            || self.out.files.len() >= self.limits.max_files
            || Instant::now() >= self.limits.deadline;
        if spent {
            self.out.complete = false;
        }
        spent
    }

    fn visit(&mut self, dir: &Path, prefix: &str, level: usize) {
        // Held while its entries are read, and still where it was found.
        let (Ok(_held), Ok(entries)) = (open_exactly(dir, Want::Dir), std::fs::read_dir(dir))
        else {
            self.out.complete = false;
            return;
        };
        for entry in entries {
            if self.spent() {
                break;
            }
            self.visited += 1;
            let Ok(entry) = entry else {
                self.out.complete = false;
                break;
            };
            let name = entry.file_name().to_string_lossy().into_owned();
            // The entry's own kind: a link is a link.
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let rel = format!("{prefix}{name}");
            if kind.is_dir() {
                if name.starts_with('.') || HEAVY_DIRS.contains(&name.as_str()) {
                    continue;
                }
                if level + 1 >= self.limits.depth {
                    self.out.complete = false;
                    self.out.files.push(format!("{rel}/"));
                    continue;
                }
                self.visit(&entry.path(), &format!("{rel}/"), level + 1);
            } else if kind.is_file() {
                self.out.files.push(rel);
            }
        }
    }
}

/// Whether `root` (canonical) would grant far more than one project.
fn too_broad(root: &Path, home: Option<&Path>) -> bool {
    let first = root.components().find_map(|c| match c {
        Component::Normal(name) => Some(name.to_string_lossy().to_lowercase()),
        _ => None,
    });
    // `C:\code` is a project folder; `C:\Users\me` is a home.
    let system = first.is_none_or(|first| {
        BROAD_ROOTS.contains(&first.as_str()) && (first != "users" || depth(root) < 3)
    });
    system
        || home.is_some_and(|home| {
            home.starts_with(root) || root.starts_with(home.join("AppData")) && !in_temp(root)
        })
        || is_sensitive_path_str(&root.to_string_lossy())
}

/// The temporary folder is in `AppData`, but holds what `/tmp` does.
fn in_temp(root: &Path) -> bool {
    os_file::real_path(std::env::temp_dir())
        .is_ok_and(|temp| root != temp && root.starts_with(temp))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vet(roots: &[&Path], home: &Path) -> Roots {
        let raw: Vec<String> = roots.iter().map(|r| r.to_string_lossy().into()).collect();
        Roots::vet(&raw, Some(home), &[])
    }

    #[test]
    fn broad_roots_grant_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        std::fs::create_dir_all(home.join("code/app")).unwrap();
        for broad in [
            Path::new(r"C:\"),
            Path::new(r"C:\Users"),
            Path::new(r"C:\Windows\System32"),
            Path::new("relative"),
            &home,
            dir.path(),
        ] {
            assert!(vet(&[broad], &home).0.is_empty(), "{}", broad.display());
        }
        assert_eq!(vet(&[&home.join("code/app")], &home).0.len(), 1);
    }

    #[test]
    fn a_file_is_read_only_where_it_really_is() {
        use std::io::Read as _;
        let dir = tempfile::tempdir().unwrap();
        let (home, outside) = (dir.path().join("home"), dir.path().join("outside"));
        let project = home.join("app");
        std::fs::create_dir_all(project.join("src")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(project.join("src/Main.rs"), "fn main() {}").unwrap();
        std::fs::write(project.join(".env"), "KEY=1").unwrap();
        std::fs::write(outside.join("secret.txt"), "s").unwrap();
        std::fs::hard_link(outside.join("secret.txt"), project.join("hard.txt")).unwrap();
        os_file::link_dir(&outside, &project.join("way")).unwrap();
        let roots = vet(&[&project], &home);
        let at = |rest: &str| format!("{}/{rest}", project.display());

        let opened = roots.open(&at("src/Main.rs"), Want::File).unwrap();
        let mut text = String::new();
        File::from(opened.fd).read_to_string(&mut text).unwrap();
        assert_eq!(text, "fn main() {}");
        assert!(
            roots
                .open(&at("SRC/main.rs").to_uppercase(), Want::File)
                .is_ok()
        );
        for refused in [
            "way/secret.txt",
            "hard.txt",
            ".env",
            "../../outside/secret.txt",
            "src/Main.rs:hidden",
            "src",
            "none",
        ] {
            assert!(roots.open(&at(refused), Want::File).is_err(), "{refused}");
        }
        assert!(roots.open(&at("way"), Want::Dir).is_err());
        let elsewhere = outside.join("secret.txt");
        assert!(
            roots
                .open(&elsewhere.to_string_lossy(), Want::File)
                .is_err()
        );

        let folder = roots.open(&at(""), Want::Dir).unwrap();
        let listing = list(&folder.fd, Limits::new(4, 100, 100));
        assert!(listing.complete);
        assert!(listing.files.contains(&"src/Main.rs".to_string()));
        assert!(!listing.files.iter().any(|f| f.contains("secret")));
    }

    #[test]
    fn the_workspace_alias_reads_the_folder_it_names() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("work/space");
        std::fs::create_dir_all(workspace.join("a")).unwrap();
        std::fs::write(workspace.join("a/b.md"), "x").unwrap();
        let roots = Roots::vet(&[], None, &[("/workspace", &workspace)]);
        let opened = roots.open("/workspace/a/b.md", Want::File).unwrap();
        assert_eq!(opened.shown, PathBuf::from("/workspace/a/b.md"));
        assert_eq!(opened.size, 1);
        assert!(roots.open("/workspace/../x", Want::File).is_err());
    }
}
