//! Optional pgvector HNSW side index for declared `IndexKind::Vector` specs.
//!
//! pgvector is never required. The first vector declaration probes for it
//! (`pg_extension`, else `CREATE EXTENSION IF NOT EXISTS vector` when the
//! server offers it and the role may install it). When it is available,
//! declaring `IndexKind::Vector { dim }` at a prefix also materializes:
//!
//! - a side table `(path TEXT COLLATE "C" PRIMARY KEY, embedding vector(dim))`
//!   holding one row per entry under the prefix whose indexed key carries an
//!   `IndexValue::Bytes` blob of exactly `dim` finite, non-zero f32s — the
//!   per-index table is what scopes the HNSW graph by prefix, key (embedding
//!   space) and dimension;
//! - an HNSW `vector_cosine_ops` index over it;
//! - `AFTER INSERT/UPDATE/DELETE` row triggers on `root_filesystem_entries`
//!   (filtered by a `WHEN` path predicate) that keep it in sync on every
//!   write path;
//! - a backfill of rows already under the prefix.
//!
//! The side table only *proposes* candidates: `vector_nearest_query` re-reads
//! each candidate's canonical `indexed` projection and scores it with the
//! shared exact cosine, so scores, ordering and the rankable set match the
//! brute-force scan. Without pgvector — or if the DDL fails (e.g. the
//! extension's schema is not on `search_path`) — the declaration still
//! succeeds and queries keep the exact brute-force scan.

use super::*;
use crate::vector::{
    AnnObjectNames, VectorSearchPlan, ann_candidate_budget, ann_prefix_is_literal_safe,
    ann_query_is_rankable, embedding_vector_literal, rank_scored, score_indexed_embedding,
};

/// Cache key for a resolved ANN side table: (prefix, key, dim).
pub(super) type AnnTargetKey = (String, String, u32);

/// Serializes ANN DDL (shared `CREATE OR REPLACE FUNCTION`s plus per-index
/// objects) across processes. Distinct from the migration lock.
const POSTGRES_VECTOR_ANN_DDL_ADVISORY_LOCK: i64 = 824_917_211;

/// Decode the JSON byte array an `IndexValue::Bytes` projection stores into
/// a pgvector `vector`. Returns NULL — never raises — for anything that is
/// not exactly `dim` little-endian f32s that are all finite and not all
/// zero, so a sync trigger can never fail the write that fired it. Those
/// are exactly the rows the exact cosine refuses to rank, too.
const EMBEDDING_FUNCTION_SQL: &str = r#"
CREATE OR REPLACE FUNCTION root_filesystem_embedding_vector(raw jsonb, dim integer)
RETURNS vector
LANGUAGE plpgsql IMMUTABLE PARALLEL SAFE AS $fn$
DECLARE
    vals real[];
BEGIN
    IF raw IS NULL OR jsonb_typeof(raw) <> 'array' OR jsonb_array_length(raw) <> dim * 4 THEN
        RETURN NULL;
    END IF;
    SELECT array_agg(f ORDER BY i) INTO vals FROM (
        SELECT i,
            CASE
                WHEN ex = 255 THEN NULL
                WHEN ex = 0 THEN sg * mant * power(2::float8, -149)
                ELSE sg * (1 + mant / 8388608.0::float8) * power(2::float8, (ex - 127)::float8)
            END::real AS f
        FROM (
            SELECT i,
                CASE WHEN (bits >> 31) & 1 = 1 THEN -1::float8 ELSE 1::float8 END AS sg,
                (bits >> 23) & 255 AS ex,
                (bits & 8388607)::float8 AS mant
            FROM (
                SELECT i,
                    (raw ->> (4 * i))::bigint
                    | ((raw ->> (4 * i + 1))::bigint << 8)
                    | ((raw ->> (4 * i + 2))::bigint << 16)
                    | ((raw ->> (4 * i + 3))::bigint << 24) AS bits
                FROM generate_series(0, dim - 1) AS i
            ) AS words
        ) AS parts
    ) AS floats;
    IF vals IS NULL OR array_position(vals, NULL) IS NOT NULL THEN
        RETURN NULL;
    END IF;
    IF NOT EXISTS (SELECT 1 FROM unnest(vals) AS v WHERE v <> 0) THEN
        RETURN NULL;
    END IF;
    RETURN vals::vector;
