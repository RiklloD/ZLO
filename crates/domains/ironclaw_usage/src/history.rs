//! Token history for the Usage page: what each coding CLI spent, by day,
//! provider and model, priced at list rates. Ported from t3code (MIT,
//! `apps/server/src/usage` and the provider drivers' usage readers): the
//! CLIs' own records are the source, read line by line where they are
//! transcripts, and only lines that can carry usage are parsed.
//!
//! - Claude CLI: [`claude`]. Codex: [`codex`]. Antigravity's per-conversation
//!   SQLite stores: [`antigravity`]. OpenCode's one: [`opencode`]. Prices:
//!   [`pricing`] (LiteLLM).
//! - Copies of one billed call share a dedupe key across the whole scan and
//!   merge keeping each token count's maximum and the first copy's time,
//!   model and session; a Codex session found in more than one file (a moved
//!   rollout) is keyed by its events' content.
//!
//! Files are memoised by size and mtime, and a grown file resumes from where
//! the last scan stopped when the bytes before that point are unchanged.

use std::collections::{HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use chrono::{Local, TimeZone};
use ironclaw_network::NetworkHttpEgress;
use ironclaw_product_contracts::usage::{
    UsageBucket, UsageCostSource, UsageHistory, UsageHistorySource, UsagePricing,
    UsagePricingStatus, UsageSourceStatus, UsageTokenTotals,
};
use sha2::{Digest, Sha256};
use tokio::sync::Mutex;

use crate::http;

mod antigravity;
mod claude;
mod codex;
mod opencode;
mod pricing;
mod store;

pub use store::{SqliteCell, SqliteReadError, SqliteReader, SqliteStore};

const PRICES_TTL: Duration = Duration::from_secs(24 * 3600);
const PRICES_BODY_LIMIT: u64 = 16 * 1024 * 1024;
/// Bytes before a resume point that must still match for a grown file to
/// resume instead of being read again.
const GUARD: u64 = 64;
pub(crate) const MAX_DAYS: u32 = 90;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Format {
    Claude,
    Codex,
    Antigravity,
    OpenCode,
}

impl Format {
    /// Kept in SQLite stores, not in transcripts read line by line.
    fn in_stores(self) -> bool {
        matches!(self, Self::Antigravity | Self::OpenCode)
    }
}

/// One CLI login's transcript roots.
pub(crate) struct HistorySource {
    pub provider: String,
    pub label: String,
    pub format: Format,
    pub roots: Vec<PathBuf>,
}

impl HistorySource {
    /// The Claude logins and Codex under `home`, matching the limit cards
    /// (the second Claude login only when it is a different signed-in
    /// account, as `crate::claude::second_login_dir` decides).
    pub(crate) fn defaults(home: &Path) -> Vec<Self> {
        let second = crate::claude::second_login_dir(home).map(|dir| Self {
            provider: "claude_cli_2".into(),
            label: "Claude CLI 2".into(),
            format: Format::Claude,
            roots: vec![dir.join("projects")],
        });
        [Self {
            provider: "claude_cli".into(),
            label: "Claude CLI".into(),
            format: Format::Claude,
            roots: vec![home.join(".claude").join("projects")],
        }]
        .into_iter()
        .chain(second)
        .chain([Self {
            provider: "codex".into(),
            label: "Codex".into(),
            format: Format::Codex,
            roots: vec![
                home.join(".codex").join("sessions"),
                home.join(".codex").join("archived_sessions"),
            ],
        }])
        .chain([Self {
            provider: "antigravity".into(),
            label: "Antigravity".into(),
            format: Format::Antigravity,
            roots: antigravity::default_roots(
                home,
                std::env::var("ANTIGRAVITY_DATA_DIR").ok().as_deref(),
            ),
        }])
        .chain([Self {
            provider: "opencode".into(),
            label: "OpenCode".into(),
            format: Format::OpenCode,
            roots: vec![opencode::default_root(
                home,
                std::env::var_os("XDG_DATA_HOME").map(PathBuf::from),
            )],
        }])
        .collect()
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Totals {
    uncached: u64,
    cached: u64,
    cache_write: u64,
    output: u64,
    /// A subset of `output`, never added on top.
    reasoning: u64,
}

impl Totals {
    fn sum(&self) -> u64 {
        self.uncached + self.cached + self.cache_write + self.output
    }

    fn add(&mut self, other: &Totals) {
        self.uncached += other.uncached;
        self.cached += other.cached;
        self.cache_write += other.cache_write;
        self.output += other.output;
        self.reasoning += other.reasoning;
    }
}

/// The speed a request was billed at.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
enum Speed {
    #[default]
    Standard,
    Fast,
    Ultrafast,
}

#[derive(Debug, Clone)]
struct Record {
    at_ms: i64,
    model: Arc<str>,
    /// The model priced in `model`'s place, when they differ (an effort or
    /// routing variant priced at its base model).
    rate_model: Option<Arc<str>>,
    session: Arc<str>,
    totals: Totals,
    /// The part of `totals.cache_write` written with a 1-hour TTL.
    cache_write_1h: u64,
    speed: Speed,
    reported_cost: Option<f64>,
    dedupe: Option<Box<str>>,
}

impl Record {
    /// Partial copies of one billed call: each token count's maximum and the
    /// larger reported cost, keeping the first copy's time, model, session
    /// and speed.
    fn merge_copy(&mut self, copy: &Record) {
        let (a, b) = (&mut self.totals, &copy.totals);
        a.uncached = a.uncached.max(b.uncached);
        a.cached = a.cached.max(b.cached);
        a.cache_write = a.cache_write.max(b.cache_write);
        a.output = a.output.max(b.output);
        a.reasoning = a.reasoning.max(b.reasoning);
        self.cache_write_1h = self.cache_write_1h.max(copy.cache_write_1h);
        self.reported_cost = match (self.reported_cost, copy.reported_cost) {
            (Some(x), Some(y)) => Some(x.max(y)),
            (x, y) => x.or(y),
        };
    }
}

/// A JSON token count: a finite positive number, truncated; anything else 0.
fn token_count(value: Option<&serde_json::Value>) -> u64 {
    value
        .and_then(serde_json::Value::as_f64)
        .filter(|n| n.is_finite() && *n > 0.)
        .map_or(0, |n| n.trunc() as u64)
}

#[derive(Debug, Clone, Default)]
struct FileMemo {
    len: u64,
    mtime: Option<SystemTime>,
    records: Vec<Record>,
    /// Where the last complete line ended, a hash of the bytes before it,
    /// and the Codex state at that point.
    resume: u64,
    guard: u64,
    codex: codex::State,
}

struct RateTable {
    rates: pricing::RateTable,
    status: UsagePricingStatus,
    fetched_at: Option<i64>,
}

pub(crate) struct HistoryScanner {
    sources: Vec<HistorySource>,
    files: Arc<std::sync::Mutex<HashMap<PathBuf, FileMemo>>>,
    prices: Mutex<Option<RateTable>>,
    price_file: Option<PathBuf>,
    antigravity: antigravity::Cache,
    opencode: opencode::Cache,
    home_id: Option<String>,
    /// `None` leaves the SQLite stores out.
    sqlite: Option<Arc<dyn SqliteReader>>,
}

/// The same for every backend that reads `home`, and only for those.
fn home_id(home: &Path) -> Option<String> {
    let host = ironclaw_host_os::host_name()?;
    let home = ironclaw_host_os::file::real_path(home).unwrap_or_else(|_| home.to_path_buf());
    let mut hash = Sha256::new();
    hash.update(host.as_bytes());
    hash.update([0]);
    hash.update(home.as_os_str().as_encoded_bytes());
    // Two computers may share a name and a user; not also the folder's inode.
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = std::fs::metadata(&home).ok()?; // silent-ok: no home, no id
        hash.update(meta.ino().to_le_bytes());
        hash.update(meta.dev().to_le_bytes());
    }
    let id = hash.finalize();
    Some(id.iter().take(16).map(|b| format!("{b:02x}")).collect())
}

impl HistoryScanner {
    /// Every CLI's records under `home`.
    pub(crate) fn for_home(home: &Path, sqlite: Arc<dyn SqliteReader>) -> Self {
        let prices = home.join(".ironclaw/usage/litellm-prices.json");
        Self {
            home_id: home_id(home),
            sqlite: Some(sqlite),
            ..Self::new(HistorySource::defaults(home), Some(prices))
        }
    }

    pub(crate) fn new(sources: Vec<HistorySource>, price_file: Option<PathBuf>) -> Self {
        Self {
            sources,
            files: Arc::default(),
            prices: Mutex::new(None),
            price_file,
            antigravity: antigravity::Cache::default(),
            opencode: opencode::Cache::default(),
            home_id: None,
            sqlite: None,
        }
    }

    /// The last `days` days (today included) in the host's time zone.
    pub(crate) async fn history(&self, egress: &dyn NetworkHttpEgress, days: u32) -> UsageHistory {
        let started = std::time::Instant::now();
        let days = days.clamp(1, MAX_DAYS);
        let today = Local::now().date_naive();
        let since = today - chrono::Days::new(u64::from(days - 1));
        let since_ms = Local
            .from_local_datetime(&since.and_hms_opt(0, 0, 0).unwrap_or_default())
            .earliest()
            .map_or(0, |t| t.timestamp_millis());

        let jobs: Vec<(String, String, Format, Vec<PathBuf>)> = self
            .sources
            .iter()
            .filter(|s| !s.format.in_stores())
            .map(|s| {
                (
                    s.provider.clone(),
                    s.label.clone(),
                    s.format,
                    s.roots.clone(),
                )
            })
            .collect();
        let files = Arc::clone(&self.files);
        // silent-ok: a panicked scan reports every source as failed below.
        let scanned = tokio::task::spawn_blocking(move || {
            jobs.into_iter()
                .map(|(provider, label, format, roots)| {
                    let scan = scan_source(&files, format, &roots, since_ms);
                    (provider, label, scan)
                })
                .collect::<Vec<_>>()
        })
        .await
        .unwrap_or_default();
        let mut scanned = scanned;
        for source in self.sources.iter().filter(|s| s.format.in_stores()) {
            let Some(sqlite) = &self.sqlite else { continue };
            let roots = &source.roots;
            let scan = if source.format == Format::OpenCode {
                opencode::scan(&self.opencode, roots, since_ms, sqlite).await
            } else {
                antigravity::scan(&self.antigravity, roots, since_ms, sqlite).await
            };
            scanned.push((source.provider.clone(), source.label.clone(), scan));
        }

        let prices = self.prices(egress).await;
        let rates = prices.as_ref().map(|p| &p.rates);
        let day_of = |at_ms: i64| {
            Local
                .timestamp_millis_opt(at_ms)
                .single()
                .map(|t| t.date_naive())
                .filter(|d| *d >= since && *d <= today)
        };
        let mut buckets: HashMap<BucketKey, Bucket> = HashMap::new();
        // Keyed calls across the whole scan: the merged record and its
        // bucket, `None` when the first copy fell outside the window.
        let mut keyed: HashMap<Box<str>, (Record, Option<BucketKey>)> = HashMap::new();
        let mut order: Vec<Box<str>> = Vec::new();
        let mut sources = Vec::new();
        for (provider, label, scan) in scanned {
            let mut sessions = HashSet::new();
            for record in scan.keyed_records() {
                let key = day_of(record.at_ms).map(|day| {
                    (
                        day.format("%Y-%m-%d").to_string(),
                        provider.clone(),
                        // Effort and routing variants share their base
                        // model's row, as they share its price; a plan's
                        // price list (`opencode_go/`) is no part of the name.
                        record
                            .rate_model
                            .as_deref()
                            .map_or(&*record.model, pricing::bare)
                            .to_string(),
                    )
                });
                if let Some(dedupe) = &record.dedupe {
                    if let Some((held, bucket)) = keyed.get_mut(dedupe) {
                        if bucket.is_some() {
                            held.merge_copy(&record);
                        }
                        continue;
                    }
                    keyed.insert(dedupe.clone(), (record.clone(), key.clone()));
                    order.push(dedupe.clone());
                }
                let Some(key) = key else { continue };
                if !record.session.is_empty() {
                    sessions.insert(record.session.clone());
                }
                // Keyed calls are counted once every copy is merged.
                if record.dedupe.is_none() {
                    buckets.entry(key).or_default().add(&record, rates);
                }
            }
            sources.push(UsageHistorySource {
                provider,
                label,
                status: scan.status,
                scanned_files: scan.scanned_files,
                distinct_sessions: u32::try_from(sessions.len()).unwrap_or(u32::MAX),
                message: scan.message,
            });
        }
        for dedupe in order {
            if let Some((record, Some(key))) = keyed.remove(&dedupe) {
                buckets.entry(key).or_default().add(&record, rates);
            }
        }
        let mut buckets: Vec<UsageBucket> = buckets
            .into_iter()
            .map(|((day, provider, model), b)| b.into_wire(day, provider, model))
            .collect();
        buckets
            .sort_by(|a, b| (&a.day, &a.provider, &a.model).cmp(&(&b.day, &b.provider, &b.model)));
        // The driver logs compactions next to the price cache.
        let compactions = match self.price_file.as_deref().and_then(Path::parent) {
            Some(dir) => {
                crate::compactions::read(&dir.join(crate::compactions::LOG_FILE), since_ms).await
            }
            None => Vec::new(),
        };

        UsageHistory {
            home_id: self.home_id.clone(),
            since_day: since.format("%Y-%m-%d").to_string(),
            until_day: today.format("%Y-%m-%d").to_string(),
            read_at: chrono::Utc::now().timestamp_millis(),
            scan_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            buckets,
            sources,
            compactions,
            pricing: match prices.as_ref() {
                Some(p) => UsagePricing {
                    status: p.status,
                    fetched_at: p.fetched_at,
                    known_models: u32::try_from(p.rates.len()).unwrap_or(u32::MAX),
                },
                None => UsagePricing {
                    status: UsagePricingStatus::Unavailable,
                    fetched_at: None,
                    known_models: 0,
                },
            },
        }
    }

    /// The rate table: in memory for a day, else the disk copy if still
    /// fresh, else fetched; a stale disk copy beats nothing.
    async fn prices(
        &self,
        egress: &dyn NetworkHttpEgress,
    ) -> tokio::sync::MutexGuard<'_, Option<RateTable>> {
        let mut held = self.prices.lock().await;
        let now = chrono::Utc::now().timestamp_millis();
        let fresh = |at: Option<i64>| {
            at.is_some_and(|at| now - at < i64::try_from(PRICES_TTL.as_millis()).unwrap_or(0))
        };
        if held.as_ref().is_some_and(|t| fresh(t.fetched_at)) {
            return held;
        }
        let disk = match &self.price_file {
            Some(file) => read_price_file(file).await,
            None => None,
        };
        if let Some((body, at)) = &disk
            && fresh(Some(*at))
        {
            *held = Some(RateTable {
                rates: pricing::parse(body),
                status: UsagePricingStatus::Cached,
                fetched_at: Some(*at),
            });
            return held;
        }
        match fetch_prices(egress).await {
            Some(body) => {
                if let Some(file) = &self.price_file {
                    if let Some(dir) = file.parent() {
                        #[expect(
                            clippy::let_underscore_must_use,
                            reason = "a missing directory surfaces as the write error traced below"
                        )]
                        let _ = tokio::fs::create_dir_all(dir).await;
                    }
                    if let Err(error) = tokio::fs::write(file, &body).await {
                        tracing::debug!(%error, "could not cache the price table");
                    }
                }
                *held = Some(RateTable {
                    rates: pricing::parse(&body),
                    status: UsagePricingStatus::Fresh,
                    fetched_at: Some(now),
                });
            }
            None => {
                if let Some((body, at)) = disk {
                    *held = Some(RateTable {
                        rates: pricing::parse(&body),
                        status: UsagePricingStatus::Cached,
                        fetched_at: Some(at),
                    });
                }
            }
        }
        held
    }
}

