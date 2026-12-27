//! The one admission path of a thread's input (t3code's per-thread
//! dispatch lock): user sends, agent sends (`t3_thread send`), queue
//! promotes, deferred-steer delivery, automatic steers and queue drains all
//! run here, one at a time per thread.
//!
//! - Every message is one durable delivery row in `orch_queue`, inserted
//!   (or claimed, `pending → sending` by compare-and-set) before any
//!   runtime call and settled after the runtime answers. Its id is the
//!   delivery id across every attempt and fallback (steer → too late →
//!   start, not ready → deferred → steer), so no path sends it twice.
//! - The per-thread lock may be held across a runtime call; runtime
//!   callbacks (`TurnEventSink`) never take it: they only record durable
//!   facts (a run's end, a read, readiness) guarded by ledger state, and
//!   readiness wakes this path from a spawned task.
//! - Stop is recorded against its run (`crate::steers`) and checked on
//!   every attempt and fallback; a send started after the Stop is what
//!   lifted the hold.
//! - Ticks use `try_lock`: a busy thread is simply visited next tick.

use std::collections::HashMap;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use ironclaw_host_api::ids::ThreadId;
use serde_json::{Value, json};
use tokio::sync::{Mutex, OwnedMutexGuard};

use crate::engine::{Engine, Result, json_ok, lock_poisoned};
use crate::error::OrchestratorError;
use crate::model::*;
use crate::profile_runtime::UserTurn;
use crate::runtime::*;
use crate::steers::{Settle, SteerRecord};
use crate::wake_backoff::WakePath;

pub(crate) type AdmissionLocks = StdMutex<HashMap<ThreadId, Arc<Mutex<()>>>>;

/// How long a send waits for a turn its runtime says has ended to be
/// recorded as ended, before it falls back to the queue head.
const TURN_END_WAIT: Duration = Duration::from_secs(3);
const TURN_END_POLL: Duration = Duration::from_millis(25);

/// How an agent send wants to reach a busy thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SendIntent {
    /// Start, steer, or queue, whichever the thread can take.
    Auto,
    /// Steer the running turn; a refusal is reported, not queued.
    Steer,
    /// Restart the running turn with the text.
    Restart,
}

/// Who a delivery comes from: its author, and whether the run that sent it
/// was started with nobody present (`crate::unattended`), so the turn it
/// becomes runs unattended too. A schedule's queued fire is unattended and
/// carries the computer-use reads its schedule declared
/// (`crate::schedule_reads`) to the turn it becomes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Sender {
    pub(crate) author: Author,
    pub(crate) unattended: bool,
    pub(crate) declared_reads: crate::unattended::DeclaredReads,
}

/// How a steer is asked: join the running turn or restart it, and who
/// asks (`Engine::attempt_steer` checks an unattended restart against it).
#[derive(Clone, Copy)]
struct SteerAsk<'a> {
    how: SteerHow,
    by: &'a Sender,
}

impl<'a> SteerAsk<'a> {
    fn steer(by: &'a Sender) -> Self {
        Self {
            how: SteerHow::Steer,
            by,
        }
    }
}

impl Sender {
    pub(crate) fn of(author: Author) -> Self {
        Self::unattended(author, false)
    }

    pub(crate) fn unattended(author: Author, unattended: bool) -> Self {
        Self {
            author,
            unattended,
            declared_reads: Arc::from([]),
        }
    }

    /// A queued item's sender. Only a schedule's own fire carries reads.
    fn of_item(item: &QueueItem) -> Self {
        let fire = item.created_by == Author::Schedule;
        Self {
            author: item.created_by,
            unattended: item.unattended || fire,
            declared_reads: if fire {
                Arc::from(item.declared_reads.as_slice())
            } else {
                Arc::from([])
            },
        }
    }

    /// The origin of a turn this sender's steer becomes, should the runtime
    /// start one with it (a restart, or a steer that came too late).
    fn steer_origin(&self) -> TurnOrigin {
        match self.author {
            Author::User => TurnOrigin::UserPrompt,
            Author::Agent => TurnOrigin::AgentSend,
            Author::Schedule => TurnOrigin::Schedule,
            // Automatic input: a delegated result, a handoff.
            Author::System => TurnOrigin::ResultDelivery,
        }
    }
}

/// What an admission did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Admitted {
    Turn(UserTurn),
    /// An explicit steer the runtime refused; nothing was delivered.
    Refused,
}

/// What a steer attempt did, and the ledger id it used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SteerAttempt {
    pub(crate) outcome: SteerOutcome,
    pub(crate) id: SteerId,
}

fn new_claim() -> String {
    uuid::Uuid::new_v4().to_string()
}

impl Engine {
    /// Settle a claimed delivery row.
    async fn settle_delivery(&self, item: &QueueItemId, claim: &str, settle: &Settle) {
        if let Err(error) = self.store.queue_settle(item, claim, settle).await {
            tracing::warn!(%error, item = %item, "claimed delivery row settle failed");
        }
    }

    /// Record a refused send.
    async fn settle_refusal(&self, item: &QueueItemId, claim: &str) -> Result<()> {
        self.store
            .queue_settle(item, claim, &Settle::to(QueueStatus::Cancelled))
            .await?;
        Ok(())
    }

    /// The run a turn the runtime accepted became: read for bookkeeping
    /// only, so a failed read never fails the delivery that already ran.
    async fn run_after_accept(&self, thread: &ThreadId) -> Option<String> {
        match self.active_run(thread).await {
            Ok(run) => run,
            Err(error) => {
                tracing::debug!(%error, "turn started; its run not read");
                None // silent-ok: bookkeeping after delivery; the turn runs
            }
        }
    }