EXCEPTION WHEN OTHERS THEN
    RETURN NULL;
END
$fn$
"#;

/// Generic row trigger keeping one ANN side table in sync. Arguments:
/// side table, indexed key, dim, prefix, descendant lower bound, descendant
/// upper bound — the same `path = p OR (path >= lo AND path < hi)` predicate
/// the brute-force scan uses, under the column's `"C"` collation.
const SYNC_FUNCTION_SQL: &str = r#"
CREATE OR REPLACE FUNCTION root_filesystem_vector_ann_sync()
RETURNS trigger
LANGUAGE plpgsql AS $fn$
DECLARE
    side_table text := TG_ARGV[0];
    embedding_key text := TG_ARGV[1];
    dim integer := TG_ARGV[2]::integer;
    prefix text := TG_ARGV[3];
    lower_bound text := TG_ARGV[4];
    upper_bound text := TG_ARGV[5];
    embedding vector;
BEGIN
    IF TG_OP IN ('UPDATE', 'DELETE') THEN
        EXECUTE format('DELETE FROM %I WHERE path = $1', side_table) USING OLD.path;
    END IF;
    IF TG_OP IN ('INSERT', 'UPDATE') AND NOT NEW.is_dir
        AND (NEW.path COLLATE "C" = prefix COLLATE "C"
             OR (NEW.path COLLATE "C" >= lower_bound COLLATE "C"
                 AND NEW.path COLLATE "C" < upper_bound COLLATE "C")) THEN
        embedding := root_filesystem_embedding_vector(NEW.indexed -> embedding_key, dim);
        IF embedding IS NOT NULL THEN
            EXECUTE format(
                'INSERT INTO %I (path, embedding) VALUES ($1, $2) '
                'ON CONFLICT (path) DO UPDATE SET embedding = EXCLUDED.embedding',
                side_table
            ) USING NEW.path, embedding;
        END IF;
    END IF;
    RETURN NULL;
END
$fn$
"#;

impl PostgresRootFilesystem {
    /// Whether pgvector is usable on this database. Probed once per
    /// filesystem; installs the extension only when the server offers it.
    async fn pgvector_available(&self) -> Result<bool, FilesystemError> {
        if let Some(available) = self.pgvector_support.get() {
            return Ok(*available);
        }
        let client = self.client().await?;
        let available = probe_pgvector(&client).await;
        // A concurrent prober may have stored the same answer first.
        Ok(*self.pgvector_support.get_or_init(|| available))
    }

    /// Build the ANN side structure for a declared vector index. A failure
    /// is not a declaration failure: the index stays declared and queries
    /// keep the exact brute-force scan.
    pub(super) async fn ensure_vector_ann(
        &self,
        path: &VirtualPath,
        spec: &IndexSpec,
        dim: u32,
    ) -> Result<(), FilesystemError> {
        if spec.keys.len() != 1 || !ann_prefix_is_literal_safe(path.as_str()) {
            return Ok(());
        }
        let failed_key = (path.as_str().to_string(), spec.name.clone());
        if self
            .ann_build_failed
            .lock()
            .map_err(|_| ann_cache_error(path))?
            .contains(&failed_key)
        {
            return Ok(());
        }
        if !self.pgvector_available().await? {
            return Ok(());
        }
        // Re-declaration (memory declares on every search) must stay cheap:
        // an existing side table skips the advisory-locked DDL transaction.
        let names = AnnObjectNames::new(path.as_str(), spec.name.as_str());
        let client = self.client().await?;
        let exists: bool = client
            .query_one(
                "SELECT to_regclass($1) IS NOT NULL",
                &[&names.table.as_str()],
            )
            .await
            .map_err(|error| db_error(path.clone(), FilesystemOperation::EnsureIndex, error))?
            .get(0);
        drop(client);
        if exists {
            return Ok(());
        }
        if let Err(error) = self.build_vector_ann(path, spec, dim).await {
            // silent-ok: the ANN side index is an optional accelerator; the
            // declared index keeps serving exact brute-force results.
            tracing::debug!(
                %error,
                prefix = path.as_str(),
                index = spec.name.as_str(),
                "pgvector ANN index build failed; vector search stays brute-force"
            );
            self.ann_build_failed
                .lock()
                .map_err(|_| ann_cache_error(path))?
                .insert(failed_key);
        }
        Ok(())
    }

