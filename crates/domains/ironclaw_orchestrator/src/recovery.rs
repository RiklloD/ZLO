//! Automatic recovery: usage-limit resume and restart continuation.

use ironclaw_host_api::ids::ThreadId;
use serde_json::{Value, json};

use crate::engine::{Engine, Result, continue_prompt, skip_note};
use crate::model::*;
use crate::restart::{self, SkipReason};
use crate::runtime::TurnOrigin;
use crate::store::TaskPatch;
use crate::wake_backoff::WakePath;

/// Accept reset times from one minute ago up to eight days ahead.
const USAGE_RESET_WINDOW_MS: (i64, i64) = (60_000, 8 * 86_400_000);

impl Engine {
    /// Arm (or re-arm, bounded) an automatic resume for a usage-limit
    /// failure. Returns whether a resume is armed.
    pub(crate) async fn arm_usage_limit(
        &self,
        thread: &ThreadId,
        reset_at: Millis,
        error: Option<&str>,
    ) -> Result<bool> {
        let now = now_ms();
        if reset_at <= now - USAGE_RESET_WINDOW_MS.0 || reset_at > now + USAGE_RESET_WINDOW_MS.1 {
            return Ok(false);
        }
        let detail = json!({"error": error.map(|e| clip(e, 500))});
        match self
            .store
            .recovery_at(thread, RecoveryKind::UsageLimit, reset_at)
            .await?
        {
            None => {
                self.store
                    .insert_recovery(&RecoveryRecord {
                        id: RecoveryId::generate(),
                        thread_id: thread.clone(),
                        kind: RecoveryKind::UsageLimit,
                        reset_at,
                        status: RecoveryStatus::Armed,
                        detail,
                        attempts: 0,
                        created_at: now,
                        fired_at: None,
                    })
                    .await?;
            }
            Some(existing) if existing.status == RecoveryStatus::Armed => {}
            Some(existing) => {
                // The same window failed again after a resume fired.
                if existing.attempts >= restart::MAX_USAGE_LIMIT_ATTEMPTS {
                    return Ok(false);
                }
                self.store.rearm_recovery(&existing.id, &detail).await?;
            }
        }
        Ok(true)
    }

    pub(crate) async fn fire_usage_limits(&self) -> Result<()> {
        let settings = self.store.settings().await?;
        if !settings.resume_on_usage_limit {
            return Ok(());
        }
        let due = now_ms() - settings.usage_limit_grace_ms;
        for r in self
            .store
            .armed_recoveries(RecoveryKind::UsageLimit)
            .await?
        {
            if r.reset_at > due || !self.wake_backoff.ready(&r.thread_id, WakePath::UsageLimit) {
                continue;
            }
            let outcome = self.fire_usage_limit(&r).await;
            self.wake_backoff
                .settle(&r.thread_id, WakePath::UsageLimit, outcome);
        }
        Ok(())
    }

    /// One due usage-limit resume; `true` once its turn started.
    async fn fire_usage_limit(&self, r: &RecoveryRecord) -> Result<bool> {
        let Some(thread) = self.store.thread(&r.thread_id).await? else {
            self.store
                .settle_recovery(&r.id, RecoveryStatus::Cancelled, Some("thread gone"))
                .await?;
            return Ok(false);
        };
        if thread.last_user_at.unwrap_or(0) > r.created_at {
            // The user already moved on.
            self.store
                .settle_recovery(&r.id, RecoveryStatus::Superseded, None)
                .await?;
            return Ok(false);
        }
        if !self.fire_continuation(r).await? {
            return Ok(false);
        }
        if let Ok(Some(task)) = self.store.task_for_child(&r.thread_id).await
            && let Err(error) = self
                .store
                .move_task(
                    &task.id,
                    &[TaskStatus::Waiting],
                    true,
                    TaskStatus::Running,
                    TaskPatch {
                        error: Some(None),
                        ..TaskPatch::default()
                    },
                )
                .await
        {
            tracing::debug!(%error, "resumed child's task not moved back to running");
        }
        Ok(true)
    }

