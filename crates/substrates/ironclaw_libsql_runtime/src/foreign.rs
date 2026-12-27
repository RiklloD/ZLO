//! Read-only access to a SQLite file another program owns (a coding CLI's
//! conversation store). In process, so it needs no `sqlite3` on the host.
//!
//! Such a store is never written, pooled or kept open: one connection, one
//! reading, a short wait for the owner's lock and an overall time limit.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use thiserror::Error;

/// SQLite's `SQLITE_CANTOPEN`.
const CANNOT_OPEN: std::ffi::c_int = 14;

#[derive(Debug, Error)]
pub enum ForeignReadError {
    #[error("store could not be read: {0}")]
    Database(#[from] libsql::Error),
    #[error("reading the store took too long")]
    Timeout,
}

/// One reading of another program's store. SQLite works on the calling
/// thread: open and read it on a blocking one.
pub struct ForeignStore {
    connection: libsql::Connection,
    path: PathBuf,
    immutable: bool,
    deadline: Instant,
}

impl ForeignStore {
    /// Opens `path` read-only; every read must end within `limit` from now.
    ///
    /// The owner may delete a WAL-mode store's `-wal` and `-shm` when it
    /// closes it, and SQLite cannot open such a store read-only (it would
    /// have to create them). With no `-wal` the main file holds every row, so
    /// it is read `immutable`, and only after a normal open failed that way.
    pub async fn open(path: &Path, limit: Duration) -> Result<Self, ForeignReadError> {
        let deadline = Instant::now() + limit;
        let (connection, immutable) = match connect(path).await {
            Err(error) if cannot_open(&error) && !wal_path(path).exists() => {
                (connect(Path::new(&immutable_uri(path))).await?, true)
            }
            opened => (opened?, false),
        };
        Ok(Self {
            connection,
            path: path.to_path_buf(),
            immutable,
            deadline,
        })
    }

    /// Hands each row of `sql` to `on_row` as it is read, so a store's blobs
    /// are never held whole.
    pub async fn read<E>(
        &self,
        sql: &str,
        mut on_row: impl FnMut(&libsql::Row) -> Result<(), E>,
        failed: impl Fn(ForeignReadError) -> E,
    ) -> Result<(), E> {
        let mut rows = self
            .connection
            .query(sql, ())
            .await
            .map_err(|e| failed(e.into()))?;
        while let Some(row) = rows.next().await.map_err(|e| failed(e.into()))? {
            if Instant::now() > self.deadline {
                return Err(failed(ForeignReadError::Timeout));
            }
            on_row(&row)?;
        }
        Ok(())
    }

    /// Its owner opened the store again while it was read `immutable`: what
    /// was read may be older than its new `-wal`.
    pub fn reopened(&self) -> bool {
        self.immutable && wal_path(&self.path).exists()
    }
}

async fn connect(path: &Path) -> Result<libsql::Connection, libsql::Error> {
    let connection = libsql::Builder::new_local(path)
        .flags(libsql::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .build()
        .await?
        .connect()?;
    connection.busy_timeout(Duration::from_millis(100))?;
    // SQLite opens lazily: this is what fails for a store it cannot read.
    connection
        .query("SELECT count(*) FROM sqlite_master", ())
        .await?
        .next()
        .await?;
    Ok(connection)
}

fn cannot_open(error: &libsql::Error) -> bool {
    matches!(error, libsql::Error::SqliteFailure(code, _) if code & 0xff == CANNOT_OPEN)
}

fn wal_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push("-wal");
    PathBuf::from(name)
}

fn immutable_uri(path: &Path) -> String {
    let mut uri = String::from("file:");
    for c in path.to_string_lossy().chars() {
        match c {
            '%' => uri.push_str("%25"),
            '?' => uri.push_str("%3F"),
            '#' => uri.push_str("%23"),
            c => uri.push(c),
        }
    }
    uri.push_str("?immutable=1");
    uri
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMIT: Duration = Duration::from_secs(10);

    async fn values(store: &ForeignStore) -> Vec<i64> {
        let mut out = Vec::new();
        store
            .read(
                "SELECT x FROM t ORDER BY x",
                |row| {
                    out.push(row.get::<i64>(0)?);
                    Ok::<_, ForeignReadError>(())
                },
                |error| error,
            )
            .await
            .unwrap();
        out
    }

    #[tokio::test]
    async fn a_store_reads_while_its_owner_writes_and_after_it_closed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("50% #1?.db");
        let owner = libsql::Builder::new_local(&path)
            .build()
            .await
            .unwrap()
            .connect()
            .unwrap();
        owner
            .execute_batch(
                "PRAGMA journal_mode = WAL; CREATE TABLE t (x INTEGER); INSERT INTO t VALUES (1);",
            )
            .await
            .unwrap();
        let live = ForeignStore::open(&path, LIMIT).await.unwrap();
        assert_eq!(values(&live).await, [1], "rows still in the -wal are read");
        assert!(live.connection.execute("DELETE FROM t", ()).await.is_err());
        drop(live);
        drop(owner);

        for suffix in ["-wal", "-shm"] {
            let mut side = path.as_os_str().to_owned();
            side.push(suffix);
            assert!(!Path::new(&side).exists(), "the owner cleaned up {suffix}");
        }
        let closed = ForeignStore::open(&path, LIMIT).await.unwrap();
        assert_eq!(values(&closed).await, [1]);
        assert!(!closed.reopened());
    }

    #[tokio::test]
    async fn a_missing_or_foreign_file_is_an_error_and_is_not_created() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("none.db");
        assert!(ForeignStore::open(&missing, LIMIT).await.is_err());
        assert!(!missing.exists());
        let text = dir.path().join("text.db");
        std::fs::write(&text, "not a sqlite database").unwrap();
        assert!(ForeignStore::open(&text, LIMIT).await.is_err());
    }
}
