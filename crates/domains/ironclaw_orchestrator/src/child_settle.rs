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
//! A settle is paid exactly once. Every turn end has a settle key
//! ([`settle_key_of`] its turn log row, kept on its owed row), and every task write a
//! settle makes (the terminal write, a wait, a late reply, an owed turn's
//! usage) records it (`orch_tasks.settle_key`): a settle retried or re-paid
//! after its write landed (an error after it, or a paid mark that failed)
//! finds its key and does nothing, so no usage is counted twice and no late
//! reply is sent twice. The terminal write and its result's transfer are
//! one transaction (`Engine::finalize_with_usage`).
//!
//! A store error at the turn end never loses the settle while the process
//! lives: an owed check that fails defers the settle (owed behind the
//! earlier ones, so order holds), and a settle that fails or an owe that
//! fails is retried from memory ([`SettleRetries`]), with back-off. While a
//! child has a settle retried from memory, its later turn ends queue behind
//! it there (one worker per child, in turn order), so none settles ahead of
//! it. A retry is owed behind earlier owed rows when the check reads; only
//! the last retry, when the owed check still cannot be read, settles
//! directly (it may land ahead of an earlier owed turn: order best effort).
//! Retries that give up make a last attempt to owe the settle durably;
//! failing that, the child's queue stops there (its later turn ends are
//! dropped, never settled directly ahead of the lost one). A
//! settle lost anyway (a quit before the retries finish, a store down
//! throughout) is found by the tick ([`Engine::sweep_lost_child_settles`]):
//! a live task whose child has been idle past a grace, its last turn ended
//! and nothing owed, retried or in flight ([`TurnEndsInFlight`]: a
//! replayed old turn end still being settled), is settled from that turn's
//! log row, under the same key a live settle of it uses.

use std::collections::{HashMap, VecDeque};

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
  note TEXT,
  settle_key TEXT
);
CREATE INDEX IF NOT EXISTS orch_child_settles_owed
  ON orch_child_settles (thread_id) WHERE paid_at IS NULL;
"#;

/// How a child's turn ended, as `Engine::turn_finished` recorded it.
#[derive(Clone, Copy)]
pub(crate) struct ChildTurnEnd<'a> {
    /// This turn end's settle key ([`settle_key_of`]).
    pub(crate) key: &'a str,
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
#[derive(Clone)]
struct OwnedTurnEnd {
    key: String,
    thread: ThreadRecord,
    run_id: Option<String>,
    outcome: TurnOutcome,
    usage_armed: bool,
    restart_pending: bool,
}

impl OwnedTurnEnd {
    fn of(end: &ChildTurnEnd<'_>) -> Self {
        Self {
            key: end.key.to_string(),
            thread: end.thread.clone(),
            run_id: end.run_id.map(str::to_string),
            outcome: end.outcome.clone(),
            usage_armed: end.usage_armed,
            restart_pending: end.restart_pending,
        }
    }

