//! Caller-scoped Mission Control hints (`GET /api/webchat/v2/mission/events`)
//! and ephemeral in-memory live verbs for working threads.
//!
//! Mirrors [`crate::inbox_hints::InboxHintBus`] with typed [`MissionHintEvent`]
//! frames (`structure`, `attention`, `outcome`, `activity`, `present`), a
//! monotonically increasing `revision` so clients detect gaps and refetch, and
//! a rate-limited (1/sec/thread) in-memory cache of what each thread does and
//! how far its plan is, which never touches the database.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, PoisonError};
use std::time::Duration;

use ironclaw_host_api::ids::{TenantId, UserId};
use ironclaw_orchestrator::engine::TurnCompletedListener;
use ironclaw_orchestrator::model::{ThreadRecord, now_ms};
use ironclaw_product_contracts::app_settings::AppSettingsAsk;
use ironclaw_product_contracts::mission::{
    GardenPlace, LookedAt, MissionHintEvent, MissionHintKind, MissionLiveVerb,
    MissionPresentDirective, WorkPlan, WorkPulse,
};
use ironclaw_product_contracts::surface::{
    ProductSurfaceCaller, ProductSurfaceEventSubscription, ProductSurfaceStreamResponse,
};
use ironclaw_turns::{TurnBlockedGateKind, TurnEventKind, TurnLifecycleEvent};
use tokio::sync::{broadcast, mpsc};
use tokio::time::Instant;

use crate::app_settings::AppAsks;

const BUS_CAPACITY: usize = 256;
pub const DEFAULT_COALESCE_WINDOW: Duration = Duration::from_millis(250);
const ACTIVITY_RATE_LIMIT: Duration = Duration::from_secs(1);
/// An agent that goes on with the same is told of this often, so that its
/// silence means something.
const STILL_THERE: Duration = Duration::from_secs(60);
/// So many calls in a row that are only so few different ones, and an agent
/// goes in circles.
const CIRCLE_CALLS: usize = 12;
const CIRCLE_OF: usize = 3;
/// Calls under way at once that are told apart.
const CALLS_SEEN: usize = 32;
const MAX_HINT_THREAD_IDS: usize = 16;
/// Most threads whose doing one frame carries besides the newest.
const MAX_HINT_VERBS: usize = 64;
const MAX_LIVE_VERBS: usize = 2_048;
const MAX_VERB_CHARS: usize = 96;
/// How long after they turned to Nova "this" still is what the person had
/// before them then.
const LOOKED_AT_MS: i64 = 30 * 60 * 1000;
/// Most people whose place is remembered; past it all begin anew.
const MAX_PLACES: usize = 1_024;
/// Longer than any id: a place that says so is none.
const MAX_ID_BYTES: usize = 256;
const STARTING: &str = "Starting";
const WORKING: &str = "Working";

/// A call an agent makes, for telling one that goes in circles.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentCall {
    /// Of this very call: it is told of several times while it runs.
    pub id: String,
    pub kind: AgentCallKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentCallKind {
    /// It writes or edits: what it then does again it does for a reason.
    Changes,
    /// Anything else, by what exactly it asks for.
    Asks(u64),
}

/// When something happened, by a clock that stands still while the computer
/// sleeps: an agent that slept with it all night was not silent.
#[derive(Debug, Clone, Copy)]
struct Moment {
    wall: i64,
    at: Instant,
}

/// Two clocks read one after the other differ by less.
const CLOCKS_APART_MS: i64 = 5_000;

impl Moment {
    fn now() -> Self {
        Self {
            wall: now_ms(),
            at: Instant::now(),
        }
    }

    /// In milliseconds, as the apps' own clocks have it: the time slept since
    /// is left out.
    fn shown(&self) -> i64 {
        self.shown_at(now_ms(), self.at.elapsed())
    }

