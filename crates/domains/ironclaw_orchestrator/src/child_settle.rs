//! A delegated child's turn ended: settle its task (T3 semantics), from the
//! turn event sink (`Engine::turn_finished`).
//!
//! A start holds `dispatch` across the runtime's `start_turn`, which for
//! IronClaw's loop waits for the observers that call the turn event sink, so
//! nothing here may wait on `dispatch`. The only step that takes it is the
//! settle of a child's own worktree (`reserve_worktree`, from `finalize`):
//! inside the callback it takes the lock only when free
//! (`crate::worktree::in_turn_event`); when a start holds it, nothing has
//! changed yet and the whole settle runs again from a task of its own, which
//! may wait.

use crate::engine::{Engine, Result};
use crate::model::*;
use crate::runtime::*;
use crate::store::TaskPatch;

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

fn non_empty(text: String) -> Option<String> {
    (!text.trim().is_empty()).then_some(text)
}

impl Engine {
    /// [`Self::settle_child_task`] from a turn event callback: a worktree
    /// settle that would wait on `dispatch` is deferred to a task of its own
    /// (it reserved and changed nothing).
    pub(crate) async fn settle_child_task_in_turn_event(
        &self,
        end: ChildTurnEnd<'_>,
    ) -> Result<()> {
        match crate::worktree::in_turn_event(self.settle_child_task(end)).await {
            Err(error) if crate::worktree::is_deferred(&error) => {
                self.settle_child_task_later(end);
                Ok(())
            }
            other => other,
        }
    }

    /// Settle the child's task again from its own task, where the worktree
    /// reservation may wait for the start holding `dispatch`.
    fn settle_child_task_later(&self, end: ChildTurnEnd<'_>) {
        let Some(engine) = self.me.upgrade() else {
            return; // silent-ok: the engine is gone, nothing is left to settle
        };
        let thread = end.thread.clone();
        let run_id = end.run_id.map(str::to_string);
        let outcome = end.outcome.clone();
        let (usage_armed, restart_pending) = (end.usage_armed, end.restart_pending);
        tokio::spawn(async move {
            let end = ChildTurnEnd {
                thread: &thread,
                run_id: run_id.as_deref(),
                outcome: &outcome,
                usage_armed,
                restart_pending,
            };
            if let Err(error) = engine.settle_child_task(end).await {
                tracing::debug!(%error, thread = %thread.thread_id, "deferred child settle failed");
            }
        });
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
                if let Some(u) = usage_patch {
                    self.store
                        .move_task(
                            &task.id,
                            &[],
                            true,
                            task.status,
                            TaskPatch {
                                usage: Some(u),
                                ..TaskPatch::default()
                            },
                        )
                        .await?;
                }
                self.finalize(&task, TaskStatus::Completed, Some(text), None)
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
