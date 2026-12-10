//! Read-only queries over agy's own session logs through the system
//! `sqlite3` tool rather than a linked driver (the persistence driver cone
//! stays where `reborn_persistence_driver_boundary.rs` allows it). A failed
//! query keeps `sqlite3`'s own words, so a locked log, a schema agy changed
//! and a corrupt file read differently in the debug log.

use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio::process::Command;

/// One `sqlite3` read, output included.
const QUERY_TIMEOUT: Duration = Duration::from_secs(5);
/// The most of `sqlite3`'s stderr an error keeps.
const MAX_STDERR: usize = 512;

/// Why a query gave no rows.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum QueryError {
    #[error("no sqlite3 on this host")]
    NoTool,
    #[error("sqlite3 did not start: {0}")]
    Spawn(String),
    #[error("sqlite3 timed out")]
    Timeout,
    /// `sqlite3`'s exit status and stderr: `database is locked`, `no such
    /// table: steps`, `file is not a database`, ...
    #[error("sqlite3 failed ({status}): {stderr}")]
    Failed { status: String, stderr: String },
    #[error("sqlite3 output is not UTF-8")]
    Output,
}

/// The system `sqlite3`, if any.
pub(crate) fn tool() -> Option<PathBuf> {
    let system = PathBuf::from("/usr/bin/sqlite3");
    if system.is_file() {
        return Some(system);
    }
    let home = std::env::var_os("HOME").map(PathBuf::from)?;
    crate::rpc::find_on_path(&home, "sqlite3")
}

/// What `sqlite3` opens. agy checkpoints and deletes a conversation's
/// `-wal` and `-shm` when it closes it, and a WAL-mode store without them
/// cannot be opened read-only (SQLite would have to create them: "unable to
/// open database file (14)"). Without a `-wal` the main file holds every
/// row, so it is opened `immutable`. `ironclaw_usage`'s history reader opens
/// the same stores the same way (peer crates, so each keeps its own copy).
fn open_target(db: &Path) -> std::ffi::OsString {
    let mut wal = db.as_os_str().to_owned();
    wal.push("-wal");
    if Path::new(&wal).exists() {
        return db.as_os_str().to_owned();
    }
    let mut uri = String::from("file:");
    for c in db.to_string_lossy().chars() {
        match c {
            '%' => uri.push_str("%25"),
            '?' => uri.push_str("%3F"),
            '#' => uri.push_str("%23"),
            c => uri.push(c),
        }
    }
    uri.push_str("?immutable=1");
    uri.into()
}

/// Run one read-only query, bounded.
pub(crate) async fn query(db: &Path, sql: &str) -> Result<String, QueryError> {
    let tool = tool().ok_or(QueryError::NoTool)?;
    let run = Command::new(tool)
        .args(["-readonly", "-batch", "-noheader", "-separator", "|"])
        .args(["-cmd", ".timeout 100"])
        .arg(open_target(db))
        .arg(sql)
        .env_clear()
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .output();
    let out = tokio::time::timeout(QUERY_TIMEOUT, run)
        .await
        .map_err(|_elapsed| QueryError::Timeout)?
        .map_err(|e| QueryError::Spawn(e.kind().to_string()))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let stderr = stderr.trim();
        let cut = (0..=MAX_STDERR.min(stderr.len()))
            .rev()
            .find(|i| stderr.is_char_boundary(*i))
            .unwrap_or(0);
        return Err(QueryError::Failed {
            status: out.status.to_string(),
            stderr: stderr[..cut].to_string(),
        });
    }
    String::from_utf8(out.stdout).map_err(|_| QueryError::Output)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Lock contention, a changed schema and a corrupt file stay apart.
    #[tokio::test]
    async fn failures_keep_sqlite_words() {
        let Some(sqlite) = tool() else {
            return; // no sqlite3 on this host
        };
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("s.db");
        assert!(
            std::process::Command::new(&sqlite)
                .arg(&db)
                .arg("CREATE TABLE other (x);")
                .status()
                .unwrap()
                .success()
        );
        let schema = query(&db, "SELECT max(idx) FROM steps;").await.unwrap_err();
        assert!(
            matches!(&schema, QueryError::Failed { stderr, .. } if stderr.contains("no such table")),
            "{schema:?}"
        );
        // agy's closed conversation: WAL mode, side files deleted.
        let closed = dir.path().join("closed #1.db");
        assert!(
            std::process::Command::new(&sqlite)
                .arg(&closed)
                .arg("PRAGMA journal_mode=WAL; CREATE TABLE steps (idx); INSERT INTO steps VALUES (3);")
                .status()
                .unwrap()
                .success()
        );
        for side in ["-wal", "-shm"] {
            let mut path = closed.as_os_str().to_owned();
            path.push(side);
            // silent-ok: the CLI may have removed it already.
            let _removed = std::fs::remove_file(path);
        }
        assert_eq!(
            query(&closed, "SELECT max(idx) FROM steps;")
                .await
                .unwrap()
                .trim(),
            "3"
        );

        let junk = dir.path().join("junk.db");
        std::fs::write(&junk, vec![7u8; 4096]).unwrap();
        let corrupt = query(&junk, "SELECT 1 FROM steps;").await.unwrap_err();
        assert!(
            matches!(&corrupt, QueryError::Failed { stderr, .. } if stderr.contains("not a database")),
            "{corrupt:?}"
        );
    }
}
