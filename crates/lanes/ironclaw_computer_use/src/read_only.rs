//! Threads the person set to read-only: computer use there may read the
//! screen, never act on it. Kept per session (tenant, user, thread), so only
//! the thread's own user ever sets or clears it (the control route keys it by
//! the caller), and kept across backend restarts in
//! `<ZLO_HOME>/plugins/computer-use/read-only.json`, written atomically
//! (a private temp file renamed over it).
//!
//! The file is bounded ([`MAX_THREADS`] entries, [`MAX_FILE_BYTES`]). One
//! that exists but cannot be read or parsed fails closed: every thread reads
//! as read-only until the person changes a thread's setting, which writes a
//! fresh file.
//!
//! Several backends may share one ZLO home: an answer looks at the file
//! (its length, time and identity) at most every [`RESTAT_EVERY`] and reads
//! it again once another backend changed it, so another backend's toggle is
//! followed within that time, and a change is made under an exclusive file
//! lock. Answers are asked on async threads (an approval gate, a status), so
//! that look is rate-limited instead of made per answer, and neither it, the
//! read that may follow, nor a change ever holds the in-memory state's lock
//! while it touches the disk. A file that is there but cannot even be looked
//! at fails closed like an unreadable one.

use std::collections::HashSet;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use ironclaw_host_api::ids::{TenantId, ThreadId, UserId};
use ironclaw_product_contracts::computer_use::ComputerUseSession;
use serde::{Deserialize, Serialize};

const FILE: &str = "read-only.json";
const LOCK_FILE: &str = ".read-only.lock";
const VERSION: u32 = 1;
/// Read-only threads kept at most; turning one more on is refused.
pub(crate) const MAX_THREADS: usize = 4096;
const MAX_FILE_BYTES: u64 = 1024 * 1024;
/// How often an answer looks at the file again (another backend's toggle is
/// followed within this time). A backend's own change is seen at once.
pub(crate) const RESTAT_EVERY: Duration = Duration::from_millis(250);

/// Why a setting could not be changed, for the person.
/// A toggle while the file cannot be read: every thread is held read-only
/// (fail closed), and writing a fresh file from what this backend knows
/// would silently drop the other threads' settings.
pub(crate) const UNREADABLE: &str = "The read-only settings file cannot be read, so every thread stays read-only. Fix or remove plugins/computer-use/read-only.json in the ZLO data folder, then try again.";

pub(crate) const FULL: &str =
    "Too many threads are set to read-only; turn it off on one you no longer use first.";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    version: u32,
    threads: Vec<Entry>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    tenant: String,
    user: String,
    thread: String,
}

#[derive(Default)]
struct State {
    threads: HashSet<ComputerUseSession>,
    /// The file exists but could not be read: every thread is read-only
    /// until a change writes a fresh one.
    unreadable: bool,
    /// The file as it was when `threads` was read from it: a change (another
    /// backend sharing this ZLO home wrote it) is read again.
    seen: Seen,
    /// When an answer last looked at the file.
    looked: Option<Instant>,
    /// Bumped on every update, so a read made outside the lock never
    /// overwrites a newer one (a change this backend made meanwhile).
    generation: u64,
}

/// The file as last looked at.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
enum Seen {
    /// Not there (nothing is read-only).
    #[default]
    Missing,
    At(Signature),
    /// There, but it could not be looked at: never equal to a later look,
    /// and the state fails closed.
    Unknown,
}

/// What tells one version of the file from the next: a write renames a new
/// file over it, so its identity changes even within one mtime tick.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Signature {
    len: u64,
    modified: Option<std::time::SystemTime>,
    #[cfg(unix)]
    inode: (u64, u64),
}

impl Signature {
    /// The file at `path` now: [`Seen::Missing`] when it (or its folder) is
    /// not there, [`Seen::Unknown`] when it cannot be looked at.
    fn of(path: &Path) -> Seen {
        match std::fs::symlink_metadata(path) {
            Ok(meta) => Seen::At(Self {
                len: meta.len(),
                modified: meta.modified().ok(), // silent-ok: platforms without mtime still compare length and identity
                #[cfg(unix)]
                inode: {
                    use std::os::unix::fs::MetadataExt;
                    (meta.dev(), meta.ino())
                },
            }),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Seen::Missing,
            Err(error) => {
                tracing::debug!(%error, "computer-use read-only file not looked at; failing closed");
                Seen::Unknown
            }
        }
    }
}

pub(crate) struct ReadOnlyThreads {
    /// `None`: kept in memory only (no ZLO home).
    home: Option<PathBuf>,
    /// The file under `home`, looked at (never opened) before each answer.
    file: Option<PathBuf>,
    state: Mutex<State>,
}

