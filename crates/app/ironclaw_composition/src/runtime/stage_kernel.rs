//! Boot stage 2 — kernel: skill sources, the model gateway and budget
//! accountant, loop-exit evidence and milestones, projection services, the
//! capability host, and the steering input queue.

use super::*;

use super::assembly_support::{
    AllowAllCapabilitySurfaceResolver, append_trusted_laptop_access_audit,
};
use super::stage_substrate::Stage1SubstrateBundle;

/// The skill context the loop reads and the WebUI activation hooks drive.
#[derive(Default)]
pub(super) struct KernelSkills {
    pub(super) context_source: Option<Arc<dyn HostSkillContextSource>>,
    pub(super) activation_source: Option<Arc<ComposedSelectableSkillContextSource>>,
    pub(super) execution_adapter: Option<Arc<ComposedSkillExecutionAdapter>>,
}

/// The loop's capability ports.
pub(super) struct KernelCapabilities {
    pub(super) factory: Arc<dyn LoopCapabilityPortFactory>,
    pub(super) input_resolver: Arc<dyn LoopCapabilityInputResolver>,
    pub(super) result_writer: Arc<dyn LoopCapabilityResultWriter>,
    pub(super) surface_resolver: Arc<dyn CapabilitySurfaceProfileResolver>,
    pub(super) builtin_policy: Arc<BuiltinCapabilityPolicy>,
    pub(super) display_previews: Arc<ironclaw_assistant::projection::CapabilityDisplayPreviewStore>,
}

/// What stage 2 hands the loop and surface stages.
pub(super) struct Stage2KernelBundle {
    pub(super) skills: KernelSkills,
    pub(super) model_gateway: Arc<dyn ironclaw_loop_host::HostManagedModelGateway>,
    pub(super) llm_reload: Option<RebornLlmReloadParts>,
    pub(super) live_llm_default: Option<Arc<ironclaw_operator::LiveLlmDefault>>,
    pub(super) model_budget_accountant:
        Option<Arc<dyn ironclaw_loop_contracts::LoopModelBudgetAccountant>>,
    pub(super) loop_exit_evidence:
        Arc<ThreadCheckpointLoopExitEvidencePort<dyn SessionThreadService>>,
    pub(super) reply_projection: Arc<ironclaw_assistant::projection::reply::ReplyProjection>,
    pub(super) projection_services: RebornProjectionServices,
    pub(super) live_projection_publisher:
        Arc<ironclaw_assistant::projection::LiveProjectionPublisher>,
    pub(super) outbound_delivery_target_registry: Arc<MutableOutboundDeliveryTargetRegistry>,
    pub(super) outbound_preferences: Arc<RebornOutboundPreferencesService>,
    pub(super) milestone_sink: Arc<dyn LoopHostMilestoneSink>,
    pub(super) diagnostic_store: Arc<ironclaw_assistant::inspector_store::InMemoryDiagnosticStore>,
    pub(super) supermemory: Arc<ironclaw_supermemory::Supermemory>,
    pub(super) capabilities: KernelCapabilities,
    /// One durable steering queue: the loop's drain reader, every inbound
    /// surface's enqueue port, and the await-edge resolver's delivery lane.
    pub(super) host_input_queue:
        Arc<ironclaw_loop_host::FilesystemHostInputQueue<CompositeRootFilesystem>>,
    pub(super) steer_handoff_store:
        Arc<ironclaw_loop_host::FilesystemSteerHandoffStore<CompositeRootFilesystem>>,
}

