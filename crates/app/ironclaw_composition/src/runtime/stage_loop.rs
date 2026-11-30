//! Boot stage 3 — loop: hooks and turn-event sinks, the bound memory
//! provider and its page/re-embed wiring, the communication context, the
//! prompt identity, and the planned-runtime config the assembly hands to
//! `build_default_planned_runtime`; then the turn layer over the started
//! coordinator (approval/auth interaction, steering dispatch).

use super::*;

use super::assembly_support::{
    bool_env_flag, build_generic_channel_connection_facade, build_webui_auth_interaction_service,
    optional_nonzero_u32_env, unattended_denied_capability_ids,
};
use super::stage_kernel::Stage2KernelBundle;
use super::stage_substrate::Stage1SubstrateBundle;

/// The planned runtime's composition, as `build_default_planned_runtime`
/// returns it for the runtime's own thread service and model gateway.
pub(super) type PlannedComposition = ironclaw_turn_runner::runtime::RebornRuntimeLoopComposition<
    dyn SessionThreadService,
    dyn ironclaw_loop_host::HostManagedModelGateway,
>;

/// Loop-tier parts the assembly moves into `DefaultPlannedRuntimeParts`.
pub(super) struct LoopParts {
    pub(super) config: DefaultPlannedRuntimeConfig,
    pub(super) identity_context_source: Arc<dyn HostIdentityContextSource>,
    pub(super) prompt_diagnostic_sink: Arc<dyn ironclaw_loop_host::HostManagedPromptDiagnosticSink>,
    pub(super) turn_event_sink: Arc<dyn ironclaw_turns::TurnEventSink>,
    pub(super) hook_dispatcher_builder_factory:
        Option<ironclaw_turn_runner::loop_driver_host::HookDispatcherBuilderFactory>,
    pub(super) after_turn_hook_wiring: Option<ironclaw_turn_runner::runtime::AfterTurnHookWiring>,
    pub(super) communication_context_provider:
        Option<Arc<dyn ironclaw_loop_contracts::CommunicationContextProvider>>,
    pub(super) memory: ironclaw_loop_host::memory_consumers::MemoryLifecycleConsumers,
    pub(super) scheduler_wake_wiring: Option<ironclaw_turn_runner::runtime::SchedulerWakeWiring>,
}

/// Loop-tier handles the runtime keeps after the planned runtime starts.
pub(super) struct LoopHandles {
    pub(super) memory_page: crate::memory_page_parts::MemoryPageParts,
    pub(super) memory_reembed: Option<ironclaw_memory_native::MemoryReembedJob>,
    pub(super) memory_reembed_background: Option<ironclaw_memory_native::MemoryReembedTask>,
    pub(super) skill_learning_extraction_tasks:
        Option<Arc<ironclaw_extension_host::skill_learning::SkillLearningExtractionTasks>>,
    pub(super) trace_capture_scopes: ironclaw_trace_commons::capture::ObservedTraceScopes,
    pub(super) tool_disclosure: ToolDisclosureMode,
    pub(super) tool_mentions: Arc<ironclaw_loop_host::TurnToolMentions>,
}

pub(super) struct Stage3LoopBundle {
    pub(super) parts: LoopParts,
    pub(super) handles: LoopHandles,
}

/// Hook framework wiring, kept for the Settings hook inventory.
pub(super) struct HookWiring {
    pub(super) factory:
        Option<ironclaw_turn_runner::loop_driver_host::HookDispatcherBuilderFactory>,
    pub(super) projection_registry:
        Option<ironclaw_extension_manager::hooks::HookProjectionRegistry>,
    pub(super) live_sources: Option<ironclaw_extension_manager::hooks::live::LiveHookSources>,
}