    async fn build_vector_ann(
        &self,
        path: &VirtualPath,
        spec: &IndexSpec,
        dim: u32,
    ) -> Result<(), FilesystemError> {
        let op = FilesystemOperation::EnsureIndex;
        let names = AnnObjectNames::new(path.as_str(), spec.name.as_str());
        let key = spec.keys[0].as_str();
        let prefix = path.as_str();
        let (lower, upper) = descendant_path_range(path);
        let lit = |value: &str| value.replace('\'', "''");
        let (prefix_lit, lower_lit, upper_lit) = (lit(prefix), lit(&lower), lit(&upper));
        let in_prefix = |row: &str| {
            format!(
                "({row}.path = '{prefix_lit}' OR ({row}.path >= '{lower_lit}' AND {row}.path < '{upper_lit}'))"
            )
        };
        let table = &names.table;
        let trigger_args =
            format!("'{table}', '{key}', '{dim}', '{prefix_lit}', '{lower_lit}', '{upper_lit}'");

        let mut client = self.client().await?;
        let transaction = client
            .transaction()
            .await
            .map_err(|error| db_error(path.clone(), op, error))?;
        transaction
            .execute(
                "SELECT pg_advisory_xact_lock($1)",
                &[&POSTGRES_VECTOR_ANN_DDL_ADVISORY_LOCK],
            )
            .await
            .map_err(|error| db_error(path.clone(), op, error))?;
        let exists: bool = transaction
            .query_one("SELECT to_regclass($1) IS NOT NULL", &[&table.as_str()])
            .await
            .map_err(|error| db_error(path.clone(), op, error))?
            .get(0);
        if exists {
            return transaction
                .commit()
                .await
                .map_err(|error| db_error(path.clone(), op, error));
        }
        // Triggers first: `CREATE TRIGGER` takes a SHARE ROW EXCLUSIVE lock
        // on `root_filesystem_entries`, waiting out in-flight writers and
        // holding new ones until commit, so the backfill below cannot miss a
        // concurrent write. The HNSW build runs after the bulk insert.
        let statements = [
            EMBEDDING_FUNCTION_SQL.to_string(),
            SYNC_FUNCTION_SQL.to_string(),
            format!(
                "CREATE TABLE {table} (\
                   path TEXT COLLATE \"C\" PRIMARY KEY, \
                   embedding vector({dim}) NOT NULL)"
            ),
            format!(
                "CREATE TRIGGER {trigger} AFTER INSERT ON root_filesystem_entries \
                 FOR EACH ROW WHEN (NOT new.is_dir AND {new_in_prefix}) \
                 EXECUTE FUNCTION root_filesystem_vector_ann_sync({trigger_args})",
                trigger = names.insert_trigger,
                new_in_prefix = in_prefix("new"),
            ),
            format!(
                "CREATE TRIGGER {trigger} AFTER UPDATE ON root_filesystem_entries \
                 FOR EACH ROW WHEN ({old_in_prefix} OR {new_in_prefix}) \
                 EXECUTE FUNCTION root_filesystem_vector_ann_sync({trigger_args})",
                trigger = names.update_trigger,
                old_in_prefix = in_prefix("old"),
                new_in_prefix = in_prefix("new"),
            ),
            format!(
                "CREATE TRIGGER {trigger} AFTER DELETE ON root_filesystem_entries \
                 FOR EACH ROW WHEN ({old_in_prefix}) \
                 EXECUTE FUNCTION root_filesystem_vector_ann_sync({trigger_args})",
                trigger = names.delete_trigger,
                old_in_prefix = in_prefix("old"),
            ),
            format!(
                "INSERT INTO {table} (path, embedding) \
                 SELECT path, embedding FROM (\
                   SELECT e.path AS path, \
                          root_filesystem_embedding_vector(e.indexed -> '{key}', {dim}) AS embedding \
                   FROM root_filesystem_entries AS e \
                   WHERE NOT e.is_dir AND {e_in_prefix}) AS candidates \
                 WHERE embedding IS NOT NULL",
                e_in_prefix = in_prefix("e"),
            ),
            format!(
                "CREATE INDEX {index} ON {table} USING hnsw (embedding vector_cosine_ops)",
                index = names.index
            ),
        ];
        for statement in &statements {
            transaction
                .batch_execute(statement)
                .await
                .map_err(|error| db_error(path.clone(), op, error))?;
        }
        transaction
            .commit()
            .await
            .map_err(|error| db_error(path.clone(), op, error))
    }

