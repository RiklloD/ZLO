// arch-exempt: large_file, the run-start sweep settler is wired beside the other await-edge settler bindings it joins, plan #7788
//! Default Reborn runtime-loop composition.

use std::{collections::HashMap, error::Error, fmt, sync::Arc};

use ironclaw_event_log::SecurityAuditSink;
use ironclaw_host_api::ids::CapabilityId;
use ironclaw_loop_contracts::{
    AgentLoopDriverError, AgentLoopHostError, CapabilitySurfaceProfileId,
    CommunicationContextProvider, InstructionSafetyContext, LoopCapabilityPort,
    LoopHostMilestoneSink, LoopModelBudgetAccountant, LoopModelPolicyGuard, LoopRunContext,
    MemoryPromptContextService, RunProfileResolver,
};
use ironclaw_loop_host::{
    AgentTurnRunCancellationFactory, AwaitEdgeSettler, AwaitEdgeWriter,
    CapabilitySurfaceProfileResolver, CompositeTurnRunWakeNotifier, HostIdentityContextSource,
    HostInputQueue, HostInputQueueReconcile, HostManagedModelGateway,
    HostManagedPromptDiagnosticSink, HostSkillContextSource, HostUserProfileSource,
    LoopAttachmentReadPort, LoopCapabilityPortDecorator, LoopCapabilityPortFactory,
    LoopCapabilityResultWriter, LoopToolImagePort, ModelRouteResolver,
    ProductLiveCancellationReadiness, RunCancellationFactory, SpawnSubagentFlavorDescriptor,
    SpawnSubagentInputCodec, SubagentDefinitionResolver, SubagentPromptComposer,
    SubagentPromptMaterialSource, SubagentSpawnCapabilityPort, SubagentSpawnDeps,
    SubagentSpawnLimits, ToolDisclosureCapabilityDecorator, ToolDisclosureMode,
    verify_product_live_cancellation_probe,
};
use ironclaw_memory::MemoryService;
use ironclaw_outbound::ReplyAttachmentIntentPort;
use ironclaw_processes::ProcessTransitionPort;
use ironclaw_threads::{SessionThreadService, ThreadScope};
use ironclaw_turns::{
    AgentTurnProcessCommitObserver, AgentTurnRuntimePort, AgentTurnSpawnTreeRuntimePort,
    DefaultTurnCoordinator, LoopCheckpointStore, TurnCommittedEventObserver, TurnEventSink,
    TurnRunWakeNotifier, TurnSpawnTreePort,
    loop_exit::{LoopExitApplier, LoopExitEvidencePort},
};

use crate::{
    app_loop_family::build_loop_family_registry_with_overrides,
    driver_registry::{DriverRegistry, DriverRegistryError},
    loop_driver_host::{
        HookDispatcherBuilderFactory, HookDispatcherFactory, RebornLoopDriverHostFactory,
        TextOnlyLoopHostConfig, apply_capability_surface_policy,
        capability_resolve_error_to_agent_host_error,
    },
    loop_exit_applier::{AwaitDependentRunEvidenceStore, ThreadCheckpointLoopExitEvidencePort},
    planned_driver_factory::{
        DefaultPlannedDriverRegistrationError, default_planned_run_profile_resolver,
        register_default_planned_driver, register_default_text_only_driver,
        register_subagent_planned_driver, register_unbound_planned_driver,
        register_unbound_structured_planned_driver,
    },
    subagent::{
        capability_surface::SubagentCapabilitySurfaceResolver, flavors,
        prompt_material::GateBackedSubagentPromptMaterialSource,
    },
    text_loop_driver::TextOnlyModelReplyDriverConfig,
    turn_run_executor::RebornTurnRunExecutor,
    turn_scheduler::{
        SchedulerTurnRunWakeNotifier, TurnRunScheduler, TurnRunSchedulerConfig,
        TurnRunSchedulerHandle, TurnRunWakeChannel,
    },
};

mod process_system;
pub use process_system::ProcessRuntimeSystem;

/// Default number of turn-runner worker tasks spawned per runtime instance.
///
/// Used by [`DefaultPlannedRuntimeConfig`] and [`TurnRunnerSettings`] so the
/// value is defined exactly once and shared across all crates in the stack.
pub const DEFAULT_TURN_RUNNER_WORKER_COUNT: std::num::NonZeroUsize =
    match std::num::NonZeroUsize::new(16) {
        Some(v) => v,
        // 16 is a non-zero compile-time constant so this arm is never reached.
        // `NonZeroUsize::MIN` (= 1) is used as a non-panicking fallback so the
        // CI "no panics in production code" check stays green.
        None => std::num::NonZeroUsize::MIN,
    };

/// Default per-`(tenant, ScheduledTrigger)` concurrency cap.
///
/// Set below [`DEFAULT_TURN_RUNNER_WORKER_COUNT`] so background triggers can
/// never occupy the whole scheduler pool: `worker_count - trigger_cap` slots
/// (16 - 8 = 8) stay reserved for live conversation runs.
pub const DEFAULT_MAX_CONCURRENT_TRIGGER_RUNS: std::num::NonZeroU32 =
    match std::num::NonZeroU32::new(8) {
        Some(v) => v,
        // 8 is a non-zero compile-time constant so this arm is never reached.
        None => std::num::NonZeroU32::MIN,
    };

/// Default cap for the `unbound` concurrency class (prepared-context runs).
///
/// Bounded below [`DEFAULT_MAX_CONCURRENT_TRIGGER_RUNS`]: unbound runs are
/// programmatic fan-out (subagents, structured extractions), the workload
/// class most likely to arrive in bursts, and they must never starve the
/// interactive pool.
pub const DEFAULT_MAX_CONCURRENT_UNBOUND_RUNS: std::num::NonZeroU32 =
    match std::num::NonZeroU32::new(4) {
        Some(v) => v,
        // 4 is a non-zero compile-time constant so this arm is never reached.
        None => std::num::NonZeroU32::MIN,
    };

/// Default per-`(tenant, owner user)` concurrency cap so a single user (or a
/// thread-storm) cannot monopolise the shared scheduler pool. The binary raises
/// it for the local single-person profiles, where nobody shares the pool.
pub const DEFAULT_MAX_CONCURRENT_RUNS_PER_USER: std::num::NonZeroU32 =
    match std::num::NonZeroU32::new(3) {
        Some(v) => v,
        // 3 is a non-zero compile-time constant so this arm is never reached.
        None => std::num::NonZeroU32::MIN,
    };