    fn shown_at(&self, now: i64, awake: Duration) -> i64 {
        let awake = i64::try_from(awake.as_millis()).unwrap_or(i64::MAX);
        let slept = now.saturating_sub(self.wall).saturating_sub(awake);
        match slept > CLOCKS_APART_MS {
            true => self.wall + slept,
            false => self.wall,
        }
    }
}

#[derive(Debug, Clone)]
struct LiveVerbEntry {
    verb: String,
    /// When anything last came from it.
    heard: Moment,
    /// Its last calls since something changed, and the ids they had.
    calls: VecDeque<u64>,
    seen: VecDeque<String>,
    again: u32,
    /// The steps its agent set itself this turn, and when the one under way
    /// was begun.
    plan: Option<WorkPlan>,
    step: Option<Moment>,
    activity_seq: u64,
    emitted_at: Instant,
    /// The newest words came too soon after the last that were sent, and go
    /// out when their second is over.
    held_back: bool,
    /// What it was about to do when it had to wait.
    held_at: Option<String>,
}

impl LiveVerbEntry {
    fn new(now: Instant) -> Self {
        Self {
            verb: WORKING.into(),
            heard: Moment::now(),
            calls: VecDeque::new(),
            seen: VecDeque::new(),
            again: 0,
            plan: None,
            step: None,
            activity_seq: 1,
            emitted_at: now,
            held_back: false,
            held_at: None,
        }
    }

    fn pulse(&self) -> WorkPulse {
        WorkPulse {
            heard_at: self.heard.shown(),
            again: self.again,
        }
    }

    fn plan(&self) -> Option<WorkPlan> {
        let mut plan = self.plan.clone()?;
        plan.since = self.step.map(|step| step.shown());
        Some(plan)
    }

    /// Something changed: what it does again now is not the same any more.
    fn moved_on(&mut self) {
        self.calls.clear();
        self.again = 0;
    }

    /// `calls` in the order they were made; those up to the last one known
    /// were told of before.
    fn makes_all(&mut self, calls: &[AgentCall]) {
        let known = calls.iter().rposition(|call| self.seen.contains(&call.id));
        for call in &calls[known.map_or(0, |at| at + 1)..] {
            self.makes(call);
        }
    }

    fn makes(&mut self, call: &AgentCall) {
        push_bounded(&mut self.seen, call.id.clone(), CALLS_SEEN);
        let AgentCallKind::Asks(what) = call.kind else {
            self.moved_on();
            return;
        };
        push_bounded(&mut self.calls, what, CIRCLE_CALLS);
        let different: HashSet<&u64> = self.calls.iter().collect();
        self.again = match (self.calls.len(), different.len(), self.again) {
            (CIRCLE_CALLS, ..=CIRCLE_OF, 0) => CIRCLE_CALLS as u32,
            (CIRCLE_CALLS, ..=CIRCLE_OF, again) => again.saturating_add(1),
            _ => 0,
        };
    }
}

fn push_bounded<T>(list: &mut VecDeque<T>, one: T, most: usize) {
    if list.len() >= most {
        list.pop_front();
    }
    list.push_back(one);
}

#[derive(Debug, Clone)]
struct RawMissionHint {
    /// `None`: whoever listens on this computer.
    tenant_id: Option<TenantId>,
    user_id: Option<UserId>,
    revision: u64,
    kind: MissionHintKind,
    thread_id: Option<String>,
    live_verb: Option<MissionLiveVerb>,
    present: Option<MissionPresentDirective>,
    app_settings: Option<AppSettingsAsk>,
}

impl RawMissionHint {
    fn matches(&self, caller: &ProductSurfaceCaller) -> bool {
        let tenant = self.tenant_id.as_ref();
        if tenant.is_some_and(|tenant| *tenant != caller.tenant_id) {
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
    /// What each person had before them as they turned to Nova.
    places: Arc<StdMutex<HashMap<(TenantId, UserId), LookedAt>>>,
    app_asks: AppAsks,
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
            places: Arc::new(StdMutex::new(HashMap::new())),
            app_asks: AppAsks::default(),
        }
    }

