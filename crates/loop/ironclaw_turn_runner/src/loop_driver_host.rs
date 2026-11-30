// arch-exempt: large_file, loop host integration awaits dependency decomposition, plan #4088
use ironclaw_host_api::resource::ResourceScope;
use std::{
    collections::HashMap,
    fmt,
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use async_trait::async_trait;
use futures_util::FutureExt;
use ironclaw_event_log::SecurityAuditSink;
use ironclaw_hooks::dispatch::{HookDispatcher, HookDispatcherBuilder};
use ironclaw_hooks::middleware::{
    CapabilityInputResolver as HookCapabilityInputResolver,
    CapabilityProviderResolver as HookCapabilityProviderResolver, HookPromptMaterializationSink,
    HookedLoopCapabilityPort, HookedLoopCheckpointPort, HookedLoopModelPort, HookedLoopPromptPort,
    HookedLoopTranscriptPort,
};
use ironclaw_host_api::{
    capability_surface::CapabilitySurfacePolicy,
    ids::{CapabilityId, ExtensionId},
    resolution::{Resolution, ResolutionBatch},
};
use ironclaw_loop_host::{
    ACTIVE_TASK_COMPACTION_SYSTEM_PROMPT, AgentTurnRunCancellationFactory, CapabilityResolveError,
    CapabilitySurfacePolicyFilter, EmptyLoopCapabilityPort, EmptyUserProfileSource,
    GuardedSystemInferencePort, HostIdentityContextSource, HostInputQueue, HostManagedModelGateway,
    HostQueueLoopInputPort, HostSkillContextSource, HostUserProfileSource, LoopAttachmentReadPort,
    LoopCapabilityInputResolver, LoopCapabilityPortFactory, LoopToolImagePort,
    ModelGatewayBackedSystemInferencePort, RunCancellationFactory, RunStateLoopCancellationPort,
    StructuredOutputLoopPromptPort, SubagentLoopPromptPort, SubagentPromptComposer,
    ThreadBackedLoopContextPort, ThreadBackedLoopTranscriptPort, ThreadContextWindowCache,
    active_task_compaction_prompt_id,
};
use ironclaw_outbound::ReplyAttachmentIntentPort;
use ironclaw_threads::{SessionThreadService, ThreadScope};

use crate::driver_registry::{DriverRequirements, LoopDriverRegistryKey, RequirementLevel};
use crate::hook_gate_refs::HookGateInvocationScopePort;
use crate::planned_driver_factory::is_subagent_planned_run_profile;
use crate::structured_finalization::{
    StructuredFinalizationContextLimits, StructuredFinalizationCoordinator,
    StructuredFinalizationPort,
};
use crate::text_loop_driver::{TEXT_ONLY_DRIVER_ID, TEXT_ONLY_DRIVER_VERSION};
use ironclaw_loop_host::{ModelRouteError, ModelRouteResolver, ModelSlot};

mod config;

pub use config::{RebornLoopDriverHostError, RebornLoopDriverHostRequest, TextOnlyLoopHostConfig};
use ironclaw_loop_host::{
    HostManagedLoopCheckpointPort, HostManagedLoopProgressPort, HostManagedPromptDiagnosticSink,
    NoExtraLoopInputPort, ThreadResolvingLoopModelGateway, ThreadResolvingLoopModelGatewayParts,
};

// Legacy text-only driver key used by `is_text_only_driver_key`'s fail-closed
// allowlist. Kept alongside `TEXT_ONLY_DRIVER_ID` so legacy registry entries
// still resolve through the text-only host path. Retire once no callers
// register or persist the `lightweight_loop` key.
const LEGACY_TEXT_ONLY_DRIVER_ID: &str = "lightweight_loop";
const LEGACY_TEXT_ONLY_DRIVER_VERSION: u64 = 1;
const LEGACY_TEXT_ONLY_CHECKPOINT_SCHEMA_ID: &str = "interactive_checkpoint_v1";
const LEGACY_TEXT_ONLY_CHECKPOINT_SCHEMA_VERSION: u64 = 1;
const USER_PROFILE_WARMUP_TIMEOUT: Duration = Duration::from_millis(500);

fn should_fetch_communication_context(context: &LoopRunContext) -> bool {
    !matches!(
        context.product_context.as_ref().map(|ctx| ctx.origin),
        Some(ironclaw_turns::TurnOriginKind::WebUi)
    )
}

fn trace_host_factory_latency_ok(
    operation: &'static str,
    context: &LoopRunContext,
    started_at: Option<Instant>,
) {
    ironclaw_observability::live_latency_trace_ok!(
        "reborn_loop_host_factory",
        operation,
        started_at,
        tenant_id = %context.scope.tenant_id,
        agent_id = context.scope.agent_id.as_ref().map(|id| id.as_str()).unwrap_or(""),
        project_id = context.scope.project_id.as_ref().map(|id| id.as_str()).unwrap_or(""),
        thread_id = %context.thread_id,
        owner_user_id = context.scope.explicit_owner_user_id().map(|id| id.as_str()).unwrap_or(""),
        run_id = %context.run_id,
        turn_id = %context.turn_id,
        "reborn loop host factory operation completed",
    );
}

fn trace_host_factory_latency_error<E: ?Sized>(
    operation: &'static str,
    context: &LoopRunContext,
    started_at: Option<Instant>,
    _error: &E,
) {
    // Host errors can include backend-provided details. Keep latency traces
    // cardinality-bounded and non-sensitive; `operation` identifies the stage.
    ironclaw_observability::live_latency_trace_error!(
        "reborn_loop_host_factory",
        operation,
        started_at,
        "host_factory_error",
        tenant_id = %context.scope.tenant_id,
        agent_id = context.scope.agent_id.as_ref().map(|id| id.as_str()).unwrap_or(""),
        project_id = context.scope.project_id.as_ref().map(|id| id.as_str()).unwrap_or(""),
        thread_id = %context.thread_id,
        owner_user_id = context.scope.explicit_owner_user_id().map(|id| id.as_str()).unwrap_or(""),
        run_id = %context.run_id,
        turn_id = %context.turn_id,
        "reborn loop host factory operation failed",
    );
}

use ironclaw_loop_contracts::{
    AgentLoopHostError, AgentLoopHostErrorKind, AppendCapabilityResultRef,
    CommunicationContextProvider, EphemeralInstructionMaterializationStore,
    FinalizeAssistantMessage, HookMilestoneSink, InstructionBundleMaterializedMessage,
    InstructionMaterializationStore, InstructionSafetyContext, LoadCheckpointPayloadRequest,
    LoadedCheckpointPayload, LoopCancellationPort, LoopCancellationSignal, LoopCapabilityPort,
    LoopCheckpointPort, LoopCheckpointRequest, LoopCheckpointStateRef, LoopCompactionError,
    LoopCompactionOutcome, LoopCompactionPort, LoopCompactionRequest, LoopCompletionKind,
    LoopContextBundle, LoopContextPort, LoopContextRequest, LoopExit, LoopHostMilestoneSink,
    LoopInputAckToken, LoopInputBatch, LoopInputCursor, LoopInputPort, LoopModelBudgetAccountant,
    LoopModelGateway, LoopModelPolicyGuard, LoopModelPort, LoopModelRequest, LoopModelResponse,
    LoopModelUsage, LoopProgressEvent, LoopProgressPort, LoopPromptBundle,
    LoopPromptBundleAuthority, LoopPromptBundleRequest, LoopPromptPort, LoopRequest,
    LoopRequestBatch, LoopRunContext, LoopRunInfoPort, LoopRuntimeContext,
    LoopStreamedCapabilityCallObserver, LoopTranscriptPort, MemoryPromptContextService,
    NoOpBudgetAccountant, NoOpPolicyGuard, ProviderToolCall, ProviderToolDefinition,
    RegisterProviderToolCallRequest, RunScopedHookMilestoneSink, StageCheckpointPayloadRequest,
    SystemInferencePort, VisibleCapabilityRequest, VisibleCapabilitySurface,
};
use ironclaw_turns::{
    AgentTurnRuntimePort, AgentTurnSpawnTreeRuntimePort, LoopCheckpointStore, RunProfileId,
    TurnCheckpointId, TurnRunWake, TurnRunWakeNotifier, TurnRunWakeNotifyError, TurnStatus,
    runner::ClaimedTurnRun,
};
use ironclaw_turns::{HostManagedLoopModelPort, HostManagedLoopPromptPort};

struct ProfiledCapabilityHostRuntime {
    capability_factory: Arc<dyn LoopCapabilityPortFactory>,
}

/// Provider resolver that consults the current visible-capability surface
/// to map `capability_id` → `provider: ExtensionId`. Wires the hook
/// middleware to the same surface the inner port already tracks via
/// `SurfaceTrackingLoopCapabilityPort`. Without this, `OwnCapabilities`-
/// scoped hooks never fire because `ctx.provider` stays `None`
/// (henrypark133 Critical #2).
struct SurfaceBackedProviderResolver {
    surface_state: Arc<CapabilitySurfaceState>,
}

#[async_trait]
impl HookCapabilityProviderResolver for SurfaceBackedProviderResolver {
    async fn provider_for(&self, capability_id: &str) -> Option<ExtensionId> {
        let surface = self.surface_state.current().ok().flatten()?;
        surface
            .descriptors
            .iter()
            .find(|d| d.capability_id.as_str() == capability_id)
            .and_then(|d| d.provider.clone())
    }
}

/// Adapter that lets `HookedLoopPromptPort` write hook-emitted
/// `msg:hook.*` content into the host's `InstructionMaterializationStore`
/// so the downstream model resolver can resolve those refs. Captures the
/// `LoopRunContext` at construction time so the hook prompt port doesn't
/// need to know about run-profile types.
///
/// Threat-model + henrypark133 Critical #1: without this adapter wired
/// through the factory, hook prompt patches produce unresolvable refs and
/// the request fails with `model message reference is unavailable`.
struct InstructionStoreBackedHookSink {
    store: Arc<dyn InstructionMaterializationStore>,
    run_context: LoopRunContext,
}

impl HookPromptMaterializationSink for InstructionStoreBackedHookSink {
    fn put(
        &self,
        role: &str,
        content_ref: &ironclaw_turns::LoopMessageRef,
        safe_content: String,
    ) -> Result<(), AgentLoopHostError> {
        self.store.put_materialized_messages(
            &self.run_context,
            vec![InstructionBundleMaterializedMessage {
                role: role.to_string(),
                content_ref: content_ref.clone(),
                model_content: safe_content,
            }],
        )
    }
}

#[derive(Default)]
struct CapabilitySurfaceState {
    current: Mutex<Option<VisibleCapabilitySurface>>,
}

impl CapabilitySurfaceState {
    fn set_current(&self, surface: VisibleCapabilitySurface) -> Result<(), AgentLoopHostError> {
        let mut current = self.current.lock().map_err(|_| {
            AgentLoopHostError::new(
                AgentLoopHostErrorKind::Unavailable,
                "capability surface state is unavailable",
            )
        })?;
        *current = Some(surface);
        Ok(())
    }

    fn clear_current(&self) -> Result<(), AgentLoopHostError> {
        let mut current = self.current.lock().map_err(|_| {
            AgentLoopHostError::new(
                AgentLoopHostErrorKind::Unavailable,
                "capability surface state is unavailable",
            )
        })?;
        *current = None;
        Ok(())
    }

    fn current(&self) -> Result<Option<VisibleCapabilitySurface>, AgentLoopHostError> {
        self.current
            .lock()
            .map(|current| current.clone())
            .map_err(|_| {
                AgentLoopHostError::new(
                    AgentLoopHostErrorKind::Unavailable,
                    "capability surface state is unavailable",
                )
            })
    }
}

struct SurfaceTrackingLoopCapabilityPort {
    inner: Arc<dyn LoopCapabilityPort>,
    surface_state: Arc<CapabilitySurfaceState>,
}

impl SurfaceTrackingLoopCapabilityPort {
    fn new(inner: Arc<dyn LoopCapabilityPort>, surface_state: Arc<CapabilitySurfaceState>) -> Self {
        Self {
            inner,
            surface_state,
        }
    }
}

fn capability_may_change_visible_surface(capability_id: &CapabilityId) -> bool {
    matches!(
        capability_id.as_str(),
        "builtin.extension_install"
            | "builtin.extension_remove"
            | "builtin.ironhub_install"
            // ironclaw_assistant's on-demand plugin load: the next surface
            // carries the loaded plugin's tools.
            | "ironclaw.plugins"
    )
}

#[async_trait]
impl LoopCapabilityPort for SurfaceTrackingLoopCapabilityPort {
    fn requires_ordered_batch_invocation(&self, invocations: &[LoopRequest]) -> bool {
        self.inner.requires_ordered_batch_invocation(invocations)
    }

    fn tool_definitions(&self) -> Result<Vec<ProviderToolDefinition>, AgentLoopHostError> {
        self.inner.tool_definitions()
    }

    fn provider_tool_call_capability_ids(
        &self,
        tool_call: &ProviderToolCall,
    ) -> Result<ironclaw_loop_contracts::ProviderToolCallCapabilityIds, AgentLoopHostError> {
        // MUST delegate to inner. The LoopCapabilityPort default resolves a call by
        // searching `self.tool_definitions()` (the disclosed/advertised surface),
        // which rejects every deferred tool with "outside the visible capability
        // surface" before the inner tool-disclosure forgiving path can resolve it.
        // This is the model gateway's resolvability pre-check, so it must reach
        // inner — same reason validate/register below already delegate.
        self.inner.provider_tool_call_capability_ids(tool_call)
    }

    fn validate_provider_tool_call(
        &self,
        tool_call: &ProviderToolCall,
    ) -> Result<(), AgentLoopHostError> {
        self.inner.validate_provider_tool_call(tool_call)
    }

    async fn register_provider_tool_call(
        &self,
        request: RegisterProviderToolCallRequest,
    ) -> Result<ironclaw_loop_contracts::CapabilityCallCandidate, AgentLoopHostError> {
        // Chain-boxing: each port delegation is boxed so the stacked
        // decorator chain never compiles into a single oversized poll
        // frame (see reborn_integration_model_recovery stack-overflow).
        Box::pin(self.inner.register_provider_tool_call(request)).await
    }

    async fn visible_capabilities(
        &self,
        request: VisibleCapabilityRequest,
    ) -> Result<VisibleCapabilitySurface, AgentLoopHostError> {
        // Chain-boxing: each port delegation is boxed so the stacked
        // decorator chain never compiles into a single oversized poll
        // frame (see reborn_integration_model_recovery stack-overflow).
        let surface = Box::pin(self.inner.visible_capabilities(request)).await?;
        self.surface_state.set_current(surface.clone())?;
        Ok(surface)
    }

    async fn invoke_capability(
        &self,
        request: LoopRequest,
    ) -> Result<Resolution, AgentLoopHostError> {
        let may_change_surface = capability_may_change_visible_surface(&request.capability_id);
        // Chain-boxing: each port delegation is boxed so the stacked
        // decorator chain never compiles into a single oversized poll
        // frame (see reborn_integration_model_recovery stack-overflow).
        let resolution = Box::pin(self.inner.invoke_capability(request)).await?;
        if may_change_surface {
            self.surface_state.clear_current()?;
        }
        Ok(resolution)
    }

    async fn invoke_capability_batch(
        &self,
        request: LoopRequestBatch,
    ) -> Result<ResolutionBatch, AgentLoopHostError> {
        let may_change_surface = request
            .invocations
            .iter()
            .any(|invocation| capability_may_change_visible_surface(&invocation.capability_id));
        // Chain-boxing: each port delegation is boxed so the stacked
        // decorator chain never compiles into a single oversized poll
        // frame (see reborn_integration_model_recovery stack-overflow).
        let resolution = Box::pin(self.inner.invoke_capability_batch(request)).await?;
        if may_change_surface {
            self.surface_state.clear_current()?;
        }
        Ok(resolution)
    }
}

// `LoopCapabilityInputResolver` is now defined in `ironclaw_loop_host`
// (workspace-10 refactor); imported above.

/// Default upper bound (in bytes of UTF-8 JSON-serialized form) above which
/// [`HookCapabilityInputResolverAdapter`] refuses to forward resolved input to
/// `before_capability` hook predicates. The hook crate's
/// [`crate::ironclaw_hooks::points::SanitizedArguments`] already caps per-string
/// length and nesting depth, but does not bound total byte size; the adapter
/// rejects oversized payloads up front so an unexpectedly large blob doesn't
/// reach predicate evaluation. The default is intentionally generous (64 KiB)
/// to cover normal capability inputs; callers can tighten it via
/// [`HookCapabilityInputResolverAdapter::with_max_input_bytes`].
pub const DEFAULT_HOOK_CAPABILITY_INPUT_MAX_BYTES: usize = 64 * 1024;

/// Adapter that exposes a [`LoopCapabilityInputResolver`] to the
/// `ironclaw_hooks` middleware as a
/// [`ironclaw_hooks::middleware::CapabilityInputResolver`].
///
/// Production capability dispatch already requires a
/// [`LoopCapabilityInputResolver`] (used by [`HostRuntimeLoopCapabilityPort`]
/// to convert opaque `CapabilityInputRef`s into JSON inputs for the host
/// runtime). This adapter reuses that same resolver — and the same
/// `LoopRunContext` it was built for — to feed sanitized arguments to hook
/// predicate evaluators. Sharing the resolver guarantees that the hook
/// framework and the dispatch path see the same logical input for a given
/// `(run, input_ref)` pair.
///
/// Fail-closed semantics:
///
/// - If the inner resolver returns an error, the adapter returns `None`. The
///   hook framework treats `None` as "unresolved" and `NumericSum`-style
///   predicates fail closed (deny / pause) per the evaluator's existing
///   semantics.
/// - If the resolved JSON value exceeds the configured byte budget once
///   serialized, the adapter returns `None`. The framework's per-string
///   truncation and depth cap (in
///   [`ironclaw_hooks::points::SanitizedArguments`]) apply to predicate
///   evaluation, but the total payload size guard lives here so an oversized
///   body cannot reach the sanitizer at all.
pub struct HookCapabilityInputResolverAdapter {
    inner: Arc<dyn LoopCapabilityInputResolver>,
    run_context: LoopRunContext,
    max_input_bytes: usize,
}

impl HookCapabilityInputResolverAdapter {
    pub fn new(inner: Arc<dyn LoopCapabilityInputResolver>, run_context: LoopRunContext) -> Self {
        Self {
            inner,
            run_context,
            max_input_bytes: DEFAULT_HOOK_CAPABILITY_INPUT_MAX_BYTES,
        }
    }

    /// Override the maximum serialized-byte budget. Inputs whose serialized
    /// JSON exceeds this size resolve to `None` (predicate evaluators that
    /// depend on argument contents fail closed).
    #[must_use]
    pub fn with_max_input_bytes(mut self, max_input_bytes: usize) -> Self {
        self.max_input_bytes = max_input_bytes;
        self
    }
}

#[async_trait]
impl HookCapabilityInputResolver for HookCapabilityInputResolverAdapter {
    async fn resolve(
        &self,
        invocation: &ironclaw_loop_contracts::LoopRequest,
    ) -> Option<serde_json::Value> {
        let value = match self
            .inner
            .resolve_capability_input(&self.run_context, &invocation.input_ref)
            .await
        {
            Ok(value) => value,
            Err(error) => {
                tracing::debug!(
                    capability = %invocation.capability_id,
                    input_ref = %invocation.input_ref,
                    kind = ?error.kind,
                    safe_summary = %error.safe_summary,
                    "hook capability input resolution failed; treating as unresolved"
                );
                return None;
            }
        };
        let serialized_len = match serde_json::to_vec(&value) {
            Ok(bytes) => bytes.len(),
            Err(error) => {
                tracing::debug!(
                    capability = %invocation.capability_id,
                    input_ref = %invocation.input_ref,
                    error = %error,
                    "hook capability input could not be re-serialized; treating as unresolved"
                );
                return None;
            }
        };
        if serialized_len > self.max_input_bytes {
            tracing::debug!(
                capability = %invocation.capability_id,
                input_ref = %invocation.input_ref,
                serialized_len,
                max_input_bytes = self.max_input_bytes,
                "hook capability input exceeded byte budget; treating as unresolved"
            );
            return None;
        }
        Some(value)
    }
}

// `LoopCapabilityResultWriter` is now defined in `ironclaw_loop_host`
// (workspace-10 refactor); imported above.

pub type HookDispatcherFactory = Arc<dyn Fn() -> Arc<HookDispatcher> + Send + Sync + 'static>;

/// The per-run inputs a [`HookDispatcherBuilderFactory`] may read.
///
/// `scope` is the run's resource scope (tenant + acting user), so a factory
/// can bind run-scoped, user-owned inputs — such as an installed extension's
/// current settings — to the hooks it installs. It carries identity only,
/// never authority.
#[derive(Debug, Clone)]
pub struct HookDispatcherBuildRequest {
    pub scope: ResourceScope,
}

/// Future returned by a [`HookDispatcherBuilderFactory`].
pub type HookDispatcherBuilderFuture =
    Pin<Box<dyn Future<Output = Result<HookDispatcherBuilder, RebornLoopDriverHostError>> + Send>>;

/// Per-run hook dispatcher builder factory.
///
/// Returns a freshly-minted [`HookDispatcherBuilder`] per host build, or an
/// error if the per-run install fails. Async so a factory can read the live
/// extension set and run-scoped inputs (module bytes, settings) for the run
/// it is building; [`sync_hook_dispatcher_builder_factory`] adapts a plain
/// closure. The `Result` exists so a regression surfaces as a build error
/// rather than a panic (CLAUDE.md forbids `.expect()` in production code).
pub type HookDispatcherBuilderFactory =
    Arc<dyn Fn(HookDispatcherBuildRequest) -> HookDispatcherBuilderFuture + Send + Sync + 'static>;

/// Adapt a synchronous, request-independent builder closure into a
/// [`HookDispatcherBuilderFactory`].
pub fn sync_hook_dispatcher_builder_factory<F>(factory: F) -> HookDispatcherBuilderFactory
where
    F: Fn() -> Result<HookDispatcherBuilder, RebornLoopDriverHostError> + Send + Sync + 'static,
{
    Arc::new(move |_request: HookDispatcherBuildRequest| {
        let built = factory();
        Box::pin(async move { built })
    })
}

pub struct RebornLoopDriverHostFactory<S, G>
where
    S: SessionThreadService + ?Sized,
    G: HostManagedModelGateway + ?Sized,
{
    thread_service: Arc<S>,
    thread_scope: ThreadScope,
    model_gateway: Arc<G>,
    model_route_resolver: Option<Arc<dyn ModelRouteResolver>>,
    loop_checkpoint_store: Arc<dyn LoopCheckpointStore>,
    milestone_sink: Arc<dyn LoopHostMilestoneSink>,
    model_accountant: Arc<dyn LoopModelBudgetAccountant>,
    model_policy_guard: Arc<dyn LoopModelPolicyGuard>,
    cancellation_factory: Arc<dyn RunCancellationFactory>,
    /// The journal-backed ownership authority. Held so every host this factory
    /// builds can fence its transcript writes on the claimed run's lease still
    /// being live (`ThreadBackedLoopTranscriptPort::with_run_lease_fence`).
    agent_turn_runtime: Arc<dyn AgentTurnSpawnTreeRuntimePort>,
    config: TextOnlyLoopHostConfig,
    skill_context_source: Option<Arc<dyn HostSkillContextSource>>,
    attachment_read_port: Option<Arc<dyn LoopAttachmentReadPort>>,
    tool_image_port: Option<Arc<dyn LoopToolImagePort>>,
    prompt_diagnostic_sink: Option<Arc<dyn HostManagedPromptDiagnosticSink>>,
    reply_attachment_intent_port: Option<Arc<dyn ReplyAttachmentIntentPort>>,
    /// Optional hook dispatcher factory. When set, the factory invokes the
    /// closure on every `build_text_only_host*` call to obtain a fresh
    /// `HookDispatcher`, wraps it in `Arc`, and then plumbs it through
    /// `HookedLoopCapabilityPort` / `HookedLoopPromptPort`. Building a fresh
    /// dispatcher per host build means **dispatcher-local** state —
    /// slot-poisoning and any registry mutations done while a run is active —
    /// does not leak into the next run.
    ///
    /// This per-run freshness applies to the dispatcher/registry only. It does
    /// **not** apply to predicate counter state: rate-limit / value-cap
    /// counters are keyed `(hook, tenant, capability)` with no `run_id` and are
    /// deliberately TENANT-scoped, so they are shared across every run within a
    /// tenant (a run-scoped rate limit would reset each run and enforce
    /// nothing). The composition root captures one `PredicateEvaluator` per
    /// tenant and shares it across the dispatchers this factory mints — see
    /// `ironclaw_composition::hooks` ("Predicate counter scoping").
    /// Default behavior (no factory) is unchanged from the pre-hooks shape.
    hook_dispatcher_factory: Option<HookDispatcherFactory>,
    /// Per-build builder factory. Preferred over `hook_dispatcher_factory`
    /// because it lets the host factory attach the run-scoped milestone
    /// sink internally (henrypark133 Critical #4). Exactly one of these
    /// two should be set; if both are, the builder factory wins.
    hook_dispatcher_builder_factory: Option<HookDispatcherBuilderFactory>,
    /// Optional hook security-audit sink. Applied only on the builder-factory
    /// path, where the dispatcher is still mutable before Arc wrapping.
    hook_security_audit_sink: Option<Arc<dyn SecurityAuditSink>>,
    /// Optional capability-input resolver. When the hook dispatcher is set
    /// and a resolver is configured, the factory wraps it in a
    /// [`HookCapabilityInputResolverAdapter`] (bound to the current
    /// `LoopRunContext`) and threads it into `HookedLoopCapabilityPort` so
    /// argument-dependent predicates (e.g., `NumericSum`) evaluate against
    /// real capability arguments instead of failing closed.
    capability_input_resolver: Option<Arc<dyn LoopCapabilityInputResolver>>,
    /// Optional gate-ref factory for hook `PauseApproval` / `PauseAuth`
    /// decisions. Default behavior (no factory) is fail-closed — the hook
    /// suspension surfaces as `Denied`. Production deployments must install
    /// a factory that talks to the host's approval/auth router; tests can
    /// install `UuidHookGateRefFactory` to exercise the affirmative path.
    /// See [`Self::with_hook_gate_ref_factory`].
    hook_gate_ref_factory: Option<Arc<dyn ironclaw_hooks::middleware::HookGateRefFactory>>,
    /// Per-build hook-gate-factory builder. See
    /// [`Self::with_hook_gate_ref_factory_builder`].
    hook_gate_ref_factory_builder: Option<HookGateRefFactoryBuilder>,
    safety_context: InstructionSafetyContext,
    identity_context_source: Option<Arc<dyn HostIdentityContextSource>>,
    /// Per-run user agent-context profile source. Started once at loop start
    /// and stamped into `LoopRuntimeContext.user_profile` only if it resolves
    /// before prompt wiring reaches the profile handoff. Defaults to
    /// `EmptyUserProfileSource` (returns `None`) so callers that do not wire a
    /// profile source degrade gracefully rather than failing.
    user_profile_source: Arc<dyn HostUserProfileSource>,
    /// Per-run proactive-memory source. Resolved once at the first prompt build
    /// of the run; its admitted snippets are surfaced into the prompt's "memory"
    /// section every turn. Optional; production wires `None` pending #5013, so a
    /// composition without a memory backend degrades gracefully. (Unlike
    /// `user_profile_source` — a non-optional null-object defaulting to
    /// `EmptyUserProfileSource` — this is a genuine `Option`.)
    // arch-exempt: optional_arc, deferred production wiring, issue #5013
    memory_context_service: Option<Arc<dyn MemoryPromptContextService>>,
    communication_context_provider: Option<Arc<dyn CommunicationContextProvider>>,
    input_queue: Option<Arc<dyn HostInputQueue>>,
    profiled_capabilities: Option<ProfiledCapabilityHostRuntime>,
    subagent_prompt_composer: Option<SubagentPromptComposer>,
    driver_requirements: HashMap<LoopDriverRegistryKey, DriverRequirements>,
}

/// Per-host-build callback that produces a fresh hook-gate factory bound
/// to the active run. Preferred over a shared `Arc<dyn HookGateRefFactory>`
/// because it eliminates the stale-`LoopRunContext` capture risk
/// serrrfirat MEDIUM (5-15 review on PR #3633) flagged: a single shared
/// factory carries whatever run context it was constructed against, and
/// the host reuses the same `Arc` across every host it produces — so a
/// second host build could mint gate refs against the first build's run
/// context.
pub type HookGateRefFactoryBuilder = Arc<
    dyn Fn(&LoopRunContext) -> Arc<dyn ironclaw_hooks::middleware::HookGateRefFactory>
        + Send
        + Sync,
>;

impl<S, G> RebornLoopDriverHostFactory<S, G>
where
    S: SessionThreadService + ?Sized + Send + Sync + 'static,
    G: HostManagedModelGateway + ?Sized + Send + Sync + 'static,
{
    // arch-exempt: too_many_args, needs LoopHostDependencies aggregation, plan #4088
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        thread_service: Arc<S>,
        thread_scope: ThreadScope,
        model_gateway: Arc<G>,
        agent_turn_runtime: Arc<dyn AgentTurnSpawnTreeRuntimePort>,
        loop_checkpoint_store: Arc<dyn LoopCheckpointStore>,
        milestone_sink: Arc<dyn LoopHostMilestoneSink>,
        config: TextOnlyLoopHostConfig,
        safety_context: InstructionSafetyContext,
    ) -> Self {
        let cancellation_factory: Arc<dyn RunCancellationFactory> =
            Arc::new(AgentTurnRunCancellationFactory::new(
                Arc::clone(&agent_turn_runtime) as Arc<dyn AgentTurnRuntimePort>,
            ));
        Self {
            thread_service,
            thread_scope,
            model_gateway,
            model_route_resolver: None,
            loop_checkpoint_store,
            milestone_sink,
            model_accountant: Arc::new(NoOpBudgetAccountant),
            model_policy_guard: Arc::new(NoOpPolicyGuard),
            cancellation_factory,
            agent_turn_runtime,
            config,
            skill_context_source: None,
            attachment_read_port: None,
            tool_image_port: None,
            prompt_diagnostic_sink: None,
            reply_attachment_intent_port: None,
            hook_dispatcher_factory: None,
            hook_dispatcher_builder_factory: None,
            hook_security_audit_sink: None,
            capability_input_resolver: None,
            hook_gate_ref_factory: None,
            hook_gate_ref_factory_builder: None,
            safety_context,
            identity_context_source: None,
            user_profile_source: Arc::new(EmptyUserProfileSource),
            memory_context_service: None,
            communication_context_provider: None,
            input_queue: None,
            profiled_capabilities: None,
            subagent_prompt_composer: None,
            driver_requirements: HashMap::new(),
        }
    }

    pub fn with_cancellation_factory(mut self, factory: Arc<dyn RunCancellationFactory>) -> Self {
        self.cancellation_factory = factory;
        self
    }

    /// Per-run thread scope: the factory's installation scope
    /// (tenant/agent/project) with `owner_user_id` re-pointed at the
    /// run's authenticated actor. This is what makes the WebChat v2
    /// surface multi-user — each caller's thread reads and writes land
    /// in their own `owners/<user>` subtree (via
    /// [`ThreadScope::to_resource_scope`]), matching the owner the
    /// product service already creates threads under
    /// (`reborn_services::create_thread` scopes to `caller.user_id`).
    ///
    /// The re-scoping applies only when the factory is owner-scoped (it
    /// declares an owner, as the serve path does by pinning the runtime
    /// owner). An owner-less factory keeps its shared/system slot, so
    /// owner-agnostic flows and runs without an actor (background tasks,
    /// triggers) are unaffected.
    fn effective_thread_scope(&self, run_context: &LoopRunContext) -> ThreadScope {
        ironclaw_loop_host::ThreadScopeResolver::resolve_for_turn(
            &self.thread_scope,
            &run_context.scope,
            run_context.actor(),
        )
    }

    fn build_guarded_system_inference(
        &self,
        run_context: &LoopRunContext,
    ) -> Arc<dyn SystemInferencePort> {
        self.build_guarded_system_inference_with_warm_prefix(run_context)
            .0
    }

    /// The guarded system-inference port plus the warm-prefix cache of the
    /// very gateway it dispatches through (resolved once): that gateway
    /// recorded this run's live prefixes and is the only one that can replay
    /// them for cache-forked compaction.
    fn build_guarded_system_inference_with_warm_prefix(
        &self,
        run_context: &LoopRunContext,
    ) -> (
        Arc<dyn SystemInferencePort>,
        Option<Arc<ironclaw_loop_host::WarmPrefixCache>>,
    ) {
        let (direct, warm_prefix_cache): (Arc<dyn SystemInferencePort>, _) =
            if let Some(gw) = self.model_gateway.resolve_for_scope(&run_context.scope) {
                let warm_prefix_cache = gw.warm_prefix_cache();
                (
                    Arc::new(ModelGatewayBackedSystemInferencePort::new(
                        gw,
                        run_context.clone(),
                    )),
                    warm_prefix_cache,
                )
            } else {
                (
                    Arc::new(ModelGatewayBackedSystemInferencePort::new(
                        Arc::clone(&self.model_gateway),
                        run_context.clone(),
                    )),
                    self.model_gateway.warm_prefix_cache(),
                )
            };
        let guarded = Arc::new(GuardedSystemInferencePort::new(
            direct,
            run_context.clone(),
            Arc::clone(&self.model_accountant),
            Arc::clone(&self.model_policy_guard),
        ));
        (guarded, warm_prefix_cache)
    }

    fn build_compaction_ports(&self, run_context: &LoopRunContext) -> Arc<dyn LoopCompactionPort> {
        let (system_inference, warm_prefix_cache) =
            self.build_guarded_system_inference_with_warm_prefix(run_context);
        let warm_prefix_source = warm_prefix_cache.map(|cache| {
            Arc::new(ironclaw_loop_host::WarmPrefixCacheCompactionSource::new(
                cache,
                run_context.run_id,
            )) as Arc<dyn ironclaw_loop_host::CompactionWarmPrefixSource>
        });
        ironclaw_loop_host::host_managed_loop_compaction_port_with_warm_prefix(
            system_inference,
            Arc::clone(&self.thread_service),
            self.effective_thread_scope(run_context),
            active_task_compaction_prompt_id(),
            ACTIVE_TASK_COMPACTION_SYSTEM_PROMPT,
            warm_prefix_source,
        )
    }

    pub fn with_skill_context_source(mut self, source: Arc<dyn HostSkillContextSource>) -> Self {
        self.skill_context_source = Some(source);
        self
    }

    pub fn with_attachment_read_port(mut self, port: Arc<dyn LoopAttachmentReadPort>) -> Self {
        self.attachment_read_port = Some(port);
        self
    }

    pub fn with_tool_image_port(mut self, port: Arc<dyn LoopToolImagePort>) -> Self {
        self.tool_image_port = Some(port);
        self
    }

    pub fn with_prompt_diagnostic_sink(
        mut self,
        sink: Arc<dyn HostManagedPromptDiagnosticSink>,
    ) -> Self {
        self.prompt_diagnostic_sink = Some(sink);
        self
    }

    pub fn with_reply_attachment_intent_port(
        mut self,
        port: Arc<dyn ReplyAttachmentIntentPort>,
    ) -> Self {
        self.reply_attachment_intent_port = Some(port);
        self
    }

    /// Install a hook dispatcher factory closure. The closure is invoked once
    /// on every `build_text_only_host*` call to mint a fresh
    /// [`HookDispatcher`], which the factory then wraps in `Arc` and threads
    /// through `HookedLoopCapabilityPort` / `HookedLoopPromptPort`.
    ///
    /// This is the recommended hook installation path: per-build construction
    /// gives each host its own dispatcher, so slot poisoning, registry
    /// mutations, and any other dispatcher-owned state are scoped to a single
    /// run rather than shared across every host the factory ever produces.
    ///
    /// **Hook telemetry**: to surface hook dispatch in the host's milestone
    /// stream, the closure itself should attach a
    /// [`ironclaw_loop_contracts::HookMilestoneSink`] (typically a
    /// [`ironclaw_loop_contracts::RunScopedHookMilestoneSink`] wrapping
    /// the factory's `LoopHostMilestoneSink`) before returning the
    /// dispatcher. The wrapping happens inside the closure so each run gets a
    /// dispatcher already configured for telemetry. Hook activity is
    /// invisible to observers when no sink is attached.
    pub fn with_hook_dispatcher_factory<F>(mut self, factory: F) -> Self
    where
        F: Fn() -> Arc<HookDispatcher> + Send + Sync + 'static,
    {
        self.hook_dispatcher_factory = Some(Arc::new(factory));
        self
    }

    /// Install a capability-input resolver for hook predicate evaluation.
    /// When set alongside a hook dispatcher, hook predicates that depend on
    /// argument contents (`ValueOrRateBound::NumericSum`, etc.) see real,
    /// sanitized input values; otherwise they fail closed because the hooks
    /// middleware defaults to the framework's `NullCapabilityInputResolver`.
    ///
    /// The resolver is the same trait used by [`HostRuntimeLoopCapabilityPort`]
    /// to convert opaque capability input refs into JSON arguments; production
    /// callers typically share a single implementation between dispatch and
    /// hook evaluation so both observe the same logical input.
    /// Install a hook dispatcher *builder* factory. **Preferred over
    /// [`Self::with_hook_dispatcher_factory`]** because the host factory
    /// can attach a `RunScopedHookMilestoneSink` keyed to the current
    /// `LoopRunContext` *internally*, before the builder is sealed —
    /// guaranteeing hook telemetry carries the right run/thread scope
    /// without caller bookkeeping (henrypark133 Critical #4).
    ///
    /// The closure is invoked once per `build_text_only_host*` call. It
    /// should construct a clean builder (no pre-attached milestone sink —
    /// the host wires one). Manifest-driven hook installations happen
    /// inside the closure exactly as with the legacy factory.
    pub fn with_hook_dispatcher_builder_factory<F>(self, factory: F) -> Self
    where
        F: Fn() -> Result<HookDispatcherBuilder, RebornLoopDriverHostError> + Send + Sync + 'static,
    {
        self.with_run_scoped_hook_dispatcher_builder_factory(sync_hook_dispatcher_builder_factory(
            factory,
        ))
    }

    /// Install an async, run-scoped [`HookDispatcherBuilderFactory`]. Same
    /// per-build contract as [`Self::with_hook_dispatcher_builder_factory`];
    /// the factory additionally receives the run's [`HookDispatcherBuildRequest`].
    pub fn with_run_scoped_hook_dispatcher_builder_factory(
        mut self,
        factory: HookDispatcherBuilderFactory,
    ) -> Self {
        self.hook_dispatcher_builder_factory = Some(factory);
        self
    }

    pub fn with_hook_security_audit_sink(mut self, sink: Arc<dyn SecurityAuditSink>) -> Self {
        self.hook_security_audit_sink = Some(sink);
        self
    }

    pub fn with_capability_input_resolver(
        mut self,
        resolver: Arc<dyn LoopCapabilityInputResolver>,
    ) -> Self {
        self.capability_input_resolver = Some(resolver);
        self
    }

    /// Install a `HookGateRefFactory` for hook-emitted `PauseApproval` /
    /// `PauseAuth` decisions. The default (no factory) is fail-closed: the
    /// suspension surfaces as `Denied` so the loop doesn't park on an
    /// unresolvable ref.
    ///
    /// Production: install a factory that reserves a gate through the
    /// host's real approval/auth router so the ref carries lease + one-shot
    /// semantics. Tests/dev: install `UuidHookGateRefFactory` to exercise
    /// the affirmative `ApprovalRequired { gate_ref }` shape (the refs are
    /// locally unique but not router-registered — production must not use
    /// this).
    /// **Deprecated for production use.** A single shared factory captures
    /// its `LoopRunContext` (typically through the `Fn() ->
    /// HookGateReservationContext` closure passed to
    /// `RouterBackedHookGateRefFactory::try_new`) at construction time
    /// and reuses it for every host build. The host factory itself
    /// produces many hosts with different run contexts, so a later
    /// build can mint a gate ref against a stale run — exactly the
    /// integration footgun serrrfirat MEDIUM on PR #3633 (5-15 review)
    /// flagged. Use [`Self::with_hook_gate_ref_factory_builder`]
    /// instead, which receives the current `LoopRunContext` per build
    /// so the factory can carry the right run identity by construction.
    #[deprecated(
        since = "0.1.0",
        note = "shared factory captures stale LoopRunContext across host \
                builds. Use `with_hook_gate_ref_factory_builder(|run_ctx| ...)` \
                so the factory is constructed fresh per host with the right \
                run context."
    )]
    pub fn with_hook_gate_ref_factory(
        mut self,
        factory: Arc<dyn ironclaw_hooks::middleware::HookGateRefFactory>,
    ) -> Self {
        self.hook_gate_ref_factory = Some(factory);
        self
    }

    /// Install a per-build hook-gate-factory builder. The closure is
    /// invoked once per `build_text_only_host*` call with the current
    /// `LoopRunContext`; the returned factory is wired into that host's
    /// `HookedLoopCapabilityPort`. This is the preferred path for
    /// router-backed factories that need to bind the active run/actor
    /// at mint time (serrrfirat MEDIUM on PR #3633 5-15 review).
    pub fn with_hook_gate_ref_factory_builder<F>(mut self, factory_builder: F) -> Self
    where
        F: Fn(&LoopRunContext) -> Arc<dyn ironclaw_hooks::middleware::HookGateRefFactory>
            + Send
            + Sync
            + 'static,
    {
        self.hook_gate_ref_factory_builder = Some(Arc::new(factory_builder));
        self
    }

    /// Install a shared [`HookDispatcher`] that wraps the capability and
    /// prompt ports for every host built by this factory.
    ///
    /// **Deprecated for production use.** This is preserved as a thin
    /// backward-compat wrapper that adapts a single `Arc<HookDispatcher>`
    /// into a factory closure cloning the same instance on every build. As a
    /// result, dispatcher-owned mutable state (poisoned slots, predicate
    /// counters, registry mutations) is **shared across every run** the
    /// factory produces — a hook poisoned in run N stays poisoned for runs
    /// N+1, N+2, …
    ///
    /// New callers should prefer [`Self::with_hook_dispatcher_factory`],
    /// which mints a fresh dispatcher per host build and isolates
    /// dispatcher-local state (slot-poisoning, registry mutations) per run.
    /// Predicate counter state is the exception: it is tenant-scoped and shared
    /// across runs by design (see [`Self::with_hook_dispatcher_factory`] and
    /// `ironclaw_composition::hooks`, "Predicate counter scoping").
    pub fn with_hook_dispatcher(self, dispatcher: Arc<HookDispatcher>) -> Self {
        // Single-instance Arc cloning preserves the legacy shared-state shape
        // so existing call sites and tests behave identically. New code paths
        // should reach for `with_hook_dispatcher_factory` instead.
        self.with_hook_dispatcher_factory(move || Arc::clone(&dispatcher))
    }

    /// **DEPRECATED.** Earlier docs claimed this would defer `.build_arc()`
    /// until the host factory finalizes wiring, but the implementation
    /// always called it eagerly and routed through the legacy shared-
    /// dispatcher adapter (serrrfirat P2 #3 on PR #3573). Callers using
    /// this path lost per-run dispatcher isolation and the run-scoped
    /// milestone sink. Use [`Self::with_hook_dispatcher_builder_factory`]
    /// — pass a closure that builds a fresh builder per host — for the
    /// behavior this method's name implied, or
    /// [`Self::with_hook_dispatcher`] if you actually want the shared
    /// dispatcher.
    #[deprecated(
        since = "0.1.0",
        note = "this method always called build_arc() eagerly and routed \
                through the shared-dispatcher adapter, contradicting the \
                doc-claimed deferred semantics. Use \
                `with_hook_dispatcher_builder_factory(|| builder())` for \
                per-build isolation, or `with_hook_dispatcher(...)` if you \
                meant the shared adapter explicitly."
    )]
    pub fn with_hook_dispatcher_builder(self, builder: HookDispatcherBuilder) -> Self {
        self.with_hook_dispatcher(builder.build_arc())
    }

    // Queue ownership follows the same factory used for capability/context
    // ports. PlannedDriver delegates fully to the host for input port
    // construction.
    pub fn with_input_queue(mut self, queue: Arc<dyn HostInputQueue>) -> Self {
        self.input_queue = Some(queue);
        self
    }

    pub fn with_identity_context_source(
        mut self,
        source: Arc<dyn HostIdentityContextSource>,
    ) -> Self {
        self.identity_context_source = Some(source);
        self
    }

    /// Installs the per-user profile source. Resolution starts once at loop
    /// start, but chat prompt construction only consumes it if it is already
    /// available by the prompt-port handoff; otherwise the advisory profile
    /// read continues in the background and the turn proceeds without it. When
    /// not called the factory defaults to `EmptyUserProfileSource`.
    pub fn with_user_profile_source(mut self, source: Arc<dyn HostUserProfileSource>) -> Self {
        self.user_profile_source = source;
        self
    }

    /// Installs the proactive-memory source. When wired, the loop context port
    /// fetches both memory lanes ONCE at the first prompt build of the run and
    /// surfaces the admitted snippets into the prompt's "memory" section every
    /// turn. When not called the loop carries no memory (graceful default).
    pub fn with_memory_context_service(
        mut self,
        service: Arc<dyn MemoryPromptContextService>,
    ) -> Self {
        self.memory_context_service = Some(service);
        self
    }

    pub fn with_communication_context_provider(
        mut self,
        provider: Arc<dyn CommunicationContextProvider>,
    ) -> Self {
        self.communication_context_provider = Some(provider);
        self
    }

    /// Install a runner-private factory that already resolves and applies the
    /// effective capability profile during port construction.
    pub(crate) fn with_resolved_profiled_capability_port_factory(
        mut self,
        capability_factory: Arc<dyn LoopCapabilityPortFactory>,
    ) -> Self {
        self.profiled_capabilities = Some(ProfiledCapabilityHostRuntime { capability_factory });
        self
    }

    pub fn with_subagent_prompt_composer(mut self, composer: SubagentPromptComposer) -> Self {
        self.subagent_prompt_composer = Some(composer);
        self
    }

    pub fn with_driver_requirements(
        mut self,
        driver_requirements: HashMap<LoopDriverRegistryKey, DriverRequirements>,
    ) -> Self {
        self.driver_requirements = driver_requirements;
        self
    }

    pub fn with_model_route_resolver(mut self, resolver: Arc<dyn ModelRouteResolver>) -> Self {
        self.model_route_resolver = Some(resolver);
        self
    }

    pub fn with_model_budget_accountant(
        mut self,
        accountant: Arc<dyn LoopModelBudgetAccountant>,
    ) -> Self {
        self.model_accountant = accountant;
        self
    }

    pub fn with_model_policy_guard(mut self, policy_guard: Arc<dyn LoopModelPolicyGuard>) -> Self {
        self.model_policy_guard = policy_guard;
        self
    }

    pub async fn build_text_only_host(
        &self,
        request: RebornLoopDriverHostRequest,
    ) -> Result<RebornLoopDriverHost, RebornLoopDriverHostError> {
        self.build_text_only_host_with_capabilities(request, Arc::new(EmptyLoopCapabilityPort))
            .await
    }

    pub async fn build_text_only_host_with_capabilities(
        &self,
        request: RebornLoopDriverHostRequest,
        capabilities: Arc<dyn LoopCapabilityPort>,
    ) -> Result<RebornLoopDriverHost, RebornLoopDriverHostError> {
        validate_claimed_run_context(&request.claimed_run, &request.loop_run_context)?;
        // Resolve the per-caller thread scope once; every thread read/write
        // port below uses it so a logged-in user's turn touches only their
        // own `owners/<user>` subtree.
        let effective_scope = self.effective_thread_scope(&request.loop_run_context);
        validate_thread_scope(&effective_scope, &request.loop_run_context)?;

        let max_messages = self.config.max_messages.max(1);
        let mut run_context = self.attach_model_route_snapshot(request.loop_run_context)?;
        let scoped_model_gateway = self.model_gateway.resolve_for_scope(&run_context.scope);
        let model_context_window_tokens = if let Some(gateway) = scoped_model_gateway.as_ref() {
            gateway
                .model_context_window_tokens(
                    &run_context.resolved_run_profile.model_profile_id,
                    0,
                    run_context.resolved_model_route.as_ref(),
                )
                .await
        } else {
            self.model_gateway
                .model_context_window_tokens(
                    &run_context.resolved_run_profile.model_profile_id,
                    0,
                    run_context.resolved_model_route.as_ref(),
                )
                .await
        };
        let prompt_context_budget = model_context_window_tokens
            .map(|tokens| {
                self.config
                    .prompt_context_budget
                    .with_context_limit_tokens(tokens)
            })
            .unwrap_or(self.config.prompt_context_budget);
        run_context.model_context_window_tokens = model_context_window_tokens;

        // Kick off advisory communication-context fetches only for origins that
        // can use delivery/channel context. WebUI chat renders its origin without
        // touching the provider, so plain chat prompts avoid unrelated reads.
        let communication_fetch = if should_fetch_communication_context(&run_context) {
            self.communication_context_provider
                .as_ref()
                .map(|provider| {
                    provider.begin_communication_context(
                        run_context.scope.clone(),
                        run_context.actor().cloned(),
                    )
                })
        } else {
            None
        };
        let user_profile_source = Arc::clone(&self.user_profile_source);
        let user_profile_run_context = run_context.clone();
        let user_profile_fetch = tokio::spawn(async move {
            tokio::time::timeout(
                USER_PROFILE_WARMUP_TIMEOUT,
                user_profile_source.resolve_user_profile(&user_profile_run_context),
            )
            .await
            .ok()
            .flatten()
        });
        // Build the live cancellation handle in parallel with the rest of host
        // setup. The claimed run state is already validated by the scheduler, so
        // the process-backed projection can avoid a second seed read on the
        // host construction path while still registering for wake flips and
        // the polling fallback.
        let cancellation_factory = Arc::clone(&self.cancellation_factory);
        let cancellation_state = request.claimed_run.state.clone();
        let cancellation_handle_fetch = tokio::spawn(async move {
            cancellation_factory
                .handle_for_claimed_run(&cancellation_state)
                .await
        });

        let context_window_cache = Arc::new(ThreadContextWindowCache::default());
        let mut context_adapter = ThreadBackedLoopContextPort::new(
            Arc::clone(&self.thread_service),
            effective_scope.clone(),
            run_context.clone(),
            max_messages,
        )
        .with_prompt_context_token_budget(prompt_context_budget)
        .with_context_window_cache(Arc::clone(&context_window_cache));
        // An unbound run's prepared context is its COMPLETE input by
        // contract: no skill, identity, or memory lane is folded in, so the
        // caller's declared context is exactly what the model sees.
        let unbound_run = run_context.resolved_run_profile.profile_id.is_unbound();
        if !unbound_run && let Some(source) = self.skill_context_source.as_ref() {
            context_adapter = context_adapter.with_skill_context_source(source.clone());
        }
        if !unbound_run && let Some(source) = self.identity_context_source.as_ref() {
            context_adapter = context_adapter.with_identity_context_source(source.clone());
        }
        if !unbound_run && let Some(service) = self.memory_context_service.as_ref() {
            context_adapter = context_adapter.with_memory_context_service(service.clone());
        }
        // Channel-origin runs carry host-fetched conversation history on the
        // persisted product context; the port renders it as one framed
        // UNTRUSTED system-context block beside identity/skill context.
        if let Some(channel_context) = run_context
            .product_context
            .as_ref()
            .and_then(|product| product.channel_context.as_ref())
        {
            context_adapter =
                context_adapter.with_channel_conversation_context(channel_context.clone());
        }
        context_adapter = context_adapter.with_milestone_sink(Arc::clone(&self.milestone_sink));
        let context: Arc<dyn LoopContextPort> = Arc::new(context_adapter);
        // Mint a fresh dispatcher per build when a factory is installed. This
        // localizes dispatcher-owned state (slot poisoning, registry edits) to
        // this one host so it cannot leak into the next run that shares this
        // factory. NOTE: predicate counter state is NOT localized here — the
        // evaluator/backend is captured once per tenant by the composition root
        // and shared across runs by design (tenant-scoped rate/value caps; see
        // `ironclaw_composition::hooks`, "Predicate counter scoping").
        //
        // Builder-factory path (preferred): the factory hands back a
        // mutable builder; we attach a `RunScopedHookMilestoneSink` keyed
        // to *this* run's `LoopRunContext` *before* sealing. Hook
        // telemetry then carries the correct run/thread scope without
        // depending on the closure capturing the right context (which
        // would silently misattribute across reuses — henrypark133
        // Critical #4).
        let dispatcher_started_at = ironclaw_observability::live_latency_started_at();
        let per_build_dispatcher = match (
            self.hook_dispatcher_builder_factory.as_ref(),
            self.hook_dispatcher_factory.as_ref(),
        ) {
            (Some(builder_factory), _) => {
                let mut builder = builder_factory(HookDispatcherBuildRequest {
                    scope: hook_build_scope(&run_context),
                })
                .await?;
                if let Some(sink) = self.hook_security_audit_sink.as_ref() {
                    builder = builder.with_security_audit_sink(Arc::clone(sink));
                }
                let run_scoped: Arc<dyn HookMilestoneSink> =
                    Arc::new(RunScopedHookMilestoneSink::new(
                        run_context.clone(),
                        Arc::clone(&self.milestone_sink) as _,
                    ));
                Some(builder.with_milestone_sink(run_scoped).build_arc())
            }
            (None, Some(factory)) => Some(factory()),
            (None, None) => None,
        };
        trace_host_factory_latency_ok("dispatcher_setup", &run_context, dispatcher_started_at);

        let instruction_materialization_store: Arc<dyn InstructionMaterializationStore> =
            Arc::new(EphemeralInstructionMaterializationStore::default());
        let surface_state = Arc::new(CapabilitySurfaceState::default());
        let mut capabilities: Arc<dyn LoopCapabilityPort> = Arc::new(
            SurfaceTrackingLoopCapabilityPort::new(capabilities, Arc::clone(&surface_state)),
        );
        if let Some(dispatcher) = per_build_dispatcher.as_ref() {
            // Wire a surface-backed provider resolver so OwnCapabilities-
            // scoped hooks can see `ctx.provider` (henrypark133 Critical #2).
            // Without this, the middleware keeps NullCapabilityProviderResolver
            // and every OwnCapabilities hook is inert because provider stays
            // None.
            let provider_resolver: Arc<dyn HookCapabilityProviderResolver> =
                Arc::new(SurfaceBackedProviderResolver {
                    surface_state: Arc::clone(&surface_state),
                });
            let mut hooked = HookedLoopCapabilityPort::new(
                Arc::clone(&capabilities),
                Arc::clone(dispatcher),
                run_context.scope.tenant_id.clone(),
            )
            .with_provider_resolver(provider_resolver);
            // Prefer the per-build builder (serrrfirat MEDIUM on PR
            // #3633 5-15 review): each host build invokes the closure
            // with its own `LoopRunContext`, so the resulting factory
            // can't capture stale run/actor identity. Fall back to the
            // deprecated shared factory if only the older API is wired.
            let per_build_gate_factory = self
                .hook_gate_ref_factory_builder
                .as_ref()
                .map(|builder| builder(&run_context))
                .or_else(|| self.hook_gate_ref_factory.clone());
            let has_gate_factory = per_build_gate_factory.is_some();
            if let Some(factory) = per_build_gate_factory {
                hooked = hooked.with_gate_ref_factory(factory);
            }
            if let Some(input_resolver) = self.capability_input_resolver.as_ref() {
                let adapter: Arc<dyn HookCapabilityInputResolver> =
                    Arc::new(HookCapabilityInputResolverAdapter::new(
                        Arc::clone(input_resolver),
                        run_context.clone(),
                    ));
                hooked = hooked.with_resolver(adapter);
            }
            let hooked: Arc<dyn LoopCapabilityPort> = Arc::new(hooked);
            capabilities = if has_gate_factory {
                Arc::new(HookGateInvocationScopePort::new(hooked))
            } else {
                hooked
            };
        }
        let visible_surface_started_at = ironclaw_observability::live_latency_started_at();
        let visible_surface_result = capabilities
            .visible_capabilities(VisibleCapabilityRequest)
            .await
            .map_err(|error| RebornLoopDriverHostError::InvalidRequest {
                reason: error.safe_summary,
            });
        let visible_surface = match visible_surface_result {
            Ok(surface) => {
                trace_host_factory_latency_ok(
                    "visible_capabilities",
                    &run_context,
                    visible_surface_started_at,
                );
                surface
            }
            Err(error) => {
                trace_host_factory_latency_error(
                    "visible_capabilities",
                    &run_context,
                    visible_surface_started_at,
                    &error,
                );
                return Err(error);
            }
        };
        // The rendered guidance names BOTH the delivery tool and the lister; require both
        // capabilities to be visible before setting the flag, so we never prompt
        // the model to call a tool that is not actually in the surface. The pair is the
        // delivery verb plus its address book: a lister with no way to deliver is not a
        // delivery surface, and `builtin.notification_channels_set` is a settings tool
        // that configures notice fan-out — it delivers nothing and does not qualify.
        let delivery_tools_visible = {
            let ids: std::collections::HashSet<&str> = visible_surface
                .descriptors
                .iter()
                .map(|d| d.capability_id.as_str())
                .collect();
            ids.contains("builtin.outbound_deliver")
                && ids.contains("builtin.outbound_delivery_targets_list")
        };
        // Join the fetch started at loop entry and stamp the surface-derived
        // `delivery_tools_visible` flag. In the common case the fetch has already
        // resolved during the work above, so this adds no critical-path latency.
        let communication_started_at = ironclaw_observability::live_latency_started_at();
        let communication = match communication_fetch {
            Some(fetch) => fetch.resolve(delivery_tools_visible).await,
            None => None,
        };
        trace_host_factory_latency_ok(
            "communication_context",
            &run_context,
            communication_started_at,
        );
        // Use the per-user profile only if the loop-start fetch has already
        // finished. It is advisory context, so cold profile filesystem reads
        // should warm the cache in the background instead of spending any
        // prompt critical-path budget.
        let user_profile_started_at = ironclaw_observability::live_latency_started_at();
        tokio::task::yield_now().await;
        let user_profile = match user_profile_fetch.now_or_never() {
            Some(Ok(profile)) => profile,
            Some(Err(error)) => {
                tracing::debug!(
                    error = %error,
                    "user profile task failed; continuing without profile"
                );
                None
            }
            None => {
                tracing::debug!(
                    "user profile resolution was not ready at prompt handoff; continuing without profile"
                );
                None
            }
        };
        trace_host_factory_latency_ok("user_profile", &run_context, user_profile_started_at);
        let prompt_authority = LoopPromptBundleAuthority::shared();
        let prompt_ports_started_at = ironclaw_observability::live_latency_started_at();
        let surface_state_for_prompt = Arc::clone(&surface_state);
        let prompt_port = HostManagedLoopPromptPort::new(
            run_context.clone(),
            Arc::clone(&context),
            Arc::clone(&self.milestone_sink),
        )
        .with_prompt_bundle_authority(prompt_authority.clone())
        .with_default_message_limit(max_messages)
        .with_current_surface_lookup(move || surface_state_for_prompt.current())
        .with_instruction_materialization_store(Arc::clone(&instruction_materialization_store))
        .with_safety_context(self.safety_context.clone())
        // Stamped once per loop spawn; a resume creates a new host and restamps.
        .with_runtime_context(LoopRuntimeContext {
            loop_started_at_utc: chrono::Utc::now(),
            communication,
            product_context: run_context.product_context.clone(),
            user_profile,
        });
        let mut prompt: Arc<dyn LoopPromptPort> = Arc::new(prompt_port);
        if let Some(dispatcher) = per_build_dispatcher.as_ref() {
            // Pass a sink backed by the host's instruction materialization
            // store so hook-emitted `msg:hook.*` refs are resolvable by the
            // downstream model resolver. Without this the resolver fails
            // the request with `model message reference is unavailable`
            // (henrypark133 review Critical #1).
            let sink: Arc<dyn HookPromptMaterializationSink> =
                Arc::new(InstructionStoreBackedHookSink {
                    store: Arc::clone(&instruction_materialization_store),
                    run_context: run_context.clone(),
                });
            prompt = Arc::new(
                HookedLoopPromptPort::new(
                    Arc::clone(&prompt),
                    Arc::clone(dispatcher),
                    run_context.scope.tenant_id.clone(),
                )
                .with_materialization_sink(sink)
                .with_bundle_authority(prompt_authority.clone(), run_context.clone()),
            );
        }
        trace_host_factory_latency_ok("prompt_ports", &run_context, prompt_ports_started_at);
        if is_subagent_planned_run_profile(&run_context) {
            let Some(composer) = self.subagent_prompt_composer.clone() else {
                return Err(RebornLoopDriverHostError::InvalidRequest {
                    reason: "subagent prompt composer is required for subagent run profile"
                        .to_string(),
                });
            };
            prompt = Arc::new(SubagentLoopPromptPort::new(
                prompt,
                run_context.clone(),
                composer,
            ));
        }
        if run_context.output_contract.is_structured_output() {
            prompt = Arc::new(StructuredOutputLoopPromptPort::new(
                prompt,
                run_context.clone(),
            ));
        }
        let input: Arc<dyn LoopInputPort> = match self.input_queue.as_ref() {
            Some(queue) => Arc::new(HostQueueLoopInputPort::new(
                queue.clone(),
                run_context.clone(),
            )),
            None => Arc::new(NoExtraLoopInputPort::new(run_context.clone())),
        };
        // Reuse the scope-specific gateway resolved above for model metadata.
        // Production gateways return None and use the shared gateway unchanged.
        let model_gateway_ports_started_at = ironclaw_observability::live_latency_started_at();
        let model_gateway: Arc<dyn LoopModelGateway> = if let Some(gw) = scoped_model_gateway {
            Arc::new(ThreadResolvingLoopModelGateway::new(
                ThreadResolvingLoopModelGatewayParts {
                    thread_service: Arc::clone(&self.thread_service),
                    thread_scope: effective_scope.clone(),
                    host_gateway: gw,
                    max_messages,
                    prompt_context_budget,
                    skill_context_source: (!unbound_run)
                        .then(|| self.skill_context_source.clone())
                        .flatten(),
                    identity_context_source: (!unbound_run)
                        .then(|| self.identity_context_source.clone())
                        .flatten(),
                    instruction_materialization_store: Some(Arc::clone(
                        &instruction_materialization_store,
                    )),
                    capabilities: Some(Arc::clone(&capabilities)),
                    prompt_authority,
                    context_window_cache: Some(context_window_cache),
                    attachment_read_port: self.attachment_read_port.clone(),
                    tool_image_port: self.tool_image_port.clone(),
                    prompt_diagnostic_sink: self.prompt_diagnostic_sink.clone(),
                },
            ))
        } else {
            Arc::new(ThreadResolvingLoopModelGateway::new(
                ThreadResolvingLoopModelGatewayParts {
                    thread_service: Arc::clone(&self.thread_service),
                    thread_scope: effective_scope.clone(),
                    host_gateway: Arc::clone(&self.model_gateway),
                    max_messages,
                    prompt_context_budget,
                    skill_context_source: (!unbound_run)
                        .then(|| self.skill_context_source.clone())
                        .flatten(),
                    identity_context_source: (!unbound_run)
                        .then(|| self.identity_context_source.clone())
                        .flatten(),
                    instruction_materialization_store: Some(Arc::clone(
                        &instruction_materialization_store,
                    )),
                    capabilities: Some(Arc::clone(&capabilities)),
                    prompt_authority,
                    context_window_cache: Some(context_window_cache),
                    attachment_read_port: self.attachment_read_port.clone(),
                    tool_image_port: self.tool_image_port.clone(),
                    prompt_diagnostic_sink: self.prompt_diagnostic_sink.clone(),
                },
            ))
        };
        let structured_finalization: Option<Arc<dyn StructuredFinalizationPort>> =
            if run_context.output_contract.is_structured_output() {
                Some(Arc::new(StructuredFinalizationCoordinator::new(
                    Arc::clone(&self.thread_service),
                    effective_scope.clone(),
                    run_context.clone(),
                    self.build_guarded_system_inference(&run_context),
                    Arc::clone(&self.agent_turn_runtime),
                    request.claimed_run.lease_token,
                    StructuredFinalizationContextLimits {
                        max_messages,
                        token_budget: prompt_context_budget,
                    },
                )))
            } else {
                None
            };
        let mut model: Arc<dyn LoopModelPort> = Arc::new(HostManagedLoopModelPort::with_guards(
            run_context.clone(),
            model_gateway,
            Arc::clone(&self.milestone_sink),
            Arc::clone(&self.model_accountant),
            Arc::clone(&self.model_policy_guard),
        ));
        let mut checkpoint: Arc<dyn LoopCheckpointPort> =
            Arc::new(HostManagedLoopCheckpointPort::new(
                run_context.clone(),
                Arc::clone(&self.loop_checkpoint_store),
                Arc::clone(&self.milestone_sink),
            ));
        let mut transcript_adapter = ThreadBackedLoopTranscriptPort::with_milestone_sink(
            Arc::clone(&self.thread_service),
            effective_scope.clone(),
            run_context.clone(),
            Arc::clone(&self.milestone_sink),
        )
        // The lease this run was claimed under. A transcript append carries no
        // lease of its own, so without this a worker whose lease recovery
        // already reclaimed could still append beside the replacement's reply.
        .with_run_lease_fence(
            Arc::clone(&self.agent_turn_runtime),
            request.claimed_run.lease_token,
        );
        if let Some(port) = self.reply_attachment_intent_port.as_ref() {
            transcript_adapter =
                transcript_adapter.with_reply_attachment_intent_port(Arc::clone(port));
        }
        let mut transcript: Arc<dyn LoopTranscriptPort> = Arc::new(transcript_adapter);
        if let Some(dispatcher) = per_build_dispatcher.as_ref() {
            model = Arc::new(HookedLoopModelPort::new(
                Arc::clone(&model),
                Arc::clone(dispatcher),
                run_context.scope.tenant_id.clone(),
            ));
            transcript = Arc::new(HookedLoopTranscriptPort::new(
                Arc::clone(&transcript),
                Arc::clone(dispatcher),
                run_context.scope.tenant_id.clone(),
            ));
            checkpoint = Arc::new(HookedLoopCheckpointPort::new(
                Arc::clone(&checkpoint),
                Arc::clone(dispatcher),
                run_context.scope.tenant_id.clone(),
            ));
        }
        trace_host_factory_latency_ok(
            "model_checkpoint_transcript_ports",
            &run_context,
            model_gateway_ports_started_at,
        );
        let progress: Arc<dyn LoopProgressPort> = Arc::new(HostManagedLoopProgressPort::new(
            run_context.clone(),
            Arc::clone(&self.milestone_sink),
        ));
        let compaction = self.build_compaction_ports(&run_context);
        let cancellation_started_at = ironclaw_observability::live_latency_started_at();
        let cancellation_handle_result = cancellation_handle_fetch
            .await
            .map_err(|error| RebornLoopDriverHostError::InvalidRequest {
                reason: format!("cancellation handle task failed: {error}"),
            })?
            .map_err(|error| RebornLoopDriverHostError::InvalidRequest {
                reason: error.safe_summary,
            });
        let cancellation_handle = match cancellation_handle_result {
            Ok(handle) => {
                trace_host_factory_latency_ok(
                    "cancellation_handle",
                    &run_context,
                    cancellation_started_at,
                );
                handle
            }
            Err(error) => {
                trace_host_factory_latency_error(
                    "cancellation_handle",
                    &run_context,
                    cancellation_started_at,
                    &error,
                );
                return Err(error);
            }
        };
        let cancellation: Arc<dyn LoopCancellationPort> =
            Arc::new(RunStateLoopCancellationPort::new(cancellation_handle));

        Ok(RebornLoopDriverHost {
            run_context,
            context,
            prompt,
            input,
            model,
            structured_finalization,
            checkpoint,
            capabilities,
            surface_state,
            transcript,
            progress,
            compaction,
            cancellation,
        })
    }

    fn attach_model_route_snapshot(
        &self,
        run_context: LoopRunContext,
    ) -> Result<LoopRunContext, RebornLoopDriverHostError> {
        if let Some(snapshot) = &run_context.resolved_model_route {
            snapshot
                .validate()
                .map_err(|reason| RebornLoopDriverHostError::InvalidRequest { reason })?;
            let Some(resolver) = &self.model_route_resolver else {
                // No route resolver is wired (the default product runtime). An
                // *advisory* snapshot is a caller-requested model hint, not an
                // operator-approved route: pass it through unvalidated so the
                // non-routed gateway can honor the model id when its provider
                // supports per-request overrides and otherwise fall back to the
                // active model. A non-advisory (operator) route persisted on a
                // resolver-less host is a misconfiguration we cannot validate,
                // so fail closed. Routed hosts (resolver present) validate every
                // route below.
                if snapshot.is_advisory() {
                    return Ok(run_context);
                }
                return Err(RebornLoopDriverHostError::InvalidRequest {
                    reason: "model route resolver is required for this host".to_string(),
                });
            };
            let slot = slot_for_model_profile(&run_context)?;
            let route = ironclaw_loop_host::ModelRoute::new(
                snapshot.provider_id().to_string(),
                snapshot.model_id().to_string(),
            )
            .map_err(model_route_error_to_host_error)?;
            resolver
                .validate_model_route(slot, &route)
                .map_err(model_route_error_to_host_error)?;
            return Ok(run_context);
        }
        let Some(resolver) = &self.model_route_resolver else {
            if self.config.require_model_route_snapshot {
                return Err(RebornLoopDriverHostError::InvalidRequest {
                    reason: "model route resolver is required for this host".to_string(),
                });
            }
            return Ok(run_context);
        };
        let slot = slot_for_model_profile(&run_context)?;
        let snapshot = resolver
            .resolve_model_route(slot)
            .map_err(model_route_error_to_host_error)?;
        let route_snapshot = snapshot
            .to_loop_model_route_snapshot()
            .map_err(|reason| RebornLoopDriverHostError::InvalidRequest { reason })?;
        Ok(run_context.with_resolved_model_route(route_snapshot))
    }
}

