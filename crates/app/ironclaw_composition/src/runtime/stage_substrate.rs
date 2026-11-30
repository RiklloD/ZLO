//! Boot stage 1 — substrate: validate the input, resolve deployment, policy
//! and identity, build the runtime substrate, and subscribe every process
//! observer before the planned runtime starts replaying.

use super::*;

use super::assembly::{bootstrap_llm_mcp_from_stored_key, seed_llm_mcp_bootstrap_config};
use super::assembly_support::computer_use_config_for_boot;
use super::startup_guards::{
    ValidatedRuntimeIdentity, check_production_scheduler_wake_wiring, enforce_runtime_cutover_gate,
    validate_runtime_identity,
};
use super::store_parts::{RuntimeStoreParts, runtime_store_parts};
use crate::modules::{ModuleRegistry, SubstrateObserverStage};

/// What stage 1 hands every later stage.
pub(super) struct Stage1SubstrateBundle {
    pub(super) services: RebornRuntimeStores,
    pub(super) parts: RuntimeStoreParts,
    pub(super) deployment: DeploymentConfig,
    pub(super) runtime_policy: ironclaw_runtime_policy::EffectiveRuntimePolicy,
    pub(super) identity: ValidatedRuntimeIdentity,
    pub(super) actor_user_id: UserId,
    pub(super) thread_scope: ThreadScope,
    pub(super) memory_curation_interval_turns: Option<std::num::NonZeroU32>,
    pub(super) trusted_laptop_access: bool,
    /// Pre-minted on the production path; the planned runtime takes it.
    pub(super) scheduler_wake_wiring: Option<ironclaw_turn_runner::runtime::SchedulerWakeWiring>,
    pub(super) suggestions_store:
        Arc<ironclaw_assistant::FilesystemSuggestionsStore<CompositeRootFilesystem>>,
    pub(super) computer_use: Option<Arc<ironclaw_computer_use::ComputerUse>>,
    /// Wakes live inbox streams; projection services feed it turn events.
    pub(super) inbox_hints: Arc<ironclaw_assistant::inbox_hints::InboxHintBus>,
}

impl Stage1SubstrateBundle {
    /// The deployment owner's resource scope with a fresh invocation id.
    pub(super) fn owner_scope(&self) -> ResourceScope {
        owner_scope(&self.thread_scope, &self.actor_user_id)
    }
}

