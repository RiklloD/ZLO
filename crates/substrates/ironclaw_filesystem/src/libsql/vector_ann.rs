//! Optional libSQL ANN side index for declared `IndexKind::Vector` specs.
//!
//! When the libSQL build ships its native vector extension
//! (`F32_BLOB`, `libsql_vector_idx`, `vector_top_k`), declaring
//! `IndexKind::Vector { dim }` at a prefix also materializes:
//!
//! - a side table `(id INTEGER PRIMARY KEY, path TEXT UNIQUE, embedding
//!   F32_BLOB(dim))` holding one row per entry under the prefix whose
//!   indexed key carries an `IndexValue::Bytes` blob of exactly `dim` f32s;
//! - a cosine `libsql_vector_idx` over that column;
//! - `AFTER INSERT/UPDATE/DELETE` triggers on `root_filesystem_entries`
//!   that keep the side table in sync — the same shape the FTS5 mirror uses,
//!   so every write path (put, subtree create, txn, delete, version-floor
//!   delete) is covered without touching it;
//! - a one-time backfill of rows already under the prefix.
//!
//! The side table only *proposes* candidates. `vector_nearest_query` re-reads
//! each candidate's canonical `indexed` projection and scores it with the
//! shared exact cosine, so scores, ordering, and the rankable set match the
//! brute-force scan. Anything that prevents the side structure — no vector
//! support in this build, a prefix that is not literal-safe, a failed DDL —
//! leaves the catalog declaration in place and the query on the exact
//! brute-force scan.

use super::*;
use crate::vector::{
    AnnObjectNames, VectorSearchPlan, ann_candidate_budget, ann_prefix_is_literal_safe,
    ann_query_is_rankable, embedding_vector_literal, rank_scored, score_indexed_embedding,
};

/// Cache key for a resolved ANN side table: (prefix, key, dim).
pub(super) type AnnTargetKey = (String, String, u32);

/// SQL expression decoding the JSON byte array stored under `key` in the
/// indexed projection `source` (`new.indexed`, `e.indexed`) back into the
/// raw little-endian f32 blob an `F32_BLOB` column stores. Yields NULL for
/// malformed JSON or a non-array value, so a sync trigger can never fail the
/// write that fired it; the caller additionally filters on the blob length.
fn embedding_blob_sql(source: &str, key: &str) -> String {
    format!(
        "CASE WHEN json_valid({source}) THEN \
           CASE WHEN json_type({source}, '$.{key}') = 'array' THEN \
             (SELECT unhex(group_concat(printf('%02x', je.value), '' ORDER BY je.key)) \
              FROM json_each({source}, '$.{key}') AS je) \
           END \
         END"
    )
}

impl LibSqlRootFilesystem {
    /// Whether this libSQL build exposes the native vector extension.
    /// Probed once per filesystem on the read lane.
    async fn libsql_vector_supported(&self) -> Result<bool, FilesystemError> {
        if let Some(supported) = self.vector_support.get() {
            return Ok(*supported);
        }
        let conn = self.read_connection().await?;
        let supported = match conn.query("SELECT vector32('[1]')", ()).await {
            Ok(mut rows) => rows.next().await.is_ok(),
            Err(error) => {
                tracing::debug!(
                    %error,
                    "libSQL vector extension unavailable; vector search stays brute-force"
                );
                false
            }
        };
        // A concurrent prober may have stored the same answer first.
        Ok(*self.vector_support.get_or_init(|| supported))
    }

    /// Read-lane fast path for re-declaring a vector index: the catalog row
    /// matches and either the ANN side table exists or it will never be
    /// built here. Keeps per-search re-declaration off libSQL's sole writer.
    pub(super) async fn vector_index_is_ready(
        &self,
        path: &VirtualPath,
        spec: &IndexSpec,
        keys_json: &str,
        kind: &str,
    ) -> Result<bool, FilesystemError> {
        if !self
            .fts_index_spec_is_registered(path, spec, keys_json, kind)
            .await?
        {
            return Ok(false);
        }
        if !self.ann_is_buildable(path, spec).await? {
            return Ok(true);
        }
        let names = AnnObjectNames::new(path.as_str(), spec.name.as_str());
        self.libsql_table_exists(path, &names.table).await
    }

    async fn ann_is_buildable(
        &self,
        path: &VirtualPath,
        spec: &IndexSpec,
    ) -> Result<bool, FilesystemError> {
        if spec.keys.len() != 1 || !ann_prefix_is_literal_safe(path.as_str()) {
            return Ok(false);
        }
        let failed = self
            .ann_build_failed
            .lock()
            .map_err(|_| ann_cache_error(path))?
            .contains(&(path.as_str().to_string(), spec.name.clone()));
        if failed {
            return Ok(false);
        }
        self.libsql_vector_supported().await
    }