#[derive(Debug, Clone)]
pub struct DefaultPlannedRuntimeConfig {
    pub heartbeat_interval: std::time::Duration,
    pub poll_interval: std::time::Duration,
    /// How often the scheduler sweeps for runs whose lease has expired
    /// (`TurnRunSchedulerConfig::with_lease_recovery_interval`). Defaults to the
    /// scheduler's own 10s default so leaving this untouched is byte-identical
    /// to today's behavior.
    pub lease_recovery_interval: std::time::Duration,
    /// Folder for the scheduler's proof of life, set only where the process
    /// journal lives on this computer
    /// (`ProcessSupervisorConfig::with_worker_lock_dir`).
    pub worker_lock_dir: Option<std::path::PathBuf>,
    /// Number of concurrent turn-runner slots (the scheduler semaphore permit
    /// count). `None` = unlimited — the semaphore is sized to
    /// [`tokio::sync::Semaphore::MAX_PERMITS`]. See [`scheduler_permit_count`].
    pub worker_count: Option<std::num::NonZeroUsize>,
    /// Capability IDs removed from every model-facing capability surface,
    /// regardless of the resolved capability-surface profile.
    pub disabled_capability_ids: Vec<CapabilityId>,
    /// Capability IDs removed from a run that declared `require_no_approval`.
    ///
    /// Synthetic capabilities need no entry: each declares its effect, and the
    /// mutating ones leave a surface that excludes approval-gated capabilities
    /// (`SyntheticCapability::admitted_by`). This list is for the remaining
    /// state-changing builtins that never ask.
    ///
    /// Populated by composition, which is the layer that can name product
    /// capability ids; the loop layer cannot depend on product crates.
    pub unattended_denied_capability_ids: Vec<CapabilityId>,
    pub text_only_driver: TextOnlyModelReplyDriverConfig,
    pub host: TextOnlyLoopHostConfig,
    pub tool_disclosure: ToolDisclosureMode,
    /// Profile-owned visibility preferences, keyed by capability-surface
    /// profile id. Values are canonical capability ids and never grant access.
    pub tool_disclosure_profile_pins: HashMap<CapabilitySurfaceProfileId, Vec<CapabilityId>>,
    /// `@extension` mentions recorded by product ingress, read by tool
    /// disclosure when a turn builds its surface. Shared with composition.
    pub tool_mentions: Arc<ironclaw_loop_host::TurnToolMentions>,
    pub planned_default_iteration_limit: Option<std::num::NonZeroU32>,
    /// Override for the default family's model availability-retry budget
    /// (`DefaultRecoveryStrategy::max_model_availability_attempts`). `None`
    /// keeps the production default; test harnesses set it low so scripted
    /// provider failures abort in seconds instead of riding out an outage.
    pub planned_model_availability_retry_attempts: Option<std::num::NonZeroU32>,
}

impl Default for DefaultPlannedRuntimeConfig {
    fn default() -> Self {
        Self {
            heartbeat_interval: std::time::Duration::from_secs(15),
            poll_interval: std::time::Duration::from_secs(5),
            lease_recovery_interval: std::time::Duration::from_secs(10),
            worker_lock_dir: None,
            worker_count: Some(DEFAULT_TURN_RUNNER_WORKER_COUNT),
            disabled_capability_ids: default_disabled_capability_ids(),
            unattended_denied_capability_ids: Vec::new(),
            text_only_driver: TextOnlyModelReplyDriverConfig::default(),
            host: TextOnlyLoopHostConfig::default(),
            tool_disclosure: ToolDisclosureMode::from_env(),
            tool_disclosure_profile_pins: HashMap::new(),
            tool_mentions: Arc::default(),
            planned_default_iteration_limit: None,
            planned_model_availability_retry_attempts: None,
        }
    }
}

pub const REBORN_TOOL_DISCLOSURE_PROFILE_PINS_ENV: &str = "REBORN_TOOL_DISCLOSURE_PROFILE_PINS";

impl DefaultPlannedRuntimeConfig {
    /// Resolve operator-controlled environment configuration for production
    /// startup. Programmatic `Default` remains deterministic; the composition
    /// root calls this fallible boundary so a malformed pin map cannot silently
    /// disable an intended optimization.
    pub fn try_from_env() -> Result<Self, DefaultPlannedRuntimeConfigError> {
        Ok(Self {
            tool_disclosure_profile_pins: tool_disclosure_profile_pins_from_env()?,
            ..Self::default()
        })
    }
}

#[derive(Debug, thiserror::Error)]
pub enum DefaultPlannedRuntimeConfigError {
    #[error("{REBORN_TOOL_DISCLOSURE_PROFILE_PINS_ENV} is not valid UTF-8")]
    ProfilePinsNotUnicode,
    #[error("{REBORN_TOOL_DISCLOSURE_PROFILE_PINS_ENV} is invalid: {source}")]
    ProfilePins {
        #[source]
        source: ToolDisclosureProfilePinsParseError,
    },
}

fn tool_disclosure_profile_pins_from_env()
-> Result<HashMap<CapabilitySurfaceProfileId, Vec<CapabilityId>>, DefaultPlannedRuntimeConfigError>
{
    let raw = match std::env::var(REBORN_TOOL_DISCLOSURE_PROFILE_PINS_ENV) {
        Ok(raw) => raw,
        Err(std::env::VarError::NotPresent) => return Ok(HashMap::new()),
        Err(std::env::VarError::NotUnicode(_)) => {
            return Err(DefaultPlannedRuntimeConfigError::ProfilePinsNotUnicode);
        }
    };
    parse_tool_disclosure_profile_pins(&raw)
        .map_err(|source| DefaultPlannedRuntimeConfigError::ProfilePins { source })
}