    fn end(&self) -> ChildTurnEnd<'_> {
        ChildTurnEnd {
            key: &self.key,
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
    /// The turn end's settle key; a row from before keys reads as
    /// `owed_<id>`.
    key: String,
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

/// How long a child stays idle, its task live and nothing owed, before
/// the tick takes its settle for lost (retries take a few seconds).
const SWEEP_GRACE_MS: Millis = 60_000;

/// How many lost settles one tick settles.
const SWEEP_BATCH: i64 = 8;

/// The settle key of the child turn end logged as `log`: the live settle
/// and the tick's sweep of the same turn share it.
pub(crate) fn settle_key_of(log: &TurnLogId) -> String {
    format!("settle_{}", log.as_str())
}

/// Settles retried from memory, per child, oldest first. The front of a
/// child's queue is being retried by that child's one worker; the rest wait
/// behind it, so a child's turn ends settle in order.
#[derive(Default)]
pub(crate) struct SettleRetries {
    queues: std::sync::Mutex<HashMap<ThreadId, VecDeque<OwnedTurnEnd>>>,
}

impl SettleRetries {
    fn queues(&self) -> std::sync::MutexGuard<'_, HashMap<ThreadId, VecDeque<OwnedTurnEnd>>> {
        // A poisoned map only follows a panic elsewhere; its queues are intact.
        self.queues
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Whether `thread` has a settle retried from memory.
    pub(crate) fn pending(&self, thread: &ThreadId) -> bool {
        self.queues().contains_key(thread)
    }

    /// Queue `end`; `true` when its child had none (start a worker).
    fn push(&self, end: OwnedTurnEnd) -> bool {
        let mut queues = self.queues();
        let queue = queues.entry(end.thread.thread_id.clone()).or_default();
        queue.push_back(end);
        queue.len() == 1
    }

    fn front(&self, thread: &ThreadId) -> Option<OwnedTurnEnd> {
        self.queues().get(thread).and_then(|q| q.front().cloned())
    }

    /// The front was lost: drop the child's queue (its worker ends), so no
    /// later turn end settles directly ahead of it. How many waited behind.
    fn stop(&self, thread: &ThreadId) -> usize {
        self.queues()
            .remove(thread)
            .map_or(0, |queue| queue.len().saturating_sub(1))
    }

    /// The front is done; `false` when the child's queue is now empty (its
    /// worker ends).
    fn pop(&self, thread: &ThreadId) -> bool {
        let mut queues = self.queues();
        let Some(queue) = queues.get_mut(thread) else {
            return false;
        };
        queue.pop_front();
        if queue.is_empty() {
            queues.remove(thread);
            return false;
        }
        true
    }
}

/// Children whose turn end is being recorded and settled right now
/// (`Engine::turn_finished`, from its turn log row until its settle lands
/// or is handed to an owed row or a retry). The tick's sweep skips them: a
/// replayed old turn end looks idle past the grace while it is still being
/// settled.
#[derive(Default)]
pub(crate) struct TurnEndsInFlight {
    children: std::sync::Mutex<HashMap<ThreadId, usize>>,
    /// Tests: a turn end stops here (reached, release) after its end is
    /// recorded, before its settle.
    #[cfg(test)]
    pub(crate) pause: std::sync::Mutex<
        Option<(
            std::sync::Arc<tokio::sync::Notify>,
            std::sync::Arc<tokio::sync::Notify>,
        )>,
    >,
}

impl TurnEndsInFlight {
    fn children(&self) -> std::sync::MutexGuard<'_, HashMap<ThreadId, usize>> {
        // A poisoned map only follows a panic elsewhere; its counts are intact.
        self.children
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Mark `thread`'s turn end in flight until the guard drops.
    pub(crate) fn enter(&self, thread: &ThreadId) -> InFlightTurnEnd<'_> {
        *self.children().entry(thread.clone()).or_default() += 1;
        InFlightTurnEnd {
            set: self,
            thread: thread.clone(),
        }
    }

    fn contains(&self, thread: &ThreadId) -> bool {
        self.children().contains_key(thread)
    }

    /// Tests: stop at the pause point when one is set.
    pub(crate) async fn paused_for_test(&self) {
        #[cfg(test)]
        {
            let pause = self
                .pause
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
            if let Some((reached, release)) = pause {
                reached.notify_one();
                release.notified().await;
            }
        }
    }
}

/// A turn end in flight ([`TurnEndsInFlight::enter`]).
pub(crate) struct InFlightTurnEnd<'a> {
    set: &'a TurnEndsInFlight,
    thread: ThreadId,
}

