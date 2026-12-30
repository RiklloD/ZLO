//! Read-only queries over agy's own session logs through the system
//! `sqlite3` tool rather than a linked driver (the persistence driver cone
//! stays where `reborn_persistence_driver_boundary.rs` allows it). A Linux
//! without `sqlite3` (Fedora installs none) reads them through the system
//! `python3`, whose standard library has SQLite. A failed query keeps
//! SQLite's own words, so a locked log, a schema agy changed and a corrupt
//! file read differently in the debug log.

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
    #[error("neither sqlite3 nor python3 on this host")]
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

/// The interpreter that stands in for a missing `sqlite3`. Linux only: on a
/// Mac this path is a stub that offers to install developer tools.
const PYTHON: &str = "/usr/bin/python3";
/// `sqlite3 -readonly -separator '|'` for that interpreter: argv is the
/// database URI and the statements; SQLite's own error goes to stderr.
const PYTHON_QUERY: &str = r#"import sqlite3, sys
try:
    db = sqlite3.connect(sys.argv[1], uri=True, timeout=0.1)
    part = ""
    for piece in sys.argv[2].split(";"):
        part += piece + ";"
        if not sqlite3.complete_statement(part):
            continue
        for row in db.execute(part):
            print("|".join("" if cell is None else str(cell) for cell in row))
        part = ""
except sqlite3.Error as error:
    sys.exit("Error: " + str(error))
"#;

/// The system program that reads SQLite, if any: `sqlite3`, else `python3`.
pub(crate) fn tool() -> Option<PathBuf> {
    let system = PathBuf::from("/usr/bin/sqlite3");
    if system.is_file() {
        return Some(system);
    }
    let home = std::env::var_os("HOME").map(PathBuf::from)?;
    crate::binaries::find(&home, "sqlite3").or_else(|| {
        let python = PathBuf::from(PYTHON);
        (cfg!(target_os = "linux") && python.is_file()).then_some(python)
    })
}

fn is_python(tool: &Path) -> bool {
    tool == Path::new(PYTHON)
}

/// `db` as an `immutable` URI. agy checkpoints and deletes a conversation's
/// `-wal` and `-shm` when it closes it, and a WAL-mode store without them
/// cannot be opened read-only ("unable to open database file", error 14:
/// SQLite would have to create them). With no `-wal` the main file holds
/// every row. `ironclaw_usage`'s history reader does the same (peer crates,
/// so each keeps its own copy).
fn immutable_uri(db: &Path) -> std::ffi::OsString {
    uri_of(db, "immutable=1")
}

fn uri_of(db: &Path, option: &str) -> std::ffi::OsString {
    let mut uri = String::from("file:");
    for c in db.to_string_lossy().chars() {
        match c {
            '%' => uri.push_str("%25"),
            '?' => uri.push_str("%3F"),
            '#' => uri.push_str("%23"),
            c => uri.push(c),
        }
    }
    uri.push('?');
    uri.push_str(option);
    uri.into()
}

fn sibling(db: &Path, suffix: &str) -> bool {
    let mut path = db.as_os_str().to_owned();
    path.push(suffix);
    Path::new(&path).exists()
}

/// Run one read-only query, bounded. A normal (locking) open comes first;
/// only a closed store that cannot be opened that way is read `immutable`,
/// and if agy reopens it meanwhile (a `-wal` appears) the read is redone
/// normally, so a live store is never read unlocked.
pub(crate) async fn query(db: &Path, sql: &str) -> Result<String, QueryError> {
    let tool = tool().ok_or(QueryError::NoTool)?;
    let plain = if is_python(&tool) {
        uri_of(db, "mode=ro")
    } else {
        db.as_os_str().to_owned()
    };
    match run(&tool, &plain, sql).await {
        Err(QueryError::Failed { stderr, .. })
            if stderr.contains("unable to open database file")
                && !sibling(db, "-wal")
                && !sibling(db, "-journal") =>
        {
            let read = run(&tool, &immutable_uri(db), sql).await;
            if sibling(db, "-wal") {
                return run(&tool, &plain, sql).await;
            }
            read
        }
        read => read,
    }
}

async fn run(tool: &Path, target: &std::ffi::OsStr, sql: &str) -> Result<String, QueryError> {
    let mut command = Command::new(tool);
    if is_python(tool) {
        command.args(["-I", "-S", "-c", PYTHON_QUERY]);
    } else {
        command
            .args(["-readonly", "-batch", "-noheader", "-separator", "|"])
            .args(["-cmd", ".timeout 100"]);
    }
    let run = command
        .arg(target)
        .arg(sql)
        .env_clear()
        .envs(ironclaw_host_os::program::system_env())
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

/// Run `statements` against a writable store a test makes.
#[cfg(test)]
pub(crate) fn test_sql(db: &Path, statements: &str) {
    let tool = tool().unwrap();
    let mut command = std::process::Command::new(&tool);
    if is_python(&tool) {
        let script = "import sqlite3, sys\n\
                      db = sqlite3.connect(sys.argv[1])\n\
                      db.executescript(sys.argv[2])\n\
                      db.close()";
        command.args(["-I", "-S", "-c", script]);
    }
    let out = command.arg(db).arg(statements).output().unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{statements}: {stderr}");
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Lock contention, a changed schema and a corrupt file stay apart.
    #[tokio::test]
    async fn failures_keep_sqlite_words() {
        if tool().is_none() {
            return; // nothing on this host reads SQLite
        }
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("s.db");
        test_sql(&db, "CREATE TABLE other (x);");
        // Several statements, a NULL cell and a `;` inside a literal.
        assert_eq!(
            query(&db, "SELECT 'a;b', NULL; SELECT 'M', 2;")
                .await
                .unwrap(),
            "a;b|\nM|2\n"
        );
        let schema = query(&db, "SELECT max(idx) FROM steps;").await.unwrap_err();
        assert!(
            matches!(&schema, QueryError::Failed { stderr, .. } if stderr.contains("no such table")),
            "{schema:?}"
        );
        // agy's closed conversation: WAL mode, side files deleted.
        let closed = dir.path().join("closed #1.db");
        test_sql(
            &closed,
            "PRAGMA journal_mode=WAL; CREATE TABLE steps (idx); INSERT INTO steps VALUES (3);",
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
