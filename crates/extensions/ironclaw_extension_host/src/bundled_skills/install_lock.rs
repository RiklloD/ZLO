//! The lock that keeps two starts from installing the bundled skills at once.
//!
//! It is one entry in the skill root: a file on disk, a row in a database. A
//! process that dies holding it leaves the entry behind, so the next start has
//! to tell an abandoned entry from a live one:
//!
//! - **Database.** The holder renews the entry before a write once
//!   [`RENEW_EVERY`] has passed. An entry nobody renews for [`ABANDONED_AFTER`]
//!   is taken over with a compare-and-swap on the version last seen, so one
//!   waiter wins, and the old holder's next renewal fails and stops it. The
//!   waiter measures that silence with its own monotonic clock. The recorded
//!   wall clock time only skips the wait for an entry older than
//!   [`ABANDONED_WALL_AGE`], which is far more than two hosts' clocks differ.
//! - **Local disk.** There are no versions to swap on, so the holder also holds
//!   an operating system lock ([`ProcessGuard`]), which the kernel gives back
//!   when the process ends. With the guard in hand, an entry in the current
//!   format can only be a leftover and is replaced at once. Some network and
//!   shared folders have no such lock. A start there goes on without it and
//!   waits [`SILENT_ABANDONED_AFTER`], as for a holder that never renews.
//!
//! Releases before this format wrote a debug-printed `Instant`, never renewed
//! it and knew nothing of the guard. One may still run beside this one, so its
//! entry is respected for [`SILENT_ABANDONED_AFTER`], twice the 30
//! seconds after which those releases gave up on each other.

use std::fs::{File, TryLockError};
use std::path::Path;
use std::time::{Duration, SystemTime};

use chrono::{DateTime, Utc};
use ironclaw_filesystem::{
    CasExpectation, Entry, FilesystemError, RecordVersion, RootFilesystem, VersionedEntry,
};
use ironclaw_host_api::path::VirtualPath;
use serde::{Deserialize, Serialize};
use tokio::time::{Instant, sleep};

use super::{child_path, delete_if_exists, invalid_config, reject_existing_symlink};
use crate::RebornBuildError;

const LOCK_FILE: &str = ".ironclaw-reborn-bundled.lock";
const GUARD_FILE: &str = ".ironclaw-reborn-bundled.guard";
const LOCK_FORMAT: u8 = 2;
const RETRY: Duration = Duration::from_millis(100);
const RENEW_EVERY: Duration = Duration::from_secs(5);
const ABANDONED_AFTER: Duration = Duration::from_secs(20);
const SILENT_ABANDONED_AFTER: Duration = Duration::from_secs(60);
const ABANDONED_WALL_AGE: Duration = Duration::from_secs(10 * 60);
/// Longer than every wait above, so a start outlasts an abandoned lock.
const ACQUIRE_TIMEOUT: Duration = Duration::from_secs(90);

#[derive(Debug, Deserialize, Serialize)]
struct LockRecord {
    format: u8,
    owner: String,
    renewed_at: DateTime<Utc>,
}

/// An operating system lock on a file in the storage root. The file stays;
/// only the lock on it matters.
pub(super) struct ProcessGuard {
    /// `None` where the file system has no such locks.
    locked: Option<File>,
}

impl ProcessGuard {
    pub(super) async fn acquire(storage_root: &Path) -> Result<Self, RebornBuildError> {
        let path = storage_root.join(GUARD_FILE);
        reject_existing_symlink(&path, "bundled skill install guard")?;
        let file = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .map_err(|error| {
                invalid_config(format!(
                    "failed to open bundled skill install guard {}: {error}",
                    path.display()
                ))
            })?;
        let started_at = Instant::now();
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(Self { locked: Some(file) }),
                Err(TryLockError::WouldBlock) => {}
                Err(TryLockError::Error(error)) => {
                    tracing::debug!(
                        %error,
                        path = %path.display(),
                        "no file locks here; an abandoned bundled skill install lock is told by its age"
                    );
                    return Ok(Self { locked: None });
                }
            }
            if started_at.elapsed() >= ACQUIRE_TIMEOUT {
                return Err(invalid_config(format!(
                    "timed out waiting for bundled skill install guard: {}",
                    path.display()
                )));
            }
            sleep(RETRY).await;
        }
    }
}

pub(super) struct InstallLock {
    path: VirtualPath,
    owner: String,
    version: RecordVersion,
    renewed: Instant,
    guard: Option<ProcessGuard>,
}

/// The entry a waiter last saw, and since when it has not changed.
struct Sighting {
    entry: VersionedEntry,
    since: Instant,
}

