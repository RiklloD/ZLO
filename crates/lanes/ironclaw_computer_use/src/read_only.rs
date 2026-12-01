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

use std::collections::HashSet;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use ironclaw_host_api::ids::{TenantId, ThreadId, UserId};
use ironclaw_product_contracts::computer_use::ComputerUseSession;
use serde::{Deserialize, Serialize};

const FILE: &str = "read-only.json";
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
}

pub(crate) struct ReadOnlyThreads {
    /// `None`: kept in memory only (no ZLO home).
    home: Option<PathBuf>,
    state: Mutex<State>,
}

impl ReadOnlyThreads {
    /// What `zlo_home` holds now.
    pub(crate) fn load(zlo_home: Option<&Path>) -> Self {
        let state = match zlo_home {
            Some(home) => match read(home) {
                Ok(threads) => State {
                    threads,
                    unreadable: false,
                },
                Err(()) => State {
                    threads: HashSet::new(),
                    unreadable: true,
                },
            },
            None => State::default(),
        };
        Self {
            home: zlo_home.map(Path::to_path_buf),
            state: Mutex::new(state),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn is_on(&self, key: &ComputerUseSession) -> bool {
        let state = self.state();
        state.unreadable || state.threads.contains(key)
    }

    /// Turn `key`'s read-only mode on or off, and write it down. The file is
    /// read again first, so a change another backend sharing this ZLO home
    /// made meanwhile is kept. On a failed write nothing changes.
    pub(crate) fn set(&self, key: &ComputerUseSession, on: bool) -> Result<(), &'static str> {
        let mut state = self.state();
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
        state.threads = threads;
        state.unreadable = false;
        Ok(())
    }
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
