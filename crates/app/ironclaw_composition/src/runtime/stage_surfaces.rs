//! Boot stage 4 — surfaces: projection services over the started turn
//! layer, the channel host, reply-publication recovery, the trigger poller,
//! every background worker (registered into a [`ManagedWorkerList`] in
//! shutdown order), the IronHub link service, module contributions, and the
//! final `RebornRuntime` with its late binds.

use super::*;

use super::stage_kernel::Stage2KernelBundle;
use super::stage_loop::{LoopHandles, PlannedComposition, TurnLayerBundle};
use super::stage_substrate::Stage1SubstrateBundle;
use super::store_parts::RuntimeStoreParts;
use crate::modules::{ManagedWorkerList, ModuleRegistry, RuntimeModuleContext};

/// Everything the earlier stages and the planned runtime produced.
pub(super) struct BootStages {
    pub(super) sub: Stage1SubstrateBundle,
    pub(super) kernel: Stage2KernelBundle,
    pub(super) handles: LoopHandles,
    pub(super) turns: TurnLayerBundle,
    pub(super) composition: PlannedComposition,
}

pub(super) async fn assemble_surfaces(
    mut input: RebornRuntimeInput,
    stages: BootStages,
    modules: ModuleRegistry,
) -> Result<BuiltRuntime, RebornRuntimeError> {
    let BootStages {
        sub,
        kernel,
        handles,
        turns,
        composition,
    } = stages;
    let services = &sub.services;
    let thread_scope = &sub.thread_scope;
    let actor_user_id = &sub.actor_user_id;
    let processes = &sub.parts.processes;
    let turn_coordinator = &turns.turn_coordinator;

    // Collect and validate module contributions BEFORE spawning any background
    // or reply-publication workers so a module error never leaves detached
    // tasks running.
    let contributions = modules.collect_contributions(&RuntimeModuleContext {
        thread_scope,
        actor_user_id,
    })?;
    // No consumer mounts module routes yet; dropping one would be a silent
    // gap, so a module that contributes routes fails the build instead.
    if !contributions.public_routes.is_empty() || !contributions.protected_routes.is_empty() {
        return Err(RebornRuntimeError::InvalidArgument {
            reason: "runtime module route contributions are not mounted by this build".to_string(),
        });
    }

    let failure_explanation_scope = TurnScope::new(
        thread_scope.tenant_id.clone(),
        Some(thread_scope.agent_id.clone()),
        thread_scope.project_id.clone(),
        system_thread_id("failure-explanation-system")?,
    );
    let failure_explanation_profile = turns.default_run_profile.clone();
    let failure_explanation_model_gateway = Arc::clone(&kernel.model_gateway);
    let failure_explanation_inference = Arc::new(move || {
        Arc::new(ModelGatewayBackedSystemInferencePort::new(
            Arc::clone(&failure_explanation_model_gateway),
            LoopRunContext::new(
                failure_explanation_scope.clone(),
                TurnId::new(),
                TurnRunId::new(),
                failure_explanation_profile.clone(),
            ),
        )) as Arc<dyn ironclaw_loop_contracts::SystemInferencePort>
    });
    let mut projection_services = kernel
        .projection_services
        .with_turn_events(
            Arc::new(ironclaw_turns::TurnEventProjectionFromProcessJournal::new(
                processes.journal(),
            )),
            Arc::clone(turn_coordinator),
        )
        .with_model_failure_explainer_factory(failure_explanation_inference);
    projection_services =
        projection_services.with_display_previews(kernel.capabilities.display_previews);
    // One recipe-driven challenge provider feeds both WebUI projections and
    // external-channel delivery. OAuth/manual challenges delegate to
    // product-auth; host-issued pairing delegates to the canonical pairing
    // service and reuses its live code/deep-link/expiry presentation. A
    // challenge is handed out only while the run is still parked on its gate
    // (a steer may deny the gate while the prompt materializes the flow).
    let auth_challenges =
        ironclaw_extension_host::run_delivery_ports::RecipeAuthChallengeProvider::compose(
            product_auth_challenge_provider(&services.product_auth),
            services.channel_pairing.clone(),
        )
        .map(|inner| {
            Arc::new(ironclaw_assistant::ParkedGateAuthChallenges::new(
                inner,
                Arc::clone(turn_coordinator),
                blocked_auth_flow_canceller(&services.product_auth),
            )) as Arc<dyn ironclaw_auth::product_prompt::AuthChallengeProvider>
        });
    if let Some(provider) = auth_challenges.clone() {
        projection_services = projection_services.with_auth_challenges(provider);
    }
    // Durable idempotency ledger for the authenticated-session inbound lane
    // (browser + API transports riding `submit_turn`): the session half of the
    // same durable-admission discipline the per-extension channel ledgers
    // provide, on the same filesystem substrate.
    let session_inbound_ledger = ironclaw_assistant::build_session_inbound_ledger(
        &(services.extension_filesystem.clone() as Arc<dyn ironclaw_filesystem::RootFilesystem>),
        &sub.identity.tenant_id,
        ResourceScope {
            project_id: None,
            ..sub.owner_scope()
        },
    )
    .map_err(|reason| RebornRuntimeError::InvalidArgument { reason })?;
    let session_channel_directory =
        ironclaw_extension_host::session_ingress::DeploymentSessionChannelDirectory::new(
            services.deployment_channels.clone(),
        );
    // The deployment's session channel, advertised to the SPA on
    // `GET /session`. Exactly one session channel resolves; zero or several
    // resolve to none — fail closed, never guess: a channel that believes it
    // owns the session would silently stop receiving browser turns.
    let session_channel_extension_id = {
        use ironclaw_product_contracts::session_ingress::SessionChannelDirectory as _;
        let session_ids: Vec<String> = services
            .deployment_channels
            .extension_ids()
            .into_iter()
            .filter(|extension_id| session_channel_directory.is_session_channel(extension_id))
            .collect();
        match session_ids.as_slice() {
            [only] => Some(only.clone()),
            [] => None,
            several => {
                tracing::debug!(
                    count = several.len(),
                    "multiple session channels declared; advertising none"
                );
                None
            }
        }
    };

    let llm_config_service = crate::product_surface::compose_llm_config_service(
        input.boot.as_ref(),
        ironclaw_operator::LlmKeyStore::new(crate::RuntimeOperatorSecretValueStore::shared(
            Arc::clone(&services.secret_store),
        )),
        Arc::clone(&sub.parts.scoped_filesystem),
        kernel.llm_reload.as_ref(),
        kernel.live_llm_default.as_ref(),
    );
    let started_channel_host = crate::extension_host_assembly::build_runtime_channel_host(
        services,
        crate::extension_host_assembly::RuntimeExtensionHostAssemblyWiring {
            thread_service: Arc::clone(&sub.parts.thread_service),
            turn_coordinator: Arc::clone(turn_coordinator),
            input_enqueue: Arc::clone(&kernel.host_input_queue) as _,
            llm_config: llm_config_service.clone(),
            approval_interaction: Arc::clone(&turns.approval_interaction_service),
            auth_interaction: Arc::clone(&turns.auth_interaction_service),
            steer_dispatch: Arc::clone(&turns.steer_dispatch),
            thread_scope,
            actor_user_id: actor_user_id.clone(),
            auth_challenges,
            outbound_delivery_targets: Some(&kernel.outbound_delivery_target_registry),
            local_runtime: Some(services),
            reply_projection: Arc::clone(&kernel.reply_projection),
        },
    )
    .await;
    let channel_workflow_factory = started_channel_host
        .as_ref()
        .map(|started| Arc::clone(&started.workflow_factory));
    let channel_host_assembly = started_channel_host.map(|started| started.assembly);

    // Shutdown runs these after the turn scheduler stops, in this order.
    let mut publication_workers = ManagedWorkerList::default();
    wire_reply_publication_recovery(&sub, &mut publication_workers).await?;

    let (trigger_poller_handle, _trigger_conversation_pairing) =
        super::stage_trigger_poller::start_trigger_poller(
            &mut input,
            super::stage_trigger_poller::TriggerPollerWiring {
                sub: &sub,
                turn_coordinator,
                outbound_delivery_target_registry: &kernel.outbound_delivery_target_registry,
                channel_host_assembly: channel_host_assembly.as_ref(),
                channel_workflow_factory: channel_workflow_factory.as_ref(),
            },
        )
        .await?;
    let Stage1SubstrateBundle {
        mut services,
        parts,
        identity,
        actor_user_id,
        thread_scope,
        suggestions_store,
        computer_use,
        ..
    } = sub;
    let RuntimeStoreParts {
        scoped_filesystem,
        turn_projection,
        processes,
        thread_service,
        runtime_event_sink,
        resource_governor,
        broadcast_budget_event_sink,
        subagent_await_edge_resolver,
        subagent_await_edge_store,
        trigger_repository,
        admin_secret_provisioner,
        project_service,
        ..
    } = parts;

    #[cfg(any(test, feature = "test-support"))]
    let interaction_service_test_parts = Some(InteractionServiceTestParts {
        approval_requests: Arc::clone(&services.approval_requests),
        capability_leases: Arc::clone(&services.capability_leases),
        extension_registry: Arc::clone(&services.extension_registry),
        workspace_mounts: services.workspace_mounts.clone(),
        memory_mounts: services.memory_mounts.clone(),
        system_extensions_lifecycle_mounts: services.system_extensions_lifecycle_mounts.clone(),
        persistent_approval_policies: Arc::clone(&services.persistent_approval_policies),
        tool_permission_overrides: Arc::clone(&services.tool_permission_overrides),
        extension_management: Arc::clone(&services.extension_management),
        skill_management: Arc::clone(&services.skill_management),
        admin_configuration_resolver: Arc::clone(&services.channel_config_service),
        product_auth: Arc::clone(&services.product_auth),
        builtin_capability_policy: Arc::clone(&kernel.capabilities.builtin_policy),
    });

    // Shutdown runs these before the turn scheduler stops, in this order.
    let mut background_workers = ManagedWorkerList::default();
    services.readiness.workers.trigger_poller = trigger_poller_handle.is_some();
    if let Some(handle) = trigger_poller_handle {
        background_workers.push_fn("trigger_poller", move || async move {
            handle.shutdown(TRIGGER_POLLER_SHUTDOWN_TIMEOUT).await;
        });
    }
    // Credential keepalive (B4): `Ready` only when candidates, recipes, leader
    // lock and refresh port all exist; `enabled` still gates the spawn.
    if let crate::factory::CredentialRefreshWorkerReady::Ready {
        candidate_source,
        recipes,
        leader_lock,
        refresh_port,
    } = std::mem::replace(
        &mut services.credential_refresh_worker,
        crate::factory::CredentialRefreshWorkerReady::Absent,
    ) && let Some(handle) = ironclaw_auth::spawn_keepalive_sweep(
        std::mem::take(&mut input.credential_refresh),
        ironclaw_auth::KeepaliveSweepDeps {
            candidates: candidate_source,
            recipes,
            refresh: refresh_port as _,
            leader_lock: Arc::new(leader_lock),
        },
    ) {
        background_workers.push_fn("credential_keepalive", move || async move {
            handle
                .shutdown(ironclaw_auth::KEEPALIVE_SWEEP_SHUTDOWN_TIMEOUT)
                .await;
        });
    }
    let trace_flush_worker = ironclaw_trace_commons::capture::spawn_trace_queue_flush_worker(
        handles.trace_capture_scopes,
    );
    background_workers.push_fn("trace_flush", move || trace_flush_worker.shutdown());
    if let Some(tasks) = handles.skill_learning_extraction_tasks {
        background_workers.push_fn("skill_learning", move || async move {
            tasks.shutdown().await;
        });
    }
    // Stop the boot-time memory backfill; its cursor holds the place.
    if let Some(task) = handles.memory_reembed_background {
        background_workers.push_fn("memory_reembed_background", move || async move {
            drop(task);
        });
    }
    // Scheduler is running (started inside build_default_planned_runtime).
    services.readiness.workers.turn_runner = true;

    // The budget-event projection owns the broadcast sink (#3841 A2): at
    // least the tracing observer, or the caller's `with_budget_event_observer`.
    let budget_event_observer = input.budget_event_observer.take().unwrap_or_else(|| {
        Arc::new(crate::observability::budget_events::TracingBudgetEventObserver)
    });
    let budget_event_projection = crate::observability::budget_events::BudgetEventProjection::spawn(
        broadcast_budget_event_sink.as_ref(),
        budget_event_observer,
    );
    publication_workers.push_fn("budget_event_projection", move || async move {
        budget_event_projection.shutdown().await;
    });

    // Apply the effective LLM config to the placeholder gateway once, through
    // the shared live-reload seam (the baseline later reloads diff against).
    // Failure degrades like a boot with no LLM: retry via Settings -> Inference.
    if let Some(live) = kernel.live_llm_default.as_ref()
        && let Err(error) = ironclaw_operator::LlmReloadTrigger::reload(live.as_ref()).await
    {
        tracing::warn!(
            %error,
            "boot-time LLM reload failed; the placeholder provider stays active until the \
             next successful reload (e.g. through Settings -> Inference)"
        );
    }

    let ironhub_link_state = Arc::clone(&services.ironhub_link_state);
    let ironhub_manifest_url = std::mem::take(&mut input.ironhub_manifest_url);
    let ironhub_link_service = match input.ironhub_agent_shared_key.take() {
        Some(shared_key) => {
            let egress = services.runtime_http_egress.clone().ok_or_else(|| {
                RebornRuntimeError::MalformedConfig {
                    reason:
                        "IronHub gateway key was configured but mediated HTTP egress is unavailable"
                            .to_string(),
                }
            })?;
            let service = ironclaw_extension_manager::ironhub::RebornIronhubLinkService::new(
                services.skill_management.clone(),
                services.extension_management.clone(),
                egress,
                Arc::clone(&ironhub_link_state),
                shared_key,
            )
            .map_err(|error| RebornRuntimeError::MalformedConfig {
                reason: error.to_string(),
            })?
            .with_manifest_url(ironhub_manifest_url.clone());
            Some(Arc::new(service) as _)
        }
        None => None,
    };

    for (component, ready) in contributions.readiness_notes {
        tracing::debug!(component, ready, "runtime module readiness");
    }
    background_workers.extend(contributions.workers);

    let scheduler_notifier = composition.scheduler_handle.wake_notifier();
    let runtime = RebornRuntime {
        memory_page: handles.memory_page,
        host_runtime: services.host_runtime.clone(),
        user_sandbox_process_port: services.user_sandbox_process_port.clone(),
        product_auth: services.product_auth.clone(),
        readiness: services.readiness.clone(),
        skill_management: services.skill_management.clone(),
        extension_lifecycle_surface_context: services.extension_lifecycle_surface_context.clone(),
        secret_store: Arc::clone(&services.secret_store),
        scoped_filesystem,
        suggestions_store,
        llm_config_service,
        admin_secret_provisioner,
        project_service,
        diagnostic_store: kernel.diagnostic_store,
        trigger_repository,
        orchestrator: services.orchestrator.clone(),
        cli_bridge: services.cli_bridge.clone(),
        workspace_host_root: services.workspace_host_root.clone(),
        computer_use,
        trigger_manual_fire_runner: services.trigger_manual_fire_runner.clone(),
        #[cfg(any(test, feature = "test-support"))]
        trigger_process_lifecycle_source: Arc::clone(&services.trigger_process_lifecycle_source),
        broadcast_budget_event_sink,
        external_tool_catalog: services.external_tool_catalog.clone(),
        embedding_provider: (services.embeddings.as_ref()).map(|e| e.assembly.provider()),
        persistent_approval_policies: Arc::clone(&services.persistent_approval_policies),
        system_prompt_paths: services
            .standalone_storage_root
            .clone()
            .zip(services.default_system_prompt_path.clone()),
        tool_permission_overrides: services.tool_permission_overrides.clone(),
        auto_approve_settings: services.auto_approve_settings.clone(),
        approval_settings: super::capability_host::approval_settings(&services),
        extension_registry: services.extension_registry.clone(),
        shared_extension_registry: services.shared_extension_registry.clone(),
        extension_settings: Arc::clone(&services.extension_settings),
        skill_auto_activate_learned: Arc::clone(&services.skill_auto_activate_learned),
        skill_usage: services.skill_usage.clone(),
        extension_management: services.extension_management.clone(),
        runtime_http_egress: services.runtime_http_egress.as_ref().map(Arc::clone),
        ironhub_link_state,
        ironhub_manifest_url,
        ironhub_link_service,
        owner_user_id: services.owner_user_id.clone(),
        extension_filesystem: services.extension_filesystem.clone(),
        session_inbound_ledger,
        session_channel_directory: Arc::new(session_channel_directory),
        session_channel_extension_id,
        memory_reembed: handles.memory_reembed,
        workspace_mount_policy: services.workspace_mounts.clone(),
        system_extensions_lifecycle_mounts: services.system_extensions_lifecycle_mounts.clone(),
        outbound_preferences: services.outbound_preferences.clone(),
        notification_inbox: services.notification_inbox.clone(),
        #[cfg(any(test, feature = "test-support"))]
        outbound_state: OutboundTestStores {
            state: services.outbound_state.clone(),
            reply_attachment_intents: services.reply_attachment_intents.clone(),
            delivery_coordinator: services.delivery_coordinator.clone(),
        },
        #[cfg(any(test, feature = "test-support"))]
        triggered_run_delivery: services.triggered_run_delivery.clone(),
        #[cfg(any(test, feature = "test-support"))]
        delivered_gate_routes: services.delivered_gate_routes.clone(),
        channel_facade_slot: services.channel_disconnect_slot.clone(),
        channel_config_service: services.channel_config_service.clone(),
        admin_configuration: services.admin_configuration.clone(),
        admin_configuration_uses: services.admin_configuration_uses.clone(),
        channel_identity_store: services.channel_identity_store.clone(),
        channel_dm_target_store: services.channel_dm_target_store.clone(),
        extension_ingress: services.extension_ingress.clone(),
        #[cfg(any(test, feature = "test-support"))]
        deployment_channels: services.deployment_channels.clone(),
        channel_pairing: services.channel_pairing.clone(),
        channel_delivery_resolver: services.channel_delivery_resolver.clone(),
        delivery_registrations: services.delivery_registrations.clone(),
        delivery_client_bootstrap: services.delivery_client_bootstrap.clone(),
        #[cfg(feature = "test-support")]
        channel_egress_credential_bridges: services.channel_egress_credential_bridges.clone(),
        turn_coordinator: turns.turn_coordinator,
        _channel_host_assembly: channel_host_assembly,
        channel_workflow_factory,
        _process_gate_query_source: processes.gates(),
        turn_tree_store: turn_projection,
        #[cfg(any(test, feature = "test-support"))]
        child_runs: composition.child_runs,
        thread_service,
        subagent_delivery: SubagentDeliveryRuntime {
            input_queue: kernel.host_input_queue,
            _resolver: subagent_await_edge_resolver,
            _store: subagent_await_edge_store,
            steer_dispatch: turns.steer_dispatch,
            _steer_sweeper: turns.steer_sweeper,
        },
        thread_scope,
        turn_scheduler: RuntimeTurnScheduler::new(composition.scheduler_handle, scheduler_notifier),
        background_workers,
        publication_workers,
        modules,
        #[cfg(any(test, feature = "test-support"))]
        trigger_conversation_pairing: _trigger_conversation_pairing,
        outbound_delivery_target_registry: Some(kernel.outbound_delivery_target_registry),
        poll_settings: std::mem::take(&mut input.poll),
        admin_api_token_minter: input.admin_api_token_minter.take(),
        process_lifecycle_lookup_source: processes.lifecycle(),
        actor_user_id,
        source_binding_ref: identity.source_binding_ref,
        reply_target_binding_ref: identity.reply_target_binding_ref,
        projection_services,
        approval_interaction_service: turns.approval_interaction_service,
        auth_interaction_service: turns.auth_interaction_service,
        #[cfg(any(test, feature = "test-support"))]
        interaction_service_test_parts,
        runtime_event_sink,
        default_run_profile_id: turns.default_run_profile.profile_id.as_str().to_string(),
        send_locks: Mutex::new(HashMap::new()),
        #[cfg(feature = "test-support")]
        skill_context_source: kernel.skills.context_source,
        skill_activation_source: kernel.skills.activation_source,
        skill_execution_adapter: kernel.skills.execution_adapter,
        tool_mentions: handles.tool_mentions,
        boot: input.boot.take(),
        llm_reload: kernel.llm_reload,
        live_llm_default: kernel.live_llm_default,
    };
    // Channel graphs reconcile before the product surface exists; fill their
    // first-write-wins command handle with the same surface WebUI gets.
    if let Some(assembly) = runtime._channel_host_assembly.as_ref() {
        let command_surface = runtime.product_surface(None)?;
        let _ = assembly.set_product_command_surface(command_surface);
    }
    // Fill the late-bound channel-connection facade slot (§6.4) now the
    // serving tenant is known, so extension removal disconnects the caller's
    // channel identity wherever a binding can be written. First write wins: a
    // test bundle that filled the slot earlier keeps its facade.
    if let Some(channel_connection) = runtime.generic_channel_connection_facade() {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "OnceLock first write wins; a pre-filled test facade is kept"
        )]
        let _ = runtime.channel_facade_slot.set(channel_connection);
    }
    Ok((runtime, resource_governor))
}