async fn read_price_file(file: &Path) -> Option<(Vec<u8>, i64)> {
    // silent-ok: a missing or unreadable cache just means fetching again.
    let meta = tokio::fs::metadata(file).await.ok()?;
    let at = meta
        .modified()
        .ok()?
        .duration_since(SystemTime::UNIX_EPOCH)
        .ok()?
        .as_millis();
    let body = tokio::fs::read(file).await.ok()?;
    Some((body, i64::try_from(at).ok()?))
}

async fn fetch_prices(egress: &dyn NetworkHttpEgress) -> Option<Vec<u8>> {
    let response = http::get_with_limit(
        egress,
        pricing::PRICES_HOST,
        pricing::PRICES_URL.to_string(),
        Vec::new(),
        PRICES_BODY_LIMIT,
    )
    .await
    .ok()?;
    if response.status != 200 {
        tracing::debug!(status = response.status, "price table request failed");
        return None;
    }
    Some(response.body)
}

/// `(day, provider, model)`.
type BucketKey = (String, String, String);

#[derive(Default)]
struct Bucket {
    totals: Totals,
    cost: f64,
    savings: f64,
    records: u32,
    unpriced: u32,
    reported: u32,
    sessions: HashSet<Arc<str>>,
}

impl Bucket {
    fn add(&mut self, record: &Record, rates: Option<&pricing::RateTable>) {
        self.totals.add(&record.totals);
        self.records += 1;
        if !record.session.is_empty() {
            self.sessions.insert(record.session.clone());
        }
        let priced = pricing::price(rates, record);
        self.cost += priced.cost;
        self.savings += priced.savings;
        match priced.source {
            pricing::CostSource::ProviderReported => self.reported += 1,
            pricing::CostSource::Unpriced => self.unpriced += 1,
            pricing::CostSource::ModelPriced => {}
        }
    }