    /// A restart intent that will not continue: settle it, and finalize a
    /// delegated child that still owes its parent a result.
    async fn settle_skipped_restart(
        &self,
        r: &RecoveryRecord,
        status: RecoveryStatus,
        note: Option<&'static str>,
        keep_task: bool,
    ) -> Result<()> {
        if !self.store.settle_recovery(&r.id, status, note).await? || keep_task {
            return Ok(());
        }
        if let Some(task) = self.store.task_for_child(&r.thread_id).await?
            && matches!(
                task.status,
                TaskStatus::Starting | TaskStatus::Running | TaskStatus::WaitingChildren
            )
        {
            let why = note.unwrap_or("not continued").replace('_', " ");
            self.finalize(
                &task,
                TaskStatus::Interrupted,
                task.result.clone(),
                Some(format!(
                    "The backend restarted and the task was not continued ({why})."
                )),
            )
            .await?;
        }
        Ok(())
    }

    /// Record (or merge into) the armed restart intent for `thread`.
    pub(crate) async fn record_restart_intent(
        &self,
        thread: &ThreadId,
        detail: Value,
        cut_at: Millis,
    ) -> Result<()> {
        if now_ms() - cut_at > restart::MAX_INTENT_AGE_MS
            || self.store.thread(thread).await?.is_none()
        {
            return Ok(());
        }
        if self
            .store
            .armed_recovery(thread, RecoveryKind::Restart)
            .await?
            .is_some()
        {
            return Ok(());
        }
        self.store
            .insert_recovery(&RecoveryRecord {
                id: RecoveryId::generate(),
                thread_id: thread.clone(),
                kind: RecoveryKind::Restart,
                reset_at: cut_at,
                status: RecoveryStatus::Armed,
                detail,
                attempts: 0,
                created_at: now_ms(),
                fired_at: None,
            })
            .await?;
        Ok(())
    }

    pub(crate) async fn fire_restarts(&self) -> Result<()> {
        let settings = self.store.settings().await?;
        for r in self.store.armed_recoveries(RecoveryKind::Restart).await? {
            if !self.wake_backoff.ready(&r.thread_id, WakePath::Restart) {
                continue;
            }
            let outcome = match self.continue_restarted(&r, &settings).await {
                Ok(outcome) => outcome,
                Err(error) => {
                    self.wake_backoff
                        .settle(&r.thread_id, WakePath::Restart, Err(error));
                    continue;
                }
            };
            let Some(outcome) = outcome else {
                continue; // busy or not reachable yet; the next tick retries
            };
            // A quit-interrupted child stays live until the user continues it.
            let keep_task = outcome == Err(SkipReason::Interrupted);
            let (status, note) = match outcome {
                Ok(()) => (RecoveryStatus::Fired, None),
                Err(reason) => (
                    match reason {
                        SkipReason::Superseded => RecoveryStatus::Superseded,
                        SkipReason::Exhausted => RecoveryStatus::Exhausted,
                        SkipReason::Expired => RecoveryStatus::Expired,
                        _ => RecoveryStatus::Skipped,
                    },
                    Some(skip_note(reason)),
                ),
            };
            if status == RecoveryStatus::Fired {
                continue; // marked when it fired (`fire_continuation`)
            }
            if let Err(error) = self
                .settle_skipped_restart(&r, status, note, keep_task)
                .await
            {
                self.wake_backoff
                    .settle(&r.thread_id, WakePath::Restart, Err(error));
            }
        }
        Ok(())
    }

    /// T3 `continueRestartedRun`. `None` = retry later; `Some(Err)` = settle
    /// without continuing.
    async fn continue_restarted(
        &self,
        r: &RecoveryRecord,
        settings: &Settings,
    ) -> Result<Option<std::result::Result<(), SkipReason>>> {
        if !settings.continue_after_restart {
            return Ok(Some(Err(SkipReason::Disabled)));
        }
        let Some(thread) = self.store.thread(&r.thread_id).await? else {
            return Ok(Some(Err(SkipReason::Expired)));
        };
        let cut_at = r.reset_at;
        if thread.last_user_at.unwrap_or(0) > cut_at {
            return Ok(Some(Err(SkipReason::Superseded)));
        }
        match self.store.hold(&r.thread_id).await? {
            Some(HoldReason::Interrupted) => return Ok(Some(Err(SkipReason::Interrupted))),
            Some(_) => return Ok(Some(Err(SkipReason::Stopped))),
            None => {}
        }
        // A later turn already concluded on this thread: nothing is cut any more.
        if !thread.is_running() && thread.turn_ended_at.unwrap_or(0) > cut_at {
            let later_completed = self
                .store
                .turn_log(&r.thread_id, 1)
                .await?
                .first()
                .is_some_and(|t| {
                    t.ended_at > cut_at && t.status == crate::runtime::TurnEndStatus::Completed
                });
            if later_completed {
                return Ok(Some(Err(SkipReason::Superseded)));
            }
        }
        if restart::is_maintenance_command(r.detail["prompt"].as_str()) {
            return Ok(Some(Err(SkipReason::Maintenance)));
        }
        // A turn that keeps killing the backend would otherwise restart forever.
        let since = thread.last_user_at.unwrap_or(0);
        if self.store.restart_chain(&r.thread_id, since).await? >= restart::MAX_CONTINUATION_CHAIN {
            return Ok(Some(Err(SkipReason::Exhausted)));
        }
        if now_ms() - r.created_at > restart::MAX_INTENT_AGE_MS {
            return Ok(Some(Err(SkipReason::Expired)));
        }
        if self.fire_continuation(r).await? {
            return Ok(Some(Ok(())));
        }
        Ok(None)
    }