impl ReadOnlyThreads {
    /// What `zlo_home` holds now.
    pub(crate) fn load(zlo_home: Option<&Path>) -> Self {
        let file = zlo_home.map(|home| crate::plugin::state_file_path(home, FILE));
        let mut state = State::default();
        if let (Some(home), Some(file)) = (zlo_home, &file) {
            let (seen, threads) = look(home, file);
            apply(&mut state, seen, threads);
            state.looked = Some(Instant::now());
        }
        Self {
            home: zlo_home.map(Path::to_path_buf),
            file,
            state: Mutex::new(state),
        }
    }

    fn lock_state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The state, read again first when the file changed since it was read
    /// (a toggle another backend sharing this ZLO home made) — looked at no
    /// more often than [`RESTAT_EVERY`], and never under the state's lock.
    fn state(&self) -> MutexGuard<'_, State> {
        let (Some(home), Some(file)) = (&self.home, &self.file) else {
            return self.lock_state();
        };
        let (seen, generation) = {
            let mut state = self.lock_state();
            if state
                .looked
                .is_some_and(|looked| looked.elapsed() < RESTAT_EVERY)
            {
                return state;
            }
            state.looked = Some(Instant::now());
            (state.seen.clone(), state.generation)
        };
        let now = Signature::of(file);
        if now != seen || now == Seen::Unknown {
            let (now, threads) = match now {
                Seen::Unknown => (Seen::Unknown, Err(())),
                _ => look(home, file),
            };
            let mut state = self.lock_state();
            if state.generation == generation {
                apply(&mut state, now, threads);
            }
            return state;
        }
        self.lock_state()
    }

    pub(crate) fn is_on(&self, key: &ComputerUseSession) -> bool {
        let state = self.state();
        state.unreadable || state.threads.contains(key)
    }

    /// The threads of `desk`'s user set to read-only (sorted), and whether
    /// every thread is (the file is there but unreadable: fail closed, as
    /// [`Self::is_on`]). For the viewer, which shows the setting before a
    /// thread's first computer-use call.
    pub(crate) fn of_desk(&self, desk: &crate::live::Desk) -> (Vec<String>, bool) {
        let state = self.state();
        let mut threads: Vec<String> = state
            .threads
            .iter()
            .filter(|key| key.tenant_id == desk.0 && key.user_id == desk.1)
            .map(|key| key.thread_id.as_str().to_string())
            .collect();
        threads.sort();
        (threads, state.unreadable)
    }

    /// Turn `key`'s read-only mode on or off, and write it down. Done under
    /// an exclusive lock on the plugin folder's `.read-only.lock`, with the
    /// file read again inside it, so two backends (or two toggles of this
    /// one) never lose each other's change; the in-memory state's lock is
    /// taken only to read what this backend knows and to record the result,
    /// never across the file lock or the disk. Blocking: call it off the
    /// async threads. On a failed write nothing changes.
    pub(crate) fn set(&self, key: &ComputerUseSession, on: bool) -> Result<(), &'static str> {
        let Some(home) = &self.home else {
            // In memory only: no disk, so one short lock does it all.
            let mut state = self.lock_state();
            let mut threads = state.threads.clone();
            toggle(&mut threads, key, on)?;
            state.threads = threads;
            state.generation += 1;
            return Ok(());
        };
        let _lock = lock(home)?;
        let mut threads = match read(home) {
            Ok(threads) => threads,
            // Unreadable: refuse rather than rebuild the file from what this
            // backend knows, which would drop other threads' settings and
            // turn them off silently.
            Err(()) => return Err(UNREADABLE),
        };
        toggle(&mut threads, key, on)?;
        write(home, &threads)?;
        let seen = self.file.as_deref().map_or(Seen::Missing, Signature::of);
        let mut state = self.lock_state();
        apply(&mut state, seen, Ok(threads));
        state.looked = Some(Instant::now());
        Ok(())
    }
}

/// Turn `key` on or off in `threads`; `Err` when turning one more on would
/// pass [`MAX_THREADS`].
fn toggle(
    threads: &mut HashSet<ComputerUseSession>,
    key: &ComputerUseSession,
    on: bool,
) -> Result<(), &'static str> {
    if on {
        if !threads.contains(key) && threads.len() >= MAX_THREADS {
            return Err(FULL);
        }
        threads.insert(key.clone());
    } else {
        threads.remove(key);
    }
    Ok(())
}

/// Look at the file and read it (no lock held): which version it was, and
/// its threads (`Err`: there but not readable, or not even looked at).
fn look(home: &Path, file: &Path) -> (Seen, Result<HashSet<ComputerUseSession>, ()>) {
    let seen = Signature::of(file);
    let threads = match seen {
        Seen::Unknown => Err(()),
        _ => read(home),
    };
    (seen, threads)
}

