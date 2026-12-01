//! Context transfers between threads (`orch_transfers`): forks, merges
//! back, and delegated results carried as context. A transfer an unattended
//! run made (`TransferRecord::unattended`, `crate::unattended`) is delivered
//! as an unattended turn, after a restart too.

use ironclaw_host_api::ids::ThreadId;
use libsql::Value;

use crate::error::OrchestratorError;
use crate::model::*;
use crate::store::{Cols, Store, json_opt, opt, s};

type Result<T> = std::result::Result<T, OrchestratorError>;

const TRANSFER_COLS: &str = "id, kind, source_thread, target_thread, source_point, base_point, strategy, \
    status, delivery, handoff, created_by, created_at, consumed_at, unattended";

/// The `INSERT` of one transfer row, for callers that batch it in a `tx`.
pub(crate) fn insert_transfer_sql(x: &TransferRecord) -> Result<(String, Vec<Value>)> {
    Ok((
        format!(
            "INSERT INTO orch_transfers ({TRANSFER_COLS}) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14)"
        ),
        vec![
            s(x.id.as_str()),
            s(x.kind.as_str()),
            s(x.source_thread.as_str()),
            opt(x.target_thread.as_ref().map(|v| v.as_str().to_string())),
            json_opt(x.source_point.as_ref())?,
            json_opt(x.base_point.as_ref())?,
            s(x.strategy.as_str()),
            s(x.status.as_str()),
            s(x.delivery.as_str()),
            opt(x.handoff.clone()),
            s(x.created_by.as_str()),
            x.created_at.into(),
            opt(x.consumed_at),
            i64::from(x.unattended).into(),
        ],
    ))
}

fn transfer_row(row: &libsql::Row) -> Result<TransferRecord> {
    let mut c = Cols::new(row);
    Ok(TransferRecord {
        id: TransferId::new(c.text()?)?,
        kind: TransferKind::parse(&c.text()?)?,
        source_thread: c.thread()?,
        target_thread: c.othread()?,
        source_point: c.ojson()?,
        base_point: c.ojson()?,
        strategy: TransferStrategy::parse(&c.text()?)?,
        status: TransferStatus::parse(&c.text()?)?,
        delivery: TransferDelivery::parse(&c.text()?)?,
        handoff: c.otext()?,
        created_by: Author::parse(&c.text()?)?,
        created_at: c.int()?,
        consumed_at: c.oint()?,
        unattended: c.int()? != 0,
    })
}

impl Store {
    /// Columns added after the table first shipped.
    pub(crate) async fn upgrade_transfers_schema(&self) -> Result<()> {
        self.add_column_once("orch_transfers", "unattended", "INTEGER NOT NULL DEFAULT 0")
            .await
    }

    pub async fn insert_transfer(&self, x: &TransferRecord) -> Result<()> {
        let (sql, params) = insert_transfer_sql(x)?;
        self.exec(&sql, params).await?;
        Ok(())
    }

    pub async fn transfer(&self, id: &TransferId) -> Result<Option<TransferRecord>> {
        self.row(
            &format!("SELECT {TRANSFER_COLS} FROM orch_transfers WHERE id = ?1"),
            vec![s(id.as_str())],
            transfer_row,
        )
        .await
    }

    pub async fn pending_transfers_now(&self) -> Result<Vec<TransferRecord>> {
        self.rows(
            &format!(
                "SELECT {TRANSFER_COLS} FROM orch_transfers WHERE status = 'pending' AND delivery = 'now' \
                 AND kind IN ('fork','merge_back') ORDER BY created_at"
            ),
            vec![],
            transfer_row,
        )
        .await
    }

    pub async fn pending_next_message(&self, target: &ThreadId) -> Result<Vec<TransferRecord>> {
        self.rows(
            &format!(
                "SELECT {TRANSFER_COLS} FROM orch_transfers WHERE target_thread = ?1 AND status = 'pending' \
                 AND delivery = 'next_message' ORDER BY created_at"
            ),
            vec![s(target.as_str())],
            transfer_row,
        )
        .await
    }

    pub async fn consume_transfer(&self, id: &TransferId) -> Result<bool> {
        let n = self
            .exec(
                "UPDATE orch_transfers SET status = 'consumed', consumed_at = ?2 WHERE id = ?1 AND status = 'pending'",
                vec![s(id.as_str()), now_ms().into()],
            )
            .await?;
        Ok(n > 0)
    }

    pub async fn consume_result_transfers(&self, child: &ThreadId) -> Result<()> {
        self.exec(
            "UPDATE orch_transfers SET status = 'consumed', consumed_at = ?2 WHERE kind = 'subagent_result' \
             AND source_thread = ?1 AND status = 'pending'",
            vec![s(child.as_str()), now_ms().into()],
        )
        .await?;
        Ok(())
    }

    pub async fn fork_origin(&self, fork: &ThreadId) -> Result<Option<TransferRecord>> {
        self.row(
            &format!(
                "SELECT {TRANSFER_COLS} FROM orch_transfers WHERE kind = 'fork' AND target_thread = ?1 \
                 ORDER BY created_at DESC LIMIT 1"
            ),
            vec![s(fork.as_str())],
            transfer_row,
        )
        .await
    }

    /// Forks out of and merges into/out of `thread`.
    pub async fn lineage_rows(&self, thread: &ThreadId) -> Result<Vec<TransferRecord>> {
        self.rows(
            &format!(
                "SELECT {TRANSFER_COLS} FROM orch_transfers WHERE kind IN ('fork','merge_back') \
                 AND (source_thread = ?1 OR target_thread = ?1) ORDER BY created_at"
            ),
            vec![s(thread.as_str())],
            transfer_row,
        )
        .await
    }
}