pub(super) async fn assemble_kernel(
    input: &mut RebornRuntimeInput,
    sub: &Stage1SubstrateBundle,
) -> Result<Stage2KernelBundle, RebornRuntimeError> {
    let services = &sub.services;
    let skills = skill_sources(input, sub).await?;
    let (model_gateway, llm_reload, live_llm_default, model_budget_accountant) =
        model_gateway_and_budget(input, sub).await?;

    let parts = &sub.parts;
    let thread_scope = &sub.thread_scope;
    let actor_user_id = &sub.actor_user_id;
    let mut loop_exit_evidence = ThreadCheckpointLoopExitEvidencePort::new_with_thread_scope(
        Arc::clone(&parts.thread_service),
        Arc::clone(&parts.turn_projection) as Arc<dyn ironclaw_turns::AgentTurnRuntimePort>,
        Arc::clone(&parts.loop_checkpoint_store),
        Arc::clone(&parts.subagent_await_edge_evidence),
        thread_scope.clone(),
    );
    loop_exit_evidence = loop_exit_evidence
        .with_approval_gate_evidence(Arc::new(ApprovalRequestGateEvidence {
            approval_requests: services.approval_requests.clone(),
        }))
        .with_resource_gate_evidence(crate::observability::budget_evidence::budget_gate_evidence(
            Arc::clone(&services.budget_gate_store),
        ));
    let milestone_scope =
        DurableLoopHostMilestoneScope::from_thread_scope(thread_scope).map_err(|error| {
            RebornRuntimeError::InvalidArgument {
                reason: error.to_string(),
            }
        })?;
    // One safe reply projection per runtime: the milestone sink composes
    // every run's document into it, reply publication reads from it.
    let reply_projection = Arc::new(ironclaw_assistant::projection::reply::ReplyProjection::new());
    if sub.trusted_laptop_access {
        append_trusted_laptop_access_audit(&parts.audit_log, thread_scope, actor_user_id).await?;
    }
    let projection_services = build_reborn_projection_services(
        Arc::clone(&parts.event_log),
        sub.identity.reply_target_binding_ref.clone(),
    )
    .with_inbox_hints(Arc::clone(&sub.inbox_hints))
    .with_thread_service(Arc::clone(&parts.thread_service))
    // A run parked on the native `ask_user` call projects as a form.
    .with_external_tool_catalog(Arc::clone(&services.external_tool_catalog))
    .with_approval_requests(services.approval_requests.clone());
    let live_projection_publisher =
        projection_services.live_projection_publisher(actor_user_id.clone());
    // The authenticated-session channel's reply sink publishes reconciled
    // reply revisions through the same live source the SSE/WebSocket
    // transports tail. Bound here because the binary assembled the binding
    // before this projection graph existed.
    if let Some(sink) = services.projection_reply_sink.as_ref() {
        _ = sink.bind_publisher(Arc::clone(&live_projection_publisher)); // first bind wins
    }
    if let Some(skill_activation_source) = &skills.activation_source {
        skill_activation_source
            .set_activation_observer(
                projection_services
                    .skill_activation_observer(Arc::clone(&live_projection_publisher)),
            )
            .map_err(|error| RebornRuntimeError::SkillExecution(error.to_string()))?;
    }
    // The registry is created with the local-runtime services (one instance
    // per runtime) so the trigger-create hook validates per-trigger delivery
    // targets against the same registry product hosts register into.
    let outbound_delivery_target_registry = Arc::clone(&services.outbound_delivery_targets);
    let outbound_preferences = Arc::new(RebornOutboundPreferencesService::new(
        Arc::clone(&services.outbound_preferences),
        Arc::clone(&outbound_delivery_target_registry) as _,
    ));
    // Live progress reaches the browser through reply publication: the
    // milestone sink composes the safe reply document, and the
    // authenticated-session channel's projection reply sink renders each
    // revision as live projection items — the same path every channel uses.
    let milestone_sink: Arc<dyn LoopHostMilestoneSink> = Arc::new(
        ironclaw_assistant::projection::reply::ReplyProjectionMilestoneSink::new(
            Arc::new(DurableLoopHostMilestoneSink::new(
                Arc::clone(&parts.runtime_event_sink),
                milestone_scope,
            )),
            Arc::clone(&reply_projection),
        ),
    );
    let diagnostic_store =
        Arc::new(ironclaw_assistant::inspector_store::InMemoryDiagnosticStore::default());
    // Supermemory replaces local memory for callers with a key and binding;
    // a thread's profile picks its containers, the env binding is the default.
    let profile_engine = services.orchestrator.clone();
    let supermemory = ironclaw_supermemory::Supermemory::from_env_with_bindings(
        crate::RuntimeOperatorSecretValueStore::shared(Arc::clone(&services.secret_store)),
        |env| match profile_engine {
            Some(engine) => Arc::new(
                ironclaw_assistant::orchestration::ProfileSupermemoryBindings::new(engine, env),
            ),
            None => env,
        },
    )
    .map_err(|error| RebornRuntimeError::MalformedConfig {
        reason: error.to_string(),
    })?;
    #[cfg(any(test, feature = "test-support"))]
    let supermemory = input.supermemory_override.take().unwrap_or(supermemory);
    let tool_diagnostic_sink = ironclaw_loop_host::BufferedPromptDiagnosticSink::new(
        Arc::clone(&diagnostic_store) as _,
        ironclaw_loop_host::DEFAULT_TOOL_DIAGNOSTIC_QUEUE_CAPACITY,
    )
    .map_err(|reason| RebornRuntimeError::MalformedConfig { reason })?;
    let capability_host = capability_host::capability_wiring(
        services,
        Arc::clone(&parts.thread_service),
        actor_user_id.clone(),
        Arc::clone(&services.capability_policy),
        model_gateway,
        Arc::clone(&milestone_sink),
        skills.activation_source.clone(),
        Some(Arc::clone(&outbound_preferences) as _),
        input.trajectory_observer.take(),
        Some(Arc::new(tool_diagnostic_sink)),
        input.trigger_poller.enabled,
        Some(Arc::clone(&supermemory)),
        Some(Arc::clone(&sub.computer_use)),
    )?;
    _ = reply_projection.bind_display_previews(Arc::clone(&capability_host.display_previews));
    let model_gateway = capability_host.model_gateway;
    let capabilities = KernelCapabilities {
        factory: capability_host.capability_factory,
        input_resolver: capability_host.capability_input_resolver,
        result_writer: capability_host.capability_result_writer,
        surface_resolver: Arc::new(AllowAllCapabilitySurfaceResolver),
        builtin_policy: Arc::clone(&services.capability_policy),
        display_previews: capability_host.display_previews,
    };

    let (host_input_queue, steer_handoff_store) = steering_input_queue(sub, &capabilities)?;
    Ok(Stage2KernelBundle {
        skills,
        model_gateway,
        llm_reload,
        live_llm_default,
        model_budget_accountant,
        loop_exit_evidence: Arc::new(loop_exit_evidence),
        reply_projection,
        projection_services,
        live_projection_publisher,
        outbound_delivery_target_registry,
        outbound_preferences,
        milestone_sink,
        diagnostic_store,
        supermemory,
        capabilities,
        host_input_queue,
        steer_handoff_store,
    })
}

