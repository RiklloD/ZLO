//! The orchestrator's schema and its version.
//!
//! The version lives in `orch_meta` (`schema_version`), never in the
//! database-wide `PRAGMA user_version`, which `ironclaw_filesystem` owns.
//! A database already at [`CURRENT_SCHEMA_VERSION`] skips every schema batch
//! and upgrade routine on open; one behind it (or from before the version
//! existed) runs them all, which are idempotent, and is stamped only after
//! the last one succeeded. A database ahead of this binary is refused.
//!
//! **Any schema change bumps [`CURRENT_SCHEMA_VERSION`]**: without the bump,
//! databases already stamped never get the change. The fingerprint test below
//! fails until both are updated together.

use crate::error::OrchestratorError;
use crate::model::{RuntimeId, now_ms};
use crate::store::{Result, SCHEMA, Store, s};

/// The schema this binary reads and writes.
/// 1: the first versioned schema (adds the `orch_queue_seq` and `orch_queue_position` indexes).
/// 2: Mission Control tables (`orch_outcomes`, `orch_attention_marks`, `orch_mission_origins`).
/// 3: the documents a turn handed over (`orch_outcomes.made`).
/// 4: what a turn changed in the code it works on (`orch_code_changes`).
/// 5: when the person took it back (`undone_at`).
/// 6: where each profile stands (`orch_standings`).
/// 7: what could follow a result (`orch_outcomes.next`).
/// 9: the days ahead (`orch_dates`), what holds (`orch_rules`), decisions that
/// hold no longer.
/// 10: scripts of automations (`orch_schedules.script`, `uses`, `input`,
/// `script_failures`), their runs (`orch_script_runs`) and what they keep
/// (`orch_script_state`).
/// 11: the projects Nova looks after (`orch_care`, `orch_care_steps`).
/// 12: what Nova owes the person (`orch_promises`), what she passed on
/// (`orch_nova_words`), finished work in line (`orch_care.state` ready).
pub(crate) const CURRENT_SCHEMA_VERSION: i64 = 12;

const SCHEMA_VERSION_KEY: &str = "schema_version";

const META_SCHEMA: &str =
    "CREATE TABLE IF NOT EXISTS orch_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL)";

impl Store {
    /// Bring the schema to [`CURRENT_SCHEMA_VERSION`] (a no-op when it is
    /// there already), then the per-boot steps: close approvals a restart
    /// interrupted, give Nova this version's settings and import legacy
    /// threads once (`crate::migrate`).
    /// Returns the number of threads imported.
    pub async fn migrate(&self, legacy_runtime: &RuntimeId) -> Result<usize> {
        self.exec(META_SCHEMA, vec![]).await?;
        let found = self.schema_version().await?;
        if found > CURRENT_SCHEMA_VERSION {
            return Err(OrchestratorError::Store(format!(
                "orchestrator schema version {found} is newer than this build supports \
                 ({CURRENT_SCHEMA_VERSION}); update the app before opening this database"
            )));
        }
        if found < CURRENT_SCHEMA_VERSION {
            self.apply_schema().await?;
            // Last, and never downward: a newer opener's stamp stays.
            self.exec(
                "INSERT INTO orch_meta (key, value) VALUES (?1, ?2) \
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value \
                 WHERE CAST(orch_meta.value AS INTEGER) < CAST(excluded.value AS INTEGER)",
                vec![s(SCHEMA_VERSION_KEY), s(CURRENT_SCHEMA_VERSION.to_string())],
            )
            .await?;
        }
        self.close_interrupted_cli_approvals(now_ms()).await?;
        self.refresh_nova_profiles().await?;
        self.import_legacy_threads(legacy_runtime).await
    }

    /// The stamped schema version; 0 for a database from before the stamp
    /// (or a new one).
    async fn schema_version(&self) -> Result<i64> {
        let Some(raw) = self.meta(SCHEMA_VERSION_KEY).await? else {
            return Ok(0);
        };
        raw.parse().map_err(|error| {
            OrchestratorError::Corrupt(format!("orch_meta schema_version {raw:?}: {error}"))
        })
    }

