//! Runs an automation's script: off the tick, one run at a time, with its
//! end recorded. A script that keeps failing is paused and its thread told.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use ironclaw_host_api::ids::{RunId, ThreadId};
use ironclaw_host_api::script::{
    ScriptBuild, ScriptEnd, ScriptError, ScriptHost, ScriptOutcome, ScriptRequest, ScriptRunner,
};
use serde_json::{Value, json};

use super::host::RunHost;
use super::runs::{RunEnd, RunStatus};
use super::{Claim, MAX_DIAGNOSTICS, refuse_closed_thread};
use crate::engine::{CallContext, Engine, Result};
use crate::error::OrchestratorError;
use crate::model::{Millis, ScheduleId, ThreadRecord, clip, now_ms};
use crate::schedule_kinds::{TURN_COMPLETED, TURN_STOPPED, event_thread, is_event};
use crate::schedules::{COLS, ScheduleRecord, schedule_row};
use crate::store::{Store, s};

/// The longest a run of an automation takes.
const RUN_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// Failures in a row that pause an automation.
const MAX_FAILURES: i64 = 3;
/// How long a slot that came due during its own run waits for the run's end.
const AGAIN_GRACE_MS: Millis = 1_000;
const REPAIR_PROMPT: &str = include_str!("../../prompts/script_repair.md");

/// What starts one run: its `trigger`, and what the program reads beside it.
#[derive(Debug, Clone)]
pub(crate) struct Fire {
    trigger: &'static str,
    /// `webhook` or `event`, with its document.
    with: Option<(&'static str, Value)>,
}

impl Fire {
    /// A clock's slot (`crate::schedule_kinds::clock_trigger`).
    pub(crate) fn clock(trigger: &'static str) -> Self {
        Self {
            trigger,
            with: None,
        }
    }

    pub(crate) fn by_hand() -> Self {
        Self::clock("manual")
    }

    pub(crate) fn webhook(request: Value) -> Self {
        Self {
            trigger: "webhook",
            with: Some(("webhook", request)),
        }
    }

    fn event(event: Value) -> Self {
        Self {
            trigger: "event",
            with: Some(("event", event)),
        }
    }