#[derive(Debug, thiserror::Error)]
pub enum ToolDisclosureProfilePinsParseError {
    #[error("profile-pin JSON is invalid: {0}")]
    Json(#[from] serde_json::Error),
    #[error("profile id {profile:?} is invalid: {reason}")]
    Profile { profile: String, reason: String },
    #[error("capability id {capability:?} for profile {profile:?} is invalid: {reason}")]
    Capability {
        profile: String,
        capability: String,
        reason: String,
    },
}

fn parse_tool_disclosure_profile_pins(
    raw: &str,
) -> Result<
    HashMap<CapabilitySurfaceProfileId, Vec<CapabilityId>>,
    ToolDisclosureProfilePinsParseError,
> {
    let parsed = serde_json::from_str::<HashMap<String, Vec<String>>>(raw)?;
    let mut resolved = HashMap::new();
    for (profile, pins) in parsed {
        let profile_id = CapabilitySurfaceProfileId::new(profile.clone()).map_err(|reason| {
            ToolDisclosureProfilePinsParseError::Profile {
                profile: profile.clone(),
                reason,
            }
        })?;
        let pins = pins
            .into_iter()
            .map(|capability| {
                CapabilityId::new(capability.clone()).map_err(|error| {
                    ToolDisclosureProfilePinsParseError::Capability {
                        profile: profile.clone(),
                        capability,
                        reason: error.to_string(),
                    }
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        resolved.insert(profile_id, pins);
    }
    Ok(resolved)
}

/// Map the configured worker count into a scheduler-semaphore permit count.
///
/// `None` (the operator-selected "unlimited" sentinel, e.g.
/// `IRONCLAW_REBORN_RUNNER_WORKER_COUNT=0`) yields
/// [`tokio::sync::Semaphore::MAX_PERMITS`] so the global scheduler never
/// throttles claimed runs — the per-user / per-origin caps remain the only
/// concurrency bound. A bounded count is saturated at
/// [`tokio::sync::Semaphore::MAX_PERMITS`] — values above that ceiling are
/// clamped down rather than passed through, so this function never produces a
/// count that would panic `Semaphore::new` regardless of caller.
fn scheduler_permit_count(worker_count: Option<std::num::NonZeroUsize>) -> usize {
    worker_count
        .map(std::num::NonZeroUsize::get)
        // Saturate at tokio's ceiling: `Semaphore::new` panics ABOVE
        // `MAX_PERMITS`, and a request for more permits than that is already in
        // "no effective bound" territory (the `None` = unlimited path sizes the
        // semaphore to exactly `MAX_PERMITS`). This is a defense-in-depth
        // backstop for direct composition callers; the CLI layer still rejects
        // oversized operator config loudly before it ever reaches here.
        .unwrap_or(tokio::sync::Semaphore::MAX_PERMITS)
        .min(tokio::sync::Semaphore::MAX_PERMITS)
}

fn turn_run_scheduler_config(config: &DefaultPlannedRuntimeConfig) -> TurnRunSchedulerConfig {
    TurnRunSchedulerConfig::default()
        .with_max_concurrent_runs(scheduler_permit_count(config.worker_count))
        .with_runner_heartbeat_interval(config.heartbeat_interval)
        .with_poll_interval(config.poll_interval)
        .with_lease_recovery_interval(config.lease_recovery_interval)
        .with_worker_lock_dir(config.worker_lock_dir.clone())
}

fn default_disabled_capability_ids() -> Vec<CapabilityId> {
    vec![
        CapabilityId::new(ironclaw_loop_host::DEFAULT_SPAWN_SUBAGENT_CAPABILITY_ID)
            .expect("static spawn_subagent capability id must be valid"), // safety: crate-owned static dotted id.
    ]
}

/// Opaque carrier for the scheduler's wake-pair (notifier + channel).
///
/// Keeps substrate types ([`SchedulerTurnRunWakeNotifier`], [`TurnRunWakeChannel`])
/// off public struct fields while still letting the production composition path
/// pre-mint the pair before building the coordinator (breaking the
/// coordinator↔scheduler build-order cycle).
///
/// The struct is `pub` so `ironclaw_composition` (the sanctioned downstream
/// consumer) can carry it through [`DefaultPlannedRuntimeParts`].  The raw
/// substrate types are not re-exposed: constructors and accessors only hand
/// back typed handles, never the bare fields.
pub struct SchedulerWakeWiring {
    notifier: Arc<SchedulerTurnRunWakeNotifier>,
    channel: TurnRunWakeChannel,
}

impl SchedulerWakeWiring {
    /// Mint a new notifier + paired wake channel using the default scheduler
    /// wake-channel capacity.
    pub fn channel() -> Self {
        let (notifier, channel) = SchedulerTurnRunWakeNotifier::channel(
            TurnRunSchedulerConfig::default().wake_channel_capacity(),
        );
        Self { notifier, channel }
    }

    /// Return a clone of the notifier so callers can register it with other
    /// services before the scheduler is started.
    pub fn notifier(&self) -> Arc<SchedulerTurnRunWakeNotifier> {
        Arc::clone(&self.notifier)
    }

    /// Start the scheduler loop, consuming the carrier.  Returns the handle
    /// so callers can query liveness and request shutdown.
    pub(crate) fn start(self, scheduler: TurnRunScheduler) -> TurnRunSchedulerHandle {
        scheduler.start_with_channel(self.notifier, self.channel)
    }
}

/// The runtime pieces an `after_turn` hook may need in order to start work of
/// its own. Handed to [`AfterTurnHookWiring`] once the runtime has
/// built them.
pub struct AfterTurnHookDeps {
    pub thread_service: Arc<dyn SessionThreadService>,
    pub coordinator: Arc<dyn ironclaw_turns::TurnCoordinator>,
    /// The deployment's default agent/project axes, as the conversation path
    /// resolves them. A hook-started run acts on these axes and on the tenant
    /// and user the dispatch context carries — never on axes of its own.
    pub thread_scope: ThreadScope,
}

/// Wires the `after_turn` point from the pieces above. Consumed once, at
/// runtime build, and yields a [`HookDispatcherFactory`] — a per-run dispatcher
/// MINT, not a dispatcher. The executor calls it once per terminal run so hook
/// poison stays scoped to the run that caused it, matching the per-run
/// discipline of the loop middleware's `HookDispatcherBuilderFactory`.
///
/// Declining is expressed by not supplying this at all
/// (`after_turn_hook_wiring: None`), never by wiring that returns an empty
/// success: once a deployment has asked for lifecycle hooks, wiring that
/// cannot build them fails the build. A hook silently absent is a behavior
/// nothing surfaces afterwards.
pub type AfterTurnHookWiring =
    Box<dyn FnOnce(AfterTurnHookDeps) -> Result<HookDispatcherFactory, String> + Send>;

pub struct DefaultPlannedRuntimeParts<G>
where
    G: HostManagedModelGateway + ?Sized + Send + Sync + 'static,
{
    pub process_system: ProcessRuntimeSystem,
    pub thread_service: Arc<dyn SessionThreadService>,
    pub thread_scope: ThreadScope,
    pub model_gateway: Arc<G>,
    pub loop_checkpoint_store: Arc<dyn LoopCheckpointStore>,
    pub milestone_sink: Arc<dyn LoopHostMilestoneSink>,
    pub capability_factory: Arc<dyn LoopCapabilityPortFactory>,
    pub capability_surface_resolver: Arc<dyn CapabilitySurfaceProfileResolver>,
    pub capability_result_writer: Arc<dyn LoopCapabilityResultWriter>,
    /// Await-edge writer, settlement, and evidence views over the process
    /// dependency journal.
    pub subagent_await_edge_writer: Arc<dyn AwaitEdgeWriter>,
    pub subagent_await_edge_settler: Arc<dyn AwaitEdgeSettler>,
    pub subagent_await_edge_evidence: Arc<dyn AwaitDependentRunEvidenceStore>,
    pub subagent_definition_resolver: Arc<dyn SubagentDefinitionResolver>,
    pub subagent_spawn_input_codec: Arc<dyn SpawnSubagentInputCodec>,
    pub subagent_spawn_limits: SubagentSpawnLimits,
    pub loop_exit_evidence: Arc<dyn LoopExitEvidencePort>,
    pub config: DefaultPlannedRuntimeConfig,
    pub model_route_resolver: Option<Arc<dyn ModelRouteResolver>>,
    pub cancellation_factory: Option<Arc<dyn RunCancellationFactory>>,
    pub skill_context_source: Option<Arc<dyn HostSkillContextSource>>,
    /// Reads landed attachment bytes so the model port can build multimodal
    /// image parts for vision-capable models. Genuinely optional, not a
    /// fail-closed gap: a reader can only exist where a local runtime composed a
    /// workspace filesystem to read landed bytes back from. Compositions without
    /// one have nothing to read, so `None` correctly degrades to the transcript's
    /// textual `<attachments>` pointer (the same fallback a text-only model
    /// gets) rather than failing the turn.
    pub attachment_read_port: Option<Arc<dyn LoopAttachmentReadPort>>,
    /// Newest tool picture (computer-use screenshot) for vision models.
    /// `None` when no tool produces pictures.
    pub tool_image_port: Option<Arc<dyn LoopToolImagePort>>,
    /// Process-local operator diagnostics captured at the resolved prompt boundary.
    pub prompt_diagnostic_sink: Option<Arc<dyn HostManagedPromptDiagnosticSink>>,
    /// Shared run-scoped intent store used by the explicit attachment
    /// capability and transcript finalizer. Production must pass the exact
    /// same handle to both sides so sealing cannot split from registration.
    pub reply_attachment_intent_port: Option<Arc<dyn ReplyAttachmentIntentPort>>,
    /// Durable store the loop-host persisted `GateRecord::Auth` into (§5.2.9),
    /// threaded to the turn executor so an auth block re-sources its
    /// `credential_requirements` from the host record (render-from-record) after
    /// the §5.3 flip moved them off the loop-facing channel. Must be the SAME
    /// `Arc` the composition wired into the capability port's
    /// `with_gate_record_store`, or the read scope/key will not find the saved
    /// record. `None` only for helper/test compositions with no run-state
    /// filesystem (they never raise a durable auth gate); a production `None` is
    /// a bug — the same "genuinely optional" shape as `attachment_read_port`.
    pub gate_record_store: Option<Arc<dyn ironclaw_approvals::GateRecordStorePort>>,
    pub input_queue: Option<Arc<dyn HostInputQueue>>,
    /// Terminal-reconciliation surface of the SAME queue as `input_queue`.
    /// When present, the composed [`ProcessTransitionPort`] is decorated with
    /// [`crate::steering_reconcile::SteeringReconcilingProcessTransitions`],
    /// so every terminal run transition (complete/fail/cancel) closes the
    /// run's steering queue, settles stranded `Queued` rows, and reclaims the
    /// per-run queue record. `None` only for compositions without a steering
    /// queue (then there is nothing to reconcile).
    pub input_queue_reconcile: Option<Arc<dyn HostInputQueueReconcile>>,
    /// Required by live planned-runtime composition. Helper-level tests may use
    /// a no-op implementation, but the type signature always requires a valid
    /// identity context source.
    pub identity_context_source: Arc<dyn HostIdentityContextSource>,
    /// Source for the per-user agent-context profile (timezone/locale/location).
    /// Resolved once at loop start and stamped into `LoopRuntimeContext.user_profile`.
    /// `EmptyUserProfileSource` (always `None`) is acceptable for compositions
    /// that do not yet wire a profile backend.
    pub user_profile_source: Arc<dyn HostUserProfileSource>,
    /// Proactive-memory source (#3537 / mem0 flow). Resolved once per run at the
    /// first prompt build and surfaced into the prompt's "memory" section.
    /// `None` is acceptable — and is the default for compositions whose memory
    /// binding is disabled or third-party-without-a-provider — degrading to no
    /// memory rather than failing the turn, the same optionality as
    /// `user_profile_source`.
    pub memory_context_service: Option<Arc<dyn MemoryPromptContextService>>,
    /// After-turn memory writer (#3537 / mem0 `add` flow). The RAW bound memory
    /// provider — the same `Arc<dyn MemoryService>` the memory tools resolve, NOT
    /// wrapped in a prompt-context adapter. When `Some`, the executor forwards each
    /// `Completed` run's full transcript to `record_interaction`, skipping only
    /// runs with no user/assistant content (the provider decides what to retain).
    /// `None` is acceptable — and is the default for compositions whose memory
    /// binding is disabled or third-party-without-a-provider — degrading to no
    /// after-turn recording rather than failing the turn (mirrors
    /// `memory_context_service`).
    pub after_turn_memory_writer: Option<Arc<dyn MemoryService>>,
    /// Product-live readiness extensions. `RebornLoopDriverHostFactory`
    /// defaults these to no-op implementations so helper tests keep compiling.
    /// `build_product_live_planned_runtime` fails closed when any of them is
    /// `None`, matching the cancellation/identity contract.
    pub model_policy_guard: Option<Arc<dyn LoopModelPolicyGuard>>,
    pub model_budget_accountant: Option<Arc<dyn LoopModelBudgetAccountant>>,
    pub safety_context: Option<InstructionSafetyContext>,
    pub hook_security_audit_sink: Option<Arc<dyn SecurityAuditSink>>,
    pub turn_event_sink: Option<Arc<dyn TurnEventSink>>,
    /// Per-run hook dispatcher builder factory. `None` (the default) leaves
    /// the hook framework dormant: no dispatcher is composed and the runtime
    /// behaves exactly as it did before hooks existed.
    pub hook_dispatcher_builder_factory: Option<HookDispatcherBuilderFactory>,
    /// Wires the `after_turn` hook point, if the composition wants it. `None`
    /// (the default) leaves the point un-wired: the executor dispatches
    /// nothing after a terminal run.
    ///
    /// Handed the runtime pieces once, after they exist, because the hooks at
    /// this point may need to START work — and the door they submit through is
    /// built from the coordinator, which does not exist until this very
    /// function builds it. What it returns is a per-run dispatcher factory, not
    /// a dispatcher: see [`AfterTurnHookWiring`].
    pub after_turn_hook_wiring: Option<AfterTurnHookWiring>,
    pub communication_context_provider: Option<Arc<dyn CommunicationContextProvider>>,
    /// Pre-minted scheduler wake wiring.
    ///
    /// When `Some`, the inner build skips its own [`SchedulerWakeWiring::channel`] call
    /// and uses the provided carrier instead. This lets callers mint the notifier before
    /// composing the rest of the runtime (e.g. to satisfy a separate wiring validation gate)
    /// while still ensuring the scheduler loop consumes the exact same channel.
    ///
    /// When `None` (the default), the notifier and channel are minted internally, which is
    /// correct for standalone and any composition that does not need to pre-mint.
    pub scheduler_wake_wiring: Option<SchedulerWakeWiring>,
}

pub struct RebornRuntimeLoopComposition<S, G>
where
    S: SessionThreadService + ?Sized + Send + Sync + 'static,
    G: HostManagedModelGateway + ?Sized + Send + Sync + 'static,
{
    pub driver_registry: Arc<DriverRegistry>,
    pub run_profile_resolver: Arc<dyn RunProfileResolver>,
    pub coordinator: Arc<dyn ironclaw_turns::TurnCoordinator>,
    /// The same coordinator's spawn-tree face (child-run submission + wake).
    pub child_runs: Arc<dyn TurnSpawnTreePort>,
    pub host_factory: Arc<RebornLoopDriverHostFactory<S, G>>,
    pub scheduler_handle: TurnRunSchedulerHandle,
}

#[derive(Debug)]
pub enum DefaultPlannedRuntimeBuildError {
    DriverRegistry(DriverRegistryError),
    PlannedDriver(DefaultPlannedDriverRegistrationError),
    RunProfile(String),
    SubagentCompletion(String),
    SteeringReconcileObserver(String),
    AfterTurnHooks(String),
}

impl fmt::Display for DefaultPlannedRuntimeBuildError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DriverRegistry(error) => write!(formatter, "driver registry failed: {error}"),
            Self::PlannedDriver(error) => write!(formatter, "planned driver failed: {error}"),
            Self::RunProfile(error) => write!(formatter, "run profile resolver failed: {error}"),
            Self::SubagentCompletion(error) => {
                write!(formatter, "subagent completion wiring failed: {error}")
            }
            Self::SteeringReconcileObserver(error) => {
                write!(
                    formatter,
                    "steering reconcile observer wiring failed: {error}"
                )
            }
            Self::AfterTurnHooks(error) => {
                write!(formatter, "after-turn hook wiring failed: {error}")
            }
        }
    }
}

impl Error for DefaultPlannedRuntimeBuildError {}

impl From<DriverRegistryError> for DefaultPlannedRuntimeBuildError {
    fn from(error: DriverRegistryError) -> Self {
        Self::DriverRegistry(error)
    }
}

impl From<DefaultPlannedDriverRegistrationError> for DefaultPlannedRuntimeBuildError {
    fn from(error: DefaultPlannedDriverRegistrationError) -> Self {
        Self::PlannedDriver(error)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProductLiveRuntimeReadinessComponent {
    ModelRouteResolver,
    InputQueue,
    CancellationFactory,
    IdentityContextSource,
    ModelPolicyGuard,
    ModelBudgetAccountant,
    SafetyContext,
}

impl ProductLiveRuntimeReadinessComponent {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ModelRouteResolver => "model_route_resolver",
            Self::InputQueue => "input_queue",
            Self::CancellationFactory => "cancellation_factory",
            Self::IdentityContextSource => "identity_context_source",
            Self::ModelPolicyGuard => "model_policy_guard",
            Self::ModelBudgetAccountant => "model_budget_accountant",
            Self::SafetyContext => "safety_context",
        }
    }
}

#[derive(Debug)]
pub enum ProductLiveRuntimeBuildError {
    Missing(ProductLiveRuntimeReadinessComponent),
    Inert(ProductLiveRuntimeReadinessComponent),
    Probe {
        component: ProductLiveRuntimeReadinessComponent,
        source: AgentLoopHostError,
    },
    Runtime(DefaultPlannedRuntimeBuildError),
}

impl fmt::Display for ProductLiveRuntimeBuildError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing(component) => {
                write!(
                    formatter,
                    "product live runtime missing {}",
                    component.as_str()
                )
            }
            Self::Inert(component) => {
                write!(
                    formatter,
                    "product live runtime has inert {}",
                    component.as_str()
                )
            }
            Self::Probe { component, source } => {
                write!(
                    formatter,
                    "product live runtime could not probe {}: {}",
                    component.as_str(),
                    source,
                )
            }
            Self::Runtime(error) => write!(formatter, "{error}"),
        }
    }
}

