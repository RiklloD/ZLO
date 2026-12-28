// arch-exempt: large_file, only the hooks into scripts/ (state, stop, boot, turn end); the engine awaits a split by area, plan #25
//! The process-wide orchestration engine. It owns every orchestrated thread:
//! turn admission for automatic turns, the delegation tree, the durable
//! queue, forks and merge-back, Stop propagation, restart continuation and
//! usage-limit resume. Side effects run on a 2-second tick plus the turn
//! events runtimes report through [`TurnEventSink`].
//!
//! Admission rule for automatic turns (queue drains, result deliveries,
//! handoffs, continuations): the thread must be idle and not held, checked
//! under the dispatch lock that Stop also takes, so an automatic turn can
//! never slip in between a user's Stop and its hold.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex, OnceLock, RwLock, Weak};
use std::time::Duration;

use async_trait::async_trait;
use ironclaw_host_api::ids::ThreadId;
use serde_json::{Value, json};
use tokio::sync::{Mutex, Notify};

pub mod cli_maintenance;
pub mod cloud_access;

use crate::error::OrchestratorError;
use crate::handoff;
use crate::model::*;
use crate::profiles::ProfileOwner;
use crate::runtime::*;
use crate::store::{Store, TaskPatch};

pub(crate) type Result<T> = std::result::Result<T, OrchestratorError>;

/// Grace before an unanswered cancel is finalized without its terminal event.
pub(crate) const CANCEL_GRACE_MS: i64 = 20_000;
pub(crate) const HISTORY_LIMIT: usize = 2_000;

/// Who is calling an engine operation: the thread the call comes from and
/// the authenticated scope it acts as.
#[derive(Debug, Clone, PartialEq)]
pub struct CallContext {
    pub thread_id: ThreadId,
    pub scope: ThreadScope,
    /// The caller thread's current route, inherited by delegated children.
    pub provider: Option<String>,
    pub model: Option<String>,
    /// The caller's run, when the call comes from a turn (a model's
    /// `t3_delegate`): a delegated task records it as its anchor.
    pub run_id: Option<String>,
    /// The calling run was started with nobody present (a trigger fire, an
    /// unbound run: the host's own mark, `crate::unattended` for the
    /// engine's). What it delegates, sends or queues runs unattended too.
    pub unattended: bool,
}

impl CallContext {
    /// A call made as `thread` (its owner's scope and current route) from
    /// its run `run_id`; the engine adds its own unattended marks.
    pub fn as_thread(thread: &ThreadRecord, run_id: Option<String>) -> Self {
        Self {
            thread_id: thread.thread_id.clone(),
            scope: thread.scope.clone(),
            provider: thread.provider.clone(),
            model: thread.model.clone(),
            run_id,
            unattended: false,
        }
    }
}

/// How [`Engine::deliver_inner`] starts a turn.
#[derive(Debug, Clone)]
struct TurnStart {
    /// Long-term memory recalls for it and captures it (the person's words).
    remember: bool,
    /// An unattended run asked for it (`crate::unattended`).
    unattended: bool,
    /// A schedule's fire: the computer-use reads its schedule declared
    /// (`crate::schedule_reads`).
    declared_reads: crate::unattended::DeclaredReads,
}

pub struct Engine {
    pub(crate) store: Store,
    runtimes: RwLock<HashMap<RuntimeId, Arc<dyn TurnRuntime>>>,
    pub(crate) default_runtime: RuntimeId,
    /// Serializes "check hold + idle → start turn" against Stop / cancel.
    /// Held across a runtime's `start_turn`, which for IronClaw's own loop
    /// commits to the process journal and waits for its observers: a turn
    /// event sink callback (run from those observers) must never wait on it.
    pub(crate) dispatch: Mutex<()>,
    /// Serializes a goal check's launch (taken inside `dispatch`) against
    /// the cancel a turn start makes, without the turn start waiting on
    /// `dispatch`.
    pub(crate) goal_check_gate: Mutex<()>,
    waiters: StdMutex<HashMap<TaskId, TaskWaiter>>,
    pub(crate) enforced: StdMutex<HashMap<TaskId, Millis>>,
    /// Threads whose automatic wake failed lately (t3code's back-off).
    pub(crate) wake_backoff: crate::wake_backoff::WakeBackoff,
    pub(crate) instance_id: String,
    pub(crate) started_at: Millis,
    started: AtomicBool,
    booted: AtomicBool,
    pub(crate) shutting_down: AtomicBool,
    /// Schedule grammar for `t3_schedule`, plugged in by the host.
    pub(crate) schedule_planner: OnceLock<Arc<dyn crate::schedules::SchedulePlanner>>,
    /// The computer-use catalog a schedule's declared reads are checked
    /// against, plugged in by the host (`crate::schedule_reads`).
    pub(crate) declared_read_check: OnceLock<Arc<dyn crate::schedule_reads::DeclaredReadCheck>>,
    /// Loopback base of the webhook route, known once the gateway is bound.
    pub(crate) webhook_base: OnceLock<String>,
    /// SOUL.md, folder and skills of a thread's profile for CLI turns.
    pub(crate) profile_context: OnceLock<Arc<dyn ProfileContextSource>>,
    /// Long-term memory for CLI turns (recall in, capture out).
    pub(crate) turn_memory: crate::turn_memory::TurnMemoryHooks,
    /// Told after every completed turn (thread titles), plugged in by the host.
    turn_listener: OnceLock<Arc<dyn TurnCompletedListener>>,
    /// Runs goal checks (`crate::goal_checks`), plugged in by the host.
    pub(crate) goal_check_runner: OnceLock<Arc<dyn crate::goal_checks::GoalCheckRunner>>,
    /// Goal check executions in flight, cancelled on Stop, turn start, shutdown.
    pub(crate) goal_check_tasks: StdMutex<crate::goal_checks::GoalCheckTasks>,
    /// This engine, for work spawned off the tick (goal check runs).
    pub(crate) me: Weak<Self>,
    /// Worktree isolation's command runner and folder, plugged in by the host.
    pub(crate) worktree_host: OnceLock<crate::worktree::WorktreeHost>,
    /// Worktree owners a lifecycle step holds; turn admission skips them.
    pub(crate) worktree_ops: StdMutex<std::collections::HashSet<ThreadId>>,
    /// Children whose owed settles are being paid (`crate::child_settle`).
    pub(crate) child_settle_drains: StdMutex<std::collections::HashSet<ThreadId>>,
    /// Child settles retried from memory, per child, in turn order.
    pub(crate) child_settle_retries: crate::child_settle::SettleRetries,
    /// Child turn ends being recorded and settled; the sweep skips them.
    pub(crate) turn_ends_in_flight: crate::child_settle::TurnEndsInFlight,
    /// Checkouts a merge is writing into; turn admission skips their folders.
    pub(crate) reserved_dirs: StdMutex<std::collections::HashSet<std::path::PathBuf>>,
    /// One merge at a time per target checkout.
    pub(crate) checkout_locks: StdMutex<HashMap<std::path::PathBuf, Arc<Mutex<()>>>>,
    /// More listeners told after every completed turn (history indexing).
    extra_turn_listeners: StdMutex<Vec<Arc<dyn TurnCompletedListener>>>,
    /// Last-turn checkpoints of thread repositories (`crate::repo`).
    pub(crate) git_checkpoints: crate::repo::Checkpoints,
    /// The code running turns work on (`crate::code_changes`).
    pub(crate) code_watch: crate::code_changes::CodeWatches,
    /// Operator consoles of threads (`crate::console`).
    pub(crate) consoles: crate::console::Consoles,
    /// Programs agents and automations run (`crate::scripts`).
    pub(crate) scripts: crate::scripts::Scripts,
    /// Games under development on this computer (`crate::games`).
    pub(crate) games: std::sync::OnceLock<Arc<dyn ironclaw_product_contracts::games::GameBridge>>,
    /// Linked environments (`crate::peer`), plugged in by the host.
    pub(crate) peer_links: OnceLock<Arc<dyn ironclaw_product_contracts::peer::PeerLinkService>>,
    /// Which computer does what (`crate::device_roles`), plugged in by the
    /// host.
    pub(crate) device_roles:
        OnceLock<Arc<dyn ironclaw_product_contracts::device_roles::DeviceRolesService>>,
    /// Mission Control (`crate::mission_desk`), plugged in by the host.
    pub(crate) mission_desk: OnceLock<Arc<dyn crate::mission_desk::MissionDesk>>,
    /// Which efforts the agent programs' models take (`crate::efforts`).
    pub(crate) listed_efforts: StdMutex<HashMap<RuntimeId, crate::efforts::Listed>>,
    /// When the desk last looked at the linked computers unasked.
    pub(crate) looked_around: std::sync::atomic::AtomicI64,
    /// Which linked environments answered lately (`crate::linked_machines`).
    pub(crate) peer_liveness: crate::linked_machines::Liveness,
    /// Where answered secrets go (`crate::agent_requests`), plugged in by the host.
    pub(crate) secret_vault: OnceLock<Arc<dyn crate::agent_requests::SecretVault>>,
    /// Tool calls waiting on an agent request, woken when it is answered.
    pub(crate) request_waiters: StdMutex<HashMap<String, Arc<Notify>>>,
    /// One admission path per thread (`crate::admission`).
    pub(crate) admission: crate::admission::AdmissionLocks,
    /// Runs nobody started by hand (`crate::unattended`).
    pub(crate) unattended: Arc<crate::unattended::UnattendedRuns>,
    /// Finds runtimes installed after boot, plugged in by the host.
    runtime_discovery: OnceLock<Arc<dyn RuntimeDiscovery>>,
    /// Keeps the host's coding-agent CLIs current, plugged in by the host.
    cli_maintenance: OnceLock<Arc<dyn cli_maintenance::CliMaintenance>>,
    cloud_access: OnceLock<Arc<dyn cloud_access::CloudAccess>>,
    /// Runtimes whose program is being replaced, with how many holds each
    /// has ([`Engine::hold_runtimes`]): no new turn starts on them.
    runtime_holds: StdMutex<HashMap<RuntimeId, usize>>,
}