impl<S, G> TurnRunWakeNotifier for RebornLoopDriverHostFactory<S, G>
where
    S: SessionThreadService + ?Sized + Send + Sync + 'static,
    G: HostManagedModelGateway + ?Sized + Send + Sync + 'static,
{
    fn notify_queued_run(&self, wake: TurnRunWake) -> Result<(), TurnRunWakeNotifyError> {
        self.cancellation_factory.notify_run_wake(&wake);
        Ok(())
    }
}

pub struct RebornLoopDriverHost {
    run_context: LoopRunContext,
    context: Arc<dyn LoopContextPort>,
    prompt: Arc<dyn LoopPromptPort>,
    input: Arc<dyn LoopInputPort>,
    model: Arc<dyn LoopModelPort>,
    structured_finalization: Option<Arc<dyn StructuredFinalizationPort>>,
    checkpoint: Arc<dyn LoopCheckpointPort>,
    capabilities: Arc<dyn LoopCapabilityPort>,
    surface_state: Arc<CapabilitySurfaceState>,
    transcript: Arc<dyn LoopTranscriptPort>,
    progress: Arc<dyn LoopProgressPort>,
    compaction: Arc<dyn LoopCompactionPort>,
    cancellation: Arc<dyn LoopCancellationPort>,
}

impl fmt::Debug for RebornLoopDriverHost {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RebornLoopDriverHost")
            .field("scope", &self.run_context.scope)
            .field("turn_id", &self.run_context.turn_id)
            .field("run_id", &self.run_context.run_id)
            .field("loop_driver_id", &self.run_context.loop_driver_id)
            .finish()
    }
}

