//! One plain read of a database file when it is opened.
//!
//! No connection maps the file, so on a cold start SQLite asks the disk for
//! one or a few pages at a time, thousands of times. Reading the file once
//! from front to back puts it into the system's file cache in large pieces.
//! It costs no private memory, and the system drops it when it needs the room.

use std::{
    fs::File,
    io::{self, Read},
    path::Path,
};

/// Below this the small reads of a cold start cost little.
const MIN_FILE_BYTES: u64 = 16 * 1024 * 1024;
/// At most this much of a file, however large it has grown.
const MAX_READ_BYTES: u64 = 256 * 1024 * 1024;
const PIECE_BYTES: usize = 1024 * 1024;

/// Reads the database at `path` into the system's file cache, on a thread of
/// its own. Best effort: SQLite reports what is wrong with a file.
pub fn read_ahead_once(path: &Path) {
    let large =
        std::fs::metadata(path).is_ok_and(|file| file.is_file() && file.len() >= MIN_FILE_BYTES);
    if !large {
        return;
    }
    let path = path.to_path_buf();
    let thread = std::thread::Builder::new()
        .name("db-read-ahead".to_string())
        .spawn(move || match read_through(&path) {
            Ok(bytes) => tracing::debug!(bytes, "database file read ahead"),
            Err(error) => tracing::debug!(%error, "database file not read ahead"),
        });
    if let Err(error) = thread {
        tracing::debug!(%error, "no thread to read the database file ahead");
    }
}

fn read_through(path: &Path) -> io::Result<u64> {
    let mut file = File::open(path)?;
    let mut piece = vec![0; PIECE_BYTES];
    let mut bytes = 0;
    let result = loop {
        if bytes >= MAX_READ_BYTES {
            break Ok(bytes);
        }
        match file.read(&mut piece) {
            Ok(0) => break Ok(bytes),
            Ok(read) => bytes += read as u64,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => break Err(error),
        }
    };
    // Never closed on Unix: closing ANY descriptor of a file drops every POSIX
    // lock the process holds on it, SQLite's own among them, and another
    // process could then damage the database
    // (https://www.sqlite.org/howtocorrupt.html, section 2.2).
    #[cfg(unix)]
    std::mem::forget(file);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    fn locks_held_on(path: &Path) -> usize {
        use std::os::unix::fs::MetadataExt as _;
        let inode = format!(":{}", std::fs::metadata(path).expect("metadata").ino());
        let process = std::process::id().to_string();
        std::fs::read_to_string("/proc/locks")
            .expect("system lock table")
            .lines()
            .filter(|line| {
                let mut words = line.split_whitespace().skip(1);
                words.next() == Some("POSIX")
                    && words.any(|word| word == process)
                    && line.split_whitespace().any(|word| word.ends_with(&inode))
            })
            .count()
    }

    /// Break caught: reading the file through a handle that is closed
    /// afterwards, which silently takes SQLite's locks away.
    #[tokio::test]
    async fn reads_the_whole_file_and_leaves_sqlites_locks_in_place() {
        let directory = tempfile::tempdir().expect("tempdir");
        let path = directory.path().join("read-ahead.db");
        let database = libsql::Builder::new_local(&path)
            .build()
            .await
            .expect("database");
        let connection = database.connect().expect("connection");
        connection
            .execute_batch(
                "PRAGMA journal_mode = WAL;\
                 CREATE TABLE entries (value BLOB NOT NULL);\
                 INSERT INTO entries VALUES (randomblob(3000000));\
                 PRAGMA wal_checkpoint(TRUNCATE);",
            )
            .await
            .expect("three megabytes in the main file");
        #[cfg(target_os = "linux")]
        let before = locks_held_on(&path);
        #[cfg(target_os = "linux")]
        assert!(before > 0, "an open WAL database holds a lock on its file");

        let bytes = read_through(&path).expect("read");

        assert_eq!(bytes, std::fs::metadata(&path).expect("metadata").len());
        #[cfg(target_os = "linux")]
        assert_eq!(locks_held_on(&path), before);
        drop(connection);
    }
}
