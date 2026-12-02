//! Shared conformance suite for the optional vector ANN index.
//!
//! Every scenario runs the same writes against the in-memory backend (the
//! exact brute-force reference) and each durable backend, then compares
//! `Filter::VectorNearest` results:
//!
//! - libSQL — the bundled build ships the native vector extension, so a
//!   declared `IndexKind::Vector` must be served by the ANN plan;
//! - PostgreSQL with pgvector (`pgvector/pgvector` image) — ANN plan;
//! - PostgreSQL without pgvector (`postgres:*-alpine`) — the declaration
//!   succeeds and every query falls back to the brute-force plan.
//!
//! PostgreSQL legs use `IRONCLAW_FILESYSTEM_POSTGRES_URL` / `DATABASE_URL`
//! when set (no plan expectation then), otherwise testcontainers, and skip
//! when neither is reachable or `IRONCLAW_SKIP_POSTGRES_TESTS` is set.

use std::time::{Duration, Instant};

use ironclaw_filesystem::{
    AtomicSubtreeEntry, CasExpectation, Entry, Filter, InMemoryBackend, IndexKey, IndexKind,
    IndexName, IndexSpec, IndexValue, LibSqlRootFilesystem, Page, PostgresRootFilesystem,
    RecordKind, RootFilesystem, VectorSearchPlan,
};
use ironclaw_host_api::path::VirtualPath;

// ─── Backends ──────────────────────────────────────────────────────────────

enum Durable {
    LibSql {
        filesystem: LibSqlRootFilesystem,
        db_path: std::path::PathBuf,
        _dir: tempfile::TempDir,
    },
    Postgres {
        filesystem: PostgresRootFilesystem,
        url: String,
    },
}

struct Lane {
    name: &'static str,
    durable: Durable,
    /// `Some(plan)` when the lane's plan for a declared index is known.
    declared_plan: Option<VectorSearchPlan>,
}

impl Lane {
    fn fs(&self) -> &dyn RootFilesystem {
        match &self.durable {
            Durable::LibSql { filesystem, .. } => filesystem,
            Durable::Postgres { filesystem, .. } => filesystem,
        }
    }

    async fn plan(&self, path: &VirtualPath, key: &IndexKey, dim: u32) -> VectorSearchPlan {
        match &self.durable {
            Durable::LibSql { filesystem, .. } => {
                filesystem.vector_search_plan(path, key, dim).await
            }
            Durable::Postgres { filesystem, .. } => {
                filesystem.vector_search_plan(path, key, dim).await
            }
        }
        .unwrap()
    }

    /// A fresh filesystem instance over the same database (process restart).
    async fn reopen(&self) -> Durable {
        match &self.durable {
            Durable::LibSql { db_path, .. } => {
                let dir = tempfile::tempdir().unwrap();
                let db =
                    std::sync::Arc::new(libsql::Builder::new_local(db_path).build().await.unwrap());
                let filesystem = LibSqlRootFilesystem::new(db).unwrap();
                filesystem.run_migrations().await.unwrap();
                Durable::LibSql {
                    filesystem,
                    db_path: db_path.clone(),
                    _dir: dir,
                }
            }
            Durable::Postgres { url, .. } => Durable::Postgres {
                filesystem: postgres_filesystem(url).await.unwrap(),
                url: url.clone(),
            },
        }
    }

    fn assert_declared_plan(&self, plan: VectorSearchPlan) {
        if let Some(expected) = self.declared_plan {
            assert_eq!(
                plan, expected,
                "{}: unexpected vector search plan",
                self.name
            );
        }
    }
}

async fn libsql_lane() -> Lane {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("vector-ann.db");
    let db = std::sync::Arc::new(libsql::Builder::new_local(&db_path).build().await.unwrap());
    let filesystem = LibSqlRootFilesystem::new(db).unwrap();
    filesystem.run_migrations().await.unwrap();
    Lane {
        name: "libsql",
        durable: Durable::LibSql {
            filesystem,
            db_path,
            _dir: dir,
        },
        declared_plan: Some(VectorSearchPlan::Ann),
    }
}

struct Container {
    url: String,
    _container: testcontainers_modules::testcontainers::ContainerAsync<
        testcontainers_modules::postgres::Postgres,
    >,
}

