use super::*;

const TABLES: &str = "\
    CREATE TABLE session_v2 (id TEXT, fork_session_id TEXT, fork_boundary TEXT, time_created INTEGER);\
    CREATE TABLE session_message (id TEXT, session_id TEXT, type TEXT, seq INTEGER, time_created INTEGER, data TEXT);";

fn driver() -> Arc<dyn SqliteReader> {
    Arc::new(crate::history::store::testing::Driver)
}

async fn seed(path: &Path, sql: &str) {
    let db = libsql::Builder::new_local(path).build().await.unwrap();
    db.connect().unwrap().execute_batch(sql).await.unwrap();
}

fn row(id: &str, session: &str, kind: &str, seq: i64, at: i64, data: &str) -> String {
    format!(
        "INSERT INTO session_message VALUES ('{id}', '{session}', '{kind}', {seq}, {at}, '{data}');"
    )
}

fn data(model: &str, vendor: &str, input: u64, cost: f64) -> String {
    format!(
        r#"{{"model":{{"id":"{model}","providerID":"{vendor}"}},"cost":{cost},"tokens":{{"input":{input},"output":5,"reasoning":2,"cache":{{"read":30,"write":4}}}},"content":"left out"}}"#
    )
}

fn seen(scan: &SourceScan) -> Vec<(&str, u64)> {
    scan.records
        .iter()
        .map(|r| (&*r.session, r.totals.uncached))
        .collect()
}

#[tokio::test]
async fn messages_carry_their_tokens_cost_and_price_list() {
    let dir = tempfile::tempdir().unwrap();
    let sql = [
        TABLES.to_string(),
        row(
            "m1",
            "s1",
            "assistant",
            1,
            1_000,
            &data("claude-opus-5-5", "anthropic", 10, 0.25),
        ),
        row(
            "m2",
            "s1",
            "assistant",
            2,
            2_000,
            &data("glm-5.4", "opencode-go", 20, 0.),
        ),
        row(
            "m3",
            "s1",
            "compaction",
            3,
            3_000,
            &data("big-free", "opencode", 40, 0.),
        ),
        // Not a model's answer, no tokens, not JSON, before the window.
        row(
            "m4",
            "s1",
            "user",
            4,
            4_000,
            &data("glm-5.4", "zai", 80, 0.),
        ),
        row("m5", "s1", "assistant", 5, 5_000, r#"{"model":{"id":"x"}}"#),
        row("m6", "s1", "assistant", 6, 6_000, "{"),
        row(
            "m7",
            "s1",
            "assistant",
            0,
            10,
            &data("glm-5.4", "zai", 160, 0.),
        ),
    ]
    .concat();
    seed(&dir.path().join(MAIN_STORE), &sql).await;
    std::fs::write(dir.path().join("notes.db"), "another program's").unwrap();

    let scan = scan(
        &Cache::default(),
        &[dir.path().to_path_buf()],
        500,
        &driver(),
    )
    .await;
    assert_eq!(scan.status, UsageSourceStatus::Ok, "{:?}", scan.message);
    assert_eq!(seen(&scan), [("s1", 10), ("s1", 20), ("s1", 40)]);
    let [opus, go, free] = &scan.records[..] else {
        panic!("three messages");
    };
    assert_eq!(
        opus.totals,
        Totals {
            uncached: 10,
            cached: 30,
            cache_write: 4,
            output: 7,
            reasoning: 2,
        }
    );
    assert_eq!((opus.at_ms, opus.reported_cost), (1_000, Some(0.25)));
    assert_eq!(go.reported_cost, None, "no price known, not free");
    assert_eq!(go.rate_model.as_deref(), Some("opencode_go/glm-5.4"));
    assert_eq!(free.reported_cost, Some(0.), "a free model costs nothing");
}

#[tokio::test]
async fn a_forks_copies_and_a_message_kept_twice_count_once() {
    let dir = tempfile::tempdir().unwrap();
    let call = |input| data("glm-5.4", "zai", input, 0.);
    let sql = [
        TABLES.to_string(),
        "INSERT INTO session_v2 VALUES ('child', 'parent', '{\"type\":\"through\",\"messageID\":\"p2\"}', 2500);".to_string(),
        row("p1", "parent", "assistant", 1, 1_000, &call(1)),
        row("p2", "parent", "assistant", 2, 2_000, &call(2)),
        row("p3", "parent", "assistant", 3, 3_000, &call(3)),
        row("c1", "child", "assistant", 1, 1_000, &call(1)),
        row("c2", "child", "assistant", 2, 2_000, &call(2)),
        // The fork's own answer, at the number its parent also reached.
        row("c3", "child", "assistant", 3, 3_100, &call(4)),
    ]
    .concat();
    seed(&dir.path().join(MAIN_STORE), &sql).await;
    // From before the store; `p1` was taken over by it.
    let old = dir.path().join("storage/message/parent");
    std::fs::create_dir_all(&old).unwrap();
    let file = |id: &str, input: u64| {
        format!(
            r#"{{"id":"{id}","sessionID":"parent","role":"assistant","modelID":"glm-5.4","providerID":"zai","time":{{"created":1000}},"tokens":{{"input":{input}}}}}"#
        )
    };
    std::fs::write(old.join("p1.json"), file("p1", 1)).unwrap();
    std::fs::write(old.join("p0.json"), file("p0", 9)).unwrap();

    let cache = Cache::default();
    let roots = [dir.path().to_path_buf()];
    let first = scan(&cache, &roots, 0, &driver()).await;
    let mut calls: HashMap<&str, u64> = HashMap::new();
    for r in &first.records {
        calls.insert(r.dedupe.as_deref().unwrap(), r.totals.uncached);
    }
    let mut inputs: Vec<u64> = calls.into_values().collect();
    inputs.sort_unstable();
    assert_eq!(inputs, [1, 2, 3, 4, 9]);
    assert_eq!(first.records.len(), 6, "only the shared key is there twice");

    // A shorter window is answered from what the longer one read.
    let held = |cache: &Cache| {
        Arc::clone(&cache.stores.lock().unwrap()[&roots[0].join(MAIN_STORE)].records)
    };
    let before = held(&cache);
    let later = scan(&cache, &roots, 2_900, &driver()).await;
    assert_eq!(later.records.iter().filter(|r| r.at_ms < 2_900).count(), 0);
    assert!(Arc::ptr_eq(&before, &held(&cache)));
}

#[tokio::test]
async fn a_missing_folder_and_an_unknown_store_are_told_apart() {
    let dir = tempfile::tempdir().unwrap();
    let none = scan(&Cache::default(), &[dir.path().join("none")], 0, &driver()).await;
    assert_eq!(none.status, UsageSourceStatus::Missing);
    seed(
        &dir.path().join("opencode-dev.db"),
        "CREATE TABLE other (x);",
    )
    .await;
    let odd = scan(&Cache::default(), &[dir.path().to_path_buf()], 0, &driver()).await;
    assert_eq!(odd.status, UsageSourceStatus::Partial);
}

#[test]
fn the_data_folder_follows_xdg() {
    let home = Path::new("/h");
    assert_eq!(default_root(home, None), home.join(".local/share/opencode"));
    assert_eq!(
        default_root(home, Some("rel".into())),
        home.join(".local/share/opencode")
    );
    #[cfg(unix)]
    assert_eq!(
        default_root(home, Some("/data".into())),
        Path::new("/data/opencode")
    );
}
