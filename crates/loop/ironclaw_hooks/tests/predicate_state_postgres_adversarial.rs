//! Adversarial / multi-host tests for [`PostgresPredicateStateBackend`].
//!
//! These cover per-scope LRU eviction under concurrent hosts; the cross-host
//! replay and write-storm cases live in `multi_host_adversarial.rs`. Each
//! "host" is a separate `deadpool` pool over the same database, simulating
//! distinct processes pointing at one Postgres.
//!
//! Gated on a reachable Postgres via `IRONCLAW_HOOKS_POSTGRES_URL` /
//! `DATABASE_URL`; skipped (passing) otherwise — same env-gate pattern as
//! the contract suite. Serialized behind a process-global lock because
//! they share fixed keys against one table.

#![deny(clippy::let_underscore_must_use)]
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use deadpool_postgres::Pool;
use ironclaw_hooks::identity::{ExtensionId, HookId, HookLocalId, HookVersion};
use ironclaw_hooks::postgres_backend::PostgresPredicateStateBackend;
use ironclaw_hooks::predicate_state::{
    InvocationKey, MAX_KEYS_PER_TENANT, PredicateBackendError, PredicateEventId,
    PredicateStateBackend,
};
use ironclaw_host_api::ids::TenantId;

static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn db_url() -> Option<String> {
    std::env::var("IRONCLAW_HOOKS_POSTGRES_URL")
        .or_else(|_| std::env::var("DATABASE_URL"))
        .ok()
}

/// Dedicated schema so this binary cannot collide with the contract-test
/// binary that `cargo test` runs in parallel against the same database.
const TEST_SCHEMA: &str = "hooks_predicate_adversarial_test";

fn build_pool(url: &str) -> Option<Pool> {
    let config = url.parse::<tokio_postgres::Config>().ok()?;
    let manager = deadpool_postgres::Manager::new(config, tokio_postgres::NoTls);
    deadpool_postgres::Pool::builder(manager)
        .max_size(16)
        .post_create(deadpool_postgres::Hook::async_fn(|client, _| {
            Box::pin(async move {
                client
                    .batch_execute(&format!("SET search_path TO {TEST_SCHEMA}"))
                    .await
                    .map_err(|e| deadpool_postgres::HookError::message(e.to_string()))?;
                Ok(())
            })
        }))
        .build()
        .ok()
}

/// Build N independent backends ("hosts") over the same DB, ensure schema,
/// and truncate once so the table starts empty.
async fn hosts(url: &str, n: usize) -> Vec<Arc<PostgresPredicateStateBackend>> {
    // Ensure the isolated schema exists before any pooled connection sets
    // its search_path to it.
    {
        let (client, conn) = tokio_postgres::connect(url, tokio_postgres::NoTls)
            .await
            .expect("connect");
        tokio::spawn(conn);
        client
            .batch_execute(&format!("CREATE SCHEMA IF NOT EXISTS {TEST_SCHEMA}"))
            .await
            .expect("create schema");
    }
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let pool = build_pool(url).expect("pool");
        let backend = PostgresPredicateStateBackend::new(pool.clone());
        backend.run_migrations().await.expect("migrate");
        if i == 0 {
            let client = pool.get().await.expect("client");
            client
                .batch_execute("TRUNCATE TABLE hooks_predicate_invocations, hooks_predicate_values")
                .await
                .expect("truncate");
        }
        out.push(Arc::new(backend));
    }
    out
}

fn hook() -> HookId {
    HookId::derive(
        &ExtensionId::new("ext").unwrap(),
        "1.0",
        &HookLocalId::new("h").unwrap(),
        HookVersion::ONE,
    )
}

fn inv_key(tenant: &str, capability: &str) -> InvocationKey {
    InvocationKey {
        hook_id: hook(),
        tenant_id: TenantId::new(tenant).unwrap(),
        capability: capability.to_string(),
    }
}

fn ev(s: &str) -> PredicateEventId {
    PredicateEventId::new(s).expect("valid event id")
}

fn base() -> DateTime<Utc> {
    DateTime::from_timestamp(1_700_000_000, 0).unwrap()
}

macro_rules! guarded {
    () => {{
        let Some(url) = db_url() else {
            eprintln!("skipping postgres adversarial test: no DB URL set");
            return;
        };
        // Lock recovered-on-poison; serialize across per-test runtimes.
        let guard = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        (url, guard)
    }};
}

