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
//! Several backends may share one ZLO home: each answer looks at the file
//! first (its length, time and identity) and reads it again once another
//! backend changed it, and a change is made under an exclusive file lock.

use std::collections::HashSet;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use ironclaw_host_api::ids::{TenantId, ThreadId, UserId};
use ironclaw_product_contracts::computer_use::ComputerUseSession;
use serde::{Deserialize, Serialize};

const FILE: &str = "read-only.json";
const LOCK_FILE: &str = ".read-only.lock";
const VERSION: u32 = 1;
/// Read-only threads kept at most; turning one more on is refused.
pub(crate) const MAX_THREADS: usize = 4096;
const MAX_FILE_BYTES: u64 = 1024 * 1024;

/// Why a setting could not be changed, for the person.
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
    seen: Option<Signature>,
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
    /// The file at `path` now; `None` when it is missing or cannot be
    /// looked at (reading it then decides).
    fn of(path: &Path) -> Option<Self> {
        let meta = std::fs::symlink_metadata(path).ok()?; // silent-ok: no signature; the read that follows reports why
        Some(Self {
            len: meta.len(),
            modified: meta.modified().ok(), // silent-ok: platforms without mtime still compare length and identity
            #[cfg(unix)]
            inode: {
                use std::os::unix::fs::MetadataExt;
                (meta.dev(), meta.ino())
            },
        })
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
            reload(&mut state, home, file);
        }
        Self {
            home: zlo_home.map(Path::to_path_buf),
            file,
            state: Mutex::new(state),
        }
    }

    /// The state, read again first when the file changed since it was read
    /// (a toggle another backend sharing this ZLO home made).
    fn state(&self) -> MutexGuard<'_, State> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let (Some(home), Some(file)) = (&self.home, &self.file)
            && Signature::of(file) != state.seen
        {
            reload(&mut state, home, file);
        }
        state
    }

    pub(crate) fn is_on(&self, key: &ComputerUseSession) -> bool {
        let state = self.state();
        state.unreadable || state.threads.contains(key)
    }

    /// Turn `key`'s read-only mode on or off, and write it down. Done under
    /// an exclusive lock on the plugin folder's `.read-only.lock`, with the
    /// file read again inside it, so two backends sharing this ZLO home
    /// never lose each other's change. On a failed write nothing changes.
    pub(crate) fn set(&self, key: &ComputerUseSession, on: bool) -> Result<(), &'static str> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let _lock = match &self.home {
            Some(home) => Some(lock(home)?),
            None => None,
        };
        let mut threads = match self.home.as_deref().map(read) {
            Some(Ok(threads)) => threads,
            // Unreadable (or no home): build on what this backend knows.
            Some(Err(())) | None => state.threads.clone(),
        };
        if on {
            if !threads.contains(key) && threads.len() >= MAX_THREADS {
                return Err(FULL);
            }
            threads.insert(key.clone());
        } else {
            threads.remove(key);
        }
        if let Some(home) = &self.home {
            write(home, &threads)?;
        }
        state.seen = self.file.as_deref().and_then(Signature::of);
        state.threads = threads;
        state.unreadable = false;
        Ok(())
    }
}

/// Read the file into `state`, noting which version of it that was.
fn reload(state: &mut State, home: &Path, file: &Path) {
    let seen = Signature::of(file);
    match read(home) {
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
    fn a_malformed_file_fails_closed_until_a_change_rewrites_it() {
        let home = private_home();
        ReadOnlyThreads::load(Some(home.path()))
            .set(&key("alice", "a"), true)
            .unwrap();
        let file = home.path().join("plugins/computer-use").join(FILE);
        std::fs::write(&file, b"{not json").unwrap();
        let threads = ReadOnlyThreads::load(Some(home.path()));
        assert!(threads.is_on(&key("bob", "anything")), "fails closed");
        threads.set(&key("alice", "a"), true).unwrap();
        assert!(!threads.is_on(&key("bob", "anything")));
        assert!(ReadOnlyThreads::load(Some(home.path())).is_on(&key("alice", "a")));
    }

    /// Two backends on one ZLO home: each sees the other's toggles at once,
    /// and changes made one after the other keep each other.
    #[test]
    fn two_backends_on_one_home_see_each_others_toggles() {
        let home = private_home();
        let first = ReadOnlyThreads::load(Some(home.path()));
        let second = ReadOnlyThreads::load(Some(home.path()));
        assert!(!second.is_on(&key("alice", "a")));
        first.set(&key("alice", "a"), true).unwrap();
        assert!(second.is_on(&key("alice", "a")), "a toggle the other made");
        second.set(&key("alice", "b"), true).unwrap();
        assert!(first.is_on(&key("alice", "a")));
        assert!(first.is_on(&key("alice", "b")));
        first.set(&key("alice", "a"), false).unwrap();
        assert!(!second.is_on(&key("alice", "a")), "turned off elsewhere");
        assert!(second.is_on(&key("alice", "b")), "the other change kept");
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