static PGVECTOR_CONTAINER: tokio::sync::OnceCell<Option<Container>> =
    tokio::sync::OnceCell::const_new();
static PLAIN_POSTGRES_CONTAINER: tokio::sync::OnceCell<Option<Container>> =
    tokio::sync::OnceCell::const_new();

async fn start_container(name: &str, tag: &str) -> Option<Container> {
    use testcontainers_modules::testcontainers::{ImageExt, runners::AsyncRunner};
    let image = testcontainers_modules::postgres::Postgres::default()
        .with_db_name("ironclaw_test")
        .with_user("postgres")
        .with_password("postgres")
        .with_name(name)
        .with_tag(tag);
    let container = match image.start().await {
        Ok(container) => container,
        Err(error) => {
            eprintln!("skipping {name}:{tag} vector ANN lane: docker unavailable ({error})");
            return None;
        }
    };
    let host = container.get_host().await.ok()?;
    let port = container.get_host_port_ipv4(5432).await.ok()?;
    Some(Container {
        url: format!("postgres://postgres:postgres@{host}:{port}/ironclaw_test"),
        _container: container,
    })
}

async fn postgres_filesystem(url: &str) -> Option<PostgresRootFilesystem> {
    let config = url.parse::<tokio_postgres::Config>().ok()?;
    let manager = deadpool_postgres::Manager::new(config, tokio_postgres::NoTls);
    let pool = deadpool_postgres::Pool::builder(manager)
        .max_size(4)
        .build()
        .ok()?;
    let filesystem = PostgresRootFilesystem::new(pool);
    filesystem.run_migrations().await.ok()?;
    Some(filesystem)
}

async fn postgres_lanes() -> Vec<Lane> {
    if std::env::var("IRONCLAW_SKIP_POSTGRES_TESTS").is_ok() {
        return Vec::new();
    }
    let mut lanes = Vec::new();
    if let Ok(url) =
        std::env::var("IRONCLAW_FILESYSTEM_POSTGRES_URL").or_else(|_| std::env::var("DATABASE_URL"))
    {
        if let Some(filesystem) = postgres_filesystem(&url).await {
            lanes.push(Lane {
                name: "postgres(env)",
                durable: Durable::Postgres { filesystem, url },
                declared_plan: None,
            });
        }
        return lanes;
    }
    let pgvector = PGVECTOR_CONTAINER
        .get_or_init(|| start_container("pgvector/pgvector", "pg16"))
        .await;
    if let Some(container) = pgvector
        && let Some(filesystem) = postgres_filesystem(&container.url).await
    {
        lanes.push(Lane {
            name: "postgres+pgvector",
            durable: Durable::Postgres {
                filesystem,
                url: container.url.clone(),
            },
            declared_plan: Some(VectorSearchPlan::Ann),
        });
    }
    let plain = PLAIN_POSTGRES_CONTAINER
        .get_or_init(|| start_container("postgres", "16-alpine"))
        .await;
    if let Some(container) = plain
        && let Some(filesystem) = postgres_filesystem(&container.url).await
    {
        lanes.push(Lane {
            name: "postgres(no pgvector)",
            durable: Durable::Postgres {
                filesystem,
                url: container.url.clone(),
            },
            declared_plan: Some(VectorSearchPlan::BruteForce),
        });
    }
    lanes
}

async fn all_lanes() -> Vec<Lane> {
    let mut lanes = vec![libsql_lane().await];
    lanes.extend(postgres_lanes().await);
    lanes
}

// ─── Data helpers ──────────────────────────────────────────────────────────

/// Deterministic xorshift generator so every run sees the same vectors.
struct Rng(u64);

impl Rng {
    fn next_f32(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        ((self.0 >> 40) as f32 / (1u64 << 24) as f32) * 2.0 - 1.0
    }

    fn vector(&mut self, dim: usize) -> Vec<f32> {
        (0..dim).map(|_| self.next_f32()).collect()
    }
}

fn blob(vector: &[f32]) -> Vec<u8> {
    vector
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect()
}

fn key(name: &str) -> IndexKey {
    IndexKey::new(name).unwrap()
}