/// Record a read of the file in `state`; an unreadable one fails closed.
fn apply(state: &mut State, seen: Seen, threads: Result<HashSet<ComputerUseSession>, ()>) {
    match threads {
        Ok(threads) => {
            state.threads = threads;
            state.unreadable = false;
        }
        Err(()) => {
            state.threads = HashSet::new();
            state.unreadable = true;
        }
    }
    state.seen = seen;
    state.generation += 1;
}

/// The exclusive lock every backend sharing `home` takes around a change,
/// held for the life of the returned file. Waits for a holder (it only ever
/// holds it for one small read and write).
fn lock(home: &Path) -> Result<std::fs::File, &'static str> {
    const LOCK: &str = "Could not save the read-only setting. Try again.";
    let folder = crate::plugin::state_folder(home)?;
    let file = crate::plugin::open_lock_file(&folder.join(LOCK_FILE)).map_err(|error| {
        tracing::debug!(%error, "computer-use read-only lock not opened");
        LOCK
    })?;
    file.lock().map_err(|error| {
        tracing::debug!(%error, "computer-use read-only lock not taken");
        LOCK
    })?;
    Ok(file)
}

/// The file's threads; `Err` when it exists but cannot be trusted or read.
fn read(home: &Path) -> Result<HashSet<ComputerUseSession>, ()> {
    let file = match crate::plugin::open_state_file(home, FILE) {
        Ok(Some(file)) => file,
        Ok(None) => return Ok(HashSet::new()),
        Err(reason) => {
            tracing::debug!(
                reason,
                "computer-use read-only file refused; failing closed"
            );
            return Err(());
        }
    };
    let mut bytes = Vec::new();
    let meta_ok = file.metadata().is_ok_and(|meta| meta.is_file());
    if !meta_ok
        || file
            .take(MAX_FILE_BYTES + 1)
            .read_to_end(&mut bytes)
            .is_err()
        || bytes.len() as u64 > MAX_FILE_BYTES
    {
        tracing::debug!("computer-use read-only file unreadable; failing closed");
        return Err(());
    }
    let document: Document = serde_json::from_slice(&bytes).map_err(|error| {
        tracing::debug!(%error, "computer-use read-only file malformed; failing closed");
    })?;
    if document.version != VERSION || document.threads.len() > MAX_THREADS {
        tracing::debug!("computer-use read-only file of another version or too long");
        return Err(());
    }
    document
        .threads
        .into_iter()
        .map(|entry| {
            let bad = |error: &dyn std::fmt::Display| {
                tracing::debug!(%error, "computer-use read-only file names a bad id; failing closed");
            };
            Ok(ComputerUseSession {
                tenant_id: TenantId::new(entry.tenant).map_err(|error| bad(&error))?,
                user_id: UserId::new(entry.user).map_err(|error| bad(&error))?,
                thread_id: ThreadId::new(entry.thread).map_err(|error| bad(&error))?,
            })
        })
        .collect()
}

fn write(home: &Path, threads: &HashSet<ComputerUseSession>) -> Result<(), &'static str> {
    const STORAGE: &str =
        "Could not save the read-only setting. Check free disk space and try again.";
    let folder = crate::plugin::state_folder(home)?;
    let mut entries: Vec<Entry> = threads
        .iter()
        .map(|key| Entry {
            tenant: key.tenant_id.as_str().to_string(),
            user: key.user_id.as_str().to_string(),
            thread: key.thread_id.as_str().to_string(),
        })
        .collect();
    entries.sort_by(|a, b| (&a.tenant, &a.user, &a.thread).cmp(&(&b.tenant, &b.user, &b.thread)));
    let bytes = serde_json::to_vec(&Document {
        version: VERSION,
        threads: entries,
    })
    .map_err(|error| {
        tracing::debug!(%error, "computer-use read-only file not encoded");
        STORAGE
    })?;
    let temp = folder.join(format!(".read-only-{}", uuid::Uuid::new_v4().simple()));
    let written =
        write_private(&temp, &bytes).and_then(|()| std::fs::rename(&temp, folder.join(FILE)));
    written.map_err(|error| {
        let _cleanup = std::fs::remove_file(&temp);
        tracing::debug!(%error, "computer-use read-only file not written");
        STORAGE
    })
}

