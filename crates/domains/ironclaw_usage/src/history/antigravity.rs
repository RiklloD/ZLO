//! Antigravity token history, ported from t3code (MIT,
//! `apps/server/src/provider/Drivers/antigravityUsageReader.ts`).
//!
//! agy keeps one SQLite store per conversation (`conversations/<id>.db`).
//! Each model call leaves usage in protobuf blobs: a generation row
//! (`gen_metadata.data`: usage at `1.4`, retries at `1.17[].2`) and/or a step
//! (`steps.metadata`: usage at `9`, retries at `28[].2`). Usage fields are
//! `1` model number, `2` uncached input, `3` output, `4` cache write, `5`
//! cache read, `9` thinking, `10` reply, and `11`/`12`/`7` response ids. The
//! same call is often written to both tables and to a subagent's own store,
//! so calls sharing a response id merge into one, keeping the most specific
//! model name and time. Older stores carry no response ids and repeat a call
//! up to three times (the generation, an identical retry copy, the step), so
//! every call also merges on its conversation and exact token counts, which
//! never repeat for distinct calls (cached input grows call by call). t3code
//! keys id-less calls by position and counts those copies separately.
//!
//! The stores are read with the system `sqlite3` tool in read-only mode (no
//! SQLite driver is linked here: `reborn_persistence_driver_boundary.rs`),
//! and memoised by the size, mtime and ctime of the store and its `-wal`,
//! which holds the newest rows.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use futures::StreamExt;
use ironclaw_product_contracts::usage::UsageSourceStatus;
use tokio::io::AsyncBufReadExt;

use super::{Record, SourceScan, Totals};

/// One store's whole read, output included.
const READ_TIMEOUT: Duration = Duration::from_secs(30);
const READ_CONCURRENCY: usize = 4;
/// Folders under `$HOME` agy and its IDE keep conversations in, as t3code
/// lists them; `ANTIGRAVITY_DATA_DIR` (comma-separated) replaces them.
const DATA_DIRS: [&str; 5] = [
    ".gemini/antigravity",
    ".gemini/antigravity-cli",
    ".gemini/antigravity-ide",
    ".gemini/antigravity-backup",
    ".config/antigravity",
];

const ROOT_FIELDS: &[u32] = &[1];
const GEN_FIELDS: &[u32] = &[3, 4, 9, 17, 19, 21];
const STEP_FIELDS: &[u32] = &[1, 8, 9, 24, 28];
const STEP_MODEL_FIELDS: &[u32] = &[1, 8, 12];
const USAGE_FIELDS: &[u32] = &[1, 2, 3, 4, 5, 7, 9, 10, 11, 12];
const RETRY_FIELDS: &[u32] = &[2];
const TIME_WRAPPER_FIELDS: &[u32] = &[4];
const TIMESTAMP_FIELDS: &[u32] = &[1, 2];
const TRAJECTORY_FIELDS: &[u32] = &[2];
/// Larger varints read as absent, as in t3code (JavaScript's safe range).
const MAX_SAFE: u64 = (1 << 53) - 1;

/// Offline names for model numbers whose stores carry no name; names the
/// scanned metadata pairs with a number win over these. From t3code, which
/// cross-checked them against ccusage and agent-cost-dashboard.
const MODEL_IDS: &[(u64, &str)] = &[
    (246, "gemini-2.5-pro"),
    (312, "gemini-2.5-flash"),
    (313, "gemini-2.5-flash-thinking"),
    (329, "gemini-2.5-flash-thinking"),
    (330, "gemini-2.5-flash-lite"),
    (281, "claude-sonnet-4"),
    (282, "claude-sonnet-4"),
    (290, "claude-opus-4"),
    (291, "claude-opus-4"),
    (333, "claude-sonnet-4-5"),
    (334, "claude-sonnet-4-5"),
    (340, "claude-haiku-4-5"),
    (341, "claude-haiku-4-5"),
    (342, "gpt-oss-120b-medium"),
    (1026, "claude-opus-4-6"),
    (1035, "claude-sonnet-4-6"),
    (1016, "gemini-3.1-pro"),
    (1036, "gemini-3.1-pro"),
    (1037, "gemini-3.1-pro"),
    (1018, "gemini-3-flash-preview"),
    (1084, "gemini-3-flash-preview"),
    (1047, "gemini-3-flash-preview"),
    (1020, "gemini-3.5-flash-medium"),
    (1021, "gemini-3.1-flash-image"),
    (1050, "gemini-3.1-flash-lite"),
    (1071, "gemini-3.6-flash-high"),
    (1072, "gemini-3.6-flash-medium"),
    (1073, "gemini-3.6-flash-low"),
    (1132, "gemini-3.5-flash-high"),
    (1133, "gemini-3.5-flash-high"),
    (1187, "gemini-3.5-flash-extra-low"),
    (1196, "gemini-3.6-flash"),
    (1266, "gemini-3.6-flash"),
    (1298, "gemini-3.7-flash-high"),
    (1299, "gemini-3.7-flash-medium"),
    (1300, "gemini-3.7-flash-low"),
    (1301, "gemini-3.7-flash-tiered"),
    (1318, "gemini-3.8-flash-high"),
    (1319, "gemini-3.8-flash-medium"),
    (1320, "gemini-3.8-flash-low"),
    (1322, "gemini-3.8-flash-tiered"),
    (1402, "claude-opus-5-5"),
    (1417, "gemini-4-argon"),
    (1418, "gemini-4-argon"),
    (1419, "gemini-4-argon"),
    (1427, "gemini-4-carbon"),
    (1437, "gemini-4-carbon"),
    (1525, "gemini-4-hydrogen"),
    (1526, "gemini-4-hydrogen"),
    (1527, "gemini-4-hydrogen"),
    (1532, "gemini-4-neon"),
    (1533, "gemini-4-neon"),
    (1537, "gemini-pro-orchestrator-neon"),
    (1667, "gemini-pro-orchestrator"),
    (1669, "gemini-4-hydrogen-orchestrator"),
    (1681, "gemini-pro-orchestrator-argon"),
];

