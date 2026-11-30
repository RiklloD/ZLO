//! Boot stage 3, memory: the bound memory provider fans out into the profile
//! source, prompt-context lane, after-turn writer, scheduled upkeep hook,
//! re-embed backfill, and the Memory/hooks page parts.

use super::*;

use super::stage_kernel::Stage2KernelBundle;
use super::stage_loop::HookWiring;
use super::stage_substrate::Stage1SubstrateBundle;

pub(super) struct MemoryWiring {
    pub(super) consumers: crate::memory_provider_factory::MemoryLifecycleConsumers,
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
    // Scheduled memory upkeep (#7276 / #7664): the bound provider's
    // DECLARATION arms it — validated shape, resolved prompt, recommended
    // cadence — and `[memory].curation_interval_turns` ENABLES it (owner
    // decision, 2026-08-22: background model spend stays opt-in). Config set
    // while the bound provider declares nothing is a startup error, not a
    // degraded mode (`scheduled_after_turn_interval_override` has the why).
    let interval_override = crate::memory_provider_factory::scheduled_after_turn_interval_override(
        sub.memory_curation_interval_turns,
        &memory_lifecycle,
        Some(&resolver.resolved_binding()),
    )
    .map_err(|reason| RebornRuntimeError::MalformedConfig { reason })?;
    // Which hook, at which phase, under which trust class is decided by the
    // crate that owns the dispatcher, so this is one call into it.
    let after_turn_hook_wiring = match memory_lifecycle
        .scheduled_op(ironclaw_extension_contracts::memory::MemoryScheduledTrigger::AfterTurn)
        .filter(|_| resolved_memory_provider.is_some())
        // Opt-in: an armed declaration with no configured interval stays
        // dormant. The declared `interval_turns` is the provider's
        // RECOMMENDED cadence for the config key, not an activation.
        .filter(|_| interval_override.is_some())
    {
        None => None,
        Some(declared) => {
            // The prompt was resolved fail-closed at bundle construction, so
            // a declared op always has one here; its absence is the
            // configuration error it would be, not a pass with no instruction.
            let prompt = services
                .memory_scheduled_pass_prompts
                .iter()
                .find(|(trigger, _)| *trigger == declared.trigger)
                .map(|(_, prompt)| prompt.clone())
                .ok_or_else(|| RebornRuntimeError::MalformedConfig {
                    reason: "the bound memory provider declares an after_turn scheduled op whose \
                             prompt asset did not resolve"
                        .to_string(),
                })?;
            let declared = declared.clone();
            Some(Box::new(
                move |deps: ironclaw_turn_runner::runtime::AfterTurnHookDeps| {
                    let submitter = Arc::new(ironclaw_assistant::UnboundTurnService::new(
                        deps.thread_service,
                        deps.coordinator,
                        deps.thread_scope.agent_id,
                        deps.thread_scope.project_id,
                    ));
                    // Fail closed: the bound provider declared this work. If
                    // the hook cannot install, swallowing it would leave a
                    // deployment that believes memory is being tidied while
                    // nothing runs; the build carries it out as a startup error.
                    ironclaw_assistant::memory_scheduled_ops::after_turn_scheduled_op_dispatcher_factory(
                        submitter,
                        &declared,
                        &prompt,
                        interval_override,
                    )
                },
            )
                as ironclaw_turn_runner::runtime::AfterTurnHookWiring)
        }
    };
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
    let consumers = crate::memory_provider_factory::memory_lifecycle_consumers(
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
