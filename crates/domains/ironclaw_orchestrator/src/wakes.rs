//! Automatic wakes of idle threads on the engine tick: queue drains,
//! delegated results and context handoffs, each thread on its own (a
//! failing one is backed off, `crate::wake_backoff`).
//!
//! Once a runtime accepted a wake (a turn started, a steer landed), the
//! wake is delivered: a failed bookkeeping write after that is never a
//! reason to send it again. Such writes go to the [`AckLedger`], which the
//! tick retries first and which keeps their items out of every later pass
//! until they are written. The ledger lives in memory: the only way a
//! write fails while the process lives is the store failing, and a crash
//! in that window replays the wake once rather than losing it.

use std::sync::Mutex;

use ironclaw_host_api::ids::ThreadId;

use crate::engine::{CANCEL_GRACE_MS, Engine, Result, lock_poisoned};
use crate::model::*;
use crate::runtime::TurnOrigin;
use crate::steers::Settle;
use crate::wake_backoff::WakePath;

/// A write owed for a wake the runtime already accepted.
#[derive(Debug, Clone)]
pub(crate) enum Ack {
    /// Delivered results: each task with the result it carried, and its child.
    Results(Vec<(TaskId, Option<String>, Option<ThreadId>)>),
    /// A context handoff delivered.
    Transfer(TransferId),
    /// A steer the runtime took: its ledger row and queue row to settle.
    Steered {
        steer: Box<crate::steers::SteerRecord>,
        state: SteerState,
        claim: String,
    },
    /// A queue delivery row to settle under its claim.
    Queue {
        item: QueueItemId,
        claim: String,
        settle: Settle,
    },
    /// Delivered room draft replies.
    RoomDispatches(Vec<i64>),
}

#[derive(Default)]
pub(crate) struct AckLedger {
    /// Owed writes by entry id; an entry stays (and so stays visible to
    /// `holds_*` and `owed_result`) until its write succeeded.
    owed: Mutex<Vec<(u64, Ack)>>,
    next: std::sync::atomic::AtomicU64,
    /// Threads running a turn whose running state could not be saved: busy
    /// until that run ends or its state is saved (keyed by run id).
    reserved: Mutex<std::collections::HashMap<ThreadId, Option<String>>>,
}

impl AckLedger {
    pub(crate) fn push(&self, ack: Ack) {
        let id = self.next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if let Ok(mut owed) = self.owed.lock() {
            owed.push((id, ack));
        }
    }

    /// Whether any write is still owed (the tick keeps its busy pace).
    pub(crate) fn owes_any(&self) -> bool {
        self.owed.lock().is_ok_and(|owed| !owed.is_empty())
    }

    /// Every owed entry, still held while it is retried.
    fn snapshot(&self) -> Vec<(u64, Ack)> {
        self.owed
            .lock()
            .map(|owed| owed.clone())
            .unwrap_or_default() // silent-ok: a poisoned ledger only loses retries
    }

    fn settled(&self, id: u64) {
        if let Ok(mut owed) = self.owed.lock() {
            owed.retain(|(entry, _)| *entry != id);
        }
    }

    fn any(&self, f: impl Fn(&Ack) -> bool) -> bool {
        self.owed
            .lock()
            .is_ok_and(|owed| owed.iter().any(|(_, a)| f(a)))
    }

    pub(crate) fn holds_task(&self, id: &TaskId) -> bool {
        self.any(|a| matches!(a, Ack::Results(tasks) if tasks.iter().any(|(t, _, _)| t == id)))
    }

    /// The result text owed as delivered for task `id`, if any.
    pub(crate) fn owed_result(&self, id: &TaskId) -> Option<Option<String>> {
        let owed = self.owed.lock().ok()?;
        owed.iter().find_map(|(_, a)| match a {
            Ack::Results(tasks) => tasks
                .iter()
                .find(|(t, _, _)| t == id)
                .map(|(_, result, _)| result.clone()),
            _ => None,
        })
    }

    /// `thread` runs `run`, but its running state could not be saved.
    pub(crate) fn reserve_running(&self, thread: &ThreadId, run: Option<String>) {
        if let Ok(mut reserved) = self.reserved.lock() {
            reserved.insert(thread.clone(), run);
        }
    }