/// Effort and routing suffixes that share the base model's price, longest
/// first so `-extra-low` wins over `-low`.
const VARIANT_SUFFIXES: &[&str] = &[
    "-orchestrator",
    "-extra-low",
    "-thinking",
    "-control",
    "-medium",
    "-tiered",
    "-agent",
    "-trial",
    "-high",
    "-low",
    "-n",
    "-r",
];

/// The conversation folders under `home`: `ANTIGRAVITY_DATA_DIR` or agy's
/// own folders, then the profiles IronClaw's driver runs agy in (the same
/// list the quota card reads its sign-in from), then every profile T3 Code
/// runs agy in (`~/.t3/userdata/providers/antigravity/<instance>`), which
/// t3code itself counts.
pub(crate) fn default_roots(home: &Path, data_dir: Option<&str>) -> Vec<PathBuf> {
    let configured: Vec<PathBuf> = data_dir
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| match s.strip_prefix("~/") {
            Some(rest) => home.join(rest),
            None => PathBuf::from(s),
        })
        .collect();
    let mut roots = if configured.is_empty() {
        DATA_DIRS.iter().map(|d| home.join(d)).collect()
    } else {
        configured
    };
    roots.extend(crate::antigravity::profile_app_dirs(home));
    let t3 = home.join(".t3/userdata/providers/antigravity");
    // silent-ok: no T3 Code profiles is the common case.
    if let Ok(entries) = std::fs::read_dir(&t3) {
        let mut profiles: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path().join("antigravity-acp"))
            .filter(|p| p.is_dir())
            .collect();
        profiles.sort();
        roots.extend(profiles);
    }
    roots
}

/// Memoised stores, by canonical path.
#[derive(Default)]
pub(crate) struct Cache {
    dbs: std::sync::Mutex<HashMap<PathBuf, Memo>>,
}