    fn into_wire(self, day: String, provider: String, model: String) -> UsageBucket {
        UsageBucket {
            day,
            provider,
            model,
            totals: UsageTokenTotals {
                uncached_input_tokens: self.totals.uncached,
                cached_input_tokens: self.totals.cached,
                cache_creation_tokens: self.totals.cache_write,
                output_tokens: self.totals.output,
                reasoning_tokens: self.totals.reasoning,
            },
            cost_usd: self.cost,
            cache_savings_usd: self.savings,
            cost_source: if self.unpriced == self.records {
                UsageCostSource::Unpriced
            } else if self.reported > 0 {
                UsageCostSource::ProviderReported
            } else {
                UsageCostSource::ModelPriced
            },
            records: self.records,
            unpriced_records: self.unpriced,
            sessions: u32::try_from(self.sessions.len()).unwrap_or(u32::MAX),
        }
    }
}

#[derive(Default)]
struct SourceScan {
    records: Vec<Record>,
    /// Where each file's records start in `records`, for transcript sources
    /// whose sessions can sit in several files (a moved Codex rollout).
    file_starts: Vec<usize>,
    status: UsageSourceStatus,
    scanned_files: u32,
    message: Option<String>,
}

impl SourceScan {
    /// The records, with a content key on each event of a session found in
    /// more than one file: moved copies merge, while equal events within a
    /// file stay apart (numbered by occurrence).
    fn keyed_records(&self) -> Vec<Record> {
        let file_of = |index: usize| self.file_starts.partition_point(|s| *s <= index);
        let mut first_file: HashMap<&str, usize> = HashMap::new();
        let mut shared: HashSet<&str> = HashSet::new();
        for (index, r) in self.records.iter().enumerate() {
            if r.session.is_empty() || self.file_starts.is_empty() {
                continue;
            }
            let file = file_of(index);
            if *first_file.entry(&r.session).or_insert(file) != file {
                shared.insert(&r.session);
            }
        }
        let mut occurrences: HashMap<(usize, String), u32> = HashMap::new();
        self.records
            .iter()
            .enumerate()
            .map(|(index, r)| {
                let mut r = r.clone();
                if r.dedupe.is_none() && shared.contains(&*r.session) {
                    let t = &r.totals;
                    let key = format!(
                        "{}|{}|{}|{}|{}|{}|{}|{}",
                        r.session,
                        r.at_ms,
                        r.model,
                        t.uncached,
                        t.cached,
                        t.cache_write,
                        t.output,
                        t.reasoning
                    );
                    let n = occurrences
                        .entry((file_of(index), key.clone()))
                        .or_default();
                    *n += 1;
                    r.dedupe = Some(format!("{key}:{n}").into_boxed_str());
                }
                r
            })
            .collect()
    }
}