    /// A queued message started a turn: last-user time and its run.
    async fn note_started(&self, thread: &ThreadId, settle: &mut Settle) {
        if let Err(error) = self.store.set_last_user(thread, now_ms()).await {
            tracing::debug!(%error, "turn started; last-user time not saved");
        }
        settle.claim_run = self.run_after_accept(thread).await;
    }

    fn admission_lock(&self, thread: &ThreadId) -> Result<Arc<Mutex<()>>> {
        let mut locks = self.admission.lock().map_err(lock_poisoned)?;
        Ok(Arc::clone(
            locks
                .entry(thread.clone())
                .or_insert_with(|| Arc::new(Mutex::new(()))),
        ))
    }

    async fn admit(&self, thread: &ThreadId) -> Result<OwnedMutexGuard<()>> {
        Ok(self.admission_lock(thread)?.lock_owned().await)
    }

    /// The lock when no admission holds it (ticks skip busy threads).
    fn try_admit(&self, thread: &ThreadId) -> Result<Option<OwnedMutexGuard<()>>> {
        Ok(self.admission_lock(thread)?.try_lock_owned().ok())
    }

    async fn active_run(&self, thread_id: &ThreadId) -> Result<Option<String>> {
        Ok(self
            .store
            .thread(thread_id)
            .await?
            .and_then(|t| t.active_run_id))
    }

    /// Unread steers of ended runs back in the queue before anything is
    /// admitted. A failure stays durably retryable (the tick retries).
    pub(crate) async fn recover_first(&self, thread: &ThreadId) {
        if let Err(error) = self.recover_stranded(thread).await {
            tracing::debug!(%error, "steer recovery failed; the tick retries it");
        }
    }

    /// Older words waiting to run before a new message: recovered steers,
    /// and deferred steers whose run is gone. A hosted thread may be
    /// waiting for a slot even before its first turn, so keep its order.
    async fn carried_pending(&self, thread: &ThreadId, hosted: bool) -> Result<bool> {
        Ok(self.store.queue(thread, false).await?.iter().any(|q| {
            q.status == QueueStatus::Pending
                && (hosted
                    || matches!(q.kind, QueueKind::RecoveredSteer | QueueKind::DeferredSteer))
        }))
    }

    // ── user and agent sends ────────────────────────────────────────────

    /// A message the user typed into an external-runtime thread: start a
    /// turn, steer it into the running one, or queue it behind that turn
    /// when the runtime cannot steer. A steer never restarts the turn. A
    /// steer the turn cannot take yet waits for it; one that is too late
    /// starts the next turn right away. Steers an ended turn never read run
    /// before this message.
    pub async fn user_turn(&self, thread: &ThreadRecord, text: &str) -> Result<UserTurn> {
        self.user_turn_once(thread, text, None).await
    }

    /// [`Self::user_turn`], once per `client_action_id`: a retried submit
    /// answers what the first one did and never reaches the runtime again.
    pub async fn user_turn_once(
        &self,
        thread: &ThreadRecord,
        text: &str,
        client_action_id: Option<&str>,
    ) -> Result<UserTurn> {
        let thread_id = &thread.thread_id;
        let _admission = self.admit(thread_id).await?;
        if let Some(key) = client_action_id
            && let Some(raw) = self.store.submission(thread_id, key).await?
        {
            return Ok(serde_json::from_str(&raw)?);
        }
        // A send started after a Stop releases its hold.
        self.on_user_prompt(thread_id).await?;
        let turn = match self
            .admit_locked(thread_id, text, &Sender::of(Author::User), SendIntent::Auto)
            .await?
        {
            Admitted::Turn(turn) => turn,
            Admitted::Refused => {
                return Err(OrchestratorError::request(
                    "steer_rejected",
                    "The running turn refused the message.",
                ));
            }
        };
        if let Some(key) = client_action_id {
            self.store
                .put_submission(thread_id, key, &serde_json::to_string(&turn)?)
                .await?;
        }
        self.on_user_turn_accepted(thread_id).await?;
        Ok(turn)
    }

    /// An agent's `t3_thread send` into another thread.
    pub(crate) async fn agent_send(
        &self,
        thread: &ThreadId,
        text: &str,
        intent: SendIntent,
        unattended: bool,
    ) -> Result<Admitted> {
        let _admission = self.admit(thread).await?;
        let from = Sender::unattended(Author::Agent, unattended);
        self.admit_locked(thread, text, &from, intent).await
    }

