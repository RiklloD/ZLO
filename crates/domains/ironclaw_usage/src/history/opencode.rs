//! OpenCode token history, ported from t3code (MIT, its OpenCode usage
//! reader).
//!
//! OpenCode keeps every session in one SQLite store, `opencode.db` (other
//! release channels: `opencode-<channel>.db`): a row per message in `message`
//! or, since its second version, `session_message`, whose JSON carries the
//! model, the token counts and the cost OpenCode worked out. A forked session
//! copies its parent's messages under new ids, so a message is known by the
//! session and sequence number it was first written under. Releases before
//! the store kept one JSON file per message in `storage/message`; those files
//! may still lie beside a store that took them over, and share its ids.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use futures::StreamExt;
use ironclaw_product_contracts::usage::UsageSourceStatus;
use serde_json::Value;

use super::store::{
    Fingerprint, READ_CONCURRENCY, READ_TIMEOUT, SqliteCell, SqliteReadError, SqliteReader,
    blocking, columns, tables,
};
use super::{Record, SourceScan, Speed, Totals, token_count};

const MAIN_STORE: &str = "opencode.db";

/// `$XDG_DATA_HOME/opencode`, on every system `~/.local/share/opencode`
/// without it.
pub(crate) fn default_root(home: &Path, data_home: Option<PathBuf>) -> PathBuf {
    data_home
        .filter(|d| d.is_absolute())
        .unwrap_or_else(|| home.join(".local/share"))
        .join("opencode")
}

/// Memoised stores, by path.
#[derive(Default)]
pub(crate) struct Cache {
    stores: std::sync::Mutex<HashMap<PathBuf, Memo>>,
}

#[derive(Clone)]
struct Memo {
    fingerprint: Fingerprint,
    /// The start of the window it was read for.
    since_ms: i64,
    records: Arc<Vec<Record>>,
}

/// Read every store under `roots`. Calls before `since_ms` are left out.
pub(crate) async fn scan(
    cache: &Cache,
    roots: &[PathBuf],
    since_ms: i64,
    sqlite: &Arc<dyn SqliteReader>,
) -> SourceScan {
    let roots: Vec<&PathBuf> = roots.iter().filter(|r| r.is_dir()).collect();
    if roots.is_empty() {
        return SourceScan {
            status: UsageSourceStatus::Missing,
            message: Some("No OpenCode sessions on this machine.".into()),
            ..SourceScan::default()
        };
    }
    let mut failed = 0u32;
    let mut stores = Vec::new();
    for root in &roots {
        stores.extend(stores_in(root, &mut failed));
    }
    let reads = futures::stream::iter(stores)
        .map(|path| async move { read_memoised(cache, path, since_ms, sqlite).await })
        .buffered(READ_CONCURRENCY)
        .collect::<Vec<_>>()
        .await;

    let mut scanned = 0u32;
    let mut records: Vec<Record> = Vec::new();
    for (path, read) in reads {
        scanned += 1;
        match read {
            Ok(read) => records.extend(read.iter().filter(|r| r.at_ms >= since_ms).cloned()),
            Err(error) => {
                tracing::debug!(path = %path.display(), %error, "OpenCode store not read");
                failed += 1;
            }
        }
    }
    let legacy: Vec<PathBuf> = roots.iter().map(|r| r.join("storage/message")).collect();
    let files = blocking(move || read_message_files(&legacy, since_ms)).await;
    let (files, read, unread) = files.unwrap_or((Vec::new(), 0, 1));
    records.extend(files);
    SourceScan {
        records,
        // Each message is keyed by its id.
        file_starts: Vec::new(),
        status: if failed + unread > 0 {
            UsageSourceStatus::Partial
        } else {
            UsageSourceStatus::Ok
        },
        scanned_files: scanned + read,
        message: (failed + unread > 0)
            .then(|| "Some OpenCode sessions could not be read.".to_string()),
    }
}

/// The stores in `root`, the main one first: it owns a message found twice.
fn stores_in(root: &Path, failed: &mut u32) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(root) else {
        *failed += 1;
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|name| {
            name == MAIN_STORE || (name.starts_with("opencode-") && name.ends_with(".db"))
        })
        .collect();
    names.sort_by_key(|name| (name != MAIN_STORE, name.clone()));
    names.into_iter().map(|name| root.join(name)).collect()
}