fn scan_source(
    memo: &std::sync::Mutex<HashMap<PathBuf, FileMemo>>,
    format: Format,
    roots: &[PathBuf],
    since_ms: i64,
) -> SourceScan {
    let mut paths = Vec::new();
    let mut failed = 0u32;
    let mut any_root = false;
    for root in roots {
        if root.is_dir() {
            any_root = true;
            walk(root, &mut paths, &mut failed);
        }
    }
    if !any_root {
        return SourceScan {
            status: UsageSourceStatus::Missing,
            message: Some("No transcripts on this machine.".into()),
            ..SourceScan::default()
        };
    }
    let since =
        SystemTime::UNIX_EPOCH + Duration::from_millis(u64::try_from(since_ms).unwrap_or(0));
    let mut records = Vec::new();
    let mut file_starts = Vec::new();
    let mut scanned = 0u32;
    for path in paths {
        let Ok(meta) = std::fs::metadata(&path) else {
            failed += 1;
            continue;
        };
        let mtime = meta.modified().ok();
        // A file last written before the window holds nothing in it.
        if mtime.is_some_and(|m| m < since) {
            continue;
        }
        scanned += 1;
        let previous = memo
            .lock()
            .ok()
            .and_then(|m| m.get(&path).cloned())
            .unwrap_or_default();
        let current =
            if previous.len == meta.len() && previous.mtime == mtime && previous.mtime.is_some() {
                previous
            } else {
                match read_file(&path, format, previous, meta.len(), mtime) {
                    Some(memo) => memo,
                    None => {
                        failed += 1;
                        continue;
                    }
                }
            };
        // Only Codex sessions can span files (a moved rollout).
        if format == Format::Codex {
            file_starts.push(records.len());
        }
        // A keyed copy from before the window still claims its call, so a
        // later copy of it is not counted in the window.
        records.extend(
            current
                .records
                .iter()
                .filter(|r| r.dedupe.is_some() || r.at_ms >= since_ms)
                .cloned(),
        );
        if let Ok(mut m) = memo.lock() {
            m.insert(path, current);
        }
    }
    SourceScan {
        records,
        file_starts,
        status: if failed > 0 {
            UsageSourceStatus::Partial
        } else {
            UsageSourceStatus::Ok
        },
        scanned_files: scanned,
        message: (failed > 0).then(|| format!("{failed} transcript files could not be read.")),
    }
}

