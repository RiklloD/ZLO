//! Schedules as configuration sync carries them between one person's
//! computers (`ironclaw_assistant::config_sync::automations`).
//!
//! What travels is the definition: title, prompt, when it fires, whether
//! each run starts a fresh thread, and the thread it belongs to. Whether a
//! schedule runs (`enabled`) is each computer's own switch and never
//! travels: a schedule that arrives from the other computer is stored
//! switched off, and taking a later edit of its definition never touches
//! the switch, so a schedule active on one computer is never started on
//! the other by sync. Run state (next and last run, counts, errors), a
//! webhook's address token and signing secret, and the screen reads the
//! person allowed are each computer's own too: a webhook schedule gets an
//! address of its own here.

use ironclaw_host_api::ids::{TenantId, ThreadId, UserId};
use libsql::Value as Sql;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::engine::{Engine, Result};
use crate::error::OrchestratorError;
use crate::model::{ScheduleId, now_ms};
use crate::schedules::{COLS, ScheduleRecord, is_webhook, next_slot, normalize_spec, schedule_row};
use crate::store::s;

/// A schedule's definition: the part both computers share.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScheduleDefinition {
    pub title: String,
    pub prompt: String,
    pub spec: Value,
    /// Each run starts a fresh thread instead of posting into `thread_id`.
    pub new_thread: bool,
    pub thread_id: String,
}

impl ScheduleDefinition {
    pub fn of(record: &ScheduleRecord) -> Self {
        Self {
            title: record.title.clone(),
            prompt: record.prompt.clone(),
            spec: record.spec.clone(),
            new_thread: record.new_thread,
            thread_id: record.thread_id.as_str().to_string(),
        }
    }
}

/// What [`Engine::put_synced_schedule`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncedSchedulePut {
    /// Stored as a new schedule, switched off.
    CreatedPaused,
    /// The definition of a schedule already here was replaced; its switch
    /// and run state were kept.
    Updated,
}

impl Engine {
    /// Every schedule of this person, in creation order.
    pub async fn schedules_for_sync(
        &self,
        tenant: &TenantId,
        user: &UserId,
    ) -> Result<Vec<ScheduleRecord>> {
        self.store
            .rows(
                &format!(
                    "SELECT {COLS} FROM orch_schedules WHERE tenant_id = ?1 AND user_id = ?2 \
                     ORDER BY created_at"
                ),
                vec![s(tenant.as_str()), s(user.as_str())],
                schedule_row,
            )
            .await
    }

    /// Store `definition` under `id`: a schedule already here keeps its own
    /// switch, run state, webhook address and screen reads; a new one is
    /// stored switched off.
    pub async fn put_synced_schedule(
        &self,
        tenant: &TenantId,
        user: &UserId,
        id: &ScheduleId,
        definition: &ScheduleDefinition,
    ) -> Result<SyncedSchedulePut> {
        let planner = self.planner()?;
        let prompt = Self::check_schedule_text(&*planner, &definition.prompt)?;
        let spec = normalize_spec(&*planner, &definition.spec)?;
        let title: String = definition.title.trim().chars().take(120).collect();
        if title.is_empty() {
            return Err(OrchestratorError::invalid("a schedule needs a title"));
        }
        let thread_id = ThreadId::new(definition.thread_id.clone())
            .map_err(|e| OrchestratorError::invalid(format!("schedule thread: {e}")))?;
        let now = now_ms();
        match self.schedule(id).await? {
            Some(existing) if existing.tenant_id != *tenant || existing.user_id != *user => Err(
                OrchestratorError::invalid("a schedule with this id belongs to someone else"),
            ),
            Some(existing) => {
                // A new grammar on a running schedule starts from now; a
                // switched-off one is given its slot when switched on.
                let next = if spec != existing.spec && existing.enabled {
                    next_slot(&*planner, &spec, None, now)?
                } else {
                    existing.next_run_at
                };
                let token = match (is_webhook(&spec), &existing.webhook_token) {
                    (true, Some(token)) => Some(token.clone()),
                    (true, None) => Some(crate::schedule_webhooks::new_token()),
                    (false, _) => None,
                };
                self.store
                    .exec(
                        "UPDATE orch_schedules SET title = ?2, prompt = ?3, spec = ?4, \
                         new_thread = ?5, next_run_at = ?6, webhook_token = ?7, \
                         signature = CASE WHEN ?7 IS NULL THEN NULL ELSE signature END, \
                         updated_at = ?8 WHERE id = ?1",
                        vec![
                            s(id.as_str()),
                            s(&title),
                            s(&prompt),
                            s(serde_json::to_string(&spec)?),
                            i64::from(definition.new_thread).into(),
                            next.map_or(Sql::Null, Sql::Integer),
                            token.map_or(Sql::Null, s),
                            now.into(),
                        ],
                    )
                    .await?;
                Ok(SyncedSchedulePut::Updated)
            }
            None => {
                let token = is_webhook(&spec).then(crate::schedule_webhooks::new_token);
                self.store
                    .exec(
                        "INSERT INTO orch_schedules (id, tenant_id, user_id, thread_id, title, \
                         prompt, spec, enabled, next_run_at, created_at, updated_at, new_thread, \
                         webhook_token) \
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0, NULL, ?8, ?8, ?9, ?10)",
                        vec![
                            s(id.as_str()),
                            s(tenant.as_str()),
                            s(user.as_str()),
                            s(thread_id.as_str()),
                            s(&title),
                            s(&prompt),
                            s(serde_json::to_string(&spec)?),
                            now.into(),
                            i64::from(definition.new_thread).into(),
                            token.map_or(Sql::Null, s),
                        ],
                    )
                    .await?;
                Ok(SyncedSchedulePut::CreatedPaused)
            }
        }
    }

    /// Remove this person's schedule `id`; `false` when there was none.
    pub async fn remove_synced_schedule(
        &self,
        tenant: &TenantId,
        user: &UserId,
        id: &ScheduleId,
    ) -> Result<bool> {
        let removed = self
            .store
            .exec(
                "DELETE FROM orch_schedules WHERE id = ?1 AND tenant_id = ?2 AND user_id = ?3",
                vec![s(id.as_str()), s(tenant.as_str()), s(user.as_str())],
            )
            .await?;
        Ok(removed > 0)
    }
}