fn terminal_structured_reply_ref(exit: &LoopExit) -> Option<&ironclaw_turns::LoopMessageRef> {
    match exit {
        LoopExit::Completed(completed)
            if completed.completion_kind == LoopCompletionKind::FinalReply =>
        {
            completed.reply_message_refs.last()
        }
        LoopExit::Completed(_)
        | LoopExit::Blocked(_)
        | LoopExit::Cancelled(_)
        | LoopExit::Failed(_) => None,
    }
}

async fn finalize_selected_terminal_output(
    exit: &LoopExit,
    finalization: Option<&dyn StructuredFinalizationPort>,
) -> Result<(), AgentLoopHostError> {
    let Some(finalization) = finalization else {
        return Ok(());
    };
    let Some(message_ref) = terminal_structured_reply_ref(exit) else {
        return Ok(());
    };
    finalization.finalize_terminal_reply(message_ref).await
}

#[cfg(test)]
mod terminal_output_selection_tests {
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    };

    use super::{
        LoopExit, StructuredFinalizationPort, finalize_selected_terminal_output,
        terminal_structured_reply_ref,
    };
    use async_trait::async_trait;
    use ironclaw_host_api::turn::{LoopExitId, LoopGateRef, LoopMessageRef, TurnCheckpointId};
    use ironclaw_loop_contracts::{
        AgentLoopHostError, LoopBlocked, LoopBlockedKind, LoopCancelled, LoopCancelledReasonKind,
        LoopCheckpointStateRef, LoopCompleted, LoopCompletionKind, LoopExit as ContractLoopExit,
        LoopFailed, LoopFailureKind, LoopModelUsage,
    };

    fn exit_id(value: &str) -> LoopExitId {
        LoopExitId::new(value).expect("test exit id is valid")
    }

    fn message_ref(value: &str) -> LoopMessageRef {
        LoopMessageRef::new(value).expect("test message ref is valid")
    }

    struct CountingFinalization {
        calls: AtomicUsize,
        refs: Mutex<Vec<String>>,
    }

    #[async_trait]
    impl StructuredFinalizationPort for CountingFinalization {
        async fn finalize_terminal_reply(
            &self,
            message_ref: &LoopMessageRef,
        ) -> Result<(), AgentLoopHostError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.refs
                .lock()
                .expect("test lock")
                .push(message_ref.as_str().to_string());
            Ok(())
        }

        fn supplemental_model_usage(&self) -> Option<LoopModelUsage> {
            None
        }
    }

    fn completed(
        completion_kind: LoopCompletionKind,
        reply_message_refs: Vec<LoopMessageRef>,
    ) -> LoopExit {
        ContractLoopExit::Completed(LoopCompleted {
            completion_kind,
            reply_message_refs,
            result_refs: Vec::new(),
            final_checkpoint_id: None,
            model_usage: None,
            exit_id: exit_id("exit:terminal-selection"),
        })
    }

    #[test]
    fn final_reply_selects_the_exit_claimed_terminal_ref() {
        let first = message_ref("msg:00000000-0000-0000-0000-000000000001");
        let terminal = message_ref("msg:00000000-0000-0000-0000-000000000002");
        let exit = completed(
            LoopCompletionKind::FinalReply,
            vec![first, terminal.clone()],
        );

        assert_eq!(terminal_structured_reply_ref(&exit), Some(&terminal));
    }

    #[test]
    fn non_final_completion_and_all_non_completed_exits_select_nothing() {
        let reply = message_ref("msg:00000000-0000-0000-0000-000000000003");
        assert!(
            terminal_structured_reply_ref(&completed(
                LoopCompletionKind::ResultOnly,
                vec![reply.clone()]
            ))
            .is_none()
        );
        assert!(
            terminal_structured_reply_ref(&completed(LoopCompletionKind::NoReply, Vec::new()))
                .is_none()
        );

        let failed = ContractLoopExit::Failed(LoopFailed {
            reason_kind: LoopFailureKind::DriverBug,
            checkpoint_id: None,
            model_usage: None,
            exit_id: exit_id("exit:terminal-failed"),
            explanation_message_refs: vec![reply.clone()],
            safe_summary: None,
        });
        let blocked = ContractLoopExit::Blocked(LoopBlocked {
            kind: LoopBlockedKind::Approval,
            gate_ref: LoopGateRef::new("gate:terminal-selection").expect("gate ref"),
            blocked_activity_id: None,
            credential_requirements: Vec::new(),
            checkpoint_id: TurnCheckpointId::new(),
            state_ref: LoopCheckpointStateRef::new("checkpoint:terminal-selection")
                .expect("state ref"),
            exit_id: exit_id("exit:terminal-blocked"),
        });
        let cancelled = ContractLoopExit::Cancelled(LoopCancelled {
            reason_kind: LoopCancelledReasonKind::HostCancellation,
            checkpoint_id: None,
            interrupted_message_refs: vec![reply],
            exit_id: exit_id("exit:terminal-cancelled"),
        });
        assert!(terminal_structured_reply_ref(&failed).is_none());
        assert!(terminal_structured_reply_ref(&blocked).is_none());
        assert!(terminal_structured_reply_ref(&cancelled).is_none());
    }

    #[tokio::test]
    async fn terminal_finalizer_runs_once_for_final_reply_and_zero_for_other_exits() {
        let finalizer = Arc::new(CountingFinalization {
            calls: AtomicUsize::new(0),
            refs: Mutex::new(Vec::new()),
        });
        let terminal = message_ref("msg:00000000-0000-0000-0000-000000000004");
        let final_reply = completed(LoopCompletionKind::FinalReply, vec![terminal.clone()]);
        finalize_selected_terminal_output(&final_reply, Some(finalizer.as_ref()))
            .await
            .expect("final reply finalization");
        assert_eq!(finalizer.calls.load(Ordering::SeqCst), 1);
        {
            let refs = finalizer.refs.lock().expect("test lock");
            assert_eq!(refs.as_slice(), [terminal.as_str()]);
        }

        for exit in [
            completed(LoopCompletionKind::ResultOnly, vec![terminal.clone()]),
            completed(LoopCompletionKind::NoReply, Vec::new()),
            ContractLoopExit::Failed(LoopFailed {
                reason_kind: LoopFailureKind::DriverBug,
                checkpoint_id: None,
                model_usage: None,
                exit_id: exit_id("exit:terminal-failed-zero"),
                explanation_message_refs: vec![terminal.clone()],
                safe_summary: None,
            }),
            ContractLoopExit::Cancelled(LoopCancelled {
                reason_kind: LoopCancelledReasonKind::HostCancellation,
                checkpoint_id: None,
                interrupted_message_refs: vec![terminal.clone()],
                exit_id: exit_id("exit:terminal-cancelled-zero"),
            }),
        ] {
            finalize_selected_terminal_output(&exit, Some(finalizer.as_ref()))
                .await
                .expect("non-final exit must not invoke finalizer");
        }
        assert_eq!(finalizer.calls.load(Ordering::SeqCst), 1);
    }
}