/// Codex compresses older rollouts (`….jsonl.zst`).
fn is_transcript(path: &Path) -> bool {
    let name = path.to_string_lossy();
    name.ends_with(".jsonl") || name.ends_with(COMPRESSED)
}

const COMPRESSED: &str = ".jsonl.zst";

/// The most a compressed transcript may unpack to: one that says it holds
/// more is broken, and never fills the memory.
const MAX_UNPACKED: u64 = 2 << 30;

/// A compressed transcript unpacked whole; `None` for one that is damaged,
/// empty or too long.
fn unpack(path: &Path) -> Option<Vec<u8>> {
    let file = std::fs::File::open(path).ok()?; // silent-ok: counted as unreadable by the scan
    let mut bytes = Vec::new();
    let read = zstd::Decoder::new(file)
        .and_then(|unpacked| unpacked.take(MAX_UNPACKED + 1).read_to_end(&mut bytes));
    match read {
        Ok(_) if !bytes.is_empty() && bytes.len() as u64 <= MAX_UNPACKED => Some(bytes),
        Ok(_) => None,
        Err(error) => {
            tracing::debug!(%error, "usage: compressed transcript unreadable");
            None
        }
    }
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>, failed: &mut u32) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        *failed += 1;
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        match entry.file_type() {
            Ok(t) if t.is_dir() => walk(&path, out, failed),
            Ok(_) if is_transcript(&path) => out.push(path),
            _ => {}
        }
    }
}

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