pub(super) async fn assemble_substrate(
    input: &mut RebornRuntimeInput,
    modules: &ModuleRegistry,
) -> Result<Stage1SubstrateBundle, RebornRuntimeError> {
    let services_input = input
        .services
        .take()
        .ok_or(RebornRuntimeError::InvalidArgument {
            reason: "RebornRuntimeInput.services is required".to_string(),
        })?;

    let profile = services_input.profile();
    // The deployment this build assembles, as data (§4.4/§5.6). Every axis
    // below — live-traffic admission, the cutover gate, substrate selection —
    // reads a field on this value instead of re-matching the profile.
    let deployment = services_input.deployment().clone();
    // Read before `build_runtime_substrate` consumes the input (§ the runtime
    // policy capture below, same reason).
    let memory_curation_interval_turns = services_input.memory_curation_interval_turns();
    if let Some(reason) = deployment.traffic().live_traffic_refusal(profile) {
        return Err(RebornRuntimeError::InvalidArgument { reason });
    }
    // Capture the resolved policy before `build_runtime_substrate` consumes the
    // input. Downstream wiring selects enforcement behaviour from resolved
    // policy *values* (§4.4) rather than re-branching on the deployment
    // profile, so the policy has to outlive the services input.
    let runtime_policy =
        services_input
            .runtime_policy()
            .cloned()
            .ok_or(RebornRuntimeError::InvalidArgument {
                reason: "RebornRuntimeInput.services must include a resolved runtime policy"
                    .to_string(),
            })?;

    let identity = validate_runtime_identity(std::mem::take(&mut input.identity))?;
    let services_input = services_input
        .with_local_runtime_identity(identity.tenant_id.clone(), identity.agent_id.clone());
    let (mut services_input, has_mcp_bootstrap_config) =
        seed_llm_mcp_bootstrap_config(services_input, input.llm.as_ref()).await?;
    let trusted_laptop_access = services_input.grants_trusted_laptop_access();
    let owner_id = services_input.owner_id().to_string();
    let runner = &input.runner;
    let mut max_running_by_class = BTreeMap::new();
    for (class, limit) in [
        ("scheduled_trigger", runner.max_concurrent_trigger_runs),
        ("conversation", runner.max_concurrent_conversation_runs),
        ("unbound", runner.max_concurrent_unbound_runs),
    ] {
        if let Some(limit) = limit {
            max_running_by_class.insert(ProcessConcurrencyClass::from_trusted(class), limit.get());
        }
    }
    services_input = services_input
        .with_process_concurrency_limits(ProcessConcurrencyLimits {
            max_running_per_owner: runner
                .max_concurrent_runs_per_user
                .map(std::num::NonZeroU32::get),
            max_running_by_class,
        })
        .with_ironhub_manifest_url(input.ironhub_manifest_url.clone());
    let actor_user_id =
        UserId::new(owner_id).map_err(|reason| RebornRuntimeError::InvalidArgument {
            reason: format!("user id: {reason}"),
        })?;
    let thread_scope = ThreadScope {
        tenant_id: identity.tenant_id.clone(),
        agent_id: identity.agent_id.clone(),
        project_id: input.default_project_id.take(),
        // Keep standalone runtime threads aligned with WebUI's owner-scoped
        // facade so both entrypoints drive the same runner/evidence path.
        owner_user_id: Some(actor_user_id.clone()),
        mission_id: None,
    };
    let mut services = build_runtime_substrate(services_input).await?;
    if !has_mcp_bootstrap_config {
        let owner_scope = owner_scope(&thread_scope, &actor_user_id);
        bootstrap_llm_mcp_from_stored_key(&services, input.llm.clone(), owner_scope).await?;
    }
    enforce_runtime_cutover_gate(&deployment, &services.readiness)?;

    // Extract the pre-minted scheduler wake wiring from the production
    // composition path (minted in `build_production_shaped`) so it can be
    // handed to `DefaultPlannedRuntimeParts.scheduler_wake_wiring`. The
    // standalone path leaves this `None` and `build_default_planned_runtime`
    // mints its own wiring. Production and migration-dry-run mint it so the
    // `HostRuntimeServices` notifier and the scheduler wake loop share one
    // channel; fail closed if it is missing rather than let the planned
    // runtime mint a divergent scheduler-local channel (silent contract break).
    let scheduler_wake_wiring = services.production_scheduler_wake.take();
    check_production_scheduler_wake_wiring(profile, &scheduler_wake_wiring)?;

    let parts = runtime_store_parts(&services);
    let ObserverOutputs {
        suggestions_store,
        computer_use,
        inbox_hints,
    } = subscribe_process_observers(&mut services, &parts, input, modules)?;

    Ok(Stage1SubstrateBundle {
        services,
        parts,
        deployment,
        runtime_policy,
        identity,
        actor_user_id,
        thread_scope,
        memory_curation_interval_turns,
        trusted_laptop_access,
        scheduler_wake_wiring,
        suggestions_store,
        computer_use,
        inbox_hints,
    })
}

fn owner_scope(thread_scope: &ThreadScope, actor_user_id: &UserId) -> ResourceScope {
    ResourceScope {
        tenant_id: thread_scope.tenant_id.clone(),
        user_id: actor_user_id.clone(),
        agent_id: Some(thread_scope.agent_id.clone()),
        project_id: thread_scope.project_id.clone(),
        mission_id: None,
        thread_id: None,
        invocation_id: InvocationId::new(),
    }
}

fn observer_error<E: std::fmt::Display>(what: &str) -> impl FnOnce(E) -> RebornRuntimeError + '_ {
    move |error| RebornRuntimeError::MalformedConfig {
        reason: format!("{what} wiring failed: {error}"),
    }
}

struct ObserverOutputs {
    suggestions_store: Arc<ironclaw_assistant::FilesystemSuggestionsStore<CompositeRootFilesystem>>,
    computer_use: Option<Arc<ironclaw_computer_use::ComputerUse>>,
    inbox_hints: Arc<ironclaw_assistant::inbox_hints::InboxHintBus>,
}