/// Per-scope (tenant) LRU quota under concurrent insert pressure across
/// two hosts: a single tenant's distinct-key footprint must be bounded at
/// `MAX_KEYS_PER_TENANT`, and the eviction counter must advance.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[allow(clippy::await_holding_lock)]
async fn per_scope_lru_eviction_bounds_distinct_keys() {
    let (url, _guard) = guarded!();
    let hs = hosts(&url, 2).await;
    let window = Duration::from_secs(3600);

    // Drive distinct keys past the per-tenant quota from two hosts at
    // once. Each key gets one row; strictly increasing ts so LRU victim
    // selection is deterministic.
    let total = MAX_KEYS_PER_TENANT + 50;
    let mut handles = Vec::new();
    for i in 0..total {
        let backend = Arc::clone(&hs[i % 2]);
        let key = inv_key("lru-tenant", &format!("cap.{i}"));
        let ts = base() + chrono::Duration::milliseconds(i as i64);
        handles.push(tokio::spawn(async move {
            backend
                .record_invocation(&key, &ev(&format!("lru-e{i}")), ts, window)
                .await
                .expect("record")
        }));
    }
    for handle in handles {
        handle.await.expect("join");
    }

    // Assert the per-scope bound holds for EVERY scope present. Other
    // test binaries may share this database concurrently, so we check the
    // maximum distinct-key count across all scopes rather than a global
    // total — the LRU quota is per-scope, and no scope may exceed it.
    let pool = build_pool(&url).expect("pool");
    let client = pool.get().await.expect("client");
    let row = client
        .query_one(
            "SELECT COALESCE(MAX(kc), 0)::BIGINT FROM (
                 SELECT COUNT(DISTINCT key_hash) AS kc
                   FROM hooks_predicate_invocations
                  GROUP BY scope_hash
             ) per_scope",
            &[],
        )
        .await
        .expect("count");
    let max_per_scope: i64 = row.get(0);
    assert!(
        max_per_scope as usize <= MAX_KEYS_PER_TENANT,
        "per-scope LRU must bound distinct keys at MAX_KEYS_PER_TENANT for every scope; \
         worst scope had {max_per_scope}"
    );
    let evictions: u64 = hs.iter().map(|h| h.evictions_observed()).sum();
    assert!(
        evictions >= 1,
        "LRU eviction counter must advance when the per-scope quota is exceeded"
    );
}