pub(super) async fn assemble_loop(
    input: &mut RebornRuntimeInput,
    sub: &mut Stage1SubstrateBundle,
    kernel: &mut Stage2KernelBundle,
) -> Result<Stage3LoopBundle, RebornRuntimeError> {
    let hooks = hook_wiring(input, sub).await?;
    let (turn_event_sink, skill_learning_extraction_tasks, trace_capture_scopes) =
        turn_event_sinks(input, sub, kernel).await;
    let communication_context_provider = communication_context(sub, kernel);
    // Resolve the disclosure mode once so the runtime config and the system-prompt
    // disclosure-protocol injection agree on a single value.
    let tool_disclosure = input
        .tool_disclosure
        .unwrap_or_else(ToolDisclosureMode::from_env);
    let runtime_config = DefaultPlannedRuntimeConfig::try_from_env()?;
    let tool_mentions = Arc::clone(&runtime_config.tool_mentions);
    let memory = super::stage_loop_memory::memory_wiring(input, sub, kernel, hooks)?;

    let diagnostic_inner = Arc::clone(&kernel.diagnostic_store)
        as Arc<dyn ironclaw_loop_host::HostManagedPromptDiagnosticSink>;
    // Model-call telemetry (context, speed, cache) feeds the orchestrator.
    let diagnostic_inner = match &sub.services.orchestrator {
        Some(engine) => Arc::new(
            ironclaw_assistant::orchestration::OrchestratorTelemetrySink::new(
                diagnostic_inner,
                Arc::clone(engine),
            ),
        ),
        None => diagnostic_inner,
    };
    let prompt_diagnostic_sink = Arc::new(
        ironclaw_loop_host::BufferedPromptDiagnosticSink::new(
            diagnostic_inner,
            ironclaw_loop_host::DEFAULT_PROMPT_DIAGNOSTIC_QUEUE_CAPACITY,
        )
        .map_err(|reason| RebornRuntimeError::MalformedConfig { reason })?,
    );
    let runner = &input.runner;
    let config = DefaultPlannedRuntimeConfig {
        heartbeat_interval: runner.heartbeat_interval,
        poll_interval: runner.poll_interval,
        lease_recovery_interval: runtime_config.lease_recovery_interval,
        worker_count: runner.worker_count,
        disabled_capability_ids: runtime_config.disabled_capability_ids,
        unattended_denied_capability_ids: unattended_denied_capability_ids()?,
        text_only_driver: Default::default(),
        host: Default::default(),
        tool_disclosure,
        tool_disclosure_profile_pins: runtime_config.tool_disclosure_profile_pins,
        tool_mentions: Arc::clone(&tool_mentions),
        planned_default_iteration_limit: optional_nonzero_u32_env(
            "IRONCLAW_REBORN_PLANNED_DEFAULT_ITERATION_LIMIT",
        )?,
        planned_model_availability_retry_attempts: model_availability_retry_attempts(input)?,
    };
    let mut identity_context_source =
        identity_context_source(sub, tool_disclosure, memory.guidance)?;
    // Stage 3 profiles: SOUL.md joins SYSTEM.md; the allowlist narrows the surface.
    if let Some(engine) = &sub.services.orchestrator {
        use ironclaw_assistant::orchestration::{
            profile_identity_source, profile_surface_resolver,
        };
        identity_context_source = profile_identity_source(identity_context_source, engine);
        let registry = Arc::clone(&sub.services.shared_extension_registry);
        let mcp_capabilities: ironclaw_assistant::orchestration::McpCapabilityLister =
            Arc::new(move || {
                registry
                    .snapshot()
                    .capabilities()
                    .filter(|c| c.runtime == ironclaw_host_api::runtime::RuntimeKind::Mcp)
                    .map(|c| (c.provider.clone(), c.id.clone()))
                    .collect()
            });
        let surface_resolver = &mut kernel.capabilities.surface_resolver;
        *surface_resolver =
            profile_surface_resolver(Arc::clone(surface_resolver), engine, mcp_capabilities);
    }

    Ok(Stage3LoopBundle {
        parts: LoopParts {
            config,
            identity_context_source,
            prompt_diagnostic_sink,
            turn_event_sink,
            hook_dispatcher_builder_factory: memory.hook_dispatcher_builder_factory,
            after_turn_hook_wiring: memory.after_turn_hook_wiring,
            communication_context_provider,
            memory: memory.consumers,
            // For the production composition path, the pre-minted wiring from
            // `build_production_shaped` so the `HostRuntimeServices` notifier and the
            // scheduler's wake loop share the exact same channel. For standalone,
            // `None` makes `build_default_planned_runtime` mint its own wiring.
            scheduler_wake_wiring: sub.scheduler_wake_wiring.take(),
        },
        handles: LoopHandles {
            memory_page: memory.page,
            memory_reembed: memory.reembed,
            memory_reembed_background: memory.reembed_background,
            skill_learning_extraction_tasks,
            trace_capture_scopes,
            tool_disclosure,
            tool_mentions,
        },
    })
}

