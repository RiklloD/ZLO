//! Boot stage 3, memory: the bound memory provider fans out into the profile
//! source, prompt-context lane, after-turn writer, scheduled upkeep hook,
//! re-embed backfill, and the Memory/hooks page parts.

use super::*;

use super::stage_kernel::Stage2KernelBundle;
use super::stage_loop::HookWiring;
use super::stage_substrate::Stage1SubstrateBundle;

pub(super) struct MemoryWiring {
    pub(super) consumers: ironclaw_loop_host::memory_consumers::MemoryLifecycleConsumers,
    pub(super) guidance: Option<String>,
    pub(super) hook_dispatcher_builder_factory:
        Option<ironclaw_turn_runner::loop_driver_host::HookDispatcherBuilderFactory>,
    pub(super) after_turn_hook_wiring: Option<ironclaw_turn_runner::runtime::AfterTurnHookWiring>,
    pub(super) page: crate::memory_page_parts::MemoryPageParts,
    pub(super) reembed: Option<ironclaw_memory_native::MemoryReembedJob>,
    pub(super) reembed_background: Option<ironclaw_memory_native::MemoryReembedTask>,
}

pub(super) fn memory_wiring(
    input: &mut RebornRuntimeInput,
    sub: &Stage1SubstrateBundle,
    kernel: &Stage2KernelBundle,
    hooks: HookWiring,
) -> Result<MemoryWiring, RebornRuntimeError> {
    let services = &sub.services;
    let resolver = &services.memory_service_resolver;
    let native = resolver.resolved_binding()
        == ironclaw_host_runtime::memory_binding::MemoryProviderBinding::Native;
    // Resolve the bound memory provider once (issue #3537): the profile
    // source, prompt-context lane, and after-turn writer all fan out from this
    // single resolution, so they agree on the bound provider (native, or `None`
    // for a disabled/third-party-without-a-provider binding). The bound
    // provider's DECLARED lifecycle set gates each consumer: a hook the
    // manifest does not declare is never wired, so it is never called.
    let resolved_memory_provider =
        resolver.resolve_provider(Arc::clone(&services.extension_filesystem) as _, None);
    let memory_lifecycle = services.memory_lifecycle.clone();
    // Scheduled memory upkeep (#7276 / #7664): whether the bound provider's
    // declared after-turn op runs, and with which prompt and cadence, is
    // `ironclaw_assistant`'s decision; composition only binds the submitter.
    let armed = ironclaw_assistant::memory_scheduled_ops::ArmedAfterTurnOp::resolve(
        &memory_lifecycle,
        &services.memory_scheduled_pass_prompts,
        resolved_memory_provider.is_some(),
        sub.memory_curation_interval_turns,
        &resolver.resolved_binding().operator_label(),
    )
    .map_err(|reason| RebornRuntimeError::MalformedConfig { reason })?;
    let after_turn_hook_wiring = armed.map(|armed| {
        Box::new(
            move |deps: ironclaw_turn_runner::runtime::AfterTurnHookDeps| {
                armed.dispatcher_factory(Arc::new(ironclaw_assistant::UnboundTurnService::new(
                    deps.thread_service,
                    deps.coordinator,
                    deps.thread_scope.agent_id,
                    deps.thread_scope.project_id,
                )))
            },
        ) as ironclaw_turn_runner::runtime::AfterTurnHookWiring
    });
    // `[embeddings]` on a native binding: backfill chunks with no vector in
    // the current space (low priority, paced) — on demand via
    // `reembed_memory`, and in the background after boot when opted in.
    let reembed = native
        .then(|| resolver.native_embedder())
        .flatten()
        .map(|embedder| {
            ironclaw_memory_native::MemoryReembedJob::new(
                Arc::clone(&services.extension_filesystem) as _,
                embedder,
            )
        });
    // Only a caller that opted in (`serve`) runs it in the background.
    let reembed_background = reembed
        .clone()
        .zip(input.memory_reembed_background.take())
        .map(|(job, options)| {
            let metrics = ironclaw_operator::operator_metrics();
            job.spawn_background(options, move |progress| {
                metrics.record_memory_reembed(progress.embedded, progress.backlog)
            })
        });
    let hooks_config = input.hooks;
    let page = crate::memory_page_parts::MemoryPageParts {
        documents: native.then(|| {
            Arc::new(crate::memory_page_parts::NativeMemoryDocuments::new(
                Arc::clone(&services.extension_filesystem) as _,
                services.memory_prompt_safety_sink.clone(),
                resolver.native_embedder(),
            )) as _
        }),
        supermemory: Arc::clone(&kernel.supermemory),
        hooks: Arc::new(
            ironclaw_extension_manager::hooks::catalog::CallerHookCatalog {
                base: ironclaw_extension_manager::hooks::catalog::hook_catalog(
                    hooks_config,
                    hooks.projection_registry.as_ref(),
                    after_turn_hook_wiring.is_some(),
                ),
                config: hooks_config,
                live: hooks.live_sources,
            },
        ),
    };
    let consumers = ironclaw_loop_host::memory_consumers::memory_lifecycle_consumers(
        resolved_memory_provider,
        &memory_lifecycle,
    );
    // The bound provider's own memory guidance for the model, if it ships any
    // (#7185), resolved generically against the BOUND provider's asset table.
    // Both conditions are necessary: a provider must be resolved (a `Disabled`
    // binding registers no `ironclaw.memory.*` tools, so the model must not be
    // told they exist), and it must declare a `guidance_doc`.
    let guidance = consumers
        .memory_context_service
        .is_some()
        .then(|| services.memory_guidance.clone())
        .flatten();
    Ok(MemoryWiring {
        consumers,
        guidance,
        hook_dispatcher_builder_factory: hooks.factory,
        after_turn_hook_wiring,
        page,
        reembed,
        reembed_background,
    })
}