/// Regression: scope-LRU eviction must take each victim key's per-key
/// advisory lock (via the non-blocking `pg_try_advisory_xact_lock`) before
/// deleting its rows. Before the fix, `enforce_scope_quota` deleted victim
/// rows holding ONLY the scope lock, which produced two failures:
///
///   1. **Deadlock** — a transaction recording the victim key holds that
///      key's per-key lock and then waits for the scope lock inside its own
///      quota pass, while the LRU transaction holds the scope lock and waits
///      on the victim's row locks. Cycle → deadlock.
///   2. **Torn aggregate** — the LRU pass could delete rows for a key while
///      another transaction was actively aggregating that same key under its
///      per-key lock, so the recorder's COUNT/SUM straddled a delete it
///      never serialized against.
///
/// This test drives both pressures at once against ONE scope: a flood of
/// fresh distinct keys (each triggering an eviction pass) concurrently with
/// a flood of distinct-id records against a single "hot" key that is a prime
/// eviction candidate. The fix makes every task complete (no deadlock) under
/// a hard timeout, and keeps the hot key's reported aggregate consistent with
/// its surviving rows (no torn/lost update). Run against a real Postgres via
/// `IRONCLAW_HOOKS_POSTGRES_URL` / `DATABASE_URL`; skipped (passing) otherwise.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
#[allow(clippy::await_holding_lock)]
async fn scope_lru_eviction_serializes_against_victim_writes_no_deadlock() {
    let (url, _guard) = guarded!();
    let hs = hosts(&url, 2).await;
    let window = Duration::from_secs(86_400);
    let tenant = "lru-race-tenant";

    // Seed the scope to exactly the quota with distinct keys, all OLDER than
    // the activity we drive below, so the LRU pass has plenty of stale
    // victims to choose from. The "hot" key is seeded oldest so it is a top
    // eviction candidate while we also hammer it concurrently.
    let hot = inv_key(tenant, "cap.hot");
    hs[0]
        .record_invocation(&hot, &ev("hot-seed"), base(), window)
        .await
        .expect("seed hot key");
    for i in 0..MAX_KEYS_PER_TENANT {
        let k = inv_key(tenant, &format!("seed.{i}"));
        let ts = base() + chrono::Duration::seconds(1 + i as i64);
        hs[0]
            .record_invocation(&k, &ev(&format!("seed-e{i}")), ts, window)
            .await
            .expect("seed key");
    }

    // Concurrent pressure: fresh keys that force eviction passes, plus
    // distinct-id records against the hot key (which holds the hot key's
    // per-key lock during its own transaction). If eviction ignored the
    // victim's per-key lock these would deadlock.
    const FRESH: usize = 60;
    const HOT_HITS: usize = 60;
    let mut handles = Vec::new();
    for i in 0..FRESH {
        let backend = Arc::clone(&hs[i % 2]);
        let k = inv_key(tenant, &format!("fresh.{i}"));
        let ts = base() + chrono::Duration::seconds(10_000 + i as i64);
        handles.push(tokio::spawn(async move {
            // A fresh key may itself be evicted by a later pass; both Ok and
            // a benign overflow are acceptable — what must NOT happen is a
            // hang or an Unavailable (deadlock/serialization) error.
            let result = backend
                .record_invocation(&k, &ev(&format!("fresh-e{i}")), ts, window)
                .await;
            assert!(
                !matches!(result, Err(PredicateBackendError::Unavailable(_))),
                "fresh record must not fail as Unavailable (deadlock/serialization): {result:?}"
            );
        }));
    }
    for i in 0..HOT_HITS {
        let backend = Arc::clone(&hs[i % 2]);
        let hot = hot.clone();
        // All hot-key records share one in-window instant region; distinct
        // ids so each is a real insert (subject to the per-key sample cap).
        let ts = base() + chrono::Duration::seconds(20_000 + i as i64);
        handles.push(tokio::spawn(async move {
            let result = backend
                .record_invocation(&hot, &ev(&format!("hot-e{i}")), ts, window)
                .await;
            assert!(
                !matches!(result, Err(PredicateBackendError::Unavailable(_))),
                "hot record must not fail as Unavailable (deadlock/serialization): {result:?}"
            );
        }));
    }

    // Hard timeout is the deadlock detector: pre-fix this join would hang
    // (or surface a Postgres deadlock-detected error) instead of completing.
    let join_all = async {
        for handle in handles {
            handle.await.expect("task did not panic");
        }
    };
    tokio::time::timeout(Duration::from_secs(60), join_all)
        .await
        .expect("all record tasks completed without deadlock/hang");

    // Consistency: whatever survived for the hot key, the backend's reported
    // aggregate must equal its actual surviving IN-WINDOW row count — no torn
    // aggregate (the bug would let an LRU delete straddle the recorder's
    // COUNT). We read the backend's aggregate FIRST via a no-op replay of a
    // known id, then compare against a window-matched direct COUNT computed
    // with the SAME `now`/cutoff the replay used, so the two are apples-to-
    // apples (an all-rows COUNT would spuriously differ from the in-window
    // aggregate). Reading the backend first also pins the row set: the replay
    // is a no-op (no insert/delete for the hot key), so the direct count that
    // follows observes exactly the rows the replay aggregated.
    let read_now = base() + chrono::Duration::seconds(100_000);
    let reported = hs[0]
        .record_invocation(&hot, &ev("hot-seed"), read_now, window)
        .await
        .expect("hot read");
    let cutoff = read_now - chrono::Duration::from_std(window).unwrap();
    let pool = build_pool(&url).expect("pool");
    let client = pool.get().await.expect("client");
    let hot_hash = ironclaw_hooks::postgres_backend::test_support::invocation_key_hash_bytes(&hot);
    let rows: i64 = client
        .query_one(
            "SELECT COUNT(*)::BIGINT FROM hooks_predicate_invocations \
             WHERE key_hash = $1 AND occurred_at >= $2",
            &[&&hot_hash[..], &cutoff],
        )
        .await
        .expect("count hot rows")
        .get(0);
    assert_eq!(
        reported as i64, rows,
        "hot key's reported aggregate must match its surviving in-window row count (no torn update)"
    );

    // The per-scope quota bound must still hold for this scope.
    let scope = ironclaw_hooks::postgres_backend::test_support::scope_hash_bytes(tenant);
    let distinct: i64 = client
        .query_one(
            "SELECT COUNT(DISTINCT key_hash)::BIGINT FROM hooks_predicate_invocations \
             WHERE scope_hash = $1",
            &[&&scope[..]],
        )
        .await
        .expect("distinct count")
        .get(0);
    assert!(
        distinct as usize <= MAX_KEYS_PER_TENANT,
        "per-scope LRU bound must hold after the concurrent race; had {distinct}"
    );
}