/// Hook framework activation (#3934 + third-party projection), gated behind
/// the typed `HooksActivationConfig` carried in `RebornRuntimeInput` (master
/// flag default OFF; third-party sub-flag also default OFF). The env vars are
/// resolved ONCE by the CLI; this composition root never reads them.
///
/// Hook-only projection containment: trusted `[[hooks]]` are projected into a
/// `HookProjectionRegistry` that carries ONLY hook metadata and reaches ONLY
/// this hook factory, not the capability catalog or surface resolver.
/// Third-party hooks come only from the live installer (active, consented,
/// pinned).
async fn hook_wiring(
    input: &RebornRuntimeInput,
    sub: &Stage1SubstrateBundle,
) -> Result<HookWiring, RebornRuntimeError> {
    let hooks_config = input.hooks;
    let local_runtime = &sub.services;
    let projection_registry = ironclaw_extension_manager::hooks::build_hook_projection_registry(
        builtin_extension_registry()?,
        hooks_config,
    )
    .await
    .map_err(|error| RebornRuntimeError::InvalidArgument {
        reason: format!("hook projection registry assembly failed: {error}"),
    })?;
    let live_sources = ironclaw_extension_manager::hooks::live::LiveHookSources {
        active: Arc::clone(&local_runtime.shared_extension_registry),
        filesystem: Arc::clone(&local_runtime.extension_filesystem) as _,
        settings: Arc::clone(&local_runtime.extension_settings) as _,
        owners: local_runtime.extension_management.clone(),
        quarantines: Default::default(),
    };
    let factory =
        ironclaw_extension_manager::hooks::build_hook_dispatcher_builder_factory_for_tenant(
            hooks_config,
            &projection_registry,
            &sub.identity.tenant_id,
            Some(live_sources.clone()),
        )
        .map_err(|error| RebornRuntimeError::InvalidArgument {
            reason: format!("hook framework activation failed: {error}"),
        })?;
    Ok(HookWiring {
        factory,
        projection_registry: Some(projection_registry),
        live_sources: Some(live_sources),
    })
}

type TurnEventSinks = (
    Arc<dyn ironclaw_turns::TurnEventSink>,
    Option<Arc<ironclaw_extension_host::skill_learning::SkillLearningExtractionTasks>>,
    ironclaw_trace_commons::capture::ObservedTraceScopes,
);