fn unique_prefix(tag: &str) -> VirtualPath {
    VirtualPath::new(format!(
        "/memory/ann_{tag}_{}",
        uuid::Uuid::new_v4().simple()
    ))
    .unwrap()
}

fn child(prefix: &VirtualPath, leaf: &str) -> VirtualPath {
    VirtualPath::new(format!("{}/{leaf}", prefix.as_str())).unwrap()
}

fn chunk(indexed: &[(&IndexKey, IndexValue)]) -> Entry {
    let mut entry =
        Entry::record(RecordKind::new("chunk").unwrap(), &serde_json::json!({})).unwrap();
    for (key, value) in indexed {
        entry = entry.with_indexed((*key).clone(), value.clone());
    }
    entry
}

fn vector_spec(name: &str, key: &IndexKey, dim: u32) -> IndexSpec {
    IndexSpec::new(
        IndexName::new(name).unwrap(),
        vec![key.clone()],
        IndexKind::Vector { dim },
    )
}

/// Writes applied identically to the reference and the backend under test.
struct Mirror<'a> {
    reference: &'a InMemoryBackend,
    lane: &'a Lane,
}

impl Mirror<'_> {
    async fn put(&self, path: &VirtualPath, entry: Entry) {
        self.reference
            .put(path, entry.clone(), CasExpectation::Any)
            .await
            .unwrap();
        self.lane
            .fs()
            .put(path, entry, CasExpectation::Any)
            .await
            .unwrap();
    }

    async fn put_vector(&self, path: &VirtualPath, key: &IndexKey, vector: &[f32]) {
        self.put(path, chunk(&[(key, IndexValue::Bytes(blob(vector)))]))
            .await;
    }

    async fn delete(&self, path: &VirtualPath) {
        self.reference.delete(path).await.unwrap();
        self.lane.fs().delete(path).await.unwrap();
    }

    async fn declare(&self, prefix: &VirtualPath, spec: &IndexSpec) {
        self.reference.ensure_index(prefix, spec).await.unwrap();
        self.lane.fs().ensure_index(prefix, spec).await.unwrap();
    }
}

async fn nearest(
    fs: &dyn RootFilesystem,
    prefix: &VirtualPath,
    key: &IndexKey,
    embedding: &[f32],
    limit: u32,
) -> Vec<String> {
    fs.query(
        prefix,
        &Filter::VectorNearest {
            key: key.clone(),
            embedding: embedding.to_vec(),
            limit,
        },
        Page::default(),
    )
    .await
    .unwrap()
    .into_iter()
    .map(|versioned| versioned.path.as_str().to_string())
    .collect()
}

/// Exact-parity assertion: identical paths in identical order.
async fn assert_parity(
    mirror: &Mirror<'_>,
    prefix: &VirtualPath,
    key: &IndexKey,
    embedding: &[f32],
    limit: u32,
    context: &str,
) {
    let expected = nearest(mirror.reference, prefix, key, embedding, limit).await;
    let actual = nearest(mirror.lane.fs(), prefix, key, embedding, limit).await;
    assert_eq!(
        actual, expected,
        "{}: {context}: indexed results diverge from brute force",
        mirror.lane.name
    );
}

// ─── Scenarios ─────────────────────────────────────────────────────────────

/// Below the candidate budget the ANN pool is the whole prefix, so the
/// re-scored result must equal brute force exactly, order included.
#[tokio::test]
async fn small_dataset_matches_brute_force_exactly() {
    for lane in all_lanes().await {
        let reference = InMemoryBackend::new();
        let mirror = Mirror {
            reference: &reference,
            lane: &lane,
        };
        let prefix = unique_prefix("small");
        let embedding = key("embedding");
        mirror
            .declare(&prefix, &vector_spec("by_vec", &embedding, 8))
            .await;
        let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
        for index in 0..40 {
            mirror
                .put_vector(
                    &child(&prefix, &format!("c{index:03}")),
                    &embedding,
                    &rng.vector(8),
                )
                .await;
        }
        lane.assert_declared_plan(lane.plan(&prefix, &embedding, 8).await);
        for query in 0..8 {
            let probe = rng.vector(8);
            for limit in [1, 5, 40] {
                assert_parity(
                    &mirror,
                    &prefix,
                    &embedding,
                    &probe,
                    limit,
                    &format!("query {query} limit {limit}"),
                )
                .await;
            }
        }
    }
}

