//! Proof that a worker's process has ended (`crate::supervisor`).
//!
//! A lease only says when its worker was last heard of, so recovering it by
//! time has to wait until even a starved worker would have spoken. Where the
//! journal lives on this computer the operating system knows better: every
//! worker holds an exclusive lock on a file named after itself for as long as
//! its process lives. The kernel lets go of the lock when the process is gone,
//! however it went (crash, out of memory, power loss), and never earlier, so a
//! file whose lock is free names a worker that cannot write any more. A
//! stopped or starved process keeps its lock.
//!
//! No process ID is involved, so a reused one cannot mislead.
//!
//! What cannot be proven falls back to the lease:
//!
//! * a worker without a file (an older build, a failed registration);
//! * a folder two kernels can reach (a network share, a folder shared into a
//!   virtual machine), where one may not see the other's locks: nothing is
//!   locked or reported unless [`one_kernel_only`] knows the file system;
//! * a copied or moved data folder, or a disk put into another computer: the
//!   file there is not the one the worker locked. Each file says which one it
//!   is ([`seal`]), and one that says something else proves nothing.
//!
//! All functions block; the supervisor calls them off the async threads.

use std::{
    fs::{File, OpenOptions, TryLockError},
    io::{self, Read, Write},
    mem::ManuallyDrop,
    path::{Path, PathBuf},
    sync::OnceLock,
};

use ironclaw_host_api::ids::ProcessId;

use crate::ProcessWorkerId;

/// The lock this process holds for one of its workers.
///
/// Dropping it does not unlock: a supervisor that was torn down without
/// [`Self::release`] may still have work under way in this process, so the
/// lock then stays until the process ends.
#[derive(Debug)]
pub(crate) struct WorkerLock {
    path: PathBuf,
    file: ManuallyDrop<File>,
}

impl WorkerLock {
    /// Lock `worker`'s file in `dir`, before the worker claims anything.
    /// `Ok(None)` where a lock would prove nothing.
    pub(crate) fn take(dir: &Path, worker: &ProcessWorkerId) -> io::Result<Option<Self>> {
        std::fs::create_dir_all(dir)?;
        if !one_kernel_only(dir)? {
            return Ok(None);
        }
        // Locked and sealed under another name first: under its own name the
        // file is never seen unlocked while this process lives.
        let path = dir.join(worker.as_str());
        let unnamed = dir.join(format!("{}.new", worker.as_str()));
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&unnamed)?;
        file.try_lock()?;
        let Some(seal) = seal(&path, &file)? else {
            std::fs::remove_file(&unnamed)?;
            return Ok(None);
        };
        file.write_all(seal.as_bytes())?;
        // Or a power cut could leave the name without the seal.
        file.sync_data()?;
        std::fs::rename(&unnamed, &path)?;
        Ok(Some(Self {
            path,
            file: ManuallyDrop::new(file),
        }))
    }

    /// The worker has stopped, with nothing of it running on: its leases are
    /// handed back, and what could not be handed back runs out by time.
    pub(crate) fn release(self) -> io::Result<()> {
        // The name goes first, so nobody sees the file unlocked.
        std::fs::remove_file(&self.path)?;
        drop(ManuallyDrop::into_inner(self.file));
        Ok(())
    }
}

/// A worker whose process has ended. Holds its lock, so that one recovering
/// process at a time deals with it.
#[derive(Debug)]
pub(crate) struct EndedWorker {
    pub(crate) worker_id: ProcessWorkerId,
    path: PathBuf,
    _file: File,
}

impl EndedWorker {
    /// Nothing is leased to it any more: its file has served.
    pub(crate) fn forget(self) -> io::Result<()> {
        std::fs::remove_file(&self.path)
    }
}