/// The turn-end seam: Trace Commons capture, projection wake-ups, operator
/// metrics, and (when a learning model is configured) skill learning.
async fn turn_event_sinks(
    input: &RebornRuntimeInput,
    sub: &Stage1SubstrateBundle,
    kernel: &Stage2KernelBundle,
) -> TurnEventSinks {
    let thread_service = &sub.parts.thread_service;
    // Autonomous Trace Commons capture is policy-gated per user scope — inert
    // (one policy-file read per turn) until a scope enrolls. Seed with the
    // runtime owner's TENANT-SCOPED key (matching how capture keys state), so
    // startup pending-queue discovery finds the owner's queued traces.
    let runtime_owner_trace_scope = ironclaw_trace_commons::contribution::trace_scope_key(
        sub.thread_scope.tenant_id.as_str(),
        sub.actor_user_id.as_str(),
    );
    let trace_capture_scopes: ironclaw_trace_commons::capture::ObservedTraceScopes =
        Arc::new(std::sync::Mutex::new(std::collections::BTreeSet::from([
            runtime_owner_trace_scope,
        ])));
    // Operator metrics fold committed turn transitions into the process-wide
    // registry the `/api/operator/metrics` scrape renders.
    let mut turn_event_sinks: Vec<Arc<dyn ironclaw_turns::TurnEventSink>> = vec![
        Arc::new(
            ironclaw_turn_runner::trace_capture::TraceCaptureTurnEventSink::new(
                Arc::clone(thread_service),
                Arc::clone(&trace_capture_scopes),
            ),
        ),
        kernel.projection_services.turn_event_wake_sink(),
        Arc::new(
            crate::observability::operator_metrics::OperatorMetricsTurnEventSink::new(
                ironclaw_operator::operator_metrics(),
            ),
        ),
    ];
    // Skill learning shares the turn-end seam (composed additively). It runs
    // against a stronger model (IRONCLAW_SKILL_LEARNING_MODEL), reusing the
    // run's credentials with only the model overridden.
    let skill_learning_provider = match input.llm.as_ref() {
        Some(resolved) => build_skill_learning_provider(resolved.config()).await,
        None => None,
    };
    let mut extraction_tasks = None;
    if let Some((learning_provider, learning_model)) = skill_learning_provider {
        use ironclaw_extension_host::skill_learning as learning;
        let inference: Arc<dyn ironclaw_skills::learning::SkillInferencePort> = Arc::new(
            learning::SkillLearningInferenceAdapter::new(learning_provider, learning_model),
        );
        // The writer reuses the runtime's scoped skill-management port, so the
        // learned skill lands where the WebUI lists it and the next run loads
        // it; a re-learned task evolves its skill in place via the refiner.
        let skill_writer = learning::PortSkillWriter::new(
            Arc::clone(&sub.services.skill_management),
            Arc::new(learning::LlmSkillRefiner::new(Arc::clone(&inference))),
        );
        // Live "learned a skill" bubble on the run's thread stream.
        let notifier = crate::model_gateway_assembly::LiveSkillLearnedNotifier::new(Arc::clone(
            &kernel.live_projection_publisher,
        ));
        let tasks = Arc::new(learning::SkillLearningExtractionTasks::new());
        extraction_tasks = Some(Arc::clone(&tasks));
        turn_event_sinks.push(Arc::new(learning::SkillLearningTurnEventSink::new(
            Arc::clone(thread_service),
            inference,
            Arc::new(skill_writer),
            Arc::new(notifier),
            tasks,
        )));
    }
    let sink = Arc::new(
        ironclaw_extension_host::skill_learning::CompositeTurnEventSink::new(turn_event_sinks),
    );
    (sink, extraction_tasks, trace_capture_scopes)
}

