//! Folders the person told ZLO to trust, noted where Claude Code keeps its
//! own answers (`projects["<repository>"].hasTrustDialogAccepted` in its
//! login file, the way its documentation gives for doing it by hand), so a
//! hosted run does not stop at a question already answered in ZLO.

use std::io::{Error, ErrorKind, Write as _};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use serde_json::{Map, Value};

/// How old a lock another program left behind is.
const STALE: Duration = Duration::from_secs(10);
const WAIT: Duration = Duration::from_secs(8);
const ACCEPTED: &str = "hasTrustDialogAccepted";

/// Claude Code's own lock on its login file: a folder beside it.
struct Lock(PathBuf);

impl Lock {
    fn take(file: &Path) -> std::io::Result<Self> {
        let mut name = file.as_os_str().to_owned();
        name.push(".lock");
        let lock = PathBuf::from(name);
        let since = Instant::now();
        loop {
            match std::fs::create_dir(&lock) {
                Ok(()) => return Ok(Self(lock)),
                Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
            let left = std::fs::metadata(&lock)
                .and_then(|m| m.modified())
                .is_ok_and(|at| {
                    SystemTime::now()
                        .duration_since(at)
                        .is_ok_and(|d| d > STALE)
                });
            if left {
                // Whoever made it is gone; a loser of this race just waits.
                if let Err(error) = std::fs::remove_dir(&lock) {
                    tracing::debug!(%error, "stale claude lock already gone");
                }
            } else if since.elapsed() > WAIT {
                return Err(Error::new(ErrorKind::TimedOut, "Claude Code is busy"));
            } else {
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_dir(&self.0) {
            tracing::debug!(%error, "claude lock already gone");
        }
    }
}

fn accepted(login: &Value, folder: &str) -> bool {
    login["projects"][folder][ACCEPTED] == true
}

/// Note `folders` as trusted in the login file. Everything else in it stays.
/// Blocking.
pub(crate) fn trust(login_file: &Path, folders: &[&Path]) -> std::io::Result<()> {
    let file = std::fs::canonicalize(login_file)?;
    let names: Vec<&str> = folders
        .iter()
        .map(|f| {
            f.to_str()
                .ok_or_else(|| Error::from(ErrorKind::InvalidInput))
        })
        .collect::<Result<_, _>>()?;
    let _lock = Lock::take(&file)?;
    let mut login: Value = serde_json::from_slice(&std::fs::read(&file)?)?;
    if names.iter().all(|name| accepted(&login, name)) {
        return Ok(());
    }
    let odd = || Error::from(ErrorKind::InvalidData);
    let root = login.as_object_mut().ok_or_else(odd)?;
    let projects = root
        .entry("projects")
        .or_insert_with(|| Value::Object(Map::new()))
        .as_object_mut()
        .ok_or_else(odd)?;
    for name in names {
        projects
            .entry(name)
            .or_insert_with(|| Value::Object(Map::new()))
            .as_object_mut()
            .ok_or_else(odd)?
            .insert(ACCEPTED.into(), Value::Bool(true));
    }
    let next = file.with_extension(format!("json.{}", uuid::Uuid::new_v4().simple()));
    let mut options = std::fs::OpenOptions::new();
    options.create_new(true).write(true);
    ironclaw_host_os::file::private(&mut options);
    let written = options.open(&next).and_then(|mut out| {
        out.write_all(&serde_json::to_vec_pretty(&login)?)?;
        out.sync_all()?;
        std::fs::rename(&next, &file)
    });
    if written.is_err()
        && let Err(error) = std::fs::remove_file(&next)
    {
        tracing::debug!(%error, "no unfinished login file to remove");
    }
    written
}