    /// One send, under the thread's admission lock.
    async fn admit_locked(
        &self,
        thread_id: &ThreadId,
        text: &str,
        from: &Sender,
        intent: SendIntent,
    ) -> Result<Admitted> {
        self.recover_first(thread_id).await;
        let thread = self.store.thread(thread_id).await?.ok_or_else(|| {
            OrchestratorError::not_found("thread_not_found", format!("No thread {thread_id}."))
        })?;
        let hosted = self.is_hosted(&thread)?;
        if hosted && (from.author != Author::User || from.unattended || text.contains("[@")) {
            return Err(OrchestratorError::request(
                "hosted_input",
                "Cloud projects accept self-contained messages from the user only.",
            ));
        }
        // A compaction turn takes no explicit steer: refused before any
        // delivery row exists, so nothing can run it later.
        if thread.is_running() && intent != SendIntent::Auto && self.compacting(thread_id).await? {
            return Ok(Admitted::Refused);
        }
        if !thread.is_running() {
            if intent != SendIntent::Auto {
                return Err(OrchestratorError::request(
                    "no_active_run",
                    "This mode needs an active turn in the target thread.",
                ));
            }
            if self.carried_pending(thread_id, hosted).await? {
                let queued_id = self
                    .store
                    .queue_insert(thread_id, text, from, QueueKind::Message, None, None)
                    .await?;
                self.drain_locked(thread_id).await?;
                return Ok(Admitted::Turn(UserTurn::Queued {
                    active_run_id: self.active_run(thread_id).await?,
                    steerable: !hosted,
                    queued_id,
                }));
            }
        }
        let claim = new_claim();
        let delivery = self
            .store
            .queue_insert(
                thread_id,
                text,
                from,
                QueueKind::Message,
                None,
                Some(&claim),
            )
            .await?;
        if !thread.is_running() {
            // An agent's explicit send is not an automatic wake: no hold
            // check. The user's hold was lifted by this send, so a hold
            // now is a Stop that came after it.
            let respect_hold = from.author == Author::User;
            if let Some(turn) = self
                .start_claimed(thread_id, &delivery, &claim, text, from, respect_hold)
                .await?
            {
                return Ok(Admitted::Turn(turn));
            }
        }
        let Some(current) = self
            .store
            .thread(thread_id)
            .await?
            .filter(ThreadRecord::is_running)
        else {
            return self
                .settle_queued(thread_id, &delivery, &claim, true, false)
                .await;
        };
        // An unattended run's words never join a turn a person runs: they
        // wait for it to end and run as their own unattended turn
        // (`attempt_steer` refuses the steer).
        let steerable = self
            .runtime(&current.runtime_id)?
            .capabilities()
            .steer_in_turn
            && !self.keeps_out_of_turn(&current, from);
        // A compaction turn takes no steer: the message waits behind it.
        if self.compacting(thread_id).await? {
            if intent != SendIntent::Auto {
                self.settle_refusal(&delivery, &claim).await?;
                return Ok(Admitted::Refused);
            }
            return self
                .settle_queued(thread_id, &delivery, &claim, steerable, false)
                .await;
        }
        let how = if intent == SendIntent::Restart {
            SteerHow::Restart
        } else {
            SteerHow::Steer
        };
        let attempt = self
            .attempt_steer(
                &current,
                &delivery,
                &claim,
                text,
                from,
                SteerAsk { how, by: from },
            )
            .await;
        match attempt.as_ref().map(|a| a.outcome) {
            Ok(SteerOutcome::Steered) => Ok(Admitted::Turn(UserTurn::Steered {
                active_run_id: current.active_run_id.clone(),
                steer_id: attempt.ok().map(|a| a.id),
                waiting_for_turn: false,
                queued_id: None,
            })),
            Ok(SteerOutcome::Restarted) => {
                let run_id = self.run_after_accept(thread_id).await;
                let mut settle = Settle::to(QueueStatus::Sent);
                settle.claim_run = run_id.clone();
                self.settle_delivery(&delivery, &claim, &settle).await;
                Ok(Admitted::Turn(UserTurn::Restarted { run_id }))
            }
            Ok(SteerOutcome::NotReady) => {
                let settle = Settle {
                    kind: QueueKind::DeferredSteer,
                    steer_run: current.active_run_id.clone(),
                    ..Settle::to(QueueStatus::Pending)
                };
                self.settle_delivery(&delivery, &claim, &settle).await;
                Ok(Admitted::Turn(UserTurn::Steered {
                    active_run_id: current.active_run_id.clone(),
                    steer_id: None,
                    waiting_for_turn: true,
                    queued_id: Some(delivery),
                }))
            }
            Ok(SteerOutcome::TurnEnded) => {
                // Too late to steer: the next turn, right away. The lock
                // keeps queue drains from starting older items meanwhile.
                self.wait_turn_end(thread_id).await?;
                self.after_turn_end(thread_id, &delivery, &claim, text, from, steerable)
                    .await
            }
            Err(OrchestratorError::Request {
                code: "restart_refused",
                ..
            }) => {
                self.settle_refusal(&delivery, &claim).await?;
                attempt.map(|_| Admitted::Refused)
            }
            other => {
                if let Err(error) = other {
                    tracing::debug!(%error, "steer failed; the message is kept");
                }
                if intent != SendIntent::Auto {
                    self.settle_refusal(&delivery, &claim).await?;
                    return Ok(Admitted::Refused);
                }
                // The turn may have ended while the steer was refused.
                if !self
                    .store
                    .thread(thread_id)
                    .await?
                    .is_some_and(|t| t.is_running())
                {
                    return self
                        .after_turn_end(thread_id, &delivery, &claim, text, from, steerable)
                        .await;
                }
                self.settle_queued(thread_id, &delivery, &claim, steerable, false)
                    .await
            }
        }
    }

    /// The turn a send meant to steer is gone: the send runs next, behind
    /// the steers that turn never read, unless a Stop came after it.
    async fn after_turn_end(
        &self,
        thread_id: &ThreadId,
        delivery: &QueueItemId,
        claim: &str,
        text: &str,
        from: &Sender,
        steerable: bool,
    ) -> Result<Admitted> {
        self.recover_first(thread_id).await;
        if self.carried_pending(thread_id, false).await? {
            self.settle_delivery(delivery, claim, &Settle::to(QueueStatus::Pending))
                .await;
            self.drain_locked(thread_id).await?;
            return Ok(Admitted::Turn(UserTurn::Queued {
                active_run_id: self.active_run(thread_id).await?,
                steerable,
                queued_id: delivery.clone(),
            }));
        }
        if let Some(turn) = self
            .start_claimed(thread_id, delivery, claim, text, from, true)
            .await?
        {
            return Ok(Admitted::Turn(turn));
        }
        self.settle_queued(thread_id, delivery, claim, steerable, true)
            .await
    }

