//! Automatic recovery: usage-limit resume and restart continuation.

use ironclaw_host_api::ids::ThreadId;
use serde_json::{Value, json};

use crate::engine::{Engine, Result};
use crate::model::*;
use crate::restart::{self, SkipReason};
use crate::runtime::{TurnEndStatus, TurnOrigin, TurnOutcome};
use crate::store::{Cols, LiveWork, TaskPatch, s};
use crate::wake_backoff::WakePath;

/// Accept reset times from one minute ago up to eight days ahead.
const USAGE_RESET_WINDOW_MS: (i64, i64) = (60_000, 8 * 86_400_000);

/// How long after a refused resume the next one goes out, when the provider
/// names no later reset (T3 Code #33737). Then the person decides.
const REFUSED_RESUME_WAITS_MS: [i64; 3] = [2 * 60_000, 5 * 60_000, 15 * 60_000];

impl Engine {
    /// The limit was reached (`outcome`): arm the thread's resume, at the
    /// reset, or a little later when the resume itself was just refused:
    /// providers let work through some minutes after the time they name.
    pub(crate) async fn arm_resume(
        &self,
        thread: &ThreadId,
        outcome: &TurnOutcome,
    ) -> Result<bool> {
        let error = outcome.error.as_deref();
        if let Some(reset) = outcome.usage_limit_resets_at
            && self.arm_usage_limit(thread, reset, error).await?
        {
            return Ok(true);
        }
        let limited = outcome.usage_limit_resets_at.is_some()
            || error.is_some_and(|error| error.starts_with("usage_limit"));
        if outcome.status != TurnEndStatus::Failed || !limited {
            return Ok(false);
        }
        let now = now_ms();
        let latest = self.store.recoveries_for(thread).await?.into_iter().next();
        let Some(refused) = latest.filter(|r| {
            r.kind == RecoveryKind::UsageLimit
                && r.reset_at <= now
                && matches!(r.status, RecoveryStatus::Fired | RecoveryStatus::Armed)
        }) else {
            return Ok(false);
        };
        // The person wrote since: this turn is theirs, not the resume.
        let theirs = self
            .store
            .thread(thread)
            .await?
            .is_none_or(|t| t.last_user_at.unwrap_or(0) > refused.created_at);
        let count = refused.detail["refused"].as_u64().unwrap_or(0);
        let wait = usize::try_from(count)
            .ok() // silent-ok: a count past any wait has no next one
            .and_then(|count| REFUSED_RESUME_WAITS_MS.get(count));
        let Some(wait) = wait.filter(|_| !theirs) else {
            return Ok(false);
        };
        self.store
            .insert_recovery(&RecoveryRecord {
                id: RecoveryId::generate(),
                thread_id: thread.clone(),
                kind: RecoveryKind::UsageLimit,
                reset_at: now + wait,
                status: RecoveryStatus::Armed,
                detail: json!({"error": error.map(|e| clip(e, 500)), "refused": count + 1}),
                attempts: 0,
                created_at: now,
                fired_at: None,
            })
            .await?;
        Ok(true)
    }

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

