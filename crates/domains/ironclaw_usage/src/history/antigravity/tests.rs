//! Ported from t3code's `antigravityUsageReader.test.ts`, plus the memo and
//! pricing seams this crate adds. Stores are built with the system `sqlite3`;
//! hosts without it skip these tests, as the driver's own sqlite tests do.

use std::path::Path;

use super::*;

fn varint(mut n: u64) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let byte = (n % 128) as u8;
        n /= 128;
        out.push(if n > 0 { byte | 128 } else { byte });
        if n == 0 {
            return out;
        }
    }
}

fn num(field: u64, value: u64) -> Vec<u8> {
    [varint(field * 8), varint(value)].concat()
}

fn msg(field: u64, bytes: &[u8]) -> Vec<u8> {
    [
        varint(field * 8 + 2),
        varint(bytes.len() as u64),
        bytes.to_vec(),
    ]
    .concat()
}

fn text(field: u64, value: &str) -> Vec<u8> {
    msg(field, value.as_bytes())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02X}")).collect()
}

const TABLES: &str = "CREATE TABLE gen_metadata (idx INTEGER, data BLOB); CREATE TABLE steps (idx INTEGER, metadata BLOB);";

/// Run `sql` against a new store at `path`.
fn seed(sqlite: &Path, path: &Path, sql: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let status = std::process::Command::new(sqlite)
        .arg(path)
        .arg(sql)
        .status()
        .unwrap();
    assert!(status.success(), "seeding {path:?}");
}

fn gen_row(idx: i64, data: &[u8]) -> String {
    format!("INSERT INTO gen_metadata VALUES ({idx}, X'{}');", hex(data))
}

fn step_row(idx: i64, data: &[u8]) -> String {
    format!("INSERT INTO steps VALUES ({idx}, X'{}');", hex(data))
}

async fn read(dir: &Path, since_ms: i64, sqlite: Option<&Path>, cache: &Cache) -> SourceScan {
    scan(cache, &[dir.to_path_buf()], since_ms, sqlite).await
}

fn models(scan: &SourceScan) -> Vec<&str> {
    scan.records.iter().map(|r| &*r.model).collect()
}

#[tokio::test]
async fn generation_and_step_copies_merge_and_retries_keep_their_model() {
    let Some(sqlite) = sqlite_tool() else { return };
    let dir = tempfile::tempdir().unwrap();
    let stamp = num(1, 1_780_000_000);
    let usage = [
        num(2, 100),
        num(3, 40),
        num(4, 5),
        num(5, 20),
        num(9, 10),
        text(11, "response-1"),
    ]
    .concat();
    let retry = [num(1, 1026), num(2, 12), num(3, 3), text(11, "retry-1")].concat();
    let generation = msg(
        1,
        &[
            msg(4, &usage),
            text(19, "Gemini 3 Pro"),
            msg(9, &msg(4, &stamp)),
        ]
        .concat(),
    );
    let step = [msg(9, &usage), msg(8, &stamp), msg(28, &msg(2, &retry))].concat();
    seed(
        &sqlite,
        &dir.path().join("session-1.db"),
        &format!("{TABLES}{}{}", gen_row(0, &generation), step_row(0, &step)),
    );

    let cache = Cache::default();
    let scanned = read(dir.path(), 0, Some(&sqlite), &cache).await;
    assert_eq!(
        scanned.status,
        UsageSourceStatus::Ok,
        "{:?}",
        scanned.message
    );
    assert_eq!(scanned.records.len(), 2, "{:?}", models(&scanned));
    let main = scanned
        .records
        .iter()
        .find(|r| &*r.model == "gemini-3-pro")
        .unwrap();
    assert_eq!(main.at_ms, 1_780_000_000_000);
    assert_eq!(&*main.session, "session-1");
    assert_eq!(
        main.totals,
        Totals {
            uncached: 100,
            cached: 20,
            cache_write: 5,
            output: 40,
            reasoning: 10,
        }
    );
    let retry = scanned
        .records
        .iter()
        .find(|r| &*r.model == "claude-opus-4-6")
        .unwrap();
    assert_eq!(retry.totals.uncached, 12);

    let later = read(dir.path(), 1_780_000_000_001, Some(&sqlite), &cache).await;
    assert!(
        later.records.is_empty(),
        "calls before the window are left out"
    );
}