    async fn settle_queued(
        &self,
        thread_id: &ThreadId,
        delivery: &QueueItemId,
        claim: &str,
        steerable: bool,
        front: bool,
    ) -> Result<Admitted> {
        let settle = Settle {
            front,
            ..Settle::to(QueueStatus::Pending)
        };
        self.settle_delivery(delivery, claim, &settle).await;
        Ok(Admitted::Turn(UserTurn::Queued {
            active_run_id: self.active_run(thread_id).await?,
            steerable,
            queued_id: delivery.clone(),
        }))
    }

    /// Start the claimed delivery as a new turn; `None` (claim kept) when
    /// the thread could not take one now.
    async fn start_claimed(
        &self,
        thread_id: &ThreadId,
        delivery: &QueueItemId,
        claim: &str,
        text: &str,
        from: &Sender,
        respect_hold: bool,
    ) -> Result<Option<UserTurn>> {
        let origin = if from.author == Author::User {
            TurnOrigin::UserPrompt
        } else {
            TurnOrigin::AgentSend
        };
        let delivered = self
            .deliver_with_files(
                thread_id,
                text.to_string(),
                origin,
                respect_hold,
                Vec::new(),
                from.unattended,
            )
            .await;
        // A start that errors hands the error (and the words) back to the
        // sender: the claim is settled, never left "sending" to block the
        // thread's queue or be replayed after a restart.
        if delivered.is_err() {
            self.settle_delivery(delivery, claim, &Settle::to(QueueStatus::Cancelled))
                .await;
        }
        if !delivered? {
            return Ok(None);
        }
        let run_id = self.run_after_accept(thread_id).await;
        let mut settle = Settle::to(QueueStatus::Sent);
        settle.claim_run = run_id.clone();
        self.settle_delivery(delivery, claim, &settle).await;
        Ok(Some(UserTurn::Started { run_id }))
    }

    /// Wait (bounded) for a turn its runtime no longer has to be recorded
    /// as ended. `true` once the thread is idle.
    pub(crate) async fn wait_turn_end(&self, thread: &ThreadId) -> Result<bool> {
        let deadline = tokio::time::Instant::now() + TURN_END_WAIT;
        loop {
            match self.store.thread(thread).await? {
                Some(t) if t.is_running() => {}
                _ => return Ok(true),
            }
            if tokio::time::Instant::now() >= deadline {
                return Ok(false);
            }
            tokio::time::sleep(TURN_END_POLL).await;
        }
    }

    // ── one steer attempt ───────────────────────────────────────────────

    /// Whether `from` is unattended input (an unattended run's, or a
    /// schedule's fire) that must not join `thread`'s running turn: a turn
    /// that is not itself unattended (a person's), or one whose declared
    /// computer-use reads are not exactly the sender's. Joining never widens
    /// the running turn's reads and never hands the text reads it did not
    /// declare; kept out, it waits and runs as its own turn.
    pub(crate) fn keeps_out_of_turn(&self, thread: &ThreadRecord, from: &Sender) -> bool {
        if !from.unattended {
            return false;
        }
        let run = thread.active_run_id.as_deref();
        // Touching a turn: an ambiguous one (unnamed, still starting,
        // unbound) may be the person's, so it is kept out of.
        !self
            .unattended
            .run_surely_unattended(&thread.thread_id, run)
            || !crate::schedule_reads::same_reads(
                &self.unattended.declared_reads(&thread.thread_id, run),
                &from.declared_reads,
            )
    }