    /// What the program reads with `zlo.input()`.
    fn input(self, automation: &ScheduleRecord, at: Millis) -> Value {
        let mut input = json!({
            "trigger": self.trigger,
            "at": at,
            "automation": {"id": automation.id.as_str(), "title": automation.title},
            "args": automation.input,
        });
        if let Some((key, document)) = self.with {
            input[key] = document;
        }
        input
    }
}

/// One started run, on its way to its own task.
struct Started {
    automation: ScheduleRecord,
    thread: ThreadRecord,
    run: RunId,
    source: String,
    input: Value,
    runner: Arc<dyn ScriptRunner>,
    claim: Claim,
}

/// The end of a run the program was compiled for.
fn end_of(outcome: ScriptOutcome) -> RunEnd {
    let (status, error) = match outcome.end {
        ScriptEnd::Completed => (RunStatus::Completed, None),
        ScriptEnd::Failed { code, message } => (
            RunStatus::Failed,
            Some(json!({"code": code, "message": message})),
        ),
        ScriptEnd::TimedOut => (
            RunStatus::TimedOut,
            Some(
                json!({"code": "timed_out", "message": "It worked for 10 minutes and was stopped."}),
            ),
        ),
    };
    RunEnd {
        status,
        error,
        output: outcome.output,
        log: outcome.log,
        calls: outcome.calls,
        run_ms: outcome.run_ms,
        woke: false,
    }
}

/// The end of a run that never began.
fn not_run(error: ScriptError) -> RunEnd {
    let message = error.to_string();
    let error = match error {
        ScriptError::Unavailable { .. } => {
            json!({"code": "scripts_unavailable", "message": message})
        }
        ScriptError::Invalid { .. } => json!({"code": "invalid_request", "message": message}),
        ScriptError::DoesNotCompile { diagnostics } => {
            let shown = &diagnostics[..diagnostics.len().min(MAX_DIAGNOSTICS)]; // safety: a slice of structs, bounded by its length
            json!({"code": "does_not_compile", "message": message, "diagnostics": shown})
        }
        ScriptError::Internal { .. } => json!({"code": "script_not_run", "message": message}),
    };
    RunEnd {
        status: RunStatus::Failed,
        error: Some(error),
        output: None,
        log: Vec::new(),
        calls: 0,
        run_ms: 0,
        woke: false,
    }
}

/// A run's error as one text: its code, message and diagnostics.
fn error_text(error: &Value) -> String {
    let mut text = format!(
        "{}: {}",
        error["code"].as_str().unwrap_or("failed"),
        error["message"].as_str().unwrap_or_default()
    );
    for one in error["diagnostics"].as_array().into_iter().flatten() {
        let place = one["line"]
            .as_u64()
            .map_or_else(String::new, |line| format!("line {line}: "));
        text.push_str(&format!(
            "\n- {place}{}",
            one["message"].as_str().unwrap_or_default()
        ));
        if let Some(hint) = one["hint"].as_str() {
            text.push_str(&format!(" ({hint})"));
        }
    }
    text
}

impl Store {
    /// The enabled event automations of `thread`'s owner.
    async fn event_schedules(&self, thread: &ThreadRecord) -> Result<Vec<ScheduleRecord>> {
        let all = self
            .rows(
                &format!(
                    "SELECT {COLS} FROM orch_schedules WHERE tenant_id = ?1 AND user_id = ?2 \
                     AND enabled = 1 AND spec LIKE '%\"event\"%' ORDER BY created_at"
                ),
                vec![
                    s(thread.scope.tenant_id.as_str()),
                    s(thread.scope.user_id.as_str()),
                ],
                schedule_row,
            )
            .await?;
        Ok(all.into_iter().filter(|r| is_event(&r.spec)).collect())
    }
}

impl Engine {
    /// Start one run of a script automation; its row id, or `None` while the
    /// last run still works (this start is let go).
    pub(crate) async fn start_script(
        &self,
        automation: &ScheduleRecord,
        fire: Fire,
    ) -> Result<Option<RunId>> {
        let source = automation
            .script
            .clone()
            .ok_or_else(|| OrchestratorError::invalid("this automation has no script"))?;
        let engine = self
            .me
            .upgrade()
            .filter(|_| !self.shutting_down.load(Ordering::SeqCst))
            .ok_or_else(|| OrchestratorError::request("shutting_down", "ZLO is closing."))?;
        let runner = self.script_runner()?;
        self.refuse_moved(&automation.thread_id).await?;
        let thread = self
            .store
            .thread(&automation.thread_id)
            .await?
            .ok_or_else(|| {
                OrchestratorError::not_found("thread_not_found", "The schedule's thread is gone.")
            })?;
        refuse_closed_thread(&thread)?;
        let Some(claim) = self.scripts.claim(&automation.id) else {
            return Ok(None);
        };
        let run = RunId::new();
        let at = now_ms();
        self.store
            .start_script_run(&run, &automation.id, fire.trigger, at)
            .await?;
        self.store
            .exec(
                "UPDATE orch_schedules SET last_run_at = ?2, run_count = run_count + 1 WHERE id = ?1",
                vec![s(automation.id.as_str()), at.into()],
            )
            .await?;
        let start = claim.start;
        let started = Started {
            input: fire.input(automation, at),
            automation: automation.clone(),
            thread,
            run,
            source,
            runner,
            claim,
        };
        let task = tokio::spawn(engine.run_script(started));
        self.scripts
            .attach(&automation.id, start, task.abort_handle());
        Ok(Some(run))
    }