    /// `run` ended on `thread`, or its running state was saved: the
    /// reservation goes, unless it is another run's.
    pub(crate) fn release_running(&self, thread: &ThreadId, run: Option<&str>) {
        if let Ok(mut reserved) = self.reserved.lock()
            && reserved
                .get(thread)
                .is_some_and(|held| held.is_none() || run.is_none() || held.as_deref() == run)
        {
            reserved.remove(thread);
        }
    }

    /// A turn runs on `thread` whose running state is not saved.
    pub(crate) fn holds_running(&self, thread: &ThreadId) -> bool {
        self.reserved
            .lock()
            .is_ok_and(|reserved| reserved.contains_key(thread))
    }

    pub(crate) fn holds_transfer(&self, id: &TransferId) -> bool {
        self.any(|a| matches!(a, Ack::Transfer(t) if t == id))
    }

    pub(crate) fn holds_room_dispatch(&self, id: i64) -> bool {
        self.any(|a| matches!(a, Ack::RoomDispatches(ids) if ids.contains(&id)))
    }
}

impl Engine {
    /// Write `ack` now; on failure keep it for the tick to retry.
    pub(crate) async fn settle_ack(&self, ack: Ack) {
        if let Err(error) = self.write_ack(&ack).await {
            tracing::warn!(%error, "delivered wake not acknowledged yet; retrying, never resending");
            self.acks.push(ack);
        }
    }

    /// Tick step: retry every owed acknowledgement.
    pub(crate) async fn retry_acks(&self) -> Result<()> {
        for (id, ack) in self.acks.snapshot() {
            match self.write_ack(&ack).await {
                Ok(()) => self.acks.settled(id),
                Err(error) => tracing::debug!(%error, "acknowledgement still not written"),
            }
        }
        Ok(())
    }

    /// Each write is idempotent: a retry after a partial write is safe.
    async fn write_ack(&self, ack: &Ack) -> Result<()> {
        match ack {
            Ack::Results(tasks) => {
                let now = now_ms();
                for (id, result, child) in tasks {
                    self.store.ack_delivery(id, result.as_deref(), now).await?;
                    if let Some(child) = child {
                        self.store.consume_result_transfers(child).await?;
                    }
                }
            }
            Ack::Transfer(id) => {
                self.store.consume_transfer(id).await?;
            }
            Ack::Steered {
                steer,
                state,
                claim,
            } => {
                // Only a still-`sending` steer moves: a read or unread report
                // that landed meanwhile is kept.
                self.store.settle_steered(steer, *state, claim).await?;
            }
            Ack::Queue {
                item,
                claim,
                settle,
            } => {
                self.store.queue_settle(item, claim, settle).await?;
            }
            Ack::RoomDispatches(ids) => {
                self.store.mark_room_dispatches_delivered(ids).await?;
            }
        }
        Ok(())
    }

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
            Some(child) => {
                self.store
                    .thread(child)
                    .await?
                    .is_some_and(|t| t.is_running())
                    || self.acks.holds_running(child)
            }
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
            // Delivered already, its acknowledgement still being written; or
            // a `mode=wait` call may still take it inline.
            if self.acks.holds_task(&task.id) || self.has_waiter(&task.id) {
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
            self.settle_ack(Ack::Results(
                tasks
                    .iter()
                    .map(|t| (t.id.clone(), t.result.clone(), t.child_thread.clone()))
                    .collect(),
            ))
            .await;
        }
        Ok(delivered)
    }

    pub(crate) async fn deliver_transfers_now(&self) -> Result<()> {
        for x in self.store.pending_transfers_now().await? {
            let Some(target) = &x.target_thread else {
                continue;
            };
            if self.acks.holds_transfer(&x.id) {
                continue;
            }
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
            self.settle_ack(Ack::Transfer(x.id.clone())).await;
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
                "[T3 delegated task {}] \"{}\" — task {}, {} / {}, {}s, child thread {}",
                t.status,
                t.title,
                t.id,
                t.provider.as_deref().unwrap_or("?"),
                t.model.as_deref().unwrap_or("?"),
                secs,
                t.child_thread.as_ref().map_or("-", |c| c.as_str()),
            );
            let body = match (&t.status, &t.error) {
                (TaskStatus::Failed, Some(error)) => {
                    format!("Error: {error}\n\n{}", t.result.clone().unwrap_or_default())
                        .trim()
                        .to_string()
                }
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