    /// The ANN side table serving `(path, key, dim)`, if one was built for a
    /// vector index declared exactly at `path`.
    async fn ann_target(
        &self,
        path: &VirtualPath,
        key: &IndexKey,
        dim: u32,
    ) -> Result<Option<AnnObjectNames>, FilesystemError> {
        let cache_key: AnnTargetKey = (path.as_str().to_string(), key.as_str().to_string(), dim);
        let cached = self
            .ann_targets
            .lock()
            .map_err(|_| ann_cache_error(path))?
            .get(&cache_key)
            .cloned();
        if let Some(name) = cached {
            return Ok(Some(AnnObjectNames::new(path.as_str(), name.as_str())));
        }
        let keys_json = serde_json::json!([key.as_str()]);
        let client = self.client().await?;
        let rows = client
            .query(
                "SELECT name FROM root_filesystem_index_specs \
                 WHERE prefix = $1 AND kind = $2 AND keys = $3 ORDER BY name",
                &[&path.as_str(), &format!("vector:{dim}"), &keys_json],
            )
            .await
            .map_err(|error| db_error(path.clone(), FilesystemOperation::Query, error))?;
        for row in rows {
            let name: String = row.get(0);
            let Ok(index_name) = IndexName::new(name) else {
                continue;
            };
            let objects = AnnObjectNames::new(path.as_str(), index_name.as_str());
            let exists: bool = client
                .query_one(
                    "SELECT to_regclass($1) IS NOT NULL",
                    &[&objects.table.as_str()],
                )
                .await
                .map_err(|error| db_error(path.clone(), FilesystemOperation::Query, error))?
                .get(0);
            if exists {
                self.ann_targets
                    .lock()
                    .map_err(|_| ann_cache_error(path))?
                    .insert(cache_key, index_name);
                return Ok(Some(objects));
            }
        }
        Ok(None)
    }

    /// How a top-level `VectorNearest` at `path` on `key` with a
    /// `dim`-length query is served (diagnostic; see [`VectorSearchPlan`]).
    pub async fn vector_search_plan(
        &self,
        path: &VirtualPath,
        key: &IndexKey,
        dim: u32,
    ) -> Result<VectorSearchPlan, FilesystemError> {
        Ok(if self.ann_target(path, key, dim).await?.is_some() {
            VectorSearchPlan::Ann
        } else {
            VectorSearchPlan::BruteForce
        })
    }

