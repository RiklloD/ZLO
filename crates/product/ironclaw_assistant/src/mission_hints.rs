//! Caller-scoped Mission Control hints (`GET /api/webchat/v2/mission/events`)
//! and ephemeral in-memory live verbs for working threads.
//!
//! Mirrors [`crate::inbox_hints::InboxHintBus`] with typed [`MissionHintEvent`]
//! frames (`structure`, `attention`, `outcome`, `activity`, `present`), a
//! monotonically increasing `revision` so clients detect gaps and refetch, and
//! a rate-limited (1/sec/thread) in-memory verb cache that never touches the
//! database.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use ironclaw_host_api::ids::{TenantId, UserId};
use ironclaw_orchestrator::engine::TurnCompletedListener;
use ironclaw_orchestrator::model::ThreadRecord;
use ironclaw_product_contracts::mission::{
    MissionHintEvent, MissionHintKind, MissionLiveVerb, MissionPresentDirective,
};
use ironclaw_product_contracts::surface::{
    ProductSurfaceCaller, ProductSurfaceEventSubscription, ProductSurfaceStreamResponse,
};
use ironclaw_turns::{
    TurnBlockedGateKind, TurnError, TurnEventKind, TurnEventSink, TurnLifecycleEvent,
};
use tokio::sync::{broadcast, mpsc};
use tokio::time::Instant;

const BUS_CAPACITY: usize = 256;
pub const DEFAULT_COALESCE_WINDOW: Duration = Duration::from_millis(250);
const ACTIVITY_RATE_LIMIT: Duration = Duration::from_secs(1);
const MAX_HINT_THREAD_IDS: usize = 16;
const MAX_LIVE_VERBS: usize = 2_048;
const MAX_VERB_CHARS: usize = 96;
const STARTING: &str = "Starting";

#[derive(Debug, Clone)]
struct LiveVerbEntry {
    verb: String,
    activity_seq: u64,
    emitted_at: Instant,
    /// The newest words came too soon after the last that were sent, and go
    /// out when their second is over.
    held_back: bool,
    /// What it was about to do when it had to wait.
    held_at: Option<String>,
}

#[derive(Debug, Clone)]
struct RawMissionHint {
    tenant_id: TenantId,
    user_id: Option<UserId>,
    revision: u64,
    kind: MissionHintKind,
    thread_id: Option<String>,
    live_verb: Option<MissionLiveVerb>,
    present: Option<MissionPresentDirective>,
}

impl RawMissionHint {
    fn matches(&self, caller: &ProductSurfaceCaller) -> bool {
        if self.tenant_id != caller.tenant_id {
            return false;
        }
        self.user_id
            .as_ref()
            .is_none_or(|user_id| user_id == &caller.user_id)
    }
}

/// Process-local fan-out of typed Mission Control hints + ephemeral live verbs.
#[derive(Clone, Debug)]
pub struct MissionHintBus {
    sender: broadcast::Sender<RawMissionHint>,
    coalesce_window: Duration,
    revision: Arc<AtomicU64>,
    live_verbs: Arc<StdMutex<HashMap<String, LiveVerbEntry>>>,
}

impl Default for MissionHintBus {
    fn default() -> Self {
        Self::new()
    }
}

fn truncate_verb(raw: &str) -> String {
    let trimmed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if trimmed.chars().count() <= MAX_VERB_CHARS {
        return trimmed;
    }
    let mut out: String = trimmed.chars().take(MAX_VERB_CHARS - 1).collect();
    out.push('…');
    out
}

impl MissionHintBus {
    pub fn new() -> Self {
        Self::with_coalesce_window(DEFAULT_COALESCE_WINDOW)
    }

    pub fn with_coalesce_window(coalesce_window: Duration) -> Self {
        let (sender, _) = broadcast::channel(BUS_CAPACITY);
        Self {
            sender,
            coalesce_window,
            revision: Arc::new(AtomicU64::new(1)),
            live_verbs: Arc::new(StdMutex::new(HashMap::new())),
        }
    }

    pub fn revision(&self) -> u64 {
        self.revision.load(Ordering::SeqCst)
    }

    fn next_revision(&self) -> u64 {
        self.revision.fetch_add(1, Ordering::SeqCst) + 1
    }

    fn verbs(&self) -> std::sync::MutexGuard<'_, HashMap<String, LiveVerbEntry>> {
        self.live_verbs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Snapshot of current in-memory `(verb, activity_seq)` for a thread.
    pub fn live_verb(&self, thread_id: &str) -> Option<(String, u64)> {
        self.verbs()
            .get(thread_id)
            .map(|e| (e.verb.clone(), e.activity_seq))
    }