/// Past the candidate budget the ANN index is genuinely approximate: every
/// returned row must carry its exact score in exact order, and recall@k
/// against brute force must stay high.
#[tokio::test]
async fn medium_dataset_rescored_exactly_with_high_recall() {
    for lane in all_lanes().await {
        let reference = InMemoryBackend::new();
        let mirror = Mirror {
            reference: &reference,
            lane: &lane,
        };
        let prefix = unique_prefix("medium");
        let embedding = key("embedding");
        let dim = 16;
        mirror
            .declare(&prefix, &vector_spec("by_vec", &embedding, dim))
            .await;
        let mut rng = Rng(0x2545_f491_4f6c_dd1d);
        let mut stored = std::collections::HashMap::new();
        for index in 0..600 {
            let path = child(&prefix, &format!("c{index:04}"));
            let vector = rng.vector(dim as usize);
            mirror.put_vector(&path, &embedding, &vector).await;
            stored.insert(path.as_str().to_string(), vector);
        }
        lane.assert_declared_plan(lane.plan(&prefix, &embedding, dim).await);
        let (mut hits, mut total) = (0usize, 0usize);
        for _ in 0..15 {
            let probe = rng.vector(dim as usize);
            let expected = nearest(&reference, &prefix, &embedding, &probe, 10).await;
            let actual = nearest(lane.fs(), &prefix, &embedding, &probe, 10).await;
            assert_eq!(actual.len(), 10, "{}: short result", lane.name);
            let scores: Vec<f32> = actual
                .iter()
                .map(|path| exact_cosine(&probe, &stored[path]))
                .collect();
            assert!(
                scores.windows(2).all(|pair| pair[0] >= pair[1]),
                "{}: results not in exact descending cosine order: {scores:?}",
                lane.name
            );
            hits += actual.iter().filter(|path| expected.contains(path)).count();
            total += expected.len();
        }
        let recall = hits as f64 / total as f64;
        assert!(
            recall >= 0.95,
            "{}: recall@10 {recall} below 0.95",
            lane.name
        );
    }
}