#[derive(Clone)]
struct Memo {
    fingerprint: Fingerprint,
    /// `None`: not a conversation store (agy's `conversation_summaries.db`).
    data: Option<Arc<DbData>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Fingerprint {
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
    fn newest(&self) -> Option<SystemTime> {
        self.db.mtime.max(self.wal.and_then(|w| w.mtime))
    }
}

#[derive(Debug, Default)]
struct DbData {
    candidates: Vec<Candidate>,
    /// Model numbers paired with a concrete name in this store; `None` when
    /// the store pairs one number with differently priced names.
    models: HashMap<u64, Option<Arc<str>>>,
}

#[derive(Debug, Clone)]
struct Candidate {
    at_ms: i64,
    /// Normalised, possibly empty until resolved.
    model: Arc<str>,
    session: Arc<str>,
    totals: Totals,
    model_id: u64,
    /// 4 a concrete name, 3 learned from another row, 2 the offline table,
    /// 1 some other name, 0 none.
    model_quality: u8,
    /// 2 the call's own time, 1 the conversation's start, 0 the file's.
    time_quality: u8,
    keys: Vec<Box<str>>,
}

/// Read every store under `roots`. Calls before `since_ms` are left out.
pub(crate) async fn scan(
    cache: &Cache,
    roots: &[PathBuf],
    since_ms: i64,
    sqlite: Option<&Path>,
) -> SourceScan {
    let mut dirs: Vec<PathBuf> = Vec::new();
    for root in roots {
        let nested = root.join("conversations");
        let dir = if nested.is_dir() {
            nested
        } else {
            root.clone()
        };
        if !dir.is_dir() {
            continue;
        }
        let dir = ironclaw_host_os::file::real_path(&dir).unwrap_or(dir);
        if !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    if dirs.is_empty() {
        return SourceScan {
            status: UsageSourceStatus::Missing,
            message: Some("No Antigravity conversations on this machine.".into()),
            ..SourceScan::default()
        };
    }

    let mut failed = 0u32;
    let mut paths = Vec::new();
    let mut visited = HashSet::new();
    for dir in &dirs {
        walk(dir, &mut paths, &mut visited, &mut failed);
    }
    if let Ok(mut memo) = cache.dbs.lock() {
        memo.retain(|path, _| visited.contains(path));
    }

    let mut work = Vec::new();
    for path in paths {
        let Ok(meta) = std::fs::metadata(&path) else {
            failed += 1;
            continue;
        };
        let wal = std::fs::metadata(wal_path(&path))
            .ok()
            .map(|m| Stamp::of(&m));
        let fingerprint = Fingerprint {
            db: Stamp::of(&meta),
            wal,
        };
        // Every store is resolved, however old: a call a store before the
        // window shares with a newer one must merge to keep its own time, and
        // older stores name model numbers newer ones leave bare. The memo
        // keeps the cost to one read per changed store.
        work.push((path, fingerprint));
    }
    let scanned = u32::try_from(work.len()).unwrap_or(u32::MAX);

    let reads = futures::stream::iter(work)
        .map(|(path, fingerprint)| async move {
            let held = cache
                .dbs
                .lock()
                .ok()
                .and_then(|m| m.get(&path).cloned())
                .filter(|m| m.fingerprint == fingerprint);
            if let Some(memo) = held {
                return (path, Ok(memo));
            }
            let Some(sqlite) = sqlite else {
                return (path, Err(ReadError::NoTool));
            };
            let mtime_ms = fingerprint
                .newest()
                .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
                .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(0));
            let read = read_database(sqlite, &path, mtime_ms).await;
            (
                path,
                read.map(|data| Memo {
                    fingerprint,
                    data: data.map(Arc::new),
                }),
            )
        })
        .buffered(READ_CONCURRENCY)
        .collect::<Vec<_>>()
        .await;

    let mut pending = Vec::new();
    let mut missing_tool = false;
    for (path, read) in reads {
        match read {
            Ok(memo) => {
                if let Some(data) = &memo.data {
                    pending.push(Arc::clone(data));
                }
                if let Ok(mut m) = cache.dbs.lock() {
                    m.insert(path, memo);
                }
            }
            Err(error) => {
                missing_tool |= matches!(error, ReadError::NoTool);
                tracing::debug!(path = %path.display(), %error, "Antigravity store not read");
                failed += 1;
                if let Ok(mut m) = cache.dbs.lock() {
                    m.remove(&path);
                }
            }
        }
    }

    let records = resolve(&pending)
        .into_iter()
        .filter(|r| r.at_ms >= since_ms)
        .collect();
    SourceScan {
        records,
        // Calls are already merged across stores.
        file_starts: Vec::new(),
        status: if failed > 0 {
            UsageSourceStatus::Partial
        } else {
            UsageSourceStatus::Ok
        },
        scanned_files: scanned,
        message: if missing_tool {
            Some("sqlite3 is not installed, so Antigravity history cannot be read.".into())
        } else {
            (failed > 0).then(|| format!("{failed} Antigravity conversations could not be read."))
        },
    }
}

fn wal_path(db: &Path) -> PathBuf {
    let mut name = db.as_os_str().to_owned();
    name.push("-wal");
    PathBuf::from(name)
}

/// Depth first, entries by name, symlinks skipped (t3code's order, which
/// decides which copy of a shared call owns it).
fn walk(dir: &Path, out: &mut Vec<PathBuf>, visited: &mut HashSet<PathBuf>, failed: &mut u32) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        *failed += 1;
        return;
    };
    let mut entries: Vec<_> = entries.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        match entry.file_type() {
            Ok(t) if t.is_symlink() => {}
            Ok(t) if t.is_dir() => walk(&path, out, visited, failed),
            Ok(t)
                if t.is_file()
                    && path.extension().is_some_and(|e| e == "db")
                    && visited.insert(path.clone()) =>
            {
                out.push(path);
            }
            _ => {}
        }
    }
}

/// The system `sqlite3`, if any.
pub(crate) fn sqlite_tool() -> Option<PathBuf> {
    let system = PathBuf::from("/usr/bin/sqlite3");
    if system.is_file() {
        return Some(system);
    }
    ironclaw_host_os::program::on_path(std::env::var_os("PATH").as_deref(), "sqlite3")
}

#[derive(Debug, thiserror::Error)]
enum ReadError {
    #[error("no sqlite3 on this host")]
    NoTool,
    #[error("sqlite3 did not start: {0}")]
    Spawn(String),
    #[error("sqlite3 timed out")]
    Timeout,
    #[error("sqlite3 failed ({status}): {stderr}")]
    Failed { status: String, stderr: String },
    #[error("unexpected sqlite3 output: {0}")]
    Output(String),
    #[error("undecodable metadata: {0}")]
    Decode(&'static str),
}

/// One read-only `sqlite3` run, its stdout handed to `line` as it arrives
/// so a store's blobs are never held whole.
async fn query(
    sqlite: &Path,
    db: &std::ffi::OsStr,
    sql: &str,
    mut line: impl FnMut(&str) -> Result<(), ReadError>,
) -> Result<(), ReadError> {
    let mut child = tokio::process::Command::new(sqlite)
        .args(["-readonly", "-batch", "-noheader", "-separator", "|"])
        .args(["-cmd", ".timeout 100"])
        .arg(db)
        .arg(sql)
        .env_clear()
        .envs(ironclaw_host_os::program::system_env())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| ReadError::Spawn(e.kind().to_string()))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| ReadError::Spawn("no stdout".into()))?;
    let mut stderr = child
        .stderr
        .take()
        .ok_or_else(|| ReadError::Spawn("no stderr".into()))?;
    let run = async {
        let errors = tokio::spawn(async move {
            let mut buf = Vec::new();
            // silent-ok: stderr only words a failure the exit status reports.
            let _read = tokio::io::AsyncReadExt::read_to_end(&mut stderr, &mut buf).await;
            buf
        });
        let mut lines = tokio::io::BufReader::new(stdout).lines();
        let mut parsed = Ok(());
        while let Some(text) = lines
            .next_line()
            .await
            .map_err(|e| ReadError::Output(e.kind().to_string()))?
        {
            if parsed.is_ok() {
                parsed = line(&text);
            }
        }
        let status = child
            .wait()
            .await
            .map_err(|e| ReadError::Spawn(e.kind().to_string()))?;
        let stderr = errors.await.unwrap_or_default();
        if !status.success() {
            let stderr = String::from_utf8_lossy(&stderr);
            let stderr: String = stderr.trim().chars().take(512).collect();
            return Err(ReadError::Failed {
                status: status.to_string(),
                stderr,
            });
        }
        parsed
    };
    tokio::time::timeout(READ_TIMEOUT, run)
        .await
        .map_err(|_elapsed| ReadError::Timeout)?
}

