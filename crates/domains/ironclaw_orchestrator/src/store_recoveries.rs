//! Usage-limit and restart recoveries (`orch_recoveries`), moved out of
//! `crate::store` unchanged.

use ironclaw_host_api::ids::ThreadId;

use crate::model::*;
use crate::store::{Cols, Result, Store, opt, s};

const RECOVERY_COLS: &str =
    "id, thread_id, kind, reset_at, status, detail, attempts, created_at, fired_at";

fn recovery_row(row: &libsql::Row) -> Result<RecoveryRecord> {
    let mut c = Cols::new(row);
    Ok(RecoveryRecord {
        id: RecoveryId::new(c.text()?)?,
        thread_id: c.thread()?,
        kind: RecoveryKind::parse(&c.text()?)?,
        reset_at: c.int()?,
        status: RecoveryStatus::parse(&c.text()?)?,
        detail: c.ojson()?.unwrap_or(serde_json::Value::Null),
        attempts: c.int()? as u32,
        created_at: c.int()?,
        fired_at: c.oint()?,
    })
}

impl Store {
    pub async fn recovery_at(
        &self,
        thread: &ThreadId,
        kind: RecoveryKind,
        reset_at: Millis,
    ) -> Result<Option<RecoveryRecord>> {
        self.row(
            &format!(
                "SELECT {RECOVERY_COLS} FROM orch_recoveries WHERE thread_id = ?1 AND kind = ?2 AND reset_at = ?3"
            ),
            vec![s(thread.as_str()), s(kind.as_str()), reset_at.into()],
            recovery_row,
        )
        .await
    }

    pub async fn armed_recovery(
        &self,
        thread: &ThreadId,
        kind: RecoveryKind,
    ) -> Result<Option<RecoveryRecord>> {
        self.row(
            &format!(
                "SELECT {RECOVERY_COLS} FROM orch_recoveries WHERE thread_id = ?1 AND kind = ?2 \
                 AND status = 'armed' ORDER BY created_at LIMIT 1"
            ),
            vec![s(thread.as_str()), s(kind.as_str())],
            recovery_row,
        )
        .await
    }

    pub async fn armed_recoveries(&self, kind: RecoveryKind) -> Result<Vec<RecoveryRecord>> {
        self.rows(
            &format!(
                "SELECT {RECOVERY_COLS} FROM orch_recoveries WHERE kind = ?1 AND status = 'armed' ORDER BY created_at"
            ),
            vec![s(kind.as_str())],
            recovery_row,
        )
        .await
    }

    pub async fn recoveries_for(&self, thread: &ThreadId) -> Result<Vec<RecoveryRecord>> {
        self.rows(
            &format!(
                "SELECT {RECOVERY_COLS} FROM orch_recoveries WHERE thread_id = ?1 ORDER BY created_at DESC LIMIT 20"
            ),
            vec![s(thread.as_str())],
            recovery_row,
        )
        .await
    }

    pub async fn insert_recovery(&self, r: &RecoveryRecord) -> Result<bool> {
        let n = self
            .exec(
                &format!(
                    "INSERT OR IGNORE INTO orch_recoveries ({RECOVERY_COLS}) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)"
                ),
                vec![
                    s(r.id.as_str()),
                    s(r.thread_id.as_str()),
                    s(r.kind.as_str()),
                    r.reset_at.into(),
                    s(r.status.as_str()),
                    s(serde_json::to_string(&r.detail)?),
                    i64::from(r.attempts).into(),
                    r.created_at.into(),
                    opt(r.fired_at),
                ],
            )
            .await?;
        Ok(n > 0)
    }

    pub async fn rearm_recovery(&self, id: &RecoveryId, detail: &serde_json::Value) -> Result<()> {
        self.exec(
            "UPDATE orch_recoveries SET status = 'armed', created_at = ?2, fired_at = NULL, detail = ?3 WHERE id = ?1",
            vec![s(id.as_str()), now_ms().into(), s(serde_json::to_string(detail)?)],
        )
        .await?;
        Ok(())
    }

    /// Settle an armed recovery. `fired` bumps attempts and stamps `fired_at`.
    pub async fn settle_recovery(
        &self,
        id: &RecoveryId,
        status: RecoveryStatus,
        note: Option<&str>,
    ) -> Result<bool> {
        let fired = status == RecoveryStatus::Fired;
        let n = self
            .exec(
                "UPDATE orch_recoveries SET status = ?2, \
                 attempts = attempts + CASE WHEN ?3 THEN 1 ELSE 0 END, \
                 fired_at = CASE WHEN ?3 THEN ?4 ELSE fired_at END, \
                 detail = CASE WHEN ?5 IS NULL THEN detail ELSE json_set(detail, '$.outcome', ?5) END \
                 WHERE id = ?1 AND status = 'armed'",
                vec![
                    s(id.as_str()),
                    s(status.as_str()),
                    fired.into(),
                    now_ms().into(),
                    opt(note),
                ],
            )
            .await?;
        Ok(n > 0)
    }

    pub async fn cancel_armed_recoveries(&self, thread: &ThreadId) -> Result<u64> {
        self.exec(
            "UPDATE orch_recoveries SET status = 'cancelled' WHERE thread_id = ?1 AND status = 'armed'",
            vec![s(thread.as_str())],
        )
        .await
    }

    /// Restart continuations fired since `since` (the last user turn).
    pub async fn restart_chain(&self, thread: &ThreadId, since: Millis) -> Result<u32> {
        let n = self
            .row(
                "SELECT COUNT(*) FROM orch_recoveries WHERE thread_id = ?1 AND kind = 'restart' \
                 AND status IN ('fired','firing') AND fired_at > ?2",
                vec![s(thread.as_str()), since.into()],
                |r| Cols::new(r).int(),
            )
            .await?
            .unwrap_or(0);
        Ok(n as u32)
    }
}