    /// Remove a thread's ephemeral live verb when its turn ends.
    pub fn clear_live_verb(&self, thread_id: &str) {
        self.verbs().remove(thread_id);
    }

    /// Whether an app listens.
    pub fn is_watched(&self) -> bool {
        self.sender.receiver_count() > 0
    }

    fn send_raw(&self, hint: RawMissionHint) {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a mission hint with no active subscriber is a no-op by design"
        )]
        let _ = self.sender.send(hint);
    }

    pub fn notify_kind(
        &self,
        tenant_id: TenantId,
        user_id: Option<UserId>,
        kind: MissionHintKind,
        thread_id: Option<String>,
    ) -> u64 {
        let revision = self.next_revision();
        self.send_raw(RawMissionHint {
            tenant_id,
            user_id,
            revision,
            kind,
            thread_id,
            live_verb: None,
            present: None,
        });
        revision
    }

    pub fn notify_caller(
        &self,
        caller: &ProductSurfaceCaller,
        kind: MissionHintKind,
        thread_id: Option<String>,
    ) -> u64 {
        self.notify_kind(
            caller.tenant_id.clone(),
            Some(caller.user_id.clone()),
            kind,
            thread_id,
        )
    }

    /// Record what `thread_id` is doing, in memory, and tell the apps: at
    /// most once a second per thread, the newest words always arriving.
    pub fn notify_activity(
        &self,
        tenant_id: TenantId,
        user_id: Option<UserId>,
        thread_id: String,
        verb: impl AsRef<str>,
    ) {
        let clean = truncate_verb(verb.as_ref());
        if clean.is_empty() {
            return;
        }
        let now = Instant::now();
        let wait = {
            let mut map = self.verbs();
            if map.len() >= MAX_LIVE_VERBS && !map.contains_key(&thread_id) {
                // Evict oldest entry so cache stays strictly bounded.
                if let Some(oldest) = map
                    .iter()
                    .min_by_key(|(_, v)| v.emitted_at)
                    .map(|(k, _)| k.clone())
                {
                    map.remove(&oldest);
                }
            }
            match map.get_mut(&thread_id) {
                Some(entry) if entry.verb == clean => return,
                Some(entry) => {
                    entry.verb = clean;
                    entry.activity_seq = entry.activity_seq.saturating_add(1);
                    if entry.held_back {
                        return;
                    }
                    let since = now.duration_since(entry.emitted_at);
                    entry.held_back = since < ACTIVITY_RATE_LIMIT;
                    ACTIVITY_RATE_LIMIT.saturating_sub(since)
                }
                None => {
                    let entry = LiveVerbEntry {
                        verb: clean,
                        activity_seq: 1,
                        emitted_at: now,
                        held_back: false,
                        held_at: None,
                    };
                    map.insert(thread_id.clone(), entry);
                    Duration::ZERO
                }
            }
        };
        match tokio::runtime::Handle::try_current() {
            Ok(runtime) if !wait.is_zero() => {
                let bus = self.clone();
                runtime.spawn(async move {
                    tokio::time::sleep(wait).await;
                    bus.send_activity(tenant_id, user_id, thread_id);
                });
            }
            _ => self.send_activity(tenant_id, user_id, thread_id),
        }
    }

    /// What a turn does as it starts or goes on: it begins with the model,
    /// and after a wait takes the step it was held at. `None`: as it says.
    fn goes_on(&self, thread_id: &str, now: &TurnEventKind) -> Option<String> {
        let mut map = self.verbs();
        let entry = map.get_mut(thread_id);
        if matches!(now, TurnEventKind::Resumed) {
            let step = entry.and_then(|entry| entry.held_at.take());
            return Some(step.unwrap_or_else(|| "Working".into()));
        }
        let begins = entry.is_none_or(|entry| entry.verb == STARTING);
        begins.then(|| "Thinking".into())
    }

    /// Send the words held for `thread_id`; nothing once its turn is over.
    fn send_activity(&self, tenant_id: TenantId, user_id: Option<UserId>, thread_id: String) {
        let (verb, activity_seq) = {
            let mut map = self.verbs();
            let Some(entry) = map.get_mut(&thread_id) else {
                return;
            };
            entry.held_back = false;
            entry.emitted_at = Instant::now();
            (entry.verb.clone(), entry.activity_seq)
        };
        let revision = self.next_revision();
        self.send_raw(RawMissionHint {
            tenant_id,
            user_id,
            revision,
            kind: MissionHintKind::Activity,
            thread_id: Some(thread_id.clone()),
            live_verb: Some(MissionLiveVerb {
                thread_id,
                verb,
                activity_seq,
            }),
            present: None,
        });
    }

    /// Emit an immediate UI presentation directive (from Nova's `mission.present`).
    pub fn notify_present(
        &self,
        caller: &ProductSurfaceCaller,
        directive: MissionPresentDirective,
    ) -> u64 {
        let revision = self.next_revision();
        self.send_raw(RawMissionHint {
            tenant_id: caller.tenant_id.clone(),
            user_id: Some(caller.user_id.clone()),
            revision,
            kind: MissionHintKind::Present,
            thread_id: directive.thread_id.clone(),
            live_verb: None,
            present: Some(directive),
        });
        revision
    }

    /// Derive a typed Mission hint from a durable [`TurnLifecycleEvent`].
    pub fn notify_turn_event(&self, event: &TurnLifecycleEvent) {
        let thread_id = event.scope.thread_id.as_str().to_string();
        let tenant_id = event.scope.tenant_id.clone();
        let user_id = event
            .owner_user_id
            .clone()
            .or_else(|| event.scope.explicit_owner_user_id().cloned());
        match event.kind {
            TurnEventKind::RunnerHeartbeat => {
                // Keep live verb fresh without touching DB.
            }
            TurnEventKind::Submitted => {
                self.notify_activity(
                    tenant_id.clone(),
                    user_id.clone(),
                    thread_id.clone(),
                    STARTING,
                );
                self.notify_kind(
                    tenant_id,
                    user_id,
                    MissionHintKind::Structure,
                    Some(thread_id),
                );
            }
            TurnEventKind::RunnerClaimed | TurnEventKind::Resumed => {
                if let Some(verb) = self.goes_on(&thread_id, &event.kind) {
                    let (tenant, user) = (tenant_id.clone(), user_id.clone());
                    self.notify_activity(tenant, user, thread_id.clone(), verb);
                }
                self.notify_kind(
                    tenant_id,
                    user_id,
                    MissionHintKind::Structure,
                    Some(thread_id),
                );
            }
            TurnEventKind::Blocked => {
                let is_human_gate = event.blocked_gate.as_ref().is_none_or(|g| {
                    matches!(
                        g.gate_kind,
                        TurnBlockedGateKind::Approval
                            | TurnBlockedGateKind::Auth
                            | TurnBlockedGateKind::ExternalTool
                    )
                });
                let verb = match event.blocked_gate.as_ref().map(|g| g.gate_kind) {
                    Some(TurnBlockedGateKind::Approval) => "Waiting for approval",
                    Some(TurnBlockedGateKind::Auth) => "Waiting for sign-in",
                    Some(TurnBlockedGateKind::ExternalTool) => "Waiting for your answer",
                    Some(TurnBlockedGateKind::AwaitDependentRun) => "Waiting on subagents",
                    _ => "Waiting",
                };
                let held = self.live_verb(&thread_id).map(|(held, _)| held);
                let held = held.filter(|held| !held.starts_with("Waiting"));
                self.notify_activity(tenant_id.clone(), user_id.clone(), thread_id.clone(), verb);
                if let Some(entry) = self.verbs().get_mut(&thread_id) {
                    entry.held_at = held;
                }
                let kind = if is_human_gate {
                    MissionHintKind::Attention
                } else {
                    MissionHintKind::Structure
                };
                self.notify_kind(tenant_id, user_id, kind, Some(thread_id));
            }
            TurnEventKind::Completed
            | TurnEventKind::Failed
            | TurnEventKind::Cancelled
            | TurnEventKind::RecoveryRequired => {
                self.clear_live_verb(&thread_id);
                let kind = if matches!(
                    event.kind,
                    TurnEventKind::Failed | TurnEventKind::RecoveryRequired
                ) {
                    MissionHintKind::Attention
                } else {
                    MissionHintKind::Structure
                };
                self.notify_kind(tenant_id, user_id, kind, Some(thread_id));
            }
            TurnEventKind::CancelRequested => {
                self.notify_activity(tenant_id, user_id, thread_id, "Stopping");
            }
        }
    }

    /// Open a caller-scoped SSE subscription for `mission.events`.
    pub fn subscribe_for_caller(
        &self,
        caller: &ProductSurfaceCaller,
    ) -> ProductSurfaceEventSubscription {
        let mut rx = self.sender.subscribe();
        let caller = caller.clone();
        let coalesce_window = self.coalesce_window;
        let revision_counter = Arc::clone(&self.revision);
        let (tx, receiver) = mpsc::channel(8);

        tokio::spawn(async move {
            let mut pending: Option<MissionHintEvent> = None;
            let mut last_sent: Option<Instant> = None;

            loop {
                let immediate = pending
                    .as_ref()
                    .is_some_and(|e| matches!(e.kind, MissionHintKind::Present));
                let can_send_now = pending.is_some()
                    && (immediate
                        || last_sent.is_none_or(|sent_at| sent_at.elapsed() >= coalesce_window));
                let next_flush = if pending.is_some() && !can_send_now {
                    last_sent.map(|sent_at| sent_at + coalesce_window)
                } else {
                    None
                };

                tokio::select! {
                    biased;
                    _ = tx.closed() => return,
                    permit = tx.reserve(), if can_send_now => {
                        let Ok(permit) = permit else {
                            return;
                        };
                        if let Some(event) = pending.take() {
                            last_sent = Some(Instant::now());
                            if let Ok(value) = serde_json::to_value(&event) {
                                permit.send(Ok(ProductSurfaceStreamResponse {
                                    events: vec![value],
                                    next_cursor: None,
                                    subscription: None,
                                }));
                            }
                        }
                    }
                    _ = async {
                        if let Some(deadline) = next_flush {
                            tokio::time::sleep_until(deadline).await;
                        }
                    }, if next_flush.is_some() => {}
                    received = rx.recv() => {
                        match received {
                            Ok(hint) if hint.matches(&caller) => {
                                pending = Some(merge_pending(pending, hint));
                            }
                            Ok(_) => {}
                            Err(broadcast::error::RecvError::Lagged(_)) => {
                                // Coalesce lag into a broad structure refetch hint.
                                pending = Some(MissionHintEvent {
                                    revision: revision_counter.load(Ordering::SeqCst),
                                    kind: MissionHintKind::Structure,
                                    thread_ids: Vec::new(),
                                    live_verb: None,
                                    present: None,
                                });
                            }
                            Err(broadcast::error::RecvError::Closed) => return,
                        }
                    }
                }
            }
        });

        ProductSurfaceEventSubscription::new(receiver)
    }
}