impl LoopRunInfoPort for RebornLoopDriverHost {
    fn run_context(&self) -> &LoopRunContext {
        &self.run_context
    }

    fn finalize_terminal_output<'a>(
        &'a self,
        exit: &'a LoopExit,
    ) -> Pin<Box<dyn Future<Output = Result<(), AgentLoopHostError>> + Send + 'a>> {
        Box::pin(async move {
            finalize_selected_terminal_output(exit, self.structured_finalization.as_deref()).await
        })
    }

    fn supplemental_model_usage(&self) -> Option<LoopModelUsage> {
        self.structured_finalization
            .as_ref()
            .and_then(|finalization| finalization.supplemental_model_usage())
    }
}

#[async_trait]
impl LoopCancellationPort for RebornLoopDriverHost {
    fn observe_cancellation(&self) -> Option<LoopCancellationSignal> {
        self.cancellation.observe_cancellation()
    }

    async fn cancellation_requested(&self) -> LoopCancellationSignal {
        self.cancellation.cancellation_requested().await
    }
}

#[async_trait]
impl LoopContextPort for RebornLoopDriverHost {
    async fn load_loop_context(
        &self,
        request: LoopContextRequest,
    ) -> Result<LoopContextBundle, AgentLoopHostError> {
        self.context.load_loop_context(request).await
    }
}

