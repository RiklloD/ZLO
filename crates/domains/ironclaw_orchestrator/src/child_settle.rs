//! A delegated child's turn ended: settle its task (T3 semantics), from the
//! turn event sink (`Engine::turn_finished`).
//!
//! A start holds `dispatch` across the runtime's `start_turn`, which for
//! IronClaw's loop waits for the observers that call the turn event sink, so
//! nothing here may wait on `dispatch`. The only step that takes it is the
//! settle of a child's own worktree (`reserve_worktree`, from `finalize`):
//! inside the callback it takes the lock only when free
//! (`crate::worktree::in_turn_event`). `finalize` settles the worktree before
//! its one terminal write, which also carries the turn's usage, so a settle
//! that would have waited has written nothing. It is then owed durably
//! (`orch_child_settles`, with the turn's outcome) and paid from a task of
//! its own, which may wait, or by the tick (also after a restart: the row
//! outlives the process).
//!
//! Owed settles of one child are paid in turn order: while one is owed, a
//! later turn end of that child is owed behind it, and a child running
//! again keeps them owed until that turn ends (`in_owed_settle` defers the
//! worktree step instead of settling around the running turn). A paid row
//! is marked, never deleted; a row that cannot be read is marked paid with
//! a `note` and fails its task, so it never wedges the child.
//!
//! A store error at the turn end never loses the settle while the process
//! lives: an owed check that fails defers the settle (owed behind the
//! earlier ones, so order holds), and a settle that fails or an owe that
//! fails is retried from memory, in order (owed behind earlier owed rows
//! when the check reads), with back-off. Only the last retry, when the
//! owed check still cannot be read, settles directly; that one may settle
//! ahead of an earlier owed turn (order best effort). A quit before the
//! retries finish loses a settle that was never owed (the task stays live
//! until the child's next turn end settles it).

use ironclaw_host_api::ids::ThreadId;

use crate::engine::{Engine, Result};
use crate::error::OrchestratorError;
use crate::model::*;
use crate::runtime::*;
use crate::store::{Cols, Store, TaskPatch, json_opt, opt, s};
use crate::wake_backoff::WakePath;

pub(crate) const CHILD_SETTLES_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS orch_child_settles (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  thread_id TEXT NOT NULL,
  run_id TEXT,
  outcome TEXT NOT NULL,
  usage_armed INTEGER NOT NULL,
  restart_pending INTEGER NOT NULL,
  owed_at INTEGER NOT NULL,
  paid_at INTEGER,
  note TEXT
);
CREATE INDEX IF NOT EXISTS orch_child_settles_owed
  ON orch_child_settles (thread_id) WHERE paid_at IS NULL;
"#;

/// How a child's turn ended, as `Engine::turn_finished` recorded it.
#[derive(Clone, Copy)]
pub(crate) struct ChildTurnEnd<'a> {
    pub(crate) thread: &'a ThreadRecord,
    pub(crate) run_id: Option<&'a str>,
    pub(crate) outcome: &'a TurnOutcome,
    /// A usage-limit resume was armed for the thread.
    pub(crate) usage_armed: bool,
    /// The child runs again: a restart continuation, or the person's
    /// Continue after a quit (its `Interrupted` hold at this turn's end).
    /// Decided at the turn end, never from the hold found when an owed
    /// settle is paid later.
    pub(crate) restart_pending: bool,
}

/// [`ChildTurnEnd`], owned, for a retry from memory.
struct OwnedTurnEnd {
    thread: ThreadRecord,
    run_id: Option<String>,
    outcome: TurnOutcome,
    usage_armed: bool,
    restart_pending: bool,
}

impl OwnedTurnEnd {
    fn of(end: &ChildTurnEnd<'_>) -> Self {
        Self {
            thread: end.thread.clone(),
            run_id: end.run_id.map(str::to_string),
            outcome: end.outcome.clone(),
            usage_armed: end.usage_armed,
            restart_pending: end.restart_pending,
        }
    }

    fn end(&self) -> ChildTurnEnd<'_> {
        ChildTurnEnd {
            thread: &self.thread,
            run_id: self.run_id.as_deref(),
            outcome: &self.outcome,
            usage_armed: self.usage_armed,
            restart_pending: self.restart_pending,
        }
    }
}