/// Looks again for runtimes the host can run (coding-agent CLIs installed
/// after the backend started) and registers the ones not registered yet.
/// Never replaces a registered runtime: its live turns and sessions stay
/// with it. One that a backend restart would replace is reported instead.
#[async_trait::async_trait]
pub trait RuntimeDiscovery: Send + Sync {
    /// Register what is new on `engine`.
    async fn discover(&self, engine: &Arc<Engine>) -> DiscoveryReport;
}

/// What one look for runtimes found.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct DiscoveryReport {
    /// Runtimes registered by this look.
    pub added: usize,
    /// Runtime ids that a newer program now on this host would replace,
    /// once the backend restarts (Antigravity's legacy runtime, once its
    /// CLI is installed).
    pub restart_needed: Vec<String>,
}

/// Work the host runs after a thread's turn completes. Called on the
/// journal observer's path: an implementation spawns its work and returns.
pub trait TurnCompletedListener: Send + Sync {
    fn turn_completed(&self, thread: &ThreadRecord);
    /// The turn ended any other way: it failed, or somebody stopped it. A
    /// turn a restart cut is not over: it goes on by itself.
    fn turn_stopped(&self, _thread: &ThreadRecord) {}
    /// What is known of one of `owner`'s profiles changed without a turn.
    fn profile_changed(&self, _owner: &ProfileOwner, _profile: &ProfileId) {}
    /// The computer Nova runs on, another one, was heard from.
    fn nova_answers(&self) {}
    /// Work for `thread` is still running (a client keeps watching it).
    fn busy(&self, thread: &ThreadId) -> bool;
}

impl Engine {
    /// Open the engine over the deployment's shared libSQL runtime.
    pub async fn open_libsql(
        db: Arc<ironclaw_libsql_runtime::LibSqlRuntime>,
        default_runtime: &str,
    ) -> Result<Arc<Self>> {
        Self::open(Store::new(db), RuntimeId::new(default_runtime)?).await
    }

    /// Open the engine over `store`, creating tables and importing legacy
    /// threads on first run.
    pub async fn open(store: Store, default_runtime: RuntimeId) -> Result<Arc<Self>> {
        let imported = store.migrate(&default_runtime).await?;
        if imported > 0 {
            tracing::debug!(imported, "orchestrator imported legacy threads");
        }
        // Marks of runs nobody started by hand, before anything recovers.
        let unattended = Arc::new(crate::unattended::UnattendedRuns::restore(
            store.unattended_marks().await?,
        ));
        let started_at = now_ms();
        Ok(Arc::new_cyclic(|me| Self {
            store,
            runtimes: RwLock::new(HashMap::new()),
            default_runtime,
            dispatch: Mutex::new(()),
            goal_check_gate: Mutex::new(()),
            waiters: StdMutex::new(HashMap::new()),
            enforced: StdMutex::new(HashMap::new()),
            wake_backoff: Default::default(),
            instance_id: format!("{}-{started_at}", std::process::id()),
            started_at,
            started: AtomicBool::new(false),
            booted: AtomicBool::new(false),
            shutting_down: AtomicBool::new(false),
            mission_desk: OnceLock::new(),
            device_roles: OnceLock::new(),
            looked_around: Default::default(),
            schedule_planner: OnceLock::new(),
            declared_read_check: OnceLock::new(),
            webhook_base: OnceLock::new(),
            profile_context: OnceLock::new(),
            turn_memory: Default::default(),
            turn_listener: OnceLock::new(),
            goal_check_runner: OnceLock::new(),
            goal_check_tasks: StdMutex::new(HashMap::new()),
            me: me.clone(),
            worktree_host: OnceLock::new(),
            listed_efforts: StdMutex::new(HashMap::new()),
            worktree_ops: StdMutex::new(std::collections::HashSet::new()),
            child_settle_drains: StdMutex::new(std::collections::HashSet::new()),
            child_settle_retries: Default::default(),
            turn_ends_in_flight: Default::default(),
            reserved_dirs: StdMutex::new(std::collections::HashSet::new()),
            checkout_locks: StdMutex::new(HashMap::new()),
            extra_turn_listeners: StdMutex::new(Vec::new()),
            git_checkpoints: StdMutex::new(HashMap::new()),
            code_watch: Default::default(),
            consoles: Default::default(),
            scripts: Default::default(),
            games: Default::default(),
            peer_links: OnceLock::new(),
            peer_liveness: Default::default(),
            secret_vault: OnceLock::new(),
            runtime_discovery: OnceLock::new(),
            cli_maintenance: OnceLock::new(),
            cloud_access: OnceLock::new(),
            runtime_holds: StdMutex::new(HashMap::new()),
            request_waiters: StdMutex::new(HashMap::new()),
            admission: StdMutex::new(HashMap::new()),
            unattended,
        }))
    }

    /// Which runs nobody started by hand (an orchestrator schedule's turn and
    /// what it delegates), for hosts that keep computer use from them.
    pub fn unattended_runs(&self) -> Arc<crate::unattended::UnattendedRuns> {
        Arc::clone(&self.unattended)
    }