async fn skill_sources(
    input: &mut RebornRuntimeInput,
    sub: &Stage1SubstrateBundle,
) -> Result<KernelSkills, RebornRuntimeError> {
    let services = &sub.services;
    if let Some(source) = input.skill_context_source.take() {
        return Ok(KernelSkills {
            context_source: Some(source),
            ..KernelSkills::default()
        });
    }
    let runtime = services;
    let filesystem_skills = filesystem_skill_context_source(
        runtime,
        &sub.identity.tenant_id,
        input.regex_skill_activation_enabled,
    )?;
    let skill_warm_scope = sub.owner_scope();
    filesystem_skills
        .bundle_source
        .warm_system_root_descriptor_cache(&skill_warm_scope)
        .await
        .map_err(|error| RebornRuntimeError::InvalidArgument {
            reason: format!("first-party skills warmup: {error}"),
        })?;
    // Profiles: hidden skills leave IronClaw's loop, and CLI threads get
    // their profile's soul, folder and skills.
    if let Some(engine) = &services.orchestrator {
        use ironclaw_assistant::orchestration::{
            CliProfileContext, ProfileHome, ProfileSkillFilter,
        };
        filesystem_skills
            .bundle_source
            .set_run_filter(Arc::new(ProfileSkillFilter::new(Arc::clone(engine))));
        if let Some(home) = ProfileHome::from_env() {
            let skills = ironclaw_assistant::orchestration::StoreUserSkillFiles::new(
                Arc::clone(&runtime.skill_filesystem),
                skill_warm_scope,
            );
            engine.set_profile_context(Arc::new(CliProfileContext::new(home, Arc::new(skills))));
        }
    }
    Ok(KernelSkills {
        context_source: Some(filesystem_skills.source),
        activation_source: Some(filesystem_skills.activation_source),
        execution_adapter: Some(filesystem_skills.execution_adapter),
    })
}