/// Prefix scope, embedding space (key), dimension, and unrankable rows are
/// respected identically by the indexed and brute-force paths.
#[tokio::test]
async fn scopes_spaces_and_unrankable_rows_match_brute_force() {
    for lane in all_lanes().await {
        let reference = InMemoryBackend::new();
        let mirror = Mirror {
            reference: &reference,
            lane: &lane,
        };
        let prefix = unique_prefix("scope");
        // A sibling whose name shares the prefix string must stay outside it.
        let sibling = VirtualPath::new(format!("{}_sibling", prefix.as_str())).unwrap();
        let space_a = key("embedding_a");
        let space_b = key("embedding_b");
        mirror
            .declare(&prefix, &vector_spec("space_a", &space_a, 4))
            .await;
        mirror
            .declare(&prefix, &vector_spec("space_b", &space_b, 3))
            .await;
        let query = [1.0_f32, 0.0, 0.0, 0.0];
        // In scope, space A.
        mirror
            .put_vector(&child(&prefix, "a_close"), &space_a, &[0.9, 0.1, 0.0, 0.0])
            .await;
        mirror
            .put_vector(
                &child(&prefix, "deep/a_far"),
                &space_a,
                &[0.0, 1.0, 0.0, 0.0],
            )
            .await;
        // Out of scope: the string-prefix sibling holds the best match.
        mirror
            .put_vector(&child(&sibling, "a_best"), &space_a, &query)
            .await;
        // Another embedding space (and dimension) under the same prefix.
        mirror
            .put_vector(&child(&prefix, "b_only"), &space_b, &[1.0, 0.0, 0.0])
            .await;
        // Both spaces on one chunk: each space ranks its own vector.
        mirror
            .put(
                &child(&prefix, "both"),
                chunk(&[
                    (&space_a, IndexValue::Bytes(blob(&[0.5, 0.5, 0.0, 0.0]))),
                    (&space_b, IndexValue::Bytes(blob(&[0.0, 1.0, 0.0]))),
                ]),
            )
            .await;
        // Unrankable in space A: wrong length, zero vector, NaN, text value,
        // misaligned bytes, no embedding at all.
        mirror
            .put_vector(&child(&prefix, "a_wrong_dim"), &space_a, &[1.0, 0.0, 0.0])
            .await;
        mirror
            .put_vector(&child(&prefix, "a_zero"), &space_a, &[0.0; 4])
            .await;
        mirror
            .put_vector(
                &child(&prefix, "a_nan"),
                &space_a,
                &[f32::NAN, 1.0, 0.0, 0.0],
            )
            .await;
        mirror
            .put(
                &child(&prefix, "a_text"),
                chunk(&[(&space_a, IndexValue::Text("not a vector".into()))]),
            )
            .await;
        mirror
            .put(
                &child(&prefix, "a_misaligned"),
                chunk(&[(&space_a, IndexValue::Bytes(vec![1, 2, 3]))]),
            )
            .await;
        mirror.put(&child(&prefix, "plain"), chunk(&[])).await;

        lane.assert_declared_plan(lane.plan(&prefix, &space_a, 4).await);
        lane.assert_declared_plan(lane.plan(&prefix, &space_b, 3).await);
        for limit in [1, 3, 20] {
            assert_parity(&mirror, &prefix, &space_a, &query, limit, "space a").await;
            assert_parity(
                &mirror,
                &prefix,
                &space_b,
                &[1.0, 0.0, 0.0],
                limit,
                "space b",
            )
            .await;
        }
        let space_a_hits = nearest(lane.fs(), &prefix, &space_a, &query, 20).await;
        assert_eq!(
            space_a_hits,
            vec![
                child(&prefix, "a_close").as_str().to_string(),
                child(&prefix, "both").as_str().to_string(),
                child(&prefix, "deep/a_far").as_str().to_string(),
            ],
            "{}: space A must rank only its in-scope rankable rows",
            lane.name
        );
        // A query dimension no index declares, and a sub-prefix nobody
        // declared, both take the brute-force plan and still match.
        assert_eq!(
            lane.plan(&prefix, &space_a, 3).await,
            VectorSearchPlan::BruteForce
        );
        assert_parity(
            &mirror,
            &prefix,
            &space_a,
            &[1.0, 0.0, 0.0],
            10,
            "undeclared dim",
        )
        .await;
        let sub = child(&prefix, "deep");
        assert_eq!(
            lane.plan(&sub, &space_a, 4).await,
            VectorSearchPlan::BruteForce
        );
        assert_parity(&mirror, &sub, &space_a, &query, 10, "undeclared sub-prefix").await;
        // Unrankable query embeddings rank nothing on either path.
        assert_parity(&mirror, &prefix, &space_a, &[0.0; 4], 10, "zero query").await;
    }
}