impl Error for ProductLiveRuntimeBuildError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Probe { source, .. } => Some(source),
            Self::Runtime(error) => Some(error),
            Self::Missing(_) | Self::Inert(_) => None,
        }
    }
}

pub fn build_product_live_planned_runtime<G>(
    mut parts: DefaultPlannedRuntimeParts<G>,
) -> Result<RebornRuntimeLoopComposition<dyn SessionThreadService, G>, ProductLiveRuntimeBuildError>
where
    G: HostManagedModelGateway + ?Sized + Send + Sync + 'static,
{
    if parts.model_route_resolver.is_none() {
        return Err(ProductLiveRuntimeBuildError::Missing(
            ProductLiveRuntimeReadinessComponent::ModelRouteResolver,
        ));
    }
    if parts.input_queue.is_none() {
        return Err(ProductLiveRuntimeBuildError::Missing(
            ProductLiveRuntimeReadinessComponent::InputQueue,
        ));
    }
    if parts.model_policy_guard.is_none() {
        return Err(ProductLiveRuntimeBuildError::Missing(
            ProductLiveRuntimeReadinessComponent::ModelPolicyGuard,
        ));
    }
    if parts.model_budget_accountant.is_none() {
        return Err(ProductLiveRuntimeBuildError::Missing(
            ProductLiveRuntimeReadinessComponent::ModelBudgetAccountant,
        ));
    }
    if parts.safety_context.is_none() {
        return Err(ProductLiveRuntimeBuildError::Missing(
            ProductLiveRuntimeReadinessComponent::SafetyContext,
        ));
    }
    let Some(cancellation_factory) = parts.cancellation_factory.clone() else {
        return Err(ProductLiveRuntimeBuildError::Missing(
            ProductLiveRuntimeReadinessComponent::CancellationFactory,
        ));
    };
    let readiness =
        verify_product_live_cancellation_probe(cancellation_factory.as_ref()).map_err(|error| {
            ProductLiveRuntimeBuildError::Probe {
                component: ProductLiveRuntimeReadinessComponent::CancellationFactory,
                source: error,
            }
        })?;
    if readiness != ProductLiveCancellationReadiness::ExternallyControllable {
        return Err(ProductLiveRuntimeBuildError::Inert(
            ProductLiveRuntimeReadinessComponent::CancellationFactory,
        ));
    }
    let agent_turn_runtime: Arc<dyn AgentTurnRuntimePort> =
        Arc::new(parts.process_system.agent_turn_runtime());
    let await_dependent_run_evidence: Arc<dyn AwaitDependentRunEvidenceStore> =
        parts.subagent_await_edge_evidence.clone();
    parts.loop_exit_evidence = Arc::new(
        ThreadCheckpointLoopExitEvidencePort::new_with_thread_scope(
            Arc::clone(&parts.thread_service),
            agent_turn_runtime,
            Arc::clone(&parts.loop_checkpoint_store),
            await_dependent_run_evidence,
            parts.thread_scope.clone(),
        )
        .with_cancellation_factory(cancellation_factory),
    );
    build_default_planned_runtime(parts).map_err(ProductLiveRuntimeBuildError::Runtime)
}