    async fn run_script(self: Arc<Self>, started: Started) {
        let Started {
            automation,
            thread,
            run,
            source,
            input,
            runner,
            claim,
        } = started;
        let slots = Arc::clone(&self.scripts.slots);
        // Never closed; if it were, nothing could run any more.
        let Ok(_slot) = slots.acquire_owned().await else {
            return;
        };
        if self.shutting_down.load(Ordering::SeqCst) {
            return;
        }
        let mut ctx = CallContext::as_thread(&thread, Some(run.to_string()));
        // Nobody started it by hand: what it asks for runs unattended too.
        ctx.unattended = true;
        let host = Arc::new(RunHost::for_automation(
            Arc::clone(&self),
            ctx,
            automation.clone(),
        ));
        let calls: Arc<dyn ScriptHost> = host.clone();
        let request = ScriptRequest {
            source: source.clone(),
            input,
            timeout: RUN_TIMEOUT,
            build: ScriptBuild::Kept,
        };
        let mut end = match runner.run(request, calls).await {
            Ok(outcome) => end_of(outcome),
            Err(error) => not_run(error),
        };
        let asked = host.asked();
        end.woke = asked.wakes > 0;
        if let Some(reason) = &asked.stopped {
            end.log.push(if reason.is_empty() {
                "Switched off by its script.".to_string()
            } else {
                format!("Switched off by its script: {reason}")
            });
        }
        // Each step stands alone: the row, the schedule's state, its next run.
        if let Err(error) = self
            .store
            .finish_script_run(&run, &automation.id, &end, now_ms())
            .await
        {
            tracing::debug!(%error, schedule = %automation.id, "script run not recorded");
        }
        if let Err(error) = self.settle_script(&automation, &source, &end).await {
            tracing::debug!(%error, schedule = %automation.id, "script automation not settled");
        }
        // A slot it asked for that came due while it still worked was let go.
        let soon = now_ms() + AGAIN_GRACE_MS;
        if let Some(at) = asked.again.filter(|at| *at <= soon)
            && let Err(error) = self.script_again(&automation.id, at.max(soon)).await
        {
            tracing::debug!(%error, schedule = %automation.id, "next script run not stored");
        }
        drop(claim);
    }

    /// Count a failure, or forget the earlier ones; the third in a row pauses
    /// the automation and tells its thread. A script replaced meanwhile
    /// starts clean, whatever became of the old one.
    async fn settle_script(
        &self,
        automation: &ScheduleRecord,
        source: &str,
        end: &RunEnd,
    ) -> Result<()> {
        let id = automation.id.as_str();
        let Some(error) = &end.error else {
            self.store
                .exec(
                    "UPDATE orch_schedules SET script_failures = 0, last_error = NULL \
                     WHERE id = ?1 AND script = ?2 \
                     AND (script_failures != 0 OR last_error IS NOT NULL)",
                    vec![s(id), s(source)],
                )
                .await?;
            return Ok(());
        };
        let said = error_text(error);
        self.store
            .exec(
                "UPDATE orch_schedules SET script_failures = script_failures + 1, last_error = ?3 \
                 WHERE id = ?1 AND script = ?2",
                vec![s(id), s(source), s(clip(&said, 500))],
            )
            .await?;
        let paused = self
            .store
            .exec(
                "UPDATE orch_schedules SET enabled = 0, next_run_at = NULL, updated_at = ?3 \
                 WHERE id = ?1 AND script = ?2 AND enabled = 1 AND script_failures >= ?4",
                vec![s(id), s(source), now_ms().into(), MAX_FAILURES.into()],
            )
            .await?;
        if paused == 0 {
            return Ok(());
        }
        let words = |said: &str| {
            REPAIR_PROMPT
                .replace("{{title}}", &automation.title)
                .replace("{{id}}", id)
                .replace("{{failures}}", &MAX_FAILURES.to_string())
                .replace("{{error}}", said)
        };
        let mut text = words(&clip(&said, 6_000));
        // The error may quote what the program read: it passes the scan any
        // unattended prompt passes, or stays out of the message.
        if let Err(refused) = self.planner()?.check_prompt(&text) {
            tracing::debug!(%refused, schedule = id, "script error kept out of the repair message");
            text = words(
                "(Left out: it held text that must not reach an agent unread. The automation's last run has it.)",
            );
        }
        self.refuse_moved(&automation.thread_id).await?;
        self.store
            .queue_add_scheduled(
                &automation.thread_id,
                &crate::schedules::run_words(&automation.title, &text),
                &[],
            )
            .await?;
        Ok(())
    }