    /// `caller` turned to Nova from `place` at `now`.
    pub fn turned_to_nova(&self, caller: &ProductSurfaceCaller, place: GardenPlace, now: i64) {
        let who = (caller.tenant_id.clone(), caller.user_id.clone());
        let mut places = self.places.lock().unwrap_or_else(PoisonError::into_inner);
        let named = place.profile_id.is_some() || place.thread_id.is_some();
        let ids = [&place.profile_id, &place.thread_id, &place.computer];
        let fits = ids.into_iter().flatten().all(|id| id.len() <= MAX_ID_BYTES);
        if !named || !fits {
            places.remove(&who);
            return;
        }
        if places.len() >= MAX_PLACES && !places.contains_key(&who) {
            places.clear();
        }
        places.insert(who, LookedAt { place, at: now });
    }

    /// What `caller` had before them as they last turned to Nova, while it is
    /// not too long ago to be what they mean.
    pub fn looked_at(&self, caller: &ProductSurfaceCaller, now: i64) -> Option<LookedAt> {
        let who = (caller.tenant_id.clone(), caller.user_id.clone());
        let places = self.places.lock().unwrap_or_else(PoisonError::into_inner);
        let held = places.get(&who)?;
        (now - held.at < LOOKED_AT_MS).then(|| held.clone())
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

    /// How far the turn `thread_id` is in is, if its agent made a plan.
    pub fn live_plan(&self, thread_id: &str) -> Option<WorkPlan> {
        self.verbs().get(thread_id)?.plan()
    }

    /// What tells whether the turn `thread_id` is in goes on or hangs.
    pub fn live_pulse(&self, thread_id: &str) -> Option<WorkPulse> {
        self.verbs().get(thread_id).map(LiveVerbEntry::pulse)
    }

    /// Remove a thread's ephemeral live verb and plan when its turn ends.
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
            tenant_id: Some(tenant_id),
            user_id,
            revision,
            kind,
            thread_id,
            live_verb: None,
            present: None,
            app_settings: None,
        });
        revision
    }

    /// Something of the whole computer changed: what `kind` names is read
    /// anew by every app on it. Says nothing of anybody's work.
    pub fn notify_everybody(&self, kind: MissionHintKind) -> u64 {
        let revision = self.next_revision();
        self.send_raw(RawMissionHint {
            tenant_id: None,
            user_id: None,
            revision,
            kind,
            thread_id: None,
            live_verb: None,
            present: None,
            app_settings: None,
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
        self.notify_doing(tenant_id, user_id, thread_id, Some(verb.as_ref()), &[]);
    }

    /// [`Self::notify_activity`], with the calls it made, in order (those told
    /// of before may be among them). No words: it is between two things, and
    /// the last ones stand.
    pub fn notify_doing(
        &self,
        tenant_id: TenantId,
        user_id: Option<UserId>,
        thread_id: String,
        verb: Option<&str>,
        calls: &[AgentCall],
    ) {
        let clean = verb.map(truncate_verb).filter(|verb| !verb.is_empty());
        if clean.is_none() && self.live_verb(&thread_id).is_none() {
            return;
        }
        self.tell(tenant_id, user_id, thread_id, |entry| {
            let was = entry.again;
            entry.makes_all(calls);
            let mut news = (was == 0) != (entry.again == 0);
            if let Some(clean) = clean {
                news |= entry.verb != clean;
                entry.verb = clean;
            }
            news
        });
    }

    /// Something came from `thread_id` that is no news by itself; nothing
    /// for one that is not at work.
    pub fn heard(&self, tenant_id: &TenantId, user_id: Option<&UserId>, thread_id: &str) {
        let due = {
            let mut map = self.verbs();
            let Some(entry) = map.get_mut(thread_id) else {
                return;
            };
            entry.heard = Moment::now();
            !entry.held_back && entry.emitted_at.elapsed() >= STILL_THERE
        };
        if due {
            self.send_activity(tenant_id.clone(), user_id.cloned(), thread_id.to_string());
        }
    }

    /// Record the plan `thread_id` works by, in memory, and tell the apps as
    /// [`Self::notify_activity`] does. `None`: it has none any more.
    pub fn notify_plan(
        &self,
        tenant_id: TenantId,
        user_id: Option<UserId>,
        thread_id: String,
        plan: Option<WorkPlan>,
    ) {
        if plan.is_none() && self.live_plan(&thread_id).is_none() {
            return;
        }
        self.tell(tenant_id, user_id, thread_id, |entry| {
            // When its step began is kept beside it.
            let plan = plan.map(|plan| WorkPlan {
                since: None,
                ..plan
            });
            if entry.plan == plan {
                return false;
            }
            // An agent sends its whole list each time: the step it is still
            // at was not begun anew.
            let step = |plan: &Option<WorkPlan>| plan.as_ref().and_then(|p| p.now.clone());
            let now = step(&plan);
            if now.is_none() || now != step(&entry.plan) {
                entry.step = now.map(|_| Moment::now());
            }
            entry.moved_on();
            entry.plan = plan;
            true
        });
    }

    /// Change what is held of `thread_id`, and tell the apps where `change`
    /// says there is news.
    fn tell(
        &self,
        tenant_id: TenantId,
        user_id: Option<UserId>,
        thread_id: String,
        change: impl FnOnce(&mut LiveVerbEntry) -> bool,
    ) {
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
                Some(entry) => {
                    entry.heard = Moment::now();
                    if change(entry) {
                        entry.activity_seq = entry.activity_seq.saturating_add(1);
                    } else if now.duration_since(entry.emitted_at) < STILL_THERE {
                        return;
                    }
                    if entry.held_back {
                        return;
                    }
                    let since = now.duration_since(entry.emitted_at);
                    entry.held_back = since < ACTIVITY_RATE_LIMIT;
                    ACTIVITY_RATE_LIMIT.saturating_sub(since)
                }
                None => {
                    let mut entry = LiveVerbEntry::new(now);
                    change(&mut entry);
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
            return Some(step.unwrap_or_else(|| WORKING.into()));
        }
        let begins = entry.is_none_or(|entry| entry.verb == STARTING);
        begins.then(|| "Thinking".into())
    }

    /// Send the words held for `thread_id`; nothing once its turn is over.
    fn send_activity(&self, tenant_id: TenantId, user_id: Option<UserId>, thread_id: String) {
        let live_verb = {
            let mut map = self.verbs();
            let Some(entry) = map.get_mut(&thread_id) else {
                return;
            };
            entry.held_back = false;
            entry.emitted_at = Instant::now();
            MissionLiveVerb {
                thread_id: thread_id.clone(),
                verb: entry.verb.clone(),
                activity_seq: entry.activity_seq,
                plan: entry.plan(),
                pulse: Some(entry.pulse()),
            }
        };
        let revision = self.next_revision();
        self.send_raw(RawMissionHint {
            tenant_id: Some(tenant_id),
            user_id,
            revision,
            kind: MissionHintKind::Activity,
            thread_id: Some(thread_id),
            live_verb: Some(live_verb),
            present: None,
            app_settings: None,
        });
    }

    pub(crate) fn app_asks(&self) -> &AppAsks {
        &self.app_asks
    }

    /// Put a question about its own preferences to `caller`'s app. As an
    /// activity without a thread it is nothing to an app that cannot answer.
    pub(crate) fn notify_app_settings(&self, caller: &ProductSurfaceCaller, ask: AppSettingsAsk) {
        self.send_raw(RawMissionHint {
            tenant_id: Some(caller.tenant_id.clone()),
            user_id: Some(caller.user_id.clone()),
            revision: self.next_revision(),
            kind: MissionHintKind::Activity,
            thread_id: None,
            live_verb: None,
            present: None,
            app_settings: Some(ask),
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
            tenant_id: Some(caller.tenant_id.clone()),
            user_id: Some(caller.user_id.clone()),
            revision,
            kind: MissionHintKind::Present,
            thread_id: directive.thread_id.clone(),
            live_verb: None,
            present: Some(directive),
            app_settings: None,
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
                let immediate = pending.as_ref().is_some_and(|e| {
                    matches!(e.kind, MissionHintKind::Present) || e.app_settings.is_some()
                });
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
                                    from: None,
                                    kind: MissionHintKind::Structure,
                                    thread_ids: Vec::new(),
                                    live_verb: None,
                                    also: Vec::new(),
                                    present: None,
                                    app_settings: None,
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
            from: None,
            kind: incoming.kind,
            thread_ids: incoming.thread_id.into_iter().collect(),
            live_verb: incoming.live_verb,
            also: Vec::new(),
            present: incoming.present,
            app_settings: incoming.app_settings,
        },
        Some(mut prev) => {
            let first = prev.from.unwrap_or(prev.revision).min(incoming.revision);
            prev.revision = prev.revision.max(incoming.revision);
            prev.from = Some(first);
            if kind_priority(incoming.kind) >= kind_priority(prev.kind) {
                prev.kind = incoming.kind;
            }
            if let Some(id) = incoming.thread_id
                && prev.thread_ids.len() < MAX_HINT_THREAD_IDS
                && !prev.thread_ids.iter().any(|existing| existing == &id)
            {
                prev.thread_ids.push(id);
            }
            if let Some(newest) = incoming.live_verb {
                prev.also.extend(prev.live_verb.take());
                prev.also.retain(|v| v.thread_id != newest.thread_id);
                if prev.also.len() > MAX_HINT_VERBS {
                    prev.also.remove(0);
                }
                prev.live_verb = Some(newest);
            }
            if incoming.present.is_some() {
                prev.present = incoming.present;
            }
            if incoming.app_settings.is_some() {
                prev.app_settings = incoming.app_settings;
            }
            prev
        }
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

    fn plan(done: usize, of: usize, at: i64) -> Option<WorkPlan> {
        use ironclaw_host_api::agent_plan::{AgentPlan, PlanEntry, PlanEntryStatus};
        let steps = (0..of).map(|i| {
            let status = match i.cmp(&done) {
                std::cmp::Ordering::Less => PlanEntryStatus::Completed,
                std::cmp::Ordering::Equal => PlanEntryStatus::InProgress,
                std::cmp::Ordering::Greater => PlanEntryStatus::Pending,
            };
            PlanEntry::new(format!("Step {i}"), status)
        });
        let at = chrono::DateTime::from_timestamp_millis(at).unwrap();
        crate::doing::work_plan(&AgentPlan::new(steps, None, at))
    }

    #[tokio::test(start_paused = true)]
    async fn how_far_a_thread_is_goes_with_what_it_does_until_its_turn_ends() {
        let bus = MissionHintBus::new();
        let mut told = bus.sender.subscribe();
        let far = |plan: Option<WorkPlan>| {
            bus.notify_plan(TenantId::new("t1").unwrap(), None, "th-1".into(), plan);
        };
        let held = || bus.live_plan("th-1");
        // Without a plan there is no news in having none.
        far(None);
        assert!(told.try_recv().is_err());
        assert_eq!(bus.live_verb("th-1"), None);

        let before = now_ms();
        far(plan(1, 3, 1_000));
        let hint = told.recv().await.unwrap().live_verb.unwrap();
        assert_eq!((hint.verb.as_str(), &hint.plan), ("Working", &held()));
        let since = held().unwrap().since.unwrap();
        assert!((before..=now_ms()).contains(&since));

        // The same list again is no news, and its step began when it did.
        far(plan(1, 3, 9_000));
        assert_eq!(bus.live_verb("th-1"), Some(("Working".into(), 1)));
        assert_eq!(held().unwrap().since, Some(since));
        // Told what it does, a thread still says how far it is.
        let tenant = TenantId::new("t1").unwrap();
        bus.notify_activity(tenant, None, "th-1".into(), "Running cargo test");
        far(plan(2, 3, 20_000));
        let hint = tokio::time::timeout(ACTIVITY_RATE_LIMIT * 2, told.recv()).await;
        let hint = hint.unwrap().unwrap().live_verb.unwrap();
        assert_eq!(hint.verb, "Running cargo test");
        let plan = hint.plan.unwrap();
        assert_eq!(plan.done, 2);
        assert!(plan.since.unwrap() >= since);

        bus.notify_turn_event(&turn_event(TurnEventKind::Blocked));
        assert!(held().is_some(), "it waits at the step it is at");
        bus.notify_turn_event(&turn_event(TurnEventKind::Completed));
        assert_eq!(held(), None);
    }

    /// Of all that worked within a moment only the last was told, and the
    /// others' revisions were taken for missed ones: the app read the whole
    /// map again.
    #[tokio::test(start_paused = true)]
    async fn many_at_work_at_once_are_each_told_of_in_one_frame() {
        let bus = MissionHintBus::new();
        let user = UserId::new("u1").unwrap();
        let caller = ProductSurfaceCaller::new(TenantId::new("t1").unwrap(), user, None, None);
        let frames = bus.subscribe_for_caller(&caller);
        let before = bus.revision();
        let does = |thread: &str, verb: &str| {
            let (tenant, user) = (caller.tenant_id.clone(), caller.user_id.clone());
            bus.notify_activity(tenant, Some(user), thread.into(), verb);
        };
        let mut seen: Vec<(String, String)> = Vec::new();
        let mut have = before;
        for i in 0..40 {
            does(&format!("th-{i}"), "Thinking");
        }
        while seen.len() < 40 {
            let frame = frames.next().await.unwrap().unwrap();
            let hint: MissionHintEvent = serde_json::from_value(frame.events[0].clone()).unwrap();
            assert_eq!(
                hint.from.unwrap_or(hint.revision),
                have + 1,
                "none is missed"
            );
            have = hint.revision;
            let told = hint.also.into_iter().chain(hint.live_verb);
            seen.extend(told.map(|v| (v.thread_id, v.verb)));
        }
        seen.sort();
        seen.dedup();
        assert_eq!(seen.len(), 40);
    }

    /// Testing, reading and testing again is work; the same two calls a dozen
    /// times with nothing changed is not.
    #[tokio::test(start_paused = true)]
    async fn an_agent_in_circles_is_told_from_one_that_works() {
        let bus = MissionHintBus::new();
        let n = std::cell::Cell::new(0);
        let makes = |kind: AgentCallKind| {
            n.set(n.get() + 1);
            let call = |id: i32| AgentCall {
                id: format!("call-{id}"),
                kind,
            };
            // Each is told of twice while it runs.
            for _ in 0..2 {
                let tenant = TenantId::new("t1").unwrap();
                let words = Some("Running the tests");
                bus.notify_doing(tenant, None, "th-1".into(), words, &[call(n.get())]);
            }
            bus.live_pulse("th-1").unwrap().again
        };
        for round in 0..10 {
            assert_eq!(makes(AgentCallKind::Asks(1)), 0);
            assert_eq!(makes(AgentCallKind::Asks(100 + round)), 0);
        }
        for _ in 0..30 {
            assert_eq!(makes(AgentCallKind::Changes), 0);
            assert_eq!(makes(AgentCallKind::Asks(1)), 0);
        }
        for _ in 0..5 {
            assert_eq!(makes(AgentCallKind::Asks(1)), 0);
            assert_eq!(makes(AgentCallKind::Asks(2)), 0);
        }
        assert_eq!(makes(AgentCallKind::Asks(1)), CIRCLE_CALLS as u32);
        assert_eq!(makes(AgentCallKind::Asks(2)), CIRCLE_CALLS as u32 + 1);
        // A reply brings all its calls each time: what is known counts once.
        let all: Vec<AgentCall> = (1..=n.get() + 2)
            .map(|id| AgentCall {
                id: format!("call-{id}"),
                kind: AgentCallKind::Asks(1),
            })
            .collect();
        for _ in 0..3 {
            let tenant = TenantId::new("t1").unwrap();
            bus.notify_doing(tenant, None, "th-1".into(), None, &all);
        }
        let again = bus.live_pulse("th-1").unwrap().again;
        assert_eq!(again, CIRCLE_CALLS as u32 + 3);
        // A step done, or something else to do, and it gets on again.
        let tenant = TenantId::new("t1").unwrap();
        bus.notify_plan(tenant, None, "th-1".into(), plan(1, 3, 0));
        assert_eq!(bus.live_pulse("th-1").unwrap().again, 0);
    }

    #[test]
    fn a_night_asleep_is_no_silence() {
        let hour = 3_600_000;
        let heard = Moment {
            wall: 1_000,
            at: Instant::now(),
        };
        let awake = Duration::from_secs(60);
        assert_eq!(heard.shown_at(61_000, awake), 1_000);
        // The computer slept eight hours of the time since.
        assert_eq!(heard.shown_at(61_000 + 8 * hour, awake), 1_000 + 8 * hour);
        // A clock that was set back makes nobody heard in the future.
        assert_eq!(heard.shown_at(0, awake), 1_000);
    }

    /// Words that stay the same for long are told again now and then: else an
    /// agent that writes for ten minutes looks like one that hangs.
    #[tokio::test(start_paused = true)]
    async fn an_agent_that_goes_on_with_the_same_is_still_heard() {
        let bus = MissionHintBus::new();
        let mut told = bus.sender.subscribe();
        let (tenant, user) = (TenantId::new("t1").unwrap(), UserId::new("u1").unwrap());
        let heard = || bus.heard(&tenant, Some(&user), "th-1");
        heard();
        assert_eq!(bus.live_pulse("th-1"), None, "nobody is at work there");
        let writes = || {
            bus.notify_activity(
                tenant.clone(),
                Some(user.clone()),
                "th-1".into(),
                "Writing to you",
            );
        };
        writes();
        let first = told.recv().await.unwrap().live_verb.unwrap();
        heard();
        writes();
        assert!(told.try_recv().is_err());
        tokio::time::advance(STILL_THERE).await;
        heard();
        let again = told.recv().await.unwrap().live_verb.unwrap();
        assert_eq!(again.activity_seq, first.activity_seq);
        assert!(again.pulse.unwrap().heard_at >= first.pulse.unwrap().heard_at);
        tokio::time::advance(STILL_THERE).await;
        writes();
        assert!(told.recv().await.unwrap().live_verb.is_some());
    }

    #[test]
    fn where_the_person_came_from_is_their_own_and_soon_over() {
        let bus = MissionHintBus::new();
        let caller = |user: &str| {
            let (tenant, user) = (TenantId::new("t1").unwrap(), UserId::new(user).unwrap());
            ProductSurfaceCaller::new(tenant, user, None, None)
        };
        let at = |id: &str| GardenPlace {
            computer: None,
            profile_id: None,
            thread_id: Some(id.into()),
        };
        bus.turned_to_nova(&caller("u1"), at("th-1"), 1_000);
        assert_eq!(bus.looked_at(&caller("u2"), 1_000), None);
        let held = bus.looked_at(&caller("u1"), 2_000).unwrap();
        assert_eq!((held.place, held.at), (at("th-1"), 1_000));
        assert_eq!(bus.looked_at(&caller("u1"), 1_000 + LOOKED_AT_MS), None);
        bus.turned_to_nova(&caller("u1"), at(&"x".repeat(MAX_ID_BYTES + 1)), 1_000);
        assert_eq!(bus.looked_at(&caller("u1"), 2_000), None);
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