/// The workers in `dir` whose process has ended.
pub(crate) fn ended_workers(dir: &Path) -> io::Result<Vec<EndedWorker>> {
    if !one_kernel_only(dir)? {
        return Ok(Vec::new());
    }
    let mut ended = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(worker_id) = name
            .to_str()
            .filter(|name| ProcessId::parse(name).is_ok())
            .map(ProcessWorkerId::from_trusted)
        else {
            continue;
        };
        let path = entry.path();
        let mut file = match OpenOptions::new().read(true).write(true).open(&path) {
            Ok(file) => file,
            // Released or forgotten since the folder was read.
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        match file.try_lock() {
            Ok(()) => {
                let mut said = String::new();
                file.read_to_string(&mut said)?;
                if seal(&path, &file)?.is_some_and(|seal| seal == said) {
                    ended.push(EndedWorker {
                        worker_id,
                        path,
                        _file: file,
                    });
                }
            }
            Err(TryLockError::WouldBlock) => {}
            Err(TryLockError::Error(error)) => return Err(error),
        }
    }
    Ok(ended)
}

/// What names this very file: the computer, the path, and the file's number,
/// which a copy does not keep. `Ok(None)` where the computer has no ID.
fn seal(path: &Path, file: &File) -> io::Result<Option<String>> {
    let Some(computer) = computer_id() else {
        return Ok(None);
    };
    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
        return Ok(None);
    };
    let mut hasher = blake3::Hasher::new();
    hasher.update(computer.as_bytes());
    hasher.update(b"\0");
    hasher.update(
        ironclaw_host_os::file::real_path(dir)?
            .join(name)
            .as_os_str()
            .as_encoded_bytes(),
    );
    hasher.update(b"\0");
    // Without the device: Linux may number the same disk anew at each start.
    #[cfg(unix)]
    hasher.update(&std::os::unix::fs::MetadataExt::ino(&file.metadata()?).to_le_bytes());
    #[cfg(not(unix))]
    hasher.update(ironclaw_host_os::file::identity(file)?.as_bytes());
    Ok(Some(hasher.finalize().to_hex().to_string()))
}

/// The ID the system gave this computer. It leaves this process only hashed.
fn computer_id() -> Option<&'static str> {
    static ID: OnceLock<Option<String>> = OnceLock::new();
    ID.get_or_init(|| {
        let id = read_computer_id().unwrap_or_else(|error| {
            tracing::debug!(%error, "this computer's ID could not be read");
            String::new()
        });
        let id = id.trim();
        (id.len() >= 32).then(|| id.to_string())
    })
    .as_deref()
}

#[cfg(target_os = "linux")]
fn read_computer_id() -> io::Result<String> {
    std::fs::read_to_string("/etc/machine-id")
}