fn non_production_noop_safety_context() -> InstructionSafetyContext {
    tracing::debug!(
        "using standaloneelopment no-op instruction safety context; configure a real instruction safety scanner before product-live use"
    );
    InstructionSafetyContext::non_production_noop()
}

pub fn build_default_planned_runtime<G>(
    parts: DefaultPlannedRuntimeParts<G>,
) -> Result<
    RebornRuntimeLoopComposition<dyn SessionThreadService, G>,
    DefaultPlannedRuntimeBuildError,
>
where
    G: HostManagedModelGateway + ?Sized + Send + Sync + 'static,
{
    build_default_planned_runtime_inner(parts)
}

fn build_default_planned_runtime_inner<G>(
    parts: DefaultPlannedRuntimeParts<G>,
) -> Result<
    RebornRuntimeLoopComposition<dyn SessionThreadService, G>,
    DefaultPlannedRuntimeBuildError,
>
where
    G: HostManagedModelGateway + ?Sized + Send + Sync + 'static,
{
    let mut registry = DriverRegistry::new();
    register_default_text_only_driver(&mut registry, parts.config.text_only_driver)?;
    let family_registry = build_loop_family_registry_with_overrides(
        parts.config.planned_default_iteration_limit,
        parts.config.planned_model_availability_retry_attempts,
    )
    .map_err(|error| {
        DefaultPlannedRuntimeBuildError::PlannedDriver(
            DefaultPlannedDriverRegistrationError::DriverBuild(
                AgentLoopDriverError::InvalidRequest {
                    reason: error.to_string(),
                },
            ),
        )
    })?;
    register_default_planned_driver(&mut registry, Arc::clone(&family_registry))?;
    register_subagent_planned_driver(&mut registry, Arc::clone(&family_registry))?;
    register_unbound_planned_driver(&mut registry, Arc::clone(&family_registry))?;
    register_unbound_structured_planned_driver(&mut registry, family_registry)?;
    let driver_registry = Arc::new(registry);

    let resolver = Arc::new(
        default_planned_run_profile_resolver()
            .map_err(|error| DefaultPlannedRuntimeBuildError::RunProfile(error.to_string()))?,
    );
    let run_profile_resolver: Arc<dyn RunProfileResolver> = resolver;

    let process_system = parts.process_system.clone();
    let agent_turn_runtime = Arc::new(process_system.agent_turn_runtime());
    let cancellation_factory: Arc<dyn RunCancellationFactory> =
        parts.cancellation_factory.clone().unwrap_or_else(|| {
            Arc::new(AgentTurnRunCancellationFactory::new(
                agent_turn_runtime.clone() as Arc<dyn AgentTurnRuntimePort>,
            ))
        });

    // Resolve the scheduler wake wiring BEFORE building the coordinator, breaking
    // the coordinator↔scheduler build-order cycle.  The coordinator receives the
    // real notifier immediately; the channel is held in the carrier and passed to
    // `start_with_channel` via `SchedulerWakeWiring::start` after the executor is built.
    //
    // When a caller pre-minted the wiring (e.g. the production composition path
    // that must satisfy `HostRuntimeServices.with_turn_run_wake_notifier_dyn`
    // before this function runs), use it directly so the coordinator and the
    // scheduler share the exact same channel.  Otherwise mint a fresh carrier.
    let wake_wiring = parts
        .scheduler_wake_wiring
        .unwrap_or_else(SchedulerWakeWiring::channel);
    let scheduler_notifier_base: Arc<dyn TurnRunWakeNotifier> = wake_wiring.notifier();
    // Fan out each coordinator wake to BOTH the scheduler and the exact
    // cancellation factory installed on the loop host. Without this shared
    // instance, the scheduler still wakes but retained run handles never flip
    // on `cancel_run`.
    let wake_notifier: Arc<dyn TurnRunWakeNotifier> = Arc::new(CompositeTurnRunWakeNotifier::new(
        scheduler_notifier_base,
        Arc::clone(&cancellation_factory),
    ));
    let subagent_await_edge_settler = Arc::clone(&parts.subagent_await_edge_settler);
    subagent_await_edge_settler
        .bind_turn_tree_store(agent_turn_runtime.clone() as Arc<dyn AgentTurnSpawnTreeRuntimePort>)
        .map_err(|error| DefaultPlannedRuntimeBuildError::SubagentCompletion(error.to_string()))?;
    let subagent_completion_observer: Arc<dyn TurnCommittedEventObserver> =
        Arc::clone(&subagent_await_edge_settler).as_turn_committed_event_observer();
    process_system
        .subscribe_process_observer(Arc::new(AgentTurnProcessCommitObserver::new(
            subagent_completion_observer,
            parts.turn_event_sink.clone(),
        )))
        .map_err(DefaultPlannedRuntimeBuildError::SubagentCompletion)?;
    if let Some(reconcile) = parts.input_queue_reconcile.clone() {
        // Completeness net over the transition-port decoration below: the
        // scheduler/supervisor terminalizes crash-reclaimed and panicked runs
        // through the raw runtime handle, but every terminal transition lands
        // in the journal, and observer delivery is durable (cursor-tracked,
        // retried, replayed across restarts). Reconciliation is idempotent,
        // so double delivery with the decorator is a no-op.
        process_system
            .subscribe_process_observer(Arc::new(
                crate::steering_reconcile::SteeringReconcileCommitObserver::new(reconcile),
            ))
            .map_err(DefaultPlannedRuntimeBuildError::SteeringReconcileObserver)?;
    }
    let base_coordinator = DefaultTurnCoordinator::new(Arc::clone(&agent_turn_runtime))
        .with_run_profile_resolver(Arc::clone(&run_profile_resolver))
        .with_wake_notifier(Arc::clone(&wake_notifier))
        .with_process_runtime(agent_turn_runtime.as_ref().clone())
        .with_prepared_context_source(Arc::new(
            ironclaw_threads::ThreadServicePreparedContextSource::new(Arc::clone(
                &parts.thread_service,
            )),
        ));
    let base_coordinator_arc = Arc::new(base_coordinator);
    let child_runs: Arc<dyn TurnSpawnTreePort> = base_coordinator_arc.clone();
    let spawn_tree = Arc::clone(&child_runs);
    let coordinator: Arc<dyn ironclaw_turns::TurnCoordinator> = base_coordinator_arc;
    subagent_await_edge_settler
        .bind_coordinator(Arc::clone(&coordinator))
        .map_err(|error| DefaultPlannedRuntimeBuildError::SubagentCompletion(error.to_string()))?;

    // The host factory needs the spawn-tree superset: besides cancellation
    // observation it reads the claimed run's journal record to fence transcript
    // writes on the lease the run was actually claimed under.
    let agent_turn_runtime_port: Arc<dyn AgentTurnSpawnTreeRuntimePort> =
        agent_turn_runtime.clone();
    let subagent_prompt_source: Arc<dyn SubagentPromptMaterialSource> =
        Arc::new(GateBackedSubagentPromptMaterialSource::new(
            process_system.inputs(),
            Arc::clone(&parts.thread_service),
        ));
    let subagent_prompt_composer = SubagentPromptComposer::new(Arc::clone(&subagent_prompt_source));
    let spawn_decorator = Arc::new(SubagentSpawnCapabilityDecorator::new(
        SubagentSpawnDeps {
            coordinator: Arc::clone(&coordinator) as Arc<dyn ironclaw_turns::TurnCoordinator>,
            child_runs,
            agent_turn_runtime: agent_turn_runtime.clone()
                as Arc<dyn AgentTurnSpawnTreeRuntimePort>,
            thread_service: Arc::clone(&parts.thread_service),
            await_edge_writer: Arc::clone(&parts.subagent_await_edge_writer),
            definition_resolver: Arc::clone(&parts.subagent_definition_resolver),
            spawn_input_codec: Arc::clone(&parts.subagent_spawn_input_codec),
            result_writer: Arc::clone(&parts.capability_result_writer),
        },
        parts.subagent_spawn_limits,
        flavors::builtin_flavor_catalog(),
    )?);
    // Resolve once inside the runner-private factory below, then thread the
    // exact same Arc through disclosure and the outer profile filter.
    let capability_surface_resolver: Arc<dyn CapabilitySurfaceProfileResolver> =
        Arc::new(SubagentCapabilitySurfaceResolver::new(
            parts.capability_surface_resolver,
            Arc::clone(&subagent_prompt_source),
        ));
    let tool_disclosure_decorator = if parts.config.tool_disclosure.is_enabled() {
        tracing::debug!(
            target: "ironclaw::reborn::runtime",
            mode = ?parts.config.tool_disclosure,
            "reborn tool disclosure decorator wired"
        );
        Some(Arc::new(ToolDisclosureCapabilityDecorator::new(
            Arc::clone(&parts.capability_result_writer),
            parts.config.tool_disclosure,
            Arc::clone(&parts.config.tool_mentions),
        )))
    } else {
        None
    };
    // TEMP(disable-spawn-subagents): explicit composition decision to remove the
    // spawn_subagent capability from the model-facing surface across all
    // profiles. The ids are folded into the one resolved policy below, after
    // spawn decoration and before disclosure. Override `disabled_capability_ids`
    // to re-enable it in targeted regression harnesses.
    let global_denied = parts.config.disabled_capability_ids.clone();
    let scheduler_config = turn_run_scheduler_config(&parts.config);
    // Issue #5505: a scheduled-trigger fire must not be able to create,
    // remove, pause, or resume triggers (read-only trigger_list stays
    // available). These ids are folded into that run's one resolved policy only
    // for the `scheduled_trigger` capability-surface profile.
    let scheduled_trigger_denied = SCHEDULED_TRIGGER_DENIED_CAPABILITY_IDS
        .iter()
        .map(|id| CapabilityId::new(*id))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| DefaultPlannedRuntimeBuildError::RunProfile(error.to_string()))?;
    let unattended_denied = parts.config.unattended_denied_capability_ids.clone();
    let unbound_denied = UNBOUND_DENIED_CAPABILITY_IDS
        .iter()
        .chain(ironclaw_host_runtime::TRIGGER_MUTATION_CAPABILITY_IDS)
        .map(|id| CapabilityId::new(*id))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| DefaultPlannedRuntimeBuildError::RunProfile(error.to_string()))?;
    let capability_factory: Arc<dyn LoopCapabilityPortFactory> =
        Arc::new(RuntimeProfiledCapabilityPortFactory {
            inner: parts.capability_factory,
            surface_resolver: capability_surface_resolver,
            spawn_decorator,
            tool_disclosure_decorator,
            global_denied,
            scheduled_trigger_denied,
            unbound_denied,
            unattended_denied,
            declarations_thread_service: Arc::clone(&parts.thread_service),
            tool_disclosure_profile_pins: parts.config.tool_disclosure_profile_pins,
        });
    let safety_context = parts
        .safety_context
        .unwrap_or_else(non_production_noop_safety_context);
    // Keep a copy of the thread scope before it is moved into the host factory
    // below: the `after_turn` hook wiring is invoked further down, once the
    // coordinator exists, and needs the same default agent/project axes.
    let after_turn_thread_scope = parts.thread_scope.clone();
    // Build the after-turn memory recorder before `parts.thread_scope` is moved
    // into the host factory below. Present only when a bound memory
    // provider was resolved; it owner-rewrites the base thread scope per run
    // before reading the just-finished exchange back.
    let after_turn_memory_recorder = parts.after_turn_memory_writer.clone().map(|memory_writer| {
        Arc::new(crate::after_turn_memory::AfterTurnMemoryRecorder::new(
            Arc::clone(&parts.thread_service),
            memory_writer,
            parts.thread_scope.clone(),
        ))
    });
    let mut host_factory = RebornLoopDriverHostFactory::new(
        Arc::clone(&parts.thread_service),
        parts.thread_scope,
        Arc::clone(&parts.model_gateway),
        agent_turn_runtime_port,
        Arc::clone(&parts.loop_checkpoint_store),
        parts.milestone_sink,
        parts.config.host,
        safety_context,
    )
    .with_resolved_profiled_capability_port_factory(capability_factory)
    .with_subagent_prompt_composer(subagent_prompt_composer)
    .with_driver_requirements(driver_registry.requirements_snapshot());
    if let Some(resolver) = parts.model_route_resolver {
        host_factory = host_factory.with_model_route_resolver(resolver);
    }
    host_factory = host_factory.with_cancellation_factory(cancellation_factory);
    if let Some(port) = parts.attachment_read_port {
        host_factory = host_factory.with_attachment_read_port(port);
    }
    if let Some(port) = parts.tool_image_port {
        host_factory = host_factory.with_tool_image_port(port);
    }
    if let Some(sink) = parts.prompt_diagnostic_sink {
        host_factory = host_factory.with_prompt_diagnostic_sink(sink);
    }
    if let Some(port) = parts.reply_attachment_intent_port {
        host_factory = host_factory.with_reply_attachment_intent_port(port);
    }
    if let Some(source) = parts.skill_context_source {
        host_factory = host_factory.with_skill_context_source(source);
    }
    if let Some(queue) = parts.input_queue {
        host_factory = host_factory.with_input_queue(queue);
    }
    if let Some(guard) = parts.model_policy_guard {
        host_factory = host_factory.with_model_policy_guard(guard);
    }
    if let Some(accountant) = parts.model_budget_accountant {
        host_factory = host_factory.with_model_budget_accountant(accountant);
    }
    if let Some(factory) = parts.hook_dispatcher_builder_factory {
        host_factory = host_factory.with_run_scoped_hook_dispatcher_builder_factory(factory);
    }
    if let Some(provider) = parts.communication_context_provider {
        host_factory = host_factory.with_communication_context_provider(provider);
    }
    if let Some(sink) = parts.hook_security_audit_sink {
        host_factory = host_factory.with_hook_security_audit_sink(sink);
    }
    host_factory = host_factory.with_identity_context_source(parts.identity_context_source);
    host_factory = host_factory.with_user_profile_source(parts.user_profile_source);
    if let Some(service) = parts.memory_context_service {
        host_factory = host_factory.with_memory_context_service(service);
    }
    let host_factory = Arc::new(host_factory);

    let mut process_transition_port: Arc<
        dyn ProcessTransitionPort<Error = ironclaw_turns::TurnError>,
    > = process_system.transitions();
    if let Some(reconcile) = parts.input_queue_reconcile {
        // Decorate the ONE transition port every terminal path flows through
        // (loop-exit apply, executor/scheduler failure fallbacks), so a run
        // that ends without a cancel still closes and reclaims its steering
        // queue.
        process_transition_port = Arc::new(
            crate::steering_reconcile::SteeringReconcilingProcessTransitions::new(
                process_transition_port,
                reconcile,
            ),
        );
    }
    let loop_exit_applier = Arc::new(LoopExitApplier::new(
        Arc::clone(&process_transition_port),
        parts.loop_exit_evidence,
    ));
    let mut executor = RebornTurnRunExecutor::new(
        Arc::clone(&loop_exit_applier),
        Arc::clone(&driver_registry),
        host_factory.clone() as Arc<dyn crate::turn_runner::HostFactory>,
        parts.gate_record_store.clone(),
        Arc::clone(&subagent_await_edge_settler),
    );
    if let Some(recorder) = after_turn_memory_recorder {
        executor = executor.with_after_turn_memory_recorder(recorder);
    }
    if let Some(wiring) = parts.after_turn_hook_wiring {
        let dispatchers = wiring(AfterTurnHookDeps {
            thread_service: Arc::clone(&parts.thread_service),
            coordinator: Arc::clone(&coordinator),
            thread_scope: after_turn_thread_scope,
        })
        .map_err(DefaultPlannedRuntimeBuildError::AfterTurnHooks)?;
        executor = executor.with_after_turn_hook_dispatcher_factory(dispatchers);
    }
    let executor = Arc::new(executor);
    let scheduler = TurnRunScheduler::new_with_process_runtime(
        process_system.runtime(),
        executor,
        scheduler_config,
    );
    let scheduler_handle = wake_wiring.start(scheduler);

    Ok(
        RebornRuntimeLoopComposition::<dyn SessionThreadService, G> {
            driver_registry,
            run_profile_resolver,
            coordinator,
            child_runs: spawn_tree,
            host_factory,
            scheduler_handle,
        },
    )
}