    async fn libsql_table_exists(
        &self,
        path: &VirtualPath,
        table: &str,
    ) -> Result<bool, FilesystemError> {
        let conn = self.read_connection().await?;
        let mut rows = conn
            .query(
                "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1",
                libsql::params![table],
            )
            .await
            .map_err(|error| libsql_db_error(path.clone(), FilesystemOperation::Query, error))?;
        Ok(rows
            .next()
            .await
            .map_err(|error| libsql_db_error(path.clone(), FilesystemOperation::Query, error))?
            .is_some())
    }

    /// Build the ANN side structure for a freshly-declared vector index.
    /// Called with the DDL guard held, after the catalog row committed.
    /// A failure is not a declaration failure: the index stays declared and
    /// queries keep the exact brute-force scan.
    pub(super) async fn ensure_vector_ann(
        &self,
        path: &VirtualPath,
        spec: &IndexSpec,
        dim: u32,
    ) -> Result<(), FilesystemError> {
        if !self.ann_is_buildable(path, spec).await? {
            return Ok(());
        }
        if let Err(error) = self.build_vector_ann(path, spec, dim).await {
            // silent-ok: the ANN side index is an optional accelerator; the
            // declared index keeps serving exact brute-force results.
            tracing::debug!(
                %error,
                prefix = path.as_str(),
                index = spec.name.as_str(),
                "libSQL vector ANN index build failed; vector search stays brute-force"
            );
            self.ann_build_failed
                .lock()
                .map_err(|_| ann_cache_error(path))?
                .insert((path.as_str().to_string(), spec.name.clone()));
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
        let byte_len = u64::from(dim) * 4;
        let prefix = path.as_str();
        let (lower, upper) = descendant_path_range(path);
        // `ann_prefix_is_literal_safe` admitted only `[A-Za-z0-9_/.-]`, so
        // these literals need no escaping; double `'` anyway as a backstop.
        let lit = |value: &str| value.replace('\'', "''");
        let (prefix_lit, lower_lit, upper_lit) = (lit(prefix), lit(&lower), lit(&upper));
        let in_prefix = |row: &str| {
            format!(
                "({row}.path = '{prefix_lit}' OR ({row}.path >= '{lower_lit}' AND {row}.path < '{upper_lit}'))"
            )
        };
        let table = &names.table;
        let new_blob = embedding_blob_sql("new.indexed", key);
        let statements = [
            format!(
                "CREATE TABLE IF NOT EXISTS {table} (\
                   id INTEGER PRIMARY KEY, \
                   path TEXT NOT NULL UNIQUE, \
                   embedding F32_BLOB({dim}) NOT NULL)"
            ),
            format!(
                "CREATE INDEX IF NOT EXISTS {index} ON {table} \
                 (libsql_vector_idx(embedding, 'metric=cosine'))",
                index = names.index
            ),
            format!(
                "CREATE TRIGGER IF NOT EXISTS {trigger} \
                 AFTER INSERT ON root_filesystem_entries \
                 WHEN new.is_dir = 0 AND {new_in_prefix} \
                 BEGIN \
                   INSERT OR REPLACE INTO {table}(path, embedding) \
                   SELECT new.path, b FROM (SELECT {new_blob} AS b) WHERE length(b) = {byte_len}; \
                 END",
                trigger = names.insert_trigger,
                new_in_prefix = in_prefix("new"),
            ),
            format!(
                "CREATE TRIGGER IF NOT EXISTS {trigger} \
                 AFTER UPDATE ON root_filesystem_entries \
                 WHEN {old_in_prefix} OR {new_in_prefix} \
                 BEGIN \
                   DELETE FROM {table} WHERE path = old.path; \
                   INSERT OR REPLACE INTO {table}(path, embedding) \
                   SELECT new.path, b FROM (SELECT {new_blob} AS b) \
                   WHERE length(b) = {byte_len} AND new.is_dir = 0 AND {new_in_prefix}; \
                 END",
                trigger = names.update_trigger,
                old_in_prefix = in_prefix("old"),
                new_in_prefix = in_prefix("new"),
            ),
            format!(
                "CREATE TRIGGER IF NOT EXISTS {trigger} \
                 AFTER DELETE ON root_filesystem_entries \
                 WHEN {old_in_prefix} \
                 BEGIN \
                   DELETE FROM {table} WHERE path = old.path; \
                 END",
                trigger = names.delete_trigger,
                old_in_prefix = in_prefix("old"),
            ),
            // Backfill rows present before the declaration. Runs inside the
            // same IMMEDIATE transaction as the triggers, so no write can
            // land between the two and be missed.
            format!(
                "INSERT OR REPLACE INTO {table}(path, embedding) \
                 SELECT path, b FROM (\
                   SELECT e.path AS path, {e_blob} AS b \
                   FROM root_filesystem_entries AS e \
                   WHERE e.is_dir = 0 AND {e_in_prefix}) \
                 WHERE length(b) = {byte_len}",
                e_blob = embedding_blob_sql("e.indexed", key),
                e_in_prefix = in_prefix("e"),
            ),
        ];
        let conn = self.write_connection(path, op).await?;
        let transaction = conn
            .transaction_with_behavior(libsql::TransactionBehavior::Immediate)
            .await
            .map_err(|error| libsql_db_error(path.clone(), op, error))?;
        for statement in &statements {
            transaction
                .execute(statement, ())
                .await
                .map_err(|error| libsql_db_error(path.clone(), op, error))?;
        }
        transaction
            .commit()
            .await
            .map_err(|error| libsql_db_error(path.clone(), op, error))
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
        let keys_json = serde_json::to_string(&[key.as_str()]).map_err(|_| {
            FilesystemError::SerializeIndexed {
                path: path.clone(),
                operation: FilesystemOperation::Query,
            }
        })?;
        let conn = self.read_connection().await?;
        let mut rows = conn
            .query(
                "SELECT name FROM root_filesystem_index_specs \
                 WHERE prefix = ?1 AND kind = ?2 AND keys = ?3 ORDER BY name",
                libsql::params![path.as_str(), format!("vector:{dim}"), keys_json],
            )
            .await
            .map_err(|error| libsql_db_error(path.clone(), FilesystemOperation::Query, error))?;
        let mut names = Vec::new();
        while let Some(row) = rows
            .next()
            .await
            .map_err(|error| libsql_db_error(path.clone(), FilesystemOperation::Query, error))?
        {
            let name: String = row.get(0).map_err(|error| {
                libsql_db_error(path.clone(), FilesystemOperation::Query, error)
            })?;
            names.push(name);
        }
        drop(rows);
        drop(conn);
        for name in names {
            let Ok(index_name) = IndexName::new(name) else {
                continue;
            };
            let objects = AnnObjectNames::new(path.as_str(), index_name.as_str());
            if self.libsql_table_exists(path, &objects.table).await? {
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
        let sql = format!(
            "SELECT e.path, e.indexed, e.version \
             FROM vector_top_k('{index}', vector32(?1), ?2) AS v \
             JOIN {table} AS a ON a.rowid = v.id \
             JOIN root_filesystem_entries AS e ON e.path = a.path \
             WHERE e.is_dir = 0",
            index = objects.index,
            table = objects.table,
        );
        let conn = self.read_connection().await?;
        let mut rows = conn
            .query(
                &sql,
                libsql::params![embedding_vector_literal(embedding), i64::from(budget)],
            )
            .await
            .map_err(|error| libsql_db_error(path.clone(), FilesystemOperation::Query, error))?;
        let mut ranked = Vec::new();
        while let Some(row) = rows
            .next()
            .await
            .map_err(|error| libsql_db_error(path.clone(), FilesystemOperation::Query, error))?
        {
            if let Some(scored) = score_indexed_row(path, &row, key, embedding)? {
                ranked.push(scored);
            }
        }
        rank_scored(&mut ranked, limit);
        Ok(Some(ranked))
    }
}

/// Exact score of one `(path, indexed, version)` row, shared by the ANN
/// re-score and the brute-force scan.
pub(super) fn score_indexed_row(
    path: &VirtualPath,
    row: &libsql::Row,
    key: &IndexKey,
    embedding: &[f32],
) -> Result<Option<(VirtualPath, RecordVersion, f32)>, FilesystemError> {
    let row_path: String = row
        .get(0)
        .map_err(|error| libsql_db_error(path.clone(), FilesystemOperation::Query, error))?;
    let row_path = VirtualPath::new(row_path)?;
    let indexed_raw: String = row
        .get(1)
        .map_err(|error| libsql_db_error(row_path.clone(), FilesystemOperation::Query, error))?;
    let version_raw: i64 = row
        .get(2)
        .map_err(|error| libsql_db_error(row_path.clone(), FilesystemOperation::Query, error))?;
    let indexed: BTreeMap<IndexKey, IndexValue> = if indexed_raw.is_empty() {
        BTreeMap::new()
    } else {
        serde_json::from_str(&indexed_raw).map_err(|_| FilesystemError::DeserializeIndexed {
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