#[async_trait]
impl LoopPromptPort for RebornLoopDriverHost {
    async fn build_prompt_bundle(
        &self,
        request: LoopPromptBundleRequest,
    ) -> Result<LoopPromptBundle, AgentLoopHostError> {
        self.prompt.build_prompt_bundle(request).await
    }
}

#[async_trait]
impl LoopInputPort for RebornLoopDriverHost {
    async fn poll_inputs(
        &self,
        after: LoopInputCursor,
        limit: usize,
    ) -> Result<LoopInputBatch, AgentLoopHostError> {
        self.input.poll_inputs(after, limit).await
    }

    async fn ack_inputs(&self, tokens: Vec<LoopInputAckToken>) -> Result<(), AgentLoopHostError> {
        self.input.ack_inputs(tokens).await
    }

    async fn confirm_inputs_read(
        &self,
        tokens: Vec<LoopInputAckToken>,
    ) -> Result<(), AgentLoopHostError> {
        self.input.confirm_inputs_read(tokens).await
    }

    async fn steering_available(&self, after: LoopInputCursor) {
        self.input.steering_available(after).await;
    }
}

#[async_trait]
impl LoopModelPort for RebornLoopDriverHost {
    async fn stream_model(
        &self,
        request: LoopModelRequest,
    ) -> Result<LoopModelResponse, AgentLoopHostError> {
        self.model.stream_model(request).await
    }