    /// Enable `t3_schedule` with the host's schedule grammar (first call wins).
    pub fn set_schedule_planner(&self, planner: Arc<dyn crate::schedules::SchedulePlanner>) {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "first call wins by contract; a later wiring is ignored"
        )]
        let _ = self.schedule_planner.set(planner);
    }

    /// Give CLI turns their profile's soul, folder and skills (first call wins).
    pub fn set_profile_context(&self, source: Arc<dyn ProfileContextSource>) {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "first call wins by contract; a later wiring is ignored"
        )]
        let _ = self.profile_context.set(source);
    }

    /// Give CLI turns long-term memory: recalled context in, the completed
    /// exchange out (first call wins).
    pub fn set_turn_memory(&self, memory: Arc<dyn crate::turn_memory::TurnMemory>) {
        self.turn_memory.set(memory);
    }

    /// Hear about every completed turn (first call wins).
    pub fn set_turn_listener(&self, listener: Arc<dyn TurnCompletedListener>) {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "first call wins by contract; a later wiring is ignored"
        )]
        let _ = self.turn_listener.set(listener);
    }

    /// Add a listener told after every completed turn, beside the one
    /// `set_turn_listener` installs.
    pub fn add_turn_listener(&self, listener: Arc<dyn TurnCompletedListener>) {
        if let Ok(mut listeners) = self.extra_turn_listeners.lock() {
            listeners.push(listener);
        }
    }

    /// What the person said holds for work like `thread`; nothing for Nova,
    /// who is told with the state of things.
    pub async fn rules_note(&self, thread: &ThreadRecord) -> Option<String> {
        if thread.host_tools_only() {
            return None;
        }
        let read = async {
            let profile = match &thread.profile_id {
                Some(id) => id.clone(),
                None => ProfileId::new(ironclaw_product_contracts::profiles::DEFAULT_PROFILE_ID)?,
            };
            let owner = ProfileOwner::from(&thread.scope);
            self.store.rules_in(&owner, &profile).await
        };
        match read.await {
            Ok(rules) => crate::rules::rules_note(&rules),
            Err(error) => {
                tracing::debug!(%error, "what holds here not read");
                None // silent-ok: additive context, the turn still runs
            }
        }
    }

    /// The person changed what is known of `profile`, in no turn of it.
    pub fn profile_changed(&self, owner: &ProfileOwner, profile: &ProfileId) {
        for listener in self.turn_listeners() {
            listener.profile_changed(owner, profile);
        }
    }

    /// Everybody who hears how a turn ended, in the order they were added.
    pub(crate) fn turn_listeners(&self) -> Vec<Arc<dyn TurnCompletedListener>> {
        let extra = self
            .extra_turn_listeners
            .lock()
            .map(|l| l.clone())
            .unwrap_or_default(); // silent-ok: a poisoned list only follows a panic elsewhere
        self.turn_listener
            .get()
            .cloned()
            .into_iter()
            .chain(extra)
            .collect()
    }

    /// The turn listener is still working on `thread`.
    pub fn after_turn_busy(&self, thread: &ThreadId) -> bool {
        self.turn_listener.get().is_some_and(|l| l.busy(thread))
    }

    /// The thread's profile as its CLI agent sees it. Additive context: a
    /// failure is logged and the turn runs without it.
    pub(crate) async fn turn_profile(&self, thread_id: &ThreadId) -> Option<TurnProfile> {
        let source = self.profile_context.get()?;
        let profile = match self.store.thread_profile(thread_id).await {
            Ok(profile) => profile?,
            Err(error) => {
                tracing::warn!(%error, "profile lookup failed; turn runs without profile context");
                return None; // silent-ok: the profile context is additive, the turn still runs
            }
        };
        match source.turn_profile(&profile).await {
            Ok(mut context) => {
                // A thread carried from another computer keeps the folder it
                // worked in there when that folder is here too.
                match self.store.arrival_folder(thread_id).await {
                    Ok(Some(folder)) => context.folder = Some(folder.into()),
                    Ok(None) => {}
                    Err(error) => {
                        tracing::warn!(%error, "arrival folder lookup failed; the profile's folder applies");
                    }
                }
                Some(context)
            }
            Err(error) => {
                tracing::warn!(%error, "profile context unavailable; turn runs without it");
                None // silent-ok: the profile context is additive, the turn still runs
            }
        }
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    /// Engine identity, runtimes and settings (for status routes).
    pub async fn status(&self) -> Result<Value> {
        let runtimes: Vec<Value> = self
            .all_runtimes()
            .iter()
            .map(|r| json!({"id": r.id().as_str(), "capabilities": r.capabilities()}))
            .collect();
        Ok(json!({
            "instanceId": self.instance_id, "startedAt": self.started_at,
            "defaultRuntime": self.default_runtime.as_str(), "runtimes": runtimes,
            "settings": self.store.settings().await?,
        }))
    }

    /// Wire what [`Self::rediscover_runtimes`] runs (first call wins).
    pub fn set_runtime_discovery(&self, discovery: Arc<dyn RuntimeDiscovery>) {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "first call wins: the host wires one discovery per process"
        )]
        let _ = self.runtime_discovery.set(discovery);
    }

    /// Register runtimes installed since boot. Without a discovery wired,
    /// nothing is.
    pub async fn rediscover_runtimes(self: &Arc<Self>) -> DiscoveryReport {
        match self.runtime_discovery.get() {
            Some(discovery) => discovery.discover(self).await,
            None => DiscoveryReport::default(),
        }
    }

    /// Register `runtime` unless one with its id is registered already;
    /// returns whether it was added.
    pub fn register_runtime_if_absent(&self, runtime: Arc<dyn TurnRuntime>) -> bool {
        let Ok(mut map) = self.runtimes.write() else {
            return false;
        };
        let id = runtime.id();
        if map.contains_key(&id) {
            return false;
        }
        map.insert(id, runtime);
        true
    }

    /// Register (or replace) a runtime. The engine looks runtimes up by the
    /// `runtime_id` on each thread row.
    pub fn register_runtime(&self, runtime: Arc<dyn TurnRuntime>) {
        if let Ok(mut map) = self.runtimes.write() {
            map.insert(runtime.id(), runtime);
        }
    }

    /// Whether a runtime with this id is registered in this backend.
    pub fn has_runtime(&self, id: &RuntimeId) -> bool {
        self.runtime(id).is_ok()
    }

    pub(crate) fn runtime(&self, id: &RuntimeId) -> Result<Arc<dyn TurnRuntime>> {
        self.runtimes
            .read()
            .ok()
            .and_then(|map| map.get(id).cloned())
            .ok_or_else(|| {
                OrchestratorError::request(
                    "runtime_unavailable",
                    format!("runtime {id} is not running in this backend"),
                )
            })
    }

    pub(crate) fn all_runtimes(&self) -> Vec<Arc<dyn TurnRuntime>> {
        self.runtimes
            .read()
            .map(|m| m.values().cloned().collect())
            .unwrap_or_default()
    }

    /// Start the tick loop once. Holds only a weak reference, so dropping
    /// the last engine handle ends the loop.
    pub fn start(self: &Arc<Self>, period: Duration) {
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            tracing::warn!("orchestrator not started: no tokio runtime");
            return;
        };
        if self.started.swap(true, Ordering::SeqCst) {
            return;
        }
        let weak: Weak<Self> = Arc::downgrade(self);
        // Busy: every `period`. Idle: until the next deadline or write
        // (`crate::tick_pacing`).
        handle.spawn(Self::run_tick_loop(weak, period));
    }

    /// One pass of periodic work. Each step is independent: one failing step
    /// does not starve the others.
    pub async fn tick(&self) {
        self.tick_pass().await;
    }

    /// [`Self::tick`], telling whether any step failed.
    pub(crate) async fn tick_pass(&self) -> bool {
        let mut failed = false;
        if !self.booted.swap(true, Ordering::SeqCst)
            && let Err(error) = self.boot().await
        {
            tracing::warn!(%error, "orchestrator boot recovery failed");
            failed = true;
        }
        // Marks a refused or folded start put back, and writes that failed.
        failed |= !log_step("unattended marks", self.save_unattended().await);
        failed |= !log_step("cancels", self.process_cancels().await);
        failed |= !log_step("schedules", self.fire_schedules().await);
        failed |= !log_step("restarts", self.fire_restarts().await);
        failed |= !log_step("steer recovery", self.recover_all_stranded().await);
        failed |= !log_step("deferred steers", self.deliver_all_deferred_steers().await);
        failed |= !log_step("queues", self.drain_queues().await);
        failed |= !log_step("child settles", self.pay_owed_child_settles().await);
        failed |= !log_step("lost child settles", self.sweep_lost_child_settles().await);
        failed |= !log_step("results", self.deliver_results().await);
        failed |= !log_step("transfers", self.deliver_transfers_now().await);
        failed |= !log_step("usage limits", self.fire_usage_limits().await);
        failed |= !log_step("goal checks", self.run_goal_checks().await);
        failed |= !log_step("remote tasks", self.follow_remote_tasks().await);
        failed |= !log_step("agent requests", self.expire_agent_requests().await);
        self.look_around_when_due();
        failed
    }

    /// Clean quit: hold every thread this instance is running as
    /// `Interrupted` (its queue waits, nothing auto-continues on reopen),
    /// then stop the tick loop. A turn parked on the person's answer is not
    /// cut by the quit, so it is not held: the answer resumes it. Call before
    /// the process interrupts its turns. A crash skips this, so its cut turns
    /// still auto-continue.
    pub async fn prepare_for_shutdown(&self) -> Result<usize> {
        if self.shutting_down.swap(true, Ordering::SeqCst) {
            return Ok(0);
        }
        self.abort_goal_checks();
        // Console commands end with the backend, with their process trees.
        self.consoles.stop_all();
        // So do the scripts of automations; their runs are marked cut at boot.
        self.scripts.stop_all();
        let mine: Vec<_> = self
            .store
            .live_work()
            .await?
            .into_iter()
            .filter(|w| w.instance_id == self.instance_id)
            .collect();
        let mut cut = 0;
        for work in &mine {
            if self.store.is_parked(&work.thread_id).await? {
                continue;
            }
            cut += 1;
            if self.store.hold(&work.thread_id).await?.is_none() {
                self.store
                    .set_hold(&work.thread_id, Some(HoldReason::Interrupted))
                    .await?;
            }
        }
        Ok(cut)
    }

    // ── threads ─────────────────────────────────────────────────────────

    /// Register a thread the engine has not seen (no-op when known).
    pub async fn ensure_thread(
        &self,
        thread_id: &ThreadId,
        scope: &ThreadScope,
        runtime: Option<&RuntimeId>,
    ) -> Result<ThreadRecord> {
        if let Some(existing) = self.store.thread(thread_id).await? {
            return Ok(existing);
        }
        let record = ThreadRecord::new(
            thread_id.clone(),
            scope.clone(),
            runtime
                .cloned()
                .unwrap_or_else(|| self.default_runtime.clone()),
        );
        self.store.ensure_thread(&record).await?;
        self.store
            .thread(thread_id)
            .await?
            .ok_or_else(|| OrchestratorError::Store("thread row vanished after insert".into()))
    }

    /// The thread, if it exists and belongs to `scope`'s tenant and user.
    pub async fn owned_thread(
        &self,
        thread_id: &ThreadId,
        scope: &ThreadScope,
    ) -> Result<ThreadRecord> {
        match self.store.thread(thread_id).await? {
            Some(t) if t.scope.tenant_id == scope.tenant_id && t.scope.user_id == scope.user_id => {
                Ok(t)
            }
            _ => Err(OrchestratorError::not_found(
                "thread_not_found",
                format!("No thread {thread_id} for this user."),
            )),
        }
    }

    /// The thread's transcript; across provider switches when it had any.
    pub(crate) async fn history(&self, thread: &ThreadRecord) -> Result<Vec<HistoryMessage>> {
        // A thread that came from another computer starts with what was
        // said there, so a fork, a provider switch or a trip onward (or
        // back) carries the whole conversation.
        let mut messages = crate::thread_moves::carried_messages(
            &self.store.carried_rows(&thread.thread_id).await?,
        );
        let segments = self.store.segments(&thread.thread_id).await?;
        if !segments.is_empty() {
            messages.extend(self.stitched_history(thread, &segments).await?);
            return Ok(messages);
        }
        let mut own = self
            .runtime(&thread.runtime_id)?
            .history(thread, HISTORY_LIMIT)
            .await?;
        crate::handoff::strip_carried_context(&mut own);
        messages.extend(own);
        Ok(messages)
    }

    /// A user typed into `thread` (through the product surface): lift the
    /// Stop hold and stamp user activity, which supersedes pending
    /// automatic resumes.
    pub async fn on_user_prompt(&self, thread_id: &ThreadId) -> Result<()> {
        self.store.set_hold(thread_id, None).await?;
        self.store.set_last_user(thread_id, now_ms()).await
    }

    /// The person's message into `thread` was taken (a new turn, a steer or
    /// a queued message; not a replayed or refused submit): a settled or
    /// snoozed thread comes back, under Working while the turn runs and in
    /// the inbox once it ends.
    pub async fn on_user_turn_accepted(&self, thread_id: &ThreadId) -> Result<()> {
        self.store.inbox_unpark(thread_id, now_ms()).await
    }

    /// Pending next-message context for `thread` (consumed once). Runtimes
    /// without hidden context injection prepend it to the user's message.
    pub async fn take_next_message_context(&self, thread_id: &ThreadId) -> Result<Option<String>> {
        // A side chat without the news still has what it was made with.
        if let Err(error) = self.catch_up_side_chat(thread_id).await {
            tracing::warn!(%error, "a side chat was not told what its task did since");
        }
        let mut texts = Vec::new();
        for x in self.store.pending_next_message(thread_id).await? {
            if self.store.consume_transfer(&x.id).await?
                && let Some(text) = x.handoff.filter(|t| !t.is_empty())
            {
                texts.push(text);
            }
        }
        Ok((!texts.is_empty()).then(|| texts.join("\n\n")))
    }

    /// The user pressed Stop on `thread`: hold its queue and automatic turns
    /// until the next user message, drop armed resumes, and stop every
    /// delegated task beneath it, finished intermediate children included.
    pub async fn on_user_stop(&self, thread_id: &ThreadId) -> Result<usize> {
        {
            let _guard = self.dispatch.lock().await;
            self.store
                .set_hold(thread_id, Some(HoldReason::Stopped))
                .await?;
            self.store.cancel_armed_recoveries(thread_id).await?;
            self.steers_on_stop(thread_id).await?;
            self.cancel_goal_check(thread_id).await?;
            self.mark_cancel_tree(thread_id, "parent stopped", false)
                .await?;
        }
        self.stop_descendants(thread_id).await
    }

    // ── automatic turn admission ────────────────────────────────────────

    /// Start an automatic turn on an idle, unheld thread. `false` means not
    /// delivered now (busy or held); the caller retries on a later tick.
    pub(crate) async fn deliver(
        &self,
        thread_id: &ThreadId,
        text: String,
        origin: TurnOrigin,
        respect_hold: bool,
    ) -> Result<bool> {
        self.deliver_with_files(thread_id, text, origin, respect_hold, Vec::new(), false)
            .await
    }

    /// [`Self::deliver`], handing the runtime host files to attach, for a
    /// turn an unattended run asked for when `unattended`
    /// ([`crate::unattended::UnattendedRuns::begin_declared`]).
    pub(crate) async fn deliver_with_files(
        &self,
        thread_id: &ThreadId,
        text: String,
        origin: TurnOrigin,
        respect_hold: bool,
        files: Vec<std::path::PathBuf>,
        unattended: bool,
    ) -> Result<bool> {
        let start = TurnStart {
            remember: true,
            unattended,
            declared_reads: Arc::from([]),
        };
        self.deliver_inner(thread_id, text, origin, respect_hold, files, start)
            .await
    }

    /// Whether the run making `ctx`'s call was started with nobody present:
    /// the host says so, or the engine marked it.
    pub(crate) fn caller_unattended(&self, ctx: &CallContext) -> bool {
        ctx.unattended
            || self
                .unattended
                .run_unattended(&ctx.thread_id, ctx.run_id.as_deref())
    }

    /// A queued message going out: remembered only when the person wrote it
    /// (an agent's queued text is not their words); a schedule's goes out as
    /// a turn nobody started by hand.
    pub(crate) async fn deliver_queued(
        &self,
        thread_id: &ThreadId,
        item: &QueueItem,
        respect_hold: bool,
    ) -> Result<bool> {
        let origin = if item.created_by == Author::Schedule {
            TurnOrigin::Schedule
        } else {
            TurnOrigin::QueueDrain
        };
        // Only a schedule's own fire carries its declaration.
        let declared_reads = if item.created_by == Author::Schedule {
            Arc::from(item.declared_reads.as_slice())
        } else {
            Arc::from([])
        };
        let start = TurnStart {
            remember: item.created_by == Author::User,
            unattended: item.unattended,
            declared_reads,
        };
        let text = item.delivery_text().to_string();
        self.deliver_inner(thread_id, text, origin, respect_hold, Vec::new(), start)
            .await
    }

    async fn deliver_inner(
        &self,
        thread_id: &ThreadId,
        text: String,
        origin: TurnOrigin,
        respect_hold: bool,
        files: Vec<std::path::PathBuf>,
        start: TurnStart,
    ) -> Result<bool> {
        let TurnStart {
            remember,
            unattended,
            declared_reads,
        } = start;
        // Recall before the engine-wide lock: a slow memory never holds up
        // another thread's start or Stop. Skipped for a thread that is busy
        // now (the queue retries it every tick).
        let memory = if remember {
            self.recall_for(thread_id, &text, origin).await
        } else {
            None
        };
        let theirs =
            origin == TurnOrigin::UserPrompt || (origin == TurnOrigin::QueueDrain && remember);
        // Read before the lock too: it asks the linked computers.
        let briefing = self.briefing_for(thread_id, unattended || !theirs).await;
        // So does this: it can ask the agent's program what its models take.
        let standard = match self.store.thread(thread_id).await? {
            Some(t) if !t.is_running() => {
                let effort = self.default_effort(&t).await;
                Some((t.runtime_id, t.provider, t.model, effort))
            }
            _ => None,
        };
        let _guard = self.dispatch.lock().await;
        if respect_hold && self.store.hold(thread_id).await?.is_some() {
            return Ok(false);
        }
        let Some(thread) = self.store.thread(thread_id).await? else {
            return Ok(false);
        };
        self.refuse_link_parent(thread_id).await?;
        if thread.is_running() || self.goal_check_running(thread_id) {
            return Ok(false);
        }
        // Every turn the engine starts comes through here: none on a
        // thread that moved to another computer.
        self.refuse_moved(thread_id).await?;
        // A worktree lifecycle step (merge, removal, settle) holds the
        // folder: the turn waits, like for a hold.
        if self.worktree_reserved(thread_id).await? {
            return Ok(false);
        }
        // Its program is being replaced: the turn waits in the queue.
        if self.runtime_held(&thread.runtime_id) {
            return Ok(false);
        }
        self.refuse_open_tools(&thread, &thread.runtime_id)?;
        let runtime = self.runtime(&thread.runtime_id)?;
        // Hosted recovery resolves uncertainty locally. No automatic
        // prompt is submitted to the provider after a restart.
        let hosted = runtime.is_hosted();
        let profile = if hosted && origin != TurnOrigin::AutoContinue {
            if (!theirs && origin != TurnOrigin::DelegatedBrief)
                || unattended
                || !files.is_empty()
                || !declared_reads.is_empty()
                || text.contains("[@")
            {
                return Err(OrchestratorError::request(
                    "hosted_input",
                    "Cloud projects accept self-contained messages only.",
                ));
            }
            let Some(policy) = runtime.garden_policy() else {
                return Err(OrchestratorError::request(
                    "garden_placement",
                    "Cloud runs were turned off on this computer.",
                ));
            };
            let Some(folder) = self
                .hosted_folder(&thread, runtime.as_ref(), &policy)
                .await?
            else {
                return Ok(false);
            };
            // The host uses the folder to select an environment. Nothing
            // from the local profile belongs in a cloud prompt.
            Some(TurnProfile {
                folder: Some(folder),
                ..Default::default()
            })
        } else if hosted {
            None
        } else {
            self.turn_profile(thread_id).await
        };
        // Nova acts on the person's own word only: what the engine or another
        // agent sent it runs as if nobody were there.
        let unattended = unattended || (thread.host_tools_only() && !theirs);
        let work_dir = self.thread_work_dir(thread_id).await?;
        // A runtime that ignores `work_dir` would edit the original checkout.
        if work_dir.is_some() && !runtime.supports_work_dir() {
            return Err(crate::worktree::runtime_refused(runtime.as_ref()));
        }
        // A merge is writing into the checkout this turn would work in.
        let cwd = work_dir
            .clone()
            .or_else(|| profile.as_ref().and_then(|p| p.folder.clone()))
            .or_else(|| runtime.default_work_dir());
        if !hosted
            && let Some(cwd) = &cwd
            && self.checkout_reserved(cwd).await?
        {
            return Ok(false);
        }
        // A context compaction runs as its own turn; steers wait for it.
        let maintenance = is_maintenance_prompt(&text);
        let goal = if hosted {
            None
        } else {
            self.store
                .goal(thread_id)
                .await?
                .filter(|g| g.status == ironclaw_product_contracts::inbox::GoalStatus::Active)
                .map(|g| g.objective)
        };
        let memory = memory.filter(|_| !maintenance && !hosted);
        let asked = text.clone();
        // A route switch left context for the next message (the previous
        // runtime's conversation): a turn the engine starts itself (a queue
        // drain, a delegated brief) is that message as much as a typed one,
        // which the product surface handles before it gets here. Taken only
        // now, once nothing above can refuse the start; a compaction turn
        // leaves it for the next real one.
        let text = if maintenance || hosted {
            text
        } else {
            match self.take_next_message_context(thread_id).await? {
                Some(context) => format!("{context}{}{text}", crate::handoff::HANDOFF_SEP),
                None => text,
            }
        };
        let effort = match self.store.thread_effort(thread_id).await? {
            Some(picked) => Some(picked),
            // Unless the thread was moved to another model meanwhile.
            None => standard
                .filter(|(runtime, provider, model, _)| {
                    *runtime == thread.runtime_id
                        && *provider == thread.provider
                        && *model == thread.model
                })
                .and_then(|(.., effort)| effort),
        };
        // Marked before the runtime starts it: its first tool call can never
        // come before the mark.
        let starting =
            self.unattended
                .begin_declared(thread_id, origin, unattended, declared_reads);
        // Stored too, so a backend restart cannot lose it once the turn runs.
        if let Err(error) = self.save_unattended_for(thread_id).await {
            drop(starting);
            self.save_unattended_later().await;
            return Err(error);
        }
        let admission = runtime
            .start_turn(
                &thread,
                TurnInput {
                    text,
                    memory,
                    origin,
                    model: thread.model.clone(),
                    goal,
                    effort,
                    profile,
                    files,
                    work_dir,
                    linked_machines: if hosted {
                        None
                    } else {
                        self.linked_machines_note().await
                    },
                    holds: if hosted {
                        None
                    } else {
                        let notes = [
                            self.holds_note(&thread).await,
                            self.own_worktree_note(thread_id).await,
                        ];
                        let notes: Vec<String> = notes.into_iter().flatten().collect();
                        (!notes.is_empty()).then(|| notes.join("\n\n"))
                    },
                    briefing: briefing.filter(|_| !maintenance && !hosted),
                },
            )
            .await;
        let run_id = match admission {
            Ok(TurnAdmission::Started { run_id }) => {
                starting.started(run_id.as_deref());
                self.save_unattended_later().await;
                run_id
            }
            // Refused, Busy or folded into the running turn: the mark put
            // back is stored now, so a crash never leaves the start's.
            other => {
                drop(starting);
                self.save_unattended_later().await;
                return Ok(matches!(other?, TurnAdmission::Steered { .. }));
            }
        };
        // The turn runs: a failed write here must not read as "not
        // delivered" (the caller would send it again). The runtime's
        // own start event marks it running too.
        let at = now_ms();
        if let Err(error) = self
            .mark_running(&thread, run_id.as_deref(), at, maintenance)
            .await
        {
            tracing::warn!(%error, "turn started; running state not saved");
        }
        if !maintenance && remember {
            self.turn_memory
                .started(thread_id, run_id.as_deref(), &asked, origin);
        }
        // Provenance for history search: this run's prompt is the
        // engine's text, not the person's.
        if origin.is_engine_scaffolding()
            && let Some(run) = run_id.as_deref()
            && let Err(error) = self
                .store
                .record_scaffolding_run(thread_id, run, origin)
                .await
        {
            tracing::debug!(%error, "scaffolding run origin not recorded");
        }
        Ok(true)
    }

    /// The state of things for a turn of Nova's thread that could start now.
    async fn briefing_for(&self, thread_id: &ThreadId, unattended: bool) -> Option<String> {
        let thread = match self.store.thread(thread_id).await {
            Ok(thread) => thread.filter(|t| t.host_tools_only() && !t.is_running())?,
            Err(error) => {
                tracing::debug!(%error, "briefing skipped: thread unreadable");
                return None; // silent-ok: the turn's own admission reads the thread again
            }
        };
        self.mission_briefing(&thread, unattended).await
    }

    /// [`crate::turn_memory::TurnMemoryHooks::recall`] for a thread that
    /// could start a turn now.
    async fn recall_for(
        &self,
        thread_id: &ThreadId,
        text: &str,
        origin: TurnOrigin,
    ) -> Option<crate::runtime::RecalledMemory> {
        if is_maintenance_prompt(text) {
            return None;
        }
        let thread = match self.store.thread(thread_id).await {
            Ok(Some(thread)) if !thread.is_running() => thread,
            Ok(_) => return None,
            Err(error) => {
                tracing::debug!(%error, "memory recall skipped: thread unreadable");
                return None; // silent-ok: the turn's own admission reads the thread again
            }
        };
        if self.is_hosted(&thread).unwrap_or(true) {
            return None;
        }
        self.turn_memory.recall(&thread, text, origin).await
    }

    async fn mark_running(
        &self,
        thread: &ThreadRecord,
        run_id: Option<&str>,
        at: Millis,
        maintenance: bool,
    ) -> Result<()> {
        let detail = json!({"run_id": run_id, "runtime": thread.runtime_id.as_str(), "turn_started_at": at,
                            "maintenance": maintenance});
        if !self
            .store
            .start_turn(&thread.thread_id, run_id, at, &self.instance_id, &detail)
            .await?
        {
            tracing::debug!("run already ended before its admission returned");
            return Ok(());
        }
        self.wake_backoff.clear(&thread.thread_id);
        Ok(())
    }

    /// Whether `thread`'s running turn is a context compaction (its prompt
    /// was `/compact`): t3code queues follow-ups instead of steering one.
    pub async fn compacting(&self, thread: &ThreadId) -> Result<bool> {
        let Some(record) = self
            .store
            .thread(thread)
            .await?
            .filter(ThreadRecord::is_running)
        else {
            return Ok(false);
        };
        Ok(self.store.live_work().await?.iter().any(|w| {
            w.thread_id == *thread
                && w.detail["maintenance"].as_bool() == Some(true)
                && w.detail["run_id"].as_str() == record.active_run_id.as_deref()
        }))
    }

    // ── tick steps ──────────────────────────────────────────────────────

    async fn boot(&self) -> Result<()> {
        // Claims a crash left behind settle before anything drains.
        self.store.reconcile_claims().await?;
        self.store.requeue_running_goal_checks().await?;
        self.store.cut_script_runs(self.started_at).await?;
        self.skip_link_parent_results().await?;
        self.recover_cut_work().await
    }

    // ── task finalization ───────────────────────────────────────────────

    /// Move a task to its terminal state once (the first writer wins) and
    /// queue its result for the parent.
    pub(crate) async fn finalize(
        &self,
        task: &TaskRecord,
        status: TaskStatus,
        result: Option<String>,
        error: Option<String>,
    ) -> Result<bool> {
        self.finalize_with_usage(task, status, result, error, None, None)
            .await
    }

    /// [`Self::finalize`], writing the task's total `usage` and the child
    /// turn end it settles (`settle_key`, `crate::child_settle`) in the same
    /// terminal update. The terminal update and the result's transfer are
    /// one transaction: neither is written without the other.
    pub(crate) async fn finalize_with_usage(
        &self,
        task: &TaskRecord,
        status: TaskStatus,
        result: Option<String>,
        error: Option<String>,
        usage: Option<TurnUsage>,
        settle_key: Option<String>,
    ) -> Result<bool> {
        // Always due for delivery: a `mode=wait` caller that takes the
        // result inline acknowledges it (`ack`), and the tick holds the card
        // back while it waits (`deliver_results`). A waiter that leaves
        // without it (timeout, error, dropped call) leaves the card due.
        let delivery = if matches!(task.delivery, Delivery::None | Delivery::Pending) {
            Delivery::Pending
        } else {
            task.delivery
        };
        // A child in its own worktree settles it first, so the parent's
        // result says whether its branch is waiting to be merged.
        let worktree_note = match &task.child_thread {
            Some(child) if !task.status.is_terminal() => self.settle_worktree(child).await?,
            _ => None,
        };
        // A child stopped before it answered still reports what it did.
        let result = match result {
            None if status == TaskStatus::Cancelled && !task.status.is_terminal() => {
                self.work_so_far(task).await
            }
            result => result,
        };
        let result = match (result, worktree_note) {
            (Some(r), Some(note)) => Some(format!("{r}\n\n{note}")),
            (None, Some(note)) if status == TaskStatus::Completed => Some(note),
            (result, _) => result,
        };
        let patch = TaskPatch {
            result: Some(result.map(|r| clip(&r, 60_000))),
            error: Some(error.map(|e| clip(&e, 4_000))),
            finished_at: Some(now_ms()),
            delivery: Some(delivery),
            usage,
            settle_key,
            ..TaskPatch::default()
        };
        let transfer = crate::transfers::insert_transfer_sql(&TransferRecord {
            id: TransferId::generate(),
            kind: TransferKind::SubagentResult,
            source_thread: task
                .child_thread
                .clone()
                .unwrap_or_else(|| task.parent_thread.clone()),
            target_thread: Some(task.parent_thread.clone()),
            source_point: None,
            base_point: None,
            strategy: TransferStrategy::ResultCard,
            status: if delivery == Delivery::Pending {
                TransferStatus::Pending
            } else {
                TransferStatus::Consumed
            },
            delivery: TransferDelivery::Now,
            handoff: None,
            created_by: Author::System,
            created_at: now_ms(),
            consumed_at: None,
            // Delivered as the parent's own follow-up: its mark decides.
            unattended: false,
        })?;
        let terminal = crate::store::move_task_sql(&task.id, &[], false, status, patch)?;
        if !self.store.tx_when(terminal, vec![transfer]).await? {
            return Ok(false);
        }
        if let Some(child) = &task.child_thread
            && self.leaves_inbox(task, status).await
        {
            // The subagent is done and its result is on its way to the
            // parent: its thread leaves the inbox by itself. A failure here
            // only leaves the row for the person to settle.
            if let Err(error) = self.auto_settle_child(child).await {
                tracing::debug!(%error, "could not auto-settle a finished subagent thread");
            }
        }
        if let Ok(mut map) = self.enforced.lock() {
            map.remove(&task.id);
        }
        if let Some(w) = self.waiters.lock().map_err(lock_poisoned)?.get(&task.id) {
            w.notify.notify_waiters();
        }
        Ok(true)
    }

    /// Register a `mode=wait` caller on `id`; it stays registered until the
    /// returned guard drops, however the call ends.
    pub(crate) fn register_waiter(&self, id: &TaskId) -> Result<(WaiterGuard<'_>, Arc<Notify>)> {
        let mut map = self.waiters.lock().map_err(lock_poisoned)?;
        let waiter = map.entry(id.clone()).or_insert_with(|| TaskWaiter {
            notify: Arc::new(Notify::new()),
            count: 0,
        });
        waiter.count += 1;
        let notify = Arc::clone(&waiter.notify);
        Ok((
            WaiterGuard {
                engine: self,
                id: id.clone(),
            },
            notify,
        ))
    }

    /// A `mode=wait` caller is waiting on `id` right now.
    pub(crate) fn has_waiter(&self, id: &TaskId) -> bool {
        self.waiters.lock().is_ok_and(|map| map.contains_key(id))
    }

    pub(crate) async fn final_text(&self, thread: &ThreadRecord, outcome: &TurnOutcome) -> String {
        if let Some(text) = outcome.final_text.as_ref().filter(|t| !t.trim().is_empty()) {
            return text.clone();
        }
        match self.history(thread).await {
            Ok(messages) => handoff::last_reply(&messages),
            Err(error) => {
                tracing::debug!(%error, "orchestrator could not read child history");
                String::new()
            }
        }
    }

    /// A finished task's child answered again: a reply that landed after a
    /// cancel, or a follow-up the user asked for in the child chat. The
    /// parent gets it as a fresh result card instead of never seeing it.
    /// The same write records the settle (`settle`: the turn end's key and
    /// the task's new total usage, `crate::child_settle`). `false`: nothing
    /// was written (a replay, no text).
    pub(crate) async fn redeliver_late_reply(
        &self,
        task: &TaskRecord,
        thread: &ThreadRecord,
        run_id: Option<&str>,
        outcome: &TurnOutcome,
        settle: (&str, Option<TurnUsage>),
    ) -> Result<bool> {
        // The same run's completion replayed is not a new reply. The turn log
        // row for this event is already written, so a repeat counts two.
        if let Some(run) = run_id
            && self
                .store
                .completed_turn_logs(&thread.thread_id, run)
                .await?
                > 1
        {
            return Ok(false);
        }
        let text = self.final_text(thread, outcome).await;
        let text = text.trim();
        if text.is_empty() {
            return Ok(false);
        }
        let reply = format!("Reply from the child chat after the task ended:\n\n{text}");
        // Replies the parent has not seen yet are kept, the new one appended.
        let result = match (&task.delivery, &task.result) {
            (Delivery::Pending, Some(earlier)) => {
                format!("{earlier}\n\n---\n\n{reply}")
            }
            _ => reply,
        };
        // A link's hidden parent takes no turns: the link reads the reply.
        let delivery = if self.is_link_parent(&task.parent_thread).await? {
            Delivery::Skipped
        } else {
            Delivery::Pending
        };
        self.store
            .move_task(
                &task.id,
                &[task.status],
                false,
                task.status,
                TaskPatch {
                    result: Some(Some(clip(&result, 60_000))),
                    delivery: Some(delivery),
                    usage: settle.1,
                    settle_key: Some(settle.0.to_string()),
                    ..TaskPatch::default()
                },
            )
            .await
    }
}