/// Update, re-embed (space change), delete, subtree create, and recreate
/// stay consistent with the index.
#[tokio::test]
async fn writes_keep_the_index_consistent() {
    for lane in all_lanes().await {
        let reference = InMemoryBackend::new();
        let mirror = Mirror {
            reference: &reference,
            lane: &lane,
        };
        let prefix = unique_prefix("writes");
        let old_space = key("embedding_old");
        let new_space = key("embedding_new");
        mirror
            .declare(&prefix, &vector_spec("old_space", &old_space, 4))
            .await;
        mirror
            .declare(&prefix, &vector_spec("new_space", &new_space, 4))
            .await;
        let mut rng = Rng(0xdead_beef_cafe_f00d);
        for index in 0..30 {
            mirror
                .put_vector(
                    &child(&prefix, &format!("c{index:02}")),
                    &old_space,
                    &rng.vector(4),
                )
                .await;
        }
        let query = [0.3_f32, -0.2, 0.9, 0.1];
        assert_parity(&mirror, &prefix, &old_space, &query, 5, "initial").await;

        // Update: c07 becomes the exact query direction and must lead.
        let c07 = child(&prefix, "c07");
        mirror.put_vector(&c07, &old_space, &query).await;
        assert_parity(&mirror, &prefix, &old_space, &query, 5, "after update").await;
        assert_eq!(
            nearest(lane.fs(), &prefix, &old_space, &query, 1).await,
            vec![c07.as_str().to_string()]
        );

        // Re-embed c07 into the new space only: it leaves the old space.
        mirror.put_vector(&c07, &new_space, &query).await;
        assert_parity(
            &mirror,
            &prefix,
            &old_space,
            &query,
            5,
            "after re-embed (old)",
        )
        .await;
        assert_parity(
            &mirror,
            &prefix,
            &new_space,
            &query,
            5,
            "after re-embed (new)",
        )
        .await;
        assert!(
            !nearest(lane.fs(), &prefix, &old_space, &query, 30)
                .await
                .contains(&c07.as_str().to_string())
        );

        // Delete: the current best old-space row disappears.
        let best = nearest(lane.fs(), &prefix, &old_space, &query, 1).await;
        mirror
            .delete(&VirtualPath::new(best[0].clone()).unwrap())
            .await;
        assert_parity(&mirror, &prefix, &old_space, &query, 5, "after delete").await;

        // Embedding removed while the row survives.
        let c03 = child(&prefix, "c03");
        mirror.put(&c03, chunk(&[])).await;
        assert_parity(
            &mirror,
            &prefix,
            &old_space,
            &query,
            30,
            "after embedding removal",
        )
        .await;

        // Subtree create publishes indexed rows atomically.
        let batch = child(&prefix, "batch");
        let entries: Vec<AtomicSubtreeEntry> = (0..3)
            .map(|index| AtomicSubtreeEntry {
                path: child(&batch, &format!("b{index}")),
                entry: chunk(&[(
                    &old_space,
                    IndexValue::Bytes(blob(&[query[0], query[1], query[2], index as f32 * 0.01])),
                )]),
            })
            .collect();
        reference
            .create_subtree_atomic(&batch, entries.clone())
            .await
            .unwrap();
        lane.fs()
            .create_subtree_atomic(&batch, entries)
            .await
            .unwrap();
        assert_parity(
            &mirror,
            &prefix,
            &old_space,
            &query,
            5,
            "after subtree create",
        )
        .await;

        // Delete + recreate the same path with a different vector.
        mirror.delete(&c07).await;
        mirror
            .put_vector(&c07, &old_space, &[-0.3, 0.2, -0.9, -0.1])
            .await;
        assert_parity(&mirror, &prefix, &old_space, &query, 30, "after recreate").await;
        lane.assert_declared_plan(lane.plan(&prefix, &old_space, 4).await);
    }
}

/// Rows written before the declaration are backfilled; an undeclared index
/// serves brute force; the plan survives a restart.
#[tokio::test]
async fn backfill_fallback_and_restart() {
    for lane in all_lanes().await {
        let reference = InMemoryBackend::new();
        let mirror = Mirror {
            reference: &reference,
            lane: &lane,
        };
        let prefix = unique_prefix("backfill");
        let embedding = key("embedding");
        let mut rng = Rng(0x0123_4567_89ab_cdef);
        for index in 0..25 {
            mirror
                .put_vector(
                    &child(&prefix, &format!("pre{index:02}")),
                    &embedding,
                    &rng.vector(6),
                )
                .await;
        }
        let query = rng.vector(6);
        // Undeclared: brute force, exact parity.
        assert_eq!(
            lane.plan(&prefix, &embedding, 6).await,
            VectorSearchPlan::BruteForce
        );
        assert_parity(&mirror, &prefix, &embedding, &query, 10, "undeclared").await;

        let spec = vector_spec("by_vec", &embedding, 6);
        mirror.declare(&prefix, &spec).await;
        // Idempotent re-declaration (memory re-declares per search).
        lane.fs().ensure_index(&prefix, &spec).await.unwrap();
        lane.assert_declared_plan(lane.plan(&prefix, &embedding, 6).await);
        assert_parity(&mirror, &prefix, &embedding, &query, 25, "backfilled").await;
        for index in 0..5 {
            mirror
                .put_vector(
                    &child(&prefix, &format!("post{index}")),
                    &embedding,
                    &rng.vector(6),
                )
                .await;
        }
        assert_parity(
            &mirror,
            &prefix,
            &embedding,
            &query,
            30,
            "after declaration",
        )
        .await;

        let restarted = Lane {
            name: lane.name,
            durable: lane.reopen().await,
            declared_plan: lane.declared_plan,
        };
        restarted.assert_declared_plan(restarted.plan(&prefix, &embedding, 6).await);
        restarted.fs().ensure_index(&prefix, &spec).await.unwrap();
        let restarted_mirror = Mirror {
            reference: &reference,
            lane: &restarted,
        };
        assert_parity(
            &restarted_mirror,
            &prefix,
            &embedding,
            &query,
            30,
            "after restart",
        )
        .await;
    }
}