/// A store's usage candidates; `None` when it is not a conversation store.
async fn read_database(
    sqlite: &Path,
    db: &Path,
    fallback_ms: i64,
) -> Result<Option<DbData>, ReadError> {
    let mut target = db.as_os_str().to_owned();
    let tables = match tables(sqlite, &target).await {
        Err(error) if cannot_open(&error) && !wal_path(db).exists() => {
            target = immutable_uri(db);
            tables(sqlite, &target).await?
        }
        read => read?,
    };
    let immutable = target != db.as_os_str();
    let has = |t: &str| tables.contains(t);
    if !has("gen_metadata") && !has("steps") {
        return Ok(None);
    }
    let mut sql = String::new();
    if has("gen_metadata") {
        sql.push_str("SELECT 'G', idx, hex(data) FROM gen_metadata ORDER BY idx;");
    }
    if has("steps") {
        sql.push_str(
            "SELECT 'S', idx, hex(metadata) FROM steps WHERE metadata IS NOT NULL ORDER BY idx;",
        );
    }
    if has("trajectory_metadata_blob") {
        sql.push_str("SELECT 'T', 0, hex(data) FROM trajectory_metadata_blob;");
    }
    let mut generations = Vec::new();
    let mut steps = Vec::new();
    let mut trajectory: Option<i64> = None;
    query(sqlite, &target, &sql, |row| {
        let mut parts = row.splitn(3, '|');
        let (Some(kind), Some(idx), Some(hex)) = (parts.next(), parts.next(), parts.next()) else {
            return Err(ReadError::Output("short row".into()));
        };
        let bytes = unhex(hex).ok_or(ReadError::Output("bad hex".into()))?;
        match kind {
            "T" => {
                if trajectory.is_none() {
                    let message = fields(&bytes, Some(TRAJECTORY_FIELDS))?;
                    trajectory = timestamp(&nested(&message, 2, Some(TIMESTAMP_FIELDS))?);
                }
            }
            "G" | "S" => {
                let idx: i64 = idx
                    .parse()
                    .map_err(|_| ReadError::Output("idx is not a number".into()))?;
                let step = kind == "S";
                let entry = metadata(&bytes, step)?;
                if step {
                    steps.push((idx, entry));
                } else {
                    generations.push((idx, entry));
                }
            }
            _ => return Err(ReadError::Output("unknown row".into())),
        }
        Ok(())
    })
    .await?;
    // agy reopened the store mid-read: the rows may predate its `-wal`.
    // Not memoised, so the next scan reads it normally.
    if immutable && wal_path(db).exists() {
        return Err(ReadError::Output("store reopened while read".into()));
    }
    let session: Arc<str> = db
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
        .into();
    let mut models = HashMap::new();
    for (_, entry) in generations.iter().chain(&steps) {
        if entry.model_id > 0 && is_concrete(&entry.model) {
            remember(
                &mut models,
                entry.model_id,
                Some(entry.model.as_str().into()),
            );
        }
    }
    Ok(Some(DbData {
        candidates: candidates(&session, &generations, &steps, trajectory, fallback_ms),
        models,
    }))
}

/// `db` as an `immutable` URI. agy checkpoints and deletes a store's `-wal`
/// and `-shm` on close, and a WAL-mode store without them cannot be opened
/// read-only ("unable to open database file", error 14: SQLite would have
/// to create them). With no `-wal` the main file holds every row, so such a
/// store is read `immutable`, and only after a normal open failed that way.
fn immutable_uri(db: &Path) -> std::ffi::OsString {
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

fn cannot_open(error: &ReadError) -> bool {
    matches!(error, ReadError::Failed { stderr, .. } if stderr.contains("unable to open database file"))
}

async fn tables(sqlite: &Path, target: &std::ffi::OsStr) -> Result<HashSet<String>, ReadError> {
    let mut tables = HashSet::new();
    query(
        sqlite,
        target,
        "SELECT name FROM sqlite_master WHERE type = 'table';",
        |name| {
            tables.insert(name.to_string());
            Ok(())
        },
    )
    .await?;
    Ok(tables)
}

fn unhex(hex: &str) -> Option<Vec<u8>> {
    let (pairs, rest) = hex.as_bytes().as_chunks::<2>();
    if !rest.is_empty() {
        return None;
    }
    let digit = |c: u8| match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'A'..=b'F' => Some(c - b'A' + 10),
        b'a'..=b'f' => Some(c - b'a' + 10),
        _ => None,
    };
    pairs
        .iter()
        .map(|[high, low]| Some(digit(*high)? << 4 | digit(*low)?))
        .collect()
}