#[async_trait]
impl TurnEventSink for Engine {
    async fn turn_telemetry(
        &self,
        thread_id: &ThreadId,
        telemetry: crate::telemetry::TurnTelemetry,
        at: Millis,
    ) {
        let result = self.store.put_telemetry(thread_id, &telemetry, at).await;
        log_step("turn telemetry", result);
    }

    async fn idle_compact_enabled(&self) -> bool {
        // A CLI is being replaced: no compaction starts a program meanwhile.
        if self.any_runtime_held() {
            return false;
        }
        match self.store.settings().await {
            Ok(settings) => settings.idle_compact_claude,
            Err(error) => {
                tracing::debug!(%error, "idle compaction: settings unreadable; skipped");
                false
            }
        }
    }

    async fn turn_started(&self, thread_id: &ThreadId, run_id: Option<String>, at: Millis) {
        if self.shutting_down.load(Ordering::SeqCst) {
            return;
        }
        // An unattended start waiting for its run (a restart: the runtime
        // names the new run only now) is bound to it.
        if let Some(run) = run_id.as_deref() {
            self.unattended.bind_starting(thread_id, run);
            self.save_unattended_later().await;
        }
        let result: Result<()> = async {
            // A turn changes what a goal check verifies: a check in flight is
            // cancelled and runs again once this turn is done. Under the
            // goal-check gate, not `dispatch`: this runs from the process
            // journal's observers, which a turn start holding `dispatch`
            // waits for (the two would wait on each other for good).
            {
                let _gate = self.goal_check_gate.lock().await;
                self.cancel_goal_check(thread_id).await?;
            }
            let Some(thread) = self.store.thread(thread_id).await? else {
                return Ok(());
            };
            // A runtime that resumes its own turns after a restart (IronClaw's
            // loop reclaims the run lease) would carry on a turn a clean quit
            // cut. That turn waits for the person's Continue: stop it. Only
            // the run cut by the quit matches; a new message has a new run id.
            if thread.is_running()
                && run_id.is_some()
                && thread.active_run_id == run_id
                && self.store.hold(thread_id).await? == Some(HoldReason::Interrupted)
            {
                if let Err(error) = self
                    .runtime(&thread.runtime_id)?
                    .cancel(&thread, "interrupted by quit")
                    .await
                {
                    tracing::debug!(%error, "could not stop a turn resumed after a clean quit");
                }
                return Ok(());
            }
            self.watch_code(&thread, at);
            self.mark_running(&thread, run_id.as_deref(), at, false)
                .await?;
            if let Some(task) = self.store.task_for_child(thread_id).await? {
                self.store
                    .move_task(
                        &task.id,
                        &[
                            TaskStatus::Starting,
                            TaskStatus::Waiting,
                            TaskStatus::WaitingChildren,
                        ],
                        true,
                        TaskStatus::Running,
                        TaskPatch {
                            started_at: Some(at),
                            ..TaskPatch::default()
                        },
                    )
                    .await?;
            }
            Ok(())
        }
        .await;
        log_step("turn started", result);
    }