    /// Every table, index and column, idempotently.
    async fn apply_schema(&self) -> Result<()> {
        {
            let conn = self.db.write().await?;
            // In order: later schemas may reference earlier tables.
            for schema in [
                SCHEMA,
                crate::profiles::PROFILES_SCHEMA,
                crate::schedules::SCHEDULES_SCHEMA,
                crate::inbox::INBOX_SCHEMA,
                crate::goals::GOALS_SCHEMA,
                crate::segments::SEGMENTS_SCHEMA,
                crate::cli_approvals::CLI_APPROVALS_SCHEMA,
                crate::session_imports::SESSION_IMPORTS_SCHEMA,
                crate::context_report::CONTEXT_SCHEMA,
                crate::worktree::WORKTREES_SCHEMA,
                crate::history_sources::RUN_ORIGINS_SCHEMA,
                crate::peer::PEER_SCHEMA,
                crate::agent_requests::AGENT_REQUESTS_SCHEMA,
                crate::steers::STEERS_SCHEMA,
                crate::thread_plugins::THREAD_PLUGINS_SCHEMA,
                crate::child_settle::CHILD_SETTLES_SCHEMA,
                crate::thread_moves::THREAD_MOVES_SCHEMA,
                crate::outcomes::OUTCOMES_SCHEMA,
                crate::code_changes::CODE_CHANGES_SCHEMA,
                crate::attention_marks::ATTENTION_MARKS_SCHEMA,
                crate::mission_reads::MISSION_ORIGINS_SCHEMA,
                crate::standing::STANDINGS_SCHEMA,
                crate::decisions::DECISIONS_SCHEMA,
                crate::dates::DATES_SCHEMA,
                crate::rules::RULES_SCHEMA,
                crate::scripts::SCRIPTS_SCHEMA,
                crate::care::CARE_SCHEMA,
                crate::promises::PROMISES_SCHEMA,
            ] {
                conn.execute_batch(schema).await?;
            }
        }
        crate::schedules::upgrade_schema(self).await?;
        self.upgrade_inbox_schema().await?;
        self.upgrade_goals_schema().await?;
        self.upgrade_worktree_schema().await?;
        self.upgrade_queue_schema().await?;
        self.upgrade_transfers_schema().await?;
        self.upgrade_peer_schema().await?;
        self.upgrade_unattended_schema().await?;
        self.upgrade_tasks_schema().await?;
        self.upgrade_child_settles_schema().await?;
        self.upgrade_session_imports_schema().await?;
        self.upgrade_outcomes_schema().await?;
        self.upgrade_code_changes_schema().await?;
        self.upgrade_decisions_schema().await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use sha2::{Digest, Sha256};

    use super::*;
    use crate::model::Author;
    use crate::store::Cols;
    use crate::tests::{harness, tid};

    /// SHA-256 over every `orch_*` object of a new database. A change here is
    /// a schema change: bump [`CURRENT_SCHEMA_VERSION`], then update this.
    const SCHEMA_FINGERPRINT: (i64, &str) = (
        12,
        "f26f23c0f8ec6821f7fd6b531c6a26e7c7db4cae003899e531d96443789663b9",
    );

    const QUEUE_INDEXES: [&str; 3] = ["orch_queue_position", "orch_queue_seq", "orch_queue_thread"];

    fn runtime() -> RuntimeId {
        RuntimeId::new("fake").unwrap()
    }

    async fn new_db() -> (tempfile::TempDir, Arc<libsql::Database>) {
        let dir = tempfile::tempdir().unwrap();
        let db = libsql::Builder::new_local(dir.path().join("o.db"))
            .build()
            .await
            .unwrap();
        (dir, Arc::new(db))
    }

    fn store(db: &Arc<libsql::Database>) -> Store {
        Store::new(Arc::new(
            ironclaw_libsql_runtime::LibSqlRuntime::new(Arc::clone(db)).unwrap(),
        ))
    }

    async fn names(store: &Store, sql: &str) -> Vec<String> {
        store
            .rows(sql, vec![], |r| Cols::new(r).text())
            .await
            .unwrap()
    }

    async fn queue_indexes(store: &Store) -> Vec<String> {
        names(
            store,
            "SELECT name FROM sqlite_master WHERE type = 'index' AND tbl_name = 'orch_queue' \
             AND name LIKE 'orch_%' ORDER BY name",
        )
        .await
    }

    async fn version(store: &Store) -> Option<String> {
        store.meta(SCHEMA_VERSION_KEY).await.unwrap()
    }

    #[tokio::test]
    async fn a_new_database_reaches_the_current_version_with_its_whole_schema() {
        let h = harness().await;
        let store = h.engine.store();
        assert_eq!(
            version(store).await,
            Some(CURRENT_SCHEMA_VERSION.to_string())
        );
        assert_eq!(queue_indexes(store).await, QUEUE_INDEXES);
        let objects = store
            .rows(
                "SELECT type || ' ' || name || ' ' || COALESCE(sql, '') FROM sqlite_master \
                 WHERE tbl_name LIKE 'orch_%' ORDER BY type, name",
                vec![],
                |r| Cols::new(r).text(),
            )
            .await
            .unwrap();
        for table in [
            "orch_threads",
            "orch_tasks",
            "orch_queue",
            "orch_steers",
            "orch_live_work",
        ] {
            assert!(
                objects
                    .iter()
                    .any(|o| o.starts_with(&format!("table {table} "))),
                "{table} missing"
            );
        }
        let fingerprint = hex::encode(Sha256::digest(objects.join("\n")));
        assert_eq!(
            (CURRENT_SCHEMA_VERSION, fingerprint.as_str()),
            SCHEMA_FINGERPRINT,
            "the schema changed: bump CURRENT_SCHEMA_VERSION (stamped databases skip \
             migrations otherwise), then update SCHEMA_FINGERPRINT"
        );
    }

    /// The `MAX(…)` subqueries of the queue inserts read one index entry
    /// instead of scanning the queue.
    #[tokio::test]
    async fn the_next_queue_seq_and_position_come_from_an_index() {
        let h = harness().await;
        let store = h.engine.store();
        for n in 0..3 {
            store
                .queue_add(&tid("a"), &format!("m{n}"), Author::User)
                .await
                .unwrap();
        }
        for (sql, index) in [
            ("SELECT MAX(seq) FROM orch_queue", "orch_queue_seq"),
            (
                "SELECT MAX(position) FROM orch_queue WHERE thread_id = 'a'",
                "orch_queue_position",
            ),
        ] {
            // Rows are (id, parent, notused, detail).
            let plan = store
                .rows(&format!("EXPLAIN QUERY PLAN {sql}"), vec![], |r| {
                    let mut c = Cols::new(r);
                    c.int()?;
                    c.int()?;
                    c.int()?;
                    c.text()
                })
                .await
                .unwrap()
                .join(" | ");
            assert!(
                plan.contains(&format!("USING COVERING INDEX {index}")),
                "{sql}: {plan}"
            );
            assert!(plan.contains("SEARCH"), "{sql}: {plan}");
            assert!(!plan.contains("SCAN"), "{sql}: {plan}");
        }
    }

    /// A database from before the version: tables without the later columns,
    /// legacy markers in `orch_meta`, no `schema_version`.
    #[tokio::test]
    async fn a_legacy_database_upgrades_gets_the_queue_indexes_and_is_stamped() {
        let (_dir, db) = new_db().await;
        db.connect()
            .unwrap()
            .execute_batch(
                "CREATE TABLE orch_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
                 INSERT INTO orch_meta VALUES ('legacy_threads_imported_v1', '0');
                 CREATE TABLE orch_queue (id TEXT PRIMARY KEY, thread_id TEXT NOT NULL, position REAL NOT NULL,
                   text TEXT NOT NULL, status TEXT NOT NULL, created_by TEXT NOT NULL, created_at INTEGER NOT NULL,
                   updated_at INTEGER NOT NULL, sent_at INTEGER);
                 CREATE INDEX orch_queue_thread ON orch_queue(thread_id, status, position);
                 INSERT INTO orch_queue VALUES ('q1', 'a', 1, 'one', 'pending', 'user', 1, 1, NULL);
                 INSERT INTO orch_queue VALUES ('q2', 'a', 2, 'two', 'pending', 'user', 2, 2, NULL);",
            )
            .await
            .unwrap();
        let store = store(&db);
        assert_eq!(version(&store).await, None);

        store.migrate(&runtime()).await.unwrap();
        assert_eq!(
            version(&store).await,
            Some(CURRENT_SCHEMA_VERSION.to_string())
        );
        assert_eq!(queue_indexes(&store).await, QUEUE_INDEXES);
        // Old rows keep their order, and the next insert follows them.
        store
            .queue_add(&tid("a"), "three", Author::User)
            .await
            .unwrap();
        let queue = store.queue(&tid("a"), false).await.unwrap();
        let texts: Vec<_> = queue.iter().map(|q| q.text.as_str()).collect();
        assert_eq!(texts, ["one", "two", "three"]);
        assert_eq!(
            names(
                &store,
                "SELECT CAST(seq AS TEXT) FROM orch_queue ORDER BY seq"
            )
            .await,
            ["1", "2", "3"]
        );
    }

    #[tokio::test]
    async fn a_current_database_skips_the_schema_but_not_the_boot_steps() {
        let (_dir, db) = new_db().await;
        let store = store(&db);
        store.migrate(&runtime()).await.unwrap();
        // Were the schema applied again, both of these would come back.
        store
            .exec("DROP INDEX orch_queue_seq", vec![])
            .await
            .unwrap();
        store
            .exec("ALTER TABLE orch_queue DROP COLUMN send_next", vec![])
            .await
            .unwrap();
        // A per-boot step: it runs whatever the schema version says.
        store
            .exec(
                "DELETE FROM orch_meta WHERE key = 'legacy_threads_imported_v1'",
                vec![],
            )
            .await
            .unwrap();

        store.migrate(&runtime()).await.unwrap();
        assert_eq!(
            queue_indexes(&store).await,
            ["orch_queue_position", "orch_queue_thread"]
        );
        let columns = names(&store, "SELECT name FROM pragma_table_info('orch_queue')").await;
        assert!(!columns.contains(&"send_next".to_string()));
        assert!(
            store
                .meta("legacy_threads_imported_v1")
                .await
                .unwrap()
                .is_some(),
            "the legacy import check ran"
        );
        assert_eq!(
            version(&store).await,
            Some(CURRENT_SCHEMA_VERSION.to_string())
        );
    }

    #[tokio::test]
    async fn a_newer_or_unreadable_schema_version_fails_closed() {
        let (_dir, db) = new_db().await;
        let store = store(&db);
        store.migrate(&runtime()).await.unwrap();
        let stamp = async |value: &str| {
            store
                .exec(
                    "UPDATE orch_meta SET value = ?1 WHERE key = 'schema_version'",
                    vec![s(value)],
                )
                .await
                .unwrap();
        };

        let future = (CURRENT_SCHEMA_VERSION + 1).to_string();
        stamp(&future).await;
        store
            .exec("DROP INDEX orch_queue_seq", vec![])
            .await
            .unwrap();
        let error = store.migrate(&runtime()).await.unwrap_err();
        assert!(
            error.to_string().contains("newer than this build supports"),
            "{error}"
        );
        // Nothing was touched: no schema applied, the stamp not lowered.
        assert_eq!(version(&store).await, Some(future));
        assert!(
            !queue_indexes(&store)
                .await
                .contains(&"orch_queue_seq".to_string())
        );
        let opened = crate::engine::Engine::open(store.clone(), runtime()).await;
        assert!(opened.is_err(), "the engine does not open over it");

        stamp("soon").await;
        let error = store.migrate(&runtime()).await.unwrap_err();
        assert!(matches!(error, OrchestratorError::Corrupt(_)), "{error}");
        assert_eq!(version(&store).await, Some("soon".to_string()));
    }
}
