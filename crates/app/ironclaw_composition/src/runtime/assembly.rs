//! `assemble_runtime`: builds the started [`RebornRuntime`] from a
//! [`RebornRuntimeInput`] (reached only through
//! `build_runtime_with_resource_governor`) by sequencing the boot stages —
//! `stage_substrate` → `stage_kernel` → `stage_loop` → (the planned runtime,
//! built here) → the turn layer → `stage_surfaces` — with one
//! [`ModuleRegistry`] travelling through all of them. The NEAR AI MCP
//! bootstrap helpers stage 1 calls live here too.

use super::*;

use crate::RebornHostBindings;
use crate::modules::ModuleRegistry;

pub(super) async fn assemble_runtime(
    mut input: RebornRuntimeInput,
) -> Result<BuiltRuntime, RebornRuntimeError> {
    let modules = ModuleRegistry::new(crate::modules::runtime_modules())?;
    tracing::debug!(modules = ?modules.ids(), "runtime modules registered");
    let mut sub = super::stage_substrate::assemble_substrate(&mut input, &modules).await?;
    let mut kernel = super::stage_kernel::assemble_kernel(&mut input, &sub).await?;
    let super::stage_loop::Stage3LoopBundle {
        parts: loop_parts,
        handles,
    } = super::stage_loop::assemble_loop(&mut input, &mut sub, &mut kernel).await?;

    let services = &sub.services;
    let store = &sub.parts;
    let capabilities = &kernel.capabilities;
    let memory = loop_parts.memory;
    let saved_profile = memory
        .user_profile_source
        .unwrap_or_else(|| Arc::new(EmptyUserProfileSource) as _);
    let on_their_computer = services.runtime_policy.as_ref().is_some_and(|policy| {
        policy.deployment == ironclaw_host_api::runtime_policy::DeploymentMode::LocalSingleUser
    });
    let planned_runtime_parts =
        DefaultPlannedRuntimeParts {
            process_system: store.processes.clone(),
            thread_service: Arc::clone(&store.thread_service),
            thread_scope: sub.thread_scope.clone(),
            // Multimodal image parts read landed attachments back through the SAME
            // read-write workspace handle the lander wrote with (per-caller
            // subtree); the shared read-only view addresses the root and dropped
            // every image after #7062. Mirrors `channel_host_source`.
            attachment_read_port: crate::runtime_mounts::read_write_workspace_filesystem(
                &services.extension_filesystem,
                &services.workspace_mounts,
            )
            .map(|filesystem| {
                Arc::new(ironclaw_assistant::ProjectScopedAttachmentReader::new(
                    filesystem,
                )) as _
            }),
            tool_image_port: Some(Arc::new(ironclaw_loop_host::ComputerUseToolImages::new(
                Arc::clone(&sub.computer_use),
            )) as _),
            prompt_diagnostic_sink: Some(loop_parts.prompt_diagnostic_sink),
            reply_attachment_intent_port: Some(Arc::clone(&services.reply_attachment_intents)),
            // §5.2.9 render-from-record: the SAME filesystem + per-user mount view
            // the capability port persists `GateRecord::Auth` into
            // (`runtime/capability_host.rs`), so the turn executor reads back
            // exactly that record. The two MUST stay over the same filesystem/scope.
            gate_record_store: Some(Arc::new(ironclaw_approvals::GateRecordStore::new(
                crate::wrap_scoped(Arc::clone(&services.extension_filesystem)),
            ))),
            model_gateway: Arc::clone(&kernel.model_gateway),
            loop_checkpoint_store: Arc::clone(&store.loop_checkpoint_store),
            milestone_sink: Arc::clone(&kernel.milestone_sink),
            capability_factory: Arc::clone(&capabilities.factory),
            capability_surface_resolver: Arc::clone(&capabilities.surface_resolver),
            capability_result_writer: Arc::clone(&capabilities.result_writer),
            subagent_await_edge_writer: Arc::clone(&store.subagent_await_edge_writer),
            subagent_await_edge_settler: Arc::clone(&store.subagent_await_edge_resolver) as _,
            subagent_await_edge_evidence: Arc::clone(&store.subagent_await_edge_evidence),
            subagent_definition_resolver: Arc::new(StaticSubagentDefinitionResolver),
            subagent_spawn_input_codec: Arc::new(JsonSpawnSubagentInputCodec::new(Arc::clone(
                &capabilities.input_resolver,
            ))),
            subagent_spawn_limits: ironclaw_loop_host::SubagentSpawnLimits::default(),
            loop_exit_evidence: Arc::clone(&kernel.loop_exit_evidence) as _,
            config: loop_parts.config,
            model_route_resolver: None,
            cancellation_factory: None,
            skill_context_source: kernel.skills.context_source.clone(),
            input_queue: Some(Arc::clone(&kernel.host_input_queue) as _),
            input_queue_reconcile: Some(Arc::clone(&kernel.host_input_queue) as _),
            identity_context_source: loop_parts.identity_context_source,
            // `context/profile.json` through the bound memory provider, only when
            // it declares `profile_read` (#3537); otherwise `Empty`, never a
            // silent native read. Wired with the identity source or not at all (#5013).
            user_profile_source: if on_their_computer {
                Arc::new(ironclaw_loop_host::OwnComputerProfileSource::new(
                    saved_profile,
                ))
            } else {
                saved_profile
            },
            // Proactive memory (#3537 / mem0 flow): the SAME resolved provider,
            // in the host's prompt-context adapter with its DECLARED lifecycle, so
            // the loop surfaces the declared lanes into the prompt once per run.
            memory_context_service: ironclaw_supermemory::SupermemoryPromptContext::wrap(
                &kernel.supermemory,
                memory.memory_context_service,
            ),
            // After-turn memory recording (#3537 / mem0 `add`): the RAW bound
            // provider, forwarded each Completed run's transcript only when its
            // manifest declares that hook; `None` degrades to no recording.
            after_turn_memory_writer: ironclaw_supermemory::SupermemoryInteractionRecorder::wrap(
                &kernel.supermemory,
                memory.after_turn_memory_writer,
            ),
            model_policy_guard: None,
            model_budget_accountant: kernel.model_budget_accountant.clone(),
            safety_context: None,
            hook_security_audit_sink: Some(Arc::new(ironclaw_event_log::TracingSecurityAuditSink)),
            turn_event_sink: Some(loop_parts.turn_event_sink),
            hook_dispatcher_builder_factory: loop_parts.hook_dispatcher_builder_factory,
            after_turn_hook_wiring: loop_parts.after_turn_hook_wiring,
            communication_context_provider: loop_parts.communication_context_provider,
            scheduler_wake_wiring: loop_parts.scheduler_wake_wiring,
        };
    let composition = build_default_planned_runtime(planned_runtime_parts)?;
    let turns = super::stage_loop::wire_turn_layer(&sub, &kernel, &handles, &composition).await?;
    let stages = super::stage_surfaces::BootStages {
        sub,
        kernel,
        handles,
        turns,
        composition,
    };
    super::stage_surfaces::assemble_surfaces(input, stages, modules).await
}