/// One owed settle (`orch_child_settles`). `outcome` is `Err` when the
/// recorded outcome cannot be read.
struct OwedSettle {
    id: i64,
    run_id: Option<String>,
    outcome: std::result::Result<TurnOutcome, String>,
    usage_armed: bool,
    restart_pending: bool,
}

/// How many passes one drain makes over a child's owed settles (rows owed
/// while it runs are paid by a later pass).
const DRAIN_PASSES: usize = 8;

/// How often a settle that could not be written is retried from memory
/// (back-off 200 ms, doubling).
const MEMORY_RETRIES: u32 = 5;

/// How one drain of a child's owed settles ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Drained {
    /// Nothing is owed any more.
    Clear,
    /// Another drain of this child is running; it pays them.
    Busy,
    /// The child runs again: the rest stay owed until that turn ends.
    ChildRunning,
    /// Rows kept being owed while it ran (`DRAIN_PASSES`); the next pass
    /// pays them.
    Capped,
}

impl Drained {
    /// For the tick's back-off: only `Clear` is a delivery. Every other
    /// outcome is a deferral, not a failure, so it never grows the
    /// back-off (only an error does).
    fn delivered(self) -> bool {
        self == Drained::Clear
    }
}

fn non_empty(text: String) -> Option<String> {
    (!text.trim().is_empty()).then_some(text)
}

impl Store {
    /// Owe the settle of `end` (its worktree step could not run yet).
    async fn owe_child_settle(&self, end: &ChildTurnEnd<'_>) -> Result<()> {
        let outcome = serde_json::to_string(end.outcome)
            .map_err(|e| OrchestratorError::Store(format!("owed child settle: {e}")))?;
        self.exec(
            "INSERT INTO orch_child_settles (thread_id, run_id, outcome, usage_armed, \
             restart_pending, owed_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            vec![
                s(end.thread.thread_id.as_str()),
                opt(end.run_id.map(str::to_string)),
                s(outcome),
                i64::from(end.usage_armed).into(),
                i64::from(end.restart_pending).into(),
                now_ms().into(),
            ],
        )
        .await?;
        Ok(())
    }

    /// Whether a settle of `thread` is owed.
    pub(crate) async fn child_settle_owed(&self, thread: &ThreadId) -> Result<bool> {
        Ok(self
            .row(
                "SELECT 1 FROM orch_child_settles WHERE thread_id = ?1 AND paid_at IS NULL LIMIT 1",
                vec![s(thread.as_str())],
                |r| Cols::new(r).int(),
            )
            .await?
            .is_some())
    }

    /// Threads with an owed settle.
    async fn owed_child_settle_threads(&self) -> Result<Vec<ThreadId>> {
        self.rows(
            "SELECT DISTINCT thread_id FROM orch_child_settles WHERE paid_at IS NULL",
            vec![],
            |r| Cols::new(r).thread(),
        )
        .await
    }

    /// `thread`'s owed settles, oldest first.
    async fn owed_child_settles(&self, thread: &ThreadId) -> Result<Vec<OwedSettle>> {
        self.rows(
            "SELECT id, run_id, outcome, usage_armed, restart_pending FROM orch_child_settles \
             WHERE thread_id = ?1 AND paid_at IS NULL ORDER BY id",
            vec![s(thread.as_str())],
            |r| {
                let mut c = Cols::new(r);
                let id = c.int()?;
                let run_id = c.otext()?;
                // Decoded per row: one unreadable row never hides the rest.
                let outcome = serde_json::from_str(&c.text()?).map_err(|e| e.to_string());
                Ok(OwedSettle {
                    id,
                    run_id,
                    outcome,
                    usage_armed: c.int()? != 0,
                    restart_pending: c.int()? != 0,
                })
            },
        )
        .await
    }

    /// Add a turn's usage to a task that already ended (an owed settle paid
    /// after the task's terminal write, which did not carry this turn).
    async fn add_ended_task_usage(&self, task: &TaskRecord, usage: &TurnUsage) -> Result<()> {
        let mut total = task.usage.unwrap_or_default();
        total.add(usage);
        self.exec(
            "UPDATE orch_tasks SET usage = ?2 WHERE id = ?1",
            vec![s(task.id.as_str()), json_opt(Some(&total))?],
        )
        .await?;
        Ok(())
    }

    async fn pay_child_settle(&self, id: i64, note: Option<String>) -> Result<()> {
        self.exec(
            "UPDATE orch_child_settles SET paid_at = ?2, note = ?3 WHERE id = ?1 AND paid_at IS NULL",
            vec![id.into(), now_ms().into(), opt(note)],
        )
        .await?;
        Ok(())
    }

    /// Add `note` to a table an earlier build of this branch created.
    pub(crate) async fn upgrade_child_settles_schema(&self) -> Result<()> {
        self.add_column_once("orch_child_settles", "note", "TEXT")
            .await
    }
}

