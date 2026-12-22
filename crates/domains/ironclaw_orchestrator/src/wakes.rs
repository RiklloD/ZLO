//! Automatic wakes of idle threads on the engine tick: queue drains,
//! delegated results and context handoffs, each thread on its own (a
//! failing one is backed off, `crate::wake_backoff`).

use ironclaw_host_api::ids::ThreadId;

use crate::engine::{CANCEL_GRACE_MS, Engine, Result, lock_poisoned};
use crate::model::*;
use crate::runtime::TurnOrigin;
use crate::wake_backoff::WakePath;

impl Engine {
    /// Tick step: enforce cancel intent whose terminal event never
    /// arrived, each task on its own.
    pub(crate) async fn process_cancels(&self) -> Result<()> {
        for task in self.store.active_tasks().await? {
            if !task.cancel_requested
                || !self
                    .wake_backoff
                    .ready(&task.parent_thread, WakePath::Cancel)
            {
                continue;
            }
            let outcome = self.finalize_stale_cancel(&task).await.map(|()| false);
            self.wake_backoff
                .settle(&task.parent_thread, WakePath::Cancel, outcome);
        }
        Ok(())
    }

    async fn finalize_stale_cancel(&self, task: &TaskRecord) -> Result<()> {
        let now = now_ms();
        let first = {
            let mut map = self.enforced.lock().map_err(lock_poisoned)?;
            *map.entry(task.id.clone()).or_insert(now)
        };
        let child_running = match &task.child_thread {
            Some(child) => self
                .store
                .thread(child)
                .await?
                .is_some_and(|t| t.is_running()),
            None => false,
        };
        // A remote cancel the other computer may refuse waits for its
        // answer (`Engine::awaits_remote_cancel`), within the grace: one
        // that never comes ends the task here as before.
        let awaited = now - first <= CANCEL_GRACE_MS && self.awaits_remote_cancel(task).await?;
        if awaited {
            return Ok(());
        }
        if !child_running || now - first > CANCEL_GRACE_MS {
            let reason = task.error.clone().unwrap_or_else(|| "cancelled".into());
            self.finalize(task, TaskStatus::Cancelled, None, Some(reason))
                .await?;
        }
        Ok(())
    }

    pub(crate) async fn drain_queues(&self) -> Result<()> {
        for thread_id in self.store.queued_threads().await? {
            if !self.wake_backoff.ready(&thread_id, WakePath::Queue) {
                continue;
            }
            let outcome = self.drain_thread(&thread_id).await;
            self.wake_backoff
                .settle(&thread_id, WakePath::Queue, outcome);
        }
        Ok(())
    }

    pub(crate) async fn deliver_results(&self) -> Result<()> {
        let mut by_parent: Vec<(ThreadId, Vec<TaskRecord>)> = Vec::new();
        for task in self.store.pending_deliveries().await? {
            // A `mode=wait` call may still take it inline.
            if self.has_waiter(&task.id) {
                continue;
            }
            match by_parent.iter_mut().find(|(p, _)| *p == task.parent_thread) {
                Some((_, list)) => list.push(task),
                None => by_parent.push((task.parent_thread.clone(), vec![task])),
            }
        }
        for (parent, tasks) in by_parent {
            if !self.wake_backoff.ready(&parent, WakePath::Results) {
                continue;
            }
            let outcome = self.deliver_results_to(&parent, &tasks).await;
            self.wake_backoff
                .settle(&parent, WakePath::Results, outcome);
        }
        Ok(())
    }

