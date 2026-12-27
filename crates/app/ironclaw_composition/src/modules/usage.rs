//! The usage vertical: subscription usage windows for the Usage page, polled
//! on demand (`ironclaw_assistant::usage`, `ironclaw_usage`).

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use ironclaw_assistant::usage::UsageProductSurface;
use ironclaw_libsql_runtime::ForeignStore;
use ironclaw_product_contracts::surface::ProductSurface;
use ironclaw_usage::{SqliteCell, SqliteReadError, SqliteReader, SqliteStore};

use super::{RuntimeModule, SurfaceDecorationContext};
use crate::{RebornBuildError, RuntimeOperatorSecretValueStore};

pub(super) struct UsageModule;

impl RuntimeModule for UsageModule {
    fn id(&self) -> &'static str {
        "usage"
    }

    /// Answers the usage report and history views; everything else passes
    /// through.
    fn decorate_product_surface(
        &self,
        ctx: &SurfaceDecorationContext<'_>,
        surface: Arc<dyn ProductSurface>,
    ) -> Result<Arc<dyn ProductSurface>, RebornBuildError> {
        let Some(runtime) = ctx.runtime else {
            return Ok(surface);
        };
        let secrets = RuntimeOperatorSecretValueStore::shared(runtime.secret_store());
        let usage = ironclaw_usage::UsageMonitor::for_host(secrets, Arc::new(ForeignStores));
        Ok(Arc::new(UsageProductSurface::new(surface, Arc::new(usage))))
    }
}

/// The coding CLIs' own SQLite stores, through the driver the runtime links.
struct ForeignStores;

struct Opened {
    store: ForeignStore,
    runtime: tokio::runtime::Handle,
}

impl SqliteReader for ForeignStores {
    fn open(&self, path: &Path, limit: Duration) -> Result<Box<dyn SqliteStore>, SqliteReadError> {
        let runtime = tokio::runtime::Handle::current();
        let store = runtime
            .block_on(ForeignStore::open(path, limit))
            .map_err(unreadable)?;
        Ok(Box::new(Opened { store, runtime }))
    }
}

impl SqliteStore for Opened {
    fn read(
        &self,
        sql: &str,
        on_row: &mut dyn FnMut(&[SqliteCell]) -> Result<(), SqliteReadError>,
    ) -> Result<(), SqliteReadError> {
        let row = |row: &libsql::Row| {
            let cells = (0..row.column_count())
                .map(|i| row.get_value(i).map(cell))
                .collect::<Result<Vec<_>, _>>()
                .map_err(unreadable)?;
            on_row(&cells)
        };
        self.runtime.block_on(self.store.read(sql, row, unreadable))
    }

    fn reopened(&self) -> bool {
        self.store.reopened()
    }
}

fn unreadable(error: impl std::fmt::Display) -> SqliteReadError {
    SqliteReadError(error.to_string())
}

fn cell(value: libsql::Value) -> SqliteCell {
    match value {
        libsql::Value::Null => SqliteCell::Null,
        libsql::Value::Integer(n) => SqliteCell::Integer(n),
        libsql::Value::Real(n) => SqliteCell::Real(n),
        libsql::Value::Text(text) => SqliteCell::Text(text),
        libsql::Value::Blob(bytes) => SqliteCell::Blob(bytes),
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_support::assert_module_conformance;
    use super::*;

    #[tokio::test]
    async fn usage_module_meets_the_conformance_contract() {
        assert_module_conformance(|| Box::new(UsageModule)).await;
    }

    #[tokio::test]
    async fn a_clis_store_reads_through_the_port_and_a_missing_one_is_not_made() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cli.db");
        let db = libsql::Builder::new_local(&path).build().await.unwrap();
        db.connect()
            .unwrap()
            .execute_batch(
                "CREATE TABLE t (a, b, c, d, e); INSERT INTO t VALUES (NULL, 1, 1.5, 'x', X'01');",
            )
            .await
            .unwrap();
        let missing = dir.path().join("none.db");
        let (rows, created) = tokio::task::spawn_blocking(move || {
            let limit = Duration::from_secs(10);
            let store = ForeignStores.open(&path, limit).unwrap();
            let mut rows = Vec::new();
            store
                .read("SELECT * FROM t", &mut |row| {
                    rows.push(row.to_vec());
                    Ok(())
                })
                .unwrap();
            let stop = store.read("SELECT * FROM t", &mut |_| {
                Err(SqliteReadError("enough".into()))
            });
            assert_eq!(stop.unwrap_err().to_string(), "enough");
            assert!(ForeignStores.open(&missing, limit).is_err());
            (rows, missing.exists())
        })
        .await
        .unwrap();
        assert_eq!(
            rows,
            [[
                SqliteCell::Null,
                SqliteCell::Integer(1),
                SqliteCell::Real(1.5),
                SqliteCell::Text("x".into()),
                SqliteCell::Blob(vec![1]),
            ]]
        );
        assert!(!created);
    }
}