#[tokio::test]
async fn a_model_less_step_takes_its_generations_model() {
    let Some(sqlite) = sqlite_tool() else { return };
    let dir = tempfile::tempdir().unwrap();
    let mut sql = TABLES.to_string();
    for (idx, name) in ["Gemini 3 Pro", "Claude Opus 4.6"].iter().enumerate() {
        let idx = idx as i64;
        sql += &gen_row(idx, &msg(1, &text(19, name)));
        sql += &step_row(idx, &msg(9, &num(2, 10 + idx as u64)));
    }
    seed(&sqlite, &dir.path().join("model-switch.db"), &sql);
    let scanned = read(dir.path(), 0, Some(&sqlite), &Cache::default()).await;
    assert_eq!(models(&scanned), ["gemini-3-pro", "claude-opus-4-6"]);
}

#[tokio::test]
async fn effort_and_routing_variants_price_at_their_base_model() {
    let Some(sqlite) = sqlite_tool() else { return };
    let dir = tempfile::tempdir().unwrap();
    let shared = [num(2, 100), text(11, "response")].concat();
    let sql = [
        TABLES.to_string(),
        gen_row(0, &msg(1, &text(19, "Gemini 3.7 Flash Control"))),
        step_row(0, &msg(9, &num(2, 10))),
        step_row(1, &msg(9, &[num(1, 1319), num(2, 11)].concat())),
        step_row(2, &msg(9, &[num(1, 1132), num(2, 12)].concat())),
        // Learns its model only by merging with a named generation.
        step_row(5, &msg(9, &shared)),
        gen_row(
            3,
            &msg(
                1,
                &[text(19, "Gemini 3.8 Flash High"), msg(4, &shared)].concat(),
            ),
        ),
    ]
    .concat();
    seed(&sqlite, &dir.path().join("variants.db"), &sql);
    let scanned = read(dir.path(), 0, Some(&sqlite), &Cache::default()).await;
    let pairs: Vec<(&str, Option<&str>)> = scanned
        .records
        .iter()
        .map(|r| (&*r.model, r.rate_model.as_deref()))
        .collect();
    assert_eq!(
        pairs,
        [
            ("gemini-3.7-flash-control", Some("gemini-3.7-flash")),
            ("gemini-3.8-flash-medium", Some("gemini-3.8-flash")),
            ("gemini-3.5-flash-high", Some("gemini-3.5-flash")),
            ("gemini-3.8-flash-high", Some("gemini-3.8-flash")),
        ]
    );

    // Priced through the shared bucket at the base model's rate.
    let rate = |input: f64, output: f64| crate::history::Rate {
        input: input * 1e-6,
        output: output * 1e-6,
        cache_read: input * 1e-6,
        cache_write: input * 1e-6,
    };
    let rates: HashMap<String, crate::history::Rate> = [
        ("gemini-3.7-flash".to_string(), rate(0.75, 3.75)),
        ("gemini-3.8-flash".to_string(), rate(0.75, 3.75)),
        ("gemini-3.5-flash".to_string(), rate(0.5, 3.0)),
    ]
    .into();
    for (record, expected) in scanned.records.iter().zip([7.5e-6, 8.25e-6, 6e-6, 75e-6]) {
        let mut bucket = crate::history::Bucket::default();
        bucket.add(record, Some(&rates));
        assert_eq!(bucket.unpriced, 0, "{}", record.model);
        assert!(
            (bucket.cost - expected).abs() < 1e-12,
            "{}: {}",
            record.model,
            bucket.cost
        );
    }
}