impl Drop for InFlightTurnEnd<'_> {
    fn drop(&mut self) {
        let mut children = self.set.children();
        if let Some(count) = children.get_mut(&self.thread) {
            *count -= 1;
            if *count == 0 {
                children.remove(&self.thread);
            }
        }
    }
}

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
             restart_pending, owed_at, settle_key) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            vec![
                s(end.thread.thread_id.as_str()),
                opt(end.run_id.map(str::to_string)),
                s(outcome),
                i64::from(end.usage_armed).into(),
                i64::from(end.restart_pending).into(),
                now_ms().into(),
                s(end.key),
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
            "SELECT id, run_id, outcome, usage_armed, restart_pending, settle_key \
             FROM orch_child_settles WHERE thread_id = ?1 AND paid_at IS NULL ORDER BY id",
            vec![s(thread.as_str())],
            |r| {
                let mut c = Cols::new(r);
                let id = c.int()?;
                let run_id = c.otext()?;
                // Decoded per row: one unreadable row never hides the rest.
                let outcome = serde_json::from_str(&c.text()?).map_err(|e| e.to_string());
                let usage_armed = c.int()? != 0;
                let restart_pending = c.int()? != 0;
                let key = c.otext()?.unwrap_or_else(|| format!("owed_{id}"));
                Ok(OwedSettle {
                    id,
                    key,
                    run_id,
                    outcome,
                    usage_armed,
                    restart_pending,
                })
            },
        )
        .await
    }

    /// The settle key of the last turn end that wrote `task`.
    async fn task_settle_key(&self, task: &TaskId) -> Result<Option<String>> {
        Ok(self
            .row(
                "SELECT settle_key FROM orch_tasks WHERE id = ?1",
                vec![s(task.as_str())],
                |r| Cols::new(r).otext(),
            )
            .await?
            .flatten())
    }

    /// A settle of a task that already ended, with nothing else to write:
    /// record its key, and its new total `usage` (an owed settle paid after
    /// the task's terminal write, which did not carry this turn).
    async fn settle_ended_task(
        &self,
        task: &TaskId,
        usage: Option<TurnUsage>,
        key: &str,
    ) -> Result<()> {
        self.exec(
            "UPDATE orch_tasks SET usage = COALESCE(?2, usage), settle_key = ?3 WHERE id = ?1",
            vec![s(task.as_str()), json_opt(usage.as_ref())?, s(key)],
        )
        .await?;
        Ok(())
    }

    /// Live tasks whose settle looks lost: running, their child idle since
    /// before `ended_before` with a turn ended after the task started,
    /// nothing owed, and no restart or usage-limit resume armed for it.
    async fn lost_child_settles(&self, ended_before: Millis) -> Result<Vec<ThreadId>> {
        self.rows(
            "SELECT t.child_thread FROM orch_tasks t \
             JOIN orch_threads th ON th.thread_id = t.child_thread \
             WHERE t.status = 'running' AND th.turn_state != 'running' \
             AND th.turn_ended_at IS NOT NULL AND th.turn_ended_at <= ?1 \
             AND th.turn_ended_at >= COALESCE(t.started_at, 0) \
             AND NOT EXISTS (SELECT 1 FROM orch_child_settles c \
               WHERE c.thread_id = t.child_thread AND c.paid_at IS NULL) \
             AND NOT EXISTS (SELECT 1 FROM orch_recoveries r \
               WHERE r.thread_id = t.child_thread AND r.status = 'armed') \
             ORDER BY th.turn_ended_at LIMIT ?2",
            vec![ended_before.into(), SWEEP_BATCH.into()],
            |r| Cols::new(r).thread(),
        )
        .await
    }

    async fn pay_child_settle(&self, id: i64, note: Option<String>) -> Result<()> {
        self.exec(
            "UPDATE orch_child_settles SET paid_at = ?2, note = ?3 WHERE id = ?1 AND paid_at IS NULL",
            vec![id.into(), now_ms().into(), opt(note)],
        )
        .await?;
        Ok(())
    }

    /// Add `note` and `settle_key` to a table an earlier build of this
    /// branch created, and the settle key to tasks.
    pub(crate) async fn upgrade_child_settles_schema(&self) -> Result<()> {
        self.add_column_once("orch_child_settles", "note", "TEXT")
            .await?;
        self.add_column_once("orch_child_settles", "settle_key", "TEXT")
            .await?;
        self.add_column_once("orch_tasks", "settle_key", "TEXT")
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
    /// Whether a task ending as `status` takes its thread out of the inbox:
    /// it finished, or its delegator cancelled it and carries on without
    /// it. A person's Stop holds the parent, and the subagents it cancelled
    /// stay beside it. A failure stays until it is retried
    /// (`settle_earlier_attempts`).
    pub(crate) async fn leaves_inbox(&self, task: &TaskRecord, status: TaskStatus) -> bool {
        match status {
            TaskStatus::Completed => true,
            TaskStatus::Cancelled => match self.store.hold(&task.parent_thread).await {
                Ok(hold) => hold.is_none(),
                Err(error) => {
                    tracing::debug!(%error, "could not read the delegator's hold; subagent stays");
                    false
                }
            },
            _ => false,
        }
    }

    /// `task` is a new attempt: every earlier failed or cancelled attempt
    /// its parent made under the same title leaves the inbox, so a retried
    /// failure is not left asking for a look.
    pub(crate) async fn settle_earlier_attempts(&self, task: &TaskRecord) -> Result<()> {
        let siblings = self
            .store
            .tasks_for_parent(&task.parent_thread, false)
            .await?;
        for earlier in siblings {
            if earlier.id != task.id
                && earlier.title == task.title
                && matches!(earlier.status, TaskStatus::Failed | TaskStatus::Cancelled)
                && let Some(child) = &earlier.child_thread
            {
                self.auto_settle_child(child).await?;
            }
        }
        Ok(())
    }

    /// Settle a finished subagent's thread for the person who owns it.
    pub(crate) async fn auto_settle_child(&self, child: &ThreadId) -> Result<()> {
        let Some(thread) = self.store.thread(child).await? else {
            return Ok(());
        };
        let owner = crate::profiles::ProfileOwner::from(&thread.scope);
        self.store
            .inbox_auto_settle(&owner, child, now_ms())
            .await?;
        Ok(())
    }
}