impl InstallLock {
    /// `guard` is required on a filesystem without record versions.
    pub(super) async fn acquire(
        filesystem: &dyn RootFilesystem,
        system_skills_root: &VirtualPath,
        guard: Option<ProcessGuard>,
    ) -> Result<Self, RebornBuildError> {
        let path = child_path(system_skills_root, LOCK_FILE)?;
        let owner = format!("{:032x}", rand::random::<u128>());
        let started_at = Instant::now();
        let mut expectation = CasExpectation::Absent;
        let mut seen: Option<Sighting> = None;
        loop {
            let renewed = Instant::now();
            match filesystem
                .put(&path, lock_entry(&owner)?, expectation)
                .await
            {
                Ok(version) => {
                    return Ok(Self {
                        path,
                        owner,
                        version,
                        renewed,
                        guard,
                    });
                }
                Err(FilesystemError::VersionMismatch { .. }) => {}
                Err(error) => return Err(invalid_config(error)),
            }
            expectation = CasExpectation::Absent;

            if let Some(entry) = filesystem.get(&path).await.map_err(invalid_config)? {
                let sighting = match seen.take() {
                    Some(sighting) if sighting.entry == entry => sighting,
                    _ => Sighting {
                        entry,
                        since: Instant::now(),
                    },
                };
                if is_abandoned(filesystem, &path, &sighting, guard.as_ref()).await? {
                    tracing::debug!(path = %path, "taking over an abandoned bundled skill install lock");
                    expectation = match guard {
                        Some(_) => CasExpectation::Any,
                        None => CasExpectation::Version(sighting.entry.version),
                    };
                    continue;
                }
                seen = Some(sighting);
            }
            if started_at.elapsed() >= ACQUIRE_TIMEOUT {
                return Err(invalid_config(format!(
                    "timed out waiting for bundled skill install lock: {path}"
                )));
            }
            sleep(RETRY).await;
        }
    }

    /// Call before each write. Fails once another process has taken the lock
    /// over, and the caller must then write nothing more.
    pub(super) async fn renew_if_due(
        &mut self,
        filesystem: &dyn RootFilesystem,
    ) -> Result<(), RebornBuildError> {
        if self.renewed.elapsed() < RENEW_EVERY {
            return Ok(());
        }
        self.renew(filesystem).await
    }

    /// Prove that the lock is still held, whenever it was last renewed.
    pub(super) async fn renew(
        &mut self,
        filesystem: &dyn RootFilesystem,
    ) -> Result<(), RebornBuildError> {
        if self.guard.is_some() {
            return Ok(());
        }
        let renewed = Instant::now();
        self.version = filesystem
            .put(
                &self.path,
                lock_entry(&self.owner)?,
                CasExpectation::Version(self.version),
            )
            .await
            .map_err(|error| {
                invalid_config(format!(
                    "failed to renew bundled skill install lock {}: {error}",
                    self.path
                ))
            })?;
        self.renewed = renewed;
        Ok(())
    }

    /// Remove the entry, unless a successor has taken it over.
    pub(super) async fn release(
        self,
        filesystem: &dyn RootFilesystem,
    ) -> Result<(), RebornBuildError> {
        let Some(current) = filesystem.get(&self.path).await.map_err(invalid_config)? else {
            return Ok(());
        };
        if parse_record(&current).is_none_or(|record| record.owner != self.owner) {
            tracing::debug!(path = %self.path, "bundled skill install lock has a new owner");
            return Ok(());
        }
        if self.guard.is_some() {
            return delete_if_exists(filesystem, &self.path).await;
        }
        match filesystem
            .delete_if_version(&self.path, current.version)
            .await
        {
            // Gone or changed since the read: a successor took it over.
            Ok(())
            | Err(FilesystemError::NotFound { .. } | FilesystemError::VersionMismatch { .. }) => {
                Ok(())
            }
            Err(error) => Err(invalid_config(error)),
        }
    }
}

async fn is_abandoned(
    filesystem: &dyn RootFilesystem,
    path: &VirtualPath,
    sighting: &Sighting,
    guard: Option<&ProcessGuard>,
) -> Result<bool, RebornBuildError> {
    let unchanged_for = sighting.since.elapsed();
    if let Some(record) = parse_record(&sighting.entry) {
        let abandoned_after = match guard {
            Some(ProcessGuard { locked: Some(_) }) => Duration::ZERO,
            // A holder on disk does not renew its entry.
            Some(ProcessGuard { locked: None }) => SILENT_ABANDONED_AFTER,
            None => ABANDONED_AFTER,
        };
        return Ok(unchanged_for >= abandoned_after || is_past_wall_age(record.renewed_at.into()));
    }
    if unchanged_for >= SILENT_ABANDONED_AFTER {
        return Ok(true);
    }
    // The body carries no usable time, but the backend knows when it was written.
    match filesystem.stat(path).await {
        Ok(stat) => Ok(stat.modified.is_some_and(is_past_wall_age)),
        Err(FilesystemError::NotFound { .. }) => Ok(false),
        Err(error) => Err(invalid_config(error)),
    }
}