/// Fold every whole line of `bytes`; returns where the last one ended.
fn fold_lines(bytes: &[u8], format: Format, memo: &mut FileMemo) -> usize {
    let mut start = 0usize;
    while let Some(nl) = bytes[start..].iter().position(|b| *b == b'\n') {
        let line = &bytes[start..start + nl];
        match format {
            Format::Claude => memo.records.extend(claude::parse(line)),
            Format::Codex => memo.records.extend(codex::parse(line, &mut memo.codex)),
            // Read by their own `scan`, never line by line.
            Format::Antigravity | Format::OpenCode => {}
        }
        start += nl + 1;
    }
    start
}

/// Read `path` from its last resume point when the file only grew and the
/// bytes before that point are unchanged, else from the start. `None` when
/// the file could not be read (not memoised, so the next scan retries).
fn read_file(
    path: &Path,
    format: Format,
    previous: FileMemo,
    len: u64,
    mtime: Option<SystemTime>,
) -> Option<FileMemo> {
    let mut memo = FileMemo {
        len,
        mtime,
        ..FileMemo::default()
    };
    if path.to_string_lossy().ends_with(COMPRESSED) {
        // Read whole each time it changes: an offset into what it unpacks to
        // is no place in the file.
        fold_lines(&unpack(path)?, format, &mut memo);
        return Some(memo);
    }
    let mut file = std::fs::File::open(path).ok()?;
    if previous.resume > 0 && len >= previous.resume {
        let guard_len = previous.resume.min(GUARD);
        let mut window = vec![0u8; usize::try_from(guard_len).ok()?];
        file.seek(SeekFrom::Start(previous.resume - guard_len))
            .ok()?;
        file.read_exact(&mut window).ok()?;
        if fnv1a(&window) == previous.guard {
            memo.records = previous.records;
            memo.codex = previous.codex;
            memo.resume = previous.resume;
        }
    }
    file.seek(SeekFrom::Start(memo.resume)).ok()?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).ok()?;
    let start = fold_lines(&bytes, format, &mut memo);
    // The unterminated tail is left for the next scan, once its writer ends
    // the line.
    memo.resume += start as u64;
    let guard_len = usize::try_from(memo.resume.min(GUARD)).ok()?;
    memo.guard = if start >= guard_len {
        fnv1a(&bytes[start - guard_len..start])
    } else {
        // Fewer new bytes than the guard: hash across the old resume point.
        let mut window = vec![0u8; guard_len];
        file.seek(SeekFrom::Start(memo.resume - guard_len as u64))
            .ok()?;
        file.read_exact(&mut window).ok()?;
        fnv1a(&window)
    };
    Some(memo)
}