/// Forget an in-flight drain of one thread when it ends.
struct Draining<'a> {
    engine: &'a Engine,
    thread: ThreadId,
}

impl Drop for Draining<'_> {
    fn drop(&mut self) {
        if let Ok(mut set) = self.engine.child_settle_drains.lock() {
            set.remove(&self.thread);
        }
    }
}

impl Engine {
    /// [`Self::settle_child_task`] from a turn event callback. A worktree
    /// settle that would wait on `dispatch` is owed (it wrote nothing) and
    /// paid later; so is every end of a child that already owes one, so its
    /// turns settle in order.
    pub(crate) async fn settle_child_task_in_turn_event(
        &self,
        end: ChildTurnEnd<'_>,
    ) -> Result<()> {
        let thread = &end.thread.thread_id;
        // An owed check that fails defers the settle: an earlier turn may
        // be owed, and settling directly would pay this one ahead of it.
        let owed = self
            .store
            .child_settle_owed(thread)
            .await
            .unwrap_or_else(|error| {
                tracing::debug!(%error, %thread, "owed child settle check failed; deferred");
                true
            });
        if !owed {
            match crate::worktree::in_turn_event(self.settle_child_task(end, false)).await {
                Ok(()) => return Ok(()),
                Err(error) if crate::worktree::is_deferred(&error) => {}
                Err(error) => {
                    // Nothing terminal was written (the terminal write is
                    // the last step and conditional): retried from memory.
                    self.settle_child_task_later(OwnedTurnEnd::of(&end));
                    return Err(error);
                }
            }
        }
        if let Err(error) = self.store.owe_child_settle(&end).await {
            // Not owed durably: retried from memory (lost if the process
            // quits first).
            self.settle_child_task_later(OwnedTurnEnd::of(&end));
            return Err(error);
        }
        self.drain_child_settles_later(thread);
        Ok(())
    }

    /// A settle that could not be written (it failed, or could not be
    /// owed), from a task of its own (where the worktree reservation may
    /// wait). Retried with back-off while the task may be live: a store
    /// error reading the task is a reason to retry, not proof it ended.
    /// Each attempt keeps turn order ([`Self::settle_in_order`]); a settle
    /// that ran never runs twice.
    fn settle_child_task_later(&self, end: OwnedTurnEnd) {
        let Some(engine) = self.me.upgrade() else {
            return; // silent-ok: the engine is gone; nothing can settle the task now
        };
        tokio::spawn(async move {
            let thread = end.thread.thread_id.clone();
            for attempt in 1..=MEMORY_RETRIES {
                let last = attempt == MEMORY_RETRIES;
                match engine.settle_in_order(end.end(), last).await {
                    Ok(()) => return,
                    Err(error) => {
                        tracing::debug!(%error, %thread, attempt, "child settle retry failed");
                    }
                }
                match engine.store.task_for_child(&thread).await {
                    Ok(Some(task)) if !task.status.is_terminal() => {}
                    Ok(_) => return,
                    Err(error) => {
                        tracing::debug!(%error, %thread, "child task unreadable; settle retried");
                    }
                }
                if !last {
                    let backoff = 200 * 2_u64.pow(attempt - 1);
                    tokio::time::sleep(std::time::Duration::from_millis(backoff)).await;
                }
            }
            tracing::warn!(%thread, "child settle not written after retries; the task stays live until the child's next turn ends");
        });
    }