    /// Hand a claimed delivery to the running turn as one steer, recorded
    /// in the ledger first (the runtime may report it read before it
    /// answers). A steered delivery is settled here; every other outcome
    /// leaves the claim to the caller. A steer never kills the turn: on a
    /// runtime without in-turn steering, or into a run a Stop reached, it
    /// is `Rejected` without a call. A restart cancels the running turn:
    /// asked (`by`) by an unattended caller it is refused (`restart_refused`,
    /// no call) when the caller or the words (`from`) may not join that turn
    /// (`Self::keeps_out_of_turn`): nobody unattended cancels a person's
    /// turn, nor puts a fire's reads in its place. The person's own restart
    /// is not checked.
    async fn attempt_steer(
        &self,
        thread: &ThreadRecord,
        delivery: &QueueItemId,
        claim: &str,
        text: &str,
        from: &Sender,
        ask: SteerAsk<'_>,
    ) -> Result<SteerAttempt> {
        let SteerAsk { how, by } = ask;
        if how == SteerHow::Restart
            && by.unattended
            && (self.keeps_out_of_turn(thread, by) || self.keeps_out_of_turn(thread, from))
        {
            return Err(OrchestratorError::request(
                "restart_refused",
                "A run nobody started by hand can't restart this turn (a person's, or one \
                 reading the screen otherwise). Send it with mode='queue' (or leave it queued) \
                 to run it as its own turn after this one.",
            ));
        }
        let runtime = self.runtime(&thread.runtime_id)?;
        let id = SteerId::generate();
        // A restart starts the program again: not while it is being
        // replaced (a CLI update); the message waits in the queue.
        if how == SteerHow::Restart && self.runtime_held(&thread.runtime_id) {
            return Ok(SteerAttempt {
                outcome: SteerOutcome::Rejected,
                id,
            });
        }
        let refused = (how == SteerHow::Steer
            && (!runtime.capabilities().steer_in_turn || self.keeps_out_of_turn(thread, from)))
            || self
                .store
                .run_stopped(&thread.thread_id, thread.active_run_id.as_deref())
                .await?;
        if refused {
            return Ok(SteerAttempt {
                outcome: SteerOutcome::Rejected,
                id,
            });
        }
        // Any steer may become a new turn with this text (a restart, or a
        // steer the runtime starts as the next turn because the running one
        // ended meanwhile): one an unattended sender sent, or automatic input
        // into an unattended run, is marked (and stored) before the runtime
        // is asked, like any other start. The runtime names the new run
        // later, from its own task (`Engine::turn_started` binds it); a steer
        // that only joined the running turn, or was refused, puts the mark
        // back as it was.
        let starting = self
            .unattended
            .begin_declared(
                &thread.thread_id,
                from.steer_origin(),
                from.unattended,
                Arc::clone(&from.declared_reads),
            )
            .superseding(thread.active_run_id.as_deref());
        if let Err(error) = self.save_unattended_for(&thread.thread_id).await {
            drop(starting);
            self.save_unattended_later().await;
            return Err(error);
        }
        let now = now_ms();
        let steer = SteerRecord {
            id: id.clone(),
            thread_id: thread.thread_id.clone(),
            run_id: thread.active_run_id.clone(),
            text: text.to_string(),
            created_by: from.author,
            state: SteerState::Sending,
            queue_id: Some(delivery.clone()),
            sent_at: now,
            updated_at: now,
            unattended: from.unattended,
            declared_reads: from.declared_reads.to_vec(),
        };
        if let Err(error) = self.store.insert_steer(&steer).await {
            drop(starting);
            self.save_unattended_later().await;
            return Err(error);
        }
        let request = SteerRequest {
            id: id.clone(),
            text: text.to_string(),
            how,
        };
        let result = runtime.steer_message(thread, &request).await;
        if matches!(result, Ok(SteerOutcome::Restarted)) {
            starting.restarted();
        } else {
            drop(starting);
        }
        self.save_unattended_later().await;
        match &result {
            Ok(SteerOutcome::Steered) => {
                let state = if runtime.reports_steer_reads() {
                    SteerState::Pending
                } else {
                    SteerState::Read
                };
                if let Err(error) = self.store.settle_steered(&steer, state, claim).await {
                    tracing::warn!(%error, steer = %steer.id, "delivered steer settle failed");
                }
                // The run ended (or was stopped) while the call was out:
                // nobody else recovers a steer settled after that end. The
                // steer landed, so an unreadable thread is not an error:
                // recovery runs, as for an ended run.
                let live = match self.store.thread(&thread.thread_id).await {
                    Ok(t) => {
                        t.is_some_and(|t| t.is_running() && t.active_run_id == thread.active_run_id)
                    }
                    Err(error) => {
                        tracing::debug!(%error, "steered; thread not re-read");
                        false
                    }
                };
                if !live {
                    self.recover_first(&thread.thread_id).await;
                }
            }
            // The restarted turn's prompt is this text. It was accepted:
            // a failed write is reconciled at boot, never resent.
            Ok(SteerOutcome::Restarted) => {
                if let Err(error) = self
                    .store
                    .set_steer_state(
                        &thread.thread_id,
                        &id,
                        &[SteerState::Sending],
                        SteerState::Read,
                    )
                    .await
                {
                    tracing::warn!(%error, "restart steer not settled; boot reconciles it");
                }
            }
            _ => {
                self.store
                    .set_steer_state(
                        &thread.thread_id,
                        &id,
                        &[SteerState::Sending],
                        SteerState::NotSent,
                    )
                    .await?;
            }
        }
        Ok(SteerAttempt {
            outcome: result?,
            id,
        })
    }

    // ── queue: promote, deferred steers, drain ──────────────────────────

    /// Deliver a queued item into the running turn (steer) or redirect it.
    /// A turn that cannot take input yet gets it as soon as it can (the
    /// item waits as a deferred steer). The person's action.
    pub async fn queue_promote(
        &self,
        thread: &ThreadRecord,
        id: &QueueItemId,
        how: SteerHow,
    ) -> Result<Value> {
        self.queue_promote_by(thread, id, how, &Sender::of(Author::User))
            .await
    }

    /// [`Self::queue_promote`] asked by `by` (`t3_queue promote`).
    pub(crate) async fn queue_promote_by(
        &self,
        thread: &ThreadRecord,
        id: &QueueItemId,
        how: SteerHow,
        by: &Sender,
    ) -> Result<Value> {
        let thread_id = &thread.thread_id;
        let _admission = self.admit(thread_id).await?;
        // An unattended caller sends early only what an unattended run queued.
        if by.unattended
            && !crate::thread_ops::unattended_may_touch(&self.pending_item(thread_id, id).await?)
        {
            return Err(crate::thread_ops::queue_refused("promote"));
        }
        self.promote_locked(thread_id, id, how, by).await
    }