/// Per-caller truth ports (#7247) for the model's communication context: the
/// same scope-gated credential status the extensions card and the runtime
/// auth gate resolve through, plus the same channel-connection facade the
/// product surface uses. Without them the provider must not — and does not —
/// claim any credentialed extension or personal channel is authenticated.
fn communication_context(
    sub: &Stage1SubstrateBundle,
    kernel: &Stage2KernelBundle,
) -> Option<Arc<dyn ironclaw_loop_contracts::CommunicationContextProvider>> {
    let local_runtime = &sub.services;
    let outbound_preferences = Arc::clone(&kernel.outbound_preferences);
    let lifecycle_service = ironclaw_extension_manager::ExtensionHostLifecycleProductService::new(
        Arc::clone(&local_runtime.skill_management),
    )
    .with_extension_management(Arc::clone(&local_runtime.extension_management))
    .with_channel_config(Arc::clone(&local_runtime.channel_config_service));
    let extension_credentials = Arc::new(
        ironclaw_extension_manager::webui_extension_credentials::ProductAuthExtensionCredentialSetup::new(
            Arc::clone(&local_runtime.product_auth),
        ),
    );
    let channel_connections = build_generic_channel_connection_facade(
        sub.identity.tenant_id.clone(),
        &local_runtime.extension_management,
        &local_runtime.channel_identity_store,
        &local_runtime.product_auth,
        &local_runtime.channel_dm_target_store,
        local_runtime.channel_pairing.clone(),
    );
    Some(Arc::new(
        ironclaw_assistant::RuntimeCommunicationContextProvider::new(outbound_preferences as _)
            .with_lifecycle_service(Arc::new(lifecycle_service))
            .with_extension_credentials(extension_credentials)
            .with_channel_connections(channel_connections),
    ))
}

fn model_availability_retry_attempts(
    input: &RebornRuntimeInput,
) -> Result<Option<std::num::NonZeroU32>, RebornRuntimeError> {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(attempts) = input.model_availability_retry_attempts_override {
        return Ok(Some(attempts));
    }
    #[cfg(not(any(test, feature = "test-support")))]
    let _ = input;
    optional_nonzero_u32_env("IRONCLAW_REBORN_MODEL_AVAILABILITY_RETRY_ATTEMPTS")
}

/// `SYSTEM.md` plus the protocols the prompt advertises. Runtime builds
/// without a local storage root wire neither this nor the profile source —
/// both degrade to empty, and wiring one without the other would let them
/// diverge (#5013).
fn identity_context_source(
    sub: &Stage1SubstrateBundle,
    tool_disclosure: ToolDisclosureMode,
    memory_guidance: Option<String>,
) -> Result<Arc<dyn HostIdentityContextSource>, RebornRuntimeError> {
    let services = &sub.services;
    match (
        services.standalone_storage_root.clone(),
        services.default_system_prompt_path.clone(),
    ) {
        // Standalone seeding validates the prompt path first, so non-file prompt
        // paths fail as build errors before this runtime-level guard is reached.
        (Some(standalone_storage_root), Some(default_system_prompt_path)) => {
            let source = DefaultSystemPromptIdentitySource::try_new(
                standalone_storage_root,
                default_system_prompt_path,
                SystemPromptProtocols {
                    // `is_enabled()` (not `is_bridged()`): #7410 widened
                    // the disclosure protocol to every enabled mode.
                    disclosure: tool_disclosure.is_enabled(),
                    benchmarking_mode: bool_env_flag("BENCHMARKING_MODE"),
                    // Provider-shipped, not host-owned: whatever the bound
                    // memory extension declares as its guidance, or nothing.
                    memory_guidance,
                    // The computer-use server's own instructions, only while
                    // its tools are wired.
                    computer_use_guidance: sub
                        .computer_use
                        .as_ref()
                        .map(|computer_use| computer_use.instructions()),
                },
            )
            .map_err(|error| RebornRuntimeError::InvalidArgument {
                reason: error.to_string(),
            })?;
            Ok(Arc::new(source))
        }
        (None, None) => Ok(Arc::new(EmptyIdentityContextSource)),
        _ => Err(RebornRuntimeError::InvalidArgument {
            reason: "assembled runtime must provide local storage root and default system prompt path together"
                .to_string(),
        }),
    }
}