#[tokio::test]
async fn step_only_stores_read_index_files_skip_and_broken_ones_report() {
    let Some(sqlite) = sqlite_tool() else { return };
    let dir = tempfile::tempdir().unwrap();
    // agy 1.5 keeps this index beside its conversations.
    seed(
        &sqlite,
        &dir.path().join("conversation_summaries.db"),
        "CREATE TABLE conversation_summaries (conversation_id TEXT PRIMARY KEY, title TEXT);",
    );
    let usage = [num(1, 246), num(2, 10), num(3, 5)].concat();
    seed(
        &sqlite,
        &dir.path().join("steps.db"),
        &format!(
            "CREATE TABLE steps (idx INTEGER, metadata BLOB);{}",
            step_row(
                0,
                &[msg(9, &usage), msg(8, &num(1, 1_780_000_000))].concat()
            )
        ),
    );
    std::fs::write(dir.path().join("broken.db"), "not a sqlite database").unwrap();

    let scanned = read(dir.path(), 0, Some(&sqlite), &Cache::default()).await;
    assert_eq!(scanned.status, UsageSourceStatus::Partial);
    assert_eq!(scanned.scanned_files, 3);
    assert_eq!(models(&scanned), ["gemini-2.5-pro"]);
    assert_eq!(scanned.records[0].totals.output, 5);
}

#[tokio::test]
async fn a_call_shared_by_two_stores_counts_once_and_unchanged_stores_are_not_reread() {
    let Some(sqlite) = sqlite_tool() else { return };
    let dir = tempfile::tempdir().unwrap();
    let stamp = num(1, 1_780_000_000);
    let shared = |model: u64| [num(1, model), num(2, 30), text(11, "r-shared")].concat();
    // The walk visits `a/nested.db` before `a-db.db`, so it owns the call.
    seed(
        &sqlite,
        &dir.path().join("a").join("nested.db"),
        &format!(
            "{TABLES}{}",
            step_row(0, &[msg(9, &shared(1026)), msg(8, &stamp)].concat())
        ),
    );
    seed(
        &sqlite,
        &dir.path().join("a-db.db"),
        &format!(
            "{TABLES}{}",
            step_row(0, &[msg(9, &shared(246)), msg(8, &stamp)].concat())
        ),
    );

    let cache = Cache::default();
    let first = read(dir.path(), 0, Some(&sqlite), &cache).await;
    assert_eq!(first.records.len(), 1, "{:?}", models(&first));
    let only = &first.records[0];
    assert_eq!(&*only.session, "nested");
    assert_eq!(&*only.model, "claude-opus-4-6");
    assert_eq!(only.dedupe.as_deref(), Some("antigravity:11:r-shared"));
    assert_eq!(first.scanned_files, 2);

    // Without sqlite3 the memo alone answers, so nothing was read again.
    let memo = read(dir.path(), 0, None, &cache).await;
    assert_eq!(memo.status, UsageSourceStatus::Ok);
    assert_eq!(memo.records.len(), 1);

    // New rows land in the `-wal` first: its appearance invalidates the memo.
    std::fs::write(dir.path().join("a-db.db-wal"), b"pending").unwrap();
    let stale = read(dir.path(), 0, None, &cache).await;
    assert_eq!(stale.status, UsageSourceStatus::Partial);
    assert!(stale.message.unwrap().contains("sqlite3"));
}