/// Seed the NEAR AI MCP bootstrap config from the resolved LLM config when
/// the bindings carry none. Returns whether a config is now present.
pub(super) async fn seed_llm_mcp_bootstrap_config(
    mut services_input: RebornHostBindings,
    llm: Option<&ResolvedRebornLlm>,
) -> Result<(RebornHostBindings, bool), RebornRuntimeError> {
    if services_input.has_nearai_mcp_bootstrap_config() {
        return Ok((services_input, true));
    }
    let Some(llm) = llm else {
        return Ok((services_input, false));
    };
    let config =
        ironclaw_operator::llm_admin::nearai_mcp::nearai_mcp_bootstrap_config_from_llm_config(
            llm.config(),
        )
        .await
        .map_err(|error| RebornRuntimeError::InvalidArgument {
            reason: format!("NEAR AI MCP bootstrap config: {error}"),
        })?;
    let seeded = config.is_some();
    if let Some(config) = config {
        services_input = services_input.with_nearai_mcp_bootstrap_config(config);
    }
    Ok((services_input, seeded))
}

/// After the substrate exists: bootstrap NEAR AI MCP from the effective LLM
/// config, with the stored key overlaid. The stored key no longer feeds the
/// model gateway here (the post-construction reload does); this bootstrap
/// check inspects `llm.config.nearai.api_key` directly, so it needs the key
/// overlaid onto a local clone.
pub(super) async fn bootstrap_llm_mcp_from_stored_key(
    services: &RebornRuntimeStores,
    llm: Option<ResolvedRebornLlm>,
    owner_scope: ResourceScope,
) -> Result<(), RebornRuntimeError> {
    let llm = overlay_stored_llm_key_for_nearai_mcp_bootstrap(llm, services).await?;
    bootstrap_nearai_mcp_from_effective_llm(services, llm.as_ref(), owner_scope).await
}