    /// Send now (t3code `queued-message.promote-to-steer` /
    /// `queued-run.start`), atomic under the thread's admission lock: a
    /// running turn takes the queued item as a steer (or as soon as it can
    /// take input); an idle thread starts a turn with just this item. A
    /// held queue stays held for every other item. The item is claimed by
    /// compare-and-set, so a drain that took it first wins and this answers
    /// `not_queued`, never a second delivery.
    pub async fn queue_send_now(&self, thread: &ThreadRecord, id: &QueueItemId) -> Result<Value> {
        let thread_id = &thread.thread_id;
        let _admission = self.admit(thread_id).await?;
        if let Some(current) = self
            .store
            .thread(thread_id)
            .await?
            .filter(ThreadRecord::is_running)
        {
            // A schedule's fire never joins a turn it may not (a person's,
            // or one reading otherwise): it runs next, as its own turn.
            let item = self.pending_item(thread_id, id).await?;
            if item.created_by == Author::Schedule
                && self.keeps_out_of_turn(&current, &Sender::of_item(&item))
            {
                return self.send_next(thread_id, &item).await;
            }
            let person = Sender::of(Author::User);
            match self
                .promote_locked(thread_id, id, SteerHow::Steer, &person)
                .await
            {
                // Too late to steer: it starts the next turn below.
                Err(OrchestratorError::Request {
                    code: "turn_ended" | "no_active_run",
                    ..
                }) => {
                    self.wait_turn_end(thread_id).await?;
                }
                other => return other,
            }
        }
        self.recover_first(thread_id).await;
        let item = self.pending_item(thread_id, id).await?;
        let claim = new_claim();
        let Some(claimed) = self.store.queue_claim_item(id, &claim).await? else {
            return Err(OrchestratorError::request(
                "not_queued",
                format!("Queued message {id} was sent meanwhile."),
            ));
        };
        let origin = if item.created_by == Author::User {
            TurnOrigin::UserPrompt
        } else {
            TurnOrigin::AgentSend
        };
        // `respect_hold: false` starts this one item; the hold itself (and
        // so every other queued item) is left as it is. An item an
        // unattended run queued keeps that mark even when a person sends it;
        // a schedule's fire starts as its own turn, with its declared reads.
        let delivered = if claimed.created_by == Author::Schedule {
            self.deliver_queued(thread_id, &claimed, false).await
        } else {
            self.deliver_with_files(
                thread_id,
                claimed.delivery_text().to_string(),
                origin,
                false,
                Vec::new(),
                claimed.unattended,
            )
            .await
        };
        let started = matches!(delivered, Ok(true));
        let mut settle = Settle::to(if started {
            QueueStatus::Sent
        } else {
            QueueStatus::Pending
        });
        if started {
            self.note_started(thread_id, &mut settle).await;
        } else {
            settle.kind = item.kind;
            settle.steer_run = item.steer_run.clone();
        }
        self.settle_delivery(id, &claim, &settle).await;
        delivered?;
        if !started {
            return Err(OrchestratorError::request(
                "thread_busy",
                "The thread can't start a turn right now; the message stays queued.",
            ));
        }
        let mut view = self.queue_list(thread_id).await?;
        view["delivery"] = json!("started");
        view["runId"] = json!(settle.claim_run);
        Ok(json_ok(view))
    }

    /// "Send now" of a fire that may not join the running turn: claimed and
    /// moved ahead of every pending item, so it starts as its own turn once
    /// that one ends, past a hold the person put on the queue (every other
    /// item stays held; a Stop takes it back, `steers_on_stop`).
    async fn send_next(&self, thread_id: &ThreadId, item: &QueueItem) -> Result<Value> {
        let claim = new_claim();
        if self
            .store
            .queue_claim_item(&item.id, &claim)
            .await?
            .is_none()
        {
            return Err(OrchestratorError::request(
                "not_queued",
                format!("Queued message {} was sent meanwhile.", item.id),
            ));
        }
        let settle = Settle {
            front: true,
            send_next: Some(true),
            ..Settle::to(QueueStatus::Pending)
        };
        self.settle_delivery(&item.id, &claim, &settle).await;
        let mut view = self.queue_list(thread_id).await?;
        view["delivery"] = json!("next_turn");
        view["note"] = json!(
            "This automation's run can't join the running turn; it runs as its own turn next."
        );
        Ok(json_ok(view))
    }