// --- protobuf ---------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
enum Value<'a> {
    Num(u64),
    Bytes(&'a [u8]),
}

/// A message's fields in order; only `wanted` ones are kept, and fixed-width
/// fields are skipped.
struct Fields<'a>(Vec<(u32, Value<'a>)>);

impl<'a> Fields<'a> {
    fn first(&self, key: u32) -> Option<Value<'a>> {
        self.0.iter().find(|(k, _)| *k == key).map(|(_, v)| *v)
    }

    fn all(&self, key: u32) -> impl Iterator<Item = Value<'a>> + '_ {
        self.0
            .iter()
            .filter(move |(k, _)| *k == key)
            .map(|(_, v)| *v)
    }

    fn number(&self, key: u32) -> u64 {
        match self.first(key) {
            Some(Value::Num(n)) if n <= MAX_SAFE => n,
            _ => 0,
        }
    }

    fn bytes(&self, key: u32) -> Option<&'a [u8]> {
        match self.first(key) {
            Some(Value::Bytes(b)) => Some(b),
            _ => None,
        }
    }

    fn text(&self, key: u32) -> Result<String, ReadError> {
        match self.bytes(key) {
            None => Ok(String::new()),
            Some(b) => std::str::from_utf8(b)
                .map(|s| s.trim().to_string())
                .map_err(|_| ReadError::Decode("text is not UTF-8")),
        }
    }
}

fn fields<'a>(bytes: &'a [u8], wanted: Option<&[u32]>) -> Result<Fields<'a>, ReadError> {
    let mut offset = 0usize;
    let mut out = Vec::new();
    let varint = |offset: &mut usize| -> Result<u64, ReadError> {
        let mut value = 0u64;
        for shift in (0..70).step_by(7) {
            let byte = *bytes
                .get(*offset)
                .ok_or(ReadError::Decode("truncated varint"))?;
            *offset += 1;
            if shift == 63 && byte > 1 {
                return Err(ReadError::Decode("varint overflow"));
            }
            value |= u64::from(byte & 127) << shift;
            if byte < 128 {
                return Ok(value);
            }
        }
        Err(ReadError::Decode("varint too long"))
    };
    while offset < bytes.len() {
        let tag = varint(&mut offset)?;
        let number = u32::try_from(tag >> 3).map_err(|_| ReadError::Decode("field number"))?;
        if number == 0 {
            return Err(ReadError::Decode("field number 0"));
        }
        let keep = wanted.is_none_or(|w| w.contains(&number));
        let value = match tag & 7 {
            0 => Value::Num(varint(&mut offset)?),
            wire @ (1 | 2 | 5) => {
                let len = match wire {
                    2 => usize::try_from(varint(&mut offset)?)
                        .map_err(|_| ReadError::Decode("field length"))?,
                    1 => 8,
                    _ => 4,
                };
                if len > bytes.len() - offset {
                    return Err(ReadError::Decode("truncated field"));
                }
                let start = offset;
                offset += len;
                if wire != 2 {
                    continue;
                }
                Value::Bytes(&bytes[start..offset])
            }
            _ => return Err(ReadError::Decode("unsupported wire type")),
        };
        if keep {
            out.push((number, value));
        }
    }
    Ok(Fields(out))
}

fn nested<'a>(
    message: &Fields<'a>,
    key: u32,
    wanted: Option<&[u32]>,
) -> Result<Fields<'a>, ReadError> {
    match message.bytes(key) {
        Some(bytes) => fields(bytes, wanted),
        None => Ok(Fields(Vec::new())),
    }
}

fn timestamp(message: &Fields<'_>) -> Option<i64> {
    let seconds = i64::try_from(message.number(1)).ok()?;
    let nanos = i64::try_from(message.number(2)).unwrap_or(0);
    (seconds > 0).then(|| seconds * 1000 + nanos / 1_000_000)
}

#[derive(Debug, Default)]
struct Usage {
    model_id: u64,
    uncached: u64,
    output: u64,
    cache_write: u64,
    cached: u64,
    thinking: u64,
    reply: u64,
    keys: Vec<Box<str>>,
}

impl Usage {
    fn parse(bytes: &[u8]) -> Result<Self, ReadError> {
        let f = fields(bytes, Some(USAGE_FIELDS))?;
        let mut keys = Vec::new();
        for key in [11, 12, 7] {
            let id = f.text(key)?;
            if !id.is_empty() {
                keys.push(format!("antigravity:{key}:{id}").into_boxed_str());
            }
        }
        Ok(Self {
            model_id: f.number(1),
            uncached: f.number(2),
            output: f.number(3),
            cache_write: f.number(4),
            cached: f.number(5),
            thinking: f.number(9),
            reply: f.number(10),
            keys,
        })
    }
}

#[derive(Debug, Default)]
struct Metadata {
    model: String,
    model_id: u64,
    at_ms: Option<i64>,
    usages: Vec<Usage>,
}