#[tokio::test]
async fn conversations_folders_are_found_under_profiles_and_missing_roots_report_missing() {
    let Some(sqlite) = sqlite_tool() else { return };
    let home = tempfile::tempdir().unwrap();
    let roots = default_roots(home.path(), None);
    let cache = Cache::default();
    let none = scan(&cache, &roots, 0, Some(&sqlite)).await;
    assert_eq!(none.status, UsageSourceStatus::Missing);

    let usage = [num(1, 1533), num(2, 3436), num(3, 777), num(5, 51_133)].concat();
    seed(
        &sqlite,
        &home
            .path()
            .join(".ironclaw/antigravity/profile/antigravity-acp/conversations/c1.db"),
        &format!(
            "{TABLES}{}",
            gen_row(
                0,
                &msg(
                    1,
                    &[
                        msg(17, &msg(2, &usage)),
                        text(19, "gemini-4-neon"),
                        text(21, "Gemini 4 Neon (Medium)"),
                    ]
                    .concat()
                )
            )
        ),
    );
    let found = scan(&cache, &roots, 0, Some(&sqlite)).await;
    assert_eq!(found.status, UsageSourceStatus::Ok, "{:?}", found.message);
    assert_eq!(models(&found), ["gemini-4-neon"]);
    assert_eq!(found.records[0].rate_model, None);
    assert_eq!(found.records[0].totals.cached, 51_133);
}

#[test]
fn configured_data_dirs_replace_agys_own_but_keep_the_profiles() {
    let home = Path::new("/h");
    let roots = default_roots(home, Some(" ~/one , /two ,"));
    assert_eq!(
        roots,
        [
            home.join("one"),
            PathBuf::from("/two"),
            home.join(".hermes/plugin-data/t3code/antigravity/profile/antigravity-acp"),
            home.join(".ironclaw/antigravity/profile/antigravity-acp"),
        ]
    );
    assert_eq!(default_roots(home, None).len(), DATA_DIRS.len() + 2);
}

#[test]
fn names_normalise_and_variants_share_a_price() {
    assert_eq!(model_name("Gemini 4 Neon (Medium)"), "gemini-4-neon-medium");
    assert_eq!(model_name("Claude 4.6 Opus"), "claude-opus-4-6");
    assert_eq!(model_name("Claude Opus 4.6"), "claude-opus-4-6");
    assert!(is_concrete("gemini-4-neon"));
    assert!(!is_concrete("gemini-3-flash-agent-a"));
    assert!(!is_concrete("model_placeholder_m533"));
    assert_eq!(rate_model("gemini-4-neon-medium"), "gemini-4-neon");
    assert_eq!(rate_model("gemini-3.5-flash-extra-low"), "gemini-3.5-flash");
    assert_eq!(rate_model("gemini-pro-orchestrator-neon"), "gemini-4-neon");
    assert_eq!(rate_model("gemini-3-flash-b"), "gemini-3.5-flash");
    assert_eq!(rate_model("gemini-3-flash"), "gemini-3-flash-preview");
    assert_eq!(rate_model("claude-opus-4-6"), "claude-opus-4-6");
}

#[tokio::test]
async fn a_store_from_before_the_window_still_dates_the_call_it_shares() {
    let Some(sqlite) = sqlite_tool() else { return };
    let dir = tempfile::tempdir().unwrap();
    let before = 1_780_000_000u64;
    // The subagent's own store, closed before the window, dates the call.
    let old = dir.path().join("child.db");
    seed(
        &sqlite,
        &old,
        &format!(
            "{TABLES}{}",
            step_row(
                0,
                &[
                    msg(9, &[num(1, 1533), num(2, 40), text(11, "r-x")].concat()),
                    msg(8, &num(1, before)),
                ]
                .concat()
            )
        ),
    );
    std::fs::File::options()
        .write(true)
        .open(&old)
        .unwrap()
        .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(before))
        .unwrap();
    // The parent's copy has no time of its own, so it falls back to now.
    seed(
        &sqlite,
        &dir.path().join("parent.db"),
        &format!(
            "{TABLES}{}",
            step_row(0, &msg(9, &[num(2, 40), text(11, "r-x")].concat()))
        ),
    );
    let since_ms = i64::try_from(before + 3600).unwrap() * 1000;
    let scanned = read(dir.path(), since_ms, Some(&sqlite), &Cache::default()).await;
    assert!(
        scanned.records.is_empty(),
        "the shared call happened before the window: {:?}",
        models(&scanned)
    );
    let all = read(dir.path(), 0, Some(&sqlite), &Cache::default()).await;
    assert_eq!(models(&all), ["gemini-4-neon"], "named by the older store");
}