    /// [`Self::queue_promote`] under the admission lock.
    async fn promote_locked(
        &self,
        thread_id: &ThreadId,
        id: &QueueItemId,
        how: SteerHow,
        by: &Sender,
    ) -> Result<Value> {
        self.recover_first(thread_id).await;
        let item = self.pending_item(thread_id, id).await?;
        let Some(current) = self
            .store
            .thread(thread_id)
            .await?
            .filter(ThreadRecord::is_running)
        else {
            return Err(OrchestratorError::request(
                "no_active_run",
                "The thread has no active turn to steer; it will run from the queue.",
            ));
        };
        if self.compacting(thread_id).await? {
            return Err(OrchestratorError::request(
                "compacting",
                "The thread is compacting its context; the message stays queued and runs after it.",
            ));
        }
        let claim = new_claim();
        let Some(claimed) = self.store.queue_claim_item(id, &claim).await? else {
            return Err(OrchestratorError::request(
                "not_queued",
                format!("Queued message {id} was sent meanwhile."),
            ));
        };
        let attempt = self
            .attempt_steer(
                &current,
                id,
                &claim,
                claimed.delivery_text(),
                &Sender::of_item(&claimed),
                SteerAsk { how, by },
            )
            .await;
        let outcome = match &attempt {
            Ok(a) => a.outcome,
            Err(_) => SteerOutcome::Rejected,
        };
        match outcome {
            SteerOutcome::Steered => {}
            SteerOutcome::Restarted => {
                let mut settle = Settle::to(QueueStatus::Sent);
                settle.claim_run = self.run_after_accept(thread_id).await;
                self.settle_delivery(id, &claim, &settle).await;
            }
            SteerOutcome::NotReady => {
                let settle = Settle {
                    kind: QueueKind::DeferredSteer,
                    steer_run: current.active_run_id.clone(),
                    ..Settle::to(QueueStatus::Pending)
                };
                self.settle_delivery(id, &claim, &settle).await;
            }
            SteerOutcome::TurnEnded | SteerOutcome::Rejected => {
                let settle = Settle {
                    kind: item.kind,
                    steer_run: item.steer_run.clone(),
                    ..Settle::to(QueueStatus::Pending)
                };
                self.settle_delivery(id, &claim, &settle).await;
                attempt?;
                return Err(if outcome == SteerOutcome::TurnEnded {
                    OrchestratorError::request(
                        "turn_ended",
                        "The turn ended before it could take the message; it runs next from the queue.",
                    )
                } else {
                    OrchestratorError::request(
                        "steer_rejected",
                        "The active turn can't take it mid-turn; it stays queued and runs when the turn ends.",
                    )
                });
            }
        }
        let mut view = self.queue_list(thread_id).await?;
        view["steerStatus"] = json!(steer_label(outcome));
        view["delivery"] = json!(match outcome {
            SteerOutcome::Restarted => "restarted",
            SteerOutcome::NotReady => "waiting_for_turn",
            _ => "steered",
        });
        if outcome == SteerOutcome::Steered
            && let Ok(a) = &attempt
        {
            view["steerId"] = json!(a.id.as_str());
        }
        Ok(json_ok(view))
    }

    /// Deliver the thread's deferred steers into its running turn, in queue
    /// order. One whose run ended, or that a Stop reached, becomes an
    /// ordinary queued message, keeping its place. Off the tick, a run is
    /// tried only once its runtime reported it ready.
    pub(crate) async fn deliver_deferred_steers(
        &self,
        thread_id: &ThreadId,
        from_tick: bool,
    ) -> Result<()> {
        let _admission = if from_tick {
            match self.try_admit(thread_id)? {
                Some(guard) => guard,
                None => return Ok(()),
            }
        } else {
            self.admit(thread_id).await?
        };
        self.recover_first(thread_id).await;
        for item in self.store.queue(thread_id, false).await? {
            if item.kind != QueueKind::DeferredSteer || item.status != QueueStatus::Pending {
                continue;
            }
            let thread = self.store.thread(thread_id).await?;
            let live = thread.as_ref().filter(|t| {
                t.is_running() && (item.steer_run.is_none() || t.active_run_id == item.steer_run)
            });
            let stopped = self
                .store
                .run_stopped(thread_id, item.steer_run.as_deref())
                .await?;
            let Some(thread) = live.filter(|_| !stopped) else {
                self.store
                    .set_pending_kind(&item.id, QueueKind::Message, None)
                    .await?;
                continue;
            };
            if !from_tick
                && !self
                    .store
                    .run_ready(thread_id, thread.active_run_id.as_deref())
                    .await?
            {
                return Ok(());
            }
            let claim = new_claim();
            let Some(claimed) = self.store.queue_claim_item(&item.id, &claim).await? else {
                continue;
            };
            let attempt = self
                .attempt_steer(
                    thread,
                    &item.id,
                    &claim,
                    claimed.delivery_text(),
                    &Sender::of_item(&claimed),
                    SteerAsk::steer(&Sender::of_item(&claimed)),
                )
                .await;
            match attempt.as_ref().map(|a| a.outcome) {
                Ok(SteerOutcome::Steered) => {}
                Ok(SteerOutcome::Restarted) => {
                    self.settle_delivery(&item.id, &claim, &Settle::to(QueueStatus::Sent))
                        .await;
                }
                Ok(SteerOutcome::NotReady) => {
                    let settle = Settle {
                        kind: QueueKind::DeferredSteer,
                        steer_run: item.steer_run.clone(),
                        ..Settle::to(QueueStatus::Pending)
                    };
                    self.settle_delivery(&item.id, &claim, &settle).await;
                    // Later ones would overtake it.
                    return Ok(());
                }
                other => {
                    if let Err(error) = other {
                        tracing::debug!(%error, "deferred steer failed; it runs from the queue");
                    }
                    self.settle_delivery(&item.id, &claim, &Settle::to(QueueStatus::Pending))
                        .await;
                    return Ok(());
                }
            }
        }
        Ok(())
    }

    /// Tick step: retry deferred steers (runtimes that never report ready).
    pub(crate) async fn deliver_all_deferred_steers(&self) -> Result<()> {
        for thread in self.store.deferred_steer_threads().await? {
            if !self.wake_backoff.ready(&thread, WakePath::DeferredSteers) {
                continue;
            }
            let outcome = self
                .deliver_deferred_steers(&thread, true)
                .await
                .map(|()| false);
            self.wake_backoff
                .settle(&thread, WakePath::DeferredSteers, outcome);
        }
        Ok(())
    }