fn contains(line: &[u8], marker: &[u8]) -> bool {
    line.windows(marker.len()).any(|w| w == marker)
}

fn parse_ms(value: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|t| t.timestamp_millis())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// No network: the price table comes from a fresh file on disk.
    struct NoEgress;

    #[async_trait::async_trait]
    impl NetworkHttpEgress for NoEgress {
        async fn execute(
            &self,
            _request: ironclaw_network::NetworkHttpRequest,
        ) -> Result<ironclaw_network::NetworkHttpResponse, ironclaw_network::NetworkHttpError>
        {
            panic!("the fresh price file must be used");
        }
    }

    #[tokio::test]
    async fn copies_merge_at_their_largest_and_a_moved_rollout_counts_once() {
        let dir = tempfile::tempdir().unwrap();
        let now = chrono::Utc::now();
        let at = |secs: i64| (now - chrono::Duration::seconds(secs)).to_rfc3339();
        let claude = |output: u64| {
            format!(
                r#"{{"type":"assistant","timestamp":"{}","requestId":"r1","sessionId":"s1","message":{{"id":"m1","model":"claude-opus-5-5","usage":{{"input_tokens":10,"output_tokens":{output}}}}}}}"#,
                at(60)
            ) + "\n"
        };
        // A call first written before the window stays out of it, even when
        // a later copy lands inside (the window starts at local midnight a
        // day ago, so three days back is always outside).
        let straddling = |secs: i64, output: u64| {
            format!(
                r#"{{"type":"assistant","timestamp":"{}","requestId":"r0","sessionId":"s0","message":{{"id":"m0","model":"claude-opus-5-5","usage":{{"input_tokens":1,"output_tokens":{output}}}}}}}"#,
                at(secs)
            ) + "\n"
        };
        // A subagent's stream start, then its final usage in a resumed copy.
        let projects = dir.path().join("claude");
        std::fs::create_dir_all(projects.join("p")).unwrap();
        std::fs::write(projects.join("p/a.jsonl"), claude(1)).unwrap();
        std::fs::write(projects.join("p/b.jsonl"), claude(90)).unwrap();
        std::fs::write(
            projects.join("p/c.jsonl"),
            straddling(3 * 86_400, 5) + &straddling(30, 70),
        )
        .unwrap();
        let rollout = [
            format!(r#"{{"type":"session_meta","timestamp":"{}","payload":{{"id":"c1"}}}}"#, at(50)),
            format!(r#"{{"type":"turn_context","timestamp":"{}","payload":{{"model":"gpt-6.2-sol"}}}}"#, at(49)),
            format!(r#"{{"type":"event_msg","timestamp":"{}","payload":{{"type":"token_count","info":{{"last_token_usage":{{"input_tokens":100,"output_tokens":5}},"total_token_usage":{{"input_tokens":100,"output_tokens":5}}}}}}}}"#, at(48)),
        ]
        .join("\n")
            + "\n";
        // Codex moved the rollout to its archive; both copies remain.
        for sub in ["sessions/2026", "archived_sessions"] {
            std::fs::create_dir_all(dir.path().join(sub)).unwrap();
            std::fs::write(dir.path().join(sub).join("rollout-c1.jsonl"), &rollout).unwrap();
        }
        // An older one it compressed counts too; a damaged one is told as
        // unreadable and costs nothing else.
        let archive = dir.path().join("archived_sessions");
        let older = rollout
            .replace("\"c1\"", "\"c2\"")
            .replace(":100,", ":7,")
            .replace(":5}", ":2}");
        let packed = zstd::encode_all(older.as_bytes(), 3).unwrap();
        std::fs::write(archive.join("rollout-c2.jsonl.zst"), packed).unwrap();
        std::fs::write(archive.join("rollout-c3.jsonl.zst"), [0u8; 4096]).unwrap();
        let prices = dir.path().join("prices.json");
        std::fs::write(
            &prices,
            r#"{"claude-opus-5-5":{"input_cost_per_token":5e-6,"output_cost_per_token":25e-6},
               "openai/gpt-6.2-sol":{"input_cost_per_token":2e-6,"output_cost_per_token":1e-5}}"#,
        )
        .unwrap();
        let scanner = HistoryScanner::new(
            vec![
                HistorySource {
                    provider: "claude_cli".into(),
                    label: "Claude CLI".into(),
                    format: Format::Claude,
                    roots: vec![projects],
                },
                HistorySource {
                    provider: "codex".into(),
                    label: "Codex".into(),
                    format: Format::Codex,
                    roots: vec![
                        dir.path().join("sessions"),
                        dir.path().join("archived_sessions"),
                    ],
                },
            ],
            Some(prices),
        );
        let history = scanner.history(&NoEgress, 2).await;
        let row = |provider: &str| {
            history
                .buckets
                .iter()
                .filter(|b| b.provider == provider)
                .map(|b| {
                    (
                        b.model.as_str(),
                        b.totals.output_tokens,
                        b.records,
                        b.cost_usd,
                    )
                })
                .collect::<Vec<_>>()
        };
        let claude = row("claude_cli");
        assert_eq!(claude.len(), 1, "{claude:?}");
        assert_eq!(
            (claude[0].0, claude[0].1, claude[0].2),
            ("claude-opus-5-5", 90, 1)
        );
        assert!((claude[0].3 - (10. * 5e-6 + 90. * 25e-6)).abs() < 1e-12);
        let codex = row("codex");
        assert_eq!(codex.len(), 1, "{codex:?}");
        assert_eq!(
            (codex[0].1, codex[0].2),
            (5 + 2, 2),
            "the moved copy counts once, the compressed one too"
        );
        assert_eq!(
            history.sources.iter().find_map(|p| p.message.as_deref()),
            Some("1 transcript files could not be read.")
        );
        assert!(codex[0].3 > 0., "priced through the bare alias");
    }

    #[test]
    fn a_grown_file_resumes_and_a_rewritten_one_is_read_again() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.jsonl");
        let line = |id: &str| {
            format!(
                r#"{{"type":"assistant","timestamp":"2026-10-24T10:00:00Z","sessionId":"s","message":{{"id":"{id}","model":"m","usage":{{"input_tokens":1,"output_tokens":1}}}}}}"#
            ) + "\n"
        };
        std::fs::write(&path, line("a")).unwrap();
        let len = std::fs::metadata(&path).unwrap().len();
        let first = read_file(&path, Format::Claude, FileMemo::default(), len, None).unwrap();
        assert_eq!(first.records.len(), 1);
        std::fs::write(&path, line("a") + &line("b")).unwrap();
        let len = std::fs::metadata(&path).unwrap().len();
        let grown = read_file(&path, Format::Claude, first.clone(), len, None).unwrap();
        assert_eq!(grown.records.len(), 2);
        std::fs::write(&path, line("c") + &line("d") + &line("e")).unwrap();
        let len = std::fs::metadata(&path).unwrap().len();
        let rewritten = read_file(&path, Format::Claude, first, len, None).unwrap();
        let ids: Vec<_> = rewritten.records.iter().map(|r| r.dedupe.clone()).collect();
        assert_eq!(
            ids.len(),
            3,
            "a changed prefix reads from the start: {ids:?}"
        );
    }
}