    /// They go back to the queue ahead of messages queued after they were
    /// sent, even when shutdown cuts the turn: they are the person's words.
    /// After a Stop they are kept as "Steer delivery not confirmed" notices
    /// instead. Each is queued under an id derived from the run and the
    /// steer, so a repeated or late report never queues it twice; a failed
    /// write is retried, and what still fails goes back to the runtime,
    /// which tells the person.
    async fn steers_unread(
        &self,
        thread_id: &ThreadId,
        run_id: &str,
        steers: Vec<UnreadSteer>,
    ) -> SteerRecovery {
        SteerRecovery {
            undelivered: self.report_unread_steers(thread_id, run_id, steers).await,
        }
    }

    async fn steer_updated(
        &self,
        thread_id: &ThreadId,
        _run_id: &str,
        steer_id: &SteerId,
        state: SteerReadState,
        _at: Millis,
    ) {
        let result = self.record_steer_read(thread_id, steer_id, state).await;
        log_step("steer updated", result);
    }

    async fn turn_ready(&self, thread_id: &ThreadId, run_id: Option<&str>) {
        if self.shutting_down.load(Ordering::SeqCst) {
            return;
        }
        let result = self.note_turn_ready(thread_id, run_id).await;
        log_step("turn ready", result);
    }

    async fn turn_finished(
        &self,
        thread_id: &ThreadId,
        run_id: Option<String>,
        outcome: TurnOutcome,
        at: Millis,
    ) {
        // Once shutdown starts, terminal frames are the restart, not outcomes.
        if self.shutting_down.load(Ordering::SeqCst) {
            return;
        }
        // Asked before the mark is put down below, and of an end that was
        // reported before: event automations never follow such a turn.
        let unattended = self.unattended.run_unattended(thread_id, run_id.as_deref())
            || self
                .unattended
                .last_run_surely_unattended(thread_id, run_id.as_deref());
        // Its unattended mark no longer counts for a run-less caller.
        self.unattended.finished(thread_id, run_id.as_deref());
        self.save_unattended_later().await;
        let completed = outcome.status == TurnEndStatus::Completed;
        // The tick's sweep leaves this child alone until its settle lands or
        // is handed off (a replayed old end looks idle past the grace).
        let in_flight = self.turn_ends_in_flight.enter(thread_id);
        let log_id = TurnLogId::generate();
        let result: Result<Option<(ThreadRecord, bool)>> = async {
            let Some(thread) = self.store.thread(thread_id).await? else {
                return Ok(None);
            };
            let state = if outcome.status == TurnEndStatus::Failed {
                TurnState::Error
            } else {
                TurnState::Idle
            };
            // One transaction: a failure leaves the turn running, not half ended.
            let log = TurnLogRecord {
                id: log_id.clone(),
                thread_id: thread_id.clone(),
                run_id: run_id.clone(),
                status: outcome.status,
                started_at: thread.turn_started_at,
                ended_at: at,
                usage: outcome.usage,
                error: outcome.error.clone(),
            };
            self.store.end_turn(&log, state).await?;
            self.settle_code(&thread, run_id.clone().unwrap_or_else(|| log_id.as_str().to_string()), at);
            self.turn_ends_in_flight.paused_for_test().await;
            // Unread steers go back to the queue once the end is recorded:
            // a failed recovery stays retryable (the tick, the next send)
            // and never leaves an ended run "running".
            self.recover_first(thread_id).await;
            let settings = self.store.settings().await?;
            let usage_armed = match outcome.usage_limit_resets_at {
                Some(reset) if settings.resume_on_usage_limit => {
                    self.arm_usage_limit(thread_id, reset, outcome.error.as_deref())
                        .await?
                }
                _ => false,
            };
            let mut restart_pending = false;
            if outcome.cut_by_restart && settings.continue_after_restart {
                self.record_restart_intent(
                    thread_id,
                    json!({"cause": "crash", "run_id": run_id, "turn_started_at": thread.turn_started_at}),
                    at,
                )
                .await?;
                restart_pending = true;
            }
            // The person's Continue after a quit runs the child again too:
            // read now, so a settle paid later keeps this turn's outcome.
            // An unreadable hold reads as none: the settle and the goal
            // check still run, and the task settles with this turn's
            // outcome (a later Continue's turn arrives as a late reply).
            let cut_by_quit = match self.store.hold(thread_id).await {
                Ok(hold) => hold == Some(HoldReason::Interrupted),
                Err(error) => {
                    tracing::debug!(%error, %thread_id, "hold unreadable at a turn end; settled as not resumed");
                    false
                }
            };
            // The very run the quit cut, carried on by its runtime before
            // `turn_started` could stop it, and done: nothing is left to
            // continue, and its result counts like any other.
            let done_anyway = cut_by_quit
                && completed
                && thread.is_running()
                && run_id.is_some()
                && thread.active_run_id == run_id;
            if done_anyway {
                self.store.set_hold(thread_id, None).await?;
            }
            restart_pending = restart_pending || (cut_by_quit && !done_anyway);
            // A start may hold `dispatch` while it waits for this callback:
            // a child's worktree settle that would wait on it runs later. A
            // failed settle never skips the steps after it.
            // Keyed by its turn log row, as the sweep keys it: whichever
            // settles second finds the key and writes nothing.
            let key = crate::child_settle::settle_key_of(&log_id);
            let child = crate::child_settle::ChildTurnEnd {
                key: &key,
                thread: &thread,
                run_id: run_id.as_deref(),
                outcome: &outcome,
                usage_armed,
                restart_pending,
            };
            log_step(
                "child settle",
                self.settle_child_task_in_turn_event(child).await,
            );
            if completed {
                // A verified goal checks itself once the turn is done.
                self.store.arm_goal_check(thread_id, at).await?;
            }
            Ok(Some((thread, restart_pending)))
        }
        .await;
        drop(in_flight);
        let asked = self.turn_memory.take(thread_id, run_id.as_deref());
        match result {
            Ok(Some((thread, _))) if completed => {
                if let Some(asked) = asked {
                    let answer = self.final_text(&thread, &outcome).await;
                    self.turn_memory.capture(thread.clone(), asked, answer);
                }
                for listener in self.turn_listeners() {
                    listener.turn_completed(&thread);
                }
                self.fire_turn_event(&thread, run_id.as_deref(), true, unattended);
            }
            Ok(Some((thread, false))) => {
                for listener in self.turn_listeners() {
                    listener.turn_stopped(&thread);
                }
                self.fire_turn_event(&thread, run_id.as_deref(), false, unattended);
            }
            other => {
                log_step("turn finished", other.map(|_| ()));
            }
        }
    }
}

