//! Plugins an agent loaded into one thread on demand (`orch_thread_plugins`).
//!
//! A profile autoloads the plugins it picks; the rest stay installed but off
//! the thread's tool surface until the agent loads one (the `plugins` tool).
//! A load holds for the thread's whole life, so later turns keep the tools
//! without asking again. Rows are never deleted; a thread holds at most
//! [`MAX_THREAD_PLUGINS`].

use ironclaw_host_api::ids::ThreadId;

use crate::error::OrchestratorError;
use crate::model::now_ms;
use crate::store::{Cols, Store, s};

type Result<T> = std::result::Result<T, OrchestratorError>;

/// Plugins one thread may load on demand; bounds its tool surface.
pub const MAX_THREAD_PLUGINS: usize = 8;

pub(crate) const THREAD_PLUGINS_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS orch_thread_plugins (
  thread_id TEXT NOT NULL,
  plugin_id TEXT NOT NULL,
  loaded_at INTEGER NOT NULL,
  PRIMARY KEY (thread_id, plugin_id)
);
"#;

/// What [`Store::load_thread_plugin`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThreadPluginLoad {
    Loaded,
    AlreadyLoaded,
    /// The thread already holds [`MAX_THREAD_PLUGINS`].
    Full,
}

impl Store {
    /// Plugins loaded into `thread`, oldest first.
    pub async fn thread_plugins(&self, thread: &ThreadId) -> Result<Vec<String>> {
        self.rows(
            "SELECT plugin_id FROM orch_thread_plugins WHERE thread_id = ?1 \
             ORDER BY loaded_at, plugin_id",
            vec![s(thread.as_str())],
            |r| Cols::new(r).text(),
        )
        .await
    }

    /// Load `plugin` into `thread`. Idempotent; the cap is checked in the
    /// same statement as the insert, so two racing loads cannot pass it.
    pub async fn load_thread_plugin(
        &self,
        thread: &ThreadId,
        plugin: &str,
    ) -> Result<ThreadPluginLoad> {
        let cap = i64::try_from(MAX_THREAD_PLUGINS).unwrap_or(i64::MAX);
        let written = self
            .exec(
                "INSERT OR IGNORE INTO orch_thread_plugins (thread_id, plugin_id, loaded_at) \
                 SELECT ?1, ?2, ?3 \
                 WHERE (SELECT COUNT(*) FROM orch_thread_plugins WHERE thread_id = ?1) < ?4",
                vec![s(thread.as_str()), s(plugin), now_ms().into(), cap.into()],
            )
            .await?;
        if written > 0 {
            return Ok(ThreadPluginLoad::Loaded);
        }
        if self
            .thread_plugins(thread)
            .await?
            .iter()
            .any(|p| p == plugin)
        {
            Ok(ThreadPluginLoad::AlreadyLoaded)
        } else {
            Ok(ThreadPluginLoad::Full)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    async fn store() -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().unwrap();
        let db = Arc::new(
            libsql::Builder::new_local(dir.path().join("p.db"))
                .build()
                .await
                .unwrap(),
        );
        let rt = Arc::new(ironclaw_libsql_runtime::LibSqlRuntime::new(db).unwrap());
        let store = Store::new(rt);
        store
            .migrate(&crate::model::RuntimeId::new("fake").unwrap())
            .await
            .unwrap();
        (dir, store)
    }

    #[tokio::test]
    async fn loads_are_per_thread_idempotent_and_capped() {
        let (_dir, store) = store().await;
        let a = ThreadId::new("thread-a").unwrap();
        let b = ThreadId::new("thread-b").unwrap();
        assert!(store.thread_plugins(&a).await.unwrap().is_empty());

        assert_eq!(
            store.load_thread_plugin(&a, "github").await.unwrap(),
            ThreadPluginLoad::Loaded
        );
        assert_eq!(
            store.load_thread_plugin(&a, "github").await.unwrap(),
            ThreadPluginLoad::AlreadyLoaded
        );
        assert_eq!(store.thread_plugins(&a).await.unwrap(), vec!["github"]);
        assert!(store.thread_plugins(&b).await.unwrap().is_empty());

        for i in 1..MAX_THREAD_PLUGINS {
            assert_eq!(
                store
                    .load_thread_plugin(&a, &format!("p{i}"))
                    .await
                    .unwrap(),
                ThreadPluginLoad::Loaded
            );
        }
        assert_eq!(
            store.load_thread_plugin(&a, "one-too-many").await.unwrap(),
            ThreadPluginLoad::Full
        );
        // A loaded plugin still answers "already loaded" on a full thread.
        assert_eq!(
            store.load_thread_plugin(&a, "github").await.unwrap(),
            ThreadPluginLoad::AlreadyLoaded
        );
        assert_eq!(
            store.thread_plugins(&a).await.unwrap().len(),
            MAX_THREAD_PLUGINS
        );
    }
}