/// A new file only this user can read or write.
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(user: &str, thread: &str) -> ComputerUseSession {
        ComputerUseSession {
            tenant_id: TenantId::new("t").unwrap(),
            user_id: UserId::new(user).unwrap(),
            thread_id: ThreadId::new(thread).unwrap(),
        }
    }

    fn private_home() -> tempfile::TempDir {
        let home = tempfile::tempdir().unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(home.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        home
    }

    #[test]
    fn a_setting_survives_a_reload_and_stays_with_its_user() {
        let home = private_home();
        let threads = ReadOnlyThreads::load(Some(home.path()));
        threads.set(&key("alice", "th"), true).unwrap();
        let again = ReadOnlyThreads::load(Some(home.path()));
        assert!(again.is_on(&key("alice", "th")));
        assert!(
            !again.is_on(&key("bob", "th")),
            "per user, not per thread id"
        );
        again.set(&key("alice", "th"), false).unwrap();
        assert!(!ReadOnlyThreads::load(Some(home.path())).is_on(&key("alice", "th")));
    }

    #[test]
    fn a_malformed_file_fails_closed_and_refuses_changes_until_it_is_fixed() {
        let home = private_home();
        ReadOnlyThreads::load(Some(home.path()))
            .set(&key("alice", "a"), true)
            .unwrap();
        let file = home.path().join("plugins/computer-use").join(FILE);
        std::fs::write(&file, b"{not json").unwrap();
        let threads = ReadOnlyThreads::load(Some(home.path()));
        assert!(threads.is_on(&key("bob", "anything")), "fails closed");
        // A change would rebuild the file from what this backend knows and
        // drop other threads' settings: it is refused, and all stays held.
        assert_eq!(threads.set(&key("alice", "a"), false), Err(UNREADABLE));
        assert_eq!(threads.set(&key("bob", "b"), true), Err(UNREADABLE));
        assert!(threads.is_on(&key("bob", "anything")), "still closed");
        // Once the file is removed, changes work again.
        std::fs::remove_file(&file).unwrap();
        std::thread::sleep(RESTAT_EVERY);
        threads.set(&key("alice", "a"), true).unwrap();
        assert!(!threads.is_on(&key("bob", "anything")));
        assert!(ReadOnlyThreads::load(Some(home.path())).is_on(&key("alice", "a")));
    }

    /// Two backends on one ZLO home: each follows the other's toggles
    /// within [`RESTAT_EVERY`] (its own at once), and changes made one after
    /// the other keep each other.
    #[test]
    fn two_backends_on_one_home_see_each_others_toggles() {
        let home = private_home();
        let first = ReadOnlyThreads::load(Some(home.path()));
        let second = ReadOnlyThreads::load(Some(home.path()));
        assert!(!second.is_on(&key("alice", "a")));
        first.set(&key("alice", "a"), true).unwrap();
        assert!(first.is_on(&key("alice", "a")), "its own toggle at once");
        std::thread::sleep(RESTAT_EVERY);
        assert!(second.is_on(&key("alice", "a")), "a toggle the other made");
        second.set(&key("alice", "b"), true).unwrap();
        std::thread::sleep(RESTAT_EVERY);
        assert!(first.is_on(&key("alice", "a")));
        assert!(first.is_on(&key("alice", "b")));
        first.set(&key("alice", "a"), false).unwrap();
        std::thread::sleep(RESTAT_EVERY);
        assert!(!second.is_on(&key("alice", "a")), "turned off elsewhere");
        assert!(second.is_on(&key("alice", "b")), "the other change kept");
    }

    /// A file that is there but cannot even be looked at (its folder lost
    /// its permissions) fails closed, never as "nothing is read-only".
    #[cfg(unix)]
    #[test]
    fn a_file_that_cannot_be_looked_at_fails_closed() {
        use std::os::unix::fs::PermissionsExt;
        // Root ignores a folder's 0o000: nothing here can be made unlookable.
        if rustix::process::geteuid().is_root() {
            return;
        }
        let home = private_home();
        // The plugin folder is there, the file not yet (nothing set).
        let folder = home.path().join("plugins/computer-use");
        std::fs::create_dir_all(&folder).unwrap();
        for dir in [home.path().join("plugins"), folder.clone()] {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let threads = ReadOnlyThreads::load(Some(home.path()));
        assert!(!threads.is_on(&key("bob", "b")));
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o000)).unwrap();
        std::thread::sleep(RESTAT_EVERY);
        let closed = threads.is_on(&key("bob", "b"));
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(closed, "fails closed");
    }

    #[test]
    fn the_set_is_bounded() {
        let threads = ReadOnlyThreads::load(None);
        for index in 0..MAX_THREADS {
            threads.set(&key("u", &format!("t{index}")), true).unwrap();
        }
        assert_eq!(threads.set(&key("u", "one-more"), true), Err(FULL));
        // Turning one already on again, or one off, still works.
        threads.set(&key("u", "t0"), true).unwrap();
        threads.set(&key("u", "t1"), false).unwrap();
        threads.set(&key("u", "one-more"), true).unwrap();
    }
}