    /// One retry of a settle from memory, in turn order: owed behind an
    /// earlier owed settle when there is one, else settled directly. When
    /// the owed check cannot be read it fails (retried), except on the
    /// `last` attempt, which settles directly rather than lose the settle
    /// (it may then land ahead of an earlier owed turn).
    async fn settle_in_order(&self, end: ChildTurnEnd<'_>, last: bool) -> Result<()> {
        let thread = &end.thread.thread_id;
        match self.store.child_settle_owed(thread).await {
            Ok(false) => self.settle_child_task(end, false).await,
            Ok(true) => {
                self.store.owe_child_settle(&end).await?;
                self.drain_child_settles_later(thread);
                Ok(())
            }
            Err(error) if last => {
                tracing::warn!(%error, %thread, "owed child settle check failed on the last retry; settling directly (order best effort)");
                self.settle_child_task(end, false).await
            }
            Err(error) => Err(error),
        }
    }

    /// Pay `thread`'s owed settles from a task of its own, where the
    /// worktree reservation may wait for the start holding `dispatch`. A
    /// failure stays owed; the tick retries it.
    fn drain_child_settles_later(&self, thread: &ThreadId) {
        let Some(engine) = self.me.upgrade() else {
            return; // silent-ok: the settle is owed in the database; the next engine pays it
        };
        let thread = thread.clone();
        tokio::spawn(async move {
            if let Err(error) = engine.drain_child_settles(&thread).await {
                tracing::debug!(%error, %thread, "owed child settle not paid; the tick retries");
            }
        });
    }

    /// Tick step: pay every owed child settle (also those a previous
    /// process left).
    pub(crate) async fn pay_owed_child_settles(&self) -> Result<()> {
        for thread in self.store.owed_child_settle_threads().await? {
            if !self.wake_backoff.ready(&thread, WakePath::ChildSettle) {
                continue;
            }
            let outcome = self.drain_child_settles(&thread).await;
            self.wake_backoff.settle(
                &thread,
                WakePath::ChildSettle,
                outcome.map(Drained::delivered),
            );
        }
        Ok(())
    }

    /// Pay `thread`'s owed settles in order. One drain per thread at a
    /// time; a child running again keeps the rest owed (its turn end
    /// drains them).
    pub(crate) async fn drain_child_settles(&self, thread: &ThreadId) -> Result<Drained> {
        {
            let mut set = self
                .child_settle_drains
                .lock()
                .map_err(crate::engine::lock_poisoned)?;
            if !set.insert(thread.clone()) {
                return Ok(Drained::Busy);
            }
        }
        let _draining = Draining {
            engine: self,
            thread: thread.clone(),
        };
        for _ in 0..DRAIN_PASSES {
            let owed = self.store.owed_child_settles(thread).await?;
            if owed.is_empty() {
                return Ok(Drained::Clear);
            }
            for owed in owed {
                if !self.pay_owed(thread, owed).await? {
                    return Ok(Drained::ChildRunning);
                }
            }
        }
        Ok(Drained::Capped)
    }

    /// Pay one owed settle. `false` when it stays owed (the child runs).
    async fn pay_owed(&self, thread: &ThreadId, owed: OwedSettle) -> Result<bool> {
        let Some(record) = self.store.thread(thread).await? else {
            self.store.pay_child_settle(owed.id, None).await?;
            return Ok(true);
        };
        let outcome = match owed.outcome {
            Ok(outcome) => outcome,
            Err(reason) => {
                let failed = crate::worktree::in_owed_settle(self.fail_unreadable_settle(&record));
                match failed.await {
                    Err(error) if crate::worktree::is_deferred(&error) => return Ok(false),
                    other => other?,
                }
                let note = format!("settle record unreadable: {reason}");
                self.store.pay_child_settle(owed.id, Some(note)).await?;
                return Ok(true);
            }
        };
        let end = ChildTurnEnd {
            thread: &record,
            run_id: owed.run_id.as_deref(),
            outcome: &outcome,
            usage_armed: owed.usage_armed,
            restart_pending: owed.restart_pending,
        };
        match crate::worktree::in_owed_settle(self.settle_child_task(end, true)).await {
            Err(error) if crate::worktree::is_deferred(&error) => return Ok(false),
            other => other?,
        }
        self.store.pay_child_settle(owed.id, None).await?;
        Ok(true)
    }