#[derive(Debug, thiserror::Error)]
enum ReadError {
    #[error(transparent)]
    Store(#[from] SqliteReadError),
    #[error("no file metadata: {0}")]
    Metadata(#[from] std::io::Error),
    #[error("neither message table is there")]
    NoTables,
    #[error("the store was reopened while it was read")]
    Reopened,
    #[error("the read panicked")]
    Panicked,
}

async fn read_memoised(
    cache: &Cache,
    path: PathBuf,
    since_ms: i64,
    sqlite: &Arc<dyn SqliteReader>,
) -> (PathBuf, Result<Arc<Vec<Record>>, ReadError>) {
    let fingerprint = match Fingerprint::of(&path) {
        Ok(fingerprint) => fingerprint,
        Err(error) => return (path, Err(error.into())),
    };
    let held = cache
        .stores
        .lock()
        .ok()
        .and_then(|m| m.get(&path).cloned())
        .filter(|m| m.fingerprint == fingerprint && m.since_ms <= since_ms);
    if let Some(memo) = held {
        return (path, Ok(memo.records));
    }
    let (store, sqlite) = (path.clone(), Arc::clone(sqlite));
    let read = blocking(move || read_store(&*sqlite, &store, since_ms))
        .await
        .unwrap_or(Err(ReadError::Panicked))
        .map(Arc::new);
    if let Ok(records) = &read
        && let Ok(mut stores) = cache.stores.lock()
    {
        stores.insert(
            path.clone(),
            Memo {
                fingerprint,
                since_ms,
                records: Arc::clone(records),
            },
        );
    }
    (path, read)
}

/// A session forked from `parent`, whose first messages, up to `last_seq`
/// there, are copies.
struct Fork {
    parent: String,
    last_seq: i64,
    created_ms: i64,
}

const FORKS: &str = "\
    SELECT fork.id, fork.fork_session_id, fork.time_created, \
      (SELECT MAX(copied.seq) FROM session_message AS copied \
       WHERE copied.session_id = fork.fork_session_id \
         AND CASE json_extract(fork.fork_boundary, '$.type') \
           WHEN 'through' THEN copied.seq <= boundary.seq \
           WHEN 'before' THEN copied.seq < boundary.seq END) AS last_seq \
    FROM session_v2 AS fork \
    JOIN session_message AS boundary \
      ON boundary.session_id = fork.fork_session_id \
     AND boundary.id = json_extract(fork.fork_boundary, '$.messageID') \
    WHERE fork.fork_session_id IS NOT NULL AND json_valid(fork.fork_boundary) \
      AND fork.time_created IS NOT NULL AND last_seq IS NOT NULL";

fn read_store(
    sqlite: &dyn SqliteReader,
    path: &Path,
    since_ms: i64,
) -> Result<Vec<Record>, ReadError> {
    let store = sqlite.open(path, READ_TIMEOUT)?;
    let tables = tables(&*store)?;
    if !tables.contains("message") && !tables.contains("session_message") {
        return Err(ReadError::NoTables);
    }
    let mut forks: HashMap<String, Fork> = HashMap::new();
    if tables.contains("session_v2")
        && tables.contains("session_message")
        && columns(&*store, "session_message")?.contains("seq")
        && columns(&*store, "session_v2")?.contains("fork_boundary")
    {
        store.read(FORKS, &mut |row| {
            if let [id, parent, created, last_seq] = row
                && let (Some(id), Some(parent)) = (id.text(), parent.text())
                && let (Some(created_ms), Some(last_seq)) = (created.integer(), last_seq.integer())
            {
                let fork = Fork {
                    parent: parent.to_string(),
                    last_seq,
                    created_ms,
                };
                forks.insert(id.to_string(), fork);
            }
            Ok(())
        })?;
    }
    let mut records = Vec::new();
    let mut originals: HashSet<(String, i64)> = HashSet::new();
    for table in ["message", "session_message"] {
        if !tables.contains(table) {
            continue;
        }
        let columns = columns(&*store, table)?;
        let column = |name: &'static str| {
            if columns.contains(name) { name } else { "NULL" }
        };
        let created = column("time_created");
        let mut sql = format!(
            "SELECT CAST(id AS TEXT), CAST(session_id AS TEXT), {created}, {seq}, json_object( \
               'tokens', data -> '$.tokens', 'cost', data -> '$.cost', \
               'model', data -> '$.model', 'modelID', data -> '$.modelID', \
               'providerID', data -> '$.providerID', 'time', data -> '$.time') \
             FROM {table} \
             WHERE CASE WHEN typeof(data) = 'text' AND json_valid(data) \
               THEN json_type(data, '$.role') IS NULL OR data ->> '$.role' = 'assistant' END",
            seq = column("seq"),
        );
        if table == "session_message" {
            sql.push_str(" AND type IN ('assistant', 'compaction')");
        }
        if created != "NULL" {
            sql.push_str(&format!(" AND time_created >= {since_ms}"));
        }
        sql.push_str(" ORDER BY rowid");
        store.read(&sql, &mut |row| {
            let [id, session, created, seq, data] = row else {
                return Err(SqliteReadError("short row".into()));
            };
            let text = |cell: &SqliteCell| cell.text().unwrap_or_default().to_string();
            let (id, session) = (text(id), text(session));
            // silent-ok: SQLite built this JSON; nothing in it is no usage.
            let message = serde_json::from_str(&text(data)).unwrap_or(Value::Null);
            let Some(record) = parse(&message, &id, &session, created.integer()) else {
                return Ok(());
            };
            let copy = seq.integer().is_some_and(|seq| {
                !originals.insert((original(&forks, &session, seq, record.at_ms), seq))
            });
            if !copy && record.at_ms >= since_ms {
                records.push(record);
            }
            Ok(())
        })?;
    }
    if store.reopened() {
        return Err(ReadError::Reopened);
    }
    Ok(records)
}

/// The session a message was first written in: a fork's copy keeps its
/// sequence number and a time from before the fork.
fn original(forks: &HashMap<String, Fork>, session: &str, seq: i64, at_ms: i64) -> String {
    let mut session = session;
    let mut seen = HashSet::new();
    while let Some(fork) = forks.get(session)
        && seq <= fork.last_seq
        && at_ms < fork.created_ms
        && seen.insert(session)
    {
        session = &fork.parent;
    }
    session.to_string()
}

fn text<'a>(value: &'a Value, pointer: &str) -> &'a str {
    value
        .pointer(pointer)
        .and_then(Value::as_str)
        .unwrap_or_default()
}