fn metadata(bytes: &[u8], step: bool) -> Result<Metadata, ReadError> {
    let root = fields(bytes, Some(if step { STEP_FIELDS } else { ROOT_FIELDS }))?;
    if !step && root.bytes(1).is_none() {
        return Err(ReadError::Decode("generation without metadata"));
    }
    let data = if step {
        root
    } else {
        nested(&root, 1, Some(GEN_FIELDS))?
    };
    let model = if step {
        nested(&data, 24, Some(STEP_MODEL_FIELDS))?
    } else {
        Fields(data.0.clone())
    };
    let primary = data
        .bytes(if step { 9 } else { 4 })
        .map(Usage::parse)
        .transpose()?;
    let primary_model = primary.as_ref().map_or(0, |u| u.model_id);
    let mut usages: Vec<Usage> = primary.into_iter().collect();
    for retry in data.all(if step { 28 } else { 17 }) {
        let Value::Bytes(retry) = retry else {
            return Err(ReadError::Decode("retry is not a message"));
        };
        if let Some(usage) = fields(retry, Some(RETRY_FIELDS))?.bytes(2) {
            usages.push(Usage::parse(usage)?);
        }
    }
    let names = [
        model_name(&model.text(if step { 12 } else { 19 })?),
        model_name(&model.text(if step { 8 } else { 21 })?),
    ];
    let chosen = names
        .iter()
        .find(|n| is_concrete(n))
        .or_else(|| {
            names
                .iter()
                .find(|n| !n.is_empty() && !n.starts_with("model_") && !n.starts_with("model-"))
        })
        .cloned()
        .unwrap_or_default();
    let model_id = match model.number(if step { 1 } else { 3 }) {
        0 => primary_model,
        id => id,
    };
    let at_ms = if step {
        // Field 1 is decoded only when field 8 has no time, as in t3code.
        match timestamp(&nested(&data, 8, Some(TIMESTAMP_FIELDS))?) {
            Some(at) => Some(at),
            None => timestamp(&nested(&data, 1, Some(TIMESTAMP_FIELDS))?),
        }
    } else {
        let wrapper = nested(&data, 9, Some(TIME_WRAPPER_FIELDS))?;
        timestamp(&nested(&wrapper, 4, Some(TIMESTAMP_FIELDS))?)
    };
    Ok(Metadata {
        model: chosen,
        model_id,
        at_ms,
        usages,
    })
}

// --- models -----------------------------------------------------------------

/// `Gemini 4 Neon (Medium)` → `gemini-4-neon-medium`; Claude display names
/// (`Claude 4.6 Opus`, `Claude Opus 4.6`) → `claude-opus-4-6`.
fn model_name(name: &str) -> String {
    if name.is_empty() {
        return String::new();
    }
    let mut lower = name.to_lowercase();
    let trimmed = lower.trim_end();
    if let Some(inner) = trimmed.strip_suffix(')')
        && let Some((head, variant)) = inner.rsplit_once('(')
        && !variant.contains(')')
    {
        lower = format!("{}-{variant}", head.trim_end());
    }
    let mut out = String::with_capacity(lower.len());
    let mut in_space = false;
    for c in lower.chars() {
        if c.is_whitespace() {
            if !in_space {
                out.push('-');
            }
            in_space = true;
        } else {
            out.push(c);
            in_space = false;
        }
    }
    if let Some(rest) = out.strip_prefix("claude-") {
        let version_len = rest
            .find(|c: char| !(c.is_ascii_digit() || c == '.'))
            .unwrap_or(rest.len());
        // safety: `version_len` is a char boundary returned by `find`.
        let (version, after) = rest.split_at(version_len);
        let family = ["sonnet", "opus", "haiku"].into_iter().find_map(|f| {
            after
                .strip_prefix('-')
                .and_then(|a| a.strip_prefix(f))
                .map(|tail| (f, tail))
        });
        if let Some((family, tail)) = family
            && valid_version(version)
        {
            out = format!("claude-{family}-{version}{tail}");
        }
        out = out.replace('.', "-");
    }
    out
}

/// `\d+(\.\d+)?`
fn valid_version(v: &str) -> bool {
    let mut parts = v.split('.');
    let digits =
        |s: Option<&str>| s.is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()));
    match v.matches('.').count() {
        0 => digits(parts.next()),
        1 => digits(parts.next()) && digits(parts.next()),
        _ => false,
    }
}

fn starts_with_digit(s: &str) -> bool {
    s.bytes().next().is_some_and(|b| b.is_ascii_digit())
}

/// `gemini-3-flash-a`, `-b`, `-agent`, `-agent-a`, `-agent-b`: routing
/// aliases of Gemini 3.5 Flash, never names of their own.
fn is_flash_alias(model: &str) -> bool {
    model
        .strip_prefix("gemini-3-flash-")
        .is_some_and(|rest| matches!(rest, "a" | "b" | "agent" | "agent-a" | "agent-b"))
}

fn is_concrete(model: &str) -> bool {
    let named = model.strip_prefix("gemini-").is_some_and(starts_with_digit)
        || model.strip_prefix("claude-").is_some_and(|rest| {
            ["sonnet-", "opus-", "haiku-"]
                .iter()
                .any(|f| rest.strip_prefix(f).is_some_and(starts_with_digit))
        })
        || model.starts_with("gpt-");
    named && !is_flash_alias(model)
}