/// Issue #5505: a scheduled-trigger fire runs through the same agent loop as
/// an interactive turn, but must not be able to create/remove/pause/resume/run
/// triggers (a fire mutating the trigger fleet is exactly the reported "a
/// routine that creates routines" bug). Read-only
/// [`ironclaw_host_runtime::TRIGGER_LIST_CAPABILITY_ID`] is intentionally
/// excluded from this list. Folded into the one resolved host-API policy for
/// the
/// [`crate::planned_driver_factory::SCHEDULED_TRIGGER_CAPABILITY_SURFACE_PROFILE_ID`]
/// only.
const SCHEDULED_TRIGGER_DENIED_CAPABILITY_IDS: &[&str] =
    ironclaw_host_runtime::TRIGGER_MUTATION_CAPABILITY_IDS;

/// Unbound runs execute a prepared context with no conversation and no
/// interactive principal: spawning subagents from one is denied outright
/// (the spawn tree is a conversation-lane feature), and trigger mutators
/// stay denied for the same reason a fire's are — a background run minting
/// more background work is the runaway class this lane must not open.
/// (Plus [`ironclaw_host_runtime::TRIGGER_MUTATION_CAPABILITY_IDS`].)
const UNBOUND_DENIED_CAPABILITY_IDS: &[&str] =
    &[ironclaw_loop_host::DEFAULT_SPAWN_SUBAGENT_CAPABILITY_ID];