    /// An owed settle whose outcome cannot be read: the child's live task
    /// fails (the conditional terminal write; a task already finished is
    /// left as it is).
    async fn fail_unreadable_settle(&self, thread: &ThreadRecord) -> Result<()> {
        if let Some(task) = self.store.task_for_child(&thread.thread_id).await?
            && !task.status.is_terminal()
        {
            self.finalize(
                &task,
                TaskStatus::Failed,
                None,
                Some("settle record unreadable".into()),
            )
            .await?;
        }
        Ok(())
    }

    /// A child thread's turn ended: settle its task (T3 semantics).
    /// `paying_owed`: this is an owed settle paid later. Its turn's usage
    /// was never written (an owed settle wrote nothing), so when the task
    /// ended meanwhile (a cancel enforced, an earlier settle) that usage is
    /// still added to it. A direct settle of a task already ended adds
    /// none: that turn ran after the task's end (a late reply's turn),
    /// which a task's usage never counted.
    async fn settle_child_task(&self, end: ChildTurnEnd<'_>, paying_owed: bool) -> Result<()> {
        let ChildTurnEnd {
            thread,
            run_id,
            outcome,
            usage_armed,
            restart_pending,
        } = end;
        let Some(task) = self.store.task_for_child(&thread.thread_id).await? else {
            return Ok(());
        };
        if task.status.is_terminal() {
            if paying_owed && let Some(usage) = &outcome.usage {
                self.store.add_ended_task_usage(&task, usage).await?;
            }
            if outcome.status == TurnEndStatus::Completed {
                self.redeliver_late_reply(&task, thread, run_id, outcome)
                    .await?;
            }
            return Ok(());
        }
        let mut usage = task.usage.unwrap_or_default();
        if let Some(u) = &outcome.usage {
            usage.add(u);
        }
        let usage_patch = outcome.usage.map(|_| usage);
        if task.cancel_requested {
            let text = self.final_text(thread, outcome).await;
            self.finalize(
                &task,
                TaskStatus::Cancelled,
                non_empty(text),
                task.error.clone(),
            )
            .await?;
            return Ok(());
        }
        if usage_armed {
            let moved = self
                .store
                .move_task(
                    &task.id,
                    &[],
                    true,
                    TaskStatus::Waiting,
                    TaskPatch {
                        error: Some(outcome.error.clone()),
                        limit_reset_at: Some(outcome.usage_limit_resets_at),
                        usage: usage_patch,
                        ..TaskPatch::default()
                    },
                )
                .await?;
            if moved {
                return Ok(());
            }
        }
        // Restart continuation, or the user's Continue after a quit, will run
        // the child again; the task stays live. Decided at the turn end
        // (`ChildTurnEnd::restart_pending`).
        if restart_pending {
            return Ok(());
        }
        match outcome.status {
            TurnEndStatus::Completed => {
                let text = self.final_text(thread, outcome).await;
                // A finished turn with live nested work is not a finished task.
                if !self
                    .store
                    .tasks_for_parent(&thread.thread_id, true)
                    .await?
                    .is_empty()
                {
                    self.store
                        .move_task(
                            &task.id,
                            &[],
                            true,
                            TaskStatus::WaitingChildren,
                            TaskPatch {
                                result: Some(Some(clip(&text, 60_000))),
                                usage: usage_patch,
                                ..TaskPatch::default()
                            },
                        )
                        .await?;
                    return Ok(());
                }
                // The usage rides the terminal write: a worktree settle
                // deferred before it has written nothing.
                self.finalize_with_usage(
                    &task,
                    TaskStatus::Completed,
                    Some(text),
                    None,
                    usage_patch,
                )
                .await?;
            }
            TurnEndStatus::Cancelled | TurnEndStatus::Interrupted => {
                let text = self.final_text(thread, outcome).await;
                self.finalize(
                    &task,
                    TaskStatus::Interrupted,
                    non_empty(text),
                    outcome.error.clone(),
                )
                .await?;
            }
            TurnEndStatus::Failed => {
                let error = outcome
                    .error
                    .clone()
                    .unwrap_or_else(|| "the child turn failed".into());
                self.finalize(
                    &task,
                    TaskStatus::Failed,
                    outcome.final_text.clone(),
                    Some(error),
                )
                .await?;
            }
        }
        Ok(())
    }
}
