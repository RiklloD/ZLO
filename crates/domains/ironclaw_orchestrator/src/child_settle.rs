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
//! is marked, never deleted.

use ironclaw_host_api::ids::ThreadId;

use crate::engine::{Engine, Result};
use crate::error::OrchestratorError;
use crate::model::*;
use crate::runtime::*;
use crate::store::{Cols, Store, TaskPatch, opt, s};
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
  paid_at INTEGER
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
    /// A restart continuation will run the child again.
    pub(crate) restart_pending: bool,
}

/// One owed settle (`orch_child_settles`).
struct OwedSettle {
    id: i64,
    run_id: Option<String>,
    outcome: TurnOutcome,
    usage_armed: bool,
    restart_pending: bool,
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
                let outcome = serde_json::from_str(&c.text()?)
                    .map_err(|e| OrchestratorError::Corrupt(format!("owed child settle: {e}")))?;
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

    async fn pay_child_settle(&self, id: i64) -> Result<()> {
        self.exec(
            "UPDATE orch_child_settles SET paid_at = ?2 WHERE id = ?1 AND paid_at IS NULL",
            vec![id.into(), now_ms().into()],
        )
        .await?;
        Ok(())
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
        if !self.store.child_settle_owed(thread).await? {
            match crate::worktree::in_turn_event(self.settle_child_task(end)).await {
                Err(error) if crate::worktree::is_deferred(&error) => {}
                other => return other,
            }
        }
        self.store.owe_child_settle(&end).await?;
        self.drain_child_settles_later(thread);
        Ok(())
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
            let outcome = self.drain_child_settles(&thread).await.map(|_| false);
            self.wake_backoff
                .settle(&thread, WakePath::ChildSettle, outcome);
        }
        Ok(())
    }

    /// Pay `thread`'s owed settles in order. `true` when none is left. One
    /// drain per thread at a time; a child running again keeps the rest
    /// owed (its turn end drains them).
    async fn drain_child_settles(&self, thread: &ThreadId) -> Result<bool> {
        {
            let mut set = self
                .child_settle_drains
                .lock()
                .map_err(crate::engine::lock_poisoned)?;
            if !set.insert(thread.clone()) {
                return Ok(false);
            }
        }
        let _draining = Draining {
            engine: self,
            thread: thread.clone(),
        };
        for owed in self.store.owed_child_settles(thread).await? {
            let Some(record) = self.store.thread(thread).await? else {
                self.store.pay_child_settle(owed.id).await?;
                continue;
            };
            let end = ChildTurnEnd {
                thread: &record,
                run_id: owed.run_id.as_deref(),
                outcome: &owed.outcome,
                usage_armed: owed.usage_armed,
                restart_pending: owed.restart_pending,
            };
            match crate::worktree::in_owed_settle(self.settle_child_task(end)).await {
                Err(error) if crate::worktree::is_deferred(&error) => return Ok(false),
                other => other?,
            }
            self.store.pay_child_settle(owed.id).await?;
        }
        Ok(true)
    }

    /// A child thread's turn ended: settle its task (T3 semantics).
    async fn settle_child_task(&self, end: ChildTurnEnd<'_>) -> Result<()> {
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
        // the child again; the task stays live.
        if restart_pending
            || self.store.hold(&thread.thread_id).await? == Some(HoldReason::Interrupted)
        {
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