/// The standalone first-party skill context over the runtime's skill and
/// workspace mounts. Selector policy and the source recipe live in
/// `ironclaw_loop_host`; this only lends the handles.
pub(super) fn filesystem_skill_context_source(
    runtime: &RebornRuntimeStores,
    tenant_id: &TenantId,
    regex_skill_activation_enabled: bool,
) -> Result<ironclaw_loop_host::FilesystemSkillContext<CompositeRootFilesystem>, RebornRuntimeError>
{
    // Under `ProcessBackendKind::None` (hosted multi-tenant + secure default) a skill that says
    // "run scripts/foo.py" instructs the model to do the impossible; see
    // `SkillActivationSelectorConfig::process_execution_available` and
    // docs/internal/skills/multi_tenant_enablement.md. `unwrap_or(true)` is not a fail-open:
    // `build_runtime` rejects a services input with no resolved policy long before this, so only
    // local test harnesses (which do have a shell) observe the fallback.
    let process_execution_available = runtime.runtime_policy.as_ref().is_none_or(|policy| {
        policy.process_backend != ironclaw_host_api::runtime_policy::ProcessBackendKind::None
    });
    let (injection_mode, activation_strategy) =
        ironclaw_loop_host::skill_selector_env().map_err(|error| {
            RebornRuntimeError::InvalidArgument {
                reason: error.to_string(),
            }
        })?;
    ironclaw_loop_host::filesystem_skill_context(ironclaw_loop_host::FilesystemSkillContextInput {
        skill_filesystem: Arc::clone(&runtime.skill_filesystem),
        tenant_id: tenant_id.clone(),
        selector_config: ironclaw_loop_host::skill_activation_selector_config(
            regex_skill_activation_enabled,
            injection_mode,
            activation_strategy,
            process_execution_available,
        ),
        workspace_filesystem: Arc::clone(&runtime.workspace_filesystem),
        // Staging needs the READ-WRITE workspace handle; `workspace_filesystem` is read-only.
        staging_filesystem: crate::runtime_mounts::read_write_workspace_filesystem(
            &runtime.extension_filesystem,
            &runtime.workspace_mounts,
        ),
        auto_activate_flag: Arc::clone(&runtime.skill_auto_activate_learned),
        skill_usage: runtime.skill_usage.clone(),
    })
    .map_err(|error| RebornRuntimeError::InvalidArgument {
        reason: format!("first-party skills extension source: {error}"),
    })
}

type GatewayAndBudget = (
    Arc<dyn ironclaw_loop_host::HostManagedModelGateway>,
    Option<RebornLlmReloadParts>,
    Option<Arc<ironclaw_operator::LiveLlmDefault>>,
    Option<Arc<dyn ironclaw_loop_contracts::LoopModelBudgetAccountant>>,
);

/// The cold-boot model gateway (a test override short-circuits the
/// production build entirely) and the budget accountant over its cost table.
async fn model_gateway_and_budget(
    input: &mut RebornRuntimeInput,
    sub: &Stage1SubstrateBundle,
) -> Result<GatewayAndBudget, RebornRuntimeError> {
    let services = &sub.services;
    // Caller instrumentation seam (e.g. a benchmark harness layering
    // token/reasoning capture): carry the resolved LLM's provider factory into
    // the cold-boot gateway so the wrapper wraps the swappable and stays in the
    // call path across the boot-time reload.
    let boot_provider_factory = input
        .llm
        .as_ref()
        .and_then(|resolved| resolved.provider_factory());
    // Per-thread provider routing needs the boot catalog and the operator keys.
    let provider_routes =
        input
            .boot
            .as_ref()
            .map(|boot| crate::model_gateway_assembly::ProviderRoutesInput {
                boot: boot.clone(),
                keys: ironclaw_operator::LlmKeyStore::new(
                    crate::RuntimeOperatorSecretValueStore::shared(Arc::clone(
                        &services.secret_store,
                    )),
                ),
            });
    // Explorer/planner subagents run on the configured cheap model
    // (`LLM_CHEAP_MODEL`); unset falls back to the live active model.
    let cheap_model = crate::model_gateway_assembly::boot_cheap_model(
        input.llm.as_ref().map(|resolved| resolved.config()),
    )?;
    // Building a real gateway only to discard it under a test override wastes
    // startup work (and an LLM session manager), which made timeout-sensitive
    // tests flaky.
    #[cfg(any(test, feature = "test-support"))]
    let (model_gateway, llm_cost_table, llm_reload) = match input.model_gateway_override.take() {
        Some(override_gateway) => (override_gateway, None, None),
        None => {
            build_production_model_gateway(boot_provider_factory, provider_routes, cheap_model)
                .await?
        }
    };
    #[cfg(not(any(test, feature = "test-support")))]
    let (model_gateway, llm_cost_table, llm_reload) =
        build_production_model_gateway(boot_provider_factory, provider_routes, cheap_model).await?;
    let live_llm_default = crate::model_gateway_assembly::live_llm_default(
        input.boot.as_ref(),
        llm_reload.as_ref(),
        &services.secret_store,
    );

    // The resolved cost table is the LLM-policy-derived table, a test
    // override (which wins: the test is explicit about its prices), or None —
    // in which case no accountant is built (no spend, no cascade).
    let llm_cost_table =
        llm_cost_table.map(|table| Arc::new(table) as Arc<dyn ironclaw_loop_host::ModelCostTable>);
    #[cfg(any(test, feature = "test-support"))]
    let llm_cost_table = input.model_cost_table_override.take().or(llm_cost_table);

    // `Unenforced` (the resolved trusted-laptop boundary, a policy value, not
    // the profile — §4.4) never pauses on budget gates. The accountant seeds
    // fresh accounts from `BudgetDefaults` (caller's, else compiled + env),
    // resolved and validated once here, so the daily cap applies from the
    // first model call.
    let model_budget_accountant = match (
        ironclaw_runtime_policy::budget_enforcement(&sub.runtime_policy),
        llm_cost_table,
    ) {
        (ironclaw_runtime_policy::BudgetEnforcement::Unenforced, _) | (_, None) => None,
        (_, Some(cost_table)) => {
            let defaults = match input.budget_defaults.take() {
                Some(defaults) => {
                    defaults
                        .validate()
                        .map_err(|error| RebornRuntimeError::InvalidArgument {
                            reason: format!("supplied budget defaults invalid: {error}"),
                        })?;
                    defaults
                }
                None => {
                    let defaults = ironclaw_config::BudgetDefaults::compiled_defaults()
                        .with_env()
                        .map_err(|error| RebornRuntimeError::InvalidArgument {
                            reason: format!("budget defaults env-override invalid: {error}"),
                        })?;
                    defaults
                        .validate()
                        .map_err(|error| RebornRuntimeError::InvalidArgument {
                            reason: format!("resolved budget defaults invalid: {error}"),
                        })?;
                    defaults
                }
            };
            // The accountant writes to the same broadcast-backed sink the
            // governor does, so `BudgetEvent::GateOpened` lands on the same
            // downstream projection as the governor's `Warned` / `Denied`.
            let parts = &sub.parts;
            let accountant = crate::build_default_budget_accountant(
                Arc::clone(&parts.resource_governor),
                cost_table,
                Arc::clone(&parts.budget_gate_store),
                Arc::clone(&parts.broadcast_budget_event_sink) as _,
                &defaults,
            );
            if let Some(embeddings) = &sub.services.embeddings {
                embeddings.budget.bind(accountant.embedding_budget());
            }
            Some(accountant as Arc<dyn ironclaw_loop_contracts::LoopModelBudgetAccountant>)
        }
    };
    Ok((
        model_gateway,
        llm_reload,
        live_llm_default,
        model_budget_accountant,
    ))
}

