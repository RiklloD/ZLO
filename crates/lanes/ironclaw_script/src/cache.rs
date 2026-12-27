//! The folders a build works in.
//!
//! ```text
//! <cache>/programs/<key>        finished programs, at most 512 MB, last used kept
//! <cache>/slots/<n>/lock        held while a build uses the slot
//! <cache>/slots/<n>/stamp       the SDK and compiler the slot was made for
//! <cache>/slots/<n>/work/       the Blood workspace, with the script in it
//! <cache>/slots/<n>/store/      the compiler's store: what keeps a build short
//! <cache>/slots/<n>/tmp/ out/   the compiler's and the linker's files
//! <cache>/blood/                the compiler's own cache of objects
//! <cache>/run/                  the empty folders programs run in
//! ```

use std::fs::{self, File, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use ironclaw_host_api::script::ScriptError;
use ironclaw_host_os::program::file_name;

use crate::sdk;

const MAX_PROGRAM_BYTES: u64 = 512 * 1024 * 1024;
/// A program used this recently may be about to start.
const IN_USE: Duration = Duration::from_secs(60);

/// A failure of the runner's own, told without a path.
pub(crate) fn internal(what: &str, error: &dyn std::fmt::Display) -> ScriptError {
    tracing::debug!(what, %error, "script runner failed");
    ScriptError::Internal {
        reason: format!("{what}: {error}"),
    }
}

/// Runs file work off the async threads.
pub(crate) async fn blocking<T: Send + 'static>(
    what: &'static str,
    work: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> Result<T, ScriptError> {
    match tokio::task::spawn_blocking(work).await {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(error)) => Err(internal(what, &error)),
        Err(error) => Err(internal(what, &error)),
    }
}

/// Whether the program is there; notes that it was used.
pub(crate) fn use_program(program: &Path) -> io::Result<bool> {
    let file = match File::open(program) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    if let Err(error) = file.set_modified(SystemTime::now()) {
        // Only the order in which old programs go depends on it.
        tracing::debug!(%error, "a cached script program could not be marked as used");
    }
    Ok(true)
}

/// Deletes the programs that were not used for longest until the rest fits.
pub(crate) fn prune_programs(folder: &Path) -> io::Result<()> {
    let mut programs = Vec::new();
    let mut total = 0u64;
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        let metadata = match entry.metadata() {
            Ok(metadata) => metadata,
            // Another ZLO pruned it just now.
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        if metadata.is_file() {
            total = total.saturating_add(metadata.len());
            programs.push((metadata.modified()?, metadata.len(), entry.path()));
        }
    }
    programs.sort_by_key(|(used, _, _)| *used);
    let now = SystemTime::now();
    for (used, size, path) in programs {
        // A time in the future (`Err`) counts as just now.
        let idle = now.duration_since(used).unwrap_or(Duration::ZERO);
        if total <= MAX_PROGRAM_BYTES || idle < IN_USE {
            break;
        }
        remove(fs::remove_file(&path))?;
        total = total.saturating_sub(size);
    }
    Ok(())
}

fn remove(result: io::Result<()>) -> io::Result<()> {
    match result {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

/// One place to build in. Two compilers on one store cancel each other, so
/// each slot has its own.
#[derive(Debug, Clone)]
pub(crate) struct SlotFolder {
    root: PathBuf,
}

impl SlotFolder {
    pub(crate) fn new(cache: &Path, index: usize) -> Self {
        Self {
            root: cache.join("slots").join(index.to_string()),
        }
    }

    pub(crate) fn work(&self) -> PathBuf {
        self.root.join("work")
    }

    pub(crate) fn store(&self) -> PathBuf {
        self.root.join("store")
    }

    pub(crate) fn tmp(&self) -> PathBuf {
        self.root.join("tmp")
    }

    pub(crate) fn output(&self) -> PathBuf {
        self.root.join("out").join(file_name("program"))
    }

    /// Take the slot from any other ZLO on this cache folder; `None` while
    /// one has it. Dropping the file gives it back.
    pub(crate) fn try_lock(&self) -> io::Result<Option<File>> {
        fs::create_dir_all(&self.root)?;
        let file = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.root.join("lock"))?;
        match file.try_lock() {
            Ok(()) => Ok(Some(file)),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(error)) => Err(error),
        }
    }

    /// Make the workspace ready with `script` in it. The SDK's files are
    /// written only when they are not this SDK's yet, so the store stays warm.
    pub(crate) fn prepare(&self, stamp: &str, script: &str) -> io::Result<()> {
        let stamp_file = self.root.join("stamp");
        let current = match fs::read_to_string(&stamp_file) {
            Ok(current) => current == stamp,
            Err(error) if error.kind() == io::ErrorKind::NotFound => false,
            Err(error) => return Err(error),
        };
        let work = self.work();
        if !current {
            remove(fs::remove_file(&stamp_file))?;
            remove(fs::remove_dir_all(&work))?;
            // A store belongs to the compiler that made it.
            self.forget_store()?;
            for file in sdk::FILES {
                write(&work.join(file.path), file.text)?;
            }
        }
        // What an earlier build left when it was cut.
        remove(fs::remove_dir_all(self.tmp()))?;
        fs::create_dir_all(self.tmp())?;
        fs::create_dir_all(self.root.join("out"))?;
        remove(fs::remove_file(self.output()))?;
        write(&work.join(sdk::SCRIPT_PATH), script)?;
        if !current {
            fs::write(&stamp_file, stamp)?;
        }
        Ok(())
    }

    pub(crate) fn forget_store(&self) -> io::Result<()> {
        remove(fs::remove_dir_all(self.store()))
    }
}

fn write(path: &Path, text: &str) -> io::Result<()> {
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder)?;
    }
    fs::write(path, text)
}