    /// The runtime reported run `run` ready for steers: recorded, then this
    /// path wakes from its own task, never inside the runtime's callback.
    pub(crate) async fn note_turn_ready(&self, thread: &ThreadId, run: Option<&str>) -> Result<()> {
        let run = match run {
            Some(run) => Some(run.to_string()),
            None => self.active_run(thread).await?,
        };
        self.store.record_run_ready(thread, run.as_deref()).await?;
        let (Some(engine), Ok(handle)) = (self.me.upgrade(), tokio::runtime::Handle::try_current())
        else {
            return Ok(()); // silent-ok: the tick delivers deferred steers too
        };
        let thread = thread.clone();
        handle.spawn(async move {
            if let Err(error) = engine.deliver_deferred_steers(&thread, false).await {
                tracing::debug!(%error, "deferred steers not delivered; the tick retries");
            }
        });
        Ok(())
    }

    /// Start the head of an idle, unheld thread's queue as a turn, unless
    /// an admission holds the thread (the next tick tries again). `true`
    /// when one started.
    pub(crate) async fn drain_thread(&self, thread_id: &ThreadId) -> Result<bool> {
        let Some(_admission) = self.try_admit(thread_id)? else {
            return Ok(false);
        };
        self.drain_locked(thread_id).await
    }

    async fn drain_locked(&self, thread_id: &ThreadId) -> Result<bool> {
        self.recover_first(thread_id).await;
        let hold = self.store.hold(thread_id).await?;
        // Only an item the person sent next passes their hold (or a Stop
        // before it); a quit's or a cancel's hold stops it too.
        if hold.is_some() && !matches!(hold, Some(HoldReason::User | HoldReason::Stopped)) {
            return Ok(false);
        }
        let t = match self.store.thread(thread_id).await? {
            Some(t) if !t.is_running() => t,
            _ => return Ok(false),
        };
        // An armed usage-limit resume goes first: queued items would only
        // fail against the limit (and supersede the resume).
        if self.usage_resume_armed(&t).await? {
            return Ok(false);
        }
        let queue = self.store.queue(thread_id, false).await?;
        // One delivery in flight per thread (a crash left claim is settled
        // at boot).
        if queue.iter().any(|q| q.status == QueueStatus::Sending) {
            return Ok(false);
        }
        let Some(head) = queue.into_iter().find(|q| q.status == QueueStatus::Pending) else {
            return Ok(false);
        };
        if hold.is_some() && !head.send_next {
            return Ok(false);
        }
        let claim = new_claim();
        let Some(claimed) = self.store.queue_claim_item(&head.id, &claim).await? else {
            return Ok(false);
        };
        let delivered = self
            .deliver_queued(thread_id, &claimed, hold.is_none())
            .await;
        let started = matches!(delivered, Ok(true));
        let mut settle = Settle::to(if started {
            QueueStatus::Sent
        } else {
            QueueStatus::Pending
        });
        if started {
            self.note_started(thread_id, &mut settle).await;
        } else {
            settle.kind = head.kind;
            settle.steer_run = head.steer_run.clone();
        }
        self.settle_delivery(&head.id, &claim, &settle).await;
        delivered?;
        Ok(started)
    }

    /// Automatic input (a delegated result, a context handoff) for a busy
    /// `thread`: steered into its running turn only when the runtime steers
    /// without cancelling tool calls (t3code's rule for wakes, which never
    /// restart). `false`: not delivered, the caller waits for the turn end.
    /// A runtime that answers by restarting the turn with it (`Restarted`)
    /// delivered it: it is the new turn's prompt and never goes out again.
    /// `unattended`: an unattended run asked for it (a handoff it sent), so
    /// a turn it becomes is unattended too (`crate::unattended`).
    pub(crate) async fn steer_automatic(
        &self,
        thread_id: &ThreadId,
        text: &str,
        unattended: bool,
    ) -> Result<bool> {
        let Some(_admission) = self.try_admit(thread_id)? else {
            return Ok(false);
        };
        let Some(thread) = self.store.thread(thread_id).await? else {
            return Ok(false);
        };
        if !thread.is_running() || self.store.hold(thread_id).await?.is_some() {
            return Ok(false);
        }
        let runtime = self.runtime(&thread.runtime_id)?;
        if !runtime.capabilities().steer_in_turn || runtime.steer_interrupts_tools() {
            return Ok(false);
        }
        let claim = new_claim();
        let from = Sender::unattended(Author::System, unattended);
        let delivery = self
            .store
            .queue_insert(
                thread_id,
                text,
                &from,
                QueueKind::Message,
                None,
                Some(&claim),
            )
            .await?;
        let attempt = self
            .attempt_steer(
                &thread,
                &delivery,
                &claim,
                text,
                &from,
                SteerAsk::steer(&from),
            )
            .await;
        match attempt.as_ref().map(|a| a.outcome) {
            Ok(SteerOutcome::Steered) => return Ok(true),
            Ok(SteerOutcome::Restarted) => {
                self.settle_delivery(&delivery, &claim, &Settle::to(QueueStatus::Sent))
                    .await;
                return Ok(true);
            }
            _ => {}
        }
        if let Err(error) = &attempt {
            tracing::debug!(%error, "automatic steer failed; it waits for the turn end");
        }
        // The input itself stays pending where it came from; this row only
        // tracked the attempt.
        self.settle_delivery(&delivery, &claim, &Settle::to(QueueStatus::Cancelled))
            .await;
        Ok(false)
    }
}

pub(crate) fn steer_label(outcome: SteerOutcome) -> &'static str {
    match outcome {
        SteerOutcome::Steered => "steered",
        SteerOutcome::Restarted => "restarted",
        SteerOutcome::Rejected => "rejected",
        SteerOutcome::NotReady => "waiting_for_turn",
        SteerOutcome::TurnEnded => "turn_ended",
    }
}