    /// ANN-proposed, exactly re-scored top-`limit`, or `None` when the
    /// request must take the brute-force scan.
    pub(super) async fn ann_ranked(
        &self,
        path: &VirtualPath,
        key: &IndexKey,
        embedding: &[f32],
        limit: u32,
    ) -> Result<Option<Vec<(VirtualPath, RecordVersion, f32)>>, FilesystemError> {
        let Some(budget) = ann_candidate_budget(limit) else {
            return Ok(None);
        };
        if !ann_query_is_rankable(embedding) {
            return Ok(None);
        }
        let Ok(dim) = u32::try_from(embedding.len()) else {
            return Ok(None);
        };
        let Some(objects) = self.ann_target(path, key, dim).await? else {
            return Ok(None);
        };
        let op = FilesystemOperation::Query;
        let mut client = self.client().await?;
        let transaction = client
            .transaction()
            .await
            .map_err(|error| db_error(path.clone(), op, error))?;
        // `ef_search` bounds how many neighbours HNSW returns; raise it to
        // the oversampled budget (≤ pgvector's 1000 cap) for this query only.
        transaction
            .batch_execute(&format!("SET LOCAL hnsw.ef_search = {budget}"))
            .await
            .map_err(|error| db_error(path.clone(), op, error))?;
        let sql = format!(
            "SELECT e.path, e.indexed, e.version \
             FROM (SELECT path FROM {table} \
                   ORDER BY embedding <=> CAST($1::text AS vector) LIMIT $2) AS a \
             JOIN root_filesystem_entries AS e ON e.path = a.path \
             WHERE NOT e.is_dir",
            table = objects.table,
        );
        let rows = transaction
            .query(
                &sql,
                &[&embedding_vector_literal(embedding), &i64::from(budget)],
            )
            .await
            .map_err(|error| db_error(path.clone(), op, error))?;
        transaction
            .commit()
            .await
            .map_err(|error| db_error(path.clone(), op, error))?;
        let mut ranked = Vec::with_capacity(rows.len());
        for row in &rows {
            if let Some(scored) = score_indexed_row(row, key, embedding)? {
                ranked.push(scored);
            }
        }
        rank_scored(&mut ranked, limit);
        Ok(Some(ranked))
    }
}

async fn probe_pgvector(client: &deadpool_postgres::Object) -> bool {
    let installed = "SELECT EXISTS (SELECT 1 FROM pg_extension WHERE extname = 'vector')";
    match client.query_one(installed, &[]).await {
        Ok(row) if row.get::<_, bool>(0) => return true,
        Ok(_) => {}
        Err(error) => {
            tracing::debug!(%error, "pgvector probe failed; vector search stays brute-force");
            return false;
        }
    }
    let offered = "SELECT EXISTS (SELECT 1 FROM pg_available_extensions WHERE name = 'vector')";
    match client.query_one(offered, &[]).await {
        Ok(row) if row.get::<_, bool>(0) => {}
        Ok(_) => {
            tracing::debug!("pgvector not offered by this server; vector search stays brute-force");
            return false;
        }
        Err(error) => {
            tracing::debug!(%error, "pgvector probe failed; vector search stays brute-force");
            return false;
        }
    }
    if let Err(error) = client
        .batch_execute("CREATE EXTENSION IF NOT EXISTS vector")
        .await
    {
        tracing::debug!(%error, "pgvector could not be installed; vector search stays brute-force");
        // A concurrent installer may have won the race.
        return client
            .query_one(installed, &[])
            .await
            .is_ok_and(|row| row.get::<_, bool>(0));
    }
    true
}

/// Exact score of one `(path, indexed, version)` row, shared by the ANN
/// re-score and the brute-force scan.
pub(super) fn score_indexed_row(
    row: &tokio_postgres::Row,
    key: &IndexKey,
    embedding: &[f32],
) -> Result<Option<(VirtualPath, RecordVersion, f32)>, FilesystemError> {
    let row_path: String = row.get("path");
    let row_path = VirtualPath::new(row_path)?;
    let indexed_value: serde_json::Value = row.get("indexed");
    let version_raw: i64 = row.get("version");
    let indexed: BTreeMap<IndexKey, IndexValue> = if indexed_value.is_null() {
        BTreeMap::new()
    } else {
        serde_json::from_value(indexed_value).map_err(|_| FilesystemError::DeserializeIndexed {
            path: row_path.clone(),
            operation: FilesystemOperation::Query,
        })?
    };
    let Some(score) = score_indexed_embedding(&indexed, key, embedding) else {
        return Ok(None);
    };
    let version = record_version_from_i64(&row_path, version_raw)?;
    Ok(Some((row_path, version, score)))
}

fn ann_cache_error(path: &VirtualPath) -> FilesystemError {
    FilesystemError::Backend {
        path: path.clone(),
        operation: FilesystemOperation::Query,
        reason: "vector ANN cache mutex poisoned".to_string(),
    }
}