    /// A usage-limit resume will fire for `thread` (armed, resuming on, and
    /// not superseded by a message the person sent since).
    pub(crate) async fn usage_resume_armed(&self, thread: &ThreadRecord) -> Result<bool> {
        Ok(self.store.settings().await?.resume_on_usage_limit
            && self
                .store
                .armed_recovery(&thread.thread_id, RecoveryKind::UsageLimit)
                .await?
                .is_some_and(|r| thread.last_user_at.unwrap_or(0) <= r.created_at))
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

    /// Record the armed restart intent for `thread`, unless it already has
    /// one: a single conditional insert ([`restart_intent_sql`]).
    pub(crate) async fn record_restart_intent(
        &self,
        thread: &ThreadId,
        detail: Value,
        cut_at: Millis,
    ) -> Result<()> {
        let (sql, params) = restart_intent_sql(thread, &detail, cut_at)?;
        self.store.exec(&sql, params).await?;
        Ok(())
    }

    /// Boot: live work another engine instance left behind was cut by its
    /// exit. Each row is recovered in its own transaction
    /// ([`Self::recover_cut`]); nothing here calls a runtime.
    pub(crate) async fn recover_cut_work(&self) -> Result<()> {
        for work in self.store.live_work().await? {
            if work.instance_id != self.instance_id {
                self.recover_cut(&work).await?;
            }
        }
        self.idle_orphan_running().await
    }

    /// Boot: a thread that reads as running since before this engine opened,
    /// with no live-work marker, has no turn any engine knows of (its marker
    /// was lost before [`crate::store::Store::start_turn`] wrote the two
    /// together), so nothing would ever end it. It goes idle; with no marker
    /// there is no cut turn to continue. A runtime that reports its own
    /// restart cuts still owns its threads' ends ([`Self::recover_cut`]
    /// leaves them running on purpose).
    async fn idle_orphan_running(&self) -> Result<()> {
        const NO_MARKER: &str = "turn_state = 'running' \
             AND (turn_started_at IS NULL OR turn_started_at < ?1) AND NOT EXISTS \
             (SELECT 1 FROM orch_live_work w WHERE w.thread_id = orch_threads.thread_id)";
        let orphans = self
            .store
            .rows(
                &format!("SELECT thread_id, runtime_id FROM orch_threads WHERE {NO_MARKER}"),
                vec![self.started_at.into()],
                |row| {
                    let mut c = Cols::new(row);
                    Ok((c.thread()?, c.text()?))
                },
            )
            .await?;
        for (thread, runtime) in orphans {
            if self.reports_restart_cuts(&runtime) {
                continue;
            }
            // Conditional again: a turn that started since keeps running.
            let idled = self
                .store
                .exec(
                    &format!(
                        "UPDATE orch_threads SET turn_state = ?3, turn_ended_at = ?4, last_error = NULL, \
                         active_run_id = NULL, updated_at = ?4 WHERE thread_id = ?2 AND {NO_MARKER}"
                    ),
                    vec![
                        self.started_at.into(),
                        s(thread.as_str()),
                        s(TurnState::Idle.as_str()),
                        now_ms().into(),
                    ],
                )
                .await?;
            if idled > 0 {
                tracing::debug!(%thread, "orphan running thread idled at boot");
            }
        }
        Ok(())
    }

    fn reports_restart_cuts(&self, runtime: &str) -> bool {
        RuntimeId::new(runtime)
            .ok() // silent-ok: an unknown runtime id reports nothing itself
            .and_then(|id| self.runtime(&id).ok())
            .is_some_and(|rt| rt.capabilities().reports_restart_cuts)
    }

    /// One cut turn's recovery, all or nothing: the live-work marker goes,
    /// the restart intent is armed and the thread stops reading as running
    /// in one transaction. A crash or a failed statement leaves the marker,
    /// so the next boot recovers the turn again; a marker that is already
    /// gone (or replaced) writes nothing.
    async fn recover_cut(&self, work: &LiveWork) -> Result<()> {
        let self_reporting = work.detail["runtime"]
            .as_str()
            .is_some_and(|id| self.reports_restart_cuts(id));
        let marker = (
            "DELETE FROM orch_live_work WHERE thread_id = ?1 AND instance_id = ?2 AND updated_at = ?3"
                .to_string(),
            vec![
                s(work.thread_id.as_str()),
                s(&work.instance_id),
                work.updated_at.into(),
            ],
        );
        if self_reporting {
            // Its own terminal event (`cut_by_restart`) arms the continuation.
            self.store.tx_when(marker, vec![]).await?;
            return Ok(());
        }
        let mut detail = work.detail.clone();
        if detail.get("cause").is_none() {
            detail["cause"] = json!("crash");
        }
        let intent = restart_intent_sql(&work.thread_id, &detail, work.updated_at)?;
        // The thread is not running any more, whatever its row says.
        let idle = (
            "UPDATE orch_threads SET turn_state = ?2, turn_ended_at = ?3, last_error = NULL,              active_run_id = NULL, updated_at = ?3 WHERE thread_id = ?1"
                .to_string(),
            vec![
                s(work.thread_id.as_str()),
                s(TurnState::Idle.as_str()),
                now_ms().into(),
            ],
        );
        self.store.tx_when(marker, vec![intent, idle]).await?;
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
                    Some(reason.as_str()),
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
        if !self.store.open_questions(&r.thread_id).await?.is_empty() {
            return Ok(Some(Err(SkipReason::Asked)));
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
        let idle = self
            .store
            .thread(&r.thread_id)
            .await?
            .is_some_and(|t| !t.is_running());
        if !idle || self.store.hold(&r.thread_id).await?.is_some() {
            return Ok(false);
        }
        let started = self
            .deliver(
                &r.thread_id,
                restart::CONTINUE_PROMPT.to_string(),
                TurnOrigin::AutoContinue,
                true,
            )
            .await?;
        if started
            && let Err(error) = self
                .store
                .exec(
                    "UPDATE orch_recoveries SET status = 'fired', attempts = attempts + 1, \
                     fired_at = ?2 WHERE id = ?1 AND status = 'armed'",
                    vec![s(r.id.as_str()), now_ms().into()],
                )
                .await
        {
            tracing::warn!(%error, recovery = %r.id, "continuation fired state not saved");
        }
        Ok(started)
    }
}

/// The armed restart intent for `thread`, as one conditional insert: written
/// only while the cut is fresh, the thread exists and no restart intent is
/// armed for it already, so recording it twice keeps the first.
fn restart_intent_sql(
    thread: &ThreadId,
    detail: &Value,
    cut_at: Millis,
) -> Result<(String, Vec<libsql::Value>)> {
    let now = now_ms();
    Ok((
        "INSERT OR IGNORE INTO orch_recoveries \
         (id, thread_id, kind, reset_at, status, detail, attempts, created_at, fired_at) \
         SELECT ?1, ?2, ?3, ?4, ?5, ?6, 0, ?7, NULL \
         WHERE ?7 - ?4 <= ?8 \
           AND EXISTS (SELECT 1 FROM orch_threads WHERE thread_id = ?2) \
           AND NOT EXISTS (SELECT 1 FROM orch_recoveries \
                           WHERE thread_id = ?2 AND kind = ?3 AND status = ?5)"
            .to_string(),
        vec![
            s(RecoveryId::generate().as_str()),
            s(thread.as_str()),
            s(RecoveryKind::Restart.as_str()),
            cut_at.into(),
            s(RecoveryStatus::Armed.as_str()),
            s(serde_json::to_string(detail)?),
            now.into(),
            restart::MAX_INTENT_AGE_MS.into(),
        ],
    ))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use crate::model::*;
    use crate::tests::{harness, open_engine, scope, tid};

    const FAIL_IDLE: &str = "CREATE TRIGGER fail_idle BEFORE UPDATE ON orch_threads \
                             BEGIN SELECT RAISE(ABORT, 'simulated failure'); END";

    #[tokio::test]
    async fn boot_recovery_is_atomic_idempotent_and_survives_a_failed_attempt() {
        let h = harness().await;
        let store = h.engine.store();
        let a = tid("a");
        h.engine.ensure_thread(&a, &scope(), None).await.unwrap();
        store
            .set_turn_running(&a, Some("r1"), now_ms())
            .await
            .unwrap();
        store
            .put_live_work(&a, "old-instance", &json!({"run_id": "r1"}))
            .await
            .unwrap();
        let marker = store.live_work().await.unwrap();

        // The last statement fails: the whole transition rolls back.
        store.exec(FAIL_IDLE, vec![]).await.unwrap();
        let fresh = open_engine(&h.db).await;
        assert!(fresh.recover_cut_work().await.is_err());
        assert_eq!(store.live_work().await.unwrap(), marker, "marker kept");
        assert!(store.recoveries_for(&a).await.unwrap().is_empty());
        assert!(store.thread(&a).await.unwrap().unwrap().is_running());

        // The next boot still finds the marker and commits all three writes.
        store.exec("DROP TRIGGER fail_idle", vec![]).await.unwrap();
        fresh.recover_cut_work().await.unwrap();
        assert!(store.live_work().await.unwrap().is_empty());
        let thread = store.thread(&a).await.unwrap().unwrap();
        assert!(!thread.is_running());
        assert_eq!(thread.active_run_id, None);
        let intents = store.recoveries_for(&a).await.unwrap();
        assert_eq!(intents.len(), 1);
        assert_eq!(intents[0].kind, RecoveryKind::Restart);
        assert_eq!(intents[0].status, RecoveryStatus::Armed);
        assert_eq!(intents[0].reset_at, marker[0].updated_at);
        assert_eq!(intents[0].detail["cause"], "crash");
        assert_eq!(intents[0].detail["run_id"], "r1");

        // Run again, and with a second cut of the same thread: one intent.
        fresh.recover_cut_work().await.unwrap();
        store
            .put_live_work(&a, "older-instance", &json!({"run_id": "r2"}))
            .await
            .unwrap();
        fresh.recover_cut_work().await.unwrap();
        fresh
            .record_restart_intent(&a, json!({"cause": "crash"}), now_ms())
            .await
            .unwrap();
        assert!(store.live_work().await.unwrap().is_empty());
        assert_eq!(store.recoveries_for(&a).await.unwrap(), intents);
    }

    /// A crash between "running" and its marker (before the two were one
    /// transaction) left a thread nothing would ever end.
    #[tokio::test]
    async fn boot_idles_a_running_thread_that_has_no_live_work_marker() {
        let h = harness().await;
        let store = h.engine.store();
        let (orphan, live, mine) = (tid("orphan"), tid("live"), tid("mine"));
        for thread in [&orphan, &live, &mine] {
            h.engine
                .ensure_thread(thread, &scope(), None)
                .await
                .unwrap();
        }
        for thread in [&orphan, &live] {
            store
                .set_turn_running(thread, Some("r1"), now_ms() - 60_000)
                .await
                .unwrap();
        }
        let fresh = open_engine(&h.db).await;
        // Started by this engine: never an orphan of an earlier one.
        store
            .set_turn_running(&mine, Some("r1"), fresh.started_at)
            .await
            .unwrap();
        // This engine's own turn: running with its marker.
        store
            .put_live_work(&live, &fresh.instance_id, &json!({"run_id": "r1"}))
            .await
            .unwrap();

        fresh.recover_cut_work().await.unwrap();
        let idled = store.thread(&orphan).await.unwrap().unwrap();
        assert!(!idled.is_running());
        assert_eq!(idled.active_run_id, None);
        assert!(idled.turn_ended_at.is_some());
        assert!(
            store.recoveries_for(&orphan).await.unwrap().is_empty(),
            "no marker, no cut turn to continue"
        );
        let kept = store.thread(&live).await.unwrap().unwrap();
        assert!(kept.is_running());
        assert_eq!(kept.active_run_id.as_deref(), Some("r1"));
        assert_eq!(store.live_work().await.unwrap().len(), 1);
        assert!(store.thread(&mine).await.unwrap().unwrap().is_running());
    }

    #[tokio::test]
    async fn restart_intent_needs_a_fresh_cut_and_a_known_thread() {
        let h = harness().await;
        let store = h.engine.store();
        let a = tid("a");
        h.engine.ensure_thread(&a, &scope(), None).await.unwrap();
        let stale = now_ms() - crate::restart::MAX_INTENT_AGE_MS - 60_000;
        h.engine
            .record_restart_intent(&a, json!({}), stale)
            .await
            .unwrap();
        h.engine
            .record_restart_intent(&tid("gone"), json!({}), now_ms())
            .await
            .unwrap();
        assert!(store.recoveries_for(&a).await.unwrap().is_empty());
        assert!(store.recoveries_for(&tid("gone")).await.unwrap().is_empty());
    }
}