/// Recall/latency benchmark against exact brute force on synthetic vectors.
/// Sized to keep the default suite fast; scale it with
/// `IRONCLAW_VECTOR_ANN_BENCH_ROWS` / `IRONCLAW_VECTOR_ANN_BENCH_DIM` and
/// run with `--nocapture` to read the timings.
#[tokio::test]
async fn ann_recall_and_latency_benchmark() {
    let rows: usize = std::env::var("IRONCLAW_VECTOR_ANN_BENCH_ROWS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(1500);
    let dim: usize = std::env::var("IRONCLAW_VECTOR_ANN_BENCH_DIM")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(32);
    let queries = 20;
    let limit = 10;
    for lane in all_lanes().await {
        let reference = InMemoryBackend::new();
        let embedding = key("embedding");
        let indexed_prefix = unique_prefix("bench_ann");
        let exact_prefix = unique_prefix("bench_exact");
        let spec = vector_spec("by_vec", &embedding, dim as u32);
        lane.fs()
            .ensure_index(&indexed_prefix, &spec)
            .await
            .unwrap();
        let mut rng = Rng(0x5851_f42d_4c95_7f2d);
        for index in 0..rows {
            let vector = rng.vector(dim);
            let entry = chunk(&[(&embedding, IndexValue::Bytes(blob(&vector)))]);
            for prefix in [&indexed_prefix, &exact_prefix] {
                lane.fs()
                    .put(
                        &child(prefix, &format!("r{index:06}")),
                        entry.clone(),
                        CasExpectation::Any,
                    )
                    .await
                    .unwrap();
            }
            reference
                .put(
                    &child(&indexed_prefix, &format!("r{index:06}")),
                    entry,
                    CasExpectation::Any,
                )
                .await
                .unwrap();
        }
        let plan = lane.plan(&indexed_prefix, &embedding, dim as u32).await;
        lane.assert_declared_plan(plan);
        let (mut hits, mut total) = (0usize, 0usize);
        let (mut indexed_time, mut exact_time) = (Duration::ZERO, Duration::ZERO);
        for _ in 0..queries {
            let probe = rng.vector(dim);
            let expected = nearest(&reference, &indexed_prefix, &embedding, &probe, limit).await;
            let started = Instant::now();
            let actual = nearest(lane.fs(), &indexed_prefix, &embedding, &probe, limit).await;
            indexed_time += started.elapsed();
            let started = Instant::now();
            let brute = nearest(lane.fs(), &exact_prefix, &embedding, &probe, limit).await;
            exact_time += started.elapsed();
            assert_eq!(brute.len(), expected.len());
            hits += actual.iter().filter(|path| expected.contains(path)).count();
            total += expected.len();
        }
        let recall = hits as f64 / total as f64;
        println!(
            "{}: rows={rows} dim={dim} plan={plan:?} recall@{limit}={recall:.3} \
             indexed={:?}/query brute_force={:?}/query",
            lane.name,
            indexed_time / queries,
            exact_time / queries,
        );
        assert!(
            recall >= 0.9,
            "{}: recall@{limit} {recall} below 0.9",
            lane.name
        );
    }
}

fn exact_cosine(left: &[f32], right: &[f32]) -> f32 {
    let dot: f32 = left.iter().zip(right).map(|(l, r)| l * r).sum();
    let left_norm: f32 = left.iter().map(|value| value * value).sum::<f32>().sqrt();
    let right_norm: f32 = right.iter().map(|value| value * value).sum::<f32>().sqrt();
    dot / (left_norm * right_norm)
}