/// The turn layer over the started coordinator.
pub(super) struct TurnLayerBundle {
    /// Every cancel caller goes through this ONE decorated coordinator.
    pub(super) turn_coordinator: Arc<dyn TurnCoordinator>,
    pub(super) default_run_profile: ironclaw_loop_contracts::ResolvedRunProfile,
    pub(super) approval_interaction_service: Arc<dyn ApprovalInteractionService>,
    pub(super) auth_interaction_service: Arc<dyn AuthInteractionService>,
    pub(super) steer_dispatch: Arc<ironclaw_assistant::NativeSteerDispatch>,
    pub(super) steer_sweeper: AbortOnDropTask,
}

pub(super) async fn wire_turn_layer(
    sub: &Stage1SubstrateBundle,
    kernel: &Stage2KernelBundle,
    handles: &LoopHandles,
    composition: &PlannedComposition,
) -> Result<TurnLayerBundle, RebornRuntimeError> {
    let services = &sub.services;
    let default_run_profile = composition
        .run_profile_resolver
        .resolve_run_profile(RunProfileResolutionRequest::interactive_default())
        .await
        .map_err(|error| RebornRuntimeError::InvalidArgument {
            reason: format!("could not resolve default run profile: {error}"),
        })?;
    services
        .trigger_create_hook
        .bind_execution_preflight(Arc::new(StructuredTriggerExecutionPreflight::new(
            Arc::clone(&services.shared_extension_registry),
            kernel.skills.activation_source.clone(),
            default_run_profile.clone(),
            // Mirrors the runner's decorator-attach condition: bridge ids only
            // exist on fired runs when disclosure is enabled.
            handles.tool_disclosure.is_enabled(),
        )))
        .map_err(|error| RebornRuntimeError::InvalidArgument {
            reason: format!("structured trigger preflight could not be bound: {error}"),
        })?;
    // Terminal reconciliation of stranded steering inputs: a run cancelled
    // before its next drain flips its queued messages to `RejectedBusy`
    // (resend affordance) instead of leaving them `Queued` forever.
    let turn_coordinator: Arc<dyn TurnCoordinator> = Arc::new(
        ironclaw_turn_runner::steering_reconcile::CancelReconcilingTurnCoordinator::new(
            composition.coordinator.clone(),
            Arc::clone(&kernel.host_input_queue) as _,
        ),
    );
    let approval_interaction_service = build_approval_interaction_service(
        services,
        Arc::clone(&kernel.capabilities.builtin_policy),
        Arc::clone(&turn_coordinator),
        None,
    )?;
    // The thread's ONE steer dispatch decision. Bound on the queue after the
    // coordinator exists (a handoff recorded before then waits durably), and
    // swept at startup and periodically, so a replayed terminal commit or a
    // handoff whose retries ran out is still delivered.
    let steer_dispatch = ironclaw_assistant::NativeSteerDispatch::new(
        Arc::clone(&turn_coordinator),
        Arc::clone(&sub.parts.thread_service),
        Arc::clone(&kernel.host_input_queue) as _,
        Arc::clone(&kernel.steer_handoff_store) as _,
        services
            .delivery_coordinator
            .clone()
            .map(|coordinator| coordinator as _),
        Some(Arc::clone(&approval_interaction_service)),
    );
    kernel
        .host_input_queue
        .bind_steer_handoff_dispatch(steer_dispatch.as_queue_dispatch())
        .map_err(|error| RebornRuntimeError::MalformedConfig {
            reason: format!("steer handoff dispatcher bind failed: {error}"),
        })?;
    let steer_sweeper =
        AbortOnDropTask(steer_dispatch.spawn_sweeper(std::time::Duration::from_secs(30)));
    let auth_interaction_service = build_webui_auth_interaction_service(
        services.product_auth.as_ref(),
        Arc::clone(&services.process_gate_query_source),
        Arc::clone(&turn_coordinator),
        Arc::clone(&services.notification_inbox),
    );
    Ok(TurnLayerBundle {
        turn_coordinator,
        default_run_profile,
        approval_interaction_service,
        auth_interaction_service,
        steer_dispatch,
        steer_sweeper,
    })
}