#[tokio::test]
async fn an_id_less_call_written_three_times_counts_once_and_strays_take_the_usual_model() {
    let Some(sqlite) = sqlite_tool() else { return };
    let dir = tempfile::tempdir().unwrap();
    // Older agy: no response ids; the generation repeats its usage as a
    // retry, and the step carries a third copy with a later time.
    let call =
        |uncached: u64, cached: u64| [num(2, uncached), num(5, cached), num(3, 129)].concat();
    let generation = |uncached, cached, at| {
        msg(
            1,
            &[
                msg(4, &call(uncached, cached)),
                msg(17, &msg(2, &call(uncached, cached))),
                text(19, "Gemini 4 Argon (Trial)"),
                msg(9, &msg(4, &num(1, at))),
            ]
            .concat(),
        )
    };
    let step = |uncached, cached, at, named: bool| {
        let model = if named {
            msg(24, &text(12, "Gemini 4 Argon (Medium)"))
        } else {
            Vec::new()
        };
        [msg(9, &call(uncached, cached)), msg(8, &num(1, at)), model].concat()
    };
    let sql = [
        TABLES.to_string(),
        gen_row(0, &generation(18_505, 0, 1_780_000_000)),
        step_row(1, &step(18_505, 0, 1_780_000_008, true)),
        gen_row(1, &generation(3_390, 16_451, 1_780_000_009)),
        step_row(3, &step(3_390, 16_451, 1_780_000_014, true)),
        // A step with neither a name nor a model number.
        step_row(5, &step(2_433, 26_240, 1_780_000_020, false)),
    ]
    .concat();
    seed(&sqlite, &dir.path().join("argon.db"), &sql);
    let scanned = read(dir.path(), 0, Some(&sqlite), &Cache::default()).await;
    let mut seen: Vec<(u64, &str)> = scanned
        .records
        .iter()
        .map(|r| {
            (
                r.totals.uncached,
                r.rate_model.as_deref().unwrap_or(&r.model),
            )
        })
        .collect();
    seen.sort_unstable();
    assert_eq!(
        seen,
        [
            (2_433, "gemini-4-argon"),
            (3_390, "gemini-4-argon"),
            (18_505, "gemini-4-argon"),
        ],
        "three calls, each once, all priced as Argon"
    );
    let first = scanned
        .records
        .iter()
        .find(|r| r.totals.uncached == 18_505)
        .unwrap();
    assert_eq!(first.at_ms, 1_780_000_000_000, "the earliest copy's time");
}