fn system_thread_id(id: &str) -> Result<ThreadId, RebornRuntimeError> {
    ThreadId::new(id).map_err(|reason| RebornRuntimeError::InvalidArgument {
        reason: format!("{id} thread id: {reason}"),
    })
}

/// A run's terminal commit resumes its publications: on this node a fast
/// path to the durable terminal facts, on any other node the way an orphaned
/// publication gets a worker again. The coordinator acknowledges the commit
/// only after recovery ran, and the boot sweep covers a crash that happened
/// after an acknowledgement. Shutdown stops the sweep, then hands open
/// publications' leases back so the next publisher resumes them at once.
async fn wire_reply_publication_recovery(
    sub: &Stage1SubstrateBundle,
    workers: &mut ManagedWorkerList,
) -> Result<(), RebornRuntimeError> {
    let Some(coordinator) = sub.services.delivery_coordinator.clone() else {
        return Ok(());
    };
    let thread_scope = &sub.thread_scope;
    sub.parts
        .processes
        .subscribe_process_observer(Arc::clone(&coordinator) as _)
        .map_err(|error| RebornRuntimeError::MalformedConfig {
            reason: format!("reply publication observer wiring failed: {error}"),
        })?;
    // `/outbound` is a per-user mount: the sweep must carry the deployment
    // actor as owner; runs owned by other users resume via the journal.
    let recovery_scope = TurnScope::new_with_owner(
        thread_scope.tenant_id.clone(),
        Some(thread_scope.agent_id.clone()),
        thread_scope.project_id.clone(),
        system_thread_id("reply-publication-recovery")?,
        thread_scope.owner_user_id.clone(),
    );
    // One-shot attempts a crash left `Sending` become `Unknown` (never
    // resent). That needs sole ownership of the outbound store, which only a
    // deployment on its own local storage root has; shared stores leave them
    // `Sending`.
    if sub.deployment.uses_local_filesystem_storage() {
        match coordinator
            .recover_interrupted_deliveries(recovery_scope.clone())
            .await
        {
            Ok(recovered) if recovered > 0 => {
                tracing::debug!(recovered, "marked interrupted deliveries unknown at boot")
            }
            Ok(_) => {}
            Err(error) => {
                tracing::debug!(%error, "interrupted delivery recovery failed at boot; attempts stay sending")
            }
        }
    }
    let sweep_coordinator = Arc::clone(&coordinator);
    let recovery = tokio::spawn(async move {
        match sweep_coordinator
            .resume_reply_publications(&recovery_scope)
            .await
        {
            Ok(resumed) if resumed > 0 => {
                tracing::debug!(resumed, "resumed open reply publications at boot")
            }
            Ok(_) => {}
            Err(error) => {
                tracing::debug!(%error, "reply publication boot resume failed; open publications wait for the next terminal signal")
            }
        }
    });
    // Stop the boot-recovery sweep before its leases are released below.
    workers.push_fn("reply_publication_recovery", move || async move {
        recovery.abort();
        if let Err(error) = recovery.await {
            // An aborted join is normally `Cancelled`; a panic that beat the
            // abort is the one outcome worth a trace.
            tracing::debug!(
                panicked = error.is_panic(),
                "reply publication recovery sweep join failed at shutdown"
            );
        }
    });
    workers.push_fn("reply_publication_leases", move || async move {
        coordinator.shutdown_reply_publication().await;
    });
    Ok(())
}
