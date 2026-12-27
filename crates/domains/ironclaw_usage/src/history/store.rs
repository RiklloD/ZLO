//! What the readers of the CLIs' SQLite stores share: the port they read
//! through, when a store counts as unchanged, and where blocking reads run.
//!
//! No SQLite driver is linked here (`reborn_persistence_driver_boundary.rs`):
//! composition hands one in.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// One store's whole read.
pub(super) const READ_TIMEOUT: Duration = Duration::from_secs(30);
pub(super) const READ_CONCURRENCY: usize = 4;

/// A store and its `-wal`, which holds the newest rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Fingerprint {
    db: Stamp,
    wal: Option<Stamp>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stamp {
    len: u64,
    mtime: Option<SystemTime>,
    /// Catches an mtime restored after a rewrite.
    ctime: (i64, i64),
}

impl Stamp {
    fn of(meta: &std::fs::Metadata) -> Self {
        #[cfg(unix)]
        let ctime = {
            use std::os::unix::fs::MetadataExt;
            (meta.ctime(), meta.ctime_nsec())
        };
        #[cfg(not(unix))]
        let ctime = (0, 0);
        Self {
            len: meta.len(),
            mtime: meta.modified().ok(),
            ctime,
        }
    }
}

impl Fingerprint {
    pub(super) fn of(path: &Path) -> std::io::Result<Self> {
        let mut wal = path.as_os_str().to_owned();
        wal.push("-wal");
        Ok(Self {
            db: Stamp::of(&std::fs::metadata(path)?),
            // silent-ok: a closed store has no `-wal`.
            wal: std::fs::metadata(PathBuf::from(wal))
                .ok()
                .map(|m| Stamp::of(&m)),
        })
    }

    pub(super) fn newest(&self) -> Option<SystemTime> {
        self.db.mtime.max(self.wal.and_then(|w| w.mtime))
    }
}

/// Opens another program's SQLite store, read-only and without ever creating
/// or changing a file. Called on a blocking thread.
pub trait SqliteReader: Send + Sync {
    /// Every read of the store must end within `limit` from now.
    fn open(&self, path: &Path, limit: Duration) -> Result<Box<dyn SqliteStore>, SqliteReadError>;
}

pub trait SqliteStore {
    /// Hands each row of `sql` to `on_row` as it is read; its error ends the
    /// read.
    fn read(
        &self,
        sql: &str,
        on_row: &mut dyn FnMut(&[SqliteCell]) -> Result<(), SqliteReadError>,
    ) -> Result<(), SqliteReadError>;

    /// Its owner opened the store again during a read that could not see
    /// that: what was read may be out of date.
    fn reopened(&self) -> bool;
}

/// Why a store gave no rows, in the driver's or the reader's words.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct SqliteReadError(pub String);

#[derive(Debug, Clone, PartialEq)]
pub enum SqliteCell {
    Null,
    Integer(i64),
    Real(f64),
    Text(String),
    Blob(Vec<u8>),
}

impl SqliteCell {
    pub(super) fn integer(&self) -> Option<i64> {
        match self {
            Self::Integer(n) => Some(*n),
            _ => None,
        }
    }

    pub(super) fn text(&self) -> Option<&str> {
        match self {
            Self::Text(text) => Some(text),
            _ => None,
        }
    }

    pub(super) fn blob(&self) -> Option<&[u8]> {
        match self {
            Self::Blob(bytes) => Some(bytes),
            _ => None,
        }
    }
}

pub(super) fn tables(store: &dyn SqliteStore) -> Result<HashSet<String>, SqliteReadError> {
    names(store, "SELECT name FROM sqlite_master WHERE type = 'table'")
}

/// The columns of `table`, one of the readers' own names.
pub(super) fn columns(
    store: &dyn SqliteStore,
    table: &str,
) -> Result<HashSet<String>, SqliteReadError> {
    names(
        store,
        &format!("SELECT name FROM pragma_table_info('{table}')"),
    )
}

fn names(store: &dyn SqliteStore, sql: &str) -> Result<HashSet<String>, SqliteReadError> {
    let mut names = HashSet::new();
    store.read(sql, &mut |row| {
        names.extend(row.first().and_then(SqliteCell::text).map(str::to_string));
        Ok(())
    })?;
    Ok(names)
}

/// Runs one store's read off the async workers: SQLite blocks its thread.
pub(super) async fn blocking<T: Send + 'static>(
    read: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    // silent-ok: a read that panicked; the caller reports the store as unread.
    tokio::task::spawn_blocking(read).await.ok()
}

/// The production reader's stand-in: the same driver, opened read-only.
#[cfg(test)]
pub(crate) mod testing {
    use super::*;

    pub(crate) struct Driver;

    struct Open(libsql::Connection);

    fn failed(error: libsql::Error) -> SqliteReadError {
        SqliteReadError(error.to_string())
    }

    impl SqliteReader for Driver {
        fn open(&self, path: &Path, _: Duration) -> Result<Box<dyn SqliteStore>, SqliteReadError> {
            // A closed WAL-mode store opens only as `immutable`.
            let uri = format!("file:{}?immutable=1", path.display());
            futures::executor::block_on(async {
                let db = libsql::Builder::new_local(uri)
                    .flags(libsql::OpenFlags::SQLITE_OPEN_READ_ONLY)
                    .build()
                    .await
                    .map_err(failed)?;
                Ok(Box::new(Open(db.connect().map_err(failed)?)) as Box<dyn SqliteStore>)
            })
        }
    }

    impl SqliteStore for Open {
        fn read(
            &self,
            sql: &str,
            on_row: &mut dyn FnMut(&[SqliteCell]) -> Result<(), SqliteReadError>,
        ) -> Result<(), SqliteReadError> {
            futures::executor::block_on(async {
                let mut rows = self.0.query(sql, ()).await.map_err(failed)?;
                while let Some(row) = rows.next().await.map_err(failed)? {
                    let cells = (0..row.column_count())
                        .map(|i| {
                            Ok(match row.get_value(i).map_err(failed)? {
                                libsql::Value::Null => SqliteCell::Null,
                                libsql::Value::Integer(n) => SqliteCell::Integer(n),
                                libsql::Value::Real(n) => SqliteCell::Real(n),
                                libsql::Value::Text(text) => SqliteCell::Text(text),
                                libsql::Value::Blob(bytes) => SqliteCell::Blob(bytes),
                            })
                        })
                        .collect::<Result<Vec<_>, SqliteReadError>>()?;
                    on_row(&cells)?;
                }
                Ok(())
            })
        }

        fn reopened(&self) -> bool {
            false
        }
    }
}