    async fn stream_model_observing_capability_calls(
        &self,
        request: LoopModelRequest,
        observer: Arc<dyn LoopStreamedCapabilityCallObserver>,
    ) -> Result<LoopModelResponse, AgentLoopHostError> {
        self.model
            .stream_model_observing_capability_calls(request, observer)
            .await
    }
}

#[async_trait]
impl LoopCapabilityPort for RebornLoopDriverHost {
    fn requires_ordered_batch_invocation(&self, invocations: &[LoopRequest]) -> bool {
        self.capabilities
            .requires_ordered_batch_invocation(invocations)
    }

    fn tool_definitions(&self) -> Result<Vec<ProviderToolDefinition>, AgentLoopHostError> {
        self.capabilities.tool_definitions()
    }

    fn validate_provider_tool_call(
        &self,
        tool_call: &ProviderToolCall,
    ) -> Result<(), AgentLoopHostError> {
        self.capabilities.validate_provider_tool_call(tool_call)
    }

    async fn register_provider_tool_call(
        &self,
        request: RegisterProviderToolCallRequest,
    ) -> Result<ironclaw_loop_contracts::CapabilityCallCandidate, AgentLoopHostError> {
        // Chain-boxing: each port delegation is boxed so the stacked
        // decorator chain never compiles into a single oversized poll
        // frame (see reborn_integration_model_recovery stack-overflow).
        Box::pin(self.capabilities.register_provider_tool_call(request)).await
    }

    async fn visible_capabilities(
        &self,
        request: VisibleCapabilityRequest,
    ) -> Result<VisibleCapabilitySurface, AgentLoopHostError> {
        // Chain-boxing: each port delegation is boxed so the stacked
        // decorator chain never compiles into a single oversized poll
        // frame (see reborn_integration_model_recovery stack-overflow).
        Box::pin(self.capabilities.visible_capabilities(request)).await
    }

    fn current_visible_capabilities(
        &self,
    ) -> Result<Option<VisibleCapabilitySurface>, AgentLoopHostError> {
        self.surface_state.current()
    }

    async fn invoke_capability(
        &self,
        request: LoopRequest,
    ) -> Result<Resolution, AgentLoopHostError> {
        // Chain-boxing: each port delegation is boxed so the stacked
        // decorator chain never compiles into a single oversized poll
        // frame (see reborn_integration_model_recovery stack-overflow).
        Box::pin(self.capabilities.invoke_capability(request)).await
    }

    async fn invoke_capability_batch(
        &self,
        request: LoopRequestBatch,
    ) -> Result<ResolutionBatch, AgentLoopHostError> {
        // Chain-boxing: each port delegation is boxed so the stacked
        // decorator chain never compiles into a single oversized poll
        // frame (see reborn_integration_model_recovery stack-overflow).
        Box::pin(self.capabilities.invoke_capability_batch(request)).await
    }
}

#[async_trait]
impl LoopTranscriptPort for RebornLoopDriverHost {
    async fn finalize_assistant_message(
        &self,
        request: FinalizeAssistantMessage,
    ) -> Result<ironclaw_turns::LoopMessageRef, AgentLoopHostError> {
        self.transcript.finalize_assistant_message(request).await
    }

    async fn append_capability_result_ref(
        &self,
        request: AppendCapabilityResultRef,
    ) -> Result<ironclaw_turns::LoopMessageRef, AgentLoopHostError> {
        self.transcript.append_capability_result_ref(request).await
    }
}

#[async_trait]
impl LoopCheckpointPort for RebornLoopDriverHost {
    async fn checkpoint(
        &self,
        request: LoopCheckpointRequest,
    ) -> Result<TurnCheckpointId, AgentLoopHostError> {
        self.checkpoint.checkpoint(request).await
    }

    async fn stage_checkpoint_payload(
        &self,
        request: StageCheckpointPayloadRequest,
    ) -> Result<LoopCheckpointStateRef, AgentLoopHostError> {
        self.checkpoint.stage_checkpoint_payload(request).await
    }

    async fn load_checkpoint_payload(
        &self,
        request: LoadCheckpointPayloadRequest,
    ) -> Result<LoadedCheckpointPayload, AgentLoopHostError> {
        self.checkpoint.load_checkpoint_payload(request).await
    }
}

#[async_trait]
impl LoopProgressPort for RebornLoopDriverHost {
    async fn emit_loop_progress(&self, event: LoopProgressEvent) -> Result<(), AgentLoopHostError> {
        self.progress.emit_loop_progress(event).await
    }
}

#[async_trait]
impl LoopCompactionPort for RebornLoopDriverHost {
    async fn compact_loop_context(
        &self,
        request: LoopCompactionRequest,
    ) -> Result<LoopCompactionOutcome, LoopCompactionError> {
        self.compaction.compact_loop_context(request).await
    }
}

fn validate_claimed_run_context(
    claimed_run: &ClaimedTurnRun,
    run_context: &LoopRunContext,
) -> Result<(), RebornLoopDriverHostError> {
    if claimed_run.state.status != TurnStatus::Running {
        return Err(RebornLoopDriverHostError::InvalidRequest {
            reason: "claimed run must be running".to_string(),
        });
    }
    if claimed_run.state.scope != run_context.scope
        || claimed_run.state.turn_id != run_context.turn_id
        || claimed_run.state.run_id != run_context.run_id
    {
        return Err(RebornLoopDriverHostError::ScopeMismatch {
            reason: "claimed run state does not match loop run context".to_string(),
        });
    }
    if claimed_run.resolved_run_profile != run_context.resolved_run_profile {
        return Err(RebornLoopDriverHostError::ScopeMismatch {
            reason: "claimed run profile does not match loop run context".to_string(),
        });
    }
    match (
        &claimed_run.state.resolved_model_route,
        &run_context.resolved_model_route,
    ) {
        (Some(expected), Some(actual)) if expected != actual => {
            return Err(RebornLoopDriverHostError::ScopeMismatch {
                reason: "loop run context model route does not match claimed run".to_string(),
            });
        }
        (Some(_), None) => {
            return Err(RebornLoopDriverHostError::ScopeMismatch {
                reason: "loop run context is missing claimed run model route".to_string(),
            });
        }
        (None, Some(_)) => {
            return Err(RebornLoopDriverHostError::ScopeMismatch {
                reason: "loop run context model route was not persisted on claimed run".to_string(),
            });
        }
        _ => {}
    }
    let expected_profile_id = persisted_profile_id(&run_context.resolved_run_profile.profile_id);
    if claimed_run.state.resolved_run_profile_id != expected_profile_id
        || claimed_run.state.resolved_run_profile_version
            != run_context.resolved_run_profile.profile_version
    {
        return Err(RebornLoopDriverHostError::ScopeMismatch {
            reason: "claimed run persisted profile identity does not match loop run context"
                .to_string(),
        });
    }
    if run_context.loop_driver_id != run_context.resolved_run_profile.loop_driver.id
        || run_context.loop_driver_version != run_context.resolved_run_profile.loop_driver.version
    {
        return Err(RebornLoopDriverHostError::ScopeMismatch {
            reason: "loop driver identity does not match resolved profile".to_string(),
        });
    }
    if run_context.thread_id != run_context.scope.thread_id {
        return Err(RebornLoopDriverHostError::ScopeMismatch {
            reason: "loop run context thread does not match scope thread".to_string(),
        });
    }
    if run_context.checkpoint_schema_id != run_context.resolved_run_profile.checkpoint_schema_id
        || run_context.checkpoint_schema_version
            != run_context.resolved_run_profile.checkpoint_schema_version
    {
        return Err(RebornLoopDriverHostError::ScopeMismatch {
            reason: "loop run context checkpoint identity does not match resolved profile"
                .to_string(),
        });
    }
    Ok(())
}

#[async_trait]
impl<S, G> crate::turn_runner::HostFactory for RebornLoopDriverHostFactory<S, G>
where
    S: SessionThreadService + ?Sized + Send + Sync + 'static,
    G: HostManagedModelGateway + ?Sized + Send + Sync + 'static,
{
    async fn create_host(
        &self,
        claimed: &ClaimedTurnRun,
    ) -> Result<
        Box<dyn ironclaw_loop_contracts::AgentLoopDriverHost + Send + Sync>,
        crate::turn_runner::HostFactoryError,
    > {
        let mut loop_run_context = LoopRunContext::new(
            claimed.state.scope.clone(),
            claimed.state.turn_id,
            claimed.state.run_id,
            claimed.resolved_run_profile.clone(),
        )
        .with_output_contract(claimed.state.output_contract.clone())
        .with_accepted_message_ref(claimed.state.accepted_message_ref.clone());
        if let Some(actor) = claimed.state.actor.clone() {
            loop_run_context = loop_run_context.with_actor(actor);
        }
        if let Some(snapshot) = claimed.state.resolved_model_route.clone() {
            loop_run_context = loop_run_context.with_resolved_model_route(snapshot);
        }
        if let Some(product_context) = claimed.state.product_context.clone() {
            loop_run_context = loop_run_context.with_product_context(product_context);
        }
        let request = RebornLoopDriverHostRequest {
            claimed_run: claimed.clone(),
            loop_run_context,
        };
        let capability_requirement = self.capability_requirement(claimed)?;
        let host_result = if capability_requirement.requires_profiled_capabilities() {
            let Some(profiled) = self.profiled_capabilities.as_ref() else {
                return Err(crate::turn_runner::HostFactoryError::new(
                    "profiled capability port factory is required for capability-required driver host",
                ));
            };
            let capabilities = profiled
                .capability_factory
                .create_capability_port(&request.loop_run_context)
                .await
                .map_err(|error| crate::turn_runner::HostFactoryError::new(error.safe_summary))?;
            self.build_text_only_host_with_capabilities(request, capabilities)
                .await
        } else {
            self.build_text_only_host(request).await
        };
        host_result
            .map(|host| {
                Box::new(host)
                    as Box<dyn ironclaw_loop_contracts::AgentLoopDriverHost + Send + Sync>
            })
            .map_err(|error| crate::turn_runner::HostFactoryError::new(error.to_string()))
    }
}