fn kind_priority(kind: MissionHintKind) -> u8 {
    match kind {
        MissionHintKind::Activity => 0,
        MissionHintKind::Outcome => 1,
        MissionHintKind::Structure => 2,
        MissionHintKind::Attention => 3,
        MissionHintKind::Present => 4,
    }
}

fn merge_pending(existing: Option<MissionHintEvent>, incoming: RawMissionHint) -> MissionHintEvent {
    match existing {
        None => MissionHintEvent {
            revision: incoming.revision,
            kind: incoming.kind,
            thread_ids: incoming.thread_id.into_iter().collect(),
            live_verb: incoming.live_verb,
            present: incoming.present,
        },
        Some(mut prev) => {
            prev.revision = prev.revision.max(incoming.revision);
            if kind_priority(incoming.kind) >= kind_priority(prev.kind) {
                prev.kind = incoming.kind;
            }
            if let Some(id) = incoming.thread_id
                && prev.thread_ids.len() < MAX_HINT_THREAD_IDS
                && !prev.thread_ids.iter().any(|existing| existing == &id)
            {
                prev.thread_ids.push(id);
            }
            if incoming.live_verb.is_some() {
                prev.live_verb = incoming.live_verb;
            }
            if incoming.present.is_some() {
                prev.present = incoming.present;
            }
            prev
        }
    }
}