    /// Start recovery `r`'s continuation turn. The recovery is claimed
    /// (`firing`, its one attempt) before the runtime is called, so it can
    /// never start twice; `fired` once the turn started, back to `armed`
    /// (attempt returned) when it did not. `true` once the turn started.
    async fn fire_continuation(&self, r: &RecoveryRecord) -> Result<bool> {
        // Cheap checks first: a busy thread costs no writes.
        let idle = self
            .store
            .thread(&r.thread_id)
            .await?
            .is_some_and(|t| !t.is_running());
        if !idle
            || self.acks.holds_running(&r.thread_id)
            || self.store.hold(&r.thread_id).await?.is_some()
            || !self.move_recovery(&r.id, RecoveryMove::Claim).await?
        {
            return Ok(false);
        }
        let started = self
            .deliver(
                &r.thread_id,
                continue_prompt(),
                TurnOrigin::AutoContinue,
                true,
            )
            .await;
        let after = if matches!(started, Ok(true)) {
            RecoveryMove::Started
        } else {
            RecoveryMove::Release
        };
        // A failed write leaves it `firing`: never fired again here, and
        // boot settles it by whether a turn started.
        if let Err(error) = self.move_recovery(&r.id, after).await {
            tracing::warn!(%error, recovery = %r.id, "continuation state not saved; boot settles it");
        }
        started
    }

    async fn move_recovery(&self, id: &RecoveryId, step: RecoveryMove) -> Result<bool> {
        let sql = match step {
            RecoveryMove::Claim => {
                "UPDATE orch_recoveries SET status = 'firing', attempts = attempts + 1, \
                 fired_at = ?2 WHERE id = ?1 AND status = 'armed'"
            }
            RecoveryMove::Started => {
                "UPDATE orch_recoveries SET status = 'fired' WHERE id = ?1 AND status = 'firing'"
            }
            RecoveryMove::Release => {
                "UPDATE orch_recoveries SET status = 'armed', fired_at = NULL, \
                 attempts = MAX(attempts - 1, 0) WHERE id = ?1 AND status = 'firing'"
            }
        };
        let mut params = vec![crate::store::s(id.as_str())];
        if matches!(step, RecoveryMove::Claim) {
            params.push(now_ms().into());
        }
        let n = self.store.exec(sql, params).await?;
        Ok(n > 0)
    }

    /// Boot: a continuation left `firing` is `fired` when its thread
    /// recorded a turn start at or after the claim, else armed again.
    pub(crate) async fn settle_firing_continuations(&self) -> Result<()> {
        self.store
            .tx(vec![
                (
                    "UPDATE orch_recoveries SET status = 'fired' WHERE status = 'firing' \
                     AND fired_at <= COALESCE((SELECT t.turn_started_at FROM orch_threads t \
                     WHERE t.thread_id = orch_recoveries.thread_id), 0)"
                        .to_string(),
                    vec![],
                ),
                (
                    "UPDATE orch_recoveries SET status = 'armed', fired_at = NULL, \
                     attempts = MAX(attempts - 1, 0) WHERE status = 'firing'"
                        .to_string(),
                    vec![],
                ),
            ])
            .await
    }
}

#[derive(Clone, Copy)]
enum RecoveryMove {
    Claim,
    Started,
    Release,
}