impl<S, G> RebornLoopDriverHostFactory<S, G>
where
    S: SessionThreadService + ?Sized + Send + Sync + 'static,
    G: HostManagedModelGateway + ?Sized + Send + Sync + 'static,
{
    fn capability_requirement(
        &self,
        claimed: &ClaimedTurnRun,
    ) -> Result<DriverCapabilityRequirement, crate::turn_runner::HostFactoryError> {
        let key = LoopDriverRegistryKey::from_descriptor(&claimed.resolved_run_profile.loop_driver)
            .map_err(|reason| {
                crate::turn_runner::HostFactoryError::new(format!(
                    "invalid loop driver descriptor: {reason}"
                ))
            })?;
        let Some(requirements) = self.driver_requirements.get(&key) else {
            // Older text-only factory paths predate driver requirement snapshots.
            // Keep only those known descriptors on the no-capability host path.
            if is_text_only_driver_key(&key) {
                return Ok(DriverCapabilityRequirement::ExplicitlyTextOnly);
            }
            return Err(crate::turn_runner::HostFactoryError::new(
                "loop driver requirements metadata is unavailable; cannot determine capability requirements",
            ));
        };
        Ok(DriverCapabilityRequirement::from_requirements(requirements))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DriverCapabilityRequirement {
    ExplicitlyTextOnly,
    ProfiledCapabilitiesRequired,
    ProfiledCapabilitiesNotRequired,
}

impl DriverCapabilityRequirement {
    fn from_requirements(requirements: &DriverRequirements) -> Self {
        if matches!(requirements.capabilities, RequirementLevel::Required) {
            Self::ProfiledCapabilitiesRequired
        } else {
            Self::ProfiledCapabilitiesNotRequired
        }
    }

    fn requires_profiled_capabilities(self) -> bool {
        matches!(self, Self::ProfiledCapabilitiesRequired)
    }
}

fn is_text_only_driver_key(key: &LoopDriverRegistryKey) -> bool {
    is_reborn_text_only_driver_key(key) || is_legacy_text_only_driver_key(key)
}

fn is_reborn_text_only_driver_key(key: &LoopDriverRegistryKey) -> bool {
    key.id.as_str() == TEXT_ONLY_DRIVER_ID
        && key.version.as_u64() == TEXT_ONLY_DRIVER_VERSION
        && key.checkpoint_schema_id.is_none()
        && key.checkpoint_schema_version.is_none()
}

fn is_legacy_text_only_driver_key(key: &LoopDriverRegistryKey) -> bool {
    key.id.as_str() == LEGACY_TEXT_ONLY_DRIVER_ID
        && key.version.as_u64() == LEGACY_TEXT_ONLY_DRIVER_VERSION
        && key
            .checkpoint_schema_id
            .as_ref()
            .is_some_and(|schema_id| schema_id.as_str() == LEGACY_TEXT_ONLY_CHECKPOINT_SCHEMA_ID)
        && key
            .checkpoint_schema_version
            .is_some_and(|version| version.as_u64() == LEGACY_TEXT_ONLY_CHECKPOINT_SCHEMA_VERSION)
}

fn model_route_error_to_host_error(error: ModelRouteError) -> RebornLoopDriverHostError {
    tracing::warn!(
        component = "model_route",
        operation = "resolve_route",
        error = %error,
        error_debug = ?error,
        "model route error mapped to safe host error"
    );
    RebornLoopDriverHostError::InvalidRequest {
        reason: format!("model route resolution failed: {}", error.kind().as_str()),
    }
}

fn capability_resolve_error_to_host_error(
    error: CapabilityResolveError,
) -> RebornLoopDriverHostError {
    tracing::warn!(
        component = "capability_surface_profile",
        operation = "resolve_profile",
        error = %error,
        error_debug = ?error,
        "capability surface resolution error mapped to safe host error"
    );
    let reason = match error {
        CapabilityResolveError::Unavailable { .. } => "capability surface profile is unavailable",
        CapabilityResolveError::Internal { .. } => {
            "capability surface profile could not be resolved"
        }
        _ => "capability surface profile resolution failed",
    };
    RebornLoopDriverHostError::InvalidRequest {
        reason: reason.to_string(),
    }
}

pub(crate) fn capability_resolve_error_to_agent_host_error(
    error: CapabilityResolveError,
) -> AgentLoopHostError {
    let host_error = capability_resolve_error_to_host_error(error);
    AgentLoopHostError::new(AgentLoopHostErrorKind::Unavailable, host_error.to_string())
}

pub(crate) fn apply_capability_surface_policy(
    capabilities: Arc<dyn LoopCapabilityPort>,
    policy: Arc<CapabilitySurfacePolicy>,
) -> Arc<dyn LoopCapabilityPort> {
    Arc::new(CapabilitySurfacePolicyFilter::new(capabilities, policy))
}

fn slot_for_model_profile(
    run_context: &LoopRunContext,
) -> Result<ModelSlot, RebornLoopDriverHostError> {
    ModelSlot::from_model_profile_id(&run_context.resolved_run_profile.model_profile_id).ok_or_else(
        || RebornLoopDriverHostError::InvalidRequest {
            reason: "model profile is not supported by the model route resolver".to_string(),
        },
    )
}

fn persisted_profile_id(profile_id: &RunProfileId) -> RunProfileId {
    if profile_id.is_interactive_default() {
        RunProfileId::default_profile()
    } else {
        profile_id.clone()
    }
}

fn validate_thread_scope(
    thread_scope: &ThreadScope,
    run_context: &LoopRunContext,
) -> Result<(), RebornLoopDriverHostError> {
    // Reborn text-only hosts currently wrap `ironclaw_threads::ThreadScope`,
    // whose production transcript boundary is agent-scoped. Agentless turn
    // scopes are rejected here until that lower thread boundary grows an
    // explicit agentless thread scope.
    if run_context.scope.agent_id.as_ref() != Some(&thread_scope.agent_id) {
        return Err(RebornLoopDriverHostError::ScopeMismatch {
            reason: "text-only loop host requires a matching agent-scoped thread".to_string(),
        });
    }
    if thread_scope.tenant_id != run_context.scope.tenant_id
        || thread_scope.project_id != run_context.scope.project_id
    {
        return Err(RebornLoopDriverHostError::ScopeMismatch {
            reason: "thread scope does not match loop run scope".to_string(),
        });
    }
    // The thread store keys threads by `owner_user_id` (via the MountView in
    // `ThreadScope::to_resource_scope`), but that axis is not part of the
    // on-disk thread path, so a wrong owner silently reads an empty subtree.
    // Explicit-owner turns (host/trigger creators, subagent parent→child
    // propagation) must match the resolved thread owner; actor-fallback turns
    // (multi-user WebChat) require owner==actor. Since the ephemeral-per-ping
    // remodel owner IS the actor, so the actor-fallback check passes trivially
    // and stays as a real scope-mismatch safety guard.
    if run_context.scope.has_explicit_thread_owner() {
        if run_context.scope.explicit_owner_user_id() != thread_scope.owner_user_id.as_ref() {
            return Err(RebornLoopDriverHostError::ScopeMismatch {
                reason: "thread scope owner does not match the explicit loop run subject"
                    .to_string(),
            });
        }
    } else if let (Some(thread_owner), Some(actor)) =
        (thread_scope.owner_user_id.as_ref(), run_context.actor())
        && thread_owner != &actor.user_id
    {
        return Err(RebornLoopDriverHostError::ScopeMismatch {
            reason: "thread scope owner does not match the loop run actor".to_string(),
        });
    }
    Ok(())
}

#[cfg(test)]
mod hook_resolver_adapter_tests {
    //! Unit coverage for [`HookCapabilityInputResolverAdapter`]. These tests
    //! drive the adapter directly (not through the factory) so they can
    //! exercise every error branch without standing up a full Reborn host.

    use super::*;
    use ironclaw_host_api::ids::{AgentId, CapabilityId, ProjectId, TenantId, ThreadId};
    use ironclaw_loop_contracts::{
        AgentLoopHostError, AgentLoopHostErrorKind, CapabilityInputRef, CapabilitySurfaceVersion,
        LoopRequest,
    };
    use ironclaw_loop_contracts::{
        InMemoryRunProfileResolver, RunProfileResolutionRequest, RunProfileResolver,
    };
    use ironclaw_turns::{TurnId, TurnRunId, TurnScope};
    use std::sync::Mutex;

    fn tenant() -> TenantId {
        TenantId::new("hook-resolver-tests").expect("tenant id literal valid")
    }

    async fn run_context() -> LoopRunContext {
        let tenant_id = tenant();
        let agent_id = AgentId::new("agent-hook-resolver").expect("agent id literal valid");
        let project_id = ProjectId::new("project-hook-resolver").expect("project id literal valid");
        let thread_id = ThreadId::new("thread-hook-resolver").expect("thread id literal valid");
        let scope = TurnScope::new(tenant_id, Some(agent_id), Some(project_id), thread_id);
        let resolved = InMemoryRunProfileResolver::default()
            .resolve_run_profile(RunProfileResolutionRequest::interactive_default())
            .await
            .expect("interactive default run profile resolves");
        LoopRunContext::new(scope, TurnId::new(), TurnRunId::new(), resolved)
    }

    fn invocation(input_ref: &str) -> LoopRequest {
        LoopRequest {
            activity_id: ironclaw_turns::CapabilityActivityId::new(),
            surface_version: CapabilitySurfaceVersion::new("v1")
                .expect("surface version literal valid"),
            capability_id: CapabilityId::new("cap.test").expect("capability id literal valid"),
            input_ref: CapabilityInputRef::new(input_ref).expect("input ref literal valid"),
            approval_resume: None,
            auth_resume: None,
        }
    }

    /// Test double for [`LoopCapabilityInputResolver`] that returns a queued
    /// `Result` per call; lets us cover both Ok and Err branches.
    struct StubInputResolver {
        responses: Mutex<Vec<Result<serde_json::Value, AgentLoopHostError>>>,
    }

    impl StubInputResolver {
        fn new(responses: Vec<Result<serde_json::Value, AgentLoopHostError>>) -> Self {
            Self {
                responses: Mutex::new(responses),
            }
        }
    }

    #[async_trait]
    impl LoopCapabilityInputResolver for StubInputResolver {
        async fn resolve_capability_input(
            &self,
            _run_context: &LoopRunContext,
            _input_ref: &CapabilityInputRef,
        ) -> Result<serde_json::Value, AgentLoopHostError> {
            self.responses
                .lock()
                .expect("stub responses mutex not poisoned")
                .remove(0)
        }
    }

    #[tokio::test]
    async fn adapter_extracts_json_body_when_inner_resolves() {
        let inner = Arc::new(StubInputResolver::new(vec![Ok(serde_json::json!({
            "amount": "50"
        }))]));
        let adapter = HookCapabilityInputResolverAdapter::new(inner, run_context().await);

        let resolved = adapter.resolve(&invocation("input:cap.test")).await;
        let value = resolved.expect("adapter returns Some when inner resolves");
        assert_eq!(value, serde_json::json!({"amount": "50"}));
    }

    #[tokio::test]
    async fn adapter_returns_none_when_inner_errors() {
        let inner = Arc::new(StubInputResolver::new(vec![Err(AgentLoopHostError::new(
            AgentLoopHostErrorKind::InvalidInvocation,
            "input ref is unknown",
        ))]));
        let adapter = HookCapabilityInputResolverAdapter::new(inner, run_context().await);

        let resolved = adapter.resolve(&invocation("input:missing")).await;
        assert!(
            resolved.is_none(),
            "adapter must fail closed when inner resolver returns an error"
        );
    }

    #[tokio::test]
    async fn adapter_passes_through_non_object_json_unchanged() {
        // The trait already returns `serde_json::Value`, so "non-JSON-shaped"
        // input cannot reach the adapter — anything the inner returns is
        // already typed JSON. The fail-closed case for non-JSON bodies lives
        // in the inner resolver's implementation (it surfaces an
        // `AgentLoopHostError` on decode failure, covered by the
        // `returns_none_when_inner_errors` test above). This test pins down
        // the adapter's contract for non-object inputs: it must forward them
        // verbatim so predicate evaluators see the raw shape and decide for
        // themselves whether to fail closed.
        let inner = Arc::new(StubInputResolver::new(vec![Ok(serde_json::Value::String(
            "not-an-object".to_string(),
        ))]));
        let adapter = HookCapabilityInputResolverAdapter::new(inner, run_context().await);

        let resolved = adapter.resolve(&invocation("input:non-object")).await;
        assert_eq!(
            resolved,
            Some(serde_json::Value::String("not-an-object".to_string())),
            "adapter forwards non-object JSON verbatim"
        );
    }

    #[tokio::test]
    async fn adapter_returns_none_when_body_exceeds_byte_budget() {
        // Build a value whose serialized form deliberately exceeds the
        // adapter's configured budget. The hooks crate's
        // `SanitizedArguments::from_json` caps individual string lengths and
        // nesting depth, but does not bound total payload bytes — this guard
        // is the adapter's defense in depth.
        let oversized_string = "x".repeat(2048);
        let inner = Arc::new(StubInputResolver::new(vec![Ok(serde_json::json!({
            "blob": oversized_string,
        }))]));
        let adapter = HookCapabilityInputResolverAdapter::new(inner, run_context().await)
            .with_max_input_bytes(512);

        let resolved = adapter.resolve(&invocation("input:oversized")).await;
        assert!(
            resolved.is_none(),
            "adapter must refuse payloads above the configured byte budget"
        );
    }
}

#[cfg(test)]
mod thread_scope_tests {
    //! Thread-scope validation for `validate_thread_scope`.
    //!
    //! Split out of `loop_driver_host/tests.rs` when the port adapters that
    //! file also covered moved to `ironclaw_loop_host` (WS3 runner sheds).
    //! The three tests are unchanged; only the module they live in moved.
    //! Inline rather than a sibling file, matching the four test modules
    //! this file already carries — and because `check_no_panics.py` only
    //! recognises a flat `#[path = "x.rs"]`, so a `#[cfg(test)]` module in
    //! its own directory-prefixed file reads as production to that scanner.

    use ironclaw_host_api::ids::{AgentId, ProjectId, TenantId, ThreadId, UserId};
    use ironclaw_loop_contracts::{
        InMemoryRunProfileResolver, LoopRunContext, RunProfileResolutionRequest, RunProfileResolver,
    };
    use ironclaw_threads::ThreadScope;
    use ironclaw_turns::{TurnActor, TurnId, TurnRunId, TurnScope};

    async fn test_run_context() -> LoopRunContext {
        let tenant_id = TenantId::new("tenant-surf-prompt-test").unwrap();
        let agent_id = AgentId::new("agent-surf-prompt-test").unwrap();
        let project_id = ProjectId::new("project-surf-prompt-test").unwrap();
        let thread_id = ThreadId::new("thread-surf-prompt-test").unwrap();
        let turn_scope = TurnScope::new(tenant_id, Some(agent_id), Some(project_id), thread_id);
        let resolved = InMemoryRunProfileResolver::default()
            .resolve_run_profile(RunProfileResolutionRequest::interactive_default())
            .await
            .unwrap();
        LoopRunContext::new(turn_scope, TurnId::new(), TurnRunId::new(), resolved)
    }

    fn thread_scope_for(context: &LoopRunContext, owner: Option<UserId>) -> ThreadScope {
        ThreadScope {
            tenant_id: context.scope.tenant_id.clone(),
            agent_id: context
                .scope
                .agent_id
                .clone()
                .expect("test run context is agent-scoped"),
            project_id: context.scope.project_id.clone(),
            owner_user_id: owner,
            mission_id: None,
        }
    }

    #[tokio::test]
    async fn validate_thread_scope_rejects_owner_mismatch() {
        // Defense in depth for the thread-owner MountView divergence: the thread
        // store keys threads by owner, so a host thread scope whose owner differs
        // from the run's authenticated actor silently reads the wrong
        // `owners/<user>` subtree and fails with `UnknownThread`. Fail loud here
        // instead.
        let context = test_run_context()
            .await
            .with_actor(TurnActor::new(UserId::new("local-user").unwrap()));
        let thread_scope = thread_scope_for(&context, Some(UserId::new("reborn-cli").unwrap()));

        let error = super::validate_thread_scope(&thread_scope, &context)
            .expect_err("owner mismatch must be rejected");
        assert!(matches!(
            error,
            super::RebornLoopDriverHostError::ScopeMismatch { .. }
        ));
    }

    #[tokio::test]
    async fn validate_thread_scope_accepts_matching_owner() {
        let context = test_run_context()
            .await
            .with_actor(TurnActor::new(UserId::new("local-user").unwrap()));
        let thread_scope = thread_scope_for(&context, Some(UserId::new("local-user").unwrap()));

        super::validate_thread_scope(&thread_scope, &context)
            .expect("matching owner must validate");
    }

    #[tokio::test]
    async fn validate_thread_scope_skips_owner_check_without_actor() {
        // When the run carries no actor (system/legacy turns), the owner axis
        // cannot be cross-checked; the guard must not reject these.
        let context = test_run_context().await;
        let thread_scope = thread_scope_for(&context, Some(UserId::new("local-user").unwrap()));

        super::validate_thread_scope(&thread_scope, &context)
            .expect("absent actor must skip the owner check");
    }
}

#[cfg(test)]
#[path = "loop_driver_host/compaction_tests.rs"]
mod compaction_tests;

#[cfg(test)]
#[path = "loop_driver_host/run_lease_fence_tests.rs"]
mod run_lease_fence_tests;

#[cfg(test)]
mod tests {
    use super::*;

    use ironclaw_host_api::{
        ids::{AgentId, ProjectId, ResultRef, TenantId, ThreadId, UserId},
        resolution::{Outcome, OutcomeRefs, ResultPreviewMeta, ToolVerdict},
        result_meta::{ResultProgress, TerminateHint},
        safe_summary::SafeSummary,
    };
    use ironclaw_loop_contracts::{
        AgentLoopHostErrorKind, CapabilityInputRef, CapabilitySurfaceVersion, CheckpointSchemaId,
        InMemoryLoopHostMilestoneSink, InMemoryRunProfileResolver, LoadCheckpointPayloadRequest,
        LoopCheckpointKind, LoopCheckpointRequest, LoopRunContext, RunProfileResolutionRequest,
        RunProfileResolver, StageCheckpointPayloadRequest,
    };
    use ironclaw_turns::test_support::in_memory_loop_checkpoint_store;
    use ironclaw_turns::{
        ProcessLoopCheckpointStore, TurnActor, TurnCheckpointId, TurnId, TurnRunId, TurnScope,
    };

    async fn test_run_context() -> LoopRunContext {
        let tenant_id = TenantId::new("tenant-surf-prompt-test").unwrap();
        let agent_id = AgentId::new("agent-surf-prompt-test").unwrap();
        let project_id = ProjectId::new("project-surf-prompt-test").unwrap();
        let thread_id = ThreadId::new("thread-surf-prompt-test").unwrap();
        let turn_scope = TurnScope::new(tenant_id, Some(agent_id), Some(project_id), thread_id);
        let resolved = InMemoryRunProfileResolver::default()
            .resolve_run_profile(RunProfileResolutionRequest::interactive_default())
            .await
            .unwrap();
        LoopRunContext::new(turn_scope, TurnId::new(), TurnRunId::new(), resolved)
    }

    struct SuccessfulCapabilityPort;

    #[async_trait]
    impl LoopCapabilityPort for SuccessfulCapabilityPort {
        async fn visible_capabilities(
            &self,
            _request: VisibleCapabilityRequest,
        ) -> Result<VisibleCapabilitySurface, AgentLoopHostError> {
            Ok(VisibleCapabilitySurface {
                version: CapabilitySurfaceVersion::new("surface-before-ironhub-install")
                    .expect("valid surface version"),
                descriptors: Vec::new(),
                callable_capability_ids: None,
            })
        }

        async fn invoke_capability(
            &self,
            _request: LoopRequest,
        ) -> Result<Resolution, AgentLoopHostError> {
            Ok(Resolution::Done(Outcome {
                refs: OutcomeRefs {
                    result: ResultRef::parse("018f6a00-0000-7000-8000-000000000001")
                        .expect("valid result ref"),
                    byte_len: 0,
                    preview: None,
                    preview_meta: ResultPreviewMeta::default(),
                    origin: None,
                    output_digest: None,
                },
                verdict: ToolVerdict::Success,
                summary: SafeSummary::new("installed and activated").expect("valid safe summary"),
                progress: ResultProgress::MadeProgress,
                terminate_hint: TerminateHint::Continue,
            }))
        }

        async fn invoke_capability_batch(
            &self,
            _request: LoopRequestBatch,
        ) -> Result<ResolutionBatch, AgentLoopHostError> {
            unreachable!("batch invocation is not used by this test")
        }
    }

    #[tokio::test]
    async fn ironhub_install_success_invalidates_cached_visible_surface() {
        for capability in ["builtin.ironhub_install", "ironclaw.plugins"] {
            surface_changing_success_invalidates_cached_visible_surface(capability).await;
        }
    }

    /// A successful IronHub install, or an on-demand plugin load
    /// (`ironclaw.plugins`), must make the next model step refresh.
    async fn surface_changing_success_invalidates_cached_visible_surface(capability: &str) {
        let surface_state = Arc::new(CapabilitySurfaceState::default());
        let port = SurfaceTrackingLoopCapabilityPort::new(
            Arc::new(SuccessfulCapabilityPort),
            Arc::clone(&surface_state),
        );
        port.visible_capabilities(VisibleCapabilityRequest)
            .await
            .expect("initial visible surface");
        assert!(
            surface_state.current().expect("surface state").is_some(),
            "precondition: the visible surface is cached before installation"
        );

        let resolution = port
            .invoke_capability(LoopRequest {
                activity_id: ironclaw_turns::CapabilityActivityId::new(),
                surface_version: CapabilitySurfaceVersion::new("surface-before-ironhub-install")
                    .expect("valid surface version"),
                capability_id: CapabilityId::new(capability).expect("valid capability id"),
                input_ref: CapabilityInputRef::new("input:ironhub-install")
                    .expect("valid input ref"),
                approval_resume: None,
                auth_resume: None,
            })
            .await
            .expect("IronHub installation succeeds");

        assert!(
            matches!(resolution, Resolution::Done(ref outcome) if outcome.verdict.is_success()),
            "test double must model a successful install and activation"
        );
        assert!(
            surface_state.current().expect("surface state").is_none(),
            "a successful {capability} must force the next model step to refresh capabilities"
        );
    }

    #[tokio::test]
    async fn owner_scoped_thread_scope_isolates_each_caller() {
        let base = ThreadScope {
            tenant_id: TenantId::new("tenant-scope-test").unwrap(),
            agent_id: AgentId::new("agent-scope-test").unwrap(),
            project_id: None,
            owner_user_id: Some(UserId::new("operator").unwrap()),
            mission_id: None,
        };

        // This drives the resolution exactly as the host does — through
        // `run_context.actor()` — so it locks the host's call pattern, not
        // just the resolver rule (which has its own tests in
        // `ironclaw_loop_host::ThreadScopeResolver`).
        use ironclaw_loop_host::ThreadScopeResolver;

        // No actor → the factory's owner is kept (background / system runs).
        let ctx = test_run_context().await;
        assert_eq!(
            ThreadScopeResolver::resolve(&base, ctx.actor()).owner_user_id,
            Some(UserId::new("operator").unwrap()),
        );

        // Distinct actors → distinct owners: this is the per-caller thread
        // isolation. user-a's run can only ever touch owners/user-a.
        let ctx_a = test_run_context()
            .await
            .with_actor(TurnActor::new(UserId::new("user-a").unwrap()));
        let ctx_b = test_run_context()
            .await
            .with_actor(TurnActor::new(UserId::new("user-b").unwrap()));
        assert_eq!(
            ThreadScopeResolver::resolve(&base, ctx_a.actor()).owner_user_id,
            Some(UserId::new("user-a").unwrap()),
        );
        assert_eq!(
            ThreadScopeResolver::resolve(&base, ctx_b.actor()).owner_user_id,
            Some(UserId::new("user-b").unwrap()),
        );

        // Owner-less base → unchanged even with an actor (shared/system slot).
        let ownerless = ThreadScope {
            owner_user_id: None,
            ..base.clone()
        };
        assert_eq!(
            ThreadScopeResolver::resolve(&ownerless, ctx_a.actor()).owner_user_id,
            None,
        );
    }

    fn test_checkpoint_port(
        context: LoopRunContext,
    ) -> (
        HostManagedLoopCheckpointPort,
        Arc<ProcessLoopCheckpointStore>,
    ) {
        let checkpoint_store = Arc::new(in_memory_loop_checkpoint_store());
        let milestone_sink = Arc::new(InMemoryLoopHostMilestoneSink::default());
        let port =
            HostManagedLoopCheckpointPort::new(context, checkpoint_store.clone(), milestone_sink);
        (port, checkpoint_store)
    }

    #[tokio::test]
    async fn checkpoint_port_load_payload_roundtrips_staged_payload() {
        let context = test_run_context().await;
        let expected_schema_id = context.checkpoint_schema_id.clone();
        let expected_schema_version = context.checkpoint_schema_version;
        let (port, _checkpoint_store) = test_checkpoint_port(context);
        let payload = br#"{"iteration":3}"#.to_vec();

        let state_ref = port
            .stage_checkpoint_payload(StageCheckpointPayloadRequest {
                kind: LoopCheckpointKind::BeforeSideEffect,
                schema_id: expected_schema_id.clone(),
                payload: payload.clone(),
            })
            .await
            .expect("stage checkpoint payload");
        let checkpoint_id = port
            .checkpoint(LoopCheckpointRequest {
                kind: LoopCheckpointKind::BeforeSideEffect,
                state_ref,
                gate_ref: None,
            })
            .await
            .expect("write checkpoint metadata");

        let loaded = port
            .load_checkpoint_payload(LoadCheckpointPayloadRequest {
                checkpoint_id,
                expected_schema_id: expected_schema_id.clone(),
                expected_schema_version,
            })
            .await
            .expect("load checkpoint payload");

        assert_eq!(loaded.kind, LoopCheckpointKind::BeforeSideEffect);
        assert_eq!(loaded.schema_id, expected_schema_id);
        assert_eq!(loaded.schema_version, expected_schema_version);
        assert_eq!(loaded.payload.as_bytes(), payload.as_slice());
    }

    #[tokio::test]
    async fn checkpoint_port_load_payload_rejects_schema_mismatch() {
        let context = test_run_context().await;
        let expected_schema_id = context.checkpoint_schema_id.clone();
        let expected_schema_version = context.checkpoint_schema_version;
        let (port, _checkpoint_store) = test_checkpoint_port(context);
        let state_ref = port
            .stage_checkpoint_payload(StageCheckpointPayloadRequest {
                kind: LoopCheckpointKind::BeforeModel,
                schema_id: expected_schema_id.clone(),
                payload: b"{}".to_vec(),
            })
            .await
            .expect("stage checkpoint payload");
        let checkpoint_id = port
            .checkpoint(LoopCheckpointRequest {
                kind: LoopCheckpointKind::BeforeModel,
                state_ref,
                gate_ref: None,
            })
            .await
            .expect("write checkpoint metadata");

        let error = port
            .load_checkpoint_payload(LoadCheckpointPayloadRequest {
                checkpoint_id,
                expected_schema_id: CheckpointSchemaId::new("different_checkpoint_schema")
                    .expect("valid schema"),
                expected_schema_version,
            })
            .await
            .expect_err("schema mismatch must reject");

        assert_eq!(error.kind, AgentLoopHostErrorKind::Invalid);
    }

    #[tokio::test]
    async fn checkpoint_port_load_payload_rejects_schema_version_mismatch() {
        let context = test_run_context().await;
        let expected_schema_id = context.checkpoint_schema_id.clone();
        let stored_schema_version = context.checkpoint_schema_version;
        let (port, _checkpoint_store) = test_checkpoint_port(context);
        let state_ref = port
            .stage_checkpoint_payload(StageCheckpointPayloadRequest {
                kind: LoopCheckpointKind::BeforeModel,
                schema_id: expected_schema_id.clone(),
                payload: b"{}".to_vec(),
            })
            .await
            .expect("stage checkpoint payload");
        let checkpoint_id = port
            .checkpoint(LoopCheckpointRequest {
                kind: LoopCheckpointKind::BeforeModel,
                state_ref,
                gate_ref: None,
            })
            .await
            .expect("write checkpoint metadata");

        // Load with a bumped schema version — stored = N, expected = N+1.
        let bumped_version =
            ironclaw_turns::RunProfileVersion::new(stored_schema_version.as_u64() + 1);

        let error = port
            .load_checkpoint_payload(LoadCheckpointPayloadRequest {
                checkpoint_id,
                expected_schema_id,
                expected_schema_version: bumped_version,
            })
            .await
            .expect_err("schema version mismatch must reject");

        assert_eq!(error.kind, AgentLoopHostErrorKind::Invalid);
    }

    #[tokio::test]
    async fn checkpoint_port_load_payload_missing_metadata_is_unavailable() {
        let context = test_run_context().await;
        let expected_schema_id = context.checkpoint_schema_id.clone();
        let expected_schema_version = context.checkpoint_schema_version;
        let (port, _checkpoint_store) = test_checkpoint_port(context);

        let error = port
            .load_checkpoint_payload(LoadCheckpointPayloadRequest {
                checkpoint_id: TurnCheckpointId::new(),
                expected_schema_id,
                expected_schema_version,
            })
            .await
            .expect_err("missing metadata must reject");

        assert_eq!(error.kind, AgentLoopHostErrorKind::Unavailable);
    }
}

/// The resource scope a run's hook dispatcher is built for: the run's tenant
/// and acting user (the system sentinel when the run has no actor).
fn hook_build_scope(run_context: &LoopRunContext) -> ResourceScope {
    let user_id = run_context
        .actor
        .as_ref()
        .map(|actor| actor.user_id.clone())
        .unwrap_or_else(|| {
            ironclaw_host_api::ids::UserId::from_trusted(
                ironclaw_host_api::resource::SYSTEM_RESERVED_ID.to_string(),
            )
        });
    ResourceScope {
        tenant_id: run_context.scope.tenant_id.clone(),
        user_id,
        agent_id: run_context.scope.agent_id.clone(),
        project_id: run_context.scope.project_id.clone(),
        mission_id: None,
        thread_id: Some(run_context.scope.thread_id.clone()),
        invocation_id: ironclaw_host_api::ids::InvocationId::new(),
    }
}