    /// `zlo.again`: run at `at`, unless it runs sooner anyway.
    pub(super) async fn script_again(&self, id: &ScheduleId, at: Millis) -> Result<()> {
        self.store
            .exec(
                "UPDATE orch_schedules SET next_run_at = ?2 WHERE id = ?1 AND enabled = 1 \
                 AND (next_run_at IS NULL OR next_run_at > ?2)",
                vec![s(id.as_str()), at.into()],
            )
            .await?;
        Ok(())
    }

    /// `zlo.stop`: the automation switches itself off.
    pub(super) async fn script_stop(&self, id: &ScheduleId) -> Result<()> {
        self.store
            .exec(
                "UPDATE orch_schedules SET enabled = 0, next_run_at = NULL, updated_at = ?2 \
                 WHERE id = ?1",
                vec![s(id.as_str()), now_ms().into()],
            )
            .await?;
        Ok(())
    }

    /// `zlo.wake`: a turn in the automation's thread, or a fresh one per its
    /// setting. The message carries what the program read, so it passes the
    /// scan every unattended prompt passes.
    pub(super) async fn script_wake(
        &self,
        automation: &ScheduleRecord,
        message: &str,
    ) -> Result<ThreadId> {
        let message = Self::check_schedule_text(&*self.planner()?, message)?;
        let (_, thread) = self.queue_run(automation, &message, now_ms()).await?;
        self.store
            .exec(
                "UPDATE orch_schedules SET last_run_thread_id = ?2 WHERE id = ?1",
                vec![s(automation.id.as_str()), s(thread.as_str())],
            )
            .await?;
        Ok(thread)
    }

    /// A turn of `thread` ended: start the automations that wait for that, in
    /// a task of its own (this is called on the journal observer's path).
    /// Never for a turn nobody started by hand, so an automation that wakes
    /// an agent cannot set itself off.
    pub(crate) fn fire_turn_event(
        &self,
        thread: &ThreadRecord,
        run_id: Option<&str>,
        completed: bool,
        unattended: bool,
    ) {
        if unattended {
            return;
        }
        let Some(engine) = self.me.upgrade() else {
            return;
        };
        let thread = thread.clone();
        let run_id = run_id.map(str::to_string);
        tokio::spawn(async move {
            let kind = if completed {
                TURN_COMPLETED
            } else {
                TURN_STOPPED
            };
            if let Err(error) = engine.fire_events(&thread, run_id.as_deref(), kind).await {
                tracing::debug!(%error, thread = %thread.thread_id, "event automations not started");
            }
        });
    }

    async fn fire_events(
        &self,
        thread: &ThreadRecord,
        run_id: Option<&str>,
        kind: &'static str,
    ) -> Result<()> {
        let waiting: Vec<ScheduleRecord> = self
            .store
            .event_schedules(thread)
            .await?
            .into_iter()
            .filter(|r| r.spec["on"] == kind)
            .filter(|r| event_thread(&r.spec).is_none_or(|t| t == thread.thread_id.as_str()))
            .collect();
        if waiting.is_empty() {
            return Ok(());
        }
        // The same run's completion replayed is not another event.
        if let Some(run) = run_id
            && kind == TURN_COMPLETED
            && self
                .store
                .completed_turn_logs(&thread.thread_id, run)
                .await?
                > 1
        {
            return Ok(());
        }
        let event = json!({
            "kind": kind,
            "thread": thread.thread_id.as_str(),
            "title": thread.title,
        });
        for r in waiting {
            let outcome = if r.script.is_some() {
                self.start_script(&r, Fire::event(event.clone()))
                    .await
                    .map(|_| ())
            } else {
                self.post_schedule(&r, &r.prompt, now_ms())
                    .await
                    .map(|_| ())
            };
            if let Err(error) = outcome {
                tracing::debug!(schedule = %r.id, %error, "event automation could not start");
                self.store
                    .set_schedule_error(&r.id, Some(clip(&error.to_string(), 500)))
                    .await?;
            }
        }
        Ok(())
    }
}