impl Engine {
    /// [`Self::settle_child_task`] from a turn event callback. A worktree
    /// settle that would wait on `dispatch` is owed (it wrote nothing) and
    /// paid later; so is every end of a child that already owes one, so its
    /// turns settle in order. A child with a settle retried from memory
    /// queues this end behind it there.
    pub(crate) async fn settle_child_task_in_turn_event(
        &self,
        end: ChildTurnEnd<'_>,
    ) -> Result<()> {
        let thread = &end.thread.thread_id;
        if self.child_settle_retries.pending(thread) {
            self.settle_child_task_later(OwnedTurnEnd::of(&end));
            return Ok(());
        }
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
                    // Retried from memory: a write that landed before the
                    // error carries this end's key, so the retry skips it.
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
    /// owed), or one queued behind such a settle, from a task of its own
    /// (where the worktree reservation may wait). The child's settles
    /// retried from memory run one at a time, in turn order
    /// ([`SettleRetries`]).
    fn settle_child_task_later(&self, end: OwnedTurnEnd) {
        let Some(engine) = self.me.upgrade() else {
            return; // silent-ok: the engine is gone; the tick's sweep of the next engine settles the task
        };
        let thread = end.thread.thread_id.clone();
        if !self.child_settle_retries.push(end) {
            return; // its child's worker settles it in turn
        }
        tokio::spawn(async move {
            while let Some(end) = engine.child_settle_retries.front(&thread) {
                if !engine.retry_settle(&end).await {
                    // Lost: the ends behind it are left to the tick's sweep
                    // (it settles the task from the child's last turn)
                    // rather than settled directly ahead of it.
                    let dropped = engine.child_settle_retries.stop(&thread);
                    tracing::warn!(%thread, dropped, "child settle lost after retries; its later turn ends are left to the tick's sweep");
                    return;
                }
                if !engine.child_settle_retries.pop(&thread) {
                    return;
                }
            }
        });
    }

    /// Settle `end` from memory with back-off while its task exists: a
    /// store error reading the task is a reason to retry, not proof it
    /// ended. Each attempt keeps turn order ([`Self::settle_in_order`]),
    /// and a write that landed is never made twice (its settle key). Given
    /// up, it makes a last attempt to owe the settle durably (the tick then
    /// pays it); failing that, the tick's sweep finds the task. `false`:
    /// the settle is lost (neither written nor owed).
    async fn retry_settle(&self, end: &OwnedTurnEnd) -> bool {
        let thread = &end.thread.thread_id;
        for attempt in 1..=MEMORY_RETRIES {
            let last = attempt == MEMORY_RETRIES;
            match self.settle_in_order(end.end(), last).await {
                Ok(()) => return true,
                Err(error) => {
                    tracing::debug!(%error, %thread, attempt, "child settle retry failed");
                }
            }
            match self.store.task_for_child(thread).await {
                Ok(Some(_)) => {}
                Ok(None) => return true,
                Err(error) => {
                    tracing::debug!(%error, %thread, "child task unreadable; settle retried");
                }
            }
            if !last {
                let backoff = 200 * 2_u64.pow(attempt - 1);
                tokio::time::sleep(std::time::Duration::from_millis(backoff)).await;
            }
        }
        match self.store.owe_child_settle(&end.end()).await {
            Ok(()) => {
                self.drain_child_settles_later(thread);
                true
            }
            Err(error) => {
                tracing::warn!(%error, %thread, "child settle not written after retries; the tick's sweep settles the task");
                false
            }
        }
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

    /// Tick step: settle live tasks whose settle was lost (a quit before
    /// its retries finished, a store down throughout them): the child idle
    /// past [`SWEEP_GRACE_MS`] with a turn ended since the task started,
    /// nothing owed, retried or being paid, no resume armed or pending (a
    /// quit's hold: the person's Continue runs it again). Settled from the
    /// child's last turn log row, as that turn's end would have. Bounded
    /// ([`SWEEP_BATCH`]) and one query when nothing is lost.
    pub(crate) async fn sweep_lost_child_settles(&self) -> Result<()> {
        let ended_before = now_ms() - SWEEP_GRACE_MS;
        for child in self.store.lost_child_settles(ended_before).await? {
            let busy = self.child_settle_retries.pending(&child)
                || self.turn_ends_in_flight.contains(&child)
                || self
                    .child_settle_drains
                    .lock()
                    .map_err(crate::engine::lock_poisoned)?
                    .contains(&child);
            if busy || self.store.hold(&child).await? == Some(HoldReason::Interrupted) {
                continue;
            }
            let Some(thread) = self.store.thread(&child).await? else {
                continue;
            };
            let Some(last) = self.store.turn_log(&child, 1).await?.into_iter().next() else {
                continue;
            };
            let outcome = TurnOutcome {
                usage: last.usage,
                ..TurnOutcome::ended(last.status, last.error.clone())
            };
            let key = settle_key_of(&last.id);
            let end = ChildTurnEnd {
                key: &key,
                thread: &thread,
                run_id: last.run_id.as_deref(),
                outcome: &outcome,
                usage_armed: false,
                restart_pending: false,
            };
            // A turn end that arrived while this one was read settles itself.
            if self.turn_ends_in_flight.contains(&child) {
                continue;
            }
            tracing::debug!(%child, "child settle looks lost; settled by the sweep");
            if let Err(error) = self.settle_child_task(end, false).await {
                tracing::debug!(%error, %child, "lost child settle not written; the tick retries");
            }
        }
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
            key: &owed.key,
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
    /// which a task's usage never counted. A turn end whose key the task
    /// already carries was settled: nothing is written again.
    async fn settle_child_task(&self, end: ChildTurnEnd<'_>, paying_owed: bool) -> Result<()> {
        let ChildTurnEnd {
            key,
            thread,
            run_id,
            outcome,
            usage_armed,
            restart_pending,
        } = end;
        let Some(task) = self.store.task_for_child(&thread.thread_id).await? else {
            return Ok(());
        };
        if self.store.task_settle_key(&task.id).await?.as_deref() == Some(key) {
            return Ok(());
        }
        let settle_key = Some(key.to_string());
        if task.status.is_terminal() {
            let usage = outcome.usage.filter(|_| paying_owed).map(|turn| {
                let mut total = task.usage.unwrap_or_default();
                total.add(&turn);
                total
            });
            let redelivered = outcome.status == TurnEndStatus::Completed
                && self
                    .redeliver_late_reply(&task, thread, run_id, outcome, (key, usage))
                    .await?;
            if !redelivered {
                self.store.settle_ended_task(&task.id, usage, key).await?;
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
            self.finalize_with_usage(
                &task,
                TaskStatus::Cancelled,
                non_empty(text),
                task.error.clone(),
                None,
                settle_key,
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
                        settle_key: settle_key.clone(),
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
                                settle_key,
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
                    settle_key,
                )
                .await?;
            }
            TurnEndStatus::Cancelled | TurnEndStatus::Interrupted => {
                let text = self.final_text(thread, outcome).await;
                self.finalize_with_usage(
                    &task,
                    TaskStatus::Interrupted,
                    non_empty(text),
                    outcome.error.clone(),
                    None,
                    settle_key,
                )
                .await?;
            }
            TurnEndStatus::Failed => {
                let error = outcome
                    .error
                    .clone()
                    .unwrap_or_else(|| "the child turn failed".into());
                self.finalize_with_usage(
                    &task,
                    TaskStatus::Failed,
                    outcome.final_text.clone(),
                    Some(error),
                    None,
                    settle_key,
                )
                .await?;
            }
        }
        Ok(())
    }
}