#[tokio::test]
async fn equal_counts_never_join_calls_with_different_ids_or_rename_a_numbered_call() {
    let Some(sqlite) = sqlite_tool() else { return };
    let dir = tempfile::tempdir().unwrap();
    let named = |id: &str, uncached: u64| {
        msg(
            1,
            &[
                msg(4, &[num(2, uncached), num(3, 7), text(11, id)].concat()),
                text(19, "gemini-4-neon"),
            ]
            .concat(),
        )
    };
    let sql = [
        // agy's own WAL journal, closed the way agy closes it (below).
        "PRAGMA journal_mode=WAL;".to_string(),
        TABLES.to_string(),
        // Two different calls that happen to bill the same counts.
        gen_row(0, &named("r-1", 500)),
        gen_row(1, &named("r-2", 500)),
        gen_row(2, &named("r-3", 900)),
        // A model number nobody names: its step copy has no model at all.
        gen_row(
            3,
            &msg(1, &msg(4, &[num(1, 1700), num(2, 42), num(3, 1)].concat())),
        ),
        step_row(3, &msg(9, &[num(2, 42), num(3, 1)].concat())),
    ]
    .concat();
    let db = dir.path().join("neon.db");
    seed(&sqlite, &db, &sql);
    for side in ["-wal", "-shm"] {
        let mut path = db.as_os_str().to_owned();
        path.push(side);
        // silent-ok: the CLI may have removed it already.
        let _removed = std::fs::remove_file(path);
    }
    let scanned = read(dir.path(), 0, Some(&sqlite), &Cache::default()).await;
    assert_eq!(
        scanned.status,
        UsageSourceStatus::Ok,
        "{:?}",
        scanned.message
    );
    let mut seen: Vec<(u64, &str)> = scanned
        .records
        .iter()
        .map(|r| (r.totals.uncached, &*r.model))
        .collect();
    seen.sort_unstable();
    assert_eq!(
        seen,
        [
            (42, "antigravity-model-1700"),
            (500, "gemini-4-neon"),
            (500, "gemini-4-neon"),
            (900, "gemini-4-neon"),
        ]
    );
}

/// No network: the price table comes from a fresh file on disk.
struct NoEgress;

#[async_trait::async_trait]
impl ironclaw_network::NetworkHttpEgress for NoEgress {
    async fn execute(
        &self,
        _request: ironclaw_network::NetworkHttpRequest,
    ) -> Result<ironclaw_network::NetworkHttpResponse, ironclaw_network::NetworkHttpError> {
        panic!("the fresh price file must be used");
    }
}

#[tokio::test]
async fn the_history_prices_antigravity_variants_in_their_base_models_row() {
    let Some(sqlite) = sqlite_tool() else { return };
    let dir = tempfile::tempdir().unwrap();
    let conversations = dir.path().join("conversations");
    let now = u64::try_from(chrono::Utc::now().timestamp()).unwrap();
    let call = |id: &str, uncached: u64, at: u64, name: &str| {
        gen_row(
            0,
            &msg(
                1,
                &[
                    msg(4, &[num(2, uncached), num(3, 10), text(11, id)].concat()),
                    text(21, name),
                    msg(9, &msg(4, &num(1, at))),
                ]
                .concat(),
            ),
        )
    };
    seed(
        &sqlite,
        &conversations.join("a.db"),
        &format!(
            "{TABLES}{}",
            call("r-1", 1_000_000, now - 60, "Gemini 4 Neon")
        ),
    );
    seed(
        &sqlite,
        &conversations.join("b.db"),
        &format!(
            "{TABLES}{}",
            call("r-2", 2_000_000, now - 30, "Gemini 4 Neon (Medium)")
        ),
    );
    let prices = dir.path().join("model-prices.json");
    std::fs::write(
        &prices,
        r#"{"maker":{"models":{"gemini-4-neon":{"cost":{"input":3,"output":15,"cache_read":0.15}}}}}"#,
    )
    .unwrap();
    let scanner = crate::history::HistoryScanner::new(
        vec![crate::history::HistorySource {
            provider: "antigravity".into(),
            label: "Antigravity".into(),
            format: crate::history::Format::Antigravity,
            roots: vec![dir.path().to_path_buf()],
        }],
        Some(prices),
    );
    let history = scanner.history(&NoEgress, 2).await;
    let rows: Vec<(&str, f64, u32)> = history
        .buckets
        .iter()
        .map(|b| (b.model.as_str(), b.cost_usd, b.records))
        .collect();
    assert_eq!(rows.len(), 1, "one row for both variants: {rows:?}");
    let (model, cost, records) = rows[0];
    assert_eq!((model, records), ("gemini-4-neon", 2));
    assert!(
        (cost - 9.0003).abs() < 1e-9,
        "3M input at $3/M + 20 output: {cost}"
    );
    assert_eq!(history.sources[0].distinct_sessions, 2);
}