/// Steering/followup input queue: a message queued while a run is busy is
/// persisted per-run through the composed scoped filesystem, so it survives a
/// daemon restart — the scheduler re-claims the run from its checkpoint and
/// drains the persisted input. Steers a run never read are recorded as
/// durable handoffs (their own documents, beside the queue's) before the
/// run's queue closes; the thread dispatcher bound in the turn layer
/// delivers them.
type SteeringQueue = (
    Arc<ironclaw_loop_host::FilesystemHostInputQueue<CompositeRootFilesystem>>,
    Arc<ironclaw_loop_host::FilesystemSteerHandoffStore<CompositeRootFilesystem>>,
);

fn steering_input_queue(
    sub: &Stage1SubstrateBundle,
    capabilities: &KernelCapabilities,
) -> Result<SteeringQueue, RebornRuntimeError> {
    let resolver = &sub.parts.subagent_await_edge_resolver;
    // Deferred bind (`RuntimeStoreParts`'s doc comment): the resolver was
    // assembled before `capability_result_writer` existed. Bind it now,
    // exactly once, before the resolver's settler ever runs.
    resolver
        .bind_result_writer(Arc::clone(&capabilities.result_writer))
        .map_err(|error| RebornRuntimeError::MalformedConfig {
            reason: format!("await-edge resolver result writer bind failed: {error}"),
        })?;
    let owner_scope = sub.owner_scope();
    let steer_handoff_store = Arc::new(ironclaw_loop_host::FilesystemSteerHandoffStore::new(
        Arc::clone(&sub.services.scoped_filesystem),
        owner_scope.clone(),
    ));
    let host_input_queue = Arc::new(
        ironclaw_loop_host::FilesystemHostInputQueue::new(
            Arc::clone(&sub.services.scoped_filesystem),
            owner_scope,
            Arc::clone(&sub.parts.thread_service),
        )
        .with_steer_handoff(Arc::clone(&steer_handoff_store) as _),
    );
    host_input_queue
        .bind_ack_effect_handler(Arc::clone(resolver) as Arc<_>)
        .map_err(|error| RebornRuntimeError::MalformedConfig {
            reason: format!("await-edge resolver ack effect handler bind failed: {error}"),
        })?;
    // Deferred bind: background delivery enqueues a settled child's result as
    // steering input for the parent's live run through this queue.
    resolver
        .bind_input_enqueue(Arc::clone(&host_input_queue) as _)
        .map_err(|error| RebornRuntimeError::MalformedConfig {
            reason: format!("await-edge resolver input enqueue port bind failed: {error}"),
        })?;
    Ok((host_input_queue, steer_handoff_store))
}