#[cfg(target_os = "macos")]
fn read_computer_id() -> io::Result<String> {
    let out = std::process::Command::new("/usr/sbin/sysctl")
        .args(["-n", "kern.uuid"])
        .output()?;
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

#[cfg(windows)]
fn read_computer_id() -> io::Result<String> {
    ironclaw_host_os::machine_guid()
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn read_computer_id() -> io::Result<String> {
    Ok(String::new())
}

/// Whether `dir` is on a file system that only one running kernel can have
/// mounted, so that every process able to reach it sees the same locks. An
/// allow list: what is not known here is recovered by time, as before.
#[cfg(target_os = "linux")]
fn one_kernel_only(dir: &Path) -> io::Result<bool> {
    // `statfs(2)` magic numbers: ext2/3/4, XFS, Btrfs, F2FS, bcachefs, ZFS, tmpfs.
    const LOCAL: [u32; 7] = [
        0xEF53,
        0x5846_5342,
        0x9123_683E,
        0xF2F5_2010,
        0xCA45_1A4E,
        0x2FC1_2FC1,
        0x0102_1994,
    ];
    // The field's width and sign differ by architecture and C library; the
    // numbers are 32 bits wide.
    #[allow(clippy::unnecessary_cast)]
    let kind = nix::sys::statfs::statfs(dir)?.filesystem_type().0 as u32;
    Ok(LOCAL.contains(&kind))
}

#[cfg(target_os = "macos")]
fn one_kernel_only(dir: &Path) -> io::Result<bool> {
    use nix::mount::MntFlags;
    let flags = nix::sys::statfs::statfs(dir)?.flags();
    Ok(flags.contains(MntFlags::MNT_LOCAL))
}

#[cfg(windows)]
fn one_kernel_only(dir: &Path) -> io::Result<bool> {
    ironclaw_host_os::file::on_own_disk(dir)
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn one_kernel_only(_dir: &Path) -> io::Result<bool> {
    Ok(false)
}

/// What a worker whose process is gone leaves in `dir`.
#[cfg(all(test, any(target_os = "linux", windows)))]
pub(crate) fn leave_ended_worker(dir: &Path, worker: &ProcessWorkerId) {
    let lock = WorkerLock::take(dir, worker)
        .expect("take")
        .expect("a local folder and a computer with an ID");
    drop(ManuallyDrop::into_inner(lock.file));
}

#[cfg(all(test, any(target_os = "linux", windows)))]
mod tests {
    use super::*;

    fn worker() -> ProcessWorkerId {
        ProcessWorkerId::from_trusted(ProcessId::new().to_string())
    }

    fn ended(dir: &Path) -> Vec<ProcessWorkerId> {
        ended_workers(dir)
            .expect("folder is readable")
            .into_iter()
            .map(|ended| ended.worker_id)
            .collect()
    }

    #[test]
    fn a_worker_is_ended_only_once_its_lock_is_free() {
        let dir = tempfile::tempdir().expect("temp dir");
        assert!(one_kernel_only(dir.path()).expect("statfs"));
        let (live, dead, torn_down, stopped) = (worker(), worker(), worker(), worker());

        let live_lock = WorkerLock::take(dir.path(), &live).expect("take");
        assert!(live_lock.is_some());
        leave_ended_worker(dir.path(), &dead);
        // Torn down without a clean stop: not proven ended while we live.
        drop(WorkerLock::take(dir.path(), &torn_down).expect("take"));
        // Stopped cleanly: gives its leases back itself, leaves no file.
        WorkerLock::take(dir.path(), &stopped)
            .expect("take")
            .expect("a local folder")
            .release()
            .expect("release");
        // Not a worker of ours.
        std::fs::write(dir.path().join("notes.txt"), "").expect("other file");

        assert_eq!(ended(dir.path()), vec![dead]);
        for worker in ended_workers(dir.path()).expect("folder is readable") {
            assert!(
                ended(dir.path()).is_empty(),
                "one process at a time deals with an ended worker"
            );
            worker.forget().expect("forget");
        }
        assert!(ended(dir.path()).is_empty());
        assert!(dir.path().join("notes.txt").exists());
    }

    /// The live worker's lock does not travel with a copy of its data folder,
    /// so the free lock there must not pass for its end.
    #[test]
    fn a_copied_or_moved_folder_proves_nothing() {
        let home = tempfile::tempdir().expect("temp dir");
        let (first, second) = (home.path().join("first"), home.path().join("second"));
        let worker = worker();
        leave_ended_worker(&first, &worker);
        std::fs::create_dir(&second).expect("second folder");
        std::fs::copy(first.join(worker.as_str()), second.join(worker.as_str())).expect("copy");
        assert!(ended(&second).is_empty(), "a copy elsewhere");
        assert_eq!(ended(&first), vec![worker.clone()]);

        // The copy put where the first was: right path, wrong file.
        std::fs::rename(&first, home.path().join("third")).expect("move");
        assert!(ended(&home.path().join("third")).is_empty(), "moved");
        std::fs::rename(&second, &first).expect("move");
        assert!(ended(&first).is_empty(), "a copy in its place");

        std::fs::write(first.join(worker.as_str()), "").expect("empty file");
        assert!(ended(&first).is_empty(), "no seal");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_folder_another_kernel_could_share_proves_nothing() {
        // procfs stands in for a file system that is not on the list.
        assert!(!one_kernel_only(Path::new("/proc")).expect("statfs"));
        assert!(ended(Path::new("/proc")).is_empty());
    }
}