/// The model a call is priced as: effort and routing variants share their
/// base model's price.
pub(super) fn rate_model(model: &str) -> String {
    let base = VARIANT_SUFFIXES
        .iter()
        .filter_map(|s| model.strip_suffix(s))
        .min_by_key(|b| b.len())
        .unwrap_or(model);
    if is_flash_alias(model) {
        return "gemini-3.5-flash".into();
    }
    match model {
        "gemini-3.7-flash-safety-le" => "gemini-3.7-flash".into(),
        "gemini-pro-orchestrator-neon" => "gemini-4-neon".into(),
        "gemini-pro-orchestrator-argon" | "gemini-pro-orchestrator-g1-pro" => {
            "gemini-4-argon".into()
        }
        "gemini-pro-orchestrator" => "gemini-4-carbon".into(),
        _ if base == "gemini-3-flash" => "gemini-3-flash-preview".into(),
        _ => base.into(),
    }
}

fn remember(models: &mut HashMap<u64, Option<Arc<str>>>, id: u64, model: Option<Arc<str>>) {
    match models.get(&id) {
        None => {
            models.insert(id, model);
        }
        Some(previous) if previous != &model => {
            let same_price = match (previous, &model) {
                (Some(a), Some(b)) => rate_model(a) == rate_model(b),
                _ => false,
            };
            if !same_price {
                models.insert(id, None);
            }
        }
        Some(_) => {}
    }
}

// --- candidates -------------------------------------------------------------

fn candidates(
    session: &Arc<str>,
    generations: &[(i64, Metadata)],
    steps: &[(i64, Metadata)],
    trajectory_ms: Option<i64>,
    fallback_ms: i64,
) -> Vec<Candidate> {
    let by_idx: HashMap<i64, &Metadata> = generations.iter().map(|(i, m)| (*i, m)).collect();
    let mut out = Vec::new();
    for (source, entries) in [("step", steps), ("generation", generations)] {
        for (idx, entry) in entries {
            for usage in &entry.usages {
                let model_id = if usage.model_id != 0 {
                    usage.model_id
                } else {
                    entry.model_id
                };
                // A retry can run on a different model than its generation.
                let matches = |m: &Metadata| model_id == 0 || m.model_id == model_id;
                let generation = (source == "step").then(|| by_idx.get(idx)).flatten();
                let model = if matches(entry) && !entry.model.is_empty() {
                    entry.model.as_str()
                } else {
                    match generation {
                        Some(g) if matches(g) => g.model.as_str(),
                        _ => "",
                    }
                };
                let output = usage.output.max(usage.thinking + usage.reply);
                let totals = Totals {
                    uncached: usage.uncached,
                    cached: usage.cached,
                    cache_write: usage.cache_write,
                    output,
                    reasoning: output.min(usage.thinking),
                };
                if totals.sum() == 0 {
                    continue;
                }
                let mut keys = usage.keys.clone();
                keys.push(
                    format!(
                        "{TOKENS_KEY}{session}:{}:{}:{}:{}",
                        totals.uncached, totals.cached, totals.cache_write, totals.output
                    )
                    .into_boxed_str(),
                );
                out.push(Candidate {
                    at_ms: entry.at_ms.or(trajectory_ms).unwrap_or(fallback_ms),
                    model: model.into(),
                    session: Arc::clone(session),
                    totals,
                    model_id,
                    model_quality: if is_concrete(model) {
                        4
                    } else if model.is_empty() {
                        0
                    } else {
                        1
                    },
                    time_quality: if entry.at_ms.is_some() {
                        2
                    } else if trajectory_ms.is_some() {
                        1
                    } else {
                        0
                    },
                    keys,
                });
            }
        }
    }
    out
}

/// The prefix of a call's content key (conversation and token counts); every
/// other key is a response id.
const TOKENS_KEY: &str = "antigravity-tokens:";