/// Subscribe every process observer — built-in, then each module's — before
/// the planned runtime starts, so replay covers both prior terminal commits
/// and runs submitted immediately after startup.
fn subscribe_process_observers(
    services: &mut RebornRuntimeStores,
    parts: &RuntimeStoreParts,
    input: &mut RebornRuntimeInput,
    modules: &ModuleRegistry,
) -> Result<ObserverOutputs, RebornRuntimeError> {
    // Shared inbox invalidation bus: wraps the notification store so every
    // notification write wakes live `GET /api/webchat/v2/inbox/events` streams,
    // and is handed to `projection_services` so turn lifecycle events feed it.
    let inbox_hints = Arc::new(ironclaw_assistant::inbox_hints::InboxHintBus::new());
    services.notification_inbox = Arc::new(
        ironclaw_assistant::inbox_hints::NotifyingNotificationInbox::new(
            Arc::clone(&services.notification_inbox),
            Arc::clone(&inbox_hints),
        ),
    );
    let processes = &parts.processes;
    let thread_service = &parts.thread_service;
    let journal = processes.journal();
    // Suggestion generation is an ordinary durable AgentTurn; its
    // materializer replays prior terminal commits too.
    let suggestions_store = Arc::new(ironclaw_assistant::FilesystemSuggestionsStore::new(
        Arc::clone(&parts.scoped_filesystem),
    ));
    processes
        .subscribe_process_observer(Arc::new(SuggestionsProcessCommitObserver::new(
            Arc::clone(&suggestions_store) as _,
            Arc::clone(thread_service),
        )))
        .map_err(observer_error("suggestion generation observer"))?;
    // Computer use is on when the engine is bundled, installed (plugin) or configured; a thread's Stop ends its session.
    let zlo_home = input.boot.as_ref().map(|boot| boot.home().path());
    let computer_use = ironclaw_computer_use::ComputerUseConfig::from_env(zlo_home)
        .map_err(|error| RebornRuntimeError::MalformedConfig {
            reason: error.to_string(),
        })?
        .map(|config| {
            Arc::new(ironclaw_computer_use::ComputerUse::new(
                computer_use_config_for_boot(input.boot.as_ref(), config),
            ))
        });
    #[cfg(any(test, feature = "test-support"))]
    let computer_use = input.computer_use_override.take().or(computer_use);
    if let Some(computer_use) = &computer_use {
        processes
            .subscribe_process_observer(ironclaw_assistant::computer_use::stop_observer(
                computer_use,
            ))
            .map_err(observer_error("computer use stop observer"))?;
    }
    if let Some(engine) = &services.orchestrator {
        // Turn lifecycle for the orchestrator, replayed from the durable cursor.
        processes
            .subscribe_process_observer(Arc::new(
                ironclaw_assistant::orchestration::OrchestratorProcessObserver::new(Arc::clone(
                    engine,
                )),
            ))
            .map_err(observer_error("orchestrator turn observer"))?;
        // Goal checks run where the shell runs, under the shell's approvals.
        engine.set_goal_check_runner(Arc::new(
            crate::goal_check_runner::HostGoalCheckRunner::new(
                services.shell_process_port.clone(),
                capability_host::approval_settings(services),
            ),
        ));
    }
    let inbox = &services.notification_inbox;
    processes
        .subscribe_process_observer(Arc::new(
            RunOutcomeProcessCommitObserver::new(Arc::clone(inbox), Arc::clone(thread_service))
                .with_process_journal_source(Arc::clone(&journal)),
        ))
        .map_err(observer_error("run outcome notification observer"))?;
    processes
        .subscribe_process_observer(Arc::new(
            AuthNotificationBackfillProcessCommitObserver::new(
                Arc::clone(inbox),
                Arc::clone(&journal),
            ),
        ))
        .map_err(observer_error("auth notification backfill observer"))?;
    processes
        .subscribe_process_observer(Arc::new(
            ApprovalNotificationBackfillProcessCommitObserver::new(
                Arc::clone(inbox),
                Arc::clone(thread_service),
            ),
        ))
        .map_err(observer_error("approval notification backfill observer"))?;
    processes
        .subscribe_process_observer(Arc::new(ResourceBlockBackfillProcessCommitObserver::new(
            Arc::clone(inbox),
            Arc::clone(thread_service),
            journal,
        )))
        .map_err(observer_error("resource-block notification backfill"))?;
    modules.run_substrate_observers(&mut SubstrateObserverStage { processes })?;
    Ok(ObserverOutputs {
        suggestions_store,
        computer_use,
        inbox_hints,
    })
}