/// Overlay the stored LLM key (if any) onto a clone of `llm`, scoped to
/// feeding [`bootstrap_nearai_mcp_from_effective_llm`]'s `api_key` presence
/// check (it inspects the config directly, not the live provider). NOT the
/// general "stored key -> live provider" mechanism — that's
/// the boot apply through `ironclaw_operator::LiveLlmDefault::reload` (which
/// drives `RebornLlmReloadAdapter`), invoked once after boot construction.
async fn overlay_stored_llm_key_for_nearai_mcp_bootstrap(
    llm: Option<ResolvedRebornLlm>,
    services: &RebornRuntimeStores,
) -> Result<Option<ResolvedRebornLlm>, RebornRuntimeError> {
    let Some(mut llm) = llm else {
        return Ok(None);
    };

    let keys = ironclaw_operator::LlmKeyStore::new(crate::RuntimeOperatorSecretValueStore::shared(
        Arc::clone(&services.secret_store),
    ));
    if let Some(stored) = keys
        .read(llm.provider_id())
        .await
        .map_err(|error| RebornRuntimeError::LlmProvider(error.to_string()))?
    {
        ironclaw_operator::apply_stored_api_key(llm.config_mut(), stored);
    }

    Ok(Some(llm))
}

async fn bootstrap_nearai_mcp_from_effective_llm(
    services: &RebornRuntimeStores,
    llm: Option<&ResolvedRebornLlm>,
    owner_scope: ResourceScope,
) -> Result<(), RebornRuntimeError> {
    let Some(llm) = llm else {
        return Ok(());
    };
    let Some(config) =
        ironclaw_operator::llm_admin::nearai_mcp::nearai_mcp_bootstrap_config_from_llm_config(
            llm.config(),
        )
        .await
        .map_err(|error| RebornRuntimeError::InvalidArgument {
            reason: format!("NEAR AI MCP bootstrap config: {error}"),
        })?
    else {
        return Ok(());
    };
    let endpoint = match config.endpoint() {
        Ok(endpoint) => endpoint,
        Err(error) => {
            tracing::debug!(
                %error,
                "NEAR AI MCP auto-bootstrap skipped because the resolved LLM endpoint is not MCP-compatible"
            );
            return Ok(());
        }
    };
    let extension_management = &services.extension_management;
    let outcome = ironclaw_extension_manager::nearai_bootstrap::bootstrap_nearai_mcp_from_endpoint(
        endpoint.url,
        config.into_api_key(),
        &services.product_auth,
        extension_management,
        owner_scope,
    )
    .await
    .map_err(|error| RebornRuntimeError::InvalidArgument {
        reason: format!("NEAR AI MCP bootstrap from LLM config failed: {error}"),
    })?;
    outcome.log_completion();
    Ok(())
}