/// Name every call, then merge calls that share a response id across all
/// stores (union-find): the larger token count of each kind, the best model
/// and time, and the first store's ownership. A content key never joins two
/// calls that both carry response ids and share none. Last, a call no copy
/// named or numbered takes the model its own conversation used most.
fn resolve(stores: &[Arc<DbData>]) -> Vec<Record> {
    let mut models: HashMap<u64, Option<Arc<str>>> = HashMap::new();
    for store in stores {
        for (id, model) in &store.models {
            remember(&mut models, *id, model.clone());
        }
    }
    struct Group {
        candidate: Candidate,
        parent: usize,
        size: usize,
        owner: usize,
        /// Every response id the merged copies carry.
        ids: Vec<Box<str>>,
        /// Whether any merged copy carried a model number.
        numbered: bool,
    }
    fn find(groups: &mut [Group], mut index: usize) -> usize {
        let mut root = index;
        while groups[root].parent != root {
            root = groups[root].parent;
        }
        while index != root {
            let next = groups[index].parent;
            groups[index].parent = root;
            index = next;
        }
        root
    }
    fn merge(groups: &mut [Group], left: usize, right: usize) {
        let (mut a, mut b) = (find(groups, left), find(groups, right));
        if a == b {
            return;
        }
        if groups[a].size < groups[b].size {
            std::mem::swap(&mut a, &mut b);
        }
        let (target, source) = (&groups[a], &groups[b]);
        let first = if target.owner < source.owner {
            target
        } else {
            source
        };
        let (t, s) = (&target.candidate, &source.candidate);
        let best_model = if s.model_quality == t.model_quality {
            // An unnamed copy (named last, below) never beats a named one.
            match (&*t.model, &*s.model) {
                ("", _) => s,
                (_, "") => t,
                _ => &first.candidate,
            }
        } else if s.model_quality > t.model_quality {
            s
        } else {
            t
        };
        let best_time = if s.time_quality > t.time_quality
            || (s.time_quality == t.time_quality && s.at_ms < t.at_ms)
        {
            s
        } else {
            t
        };
        let merged = Candidate {
            at_ms: best_time.at_ms,
            time_quality: best_time.time_quality,
            model: Arc::clone(&best_model.model),
            model_quality: best_model.model_quality,
            totals: Totals {
                uncached: t.totals.uncached.max(s.totals.uncached),
                cached: t.totals.cached.max(s.totals.cached),
                cache_write: t.totals.cache_write.max(s.totals.cache_write),
                output: t.totals.output.max(s.totals.output),
                reasoning: t.totals.reasoning.max(s.totals.reasoning),
            },
            session: Arc::clone(&first.candidate.session),
            model_id: first.candidate.model_id,
            keys: first.candidate.keys.clone(),
        };
        let owner = first.owner;
        let size = groups[a].size + groups[b].size;
        let ids = std::mem::take(&mut groups[b].ids);
        groups[a].ids.extend(ids);
        groups[a].numbered |= groups[b].numbered;
        groups[a].candidate = merged;
        groups[a].owner = owner;
        groups[a].size = size;
        groups[b].parent = a;
    }

    let mut groups: Vec<Group> = Vec::new();
    let mut identities: HashMap<Box<str>, usize> = HashMap::new();
    for store in stores {
        for candidate in &store.candidates {
            let learned = models.get(&candidate.model_id);
            let fallback = match learned {
                Some(None) => None,
                _ => MODEL_IDS
                    .iter()
                    .find(|(id, _)| *id == candidate.model_id)
                    .map(|(_, m)| *m),
            };
            let learned = learned.cloned().flatten();
            let (model, quality): (Arc<str>, u8) = if candidate.model_quality == 4 {
                (Arc::clone(&candidate.model), 4)
            } else if let Some(m) = learned {
                (m, 3)
            } else if let Some(m) = fallback {
                (m.into(), 2)
            } else if !candidate.model.is_empty() {
                (Arc::clone(&candidate.model), candidate.model_quality)
            } else if candidate.model_id > 0 {
                (
                    format!("antigravity-model-{}", candidate.model_id).into(),
                    candidate.model_quality,
                )
            } else {
                // Named after merging: by a copy, else the conversation.
                ("".into(), candidate.model_quality)
            };
            let index = groups.len();
            groups.push(Group {
                candidate: Candidate {
                    model,
                    model_quality: quality,
                    ..candidate.clone()
                },
                parent: index,
                size: 1,
                owner: index,
                ids: candidate
                    .keys
                    .iter()
                    .filter(|k| !k.starts_with(TOKENS_KEY))
                    .cloned()
                    .collect(),
                numbered: candidate.model_id > 0,
            });
            for key in &candidate.keys {
                let Some(existing) = identities.insert(key.clone(), index) else {
                    continue;
                };
                if key.starts_with(TOKENS_KEY) {
                    let (a, b) = (find(&mut groups, index), find(&mut groups, existing));
                    let (x, y) = (&groups[a].ids, &groups[b].ids);
                    if !x.is_empty() && !y.is_empty() && !x.iter().any(|id| y.contains(id)) {
                        continue;
                    }
                }
                merge(&mut groups, index, existing);
            }
        }
    }
    let roots: Vec<&Group> = groups
        .iter()
        .enumerate()
        .filter(|(i, g)| g.parent == *i)
        .map(|(_, g)| g)
        .collect();
    let mut usual: HashMap<&str, HashMap<&str, usize>> = HashMap::new();
    for g in &roots {
        if g.candidate.model_quality == 4 {
            *usual
                .entry(&g.candidate.session)
                .or_default()
                .entry(&g.candidate.model)
                .or_default() += 1;
        }
    }
    let usual: HashMap<&str, Arc<str>> = usual
        .into_iter()
        .filter_map(|(session, counts)| {
            counts
                .into_iter()
                .max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(a.0)))
                .map(|(model, _)| (session, Arc::from(model)))
        })
        .collect();
    roots
        .iter()
        .map(|g| {
            let mut c = g.candidate.clone();
            if c.model.is_empty() {
                c.model = match usual.get(&*c.session) {
                    Some(model) if !g.numbered => Arc::clone(model),
                    _ => "antigravity-unknown".into(),
                };
            }
            let rate = rate_model(&c.model);
            Record {
                at_ms: c.at_ms,
                rate_model: (rate != *c.model).then(|| rate.into()),
                model: Arc::clone(&c.model),
                session: Arc::clone(&c.session),
                totals: c.totals,
                cache_write_1h: 0,
                speed: super::Speed::Standard,
                reported_cost: None,
                dedupe: c.keys.first().cloned(),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests;