/// One assistant message's usage; `None` for one that used no tokens.
fn parse(message: &Value, id: &str, session: &str, created_ms: Option<i64>) -> Option<Record> {
    let first = |pointers: &[&str]| {
        pointers
            .iter()
            .map(|p| text(message, p))
            .find(|t| !t.is_empty())
            .unwrap_or_default()
    };
    let model = first(&["/model/id", "/model/modelID", "/modelID"]);
    let vendor = first(&["/model/providerID", "/providerID"]);
    let at_ms = message
        .pointer("/time/created")
        .and_then(Value::as_f64)
        .filter(|at| at.is_finite())
        .map(|at| at as i64)
        .or(created_ms)?;
    let count = |pointer: &str| token_count(message.pointer(pointer));
    let reasoning = count("/tokens/reasoning");
    let totals = Totals {
        uncached: count("/tokens/input"),
        cached: count("/tokens/cache/read"),
        cache_write: count("/tokens/cache/write"),
        // OpenCode counts reasoning beside the output.
        output: count("/tokens/output") + reasoning,
        reasoning,
    };
    if model.is_empty() || totals.sum() == 0 {
        return None;
    }
    // A cost of 0 means OpenCode knew no price, except for its free models.
    let free = matches!(vendor, "opencode" | "opencode-go") && model.ends_with("-free");
    Some(Record {
        at_ms,
        model: model.into(),
        // The Go plan has a price list of its own.
        rate_model: (vendor == "opencode-go" && !model.contains('/'))
            .then(|| format!("opencode_go/{model}").into()),
        session: session.into(),
        totals,
        cache_write_1h: 0,
        speed: Speed::Standard,
        reported_cost: message
            .get("cost")
            .and_then(Value::as_f64)
            .filter(|c| c.is_finite() && (*c > 0. || (free && *c == 0.))),
        dedupe: (!id.is_empty()).then(|| format!("opencode:{id}").into_boxed_str()),
    })
}

/// The messages kept as `storage/message/<session>/<message>.json`, how many
/// files were read, and how many could not be.
fn read_message_files(dirs: &[PathBuf], since_ms: i64) -> (Vec<Record>, u32, u32) {
    let since =
        SystemTime::UNIX_EPOCH + Duration::from_millis(u64::try_from(since_ms).unwrap_or(0));
    let (mut records, mut read, mut failed) = (Vec::new(), 0u32, 0u32);
    let mut pending: Vec<PathBuf> = dirs.iter().filter(|d| d.is_dir()).cloned().collect();
    while let Some(dir) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            failed += 1;
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            match entry.file_type() {
                Ok(t) if t.is_dir() => pending.push(path),
                Ok(t) if t.is_file() && path.extension().is_some_and(|e| e == "json") => {
                    // A file last written before the window holds nothing in it.
                    let old = entry.metadata().and_then(|m| m.modified());
                    if old.is_ok_and(|m| m < since) {
                        continue;
                    }
                    let Some(message) = std::fs::read(&path)
                        .ok()
                        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
                    else {
                        failed += 1;
                        continue;
                    };
                    read += 1;
                    if !matches!(text(&message, "/role"), "" | "assistant") {
                        continue;
                    }
                    let (id, session) = (text(&message, "/id"), text(&message, "/sessionID"));
                    records
                        .extend(parse(&message, id, session, None).filter(|r| r.at_ms >= since_ms));
                }
                _ => {}
            }
        }
    }
    (records, read, failed)
}

#[cfg(test)]
mod tests;