pub(crate) fn lock_poisoned<T>(_: std::sync::PoisonError<T>) -> OrchestratorError {
    OrchestratorError::Store("engine lock poisoned".into())
}

/// Log a failed step; `true` when it succeeded.
fn log_step(step: &str, result: Result<()>) -> bool {
    match result {
        Ok(()) => true,
        Err(error) => {
            tracing::warn!(step, %error, "orchestrator step failed");
            false
        }
    }
}

pub(crate) fn clip_title(raw: &str) -> String {
    clip(raw.lines().next().unwrap_or("").trim(), 80)
}

/// The `t3_delegate mode=wait` calls waiting on one task.
struct TaskWaiter {
    notify: Arc<Notify>,
    count: usize,
}

/// One registered waiter; dropping it unregisters (`Engine::register_waiter`).
pub(crate) struct WaiterGuard<'a> {
    engine: &'a Engine,
    id: TaskId,
}

impl Drop for WaiterGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut map) = self.engine.waiters.lock()
            && let Some(w) = map.get_mut(&self.id)
        {
            w.count = w.count.saturating_sub(1);
            if w.count == 0 {
                map.remove(&self.id);
            }
        }
    }
}

pub(crate) fn json_ok(mut value: Value) -> Value {
    if let Some(obj) = value.as_object_mut() {
        obj.entry("ok").or_insert(json!(true));
    }
    value
}

/// A maintenance command that runs as its own turn (t3code's
/// `isNativeMaintenanceCommand`, compaction only here).
pub(crate) fn is_maintenance_prompt(text: &str) -> bool {
    text.trim() == "/compact"
}