/// Runner-private per-run factory that preserves the canonical wrapper order
/// while passing one resolved policy directly to every consumer that needs
/// it. The neutral loop-host decorator contract remains synchronous.
struct RuntimeProfiledCapabilityPortFactory {
    inner: Arc<dyn LoopCapabilityPortFactory>,
    surface_resolver: Arc<dyn CapabilitySurfaceProfileResolver>,
    spawn_decorator: Arc<dyn LoopCapabilityPortDecorator>,
    tool_disclosure_decorator: Option<Arc<ToolDisclosureCapabilityDecorator>>,
    global_denied: Vec<CapabilityId>,
    scheduled_trigger_denied: Vec<CapabilityId>,
    unbound_denied: Vec<CapabilityId>,
    /// Capability ids denied to a run that declared `require_no_approval`,
    /// for capabilities the surface policy cannot gate (see the config field).
    unattended_denied: Vec<CapabilityId>,
    /// Declared-tools source for unbound runs: the prepared-context record
    /// journaled beside the run's thread. Non-empty declared tools narrow the
    /// resolved surface to exactly that allowlist.
    declarations_thread_service: Arc<dyn SessionThreadService>,
    tool_disclosure_profile_pins: HashMap<CapabilitySurfaceProfileId, Vec<CapabilityId>>,
}