    /// One parent's finished results as a steer or a turn; `true`: delivered.
    async fn deliver_results_to(&self, parent: &ThreadId, tasks: &[TaskRecord]) -> Result<bool> {
        // Stop holds wakes.
        if self.store.hold(parent).await?.is_some() {
            return Ok(false);
        }
        let text = result_turn_text(tasks);
        // A busy parent whose runtime steers without cancelling tools
        // reads the results mid-turn; otherwise they wait for its end,
        // behind the user's queued messages.
        let delivered = self.steer_automatic(parent, &text, false).await?
            || (self.store.queue(parent, false).await?.is_empty()
                && self
                    .deliver(parent, text, TurnOrigin::ResultDelivery, true)
                    .await?);
        if delivered {
            let now = now_ms();
            for t in tasks {
                if let Err(error) = self
                    .store
                    .ack_delivery(&t.id, t.result.as_deref(), now)
                    .await
                {
                    tracing::warn!(%error, task = %t.id, "delivered result acknowledgement failed");
                }
                if let Some(child) = &t.child_thread
                    && let Err(error) = self.store.consume_result_transfers(child).await
                {
                    tracing::warn!(%error, child = %child, "consume result transfers failed");
                }
            }
        }
        Ok(delivered)
    }

    pub(crate) async fn deliver_transfers_now(&self) -> Result<()> {
        for x in self.store.pending_transfers_now().await? {
            let Some(target) = &x.target_thread else {
                continue;
            };
            if !self.wake_backoff.ready(target, WakePath::Transfers) {
                continue;
            }
            let outcome = self.deliver_transfer(target, &x).await;
            self.wake_backoff
                .settle(target, WakePath::Transfers, outcome);
        }
        Ok(())
    }

    async fn deliver_transfer(&self, target: &ThreadId, x: &TransferRecord) -> Result<bool> {
        let text = format!(
            "{}\n\nAcknowledge this context in one or two sentences; do not start new work.",
            x.handoff.clone().unwrap_or_default()
        );
        if self.steer_automatic(target, &text, x.unattended).await?
            || self
                .deliver_with_files(
                    target,
                    text,
                    TurnOrigin::ContextHandoff,
                    true,
                    Vec::new(),
                    x.unattended,
                )
                .await?
        {
            if let Err(error) = self.store.consume_transfer(&x.id).await {
                tracing::warn!(%error, transfer = %x.id, "delivered transfer acknowledgement failed");
            }
            return Ok(true);
        }
        Ok(false)
    }
}

/// The parent's wake-up turn carrying finished delegated results.
pub(crate) fn result_turn_text(tasks: &[TaskRecord]) -> String {
    let parts: Vec<String> = tasks
        .iter()
        .map(|t| {
            let secs = (t.finished_at.unwrap_or_else(now_ms)
                - t.started_at.unwrap_or(t.created_at))
                / 1000;
            let head = format!(
                "[T3 delegated task {}] \"{}\" — task {}, {}{}s, child thread {}",
                t.status,
                t.title,
                t.id,
                // Another computer does not say what ran it.
                match (&t.provider, &t.model) {
                    (Some(provider), Some(model)) => format!("{provider} / {model}, "),
                    (Some(one), None) | (None, Some(one)) => format!("{one}, "),
                    (None, None) => String::new(),
                },
                secs,
                t.child_thread.as_ref().map_or("-", |c| c.as_str()),
            );
            let body = match (&t.status, &t.error) {
                (TaskStatus::Failed, Some(error)) => {
                    format!("Error: {error}\n\n{}", t.result.clone().unwrap_or_default())
                        .trim()
                        .to_string()
                }
                // A stopped child: why, then what it had done.
                (TaskStatus::Cancelled, Some(reason)) if t.result.is_some() => format!(
                    "Cancelled: {reason}\n\n{}",
                    t.result.clone().unwrap_or_default()
                ),
                _ => t
                    .result
                    .clone()
                    .or_else(|| t.error.clone())
                    .unwrap_or_else(|| "(no output)".into()),
            };
            format!("{head}\n\n{}", clip(&body, 30_000))
        })
        .collect();
    format!(
        "Delegated work finished. Use these results to continue.\n\n{}",
        parts.join("\n\n---\n\n")
    )
}