/// A time in the future is a clock that disagrees, not an old lock.
fn is_past_wall_age(written: SystemTime) -> bool {
    SystemTime::now()
        .duration_since(written)
        .is_ok_and(|age| age >= ABANDONED_WALL_AGE)
}

/// `None` for any other format, the debug-printed `Instant` included.
fn parse_record(entry: &VersionedEntry) -> Option<LockRecord> {
    serde_json::from_slice::<LockRecord>(&entry.entry.body)
        .ok()
        .filter(|record| record.format == LOCK_FORMAT)
}

fn lock_entry(owner: &str) -> Result<Entry, RebornBuildError> {
    let record = LockRecord {
        format: LOCK_FORMAT,
        owner: owner.to_string(),
        renewed_at: Utc::now(),
    };
    serde_json::to_vec(&record)
        .map(Entry::bytes)
        .map_err(invalid_config)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use ironclaw_filesystem::InMemoryBackend;

    use super::super::{
        ensure_bundled_reborn_skills_installed, ensure_bundled_reborn_skills_installed_in,
    };
    use super::*;

    const OLD_FORMAT_BODY: &[u8] = b"Instant { tv_sec: 81234, tv_nsec: 567890123 }";

    fn root() -> VirtualPath {
        VirtualPath::new("/system/skills").expect("skill root")
    }

    fn lock_path() -> VirtualPath {
        child_path(&root(), LOCK_FILE).expect("lock path")
    }

    fn record_body(renewed_at: DateTime<Utc>) -> Vec<u8> {
        serde_json::to_vec(&LockRecord {
            format: LOCK_FORMAT,
            owner: "a-process-that-died".to_string(),
            renewed_at,
        })
        .expect("lock record")
    }

    /// Install over a lock entry that nobody touches; how long it waited.
    async fn install_over(body: Vec<u8>) -> Duration {
        let filesystem = InMemoryBackend::new();
        filesystem
            .put(&lock_path(), Entry::bytes(body), CasExpectation::Absent)
            .await
            .expect("abandoned lock");
        let started_at = Instant::now();
        ensure_bundled_reborn_skills_installed_in(&filesystem, &root())
            .await
            .expect("an abandoned lock must not fail the start");
        assert!(
            filesystem
                .get(&lock_path())
                .await
                .expect("read lock")
                .is_none(),
            "the lock is released after the install"
        );
        let skill = child_path(&root(), "coding/SKILL.md").expect("skill path");
        assert!(filesystem.get(&skill).await.expect("read skill").is_some());
        started_at.elapsed()
    }

    #[tokio::test(start_paused = true)]
    async fn database_start_takes_over_an_abandoned_old_format_lock() {
        let waited = install_over(OLD_FORMAT_BODY.to_vec()).await;

        assert!(waited >= SILENT_ABANDONED_AFTER, "{waited:?}");
        assert!(waited < ACQUIRE_TIMEOUT, "{waited:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn database_start_takes_over_an_abandoned_new_format_lock() {
        let fresh = install_over(record_body(Utc::now())).await;
        assert!(fresh >= ABANDONED_AFTER, "{fresh:?}");
        assert!(fresh < ABANDONED_AFTER + RENEW_EVERY, "{fresh:?}");

        let old = install_over(record_body(Utc::now() - chrono::Duration::hours(1))).await;
        assert!(old < RETRY, "an old lock needs no wait: {old:?}");

        let ahead = install_over(record_body(Utc::now() + chrono::Duration::hours(1))).await;
        assert!(ahead < ACQUIRE_TIMEOUT, "{ahead:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_renewed_database_lock_is_respected_past_the_abandoned_age() {
        let filesystem = InMemoryBackend::new();
        let root = root();
        let mut holder = InstallLock::acquire(&filesystem, &root, None)
            .await
            .expect("first holder");
        let started_at = Instant::now();
        let waiter = InstallLock::acquire(&filesystem, &root, None);
        tokio::pin!(waiter);

        while started_at.elapsed() < ABANDONED_AFTER * 3 {
            tokio::select! {
                _ = &mut waiter => panic!("a live lock was taken over"),
                () = sleep(RENEW_EVERY) => holder
                    .renew_if_due(&filesystem)
                    .await
                    .expect("the holder keeps its lock"),
            }
        }

        holder.release(&filesystem).await.expect("release");
        waiter
            .await
            .expect("the waiter gets the lock after the release");
    }

    #[tokio::test(start_paused = true)]
    async fn a_replaced_holder_stops_and_leaves_its_successors_lock() {
        let filesystem = InMemoryBackend::new();
        let mut slow = InstallLock::acquire(&filesystem, &root(), None)
            .await
            .expect("slow holder");
        let successor = InstallLock::acquire(&filesystem, &root(), None)
            .await
            .expect("a silent holder is replaced");

        assert!(slow.renew_if_due(&filesystem).await.is_err());
        slow.release(&filesystem).await.expect("release");

        let current = filesystem
            .get(&lock_path())
            .await
            .expect("read lock")
            .expect("the successor's lock is still there");
        let record = parse_record(&current).expect("lock record");
        assert_eq!(record.owner, successor.owner);
        successor.release(&filesystem).await.expect("release");
        assert!(
            filesystem
                .get(&lock_path())
                .await
                .expect("read lock")
                .is_none()
        );
    }

    #[tokio::test(start_paused = true)]
    async fn without_file_locks_a_disk_start_waits_before_it_takes_over() {
        let filesystem = InMemoryBackend::new();
        filesystem
            .put(
                &lock_path(),
                Entry::bytes(record_body(Utc::now())),
                CasExpectation::Absent,
            )
            .await
            .expect("abandoned lock");
        let started_at = Instant::now();

        let lock = InstallLock::acquire(&filesystem, &root(), Some(ProcessGuard { locked: None }))
            .await
            .expect("an abandoned lock must not fail the start");

        let waited = started_at.elapsed();
        assert!(waited >= SILENT_ABANDONED_AFTER, "{waited:?}");
        assert!(waited < ACQUIRE_TIMEOUT, "{waited:?}");
        lock.release(&filesystem).await.expect("release");
    }

    fn disk_lock(storage_root: &Path, body: &[u8]) -> PathBuf {
        let skills = storage_root.join("system/skills");
        std::fs::create_dir_all(&skills).expect("skill root");
        let lock = skills.join(LOCK_FILE);
        std::fs::write(&lock, body).expect("write lock");
        lock
    }

    /// Whether an install on disk finishes well before any waiting period.
    async fn installs_at_once(storage_root: &Path) -> bool {
        match tokio::time::timeout(
            ABANDONED_AFTER / 2,
            ensure_bundled_reborn_skills_installed(storage_root),
        )
        .await
        {
            Ok(result) => {
                result.expect("install");
                true
            }
            Err(_) => false,
        }
    }

    #[tokio::test]
    async fn disk_start_replaces_a_crashed_starts_lock_at_once() {
        let dir = tempfile::tempdir().expect("tempdir");
        let lock = disk_lock(dir.path(), &record_body(Utc::now()));

        assert!(installs_at_once(dir.path()).await);
        assert!(!lock.exists());
    }

    #[tokio::test]
    async fn disk_start_replaces_an_old_format_lock_once_its_file_is_old() {
        let dir = tempfile::tempdir().expect("tempdir");
        let lock = disk_lock(dir.path(), OLD_FORMAT_BODY);

        // Just written: an older release may be installing right now.
        let waiting = tokio::time::timeout(
            Duration::from_millis(500),
            ensure_bundled_reborn_skills_installed(dir.path()),
        )
        .await;
        assert!(waiting.is_err(), "a fresh old-format lock is respected");
        assert_eq!(std::fs::read(&lock).expect("read lock"), OLD_FORMAT_BODY);

        File::options()
            .write(true)
            .open(&lock)
            .and_then(|file| file.set_modified(SystemTime::now() - ABANDONED_WALL_AGE * 2))
            .expect("age the lock");
        assert!(installs_at_once(dir.path()).await);
        assert!(!lock.exists());
    }

    #[tokio::test]
    async fn disk_start_waits_for_a_live_guard() {
        let dir = tempfile::tempdir().expect("tempdir");
        let lock = disk_lock(dir.path(), &record_body(Utc::now()));
        let before = std::fs::read(&lock).expect("read lock");
        let guard = ProcessGuard::acquire(dir.path())
            .await
            .expect("live holder");

        let waiting = tokio::time::timeout(
            Duration::from_millis(500),
            ensure_bundled_reborn_skills_installed(dir.path()),
        )
        .await;
        assert!(waiting.is_err(), "a live holder is respected");
        assert_eq!(std::fs::read(&lock).expect("read lock"), before);

        drop(guard);
        assert!(installs_at_once(dir.path()).await);
    }
}