/// [`TurnEventSink`] adapter feeding turn lifecycle transitions into [`MissionHintBus`].
pub struct MissionHintTurnEventSink {
    bus: Arc<MissionHintBus>,
}

impl MissionHintTurnEventSink {
    pub fn new(bus: Arc<MissionHintBus>) -> Self {
        Self { bus }
    }
}

#[async_trait]
impl TurnEventSink for MissionHintTurnEventSink {
    async fn publish(&self, event: TurnLifecycleEvent) -> Result<(), TurnError> {
        self.bus.notify_turn_event(&event);
        Ok(())
    }
}

/// [`TurnCompletedListener`] adapter clearing live verbs and emitting structure hints.
pub struct MissionHintTurnCompletedListener {
    bus: Arc<MissionHintBus>,
}

impl MissionHintTurnCompletedListener {
    pub fn new(bus: Arc<MissionHintBus>) -> Self {
        Self { bus }
    }

    /// However it ended, the thread rests now.
    fn turn_ended(&self, thread: &ThreadRecord) {
        let id = thread.thread_id.as_str().to_string();
        self.bus.clear_live_verb(&id);
        self.bus.notify_kind(
            thread.scope.tenant_id.clone(),
            Some(thread.scope.user_id.clone()),
            MissionHintKind::Structure,
            Some(id),
        );
    }
}