#[async_trait::async_trait]
impl LoopCapabilityPortFactory for RuntimeProfiledCapabilityPortFactory {
    async fn create_capability_port(
        &self,
        run_context: &LoopRunContext,
    ) -> Result<Arc<dyn LoopCapabilityPort>, AgentLoopHostError> {
        let mut policy = self
            .surface_resolver
            .resolve(run_context)
            .await
            .map_err(capability_resolve_error_to_agent_host_error)?;
        // What the run itself declared by name: an unattended run is offered
        // capabilities that would run unasked (a private read of the
        // person's screen) only from this list (`unattended` below).
        let mut declared: Vec<CapabilityId> = Vec::new();
        let execution_policy = run_context
            .product_context
            .as_ref()
            .and_then(|context| context.execution_policy.as_ref());
        if let Some(allowed) = execution_policy
            .and_then(|execution_policy| execution_policy.allowed_capability_ids.as_ref())
        {
            policy = policy.narrow_to_capability_ids(allowed.iter().cloned());
            declared.extend(allowed.iter().cloned());
        }
        // Screen reads the automation declared: named for the unattended
        // rule, never narrowing the rest of the surface.
        if let Some(execution_policy) = execution_policy {
            declared.extend(execution_policy.computer_use_reads.iter().cloned());
        }
        let mut denied = self.global_denied.clone();
        let surface_profile_id = run_context
            .resolved_run_profile
            .capability_surface_profile_id
            .as_str();
        // Nobody started these runs by hand, so nobody watches them: a
        // trusted trigger fire (scheduled, or "Run now"), and every unbound
        // run (suggestions, memory curation passes, the OpenAI-compatible
        // API). Approval-gated capabilities may still park a fire.
        let scheduled = surface_profile_id
            == crate::planned_driver_factory::SCHEDULED_TRIGGER_CAPABILITY_SURFACE_PROFILE_ID
            || run_context.product_context.as_ref().is_some_and(|context| {
                context.origin == ironclaw_host_api::turn::TurnOriginKind::ScheduledTrigger
            });
        let unbound = surface_profile_id
            == crate::planned_driver_factory::UNBOUND_CAPABILITY_SURFACE_PROFILE_ID;
        if surface_profile_id
            == crate::planned_driver_factory::SCHEDULED_TRIGGER_CAPABILITY_SURFACE_PROFILE_ID
        {
            denied.extend(self.scheduled_trigger_denied.iter().cloned());
        }
        if unbound {
            denied.extend(self.unbound_denied.iter().cloned());
            // Declared-tools allowlist: a prepared context that names its
            // tools narrows the surface to exactly that set (the denies
            // above still subtract). Empty declared tools keep the default
            // unbound surface. A read failure fails the host build closed —
            // running an unbound turn against an unknown declaration set
            // would silently widen its surface.
            let declarations = ironclaw_threads::read_declarations_for_run_scope(
                self.declarations_thread_service.as_ref(),
                &run_context.scope,
            )
            .await
            .map_err(|error| {
                // debug!, not warn!: background diagnostics stay off the REPL.
                // Stable summary, no backend detail (redaction discipline).
                tracing::debug!(%error, "unbound declarations read failed");
                AgentLoopHostError::new(
                    ironclaw_loop_contracts::AgentLoopHostErrorKind::Unavailable,
                    "unbound declarations read failed",
                )
            })?;
            if let Some(declarations) = declarations {
                if !declarations.tools.is_empty() {
                    declared.extend(declarations.tools.iter().cloned());
                    let allowed = policy.capability_ids.clone().intersect(
                        ironclaw_host_api::capability_surface::CapabilityIdScope::only(
                            declarations.tools,
                        ),
                    );
                    policy = policy.with_capability_ids(allowed);
                }
                // No human is present, so an approval-gated capability is a
                // run that PARKS, not one that asks: drop those from the
                // surface (and with them every synthetic declared mutating).
                // The decision itself stays with the kernel
                // authorizer — this only sets the input it already consumes,
                // so "auto-approved" means exactly what the user's own
                // settings say, uniformly across built-ins, extensions, and
                // MCP servers.
                //
                // This deliberately does NOT restrict effects. Product
                // decision (#7812): the run may reach every capability the
                // user has auto-approved, and read/list-only behaviour is
                // carried by the prompt. Note the consequence — the approval
                // hard floor is only Financial/ModifyApproval/ModifyBudget and
                // global auto-approve defaults on, so this surface includes
                // write-effect capabilities such as shell and outbound
                // delivery.
                if declarations.require_no_approval {
                    policy = policy
                        .without_approval_gated()
                        .deny_capability_ids(self.unattended_denied.iter().cloned());
                }
            }
        }
        if scheduled || unbound {
            policy = policy.unattended(declared);
        }
        policy = policy.deny_capability_ids(denied);
        let policy = Arc::new(policy);
        let mut capabilities = self
            .inner
            .create_capability_port_with_surface_policy(run_context, Arc::clone(&policy))
            .await?;
        capabilities = self.spawn_decorator.decorate(run_context, capabilities);
        capabilities = apply_capability_surface_policy(capabilities, Arc::clone(&policy));
        if let Some(decorator) = self.tool_disclosure_decorator.as_ref() {
            let pins = self
                .tool_disclosure_profile_pins
                .get(
                    &run_context
                        .resolved_run_profile
                        .capability_surface_profile_id,
                )
                .cloned()
                .unwrap_or_default();
            capabilities = decorator.decorate_with_policy_and_pins(
                run_context,
                capabilities,
                Arc::clone(&policy),
                pins,
            );
        }
        Ok(capabilities)
    }
}

struct SubagentSpawnCapabilityDecorator {
    spawn_deps: Arc<SubagentSpawnDeps>,
    spawn_id: CapabilityId,
    spawn_limits: SubagentSpawnLimits,
    /// Schema precomputed once at construction time so `decorate()` does not
    /// rebuild it on every loop run.
    parameters_schema: Arc<serde_json::Value>,
}

impl SubagentSpawnCapabilityDecorator {
    fn new(
        spawn_deps: SubagentSpawnDeps,
        spawn_limits: SubagentSpawnLimits,
        flavor_catalog: Vec<SpawnSubagentFlavorDescriptor>,
    ) -> Result<Self, DefaultPlannedRuntimeBuildError> {
        let spawn_id = CapabilityId::new(ironclaw_loop_host::DEFAULT_SPAWN_SUBAGENT_CAPABILITY_ID)
            .map_err(|error| DefaultPlannedRuntimeBuildError::RunProfile(error.to_string()))?;
        let parameters_schema = Arc::new(
            ironclaw_loop_host::build_spawn_subagent_parameters_schema(&flavor_catalog),
        );
        Ok(Self {
            spawn_deps: Arc::new(spawn_deps),
            spawn_id,
            spawn_limits,
            parameters_schema,
        })
    }
}

impl LoopCapabilityPortDecorator for SubagentSpawnCapabilityDecorator {
    fn decorate(
        &self,
        run_context: &LoopRunContext,
        inner: Arc<dyn LoopCapabilityPort>,
    ) -> Arc<dyn LoopCapabilityPort> {
        // Arc::clone is a cheap ref-count bump — avoids deep-cloning the JSON
        // schema tree on every decorate() call (the schema is rendered to a
        // serde_json::Value only at the single render site in
        // spawn_tool_definition / spawn_descriptor when the model requests it).
        Arc::new(SubagentSpawnCapabilityPort::new_with_schema(
            inner,
            run_context.clone(),
            self.spawn_id.clone(),
            self.spawn_limits,
            Arc::clone(&self.spawn_deps),
            Arc::clone(&self.parameters_schema),
        ))
    }
}

#[cfg(test)]
mod tests;