impl TurnCompletedListener for MissionHintTurnCompletedListener {
    fn turn_completed(&self, thread: &ThreadRecord) {
        self.turn_ended(thread);
    }

    fn turn_stopped(&self, thread: &ThreadRecord) {
        self.turn_ended(thread);
    }

    fn busy(&self, _thread_id: &ironclaw_host_api::ids::ThreadId) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn turn_event(kind: TurnEventKind) -> TurnLifecycleEvent {
        let scope = ironclaw_turns::TurnScope::new(
            TenantId::new("t1").unwrap(),
            None,
            None,
            ironclaw_host_api::ids::ThreadId::new("th-1").unwrap(),
        );
        TurnLifecycleEvent {
            cursor: ironclaw_turns::EventCursor(1),
            scope,
            occurred_at: None,
            owner_user_id: Some(UserId::new("u1").unwrap()),
            run_id: ironclaw_turns::TurnRunId::new(),
            status: ironclaw_turns::TurnStatus::Running,
            kind,
            blocked_gate: None,
            sanitized_reason: None,
            retryable: None,
            detail: None,
        }
    }

    /// An approved command ran, and its agent was said to be thinking.
    #[tokio::test(start_paused = true)]
    async fn a_turn_let_go_on_takes_the_step_it_was_held_at() {
        let bus = MissionHintBus::new();
        let says = || bus.live_verb("th-1").unwrap().0;
        bus.notify_turn_event(&turn_event(TurnEventKind::Submitted));
        assert_eq!(says(), "Starting");
        bus.notify_turn_event(&turn_event(TurnEventKind::RunnerClaimed));
        assert_eq!(says(), "Thinking");
        let tenant = TenantId::new("t1").unwrap();
        bus.notify_activity(tenant, None, "th-1".into(), "Running cargo test");
        bus.notify_turn_event(&turn_event(TurnEventKind::Blocked));
        assert_eq!(says(), "Waiting");
        bus.notify_turn_event(&turn_event(TurnEventKind::Resumed));
        bus.notify_turn_event(&turn_event(TurnEventKind::RunnerClaimed));
        assert_eq!(says(), "Running cargo test");
    }

    #[tokio::test(start_paused = true)]
    async fn what_a_thread_does_is_told_once_a_second_and_the_newest_words_arrive() {
        let bus = MissionHintBus::new();
        let mut told = bus.sender.subscribe();
        let does = |verb: &str| {
            let tenant = TenantId::new("t1").unwrap();
            let user = UserId::new("u1").unwrap();
            bus.notify_activity(tenant, Some(user), "th-1".into(), verb);
        };
        let mut next = async |within: Duration| {
            let hint = tokio::time::timeout(within, told.recv()).await;
            hint.ok().map(|hint| {
                let verb = hint.unwrap().live_verb.unwrap();
                (verb.verb, verb.activity_seq)
            })
        };
        let soon = Duration::from_millis(100);

        does("Running cargo test");
        assert_eq!(next(soon).await, Some(("Running cargo test".into(), 1)));
        // The same words again are no news.
        does("Running cargo test");
        does("Reading one.md");
        does("Reading two.md");
        assert_eq!(bus.live_verb("th-1"), Some(("Reading two.md".into(), 3)));
        assert_eq!(next(soon).await, None, "a second has not gone by");
        let two = Some(("Reading two.md".into(), 3));
        assert_eq!(next(ACTIVITY_RATE_LIMIT).await, two);
        assert_eq!(next(ACTIVITY_RATE_LIMIT * 2).await, None);

        // Words held back when the turn ends are not told any more.
        does("Reading three.md");
        assert_eq!(next(soon).await, Some(("Reading three.md".into(), 4)));
        does("Reading four.md");
        bus.clear_live_verb("th-1");
        assert_eq!(next(ACTIVITY_RATE_LIMIT * 2).await, None);
        assert_eq!(bus.live_verb("th-1"), None);
    }
}
