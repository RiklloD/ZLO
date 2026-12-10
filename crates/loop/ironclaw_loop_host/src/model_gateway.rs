// arch-exempt: large_file, targeted model error mapping stays with the gateway adapter, plan #4088
//! LLM provider-backed Reborn model gateway wiring.
//!
//! This crate owns the host-facing `HostManagedModelGateway` contract, and this
//! module is its only production implementation: the adapter that bridges that
//! contract to the shared `ironclaw_llm` provider abstraction. It moved here
//! from `ironclaw_turn_runner` with the WS3 runner sheds (PROPOSAL §6.7.2 — "gains:
//! runner's model-gateway adapter (a host-port adapter by charter)"); the doc
//! it replaces claimed the adapter lived "in the standalone Reborn composition
//! crate", which was never true of any tree.
//!
//! This is the one module in `ironclaw_loop_host` permitted to name a provider
//! client. `families/loop.md` allows "a provider client … beyond what a single
//! port adapter strictly needs" nowhere else in the crate.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Instant,
};

use crate::{
    HostManagedCacheForkRequest, HostManagedModelError, HostManagedModelErrorKind,
    HostManagedModelGateway, HostManagedModelMessage, HostManagedModelMessageRole,
    HostManagedModelRequest, HostManagedModelResponse, HostManagedModelRouteSnapshot,
    HostManagedModelStreamSink, HostManagedToolResultContent, ModelCost, ProviderModelId,
    StaticModelCostTable, ThreadBackedLoopContextPort, ThreadBackedLoopModelPort,
    ThreadContextWindowCache,
};
use async_trait::async_trait;
use ironclaw_common::llm_costs::{default_cost, model_cost};
use ironclaw_host_api::{
    approval::sha256_digest_token, ids::ProviderToolName, resource::ModelUsageSource,
};
use ironclaw_llm::{
    ChatMessage, CompletionRequest, CompletionResponse, CompletionStreamSink, ContentPart,
    FinishReason, ImageUrl, LlmError, LlmProvider, Role, ToolCall, ToolCompletionRequest,
    ToolCompletionResponse, ToolDefinition, clean_response, contains_codex_text_tool_call_syntax,
    recover_codex_text_tool_calls_from_tool_names, vision_models::is_vision_model,
};
use ironclaw_loop_contracts::LoopModelUsage;
use ironclaw_loop_contracts::{
    AgentLoopHostError, AgentLoopHostErrorKind, EphemeralInstructionMaterializationStore,
    InMemoryLoopHostMilestoneSink, IncrementalModelTextSanitizer, InstructionMaterializationStore,
    InstructionSafetyContext, LoopModelGateway, LoopModelGatewayError, LoopModelGatewayRequest,
    LoopModelPort, LoopModelProgressSink, LoopModelRequest, LoopModelResponse,
    LoopPromptBundleRequest, LoopPromptPort, LoopRunContext, LoopSafeSummary,
    LoopStreamedCapabilityCallObserver, ModelProfileId, ModelVisibleToolObservation, PromptMode,
    ProviderToolCall, ProviderToolDefinition, RegisterProviderToolCallRequest,
    ToolObservationDetail, ToolObservationStatus, sanitize_model_visible_text,
};
use ironclaw_observability::live_latency_started_at;
use ironclaw_safety::{
    PROVIDER_METADATA_TEXT_MAX_BYTES, is_provider_arguments_too_large_summary,
    provider_arguments_exceed_max_bytes, validate_optional_provider_metadata_text,
};
use ironclaw_threads::{ProviderToolCallReferenceEnvelope, SessionThreadService, ThreadScope};
use ironclaw_turns::HostManagedLoopPromptPort;
use ironclaw_turns::{ModelInvalidOutputDetailReason as InvalidOutputReason, TurnId, TurnRunId};
use tracing::debug;

mod observation_masking;
mod prompt_cache_activity;
mod provider_stream_sink;
mod redaction;
mod streamed_tool_calls;
pub(crate) mod warm_prefix;

use provider_stream_sink::ProviderStreamSink;
use streamed_tool_calls::{StreamedCallsOnlySink, StreamedToolCallBridge};

pub use warm_prefix::WarmPrefixCache;
use warm_prefix::{WarmPrefixBoundary, WarmPrefixCapture};

use observation_masking::{ObservationMaskingConfig, mask_old_tool_observations};

use prompt_cache_activity::{
    ModelCallCacheUsage, PromptCacheActivityLog, PromptCacheCallScope,
    system_prompt_cache_signature, tool_definitions_cache_signature,
};
use redaction::{
    redact_completion_request, redact_tool_completion_request, redact_tool_definitions,
};

use crate::{
    model_gateway_error_mapping::host_error_to_model_gateway_error,
    model_routes::{
        ModelRoute, ModelRouteError, ModelRouteErrorKind, ModelRouteProviderKey,
        ModelRouteResolver, ModelSelectionMode, ModelSlot, ResolvedModelRouteSnapshot,
    },
};

/// The runner's `failure_categories` alias for this reason kind stayed behind
/// with the drivers that also use it; the gateway now names the contract
/// variant directly rather than re-exporting a runner-private const.
const MODEL_CREDITS_EXHAUSTED_REASON_KIND: ironclaw_loop_contracts::AgentLoopHostErrorReasonKind =
    ironclaw_loop_contracts::AgentLoopHostErrorReasonKind::ModelCreditsExhausted;

const MODEL_CREDITS_EXHAUSTED_SUMMARY: &str = "model provider account is out of credits";
const MODEL_NOT_CONFIGURED_SUMMARY: &str = "no model provider is configured";
const PROVIDER_TOOL_ARGUMENTS_OMITTED_MARKER: &str =
    "arguments omitted because they exceeded the host provider-tool limit";
const PROVIDER_TOOL_ARGUMENTS_INVALID_MARKER: &str =
    "arguments omitted because the provider emitted malformed tool-call JSON";
const CONTEXT_SHADOW_TARGET: &str = "ironclaw::reborn::context_shadow";

type ModelContextWindowCache =
    Arc<Mutex<HashMap<(String, u32, String), Arc<tokio::sync::OnceCell<Option<u64>>>>>>;

fn trace_model_latency_ok(
    operation: &'static str,
    replay_identity: &ProviderReplayIdentity,
    provider_turn_scope: Option<&str>,
    started_at: Option<Instant>,
) {
    ironclaw_observability::live_latency_trace_ok!(
        "model_gateway",
        operation,
        started_at,
        provider_id = %replay_identity.provider_id,
        provider_model_id = %replay_identity.provider_model_id,
        provider_turn_scope = provider_turn_scope.unwrap_or(""),
        "model gateway operation completed",
    );
}

fn trace_model_latency_error<E: ?Sized>(
    operation: &'static str,
    replay_identity: &ProviderReplayIdentity,
    provider_turn_scope: Option<&str>,
    started_at: Option<Instant>,
    _error: &E,
) {
    ironclaw_observability::live_latency_trace_error!(
        "model_gateway",
        operation,
        started_at,
        "model_gateway_error",
        provider_id = %replay_identity.provider_id,
        provider_model_id = %replay_identity.provider_model_id,
        provider_turn_scope = provider_turn_scope.unwrap_or(""),
        "model gateway operation failed",
    );
}

/// Fail-closed routing policy from resolved Reborn model profile ids to the
/// host-selected provider/model envelope.
#[derive(Debug, Clone, Default)]
pub struct LlmModelProfilePolicy {
    routes: HashMap<ModelProfileId, LlmModelProfileRoute>,
}

impl LlmModelProfilePolicy {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn allow_model_profile(
        mut self,
        model_profile_id: ModelProfileId,
        model_override: Option<String>,
    ) -> Self {
        self.routes
            .insert(model_profile_id, LlmModelProfileRoute { model_override });
        self
    }

    fn route_for(&self, model_profile_id: &ModelProfileId) -> Option<&LlmModelProfileRoute> {
        self.routes.get(model_profile_id)
    }

    /// Build a [`StaticModelCostTable`] mapping every allowed `ModelProfileId`
    /// to its per-token price via [`ironclaw_common::llm_costs::model_cost`].
    /// Profiles whose `model_override` is unknown to the LLM cost table
    /// fall back to [`ironclaw_common::llm_costs::default_cost`] (roughly GPT-4o
    /// pricing) so the accountant always reconciles to a non-zero spend
    /// for an unknown provider — fail-safe, not silent.
    pub fn build_cost_table(&self) -> StaticModelCostTable {
        let mut table = StaticModelCostTable::new();
        for (profile_id, route) in &self.routes {
            let cost = route
                .model_override
                .as_deref()
                .and_then(model_cost)
                .unwrap_or_else(default_cost);
            table.insert(
                profile_id.clone(),
                ModelCost {
                    input_per_token: cost.0,
                    output_per_token: cost.1,
                    // 0 = unknown; accountant falls back to its
                    // `DEFAULT_MAX_OUTPUT_TOKENS` (8 KiB) for the
                    // upfront reservation estimate.
                    max_output_tokens: 0,
                },
            );
        }
        table
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct LlmModelProfileRoute {
    model_override: Option<String>,
}

/// Production Reborn model gateway backed by durable session-thread context.
///
/// This is the concrete adapter intended to sit behind
/// [`HostManagedLoopModelPort`](ironclaw_turns::HostManagedLoopModelPort):
/// it resolves loop message refs from the durable thread service, then delegates
/// provider routing and sanitization to the host-managed model gateway.
#[derive(Clone)]
pub struct ThreadBackedLoopModelGateway<S, G>
where
    S: SessionThreadService + ?Sized,
    G: HostManagedModelGateway + ?Sized,
{
    thread_service: Arc<S>,
    thread_scope: ThreadScope,
    host_gateway: Arc<G>,
    max_messages: usize,
    safety_context: InstructionSafetyContext,
}

impl<S, G> ThreadBackedLoopModelGateway<S, G>
where
    S: SessionThreadService + ?Sized,
    G: HostManagedModelGateway + ?Sized,
{
    pub fn new(
        thread_service: Arc<S>,
        thread_scope: ThreadScope,
        host_gateway: Arc<G>,
        max_messages: usize,
        safety_context: InstructionSafetyContext,
    ) -> Self {
        Self {
            thread_service,
            thread_scope,
            host_gateway,
            max_messages,
            safety_context,
        }
    }
}

#[async_trait]
impl<S, G> LoopModelGateway for ThreadBackedLoopModelGateway<S, G>
where
    S: SessionThreadService + ?Sized + Send + Sync,
    G: HostManagedModelGateway + ?Sized + Send + Sync,
{
    async fn stream_model(
        &self,
        request: LoopModelGatewayRequest,
    ) -> Result<LoopModelResponse, LoopModelGatewayError> {
        self.stream_model_inner(request, None, None).await
    }

    async fn stream_model_with_progress(
        &self,
        request: LoopModelGatewayRequest,
        progress_sink: Arc<dyn LoopModelProgressSink>,
    ) -> Result<LoopModelResponse, LoopModelGatewayError> {
        self.stream_model_inner(request, Some(progress_sink), None)
            .await
    }

    async fn stream_model_with_progress_observing_capability_calls(
        &self,
        request: LoopModelGatewayRequest,
        progress_sink: Arc<dyn LoopModelProgressSink>,
        observer: Arc<dyn LoopStreamedCapabilityCallObserver>,
    ) -> Result<LoopModelResponse, LoopModelGatewayError> {
        self.stream_model_inner(request, Some(progress_sink), Some(observer))
            .await
    }
}

impl<S, G> ThreadBackedLoopModelGateway<S, G>
where
    S: SessionThreadService + ?Sized + Send + Sync,
    G: HostManagedModelGateway + ?Sized + Send + Sync,
{
    async fn stream_model_inner(
        &self,
        request: LoopModelGatewayRequest,
        progress_sink: Option<Arc<dyn LoopModelProgressSink>>,
        observer: Option<Arc<dyn LoopStreamedCapabilityCallObserver>>,
    ) -> Result<LoopModelResponse, LoopModelGatewayError> {
        let mut request = request;
        let context_window_tokens = self
            .host_gateway
            .model_context_window_tokens(
                &request.context.resolved_run_profile.model_profile_id,
                request.request.fallback_index,
                request.context.resolved_model_route.as_ref(),
            )
            .await;
        request.context.model_context_window_tokens = context_window_tokens;
        let prompt_context_budget = context_window_tokens
            .map(|tokens| {
                ironclaw_loop_contracts::PromptContextTokenBudget::default()
                    .with_context_limit_tokens(tokens)
            })
            .unwrap_or_default();
        let instruction_materialization_store: Arc<dyn InstructionMaterializationStore> =
            Arc::new(EphemeralInstructionMaterializationStore::default());
        let context_window_cache = Arc::new(ThreadContextWindowCache::default());
        let prompt_bundle = self
            .issue_host_prompt_bundle(
                &request.context,
                &request.request,
                Arc::clone(&instruction_materialization_store),
                Arc::clone(&context_window_cache),
            )
            .await?;
        request.request.messages = prompt_bundle.messages;
        let mut port = ThreadBackedLoopModelPort::new(
            Arc::clone(&self.thread_service),
            self.thread_scope.clone(),
            request.context,
            Arc::clone(&self.host_gateway),
            self.max_messages,
        )
        .with_prompt_context_token_budget(prompt_context_budget)
        .with_instruction_materialization_store(instruction_materialization_store)
        .with_context_window_cache(context_window_cache);
        if let Some(progress_sink) = progress_sink {
            port = port.with_stream_sink(Arc::new(LoopProgressHostStreamSink {
                inner: progress_sink,
            }));
        }
        match observer {
            Some(observer) => {
                port.stream_model_observing_capability_calls(request.request, observer)
                    .await
            }
            None => port.stream_model(request.request).await,
        }
        .map_err(host_error_to_model_gateway_error)
    }
}

struct LoopProgressHostStreamSink {
    inner: Arc<dyn LoopModelProgressSink>,
}

#[async_trait]
impl HostManagedModelStreamSink for LoopProgressHostStreamSink {
    async fn safe_text_update(&self, safe_text: String) {
        self.inner.model_text_update(safe_text).await;
    }

    async fn safe_reasoning_delta(&self, safe_delta: String) {
        self.inner.model_reasoning_update(safe_delta).await;
    }
}

impl<S, G> ThreadBackedLoopModelGateway<S, G>
where
    S: SessionThreadService + ?Sized + Send + Sync,
    G: HostManagedModelGateway + ?Sized + Send + Sync,
{
    async fn issue_host_prompt_bundle(
        &self,
        context: &LoopRunContext,
        request: &LoopModelRequest,
        instruction_materialization_store: Arc<dyn InstructionMaterializationStore>,
        context_window_cache: Arc<ThreadContextWindowCache>,
    ) -> Result<ironclaw_loop_contracts::LoopPromptBundle, LoopModelGatewayError> {
        let context_port = Arc::new(
            ThreadBackedLoopContextPort::new(
                Arc::clone(&self.thread_service),
                self.thread_scope.clone(),
                context.clone(),
                self.max_messages,
            )
            .with_prompt_context_token_budget(
                context
                    .model_context_window_tokens
                    .map(|tokens| {
                        ironclaw_loop_contracts::PromptContextTokenBudget::default()
                            .with_context_limit_tokens(tokens)
                    })
                    .unwrap_or_default(),
            )
            .with_context_window_cache(context_window_cache),
        );
        let prompt_port = HostManagedLoopPromptPort::new(
            context.clone(),
            context_port,
            Arc::new(InMemoryLoopHostMilestoneSink::default()),
        )
        .with_safety_context(self.safety_context.clone())
        .with_instruction_materialization_store(instruction_materialization_store);
        let prompt_bundle = prompt_port
            .build_prompt_bundle(LoopPromptBundleRequest {
                mode: PromptMode::TextOnly,
                context_cursor: None,
                surface_version: request.surface_version.clone(),
                checkpoint_state_ref: None,
                max_messages: Some(self.max_messages.min(u32::MAX as usize) as u32),
                inline_messages: request.inline_messages.clone(),
                capability_view: request.capability_view.clone(),
            })
            .await
            .map_err(host_error_to_model_gateway_error)?;

        if prompt_bundle.messages != request.messages {
            return Err(host_error_to_model_gateway_error(AgentLoopHostError::new(
                AgentLoopHostErrorKind::InvalidInvocation,
                "model request does not match the host-built prompt bundle",
            )));
        }
        if prompt_bundle.surface_version != request.surface_version {
            return Err(host_error_to_model_gateway_error(AgentLoopHostError::new(
                AgentLoopHostErrorKind::StaleSurface,
                "model request surface version does not match the host-built prompt bundle",
            )));
        }

        Ok(prompt_bundle)
    }
}

/// Host-managed model gateway backed by the shared `ironclaw_llm::LlmProvider` abstraction.
#[derive(Clone)]
pub struct LlmProviderModelGateway<P>
where
    P: LlmProvider + ?Sized,
{
    provider_id: String,
    provider: Arc<P>,
    policy: LlmModelProfilePolicy,
    provider_turn_sequence: Arc<AtomicU64>,
    prompt_cache_activity: Arc<PromptCacheActivityLog>,
    model_context_window_cache: ModelContextWindowCache,
    observation_masking: ObservationMaskingConfig,
    warm_prefix_cache: Arc<WarmPrefixCache>,
}

impl<P> LlmProviderModelGateway<P>
where
    P: LlmProvider + ?Sized,
{
    pub fn new(provider: Arc<P>, policy: LlmModelProfilePolicy) -> Self {
        let provider_id = provider.model_name().to_string();
        Self::with_provider_identity(provider_id, provider, policy)
    }

    pub fn with_provider_identity(
        provider_id: impl Into<String>,
        provider: Arc<P>,
        policy: LlmModelProfilePolicy,
    ) -> Self {
        Self {
            provider_id: provider_id.into(),
            provider,
            policy,
            provider_turn_sequence: Arc::new(AtomicU64::new(1)),
            prompt_cache_activity: Arc::new(PromptCacheActivityLog::default()),
            model_context_window_cache: Arc::new(Mutex::new(HashMap::new())),
            observation_masking: ObservationMaskingConfig::from_env(),
            warm_prefix_cache: Arc::new(WarmPrefixCache::new()),
        }
    }

    fn prompt_cache_scope(&self, run_id: TurnRunId) -> PromptCacheCallScope {
        PromptCacheCallScope::new(Arc::clone(&self.prompt_cache_activity), run_id)
    }

    fn observation_masking_inputs(&self) -> ObservationMaskingInputs<'_> {
        ObservationMaskingInputs {
            config: &self.observation_masking,
            context_window_cache: &self.model_context_window_cache,
        }
    }
}

#[async_trait]
impl<P> HostManagedModelGateway for LlmProviderModelGateway<P>
where
    P: LlmProvider + ?Sized + Send + Sync,
{
    fn diagnostic_effective_model(
        &self,
        model_profile_id: &ModelProfileId,
        fallback_index: u32,
        resolved_model_route: Option<&HostManagedModelRouteSnapshot>,
    ) -> Option<ProviderModelId> {
        let route = self.policy.route_for(model_profile_id)?;
        let model_override = request_model_override(
            route,
            self.provider.as_ref(),
            resolved_model_route.map(HostManagedModelRouteSnapshot::model_id),
        )
        .ok()?;
        resolve_fallback_route(self.provider.as_ref(), fallback_index, &model_override)
            .ok()
            .and_then(|route| ProviderModelId::new(route.model).ok())
    }

    async fn model_context_window_tokens(
        &self,
        model_profile_id: &ModelProfileId,
        fallback_index: u32,
        resolved_model_route: Option<&HostManagedModelRouteSnapshot>,
    ) -> Option<u64> {
        let route = self.policy.route_for(model_profile_id)?;
        let model_override = request_model_override(
            route,
            self.provider.as_ref(),
            resolved_model_route.map(HostManagedModelRouteSnapshot::model_id),
        )
        .ok()?;
        let selected =
            resolve_fallback_route(self.provider.as_ref(), fallback_index, &model_override).ok()?;
        cached_provider_context_window_tokens(
            self.provider.as_ref(),
            &self.provider_id,
            fallback_index,
            &model_override,
            &selected.model,
            &self.model_context_window_cache,
        )
        .await
    }

    fn warm_prefix_cache(&self) -> Option<Arc<WarmPrefixCache>> {
        Some(Arc::clone(&self.warm_prefix_cache))
    }

    async fn stream_cache_fork(
        &self,
        request: HostManagedCacheForkRequest,
    ) -> Result<HostManagedModelResponse, HostManagedModelError> {
        warm_prefix::llm_provider_cache_fork(self, request).await
    }

    async fn stream_model(
        &self,
        request: HostManagedModelRequest,
    ) -> Result<HostManagedModelResponse, HostManagedModelError> {
        let route = self
            .policy
            .route_for(&request.model_profile_id)
            .ok_or_else(|| {
                HostManagedModelError::safe(
                    HostManagedModelErrorKind::PolicyDenied,
                    "model profile is not permitted",
                )
            })?;
        let model_override = request_model_override(
            route,
            self.provider.as_ref(),
            request
                .resolved_model_route
                .as_ref()
                .map(|snapshot| snapshot.model_id()),
        )?;
        let model_profile_id = request.model_profile_id.clone();
        let run_id = request.run_id;
        let turn_id = request.turn_id;
        let thread_id = request.thread_id.as_ref();
        let PreparedFallbackCompletion {
            mut completion,
            replay_identity,
            effective_fallback_index,
            next_fallback_index,
            warm_prefix_boundaries: _,
        } = prepare_fallback_completion(
            self.provider.as_ref(),
            &self.provider_id,
            &model_override,
            request.fallback_index,
            request.messages,
            self.observation_masking_inputs(),
        )
        .await?;
        completion.response_format = request.response_format.clone();
        add_request_metadata(
            &mut completion,
            &model_profile_id,
            run_id,
            turn_id,
            thread_id,
        );

        let diagnostic_effective_model = replay_identity.provider_model_id.clone();
        let result = complete_model_request(
            self.provider.as_ref(),
            completion,
            None,
            None,
            None,
            ProviderRequestContext::new(replay_identity, next_fallback_index)
                .with_tool_choice(request.tool_choice),
            Some(self.prompt_cache_scope(run_id)),
        )
        .await;
        with_model_diagnostic_evidence(result, effective_fallback_index, diagnostic_effective_model)
    }

    async fn stream_model_with_progress(
        &self,
        request: HostManagedModelRequest,
        sink: Arc<dyn HostManagedModelStreamSink>,
    ) -> Result<HostManagedModelResponse, HostManagedModelError> {
        let route = self
            .policy
            .route_for(&request.model_profile_id)
            .ok_or_else(|| {
                HostManagedModelError::safe(
                    HostManagedModelErrorKind::PolicyDenied,
                    "model profile is not permitted",
                )
            })?;
        let model_override = request_model_override(
            route,
            self.provider.as_ref(),
            request
                .resolved_model_route
                .as_ref()
                .map(|snapshot| snapshot.model_id()),
        )?;
        let model_profile_id = request.model_profile_id.clone();
        let run_id = request.run_id;
        let turn_id = request.turn_id;
        let thread_id = request.thread_id.as_ref();
        let PreparedFallbackCompletion {
            mut completion,
            replay_identity,
            effective_fallback_index,
            next_fallback_index,
            warm_prefix_boundaries: _,
        } = prepare_fallback_completion(
            self.provider.as_ref(),
            &self.provider_id,
            &model_override,
            request.fallback_index,
            request.messages,
            self.observation_masking_inputs(),
        )
        .await?;
        completion.response_format = request.response_format.clone();
        add_request_metadata(
            &mut completion,
            &model_profile_id,
            run_id,
            turn_id,
            thread_id,
        );

        let diagnostic_effective_model = replay_identity.provider_model_id.clone();
        let result = complete_model_request(
            self.provider.as_ref(),
            completion,
            None,
            None,
            Some(sink),
            ProviderRequestContext::new(replay_identity, next_fallback_index)
                .with_tool_choice(request.tool_choice),
            Some(self.prompt_cache_scope(run_id)),
        )
        .await;
        with_model_diagnostic_evidence(result, effective_fallback_index, diagnostic_effective_model)
    }

    async fn stream_model_with_capabilities(
        &self,
        request: HostManagedModelRequest,
        capabilities: Arc<dyn ironclaw_loop_contracts::LoopCapabilityPort>,
    ) -> Result<HostManagedModelResponse, HostManagedModelError> {
        self.stream_with_capabilities(request, capabilities, None, None)
            .await
    }

    async fn stream_model_with_capabilities_and_progress(
        &self,
        request: HostManagedModelRequest,
        capabilities: Arc<dyn ironclaw_loop_contracts::LoopCapabilityPort>,
        sink: Arc<dyn HostManagedModelStreamSink>,
    ) -> Result<HostManagedModelResponse, HostManagedModelError> {
        self.stream_with_capabilities(request, capabilities, Some(sink), None)
            .await
    }

    async fn stream_model_with_capabilities_observing_calls(
        &self,
        request: HostManagedModelRequest,
        capabilities: Arc<dyn ironclaw_loop_contracts::LoopCapabilityPort>,
        sink: Option<Arc<dyn HostManagedModelStreamSink>>,
        observer: Arc<dyn LoopStreamedCapabilityCallObserver>,
    ) -> Result<HostManagedModelResponse, HostManagedModelError> {
        self.stream_with_capabilities(request, capabilities, sink, Some(observer))
            .await
    }
}

impl<P> LlmProviderModelGateway<P>
where
    P: LlmProvider + ?Sized + Send + Sync,
{
    /// The tool-capable call every capability entry point shares; `sink`
    /// selects provider streaming and `observer` the streamed-call bridge.
    async fn stream_with_capabilities(
        &self,
        request: HostManagedModelRequest,
        capabilities: Arc<dyn ironclaw_loop_contracts::LoopCapabilityPort>,
        sink: Option<Arc<dyn HostManagedModelStreamSink>>,
        observer: Option<Arc<dyn LoopStreamedCapabilityCallObserver>>,
    ) -> Result<HostManagedModelResponse, HostManagedModelError> {
        let route = self
            .policy
            .route_for(&request.model_profile_id)
            .ok_or_else(|| {
                HostManagedModelError::safe(
                    HostManagedModelErrorKind::PolicyDenied,
                    "model profile is not permitted",
                )
            })?;
        let model_override = request_model_override(
            route,
            self.provider.as_ref(),
            request
                .resolved_model_route
                .as_ref()
                .map(|snapshot| snapshot.model_id()),
        )?;
        let model_profile_id = request.model_profile_id.clone();
        let run_id = request.run_id;
        let turn_id = request.turn_id;
        let thread_id = request.thread_id.as_ref();
        let PreparedFallbackCompletion {
            mut completion,
            replay_identity,
            effective_fallback_index,
            next_fallback_index,
            warm_prefix_boundaries,
        } = prepare_fallback_completion(
            self.provider.as_ref(),
            &self.provider_id,
            &model_override,
            request.fallback_index,
            request.messages,
            self.observation_masking_inputs(),
        )
        .await?;
        completion.response_format = request.response_format.clone();
        add_request_metadata(
            &mut completion,
            &model_profile_id,
            run_id,
            turn_id,
            thread_id,
        );

        let provider_turn_scope = format!(
            "run={run_id}\nturn={turn_id}\nmodel_call={}",
            self.provider_turn_sequence.fetch_add(1, Ordering::Relaxed)
        );
        let diagnostic_effective_model = replay_identity.provider_model_id.clone();
        let mut request_context = ProviderRequestContext::new(replay_identity, next_fallback_index)
            .with_tool_choice(request.tool_choice)
            .with_warm_prefix_capture(WarmPrefixCapture::new(
                &self.warm_prefix_cache,
                thread_id,
                run_id,
                &model_profile_id,
                request.resolved_model_route.as_ref(),
                effective_fallback_index,
                warm_prefix_boundaries,
            ));
        // A per-call opt-in, not a wired dependency: only the loop's
        // observing model call carries one.
        request_context.streamed_call_observer = observer;
        let result = complete_model_request(
            self.provider.as_ref(),
            completion,
            Some(capabilities),
            Some(provider_turn_scope),
            sink,
            request_context,
            Some(self.prompt_cache_scope(run_id)),
        )
        .await;
        with_model_diagnostic_evidence(result, effective_fallback_index, diagnostic_effective_model)
    }
}

#[async_trait]
pub trait ModelRouteProviderPool: Send + Sync {
    async fn provider_for_route(
        &self,
        snapshot: &ResolvedModelRouteSnapshot,
    ) -> Result<Arc<dyn LlmProvider>, HostManagedModelError>;
}

#[derive(Clone)]
struct RouteBoundProvider {
    provider_id: String,
    provider: Arc<dyn LlmProvider>,
}

#[derive(Clone, Default)]
pub struct StaticModelRouteProviderPool {
    providers: HashMap<ModelRouteProviderKey, RouteBoundProvider>,
}

impl StaticModelRouteProviderPool {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_provider<P>(
        self,
        route: ModelRoute,
        provider: Arc<P>,
    ) -> Result<Self, HostManagedModelError>
    where
        P: LlmProvider + 'static,
    {
        self.with_provider_key(ModelRouteProviderKey::for_route(route), provider)
    }

    pub fn with_provider_key<P>(
        self,
        key: ModelRouteProviderKey,
        provider: Arc<P>,
    ) -> Result<Self, HostManagedModelError>
    where
        P: LlmProvider + 'static,
    {
        self.with_provider_identity(key.route().provider_id().to_string(), key, provider)
    }

    pub fn with_provider_identity<P>(
        mut self,
        provider_id: impl Into<String>,
        key: ModelRouteProviderKey,
        provider: Arc<P>,
    ) -> Result<Self, HostManagedModelError>
    where
        P: LlmProvider + 'static,
    {
        let provider_id = provider_id.into();
        validate_provider_identity_matches_route(&provider_id, key.route())?;
        validate_provider_model_binding_matches_route(key.route(), provider.as_ref())?;
        let provider: Arc<dyn LlmProvider> = provider;
        self.providers.insert(
            key,
            RouteBoundProvider {
                provider_id,
                provider,
            },
        );
        Ok(self)
    }
}

#[async_trait]
impl ModelRouteProviderPool for StaticModelRouteProviderPool {
    async fn provider_for_route(
        &self,
        snapshot: &ResolvedModelRouteSnapshot,
    ) -> Result<Arc<dyn LlmProvider>, HostManagedModelError> {
        let bound = self
            .providers
            .get(snapshot.provider_key())
            .cloned()
            .ok_or_else(|| {
                HostManagedModelError::safe(
                    HostManagedModelErrorKind::ConfigurationError,
                    "model route provider is not configured",
                )
            })?;
        validate_provider_identity_matches_route(&bound.provider_id, snapshot.route())?;
        Ok(bound.provider)
    }
}

/// Routed gateway that consumes a route snapshot already attached to the run.
///
/// Route resolution is intentionally done by the host/run composition layer so
/// resumed runs keep using the same persisted provider/model route. This gateway
/// validates the carried snapshot and selects the matching provider.
///
/// The persisted outer route remains pinned across the run. When the provider
/// behind that route is an ordered [`ironclaw_llm::FailoverProvider`], the loop
/// may advance within that already-resolved chain; it never re-resolves or
/// substitutes the outer provider-pool entry mid-run.
pub struct RoutedLlmProviderModelGateway<P>
where
    P: ModelRouteProviderPool + ?Sized,
{
    provider_pool: Arc<P>,
    route_resolver: Arc<dyn ModelRouteResolver>,
    provider_turn_sequence: Arc<AtomicU64>,
    prompt_cache_activity: Arc<PromptCacheActivityLog>,
    model_context_window_cache: ModelContextWindowCache,
    observation_masking: ObservationMaskingConfig,
    warm_prefix_cache: Arc<WarmPrefixCache>,
}

impl<P> RoutedLlmProviderModelGateway<P>
where
    P: ModelRouteProviderPool + ?Sized,
{
    pub fn new(provider_pool: Arc<P>, route_resolver: Arc<dyn ModelRouteResolver>) -> Self {
        Self {
            provider_pool,
            route_resolver,
            provider_turn_sequence: Arc::new(AtomicU64::new(1)),
            prompt_cache_activity: Arc::new(PromptCacheActivityLog::default()),
            model_context_window_cache: Arc::new(Mutex::new(HashMap::new())),
            observation_masking: ObservationMaskingConfig::from_env(),
            warm_prefix_cache: Arc::new(WarmPrefixCache::new()),
        }
    }

    fn prompt_cache_scope(&self, run_id: TurnRunId) -> PromptCacheCallScope {
        PromptCacheCallScope::new(Arc::clone(&self.prompt_cache_activity), run_id)
    }

    fn observation_masking_inputs(&self) -> ObservationMaskingInputs<'_> {
        ObservationMaskingInputs {
            config: &self.observation_masking,
            context_window_cache: &self.model_context_window_cache,
        }
    }
}

#[async_trait]
impl<P> HostManagedModelGateway for RoutedLlmProviderModelGateway<P>
where
    P: ModelRouteProviderPool + ?Sized + Send + Sync,
{
    async fn model_context_window_tokens(
        &self,
        model_profile_id: &ModelProfileId,
        fallback_index: u32,
        resolved_model_route: Option<&HostManagedModelRouteSnapshot>,
    ) -> Option<u64> {
        let slot = slot_for_model_profile(model_profile_id).ok()?;
        let request_snapshot = resolved_model_route?;
        let policy_mode = self.validate_route_snapshot(slot, request_snapshot).ok()?;
        let snapshot = snapshot_from_host_request(slot, request_snapshot, policy_mode).ok()?;
        let provider = self
            .provider_pool
            .provider_for_route(&snapshot)
            .await
            .ok()?;
        validate_provider_model_binding_matches_route(snapshot.route(), provider.as_ref()).ok()?;
        let selected = resolve_fallback_route(
            provider.as_ref(),
            fallback_index,
            snapshot.route().model_id(),
        )
        .ok()?;
        cached_provider_context_window_tokens(
            provider.as_ref(),
            snapshot.route().provider_id(),
            fallback_index,
            snapshot.route().model_id(),
            &selected.model,
            &self.model_context_window_cache,
        )
        .await
    }

    fn warm_prefix_cache(&self) -> Option<Arc<WarmPrefixCache>> {
        Some(Arc::clone(&self.warm_prefix_cache))
    }

    async fn stream_cache_fork(
        &self,
        request: HostManagedCacheForkRequest,
    ) -> Result<HostManagedModelResponse, HostManagedModelError> {
        warm_prefix::routed_cache_fork(self, request).await
    }
    async fn stream_model(
        &self,
        request: HostManagedModelRequest,
    ) -> Result<HostManagedModelResponse, HostManagedModelError> {
        let slot = slot_for_model_profile(&request.model_profile_id)?;
        let request_snapshot = request
            .resolved_model_route
            .as_ref()
            .ok_or_else(missing_route_snapshot_error)?;
        let policy_mode = self.validate_route_snapshot(slot, request_snapshot)?;
        let snapshot = snapshot_from_host_request(slot, request_snapshot, policy_mode)?;
        let provider = self.provider_pool.provider_for_route(&snapshot).await?;
        let model_profile_id = request.model_profile_id.clone();
        let run_id = request.run_id;
        let turn_id = request.turn_id;
        let thread_id = request.thread_id.as_ref();
        validate_provider_model_binding_matches_route(snapshot.route(), provider.as_ref())?;
        let PreparedFallbackCompletion {
            mut completion,
            replay_identity,
            effective_fallback_index,
            next_fallback_index,
            warm_prefix_boundaries: _,
        } = prepare_fallback_completion(
            provider.as_ref(),
            snapshot.route().provider_id(),
            snapshot.route().model_id(),
            request.fallback_index,
            request.messages,
            self.observation_masking_inputs(),
        )
        .await?;
        completion.response_format = request.response_format.clone();
        add_request_metadata(
            &mut completion,
            &model_profile_id,
            run_id,
            turn_id,
            thread_id,
        );
        add_route_metadata(&mut completion, &snapshot);

        let diagnostic_effective_model = replay_identity.provider_model_id.clone();
        let result = complete_model_request(
            provider.as_ref(),
            completion,
            None,
            None,
            None,
            ProviderRequestContext::new(replay_identity, next_fallback_index)
                .with_tool_choice(request.tool_choice),
            Some(self.prompt_cache_scope(run_id)),
        )
        .await;
        with_model_diagnostic_evidence(result, effective_fallback_index, diagnostic_effective_model)
    }

    async fn stream_model_with_progress(
        &self,
        request: HostManagedModelRequest,
        sink: Arc<dyn HostManagedModelStreamSink>,
    ) -> Result<HostManagedModelResponse, HostManagedModelError> {
        let slot = slot_for_model_profile(&request.model_profile_id)?;
        let request_snapshot = request
            .resolved_model_route
            .as_ref()
            .ok_or_else(missing_route_snapshot_error)?;
        let policy_mode = self.validate_route_snapshot(slot, request_snapshot)?;
        let snapshot = snapshot_from_host_request(slot, request_snapshot, policy_mode)?;
        let provider = self.provider_pool.provider_for_route(&snapshot).await?;
        let model_profile_id = request.model_profile_id.clone();
        let run_id = request.run_id;
        let turn_id = request.turn_id;
        let thread_id = request.thread_id.as_ref();
        validate_provider_model_binding_matches_route(snapshot.route(), provider.as_ref())?;
        let PreparedFallbackCompletion {
            mut completion,
            replay_identity,
            effective_fallback_index,
            next_fallback_index,
            warm_prefix_boundaries: _,
        } = prepare_fallback_completion(
            provider.as_ref(),
            snapshot.route().provider_id(),
            snapshot.route().model_id(),
            request.fallback_index,
            request.messages,
            self.observation_masking_inputs(),
        )
        .await?;
        completion.response_format = request.response_format.clone();
        add_request_metadata(
            &mut completion,
            &model_profile_id,
            run_id,
            turn_id,
            thread_id,
        );
        add_route_metadata(&mut completion, &snapshot);

        let diagnostic_effective_model = replay_identity.provider_model_id.clone();
        let result = complete_model_request(
            provider.as_ref(),
            completion,
            None,
            None,
            Some(sink),
            ProviderRequestContext::new(replay_identity, next_fallback_index)
                .with_tool_choice(request.tool_choice),
            Some(self.prompt_cache_scope(run_id)),
        )
        .await;
        with_model_diagnostic_evidence(result, effective_fallback_index, diagnostic_effective_model)
    }

    async fn stream_model_with_capabilities(
        &self,
        request: HostManagedModelRequest,
        capabilities: Arc<dyn ironclaw_loop_contracts::LoopCapabilityPort>,
    ) -> Result<HostManagedModelResponse, HostManagedModelError> {
        self.stream_with_capabilities(request, capabilities, None, None)
            .await
    }

    async fn stream_model_with_capabilities_and_progress(
        &self,
        request: HostManagedModelRequest,
        capabilities: Arc<dyn ironclaw_loop_contracts::LoopCapabilityPort>,
        sink: Arc<dyn HostManagedModelStreamSink>,
    ) -> Result<HostManagedModelResponse, HostManagedModelError> {
        self.stream_with_capabilities(request, capabilities, Some(sink), None)
            .await
    }

    async fn stream_model_with_capabilities_observing_calls(
        &self,
        request: HostManagedModelRequest,
        capabilities: Arc<dyn ironclaw_loop_contracts::LoopCapabilityPort>,
        sink: Option<Arc<dyn HostManagedModelStreamSink>>,
        observer: Arc<dyn LoopStreamedCapabilityCallObserver>,
    ) -> Result<HostManagedModelResponse, HostManagedModelError> {
        self.stream_with_capabilities(request, capabilities, sink, Some(observer))
            .await
    }
}

impl<P> RoutedLlmProviderModelGateway<P>
where
    P: ModelRouteProviderPool + ?Sized + Send + Sync,
{
    /// The tool-capable call every capability entry point shares; `sink`
    /// selects provider streaming and `observer` the streamed-call bridge.
    async fn stream_with_capabilities(
        &self,
        request: HostManagedModelRequest,
        capabilities: Arc<dyn ironclaw_loop_contracts::LoopCapabilityPort>,
        sink: Option<Arc<dyn HostManagedModelStreamSink>>,
        observer: Option<Arc<dyn LoopStreamedCapabilityCallObserver>>,
    ) -> Result<HostManagedModelResponse, HostManagedModelError> {
        let slot = slot_for_model_profile(&request.model_profile_id)?;
        let request_snapshot = request
            .resolved_model_route
            .as_ref()
            .ok_or_else(missing_route_snapshot_error)?;
        let policy_mode = self.validate_route_snapshot(slot, request_snapshot)?;
        let snapshot = snapshot_from_host_request(slot, request_snapshot, policy_mode)?;
        let provider = self.provider_pool.provider_for_route(&snapshot).await?;
        let model_profile_id = request.model_profile_id.clone();
        let run_id = request.run_id;
        let turn_id = request.turn_id;
        let thread_id = request.thread_id.as_ref();
        validate_provider_model_binding_matches_route(snapshot.route(), provider.as_ref())?;
        let PreparedFallbackCompletion {
            mut completion,
            replay_identity,
            effective_fallback_index,
            next_fallback_index,
            warm_prefix_boundaries,
        } = prepare_fallback_completion(
            provider.as_ref(),
            snapshot.route().provider_id(),
            snapshot.route().model_id(),
            request.fallback_index,
            request.messages,
            self.observation_masking_inputs(),
        )
        .await?;
        completion.response_format = request.response_format.clone();
        add_request_metadata(
            &mut completion,
            &model_profile_id,
            run_id,
            turn_id,
            thread_id,
        );
        add_route_metadata(&mut completion, &snapshot);

        let provider_turn_scope = format!(
            "run={run_id}\nturn={turn_id}\nmodel_call={}",
            self.provider_turn_sequence.fetch_add(1, Ordering::Relaxed)
        );
        let diagnostic_effective_model = replay_identity.provider_model_id.clone();
        let mut request_context = ProviderRequestContext::new(replay_identity, next_fallback_index)
            .with_tool_choice(request.tool_choice)
            .with_warm_prefix_capture(WarmPrefixCapture::new(
                &self.warm_prefix_cache,
                thread_id,
                run_id,
                &model_profile_id,
                request.resolved_model_route.as_ref(),
                effective_fallback_index,
                warm_prefix_boundaries,
            ));
        // A per-call opt-in, not a wired dependency: only the loop's
        // observing model call carries one.
        request_context.streamed_call_observer = observer;
        let result = complete_model_request(
            provider.as_ref(),
            completion,
            Some(capabilities),
            Some(provider_turn_scope),
            sink,
            request_context,
            Some(self.prompt_cache_scope(run_id)),
        )
        .await;
        with_model_diagnostic_evidence(result, effective_fallback_index, diagnostic_effective_model)
    }
}

impl<P> RoutedLlmProviderModelGateway<P>
where
    P: ModelRouteProviderPool + ?Sized,
{
    fn validate_route_snapshot(
        &self,
        slot: ModelSlot,
        snapshot: &HostManagedModelRouteSnapshot,
    ) -> Result<ModelSelectionMode, HostManagedModelError> {
        let route = ModelRoute::new(
            snapshot.provider_id().to_string(),
            snapshot.model_id().to_string(),
        )
        .map_err(map_model_route_error)?;
        self.route_resolver
            .validate_model_route(slot, &route)
            .map_err(map_model_route_error)
    }
}

/// Domain separator mixed into the SHA-256 input for
/// [`derive_prompt_cache_key`], so the digest can never be confused with a
/// hash of the same bytes computed for an unrelated purpose elsewhere.
const PROMPT_CACHE_KEY_DOMAIN_SEPARATOR: &str = "ironclaw.prompt-cache-key.v1:";

/// Derive the value sent to the provider under
/// [`ironclaw_llm::PROMPT_CACHE_KEY_METADATA`]: a domain-separated SHA-256 of
/// the thread id, hex-encoded and truncated to 32 characters. This is
/// pseudonymization for an external cache-routing hint, not an authenticity
/// guarantee — `ThreadId` is caller-authoritative free text, so the raw id
/// must never reach the provider. No tenant/user scope is mixed in: a cache
/// hit still requires an identical prompt prefix, which is already
/// per-user, so plumbing tenant scope through every call site would buy
/// nothing. Stable across turns by construction — no salt, run id, or
/// timestamp in the input — which is the whole point of a per-conversation
/// routing key.
fn derive_prompt_cache_key(thread_id: &ironclaw_host_api::ids::ThreadId) -> String {
    let digest =
        sha256_digest_token(format!("{PROMPT_CACHE_KEY_DOMAIN_SEPARATOR}{thread_id}").as_bytes());
    let hex = digest.strip_prefix("sha256:").unwrap_or(digest.as_str());
    hex.chars().take(32).collect()
}

fn add_request_metadata(
    completion: &mut CompletionRequest,
    model_profile_id: &ModelProfileId,
    run_id: TurnRunId,
    turn_id: TurnId,
    thread_id: Option<&ironclaw_host_api::ids::ThreadId>,
) {
    completion.metadata.insert(
        "model_profile_id".to_string(),
        model_profile_id.as_str().to_string(),
    );
    completion
        .metadata
        .insert("turn_id".to_string(), turn_id.to_string());
    completion
        .metadata
        .insert("run_id".to_string(), run_id.to_string());
    // Carried forward into `ToolCompletionRequest` by
    // `ToolCompletionRequest::from_completion_request`, so this single
    // insertion covers both the plain-completion and tool-completion paths.
    // Absent (legacy replay wire shapes with no `thread_id`) rather than
    // falling back to `run_id` — a per-run key would fragment the OpenAI
    // prompt cache across a conversation's turns instead of reusing it.
    if let Some(thread_id) = thread_id {
        completion.metadata.insert(
            ironclaw_llm::PROMPT_CACHE_KEY_METADATA.to_string(),
            derive_prompt_cache_key(thread_id),
        );
    }
}

fn with_model_diagnostic_evidence(
    result: Result<HostManagedModelResponse, HostManagedModelError>,
    effective_fallback_index: u32,
    effective_model: String,
) -> Result<HostManagedModelResponse, HostManagedModelError> {
    result
        .map(|response| {
            response
                .with_effective_fallback_index(effective_fallback_index)
                .with_diagnostic_effective_model(effective_model.clone())
        })
        .map_err(|error| error.with_diagnostic_effective_model(effective_model))
}

async fn cached_provider_context_window_tokens<P>(
    provider: &P,
    cache_provider_id: &str,
    fallback_index: u32,
    requested_model: &str,
    selected_model: &str,
    cache: &ModelContextWindowCache,
) -> Option<u64>
where
    P: LlmProvider + ?Sized,
{
    let key = (
        cache_provider_id.to_string(),
        fallback_index,
        selected_model.to_string(),
    );
    let cell = {
        let Ok(mut cache) = cache.lock() else {
            return None;
        };
        Arc::clone(
            cache
                .entry(key)
                .or_insert_with(|| Arc::new(tokio::sync::OnceCell::new())),
        )
    };
    *cell
        .get_or_init(|| async {
            match provider
                .model_metadata_for_route(fallback_index, Some(requested_model))
                .await
            {
                Ok(metadata) if metadata.id == selected_model => metadata
                    .context_length
                    .filter(|tokens| *tokens > 0)
                    .map(u64::from),
                Ok(metadata) => {
                    debug!(
                        provider = %provider.provider_id(),
                        selected_model,
                        metadata_model = %metadata.id,
                        "model metadata did not match selected model; retaining configured context limit"
                    );
                    None
                }
                Err(error) => {
                    debug!(
                        provider = %provider.provider_id(),
                        error = %error,
                        "model metadata unavailable; retaining configured context limit"
                    );
                    None
                }
            }
        })
        .await
}

fn resolve_fallback_route<P>(
    provider: &P,
    fallback_index: u32,
    requested_model: &str,
) -> Result<ironclaw_llm::ModelFallbackRoute, HostManagedModelError>
where
    P: LlmProvider + ?Sized,
{
    let route = provider
        .fallback_route(fallback_index, Some(requested_model))
        .map_err(|error| map_fallback_route_error(error, fallback_index))?;
    debug!(
        fallback_index = route.fallback_index,
        effective_model = %route.model,
        "reborn model gateway selected ordered fallback route"
    );
    Ok(route)
}

fn map_fallback_route_error(error: LlmError, fallback_index: u32) -> HostManagedModelError {
    if fallback_index > 0 && matches!(&error, LlmError::ModelNotAvailable { .. }) {
        let provider_detail = error.to_string();
        let safe_log_detail = crate::scrub_model_visible_detail(&provider_detail);
        tracing::debug!(
            component = "model_provider",
            operation = "fallback_route",
            fallback_index,
            error = %ironclaw_common::truncate_for_preview(&safe_log_detail, 512),
            "configured model fallback route is unavailable"
        );
        return HostManagedModelError::safe(
            HostManagedModelErrorKind::Unavailable,
            "configured model fallback route is unavailable",
        )
        .safe_with_detail(provider_detail);
    }
    map_provider_error(error)
}

/// Inputs for the tier-1 observation-masking pass (see
/// `model_gateway/observation_masking.rs`) applied to every provider-bound
/// conversation after conversion.
struct ObservationMaskingInputs<'a> {
    config: &'a ObservationMaskingConfig,
    context_window_cache: &'a ModelContextWindowCache,
}

/// A provider-bound completion plus the evidence the gateway needs around it.
struct PreparedFallbackCompletion {
    completion: CompletionRequest,
    replay_identity: ProviderReplayIdentity,
    effective_fallback_index: u32,
    next_fallback_index: Option<u32>,
    /// Host-message cut points into `completion.messages`, for warm-prefix
    /// recording; `None` when the prompt cannot be cut.
    warm_prefix_boundaries: Option<Vec<WarmPrefixBoundary>>,
}

async fn prepare_fallback_completion<P>(
    provider: &P,
    provider_id: &str,
    requested_model: &str,
    fallback_index: u32,
    messages: Vec<HostManagedModelMessage>,
    masking: ObservationMaskingInputs<'_>,
) -> Result<PreparedFallbackCompletion, HostManagedModelError>
where
    P: LlmProvider + ?Sized,
{
    let route = resolve_fallback_route(provider, fallback_index, requested_model)?;
    let next_fallback_index = route.fallback_index.checked_add(1).and_then(|next_index| {
        match provider.fallback_route(next_index, Some(requested_model)) {
            Ok(next_route) if next_route.fallback_index == next_index => Some(next_index),
            Ok(next_route) => {
                debug!(
                    requested_fallback_index = next_index,
                    resolved_fallback_index = next_route.fallback_index,
                    "provider returned mismatched fallback route evidence"
                );
                None
            }
            Err(LlmError::ModelNotAvailable { .. }) => None,
            Err(error) => {
                debug!(
                    fallback_index = next_index,
                    error = %ironclaw_common::truncate_for_preview(&error.to_string(), 512),
                    "provider could not prove that another fallback route exists"
                );
                None
            }
        }
    });
    let replay_identity = ProviderReplayIdentity::new(provider_id, &route.model)?;
    let native_tool_images = accepts_tool_result_images(&provider.provider_id());
    let result_refs = if masking.config.enabled {
        observation_masking::tool_result_refs_by_call_id(&messages)
    } else {
        HashMap::new()
    };
    let (mut converted, warm_prefix_boundaries) =
        convert_messages_with_boundaries(messages, &replay_identity, native_tool_images)?;
    if masking.config.enabled {
        // Prompt projection only: the durable transcript is never touched.
        let context_window_tokens = cached_provider_context_window_tokens(
            provider,
            provider_id,
            fallback_index,
            requested_model,
            &route.model,
            masking.context_window_cache,
        )
        .await;
        let report = mask_old_tool_observations(
            &mut converted,
            &result_refs,
            context_window_tokens,
            masking.config,
        );
        if report.masked_results > 0 {
            debug!(
                estimated_prompt_tokens = report.estimated_prompt_tokens,
                watermark_tokens = report.watermark_tokens,
                masked_tool_turns = report.masked_tool_turns,
                masked_results = report.masked_results,
                bytes_saved = report.bytes_saved,
                "reborn model gateway masked old tool observations in the provider-bound prompt"
            );
        }
    }
    let mut completion = CompletionRequest::new(converted);
    completion.model = Some(route.model);
    completion.set_fallback_index(route.fallback_index);
    Ok(PreparedFallbackCompletion {
        completion,
        replay_identity,
        effective_fallback_index: route.fallback_index,
        next_fallback_index,
        warm_prefix_boundaries,
    })
}

fn add_route_metadata(completion: &mut CompletionRequest, snapshot: &ResolvedModelRouteSnapshot) {
    completion.metadata.insert(
        "model_slot".to_string(),
        snapshot.slot().as_str().to_string(),
    );
    completion.metadata.insert(
        "model_route_provider_id".to_string(),
        snapshot.route().provider_id().to_string(),
    );
    completion.metadata.insert(
        "model_route_model_id".to_string(),
        snapshot.route().model_id().to_string(),
    );
}

fn missing_route_snapshot_error() -> HostManagedModelError {
    HostManagedModelError::safe(
        HostManagedModelErrorKind::PolicyDenied,
        "model route snapshot is required for routed model gateway",
    )
}

fn snapshot_from_host_request(
    slot: ModelSlot,
    snapshot: &HostManagedModelRouteSnapshot,
    policy_mode: ModelSelectionMode,
) -> Result<ResolvedModelRouteSnapshot, HostManagedModelError> {
    let route = ModelRoute::new(
        snapshot.provider_id().to_string(),
        snapshot.model_id().to_string(),
    )
    .map_err(map_model_route_error)?;
    let key = ModelRouteProviderKey::new(
        route,
        snapshot.config_version().to_string(),
        snapshot.auth_version().to_string(),
    )
    .map_err(map_model_route_error)?;
    Ok(ResolvedModelRouteSnapshot::with_provider_key(
        slot,
        key,
        policy_mode,
    ))
}

fn validate_provider_identity_matches_route(
    provider_id: &str,
    route: &ModelRoute,
) -> Result<(), HostManagedModelError> {
    if provider_id != route.provider_id() {
        return Err(HostManagedModelError::safe(
            HostManagedModelErrorKind::InvalidRequest,
            "model route provider identity does not match route",
        ));
    }
    Ok(())
}

fn validate_provider_model_binding_matches_route<P>(
    route: &ModelRoute,
    provider: &P,
) -> Result<(), HostManagedModelError>
where
    P: LlmProvider + ?Sized,
{
    if provider.effective_model_name(Some(route.model_id())) != route.model_id() {
        return Err(HostManagedModelError::safe(
            HostManagedModelErrorKind::InvalidRequest,
            "model route provider effective model does not match route",
        ));
    }
    Ok(())
}

fn slot_for_model_profile(
    model_profile_id: &ModelProfileId,
) -> Result<ModelSlot, HostManagedModelError> {
    ModelSlot::from_model_profile_id(model_profile_id).ok_or_else(|| {
        HostManagedModelError::safe(
            HostManagedModelErrorKind::PolicyDenied,
            "model profile is not supported by the default route resolver",
        )
    })
}

fn map_model_route_error(error: ModelRouteError) -> HostManagedModelError {
    match error.kind() {
        ModelRouteErrorKind::RouteUnavailable => HostManagedModelError::safe(
            HostManagedModelErrorKind::ConfigurationError,
            "model route is not configured",
        ),
        ModelRouteErrorKind::RouteNotApproved => HostManagedModelError::safe(
            HostManagedModelErrorKind::PolicyDenied,
            "model route is not permitted",
        ),
        ModelRouteErrorKind::InvalidRoute => HostManagedModelError::safe(
            HostManagedModelErrorKind::InvalidRequest,
            "model route is invalid",
        ),
    }
}

#[cfg(test)]
mod phase_one_error_recovery_tests {
    use super::*;

    #[test]
    fn invalid_host_summary_falls_back_and_preserves_cause_as_detail() {
        let raw = "provider failed at /tmp/{response} using api_key=secret-value";
        let converted = host_error_to_model_gateway_error(AgentLoopHostError::new(
            AgentLoopHostErrorKind::Unavailable,
            raw,
        ));

        assert_eq!(converted.safe_summary.as_str(), "model gateway failed");
        let detail = converted
            .detail
            .as_deref()
            .expect("raw cause should survive");
        assert!(detail.contains("provider failed at /tmp/{response}"));
        assert!(!detail.contains("secret-value"));
        assert!(detail.contains("[redacted]"));
    }
}

fn request_model_override<P>(
    route: &LlmModelProfileRoute,
    provider: &P,
    requested_model: Option<&str>,
) -> Result<String, HostManagedModelError>
where
    P: LlmProvider + ?Sized,
{
    // A per-run caller-requested model (an advisory route hint set at submit)
    // takes precedence over the profile default. Providers that honor
    // per-request overrides (e.g. NEAR AI) serve the requested model; providers
    // that bake the model at construction ignore it and fall back to their
    // active model — the "route if the provider can serve it, else fall back"
    // behavior, decided at the provider boundary rather than a route allowlist.
    let model_override = requested_model
        .map(str::trim)
        .filter(|model| !model.is_empty())
        .map(str::to_string)
        .or_else(|| route.model_override.as_deref().map(str::to_string))
        .unwrap_or_else(|| provider.active_model_name());
    let trimmed = model_override.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("default") {
        return Err(HostManagedModelError::safe(
            HostManagedModelErrorKind::PolicyDenied,
            "model profile route must resolve to a concrete provider model",
        ));
    }
    Ok(trimmed.to_string())
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ProviderReplayIdentity {
    provider_id: String,
    provider_model_id: String,
}

impl ProviderReplayIdentity {
    fn new(
        provider_id: impl Into<String>,
        provider_model_id: impl Into<String>,
    ) -> Result<Self, HostManagedModelError> {
        let identity = Self {
            provider_id: provider_id.into(),
            provider_model_id: provider_model_id.into(),
        };
        validate_replay_identity_text(&identity.provider_id, "provider id")?;
        validate_replay_identity_text(&identity.provider_model_id, "provider model id")?;
        Ok(identity)
    }
}

struct ProviderRequestContext {
    replay_identity: ProviderReplayIdentity,
    next_fallback_index: Option<u32>,
    /// Strategy-imposed provider tool-choice constraint for this call.
    tool_choice: Option<ironclaw_loop_contracts::LoopModelToolChoice>,
    /// Records the exact provider request on success, for cache-forked
    /// compaction. Only live loop calls carry one.
    warm_prefix_capture: Option<WarmPrefixCapture>,
    /// Receives streamed pure-read tool calls on the tool-capable path.
    streamed_call_observer: Option<Arc<dyn LoopStreamedCapabilityCallObserver>>,
}

impl ProviderRequestContext {
    fn new(replay_identity: ProviderReplayIdentity, next_fallback_index: Option<u32>) -> Self {
        Self {
            replay_identity,
            next_fallback_index,
            tool_choice: None,
            warm_prefix_capture: None,
            streamed_call_observer: None,
        }
    }

    fn with_warm_prefix_capture(mut self, capture: Option<WarmPrefixCapture>) -> Self {
        self.warm_prefix_capture = capture;
        self
    }

    fn with_tool_choice(
        mut self,
        tool_choice: Option<ironclaw_loop_contracts::LoopModelToolChoice>,
    ) -> Self {
        self.tool_choice = tool_choice;
        self
    }
}

fn validate_replay_identity_text(
    value: &str,
    label: &'static str,
) -> Result<(), HostManagedModelError> {
    if value.trim().is_empty() {
        return Err(HostManagedModelError::safe(
            HostManagedModelErrorKind::PolicyDenied,
            format!("{label} must not be empty"),
        ));
    }
    if value.len() > 512 {
        return Err(HostManagedModelError::safe(
            HostManagedModelErrorKind::PolicyDenied,
            format!("{label} exceeds 512 bytes"),
        ));
    }
    if value
        .chars()
        .any(|character| character == '\0' || character.is_control())
    {
        return Err(HostManagedModelError::safe(
            HostManagedModelErrorKind::PolicyDenied,
            format!("{label} must not contain NUL/control characters"),
        ));
    }
    Ok(())
}

// Coalescing thresholds for `ProviderStreamSink::text_delta`. Text deltas are
// advisory UI progress only (ironclaw_llm::CONTRACT.md streaming section) — the
// returned provider response, not the delta stream, is authoritative for the
// final text. Sanitizing and forwarding the full accumulated text on every
// single raw provider chunk is O(N*k) bytes cloned/scanned for a response of
// N bytes arriving in k deltas; batching bounds that to O(N*k/coalesce).
//
// 64 raw deltas: caps CPU work per UI update to a small, constant multiple of
// one provider chunk even for very high-frequency providers.
const STREAM_COALESCE_MAX_DELTAS: u32 = 64;
// 2 KiB of new text: caps the amount of re-sanitized/re-sent text per UI
// update independent of chunk count (some providers send few, large chunks).
const STREAM_COALESCE_MAX_BYTES: usize = 2048;
// 33 ms (about two display frames): while deltas keep arriving, caps
// perceived staleness of streamed text in the UI even for many small chunks
// below the size/count thresholds, so a reply grows in frame-sized steps
// rather than tenth-of-a-second blocks. At a typical 50–100 tokens/s that is
// two or three tokens per update; the count/byte caps above still bound the
// work for providers that send faster. This bound is evaluated only on delta
// arrival — there is no background timer — so it does not fire during a
// mid-stream provider pause; a pause between deltas can leave the text that
// arrived within the last interval unemitted until the provider sends its
// next delta (which re-checks the elapsed time) or the streaming call
// returns and `flush()` runs.
const STREAM_COALESCE_MAX_INTERVAL: std::time::Duration = std::time::Duration::from_millis(33);
// Reasoning goes out as appended fragments, each one a milestone (live
// progress only — reasoning deltas never become durable events). A line
// break, 256 bytes or 33 ms releases what is buffered, cut at the last
// whitespace so the per-token redactor never sees half a token; a thought
// streams in word-sized steps instead of quarter-second paragraphs.
const REASONING_COALESCE_MAX_BYTES: usize = 256;
const REASONING_COALESCE_MAX_INTERVAL: std::time::Duration = std::time::Duration::from_millis(33);

struct ProviderStreamSinkState {
    accumulated_text: IncrementalModelTextSanitizer,
    pending_deltas: u32,
    pending_bytes: usize,
    last_emit: Instant,
    pending_reasoning: String,
    last_reasoning_emit: Instant,
}

impl ProviderStreamSinkState {
    /// The buffered reasoning ready to go out, or `None` while it should
    /// keep collecting. `force` releases everything (end of the call).
    fn take_reasoning(&mut self, force: bool) -> Option<String> {
        if self.pending_reasoning.is_empty() {
            return None;
        }
        let due = force
            || self.pending_reasoning.contains('\n')
            || self.pending_reasoning.len() >= REASONING_COALESCE_MAX_BYTES
            || self.last_reasoning_emit.elapsed() >= REASONING_COALESCE_MAX_INTERVAL;
        if !due {
            return None;
        }
        let cut = if force {
            self.pending_reasoning.len()
        } else {
            // Keep a trailing partial token for the next fragment.
            self.pending_reasoning
                .char_indices()
                .rev()
                .find(|(_, ch)| ch.is_whitespace())
                .map(|(index, ch)| index + ch.len_utf8())?
        };
        self.last_reasoning_emit = Instant::now();
        let rest = self.pending_reasoning.split_off(cut);
        Some(std::mem::replace(&mut self.pending_reasoning, rest))
    }
}

struct ProviderStreamSink {
    inner: Arc<dyn HostManagedModelStreamSink>,
    state: Mutex<ProviderStreamSinkState>,
    replace_on_next_delta: AtomicBool,
    streamed_tool_calls: Option<StreamedToolCallBridge>,
}

impl ProviderStreamSink {
    fn new(inner: Arc<dyn HostManagedModelStreamSink>) -> Self {
        Self {
            inner,
            state: Mutex::new(ProviderStreamSinkState {
                accumulated_text: IncrementalModelTextSanitizer::new(),
                pending_deltas: 0,
                pending_bytes: 0,
                last_emit: Instant::now(),
                pending_reasoning: String::new(),
                last_reasoning_emit: Instant::now(),
            }),
            replace_on_next_delta: AtomicBool::new(false),
            streamed_tool_calls: None,
        }
    }

    fn with_streamed_tool_calls(mut self, bridge: Option<StreamedToolCallBridge>) -> Self {
        self.streamed_tool_calls = bridge;
        self
    }

    /// Force-emit whatever text is buffered past the last coalesced update,
    /// regardless of the size/count/time thresholds. Callers must invoke this
    /// once after the provider's streaming call returns (success or error) so
    /// the sink's final state always matches the full accumulated, sanitized
    /// text — exactly what every delta used to send immediately before
    /// coalescing. A no-op when nothing is pending (the last threshold-driven
    /// emit already covered it).
    async fn flush(&self) {
        if !self.inner.accepts_safe_text_updates() {
            return;
        }
        let (reasoning, accumulated_text) = {
            let mut guard = match self.state.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            let reasoning = guard.take_reasoning(true);
            let text = (guard.pending_deltas > 0).then(|| {
                guard.pending_deltas = 0;
                guard.pending_bytes = 0;
                guard.last_emit = Instant::now();
                guard.accumulated_text.snapshot()
            });
            (reasoning, text)
        };
        if let Some(reasoning) = reasoning {
            self.emit_reasoning(reasoning).await;
        }
        if let Some(safe_text) = accumulated_text {
            self.inner.safe_text_update(safe_text).await;
        }
    }

    async fn emit_reasoning(&self, reasoning: String) {
        let safe_delta = sanitize_model_visible_text(reasoning);
        if !safe_delta.is_empty() {
            self.inner.safe_reasoning_delta(safe_delta).await;
        }
    }
}

#[async_trait]
impl CompletionStreamSink for ProviderStreamSink {
    async fn tool_call_ready(&self, call: ToolCall) {
        if let Some(bridge) = self.streamed_tool_calls.as_ref() {
            bridge.tool_call_ready(call).await;
        }
    }

    async fn reasoning_delta(&self, delta: String) {
        if delta.is_empty() || !self.inner.accepts_safe_text_updates() {
            return;
        }
        let ready = {
            let mut guard = match self.state.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            guard.pending_reasoning.push_str(&delta);
            guard.take_reasoning(false)
        };
        if let Some(reasoning) = ready {
            self.emit_reasoning(reasoning).await;
        }
    }

    async fn text_delta(&self, delta: String) {
        if delta.is_empty() || !self.inner.accepts_safe_text_updates() {
            return;
        }
        // One critical section: drain buffered reasoning and fold the delta
        // into the accumulated text, then emit outside the lock.
        let (pending_reasoning, pending_text) = {
            let mut guard = match self.state.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            // The answer started: whatever thinking is still buffered goes first.
            let pending_reasoning = guard.take_reasoning(true);
            let is_first_delta_after_replacement =
                self.replace_on_next_delta.swap(false, Ordering::SeqCst);
            if is_first_delta_after_replacement {
                guard.accumulated_text.clear();
                guard.pending_deltas = 0;
                guard.pending_bytes = 0;
            }
            guard.accumulated_text.push_delta(&delta);
            guard.pending_deltas = guard.pending_deltas.saturating_add(1);
            guard.pending_bytes = guard.pending_bytes.saturating_add(delta.len());
            // The first delta of a retry/failover replacement must emit
            // immediately, bypassing the coalescing window: the UI is still
            // showing the previous (failed) attempt's stale text, and
            // buffering the swap for up to 64 deltas / 2 KiB / 33 ms would
            // leave that stale text visible for the whole window.
            let should_emit = is_first_delta_after_replacement
                || guard.pending_deltas >= STREAM_COALESCE_MAX_DELTAS
                || guard.pending_bytes >= STREAM_COALESCE_MAX_BYTES
                || guard.last_emit.elapsed() >= STREAM_COALESCE_MAX_INTERVAL;
            let pending_text = if should_emit {
                guard.pending_deltas = 0;
                guard.pending_bytes = 0;
                guard.last_emit = Instant::now();
                Some(guard.accumulated_text.snapshot())
            } else {
                None
            };
            (pending_reasoning, pending_text)
        };
        if let Some(reasoning) = pending_reasoning {
            self.emit_reasoning(reasoning).await;
        }
        if let Some(safe_text) = pending_text {
            self.inner.safe_text_update(safe_text).await;
        }
    }

    fn text_is_visible(&self) -> bool {
        self.inner.accepts_safe_text_updates()
    }

    fn supports_text_replacement(&self) -> bool {
        true
    }

    async fn replace_on_next_text_delta(&self) {
        if self.inner.accepts_safe_text_updates() {
            self.replace_on_next_delta.store(true, Ordering::SeqCst);
        }
    }

    async fn finish_text_replacement(&self) {
        if !self.inner.accepts_safe_text_updates() {
            return;
        }
        if !self.replace_on_next_delta.swap(false, Ordering::SeqCst) {
            return;
        }
        {
            let mut guard = match self.state.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            guard.accumulated_text.clear();
            guard.pending_deltas = 0;
            guard.pending_bytes = 0;
            guard.last_emit = Instant::now();
        }
        self.inner.safe_text_update(String::new()).await;
    }
}

#[tracing::instrument(
    level = "debug",
    skip(provider, completion, capabilities, stream_sink, request_context, cache_scope),
    fields(
        provider_id = %request_context.replay_identity.provider_id,
        provider_model_id = %request_context.replay_identity.provider_model_id,
        provider_turn_scope = provider_turn_scope.as_deref().unwrap_or("model_call=unknown"),
    )
)]
async fn complete_model_request<P>(
    provider: &P,
    mut completion: CompletionRequest,
    capabilities: Option<Arc<dyn ironclaw_loop_contracts::LoopCapabilityPort>>,
    provider_turn_scope: Option<String>,
    stream_sink: Option<Arc<dyn HostManagedModelStreamSink>>,
    request_context: ProviderRequestContext,
    cache_scope: Option<PromptCacheCallScope>,
) -> Result<HostManagedModelResponse, HostManagedModelError>
where
    P: LlmProvider + ?Sized,
{
    let ProviderRequestContext {
        replay_identity,
        next_fallback_index,
        tool_choice,
        warm_prefix_capture,
        streamed_call_observer,
    } = request_context;
    // A forced tool choice or a native response format is not the shape of
    // an ordinary live turn; such a request must never seed a fork.
    let warm_prefix_capture = warm_prefix_capture
        .filter(|_| tool_choice.is_none() && completion.response_format.is_none());
    let redaction_started_at = Instant::now();
    let redaction_count = redact_completion_request(&mut completion);
    if tracing::enabled!(target: CONTEXT_SHADOW_TARGET, tracing::Level::DEBUG) {
        debug!(
            target: CONTEXT_SHADOW_TARGET,
            message_count = completion.messages.len(),
            redaction_count,
            elapsed_micros = redaction_started_at.elapsed().as_micros(),
            "reborn provider-bound message redaction shadow measurement"
        );
    }
    if redaction_count > 0 {
        debug!(
            redaction_count,
            "reborn model gateway redacted provider-bound message content"
        );
    }
    let system_prompt_hash = system_prompt_cache_signature(&completion.messages);
    if let Some(capabilities) = capabilities {
        let tool_definitions = capabilities
            .tool_definitions()
            .map_err(map_capability_host_error)?;
        if tracing::enabled!(tracing::Level::DEBUG) {
            let tool_name_sample = tool_definitions
                .iter()
                .take(20)
                .map(|definition| definition.name.as_str())
                .collect::<Vec<_>>();
            debug!(
                tool_definition_count = tool_definitions.len(),
                tool_name_sample = ?tool_name_sample,
                "reborn model gateway resolved provider tool definitions"
            );
        }
        if tracing::enabled!(target: CONTEXT_SHADOW_TARGET, tracing::Level::DEBUG) {
            let est_tool_schema_tokens = estimate_tool_schema_tokens(&tool_definitions);
            debug!(
                target: CONTEXT_SHADOW_TARGET,
                tool_definition_count = tool_definitions.len(),
                est_tool_schema_tokens,
                "reborn tool surface shadow measurement"
            );
        }
        if !tool_definitions.is_empty() {
            // A strategy-forced tool choice must name a capability on the
            // visible tool surface; resolving through the definitions keeps
            // capability→provider-name mapping in one place and rejects a
            // forced capability the model could not actually call.
            let forced_provider_tool_name = match tool_choice.as_ref() {
                Some(ironclaw_loop_contracts::LoopModelToolChoice::ForcedCapability {
                    capability_id,
                }) => Some(
                    tool_definitions
                        .iter()
                        .find(|definition| &definition.capability_id == capability_id)
                        .map(|definition| definition.name.as_str().to_string())
                        .ok_or_else(|| {
                            HostManagedModelError::safe(
                                HostManagedModelErrorKind::InvalidRequest,
                                "forced tool choice is not on the visible tool surface",
                            )
                        })?,
                ),
                None => None,
            };
            let tool_redaction_started_at = Instant::now();
            let prepared = prepare_redacted_tool_surface(tool_definitions);
            let tool_redaction_count = prepared.redaction_count;
            let recovery_tool_names = prepared.recovery_tool_names;
            let advertised_tool_names = prepared.advertised_tool_names;
            let llm_tool_definitions = prepared.llm_tool_definitions;
            let tool_definitions_hash = prepared.tool_definitions_hash;
            if tracing::enabled!(target: CONTEXT_SHADOW_TARGET, tracing::Level::DEBUG) {
                debug!(
                    target: CONTEXT_SHADOW_TARGET,
                    tool_definition_count = llm_tool_definitions.len(),
                    redaction_count = tool_redaction_count,
                    elapsed_micros = tool_redaction_started_at.elapsed().as_micros(),
                    "reborn provider-bound tool redaction shadow measurement"
                );
            }
            if tool_redaction_count > 0 {
                debug!(
                    redaction_count = tool_redaction_count,
                    "reborn model gateway redacted provider-bound tool metadata"
                );
            }
            let mut tool_request =
                ToolCompletionRequest::from_completion_request(completion, llm_tool_definitions);
            tool_request.tool_choice = forced_provider_tool_name;
            debug!("reborn model gateway dispatching tool-capable provider request");
            let provider_started_at = live_latency_started_at();
            let streamed_tool_calls = streamed_call_observer.map(|observer| {
                StreamedToolCallBridge::new(
                    Arc::clone(&capabilities),
                    observer,
                    advertised_tool_names.clone(),
                    provider_turn_scope
                        .as_deref()
                        .unwrap_or("model_call=unknown")
                        .to_string(),
                    replay_identity.clone(),
                )
            });
            // A streamed-call observer needs provider streaming even when no
            // text consumer is attached.
            let provider_stream_sink = match (stream_sink.as_ref(), streamed_tool_calls) {
                (None, None) => None,
                (sink, bridge) => {
                    let inner = sink.map_or_else(
                        || Arc::new(StreamedCallsOnlySink) as Arc<dyn HostManagedModelStreamSink>,
                        Arc::clone,
                    );
                    Some(Arc::new(
                        ProviderStreamSink::new(inner).with_streamed_tool_calls(bridge),
                    ))
                }
            };
            let completion_result =
                if let Some(provider_stream_sink) = provider_stream_sink.as_ref() {
                    provider_stream_sink
                        .drive(provider.complete_with_tools_streaming(
                            tool_request.clone(),
                            Arc::clone(provider_stream_sink) as Arc<dyn CompletionStreamSink>,
                        ))
                        .await
                } else {
                    provider.complete_with_tools(tool_request.clone()).await
                };
            // Unconditional flush regardless of Ok/Err: the pre-coalescing
            // sink emitted the full accumulated text on every delta, so the
            // final in-flight text must still reach the sink even if the
            // last few deltas hadn't crossed a coalescing threshold.
            if let Some(provider_stream_sink) = provider_stream_sink.as_ref() {
                provider_stream_sink.flush().await;
            }
            let response = match completion_result {
                Ok(response) => {
                    trace_model_latency_ok(
                        "provider_complete_with_tools",
                        &replay_identity,
                        provider_turn_scope.as_deref(),
                        provider_started_at,
                    );
                    if let Some(capture) = warm_prefix_capture.as_ref() {
                        capture.record_tool_request(&tool_request);
                    }
                    response
                }
                Err(error) => {
                    trace_model_latency_error(
                        "provider_complete_with_tools",
                        &replay_identity,
                        provider_turn_scope.as_deref(),
                        provider_started_at,
                        &error,
                    );
                    return Err(map_provider_completion_error(error, next_fallback_index));
                }
            };
            if let Some(scope) = cache_scope.as_ref() {
                scope.record(
                    ModelCallCacheUsage::from_tool_response(&response),
                    tool_definitions_hash,
                    system_prompt_hash,
                );
            }
            let response =
                recover_textual_tool_calls_from_tool_response(response, &recovery_tool_names)?;
            let host_response_started_at = live_latency_started_at();
            match tool_response_to_host(
                response,
                Arc::clone(&capabilities),
                &advertised_tool_names,
                provider_turn_scope
                    .as_deref()
                    .unwrap_or("model_call=unknown"),
                &replay_identity,
            )
            .await
            {
                Ok(response) => {
                    trace_model_latency_ok(
                        "tool_response_to_host",
                        &replay_identity,
                        provider_turn_scope.as_deref(),
                        host_response_started_at,
                    );
                    return Ok(response);
                }
                Err(ToolResponseRejection {
                    error,
                    response: Some(response),
                }) if is_repairable_provider_tool_output_error(&error) => {
                    let response = *response;
                    trace_model_latency_error(
                        "tool_response_to_host",
                        &replay_identity,
                        provider_turn_scope.as_deref(),
                        host_response_started_at,
                        &error,
                    );
                    debug!(
                        safe_summary = error.safe_summary.as_str(),
                        "reborn model gateway retrying after repairable provider tool output"
                    );
                    let mut repair_request = tool_request;
                    repair_request
                        .messages
                        .extend(provider_tool_repair_messages(
                            &response,
                            error.safe_summary.as_str(),
                        ));
                    let repair_redaction_count =
                        redact_tool_completion_request(&mut repair_request);
                    if repair_redaction_count > 0 {
                        debug!(
                            redaction_count = repair_redaction_count,
                            "reborn model gateway redacted provider-bound repair content"
                        );
                    }
                    let rejected_response = response;
                    let retry_started_at = live_latency_started_at();
                    let response = match provider.complete_with_tools(repair_request).await {
                        Ok(response) => {
                            trace_model_latency_ok(
                                "provider_complete_with_tools_repair",
                                &replay_identity,
                                provider_turn_scope.as_deref(),
                                retry_started_at,
                            );
                            response
                        }
                        Err(error) => {
                            trace_model_latency_error(
                                "provider_complete_with_tools_repair",
                                &replay_identity,
                                provider_turn_scope.as_deref(),
                                retry_started_at,
                                &error,
                            );
                            return Err(map_provider_completion_error(error, next_fallback_index));
                        }
                    };
                    if let Some(scope) = cache_scope.as_ref() {
                        scope.record(
                            ModelCallCacheUsage::from_tool_response(&response),
                            tool_definitions_hash,
                            system_prompt_hash,
                        );
                    }
                    let mut response = recover_textual_tool_calls_from_tool_response(
                        response,
                        &recovery_tool_names,
                    )?;
                    accumulate_tool_response_usage(&mut response, &rejected_response);
                    let repair_host_started_at = live_latency_started_at();
                    let result = tool_response_to_host(
                        response,
                        capabilities,
                        &advertised_tool_names,
                        provider_turn_scope
                            .as_deref()
                            .unwrap_or("model_call=unknown"),
                        &replay_identity,
                    )
                    .await;
                    match &result {
                        Ok(_) => trace_model_latency_ok(
                            "tool_response_to_host_repair",
                            &replay_identity,
                            provider_turn_scope.as_deref(),
                            repair_host_started_at,
                        ),
                        Err(rejection) => trace_model_latency_error(
                            "tool_response_to_host_repair",
                            &replay_identity,
                            provider_turn_scope.as_deref(),
                            repair_host_started_at,
                            &rejection.error,
                        ),
                    }
                    return result.map_err(|rejection| rejection.error);
                }
                Err(ToolResponseRejection { error, .. }) => {
                    trace_model_latency_error(
                        "tool_response_to_host",
                        &replay_identity,
                        provider_turn_scope.as_deref(),
                        host_response_started_at,
                        &error,
                    );
                    return Err(error);
                }
            }
        }
        debug!(
            "reborn model gateway falling back to text-only provider request because no provider tool definitions were available"
        );
    } else {
        debug!(
            "reborn model gateway dispatching text-only provider request because no capability port was supplied"
        );
    }

    if tool_choice.is_some() {
        // Reaching the text-only path with a forced tool choice means the
        // caller constrained a call that has no tool surface at all.
        return Err(HostManagedModelError::safe(
            HostManagedModelErrorKind::InvalidRequest,
            "forced tool choice requires a tool-capable model call",
        ));
    }

    let recorded_completion = warm_prefix_capture
        .as_ref()
        .map(|capture| (capture, completion.clone()));
    let provider_started_at = live_latency_started_at();
    let provider_stream_sink = stream_sink
        .as_ref()
        .map(|sink| Arc::new(ProviderStreamSink::new(Arc::clone(sink))));
    let completion_result = if let Some(provider_stream_sink) = provider_stream_sink.as_ref() {
        provider_stream_sink
            .drive(provider.complete_streaming(
                completion,
                Arc::clone(provider_stream_sink) as Arc<dyn CompletionStreamSink>,
            ))
            .await
    } else {
        provider.complete(completion).await
    };
    // Unconditional flush regardless of Ok/Err: see the tool-streaming call
    // site above for why this must run even on the error path.
    if let Some(provider_stream_sink) = provider_stream_sink.as_ref() {
        provider_stream_sink.flush().await;
    }
    let response = match completion_result {
        Ok(response) => {
            trace_model_latency_ok(
                "provider_complete",
                &replay_identity,
                provider_turn_scope.as_deref(),
                provider_started_at,
            );
            if let Some((capture, completion)) = recorded_completion {
                capture.record_completion(completion);
            }
            response
        }
        Err(error) => {
            trace_model_latency_error(
                "provider_complete",
                &replay_identity,
                provider_turn_scope.as_deref(),
                provider_started_at,
                &error,
            );
            return Err(map_provider_completion_error(error, next_fallback_index));
        }
    };
    if let Some(scope) = cache_scope.as_ref() {
        scope.record(
            ModelCallCacheUsage::from_completion_response(&response),
            tool_definitions_cache_signature(&[]),
            system_prompt_hash,
        );
    }
    debug!(
        finish_reason = ?response.finish_reason,
        content_bytes = response.content.len(),
        "reborn model gateway received text-only provider response"
    );
    response_to_host_reply(response)
}

fn accumulate_tool_response_usage(
    response: &mut ToolCompletionResponse,
    additional: &ToolCompletionResponse,
) {
    response.input_tokens = response
        .input_tokens
        .saturating_add(additional.input_tokens);
    response.output_tokens = response
        .output_tokens
        .saturating_add(additional.output_tokens);
    response.cache_read_input_tokens = response
        .cache_read_input_tokens
        .saturating_add(additional.cache_read_input_tokens);
    response.cache_creation_input_tokens = response
        .cache_creation_input_tokens
        .saturating_add(additional.cache_creation_input_tokens);
}

fn recover_textual_tool_calls_from_tool_response(
    response: ToolCompletionResponse,
    tool_names: &[String],
) -> Result<ToolCompletionResponse, HostManagedModelError> {
    if !response.tool_calls.is_empty() || response.finish_reason == FinishReason::Length {
        return Ok(response);
    }
    let Some(content) = response.content.as_deref() else {
        return Ok(response);
    };
    let recovered_tool_calls = recover_codex_text_tool_calls_from_tool_names(content, tool_names);
    if recovered_tool_calls.is_empty() {
        if contains_codex_text_tool_call_syntax(content) {
            debug!("reborn model gateway rejected unrecovered textual provider tool-call syntax");
            return Err(HostManagedModelError::safe(
                HostManagedModelErrorKind::InvalidOutput,
                InvalidOutputReason::TextualToolCallSyntax.safe_summary(),
            ));
        }
        return Ok(response);
    }

    debug!(
        recovered_tool_call_count = recovered_tool_calls.len(),
        "reborn model gateway recovered capability calls from textual provider response"
    );
    Ok(ToolCompletionResponse {
        content: Some(clean_response(content)),
        tool_calls: recovered_tool_calls,
        input_tokens: response.input_tokens,
        output_tokens: response.output_tokens,
        finish_reason: FinishReason::ToolUse,
        cache_read_input_tokens: response.cache_read_input_tokens,
        cache_creation_input_tokens: response.cache_creation_input_tokens,
        reasoning: response.reasoning,
        reasoning_details: response.reasoning_details,
    })
}

#[derive(Clone)]
struct PreparedToolSurface {
    llm_tool_definitions: Vec<ToolDefinition>,
    recovery_tool_names: Vec<String>,
    advertised_tool_names: HashSet<ProviderToolName>,
    tool_definitions_hash: u64,
    redaction_count: usize,
}

const TOOL_SURFACE_REDACTION_CACHE_CAP: usize = 8;

/// Convert and redact a visible provider tool surface, memoizing recent exact
/// tool-definition lists so multi-iteration agent turns skip re-running
/// leak-detector regexes over every tool JSON schema on iterations 2..N.
type ToolSurfaceCacheEntry = (Vec<ProviderToolDefinition>, PreparedToolSurface);

fn prepare_redacted_tool_surface(
    tool_definitions: Vec<ProviderToolDefinition>,
) -> PreparedToolSurface {
    static CACHE: std::sync::OnceLock<Mutex<VecDeque<ToolSurfaceCacheEntry>>> =
        std::sync::OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(VecDeque::new()));
    {
        let mut guard = cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(pos) = guard.iter().position(|(key, _)| *key == tool_definitions)
            && let Some(entry) = guard.remove(pos)
        {
            let prepared = entry.1.clone();
            guard.push_back(entry);
            return prepared;
        }
    }

    let key = tool_definitions.clone();
    let mut recovery_tool_names = Vec::with_capacity(tool_definitions.len());
    let mut advertised_tool_names = HashSet::with_capacity(tool_definitions.len());
    let mut llm_tool_definitions = tool_definitions
        .into_iter()
        .map(|definition| {
            recovery_tool_names.push(definition.name.as_str().to_string());
            advertised_tool_names.insert(definition.name.clone());
            provider_tool_definition_to_llm(definition)
        })
        .collect::<Vec<_>>();
    let redaction_count = redact_tool_definitions(&mut llm_tool_definitions);
    let tool_definitions_hash = tool_definitions_cache_signature(&recovery_tool_names);
    let prepared = PreparedToolSurface {
        llm_tool_definitions,
        recovery_tool_names,
        advertised_tool_names,
        tool_definitions_hash,
        redaction_count,
    };

    let mut guard = cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(pos) = guard.iter().position(|(existing, _)| *existing == key) {
        guard.remove(pos);
    }
    while guard.len() >= TOOL_SURFACE_REDACTION_CACHE_CAP {
        guard.pop_front();
    }
    guard.push_back((key, prepared.clone()));
    prepared
}

fn provider_tool_definition_to_llm(definition: ProviderToolDefinition) -> ToolDefinition {
    ToolDefinition {
        name: definition.name.into_string(),
        description: definition.description,
        parameters: definition.parameters,
    }
}

fn estimate_tool_schema_tokens(definitions: &[ProviderToolDefinition]) -> u32 {
    definitions.iter().fold(0_u32, |total, definition| {
        let schema = serde_json::json!({
            "name": definition.name.as_str(),
            "description": definition.description.as_str(),
            "parameters": &definition.parameters,
        });
        total.saturating_add(
            crate::estimate_tokens_from_chars(&schema.to_string()).saturating_as_u32(),
        )
    })
}

/// A provider response the host could not turn into a loop response.
///
/// `response` is the untouched provider response when the rejection happened
/// while classifying its tool calls, so the caller can build a repair prompt
/// from it.
struct ToolResponseRejection {
    error: HostManagedModelError,
    response: Option<Box<ToolCompletionResponse>>,
}

impl From<HostManagedModelError> for ToolResponseRejection {
    fn from(error: HostManagedModelError) -> Self {
        Self {
            error,
            response: None,
        }
    }
}

#[tracing::instrument(
    level = "debug",
    skip(response, capabilities, advertised_tool_names, replay_identity),
    fields(
        provider_id = %replay_identity.provider_id,
        provider_model_id = %replay_identity.provider_model_id,
        provider_turn_scope,
    )
)]
async fn tool_response_to_host(
    response: ToolCompletionResponse,
    capabilities: Arc<dyn ironclaw_loop_contracts::LoopCapabilityPort>,
    advertised_tool_names: &HashSet<ProviderToolName>,
    provider_turn_scope: &str,
    replay_identity: &ProviderReplayIdentity,
) -> Result<HostManagedModelResponse, ToolResponseRejection> {
    if tracing::enabled!(tracing::Level::DEBUG) {
        let tool_call_name_sample = response
            .tool_calls
            .iter()
            .take(20)
            .map(|tool_call| tool_call.name.as_str())
            .collect::<Vec<_>>();
        debug!(
            finish_reason = ?response.finish_reason,
            tool_call_count = response.tool_calls.len(),
            tool_call_name_sample = ?tool_call_name_sample,
            content_bytes = response.content.as_ref().map(|content| content.len()).unwrap_or(0),
            "reborn model gateway received tool-capable provider response"
        );
    }
    if !response.tool_calls.is_empty()
        && matches!(
            response.finish_reason,
            FinishReason::ToolUse | FinishReason::Stop
        )
    {
        let reject = |error, response: ToolCompletionResponse| ToolResponseRejection {
            error,
            response: Some(Box::new(response)),
        };
        let mut candidates = Vec::with_capacity(response.tool_calls.len());
        // Anchored on the first call, so a call announced while the response
        // still streamed (`streamed_tool_calls`) derives this same id.
        let provider_turn_id = provider_turn_id(provider_turn_scope, &response.tool_calls[0]);
        let response_text = replayable_response_text(response.content.as_deref());
        let provider_calls = match response
            .tool_calls
            .iter()
            .map(|tool_call| {
                provider_tool_call_from_llm(
                    tool_call.clone(),
                    response.reasoning.clone(),
                    response_text.clone(),
                    provider_turn_id.clone(),
                    replay_identity,
                )
            })
            .collect::<Result<Vec<_>, HostManagedModelError>>()
        {
            Ok(provider_calls) => provider_calls,
            Err(error) => return Err(reject(error, response)),
        };
        if !provider_calls_are_advertised_or_resolvable(
            advertised_tool_names,
            capabilities.as_ref(),
            &provider_calls,
        ) {
            return Err(reject(
                HostManagedModelError::safe(
                    HostManagedModelErrorKind::InvalidOutput,
                    InvalidOutputReason::OutsideCapabilitySurface.safe_summary(),
                ),
                response,
            ));
        }
        for provider_call in &provider_calls {
            if let Err(error) = capabilities.validate_provider_tool_call(provider_call) {
                // Fail loud: this rejection otherwise discards the whole response
                // (budget released, no dispatch) and the run eventually fails with
                // no trace of which call or why. Log before mapping/propagating.
                debug!(
                    tool_name = provider_call.name.as_str(),
                    provider_call_id = provider_call.id.as_str(),
                    error_kind = ?error.kind,
                    // The safe_summary is layer-distinct ("outside the
                    // model-visible capability view" = visible filter, "targets a
                    // disabled capability" = deny filter, etc.), so it names which
                    // port in the chain rejected the call.
                    reason = error.safe_summary.as_str(),
                    "reborn model gateway rejected provider tool call during validation"
                );
                return Err(reject(map_provider_tool_output_error(error), response));
            }
        }
        for provider_call in provider_calls {
            let rejected_tool_name = provider_call.name.clone();
            let rejected_provider_call_id = provider_call.id.clone();
            match capabilities
                .register_provider_tool_call(RegisterProviderToolCallRequest::new(provider_call))
                .await
            {
                Ok(candidate) => candidates.push(candidate),
                Err(error) => {
                    debug!(
                        tool_name = rejected_tool_name.as_str(),
                        provider_call_id = rejected_provider_call_id.as_str(),
                        error_kind = ?error.kind,
                        reason = error.safe_summary.as_str(),
                        "reborn model gateway rejected provider tool call during registration"
                    );
                    return Err(reject(map_provider_tool_output_error(error), response));
                }
            }
        }
        debug!(
            capability_call_count = candidates.len(),
            "reborn model gateway classified provider response as capability calls"
        );
        return Ok(HostManagedModelResponse::capability_calls_with_reasoning(
            candidates,
            response.content.unwrap_or_default(),
            response.reasoning,
        )
        .with_usage(LoopModelUsage {
            input_tokens: response.input_tokens,
            output_tokens: response.output_tokens,
            cache_read_input_tokens: response.cache_read_input_tokens,
            cache_creation_input_tokens: response.cache_creation_input_tokens,
            // Tool completions are never served from the response cache.
            usage_source: ModelUsageSource::Provider,
        }));
    }

    assistant_reply_from_tool_response(response).map_err(ToolResponseRejection::from)
}

fn assistant_reply_from_tool_response(
    response: ToolCompletionResponse,
) -> Result<HostManagedModelResponse, HostManagedModelError> {
    match response.finish_reason {
        FinishReason::Stop => {
            let content = clean_response(&response.content.unwrap_or_default());
            let reasoning = response.reasoning.filter(|value| !value.trim().is_empty());
            if content.trim().is_empty() && reasoning.is_none() {
                return Err(HostManagedModelError::safe(
                    HostManagedModelErrorKind::InvalidOutput,
                    InvalidOutputReason::EmptyAssistantResponse.safe_summary(),
                ));
            }
            debug!(
                content_bytes = content.len(),
                "reborn model gateway classified tool-capable provider response as assistant reply"
            );
            Ok(
                HostManagedModelResponse::assistant_reply_with_reasoning(content, reasoning)
                    .with_usage(LoopModelUsage {
                        input_tokens: response.input_tokens,
                        output_tokens: response.output_tokens,
                        cache_read_input_tokens: response.cache_read_input_tokens,
                        cache_creation_input_tokens: response.cache_creation_input_tokens,
                        // Tool completions are never served from the response cache.
                        usage_source: ModelUsageSource::Provider,
                    }),
            )
        }
        FinishReason::Length => Err(HostManagedModelError::safe(
            HostManagedModelErrorKind::OutputTruncated,
            "model response was truncated before completion",
        )
        .with_usage(LoopModelUsage {
            input_tokens: response.input_tokens,
            output_tokens: response.output_tokens,
            cache_read_input_tokens: response.cache_read_input_tokens,
            cache_creation_input_tokens: response.cache_creation_input_tokens,
            // Tool completions are never served from the response cache.
            usage_source: ModelUsageSource::Provider,
        })),
        FinishReason::ContentFilter => Err(HostManagedModelError::safe(
            HostManagedModelErrorKind::ContentFiltered,
            "model response was blocked by provider policy",
        )),
        FinishReason::ToolUse => Err(HostManagedModelError::safe(
            HostManagedModelErrorKind::InvalidOutput,
            InvalidOutputReason::ToolUseFinishWithoutToolCalls.safe_summary(),
        )),
        FinishReason::Unknown => Err(HostManagedModelError::safe(
            HostManagedModelErrorKind::Unavailable,
            "model response did not complete cleanly",
        )),
    }
}

fn provider_calls_are_advertised_or_resolvable(
    advertised_tool_names: &HashSet<ProviderToolName>,
    capabilities: &dyn ironclaw_loop_contracts::LoopCapabilityPort,
    provider_calls: &[ProviderToolCall],
) -> bool {
    for provider_call in provider_calls {
        if advertised_tool_names.contains(&provider_call.name) {
            continue;
        }
        match capabilities.provider_tool_call_capability_ids(provider_call) {
            Ok(ids) => {
                debug!(
                    tool_name = provider_call.name.as_str(),
                    provider_capability_id = ids.provider_capability_id.as_str(),
                    "reborn model gateway accepted resolvable unadvertised provider tool call"
                );
            }
            Err(error) => {
                debug!(
                    tool_name = provider_call.name.as_str(),
                    safe_summary = error.safe_summary.as_str(),
                    "reborn model gateway rejected unresolved unadvertised provider tool call"
                );
                return false;
            }
        }
    }
    true
}

/// The assistant text a tool-call response carried, shaped so it always
/// passes provider-metadata validation: sanitized, trimmed, control
/// characters dropped, capped on a char boundary. Text that still fails (a
/// leak-detector hit) is not replayed rather than rejecting the whole batch.
fn replayable_response_text(content: Option<&str>) -> Option<String> {
    let sanitized = sanitize_model_visible_text(content?.to_string());
    let mut text: String = sanitized
        .trim()
        .chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\r' | '\t'))
        .collect();
    if text.is_empty() {
        return None;
    }
    if text.len() > PROVIDER_METADATA_TEXT_MAX_BYTES {
        let mut end = PROVIDER_METADATA_TEXT_MAX_BYTES;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
    match validate_optional_provider_metadata_text(
        Some(&text),
        "provider response text",
        PROVIDER_METADATA_TEXT_MAX_BYTES,
    ) {
        Ok(()) => Some(text),
        Err(error) => {
            debug!(%error, "pre-tool assistant text is not replayable; dropping it from replay");
            None
        }
    }
}

fn provider_tool_call_from_llm(
    tool_call: ToolCall,
    response_reasoning: Option<String>,
    response_text: Option<String>,
    provider_turn_id: String,
    replay_identity: &ProviderReplayIdentity,
) -> Result<ProviderToolCall, HostManagedModelError> {
    if let Some(parse_error) = tool_call.arguments_parse_error.as_deref() {
        let safe_summary = provider_tool_arguments_parse_error_summary(parse_error);
        debug!(
            provider_call_id = tool_call.id.as_str(),
            tool_name = tool_call.name.as_str(),
            safe_summary = safe_summary.as_str(),
            "reborn model gateway rejected malformed provider tool arguments"
        );
        return Err(HostManagedModelError::safe(
            HostManagedModelErrorKind::InvalidOutput,
            safe_summary,
        ));
    }
    let name = ProviderToolName::new(tool_call.name).map_err(|error| {
        debug!(%error, "reborn model gateway rejected invalid provider tool name");
        HostManagedModelError::safe(
            HostManagedModelErrorKind::InvalidOutput,
            InvalidOutputReason::InvalidReturnedToolName.safe_summary(),
        )
    })?;
    Ok(ProviderToolCall {
        provider_id: replay_identity.provider_id.clone(),
        provider_model_id: replay_identity.provider_model_id.clone(),
        turn_id: Some(provider_turn_id),
        id: tool_call.id,
        name,
        arguments: tool_call.arguments,
        response_reasoning,
        response_text,
        reasoning: tool_call.reasoning,
        signature: tool_call.signature,
    })
}

fn provider_tool_arguments_parse_error_summary(parse_error: &str) -> String {
    let summary_line = parse_error.lines().next().unwrap_or(parse_error);
    let sanitized = sanitize_model_visible_text(summary_line.to_string());
    let sanitized = sanitized.trim();
    if sanitized.starts_with(InvalidOutputReason::TOOL_CALL_ARGUMENTS_PARSE_ERROR_PREFIX)
        && LoopSafeSummary::new(sanitized).is_ok()
    {
        sanitized.to_string()
    } else {
        InvalidOutputReason::InvalidToolCallArguments
            .safe_summary()
            .to_string()
    }
}

/// Stable id of one provider response's tool-call turn: the model call's
/// scope plus the response's first tool call. Later calls are deliberately
/// left out — they have not streamed yet when the first one is announced.
fn provider_turn_id(provider_turn_scope: &str, first_tool_call: &ToolCall) -> String {
    let mut stable = String::new();
    stable.push_str(provider_turn_scope);
    stable.push('\0');
    stable.push_str(first_tool_call.id.as_str());
    stable.push('\0');
    stable.push_str(first_tool_call.name.as_str());
    stable.push('\0');
    format!("provider_turn:{}", sha256_hex_prefix(stable.as_bytes(), 32))
}

fn sha256_hex_prefix(input: &[u8], len: usize) -> String {
    let digest = sha256_digest_token(input);
    digest
        .strip_prefix("sha256:")
        .unwrap_or(&digest)
        .chars()
        .take(len)
        .collect()
}

fn response_to_host_reply(
    response: CompletionResponse,
) -> Result<HostManagedModelResponse, HostManagedModelError> {
    let usage = LoopModelUsage {
        input_tokens: response.input_tokens,
        output_tokens: response.output_tokens,
        cache_read_input_tokens: response.cache_read_input_tokens,
        cache_creation_input_tokens: response.cache_creation_input_tokens,
        usage_source: response.usage_source,
    };
    match response.finish_reason {
        FinishReason::Stop => {
            let content = clean_response(&response.content);
            Ok(HostManagedModelResponse::assistant_reply_with_reasoning(
                content,
                response.reasoning,
            )
            .with_usage(usage))
        }
        FinishReason::Length => Err(HostManagedModelError::safe(
            HostManagedModelErrorKind::OutputTruncated,
            "model response was truncated before completion",
        )
        .with_usage(usage)),
        FinishReason::ContentFilter => Err(HostManagedModelError::safe(
            HostManagedModelErrorKind::ContentFiltered,
            "model response was blocked by provider policy",
        )),
        FinishReason::ToolUse => Err(HostManagedModelError::safe(
            HostManagedModelErrorKind::InvalidOutput,
            InvalidOutputReason::UnsupportedToolCallsForTextOnlyLoop.safe_summary(),
        )),
        FinishReason::Unknown => Err(HostManagedModelError::safe(
            HostManagedModelErrorKind::Unavailable,
            "model response did not complete cleanly",
        )),
    }
}

fn map_capability_host_error(error: AgentLoopHostError) -> HostManagedModelError {
    let kind = match error.kind {
        AgentLoopHostErrorKind::CredentialUnavailable => {
            HostManagedModelErrorKind::CredentialUnavailable
        }
        AgentLoopHostErrorKind::Unauthorized | AgentLoopHostErrorKind::PolicyDenied => {
            HostManagedModelErrorKind::PolicyDenied
        }
        AgentLoopHostErrorKind::BudgetExceeded => HostManagedModelErrorKind::BudgetExceeded,
        AgentLoopHostErrorKind::SpendBudgetExceeded => {
            HostManagedModelErrorKind::SpendBudgetExceeded
        }
        AgentLoopHostErrorKind::ContextOverflow => HostManagedModelErrorKind::ContextOverflow,
        AgentLoopHostErrorKind::OutputTruncated => HostManagedModelErrorKind::OutputTruncated,
        AgentLoopHostErrorKind::BudgetApprovalRequired => {
            HostManagedModelErrorKind::BudgetApprovalRequired
        }
        AgentLoopHostErrorKind::BudgetAccountingFailed => {
            HostManagedModelErrorKind::BudgetAccountingFailed
        }
        AgentLoopHostErrorKind::ContentFiltered => HostManagedModelErrorKind::ContentFiltered,
        AgentLoopHostErrorKind::RateLimited => HostManagedModelErrorKind::RateLimited,
        AgentLoopHostErrorKind::Cancelled => HostManagedModelErrorKind::Cancelled,
        AgentLoopHostErrorKind::StaleSurface => HostManagedModelErrorKind::StaleRequest,
        AgentLoopHostErrorKind::Invalid
        | AgentLoopHostErrorKind::InvalidInvocation
        | AgentLoopHostErrorKind::ScopeMismatch => HostManagedModelErrorKind::InvalidRequest,
        AgentLoopHostErrorKind::Unavailable
        | AgentLoopHostErrorKind::InvalidOutput
        | AgentLoopHostErrorKind::CheckpointRejected
        | AgentLoopHostErrorKind::TranscriptWriteFailed
        | AgentLoopHostErrorKind::Internal => HostManagedModelErrorKind::Unavailable,
    };
    let mut converted = HostManagedModelError::safe(kind, error.safe_summary);
    if let Some(reason_kind) = error.reason_kind {
        converted = converted.with_reason_kind(reason_kind);
    }
    if let Some(gate_ref) = error.gate_ref {
        converted = converted.with_gate_ref(gate_ref);
    }
    if let Some(detail) = error.detail {
        converted = converted.with_detail(detail);
    }
    converted
}

fn map_provider_tool_output_error(error: AgentLoopHostError) -> HostManagedModelError {
    match error.kind {
        AgentLoopHostErrorKind::Invalid
        | AgentLoopHostErrorKind::InvalidInvocation
        | AgentLoopHostErrorKind::InvalidOutput => {
            let mut converted = HostManagedModelError::safe(
                HostManagedModelErrorKind::InvalidOutput,
                error.safe_summary,
            );
            if let Some(detail) = error.detail {
                converted = converted.with_detail(detail);
            }
            converted
        }
        _ => map_capability_host_error(error),
    }
}

fn is_repairable_provider_tool_output_error(error: &HostManagedModelError) -> bool {
    error.kind == HostManagedModelErrorKind::InvalidOutput
        && (is_provider_arguments_too_large_summary(&error.safe_summary)
            || is_provider_tool_arguments_parse_error_summary(&error.safe_summary)
            || error.safe_summary == InvalidOutputReason::OutsideCapabilitySurface.safe_summary())
}

fn is_provider_tool_arguments_parse_error_summary(safe_summary: &str) -> bool {
    safe_summary.starts_with(InvalidOutputReason::TOOL_CALL_ARGUMENTS_PARSE_ERROR_PREFIX)
        || safe_summary == InvalidOutputReason::InvalidToolCallArguments.safe_summary()
}

fn provider_tool_repair_messages(
    response: &ToolCompletionResponse,
    safe_summary: &str,
) -> Vec<ChatMessage> {
    if response.tool_calls.is_empty() {
        return Vec::new();
    }

    let assistant = ChatMessage::assistant_with_tool_calls(
        response.content.clone(),
        response
            .tool_calls
            .iter()
            .map(provider_tool_call_for_repair)
            .collect(),
    )
    .with_reasoning_details(response.reasoning_details.clone())
    .with_reasoning(response.reasoning.clone());
    std::iter::once(assistant)
        .chain(response.tool_calls.iter().map(|tool_call| {
            ChatMessage::tool_result(
                tool_call.id.clone(),
                tool_call.name.clone(),
                provider_tool_repair_result_content(tool_call, safe_summary),
            )
        }))
        .collect()
}

fn provider_tool_repair_result_content(tool_call: &ToolCall, safe_summary: &str) -> String {
    let mut content = format!("Tool call batch rejected by host: {safe_summary}.");
    if let Some(parse_error) = tool_call.arguments_parse_error.as_deref() {
        content.push_str("\n\nMalformed tool-call argument details for this rejected call:\n");
        content.push_str(parse_error);
    }
    content.push_str(
        "\n\nNone of this response's tool calls were executed. Retry with an available capability and valid arguments, or answer directly without the rejected tool.",
    );
    content
}

fn provider_tool_call_for_repair(tool_call: &ToolCall) -> ToolCall {
    let arguments = if tool_call.arguments_parse_error.is_some() {
        serde_json::json!({
            "error": PROVIDER_TOOL_ARGUMENTS_INVALID_MARKER,
        })
    } else if provider_arguments_exceed_max_bytes(&tool_call.arguments) {
        serde_json::json!({
            "error": PROVIDER_TOOL_ARGUMENTS_OMITTED_MARKER,
        })
    } else {
        tool_call.arguments.clone()
    };

    ToolCall {
        id: tool_call.id.clone(),
        name: tool_call.name.clone(),
        arguments,
        reasoning: tool_call.reasoning.clone(),
        signature: tool_call.signature.clone(),
        arguments_parse_error: None,
    }
}

/// Encode raw image bytes as a base64 `data:` URL a vision model can read
/// inline. The model port carries undecorated bytes; this provider-format
/// concern lives at the gateway boundary.
fn image_data_url(mime_type: &str, bytes: &[u8]) -> String {
    use base64::Engine;
    format!(
        "data:{};base64,{}",
        mime_type,
        base64::engine::general_purpose::STANDARD.encode(bytes)
    )
}

/// Env flag gating [`collapse_repeated_failure_observations`].
///
/// Defaults **off**: unset / empty / unrecognized leaves the replayed context
/// byte-identical to the pre-feature path. An operator opts in with `on`, `1`,
/// or `true`. Kept as a separate knob from `REBORN_TOOL_DISCLOSURE` because this
/// context-dedup pass runs in the shared `convert_messages` path independently of
/// tool disclosure.
pub const REBORN_COLLAPSE_REPEATED_FAILURES_ENV: &str = "REBORN_COLLAPSE_REPEATED_FAILURES";

fn collapse_repeated_failures_enabled() -> bool {
    collapse_repeated_failures_from_raw(std::env::var(REBORN_COLLAPSE_REPEATED_FAILURES_ENV).ok())
}

/// Pure resolution of the collapse flag from a raw env value, so the default-off
/// contract is testable without mutating process env.
fn collapse_repeated_failures_from_raw(raw: Option<impl AsRef<str>>) -> bool {
    match raw {
        Some(value) => {
            let value = value.as_ref().trim();
            value.eq_ignore_ascii_case("on")
                || value.eq_ignore_ascii_case("1")
                || value.eq_ignore_ascii_case("true")
        }
        None => false,
    }
}

/// Collapse runs of identical *error* tool observations in the replayed context.
///
/// A model that repeats the same failing call accumulates byte-for-byte identical
/// error observations — one per attempt — and every one is replayed into every
/// later prompt. That both bloats context and drowns the model in copies of its
/// own failure so it cannot tell it is looping. Keep the FIRST and LAST occurrence
/// of each identical error intact (first for original detail, last because it is
/// most recent and carries any repair hints) and replace the ones in between with
/// a compact marker. Nothing is dropped — every tool-result message stays, so
/// provider tool-call/result pairing is preserved; only the observation *content*
/// of interior duplicates shrinks. Success observations and a lone repeat are
/// never touched (the 3+ threshold leaves the first/last-only case alone).
fn collapse_repeated_failure_observations(messages: &mut [HostManagedModelMessage]) {
    let mut occurrences: std::collections::HashMap<String, Vec<usize>> =
        std::collections::HashMap::new();
    for (index, message) in messages.iter().enumerate() {
        if let Some(HostManagedToolResultContent::Reference { envelope }) =
            message.tool_result_content.as_ref()
            && let Some(fingerprint) = envelope.error_observation_fingerprint()
        {
            occurrences.entry(fingerprint).or_default().push(index);
        }
    }
    for indices in occurrences.values() {
        if indices.len() < 3 {
            continue;
        }
        for &index in &indices[1..indices.len() - 1] {
            if let Some(HostManagedToolResultContent::Reference { envelope }) =
                messages[index].tool_result_content.as_mut()
            {
                envelope.collapse_to_repeated_error_marker();
            }
        }
    }
}

/// `native_tool_images`: the provider takes images inside a tool result;
/// otherwise a tool result's picture follows the tool results as a user image.
#[cfg(test)]
fn convert_messages(
    messages: Vec<HostManagedModelMessage>,
    replay_identity: &ProviderReplayIdentity,
    native_tool_images: bool,
) -> Result<Vec<ChatMessage>, HostManagedModelError> {
    convert_messages_with_boundaries(messages, replay_identity, native_tool_images)
        .map(|(converted, _)| converted)
}

/// [`convert_messages`], plus where each host message ends in the provider
/// list (see [`WarmPrefixBoundary`]). Boundaries are `None` when the list
/// cannot be cut at host-message boundaries (tool-result pictures move
/// messages around).
fn convert_messages_with_boundaries(
    mut messages: Vec<HostManagedModelMessage>,
    replay_identity: &ProviderReplayIdentity,
    native_tool_images: bool,
) -> Result<(Vec<ChatMessage>, Option<Vec<WarmPrefixBoundary>>), HostManagedModelError> {
    // Off by default (see REBORN_COLLAPSE_REPEATED_FAILURES_ENV): only collapse
    // interior duplicate error observations when an operator opts in, so the
    // replayed context is otherwise byte-identical to the pre-feature path.
    if collapse_repeated_failures_enabled() {
        collapse_repeated_failure_observations(&mut messages);
    }
    // Tool result pictures (computer-use screenshots), by provider call id.
    let tool_images: HashMap<String, Vec<ContentPart>> =
        if is_vision_model(&replay_identity.provider_model_id) {
            messages
                .iter()
                .filter(|m| {
                    m.role == HostManagedModelMessageRole::ToolResult && !m.image_parts.is_empty()
                })
                .filter_map(|m| {
                    let call = m.tool_result_provider_call.as_ref()?;
                    Some((
                        call.provider_call_id.clone(),
                        image_url_parts(&m.image_parts),
                    ))
                })
                .collect()
        } else {
            HashMap::new()
        };
    let mut converted = Vec::with_capacity(messages.len() + 1);
    let mut boundaries = Vec::with_capacity(messages.len());
    let mut index = 0;
    while index < messages.len() {
        let message = &messages[index];
        let group_start = index;
        match message.role {
            HostManagedModelMessageRole::System => {
                converted.push(ChatMessage::system(message.content.clone()))
            }
            HostManagedModelMessageRole::User => {
                // Attach images only for a vision-capable model. A text-only
                // model can't accept image parts (it would error or ignore
                // them), so it keeps just the text — the durable transcript
                // still carries the `<attachments>` pointer for those models.
                let vision = is_vision_model(&replay_identity.provider_model_id);
                if message.image_parts.is_empty() || !vision {
                    converted.push(ChatMessage::user(message.content.clone()));
                } else {
                    // Multimodal: the text rides in `content`; `content_parts`
                    // carries only the image parts (the provider adapters
                    // prepend the text). Encoding to a base64 `data:` URL is a
                    // provider-format concern, so it happens here at the gateway
                    // — the model port carries only the raw bytes.
                    let parts = image_url_parts(&message.image_parts);
                    converted.push(ChatMessage::user_with_parts(message.content.clone(), parts));
                }
            }
            HostManagedModelMessageRole::Assistant => {
                converted.push(ChatMessage::assistant(message.content.clone()));
            }
            HostManagedModelMessageRole::ToolResult => {
                let replay = tool_result_replay_message(message)?;
                let Some(provider_call) = replay.provider_call.clone() else {
                    converted.push(ChatMessage::user(tool_summary_message(
                        replay.plain_fallback_content(),
                    )));
                    push_boundaries(
                        &mut boundaries,
                        &messages,
                        index..index + 1,
                        converted.len(),
                    );
                    index += 1;
                    continue;
                };
                if !provider_replay_matches_identity(&provider_call, replay_identity) {
                    converted.push(ChatMessage::user(tool_summary_message(
                        replay.plain_fallback_content(),
                    )));
                    push_boundaries(
                        &mut boundaries,
                        &messages,
                        index..index + 1,
                        converted.len(),
                    );
                    index += 1;
                    continue;
                }
                validate_provider_replay_identity(&provider_call, replay_identity)?;
                let provider_turn_id = provider_call.provider_turn_id.clone();
                let mut provider_results = vec![(
                    provider_call,
                    replay.model_content,
                    replay.structured_json_view,
                )];
                let mut plain_tool_results = Vec::new();
                index += 1;
                while index < messages.len()
                    && messages[index].role == HostManagedModelMessageRole::ToolResult
                {
                    let next = tool_result_replay_message(&messages[index])?;
                    let Some(next_provider_call) = next.provider_call.clone() else {
                        plain_tool_results.push(next.plain_fallback_content());
                        index += 1;
                        continue;
                    };
                    if !provider_replay_matches_identity(&next_provider_call, replay_identity) {
                        plain_tool_results.push(next.plain_fallback_content());
                        index += 1;
                        continue;
                    }
                    validate_provider_replay_identity(&next_provider_call, replay_identity)?;
                    if next_provider_call.provider_turn_id != provider_turn_id {
                        break;
                    }
                    let replay_is_duplicate = provider_results.iter().any(
                        |(existing_call, existing_content, existing_structured_json_view)| {
                            existing_call == &next_provider_call
                                && existing_content == &next.model_content
                                && *existing_structured_json_view == next.structured_json_view
                        },
                    );
                    if !replay_is_duplicate {
                        provider_results.push((
                            next_provider_call,
                            next.model_content,
                            next.structured_json_view,
                        ));
                    }
                    index += 1;
                }
                converted.extend(provider_tool_roundtrip_messages(provider_results));
                converted.extend(
                    plain_tool_results
                        .into_iter()
                        .map(tool_summary_message)
                        .map(ChatMessage::user),
                );
                push_boundaries(
                    &mut boundaries,
                    &messages,
                    group_start..index,
                    converted.len(),
                );
                continue;
            }
        }
        push_boundaries(
            &mut boundaries,
            &messages,
            index..index + 1,
            converted.len(),
        );
        index += 1;
    }
    let boundaries = if tool_images.is_empty() {
        let leading_system_messages = converted
            .iter()
            .take_while(|message| message.role == Role::System)
            .count();
        Some(warm_prefix::coalesced_boundaries(
            boundaries,
            leading_system_messages,
        ))
    } else {
        converted = place_tool_images(converted, tool_images, native_tool_images);
        None
    };
    Ok((coalesce_system_messages_at_start(converted), boundaries))
}

/// Record the host messages in `range` as one converted unit ending at
/// `provider_message_count`: only the last one is a valid cut point.
fn push_boundaries(
    boundaries: &mut Vec<WarmPrefixBoundary>,
    messages: &[HostManagedModelMessage],
    range: std::ops::Range<usize>,
    provider_message_count: usize,
) {
    let last = range.end.saturating_sub(1);
    for index in range {
        if let Some(message) = messages.get(index) {
            boundaries.push(WarmPrefixBoundary {
                content_ref: message.content_ref.clone(),
                provider_message_count: (index == last).then_some(provider_message_count),
            });
        }
    }
}

const TOOL_SCREENSHOT_CAPTION: &str =
    "[Tool result screenshots]: the window after each of the tool calls above, in order.";

/// Providers that take images inside a tool result (the OpenAI Responses
/// `function_call_output` array). Hermes sends computer-use screenshots there.
fn accepts_tool_result_images(provider_id: &str) -> bool {
    matches!(provider_id, "openai_codex" | "codex_chatgpt")
}

fn image_url_parts(images: &[crate::HostManagedModelImagePart]) -> Vec<ContentPart> {
    images
        .iter()
        .map(|image| ContentPart::ImageUrl {
            image_url: ImageUrl {
                url: image_data_url(&image.mime_type, &image.bytes),
                detail: None,
            },
        })
        .collect()
}

/// Put each tool result's pictures on its own tool message, or, for a
/// provider without images in tool results, in one user message right after
/// each run of tool results.
fn place_tool_images(
    converted: Vec<ChatMessage>,
    mut images: HashMap<String, Vec<ContentPart>>,
    native: bool,
) -> Vec<ChatMessage> {
    let mut placed = Vec::with_capacity(converted.len() + 1);
    let mut pending: Vec<ContentPart> = Vec::new();
    for mut message in converted {
        let parts = (message.role == Role::Tool)
            .then(|| {
                message
                    .tool_call_id
                    .as_ref()
                    .and_then(|id| images.remove(id))
            })
            .flatten();
        if message.role != Role::Tool && !pending.is_empty() {
            placed.push(ChatMessage::user_with_parts(
                TOOL_SCREENSHOT_CAPTION.to_string(),
                std::mem::take(&mut pending),
            ));
        }
        match parts {
            Some(parts) if native => message.content_parts = parts,
            Some(parts) => pending.extend(parts),
            None => {}
        }
        placed.push(message);
    }
    if !pending.is_empty() {
        placed.push(ChatMessage::user_with_parts(
            TOOL_SCREENSHOT_CAPTION.to_string(),
            pending,
        ));
    }
    placed
}

/// Coalesce only the leading run of system messages into the provider-cached
/// system block. Later system messages retain their transcript position as
/// host reminders so per-turn context cannot invalidate that prefix.
fn coalesce_system_messages_at_start(messages: Vec<ChatMessage>) -> Vec<ChatMessage> {
    let mut system_content = Vec::new();
    let mut transcript = Vec::with_capacity(messages.len());
    let mut in_leading_run = true;
    for message in messages {
        if message.role == Role::System {
            if in_leading_run {
                system_content.push(message.content);
            } else {
                transcript.push(ChatMessage::host_reminder(&message.content));
            }
        } else {
            in_leading_run = false;
            transcript.push(message);
        }
    }
    if system_content.is_empty() {
        return transcript;
    }

    let mut normalized = Vec::with_capacity(transcript.len() + 1);
    normalized.push(ChatMessage::system(system_content.join("\n\n")));
    normalized.extend(transcript);
    normalized
}

fn tool_summary_message(summary: String) -> String {
    format!("[Tool result summary]: {summary}")
}

fn provider_replay_matches_identity(
    provider_call: &ProviderToolCallReferenceEnvelope,
    expected: &ProviderReplayIdentity,
) -> bool {
    // Seeded prepared-context tool history carries the host-owned sentinel
    // identity: replay it as a faithful tool round on ANY route. The
    // carve-out is exact-match on the sentinel only; the accept door forces
    // `signature: None` on seeded envelopes, so this can never smuggle a
    // real route's replay artifacts.
    if provider_call.provider_id == ironclaw_threads::PREPARED_SEED_PROVIDER_ID {
        return true;
    }
    provider_call.provider_id == expected.provider_id
        && provider_call.provider_model_id == expected.provider_model_id
}

fn validate_provider_replay_identity(
    provider_call: &ProviderToolCallReferenceEnvelope,
    expected: &ProviderReplayIdentity,
) -> Result<(), HostManagedModelError> {
    provider_call.validate().map_err(|error| {
        crate::raw_host_managed_model_error(
            "provider_tool_replay",
            "validate_provider_call",
            HostManagedModelErrorKind::InvalidRequest,
            "provider tool-call replay metadata is invalid",
            error,
        )
    })?;
    // Seeded prepared-context envelopes carry the host-owned sentinel
    // identity; route equality is not applicable to them (the match gate in
    // `provider_replay_matches_identity` admits them on ANY route, and the
    // accept door forces `signature: None` on seeded envelopes).
    if provider_call.provider_id == ironclaw_threads::PREPARED_SEED_PROVIDER_ID {
        return Ok(());
    }
    if provider_call.provider_id != expected.provider_id
        || provider_call.provider_model_id != expected.provider_model_id
    {
        return Err(HostManagedModelError::safe(
            HostManagedModelErrorKind::PolicyDenied,
            "provider tool-call replay metadata does not match the selected provider route",
        ));
    }
    Ok(())
}

struct ToolResultReplayMessage {
    provider_call: Option<ProviderToolCallReferenceEnvelope>,
    safe_summary: String,
    model_content: String,
    model_content_is_plain_fallback_safe: bool,
    structured_json_view: bool,
}

impl ToolResultReplayMessage {
    fn plain_fallback_content(self) -> String {
        if self.model_content_is_plain_fallback_safe {
            self.model_content
        } else {
            self.safe_summary
        }
    }
}

/// A complete, successful computer-use result replays as the engine's own
/// text, the way Hermes shows it. Inside the serialized observation the
/// window tree reached the model JSON-escaped and models kept re-reading it.
fn computer_use_plain_text(
    message: &HostManagedModelMessage,
    observation: &ModelVisibleToolObservation,
) -> Option<String> {
    let call = message.tool_result_provider_call.as_ref()?;
    if !call.capability_id.as_str().starts_with("computer_use.")
        || observation.status != ToolObservationStatus::Success
    {
        return None;
    }
    match &observation.detail {
        ToolObservationDetail::ResultReference {
            preview: Some(text),
            structured_json_view: false,
            next_offset: None,
            ..
        } if !text.is_empty() => Some(text.clone()),
        _ => None,
    }
}

fn tool_result_replay_message(
    message: &HostManagedModelMessage,
) -> Result<ToolResultReplayMessage, HostManagedModelError> {
    let (safe_summary, model_content, model_content_is_plain_fallback_safe, structured_json_view) =
        match message.tool_result_content.as_ref() {
            Some(HostManagedToolResultContent::Reference { envelope }) => {
                let safe_summary = envelope.safe_summary.as_str().to_string();
                let mut model_content = envelope.model_visible_content_or_safe_summary();
                let observation = envelope.model_observation.as_ref().and_then(|value| {
                    serde_json::from_value::<ModelVisibleToolObservation>(value.clone())
                        .map_err(|error| {
                            debug!(error = %error, "stored tool-result observation failed typed replay decoding; using safe summary");
                        })
                        .ok()
                });
                let structured_json_view = observation.as_ref().is_some_and(|observation| {
                    matches!(
                        observation.detail,
                        ToolObservationDetail::ResultReference {
                            structured_json_view: true,
                            ..
                        }
                    )
                });
                if let Some(text) = observation
                    .as_ref()
                    .and_then(|observation| computer_use_plain_text(message, observation))
                {
                    model_content = text;
                }
                (safe_summary, model_content, true, structured_json_view)
            }
            Some(HostManagedToolResultContent::Resolved { safe_summary }) => (
                safe_summary.as_str().to_string(),
                message.content.clone(),
                false,
                false,
            ),
            None => {
                return Err(HostManagedModelError::safe(
                    HostManagedModelErrorKind::InvalidRequest,
                    "tool result replay content is missing",
                ));
            }
        };
    Ok(ToolResultReplayMessage {
        provider_call: message.tool_result_provider_call.clone(),
        safe_summary,
        model_content,
        model_content_is_plain_fallback_safe,
        structured_json_view,
    })
}

fn provider_tool_roundtrip_messages(
    provider_results: Vec<(ProviderToolCallReferenceEnvelope, String, bool)>,
) -> Vec<ChatMessage> {
    let reasoning = provider_results
        .iter()
        .find_map(|(provider_call, _, _)| provider_call.response_reasoning.clone());
    // The pre-tool commentary the model emitted with this batch. Replaying
    // it keeps the model from re-announcing the same plan every tool round.
    let response_text = provider_results
        .iter()
        .find_map(|(provider_call, _, _)| provider_call.response_text.clone());
    let assistant = ChatMessage::assistant_with_tool_calls(
        response_text,
        provider_results
            .iter()
            .map(|(provider_call, _, _)| provider_tool_call_from_reference(provider_call))
            .collect(),
    )
    .with_reasoning(reasoning);
    std::iter::once(assistant)
        .chain(provider_results.into_iter().map(
            |(provider_call, summary, structured_json_view)| {
                let mut message = ChatMessage::tool_result(
                    provider_call.provider_call_id,
                    provider_call.provider_tool_name.into_string(),
                    summary,
                );
                message.tool_result_structured_json_view = structured_json_view;
                message
            },
        ))
        .collect()
}

fn provider_tool_call_from_reference(
    provider_call: &ProviderToolCallReferenceEnvelope,
) -> ToolCall {
    ToolCall {
        id: provider_call.provider_call_id.clone(),
        name: provider_call.provider_tool_name.as_str().to_string(),
        arguments: provider_call.arguments.clone(),
        reasoning: provider_call.reasoning.clone(),
        signature: provider_call.signature.clone(),
        arguments_parse_error: None,
    }
}

fn map_provider_error(error: LlmError) -> HostManagedModelError {
    let provider_detail = error.to_string();
    let safe_log_detail = crate::scrub_model_visible_detail(&provider_detail);
    tracing::warn!(
        component = "model_provider",
        operation = "complete",
        error = %ironclaw_common::truncate_for_preview(&safe_log_detail, 512),
        "reborn model provider error mapped to safe summary"
    );
    // Tier 2b: carry the provider's real message (status line + body snippet)
    // on the model-visible detail channel so the failure explainer can describe
    // the actual fault. `safe_with_detail` scrubs credential-looking tokens
    // (api_key=…, sk-…, access_token=…) before the text is stored; the safe
    // summary stays a fixed host-authored category string.
    if is_legacy_credit_exhaustion_error(&error) {
        return model_credits_exhausted_error().safe_with_detail(provider_detail);
    }
    match error {
        LlmError::ContextLengthExceeded { .. } => HostManagedModelError::safe(
            HostManagedModelErrorKind::ContextOverflow,
            "model request exceeded its context budget",
        ),
        LlmError::InvalidRequest { .. } => HostManagedModelError::safe(
            HostManagedModelErrorKind::InvalidRequest,
            "model provider rejected the request",
        ),
        LlmError::ModelNotAvailable { .. } => HostManagedModelError::safe(
            HostManagedModelErrorKind::PolicyDenied,
            "requested model is not available through this profile",
        ),
        LlmError::AuthFailed { .. }
        | LlmError::SessionExpired { .. }
        | LlmError::SessionRenewalFailed { .. } => HostManagedModelError::safe(
            HostManagedModelErrorKind::CredentialUnavailable,
            "model credentials are unavailable",
        ),
        LlmError::RateLimited { retry_after, .. } => {
            let error = HostManagedModelError::safe(
                HostManagedModelErrorKind::RateLimited,
                "model provider rate limited the request",
            );
            if let Some(delay) = retry_after {
                error.with_retry_after(delay)
            } else {
                error
            }
        }
        LlmError::BadGateway { retry_after, .. } => {
            let error = HostManagedModelError::safe(
                HostManagedModelErrorKind::ProviderUnavailable,
                "model provider is temporarily unavailable",
            );
            if let Some(delay) = retry_after {
                error.with_retry_after(delay)
            } else {
                error
            }
        }
        LlmError::InvalidResponse { .. } => HostManagedModelError::safe(
            HostManagedModelErrorKind::InvalidOutput,
            "model provider returned an invalid response",
        ),
        LlmError::EmptyResponse { .. } => HostManagedModelError::safe(
            HostManagedModelErrorKind::InvalidOutput,
            InvalidOutputReason::EmptyAssistantResponse.safe_summary(),
        ),
        LlmError::Json(_) => HostManagedModelError::safe(
            HostManagedModelErrorKind::InvalidOutput,
            "model provider returned invalid JSON",
        ),
        LlmError::QuotaExceeded { .. } => model_credits_exhausted_error(),
        // The run's provider cannot be built (no LLM configured, or an id the
        // catalog does not know): a configuration fault, not an availability
        // fault. CredentialUnavailable is unclassified in the loop's recovery
        // mapping, so the run fails fast with the cause on the detail channel
        // instead of riding the multi-minute availability backoff that exists
        // for real provider outages.
        LlmError::ProviderNotConfigured { .. } => model_not_configured_error(),
        LlmError::StreamInterrupted { .. } | LlmError::RequestFailed { .. } => {
            HostManagedModelError::safe(
                HostManagedModelErrorKind::Unavailable,
                "model service is unavailable",
            )
        }
        LlmError::Http(error) => {
            let status = error.status().map(|status| status.as_u16());
            match status {
                Some(402) => model_credits_exhausted_error(),
                Some(401 | 403) => HostManagedModelError::safe(
                    HostManagedModelErrorKind::CredentialUnavailable,
                    "model credentials are unavailable",
                ),
                Some(429) => HostManagedModelError::safe(
                    HostManagedModelErrorKind::RateLimited,
                    "model provider rate limited the request",
                ),
                Some(500..=599) => HostManagedModelError::safe(
                    HostManagedModelErrorKind::ProviderUnavailable,
                    "model provider is temporarily unavailable",
                ),
                _ if ironclaw_llm::error::is_transient_http_error(&error) => {
                    HostManagedModelError::safe(
                        HostManagedModelErrorKind::Unavailable,
                        "model service connection failed",
                    )
                }
                _ if error.is_decode() => HostManagedModelError::safe(
                    HostManagedModelErrorKind::InvalidOutput,
                    "model provider returned an invalid response",
                ),
                _ => HostManagedModelError::safe(
                    HostManagedModelErrorKind::InvalidRequest,
                    "model provider HTTP request failed",
                ),
            }
        }
        LlmError::Io(error) if ironclaw_llm::error::is_transient_io_error(&error) => {
            HostManagedModelError::safe(
                HostManagedModelErrorKind::Unavailable,
                "model service connection failed",
            )
        }
        LlmError::Io(_) => HostManagedModelError::safe(
            HostManagedModelErrorKind::CredentialUnavailable,
            "model provider session storage is unavailable",
        ),
    }
    .safe_with_detail(provider_detail)
}

fn map_provider_completion_error(
    error: LlmError,
    next_fallback_index: Option<u32>,
) -> HostManagedModelError {
    let mapped = map_provider_error(error);
    if matches!(
        mapped.kind,
        HostManagedModelErrorKind::ProviderUnavailable | HostManagedModelErrorKind::Unavailable
    ) && let Some(next_fallback_index) = next_fallback_index
    {
        return mapped.with_next_fallback_index(next_fallback_index);
    }
    // A route whose provider is not configured still gives way to a
    // configured fallback model (recovery advances only on unavailability);
    // with no fallback left it fails fast as "no model is configured".
    if mapped.reason_kind
        == Some(ironclaw_loop_contracts::AgentLoopHostErrorReasonKind::ModelNotConfigured)
        && let Some(next_fallback_index) = next_fallback_index
    {
        return HostManagedModelError::safe(
            HostManagedModelErrorKind::Unavailable,
            "model provider is not configured; trying the next configured model",
        )
        .with_next_fallback_index(next_fallback_index);
    }
    mapped
}

/// The run's model cannot be resolved: the selection names no buildable
/// provider. The reason kind selects the "pick a model" explanation.
fn model_not_configured_error() -> HostManagedModelError {
    HostManagedModelError::safe(
        HostManagedModelErrorKind::CredentialUnavailable,
        MODEL_NOT_CONFIGURED_SUMMARY,
    )
    .with_reason_kind(ironclaw_loop_contracts::AgentLoopHostErrorReasonKind::ModelNotConfigured)
}

fn model_credits_exhausted_error() -> HostManagedModelError {
    HostManagedModelError::safe(
        HostManagedModelErrorKind::CredentialUnavailable,
        MODEL_CREDITS_EXHAUSTED_SUMMARY,
    )
    .with_reason_kind(MODEL_CREDITS_EXHAUSTED_REASON_KIND)
}

/// Compatibility fallback for older/external providers that have not adopted
/// the typed `QuotaExceeded` variant yet.
fn is_legacy_credit_exhaustion_error(error: &LlmError) -> bool {
    let LlmError::RequestFailed { reason, .. } = error else {
        return false;
    };
    let lower = reason.to_ascii_lowercase();
    lower.contains("http 402")
        || lower.contains("402 payment required")
        || lower.contains("payment required")
        || lower.contains("insufficient credit")
        || lower.contains("insufficient credits")
        || lower.contains("not enough credit")
        || lower.contains("not enough credits")
        || lower.contains("credits exhausted")
        || lower.contains("out of credits")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The replayed pre-tool text always passes provider-metadata
    /// validation: controls are stripped, a multibyte cap lands on a char
    /// boundary, and a leak-detector hit drops the text instead of failing
    /// the tool batch.
    #[test]
    fn replayable_response_text_is_shaped_to_pass_validation() {
        assert_eq!(replayable_response_text(None), None);
        assert_eq!(replayable_response_text(Some("  \n ")), None);
        assert_eq!(
            replayable_response_text(Some(" Line\u{0001} one\n\tLine two ")).as_deref(),
            Some("Line one\n\tLine two")
        );
        let long = "é".repeat(PROVIDER_METADATA_TEXT_MAX_BYTES);
        let capped = replayable_response_text(Some(&long)).expect("capped text");
        assert!(capped.len() <= PROVIDER_METADATA_TEXT_MAX_BYTES);
        assert!(capped.len() >= PROVIDER_METADATA_TEXT_MAX_BYTES - 1);
        assert!(capped.chars().all(|c| c == 'é'));
        // A token the sanitizer leaves but the leak detector rejects: the
        // text is not replayed, rather than failing the whole tool batch.
        let leak = format!(
            "Posting with xoxb-1234567890-{}",
            "abcdefghijABCDEFGHIJ1234"
        );
        assert_eq!(replayable_response_text(Some(&leak)), None);
    }
    use std::time::Duration;

    #[test]
    fn derive_prompt_cache_key_is_stable_and_never_leaks_the_raw_thread_id() {
        let thread_id = ironclaw_host_api::ids::ThreadId::new("user@example.com").unwrap();
        let other_thread_id = ironclaw_host_api::ids::ThreadId::new("thread-other").unwrap();

        let key_a = derive_prompt_cache_key(&thread_id);
        let key_b = derive_prompt_cache_key(&thread_id);
        let key_other = derive_prompt_cache_key(&other_thread_id);

        assert_eq!(key_a, key_b, "the key must be stable across calls");
        assert_ne!(
            key_a, key_other,
            "different thread ids must derive different keys"
        );
        assert_eq!(key_a.len(), 32);
        assert!(key_a.chars().all(|c| c.is_ascii_hexdigit()));
        assert!(
            !key_a.contains("user@example.com"),
            "the derived key must never contain the raw thread id"
        );
    }

    #[derive(Default)]
    struct StopSequenceRecordingProvider {
        requests: Mutex<Vec<CompletionRequest>>,
    }

    #[async_trait]
    impl LlmProvider for StopSequenceRecordingProvider {
        fn model_name(&self) -> &str {
            "stop-sequence-recording-model"
        }

        fn cost_per_token(&self) -> (rust_decimal::Decimal, rust_decimal::Decimal) {
            Default::default()
        }

        async fn complete(
            &self,
            request: CompletionRequest,
        ) -> Result<CompletionResponse, LlmError> {
            self.requests
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(request);
            Ok(CompletionResponse {
                content: "done".to_string(),
                input_tokens: 1,
                output_tokens: 1,
                finish_reason: FinishReason::Stop,
                reasoning: None,
                cache_read_input_tokens: 0,
                cache_creation_input_tokens: 0,
                usage_source: ironclaw_host_api::resource::ModelUsageSource::Provider,
            })
        }

        async fn complete_with_tools(
            &self,
            _request: ToolCompletionRequest,
        ) -> Result<ToolCompletionResponse, LlmError> {
            unreachable!("the stop-sequence test has no tool surface")
        }
    }

    #[tokio::test]
    async fn complete_model_request_redacts_stop_sequences_before_provider_dispatch() {
        let provider = StopSequenceRecordingProvider::default();
        let mut request = CompletionRequest::new(vec![ChatMessage::user("hello")]);
        request.stop_sequences = Some(vec!["password: swordfish".to_string()]);
        let replay_identity =
            ProviderReplayIdentity::new("stop-sequence-recording-provider", provider.model_name())
                .unwrap();

        complete_model_request(
            &provider,
            request,
            None,
            None,
            None,
            ProviderRequestContext::new(replay_identity, None),
            None,
        )
        .await
        .unwrap();

        let requests = provider
            .requests
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        assert_eq!(requests.len(), 1);
        assert_eq!(
            requests[0].stop_sequences,
            Some(vec!["password: [REDACTED_SECRET]".to_string()])
        );
    }

    #[derive(Default)]
    struct RecordingSafeTextSink {
        updates: Mutex<Vec<String>>,
        reasoning: Mutex<Vec<String>>,
    }

    #[async_trait]
    impl HostManagedModelStreamSink for RecordingSafeTextSink {
        async fn safe_text_update(&self, safe_text: String) {
            self.updates
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(safe_text);
        }

        async fn safe_reasoning_delta(&self, safe_delta: String) {
            self.reasoning
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(safe_delta);
        }
    }

    #[tokio::test]
    async fn provider_stream_sink_streams_reasoning_at_line_breaks_before_the_answer() {
        let inner = Arc::new(RecordingSafeTextSink::default());
        let sink = ProviderStreamSink::new(inner.clone());
        let reasoning = || {
            inner
                .reasoning
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone()
        };

        sink.reasoning_delta("Checking the ".to_string()).await;
        assert!(reasoning().is_empty(), "a short fragment waits for more");
        sink.reasoning_delta("config.\n\nNext st".to_string()).await;
        // The line break releases it, up to the last whitespace: the
        // partial token stays back.
        assert_eq!(
            reasoning(),
            vec!["Checking the config.\n\nNext ".to_string()]
        );
        sink.reasoning_delta("ep".to_string()).await;
        sink.text_delta("Done".to_string()).await;
        // The answer flushes the rest of the thinking first.
        assert_eq!(
            reasoning(),
            vec![
                "Checking the config.\n\nNext ".to_string(),
                "step".to_string()
            ]
        );
        sink.flush().await;
        assert_eq!(reasoning().len(), 2, "nothing left to flush");
    }

    #[tokio::test]
    async fn provider_stream_sink_releases_text_and_reasoning_within_a_display_frame_or_two() {
        // A UI that wants the stream to read smoothly needs updates at
        // display-ish cadence, not in 100 ms (text) / 250 ms (reasoning)
        // blocks. Two deltas 45 ms apart must each be released by the time
        // the second lands, with no line break and far below the byte caps.
        let inner = Arc::new(RecordingSafeTextSink::default());
        let sink = ProviderStreamSink::new(inner.clone());
        let reasoning = || {
            inner
                .reasoning
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone()
        };
        let updates = || {
            inner
                .updates
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone()
        };

        sink.reasoning_delta("Checking the ".to_string()).await;
        tokio::time::sleep(std::time::Duration::from_millis(45)).await;
        sink.reasoning_delta("config file ".to_string()).await;
        // Wall-clock bound: a loaded runner may already have released the
        // first fragment on its own, so only what was released by now is
        // pinned, not how it was split.
        assert_eq!(
            reasoning().concat(),
            "Checking the config file ",
            "a thought is released within ~2 frames, not 250 ms"
        );

        sink.text_delta("Here ".to_string()).await;
        let after_first = updates().len();
        tokio::time::sleep(std::time::Duration::from_millis(45)).await;
        sink.text_delta("is it".to_string()).await;
        let updates = updates();
        assert!(
            updates.len() > after_first,
            "the answer is released within ~2 frames, not 100 ms"
        );
        assert_eq!(updates.last().map(String::as_str), Some("Here is it"));
    }

    /// Held reasoning goes out while the provider is quiet, but only up to
    /// its last whole word: the partial token waits, so the per-token
    /// redactor never sees half of one. Text waiting for a retry's
    /// replacement is not sent again during the pause.
    #[tokio::test(start_paused = true)]
    async fn provider_stream_sink_drive_flushes_held_words_during_a_pause() {
        let inner = Arc::new(RecordingSafeTextSink::default());
        let sink = ProviderStreamSink::new(inner.clone());
        let reasoning = || {
            inner
                .reasoning
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone()
        };
        let updates = || {
            inner
                .updates
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone()
        };
        let pause = std::time::Duration::from_millis(300);
        let seen = sink
            .drive(async {
                sink.reasoning_delta("Checking the con".to_string()).await;
                tokio::time::sleep(pause).await;
                let thought = reasoning().concat();
                sink.text_delta("par".to_string()).await;
                // Held inside the window, then a retry asks to replace it.
                sink.text_delta("tial".to_string()).await;
                sink.replace_on_next_text_delta().await;
                tokio::time::sleep(pause).await;
                (thought, updates())
            })
            .await;
        assert_eq!(
            seen.0, "Checking the ",
            "whole words only, during the pause"
        );
        assert!(
            !seen.1.iter().any(|u| u == "partial"),
            "text awaiting its replacement is not sent: {:?}",
            seen.1
        );
    }

    /// Held reasoning that comes due before text already waiting goes out at
    /// its own deadline, not the text's: a newly held delta re-arms the
    /// flush when its deadline is sooner.
    #[tokio::test(start_paused = true)]
    async fn provider_stream_sink_drive_flushes_at_the_earliest_deadline() {
        use std::time::Duration;
        let inner = Arc::new(RecordingSafeTextSink::default());
        let sink = ProviderStreamSink::new(inner.clone());
        let reasoning = || {
            inner
                .reasoning
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .concat()
        };
        let at_70 = sink
            .drive(async {
                tokio::time::sleep(Duration::from_millis(36)).await;
                // Sent at once (its window opened at 0): the next is held to 69.
                sink.reasoning_delta("x ".to_string()).await;
                tokio::time::sleep(Duration::from_millis(4)).await;
                sink.text_delta("a".to_string()).await;
                // Held to 73: the flush arms for it.
                sink.text_delta("b".to_string()).await;
                tokio::time::sleep(Duration::from_millis(1)).await;
                // Held to 69, sooner than the armed 73.
                sink.reasoning_delta("y ".to_string()).await;
                tokio::time::sleep(Duration::from_millis(29)).await;
                reasoning()
            })
            .await;
        assert_eq!(at_70, "x y ", "the thought went out at 69, not 73");
    }

    struct DiscardingSafeTextSink;

    #[async_trait]
    impl HostManagedModelStreamSink for DiscardingSafeTextSink {
        fn accepts_safe_text_updates(&self) -> bool {
            false
        }

        async fn safe_text_update(&self, _safe_text: String) {
            panic!("discarding sink must not receive safe text updates");
        }
    }

    #[tokio::test]
    async fn provider_stream_sink_does_not_accumulate_discarded_updates() {
        let sink = ProviderStreamSink::new(Arc::new(DiscardingSafeTextSink));

        sink.text_delta("partial".to_string()).await;
        sink.replace_on_next_text_delta().await;
        sink.finish_text_replacement().await;

        assert!(
            sink.state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .accumulated_text
                .is_empty()
        );
        assert!(!sink.replace_on_next_delta.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn provider_stream_sink_replaces_partial_attempt_on_first_new_delta() {
        // Retry/failover semantics: `replace_on_next_text_delta` must not
        // wait for the coalescing window. The UI is still showing the
        // previous (failed) attempt's stale text, so the new attempt's
        // first delta must swap it out immediately — exactly as every delta
        // did before coalescing existed.
        let inner = Arc::new(RecordingSafeTextSink::default());
        let sink = ProviderStreamSink::new(inner.clone());

        // Two deltas, neither crossing the 64-delta / 2 KiB coalescing
        // thresholds, and no `flush()` in between — this is the real
        // production access pattern: `complete_model_request` only calls
        // `flush()` once, after the whole provider call returns. Whether
        // these land in the sink before the replacement depends on the
        // 33 ms interval threshold and wall-clock scheduling, which a
        // loaded CI runner can cross even this early — so the property
        // under test is NOT "the sink is empty before the replacement";
        // it's "the replacement delta emits immediately, on its own,
        // regardless of what came before".
        sink.text_delta("partial one ".to_string()).await;
        sink.text_delta("partial two".to_string()).await;
        let before = inner
            .updates
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len();

        sink.replace_on_next_text_delta().await;
        sink.text_delta("Hello".to_string()).await;

        let updates = inner
            .updates
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        assert_eq!(
            updates.len(),
            before + 1,
            "the first delta after a replacement must emit immediately, exactly once, with no flush() call"
        );
        assert_eq!(
            updates.last().map(String::as_str),
            Some("Hello"),
            "the emitted text must be only the new attempt's text, with the previous attempt's buffered text discarded"
        );
    }

    #[tokio::test]
    async fn provider_stream_sink_clears_partial_for_textless_replacement() {
        let inner = Arc::new(RecordingSafeTextSink::default());
        let sink = ProviderStreamSink::new(inner.clone());

        sink.text_delta("partial".to_string()).await;
        sink.flush().await;
        sink.replace_on_next_text_delta().await;
        sink.finish_text_replacement().await;

        assert_eq!(
            inner
                .updates
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .as_slice(),
            ["partial", ""]
        );
    }

    #[tokio::test]
    async fn provider_stream_sink_coalesces_streamed_text_updates() {
        // Regression test for the perf fix (was the MEASUREMENT test that
        // pinned the defect): ProviderStreamSink used to re-sanitize and
        // resend the ENTIRE accumulated text on every provider delta.
        // Measured BEFORE this fix, on this exact 1,000-delta/16-byte
        // stream: 1000 safe_text_update calls, 8_008_000 total bytes,
        // ~238ms elapsed (unoptimized build). Coalescing must cut both the
        // call count and the byte volume by orders of magnitude while still
        // delivering the exact same final sanitized text.
        let inner = Arc::new(RecordingSafeTextSink::default());
        let sink = ProviderStreamSink::new(inner.clone());

        const DELTA_COUNT: usize = 1000;
        const DELTA_BYTES: usize = 16;
        const PRE_FIX_CALL_COUNT: usize = DELTA_COUNT;
        const PRE_FIX_TOTAL_BYTES: usize = DELTA_BYTES * DELTA_COUNT * (DELTA_COUNT + 1) / 2;

        let started_at = std::time::Instant::now();
        let mut expected_full_text = String::new();
        for i in 0..DELTA_COUNT {
            let delta = format!("{i:015} ");
            assert_eq!(delta.len(), DELTA_BYTES);
            expected_full_text.push_str(&delta);
            sink.text_delta(delta).await;
        }
        // A redactable provider-token format split across two raw deltas
        // (neither half alone contains the "sk-ant-" prefix) must still be
        // redacted once the halves are joined in the accumulated text —
        // sanitizing only the new delta would miss it (see CONTRACT.md and
        // the task's rejected-alternative note: delta-only sanitization is
        // unsafe across chunk boundaries).
        for split_delta in ["context s", "k-ant-abcdefgh1234 done"] {
            expected_full_text.push_str(split_delta);
            sink.text_delta(split_delta.to_string()).await;
        }
        sink.flush().await;
        let elapsed = started_at.elapsed();

        let updates = inner
            .updates
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let call_count = updates.len();
        let total_bytes: usize = updates.iter().map(|update| update.len()).sum();
        let last_update = updates.last().cloned();
        drop(updates);

        eprintln!(
            "provider_stream_sink_coalesces_streamed_text_updates: \
             {call_count} safe_text_update calls (was {PRE_FIX_CALL_COUNT}), \
             {total_bytes} total bytes (was {PRE_FIX_TOTAL_BYTES}), elapsed {elapsed:?}"
        );

        // 64 deltas / 2 KiB coalescing bounds ~1000 sixteen-byte deltas to
        // roughly 1000/64 ≈ 16 forced emissions purely from the count/byte
        // thresholds. The 33 ms interval threshold could in principle add
        // more (an adversarial "every single delta arrives >33 ms after
        // the last" stream would degenerate to ~1000 emits, one per delta
        // — there is no bound below the raw delta count that survives
        // that literal scenario). That is not the realistic CI-jitter
        // failure mode though: it would take a separate, sustained >33 ms
        // stall between *each* of many loop iterations, not the single
        // one-time scheduling delay between sink construction and the
        // first delta that flaked the replacement test above. 64 is a
        // generously loose ceiling for this stream (4x the count/byte-
        // driven baseline) that only a CI runner stalling this synchronous,
        // no-I/O loop many separate times would exceed.
        assert!(
            call_count <= 64,
            "expected coalesced call count well below the pre-fix {PRE_FIX_CALL_COUNT}, got {call_count}"
        );
        // Similarly generous: even several extra interval-triggered
        // emissions (each resending the full accumulated text) stay far
        // under a tenth of the pre-fix total.
        assert!(
            total_bytes < PRE_FIX_TOTAL_BYTES / 10,
            "expected coalesced byte volume well below the pre-fix {PRE_FIX_TOTAL_BYTES}, got {total_bytes}"
        );

        let expected_sanitized = sanitize_model_visible_text(expected_full_text);
        assert!(
            expected_sanitized.contains("[redacted]"),
            "test fixture must actually exercise redaction"
        );
        assert!(!expected_sanitized.contains("sk-ant-abcdefgh1234"));
        assert_eq!(last_update, Some(expected_sanitized));
    }

    fn request_failed(reason: &str) -> LlmError {
        LlmError::RequestFailed {
            provider: "test_provider".to_string(),
            reason: reason.to_string(),
        }
    }

    #[test]
    fn provider_completion_error_exposes_only_proven_availability_fallbacks() {
        let unavailable = map_provider_completion_error(
            LlmError::BadGateway {
                provider: "primary".to_string(),
                status: 503,
                retry_after: None,
            },
            Some(1),
        );
        assert_eq!(unavailable.next_fallback_index, Some(1));

        let exhausted = map_provider_completion_error(
            LlmError::BadGateway {
                provider: "fallback".to_string(),
                status: 503,
                retry_after: None,
            },
            None,
        );
        assert_eq!(exhausted.next_fallback_index, None);

        let auth = map_provider_completion_error(
            LlmError::AuthFailed {
                provider: "primary".to_string(),
            },
            Some(1),
        );
        assert_eq!(auth.next_fallback_index, None);
        // A primary whose provider is not configured gives way to a
        // configured fallback; the last route fails fast instead.
        let unconfigured = || LlmError::ProviderNotConfigured {
            provider: "removed".to_string(),
            reason: "llm provider id `removed` not found in the provider catalog".to_string(),
        };
        let to_fallback = map_provider_completion_error(unconfigured(), Some(1));
        assert_eq!(to_fallback.kind, HostManagedModelErrorKind::Unavailable);
        assert_eq!(to_fallback.next_fallback_index, Some(1));
        let last = map_provider_completion_error(unconfigured(), None);
        assert_eq!(last.kind, HostManagedModelErrorKind::CredentialUnavailable);
        assert_eq!(last.next_fallback_index, None);
    }

    #[test]
    fn unconfigured_provider_error_maps_to_credential_unavailable_not_availability() {
        // A "no model configured" failure must not be classified as an
        // availability-class error: availability errors ride a deep retry
        // backoff (~minutes), while an unconfigured provider can never
        // recover by retrying. CredentialUnavailable fails the run fast, and
        // the reason kind picks the "pick a model" explanation. Both
        // producers: the no-LLM placeholder and a catalog miss (the live
        // 2026-12-01 run that named the `claude-cli` runtime as a provider).
        for (provider, reason, cause) in [
            (
                ironclaw_llm::UNCONFIGURED_PROVIDER_ID,
                "no LLM provider is configured yet; choose one in Settings → Inference",
                "no LLM provider is configured",
            ),
            (
                "claude-cli",
                "llm provider id `claude-cli` not found in the provider catalog",
                "not found in the provider catalog",
            ),
        ] {
            let mapped = map_provider_error(LlmError::ProviderNotConfigured {
                provider: provider.to_string(),
                reason: reason.to_string(),
            });
            assert_eq!(
                mapped.kind,
                HostManagedModelErrorKind::CredentialUnavailable
            );
            assert_eq!(
                mapped.reason_kind,
                Some(ironclaw_loop_contracts::AgentLoopHostErrorReasonKind::ModelNotConfigured)
            );
            let detail = mapped.detail.expect("the cause travels on detail");
            assert!(detail.contains(cause), "{detail}");
            assert_eq!(
                map_provider_completion_error(
                    LlmError::ProviderNotConfigured {
                        provider: provider.to_string(),
                        reason: reason.to_string(),
                    },
                    Some(1),
                )
                .next_fallback_index,
                Some(1),
                "a configured fallback model rescues a route that names no buildable provider"
            );
        }
    }

    #[test]
    fn typed_provider_errors_preserve_recovery_class_and_payload_at_gateway_seam() {
        let rate_limited = map_provider_error(LlmError::RateLimited {
            provider: "fixture-provider".to_string(),
            retry_after: Some(Duration::from_millis(1_750)),
        });
        assert_eq!(
            rate_limited.kind,
            HostManagedModelErrorKind::RateLimited,
            "rate limiting must remain distinct until the loop recovery seam"
        );
        assert_eq!(rate_limited.retry_after_ms, Some(1_750));
        assert!(
            rate_limited
                .detail
                .as_deref()
                .is_some_and(|detail| detail.contains("fixture-provider")),
            "typed provider identity should remain available to diagnostics"
        );

        let unavailable = map_provider_error(LlmError::BadGateway {
            provider: "fixture-provider".to_string(),
            status: 503,
            retry_after: Some(Duration::from_secs(9)),
        });
        assert_eq!(
            unavailable.kind,
            HostManagedModelErrorKind::ProviderUnavailable
        );
        assert_eq!(unavailable.retry_after_ms, Some(9_000));
        assert!(
            unavailable
                .detail
                .as_deref()
                .is_some_and(|detail| detail.contains("HTTP 503"))
        );

        let invalid = map_provider_error(LlmError::InvalidRequest {
            provider: "fixture-provider".to_string(),
            reason: "unsupported request option".to_string(),
        });
        assert_eq!(invalid.kind, HostManagedModelErrorKind::InvalidRequest);
        assert!(
            invalid
                .detail
                .as_deref()
                .is_some_and(|detail| detail.contains("unsupported request option"))
        );

        let exhausted = map_provider_error(LlmError::QuotaExceeded {
            provider: "fixture-provider".to_string(),
            reason: "HTTP 402: insufficient_quota".to_string(),
        });
        assert_eq!(
            exhausted.kind,
            HostManagedModelErrorKind::CredentialUnavailable
        );
        assert_eq!(
            exhausted.reason_kind,
            Some(MODEL_CREDITS_EXHAUSTED_REASON_KIND)
        );
        assert!(
            exhausted
                .detail
                .as_deref()
                .is_some_and(|detail| detail.contains("insufficient_quota"))
        );
    }

    #[test]
    fn capability_budget_accounting_error_is_not_collapsed_to_budget_exceeded() {
        let mapped = map_capability_host_error(AgentLoopHostError::new(
            AgentLoopHostErrorKind::BudgetAccountingFailed,
            "resource accounting storage is unavailable",
        ));

        assert_eq!(
            mapped.kind,
            HostManagedModelErrorKind::BudgetAccountingFailed,
            "accounting infrastructure failure must cross the model gateway unchanged"
        );
    }

    /// Regression (#6684 review): a malformed model-supplied provider tool
    /// call (e.g. bad `spawn_subagent` JSON) is rejected by the port at
    /// validate/register time as `InvalidInvocation`. The gateway must route
    /// that into the model-stage `InvalidOutput` lane (invalid-output repair
    /// retries with a model-visible observation) — never a run-ending host
    /// fault. `map_provider_tool_output_error` is the single mapping seam
    /// both the validation and the registration loops call.
    #[test]
    fn malformed_provider_tool_call_registration_errors_stay_model_repairable() {
        for kind in [
            AgentLoopHostErrorKind::InvalidInvocation,
            AgentLoopHostErrorKind::Invalid,
            AgentLoopHostErrorKind::InvalidOutput,
        ] {
            let mapped = map_provider_tool_output_error(AgentLoopHostError::new(
                kind,
                "invalid spawn_subagent input: missing field mission",
            ));
            assert_eq!(
                mapped.kind,
                HostManagedModelErrorKind::InvalidOutput,
                "mapping for {kind:?}"
            );
        }
    }

    #[test]
    fn capability_model_request_errors_preserve_stale_distinction() {
        for (host_kind, gateway_kind) in [
            (
                AgentLoopHostErrorKind::StaleSurface,
                HostManagedModelErrorKind::StaleRequest,
            ),
            (
                AgentLoopHostErrorKind::InvalidInvocation,
                HostManagedModelErrorKind::InvalidRequest,
            ),
            (
                AgentLoopHostErrorKind::Invalid,
                HostManagedModelErrorKind::InvalidRequest,
            ),
            (
                AgentLoopHostErrorKind::ScopeMismatch,
                HostManagedModelErrorKind::InvalidRequest,
            ),
        ] {
            let mapped = map_capability_host_error(AgentLoopHostError::new(
                host_kind,
                "model request classification test",
            ));

            assert_eq!(mapped.kind, gateway_kind, "mapping for {host_kind:?}");
        }
    }

    #[test]
    fn unconfigured_provider_detection_requires_the_typed_variant() {
        // A real provider whose *message* mentions configuration must keep
        // availability-class mapping; only the typed variant signals the
        // config fault.
        let err = request_failed("backend not configured correctly");
        assert_eq!(
            map_provider_error(err).kind,
            HostManagedModelErrorKind::Unavailable
        );
    }

    #[test]
    fn legacy_credit_exhaustion_error_matches_all_trigger_phrases() {
        let phrases = [
            "HTTP 402",
            "402 Payment Required",
            "Payment Required",
            "insufficient credit",
            "insufficient credits",
            "not enough credit",
            "not enough credits",
            "credits exhausted",
            "out of credits",
        ];
        for phrase in &phrases {
            let err = request_failed(&format!("error: {phrase}: some detail"));
            assert!(
                is_legacy_credit_exhaustion_error(&err),
                "should match phrase: {phrase}"
            );
        }
        // Case-insensitive
        let err = request_failed("HTTP 402 payment required");
        assert!(
            is_legacy_credit_exhaustion_error(&err),
            "should match lowercase"
        );
    }

    #[test]
    fn legacy_credit_exhaustion_error_returns_false_for_typed_variants() {
        let non_request_failed = [
            LlmError::ContextLengthExceeded {
                used: 1000,
                limit: 500,
            },
            LlmError::ModelNotAvailable {
                provider: "p".to_string(),
                model: "m".to_string(),
            },
            LlmError::AuthFailed {
                provider: "p".to_string(),
            },
            LlmError::SessionExpired {
                provider: "p".to_string(),
            },
        ];
        for err in &non_request_failed {
            assert!(
                !is_legacy_credit_exhaustion_error(err),
                "should not match: {err:?}"
            );
        }
    }

    #[test]
    fn legacy_credit_exhaustion_error_returns_false_for_other_request_failures() {
        let err = request_failed("Internal server error");
        assert!(!is_legacy_credit_exhaustion_error(&err));

        let err = request_failed("rate limit exceeded");
        assert!(!is_legacy_credit_exhaustion_error(&err));
    }

    #[test]
    fn tool_result_replay_prefers_model_observation_over_safe_summary() {
        let observation = serde_json::json!({
            "schema_version": 1,
            "status": "error",
            "summary": "Tool input failed schema validation.",
            "detail": {
                "kind": "invalid_input",
                "issues": [{
                    "path": "file_path",
                    "code": "missing_required"
                }]
            },
            "trust": "untrusted_tool_output"
        });
        let envelope = ironclaw_threads::ToolResultReferenceEnvelope::with_model_observation(
            "result:tool-error",
            ironclaw_threads::ToolResultSafeSummary::new("tool failed").expect("safe summary"),
            observation.clone(),
        )
        .expect("valid observation envelope");
        let message = HostManagedModelMessage {
            role: HostManagedModelMessageRole::ToolResult,
            content: "tool failed".to_string(),
            content_ref: ironclaw_turns::LoopMessageRef::new(
                "msg:11111111-1111-1111-1111-111111111111",
            )
            .expect("valid message ref"),
            tool_result_provider_call: None,
            tool_result_content: Some(HostManagedToolResultContent::Reference { envelope }),
            image_parts: Vec::new(),
        };

        let replay = tool_result_replay_message(&message).expect("replay message");

        assert_eq!(replay.safe_summary, "tool failed");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&replay.model_content).unwrap(),
            observation
        );
        assert!(!replay.structured_json_view);
    }

    /// A computer-use window tree replays as the engine's plain text, the way
    /// Hermes shows it; other tools keep the serialized observation.
    #[test]
    fn computer_use_success_replays_as_plain_text() {
        let tree = "App=net.whatsapp.WhatsApp\n\t30 button Lelomaze +, 12 unread messages";
        let observation = serde_json::json!({
            "schema_version": 1,
            "status": "success",
            "summary": "Tool completed; preview contains the full result.",
            "detail": {
                "kind": "result_reference",
                "result_ref": "result:cu-state",
                "byte_len": tree.len(),
                "preview": tree
            },
            "trust": "untrusted_tool_output"
        });
        let message_for = |capability: &str| {
            let envelope = ironclaw_threads::ToolResultReferenceEnvelope::with_model_observation(
                "result:cu-state",
                ironclaw_threads::ToolResultSafeSummary::new("get_app_state done")
                    .expect("safe summary"),
                observation.clone(),
            )
            .expect("valid observation envelope");
            let call: ironclaw_threads::ProviderToolCallReferenceEnvelope =
                serde_json::from_value(serde_json::json!({
                    "provider_id": "openai_codex",
                    "provider_model_id": "gpt-6.1-terra",
                    "provider_turn_id": "turn-1",
                    "provider_call_id": "call-1",
                    "provider_tool_name": capability.replace('.', "_"),
                    "capability_id": capability,
                    "arguments": {}
                }))
                .expect("provider call");
            HostManagedModelMessage {
                role: HostManagedModelMessageRole::ToolResult,
                content: "get_app_state done".to_string(),
                content_ref: ironclaw_turns::LoopMessageRef::new(
                    "msg:11111111-1111-1111-1111-111111111111",
                )
                .expect("valid message ref"),
                tool_result_provider_call: Some(call),
                tool_result_content: Some(HostManagedToolResultContent::Reference { envelope }),
                image_parts: Vec::new(),
            }
        };

        let replay = tool_result_replay_message(&message_for("computer_use.get_app_state"))
            .expect("replay message");
        assert_eq!(replay.model_content, tree);

        let other =
            tool_result_replay_message(&message_for("builtin.shell")).expect("replay message");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&other.model_content).unwrap(),
            observation
        );
    }

    #[test]
    fn tool_result_replay_carries_structured_page_provenance_out_of_band() {
        let page = serde_json::json!({
            "view": ironclaw_host_api::model_result_preview::MODEL_RESULT_JSON_PAGE_VIEW,
            "result_ref": "result:tool-page",
            "json_pointer": "",
            "node_type": "object",
            "offset": 0,
            "offset_unit": "items",
            "content": {"id": 1},
            "omitted": [],
            "total_bytes": 8,
            "next_offset": null,
            "next": null,
        });
        let observation = serde_json::json!({
            "schema_version": 1,
            "status": "success",
            "summary": "Tool completed with a bounded JSON view.",
            "detail": {
                "kind": "result_reference",
                "result_ref": "result:tool-page",
                "byte_len": 8,
                "preview": page.to_string(),
                "structured_json_view": true,
                "total_bytes": 8,
            },
            "trust": "untrusted_tool_output"
        });
        let envelope = ironclaw_threads::ToolResultReferenceEnvelope::with_model_observation(
            "result:tool-page",
            ironclaw_threads::ToolResultSafeSummary::new("tool completed").expect("safe summary"),
            observation,
        )
        .expect("valid structured observation envelope");
        let message = HostManagedModelMessage {
            role: HostManagedModelMessageRole::ToolResult,
            content: "tool completed".to_string(),
            content_ref: ironclaw_turns::LoopMessageRef::new(
                "msg:22222222-2222-2222-2222-222222222222",
            )
            .expect("valid message ref"),
            tool_result_provider_call: None,
            tool_result_content: Some(HostManagedToolResultContent::Reference { envelope }),
            image_parts: Vec::new(),
        };

        let replay = tool_result_replay_message(&message).expect("replay message");
        assert!(replay.structured_json_view);
    }

    fn error_tool_result_message(
        result_ref: &str,
        observation: serde_json::Value,
    ) -> HostManagedModelMessage {
        let envelope = ironclaw_threads::ToolResultReferenceEnvelope::with_model_observation(
            result_ref,
            ironclaw_threads::ToolResultSafeSummary::new("tool failed").expect("safe summary"),
            observation,
        )
        .expect("valid observation envelope");
        HostManagedModelMessage {
            role: HostManagedModelMessageRole::ToolResult,
            content: "tool failed".to_string(),
            content_ref: ironclaw_turns::LoopMessageRef::new(
                "msg:11111111-1111-1111-1111-111111111111",
            )
            .expect("valid message ref"),
            tool_result_provider_call: None,
            tool_result_content: Some(HostManagedToolResultContent::Reference { envelope }),
            image_parts: Vec::new(),
        }
    }

    fn tool_result_observation(message: &HostManagedModelMessage) -> serde_json::Value {
        match message
            .tool_result_content
            .as_ref()
            .expect("tool result content")
        {
            HostManagedToolResultContent::Reference { envelope } => envelope
                .model_observation
                .clone()
                .expect("model observation"),
            other => panic!("expected reference, got {other:?}"),
        }
    }

    fn generic_error_observation() -> serde_json::Value {
        serde_json::json!({
            "schema_version": 1,
            "status": "error",
            "summary": "Capability failed with invalid_input.",
            "detail": {"kind": "generic_failure", "failure_kind": "invalid_input"},
            "trust": "untrusted_tool_output",
        })
    }

    #[derive(Default)]
    struct ContextWindowRecordingProvider {
        context_length: u32,
        requests: Mutex<Vec<CompletionRequest>>,
    }

    #[async_trait]
    impl LlmProvider for ContextWindowRecordingProvider {
        fn model_name(&self) -> &str {
            "masking-recording-model"
        }

        fn cost_per_token(&self) -> (rust_decimal::Decimal, rust_decimal::Decimal) {
            Default::default()
        }

        async fn model_metadata(&self) -> Result<ironclaw_llm::ModelMetadata, LlmError> {
            Ok(ironclaw_llm::ModelMetadata {
                id: self.model_name().to_string(),
                context_length: Some(self.context_length),
            })
        }

        async fn complete(
            &self,
            request: CompletionRequest,
        ) -> Result<CompletionResponse, LlmError> {
            self.requests
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(request);
            Ok(CompletionResponse {
                content: "done".to_string(),
                input_tokens: 1,
                output_tokens: 1,
                finish_reason: FinishReason::Stop,
                reasoning: None,
                cache_read_input_tokens: 0,
                cache_creation_input_tokens: 0,
                usage_source: ironclaw_host_api::resource::ModelUsageSource::Provider,
            })
        }

        async fn complete_with_tools(
            &self,
            _request: ToolCompletionRequest,
        ) -> Result<ToolCompletionResponse, LlmError> {
            unreachable!("the masking caller test has no tool surface")
        }
    }

    const MASKING_PROVIDER_ID: &str = "masking-provider";

    fn text_message(role: HostManagedModelMessageRole, content: &str) -> HostManagedModelMessage {
        HostManagedModelMessage {
            role,
            content: content.to_string(),
            content_ref: ironclaw_turns::LoopMessageRef::new(
                "msg:11111111-1111-1111-1111-111111111111",
            )
            .expect("valid message ref"),
            tool_result_provider_call: None,
            tool_result_content: None,
            image_parts: Vec::new(),
        }
    }

    fn bulky_tool_result_message(turn: usize, preview: &str) -> HostManagedModelMessage {
        let result_ref = format!("result:tool-output_{turn}.1");
        let observation = serde_json::json!({
            "schema_version": 1,
            "status": "success",
            "summary": "Tool completed; preview contains the full result.",
            "detail": {
                "kind": "result_reference",
                "result_ref": result_ref,
                "byte_len": preview.len(),
                "preview": preview
            },
            "trust": "untrusted_tool_output"
        });
        let envelope = ironclaw_threads::ToolResultReferenceEnvelope::with_model_observation(
            result_ref,
            ironclaw_threads::ToolResultSafeSummary::new("read done").expect("safe summary"),
            observation,
        )
        .expect("valid observation envelope");
        let call: ironclaw_threads::ProviderToolCallReferenceEnvelope =
            serde_json::from_value(serde_json::json!({
                "provider_id": MASKING_PROVIDER_ID,
                "provider_model_id": "masking-recording-model",
                "provider_turn_id": format!("turn-{turn}"),
                "provider_call_id": format!("call-{turn}"),
                "provider_tool_name": "builtin__read_file",
                "capability_id": "builtin.read_file",
                "arguments": {"path": format!("src/file_{turn}.rs")}
            }))
            .expect("provider call");
        HostManagedModelMessage {
            tool_result_provider_call: Some(call),
            tool_result_content: Some(HostManagedToolResultContent::Reference { envelope }),
            ..text_message(HostManagedModelMessageRole::ToolResult, "read done")
        }
    }

    fn masking_request(tool_turns: usize, preview: &str) -> HostManagedModelRequest {
        let mut messages = vec![
            text_message(HostManagedModelMessageRole::System, "system instructions"),
            text_message(HostManagedModelMessageRole::User, "inspect the files"),
        ];
        messages.extend((0..tool_turns).map(|turn| bulky_tool_result_message(turn, preview)));
        HostManagedModelRequest {
            model_profile_id: ModelProfileId::new("interactive_model").expect("profile id"),
            fallback_index: 0,
            messages,
            surface_version: None,
            resolved_model_route: None,
            run_id: TurnRunId::new(),
            turn_id: TurnId::new(),
            thread_id: None,
            tool_choice: None,
            response_format: None,
        }
    }

    async fn provider_bound_messages(
        context_length: u32,
        request: HostManagedModelRequest,
    ) -> Vec<ChatMessage> {
        let provider = Arc::new(ContextWindowRecordingProvider {
            context_length,
            requests: Mutex::new(Vec::new()),
        });
        let policy = LlmModelProfilePolicy::new().allow_model_profile(
            ModelProfileId::new("interactive_model").expect("profile id"),
            None,
        );
        let mut gateway = LlmProviderModelGateway::with_provider_identity(
            MASKING_PROVIDER_ID,
            Arc::clone(&provider),
            policy,
        );
        gateway.observation_masking = ObservationMaskingConfig::default();
        gateway.stream_model(request).await.expect("model call");
        let mut requests = provider
            .requests
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        assert_eq!(requests.len(), 1);
        requests.remove(0).messages
    }

    #[tokio::test]
    async fn gateway_masks_old_bulky_tool_results_only_in_the_provider_bound_prompt() {
        let preview = "fn body() {}\n".repeat(220);
        let request = masking_request(10, &preview);
        let durable_messages = request.messages.clone();

        // A 2k-token window puts ten ~800-token results far over 55%.
        let sent = provider_bound_messages(2_000, request.clone()).await;

        let tool_results = sent
            .iter()
            .filter(|message| message.role == Role::Tool)
            .collect::<Vec<_>>();
        assert_eq!(tool_results.len(), 10, "every call keeps its result");
        // 10 tool turns, keep 4 → 6 eligible, quantized to 4 masked turns.
        for (turn, message) in tool_results.iter().enumerate() {
            assert_eq!(
                message.tool_call_id.as_deref(),
                Some(format!("call-{turn}").as_str())
            );
            if turn < 4 {
                assert!(
                    message.content.starts_with("[Cleared old tool output (")
                        && message.content.contains("tool=\"builtin__read_file\"")
                        && message.content.ends_with(&format!(
                            "call result_read(result_ref=\"result:tool-output_{turn}.1\") to inspect]"
                        )),
                    "turn {turn} was not masked: {}",
                    message.content
                );
                assert!(!message.content.contains("fn body"));
            } else {
                assert!(
                    message.content.contains("fn body() {}"),
                    "turn {turn} must stay verbatim"
                );
            }
        }
        // Each masked result still answers its own assistant tool call.
        for (index, message) in sent.iter().enumerate() {
            if message.role == Role::Tool {
                let call = sent[..index]
                    .iter()
                    .rev()
                    .find_map(|previous| previous.tool_calls.as_ref())
                    .expect("preceding assistant tool call");
                assert!(
                    call.iter()
                        .any(|call| Some(&call.id) == message.tool_call_id.as_ref())
                );
            }
        }
        // The durable transcript the caller holds is never rewritten.
        assert_eq!(request.messages, durable_messages);

        // Same history under a large window: nothing is masked.
        let roomy = provider_bound_messages(1_000_000, request).await;
        assert!(
            roomy
                .iter()
                .filter(|message| message.role == Role::Tool)
                .all(|message| message.content.contains("fn body() {}"))
        );
    }

    #[test]
    fn collapse_repeated_failures_flag_defaults_off_and_opts_in_explicitly() {
        // Unset / empty / unrecognized => off (byte-identical replayed context).
        assert!(!collapse_repeated_failures_from_raw(None::<&str>));
        assert!(!collapse_repeated_failures_from_raw(Some("")));
        assert!(!collapse_repeated_failures_from_raw(Some("off")));
        assert!(!collapse_repeated_failures_from_raw(Some("garbage")));
        // Explicit truthy values opt in.
        assert!(collapse_repeated_failures_from_raw(Some("on")));
        assert!(collapse_repeated_failures_from_raw(Some("1")));
        assert!(collapse_repeated_failures_from_raw(Some("true")));
        assert!(collapse_repeated_failures_from_raw(Some(" TRUE ")));
    }

    #[test]
    fn collapse_repeated_failure_observations_keeps_first_and_last_only() {
        let error_obs = generic_error_observation();
        let success_obs = serde_json::json!({
            "schema_version": 1,
            "status": "success",
            "summary": "ok",
            "detail": {"kind": "generic_failure", "failure_kind": "none"},
            "trust": "untrusted_tool_output",
        });
        // Four identical failures (each its own result_ref) plus a success.
        let mut messages = vec![
            error_tool_result_message("result:err_1.1", error_obs.clone()),
            error_tool_result_message("result:err_1.2", error_obs.clone()),
            error_tool_result_message("result:err_1.3", error_obs.clone()),
            error_tool_result_message("result:err_1.4", error_obs.clone()),
            error_tool_result_message("result:ok_1.5", success_obs.clone()),
        ];

        collapse_repeated_failure_observations(&mut messages);

        // First and last identical errors keep full detail.
        assert_eq!(tool_result_observation(&messages[0]), error_obs);
        assert_eq!(tool_result_observation(&messages[3]), error_obs);
        // Interior duplicates collapse to the compact, schema-valid marker.
        for index in [1usize, 2] {
            let failure_kind = tool_result_observation(&messages[index])
                .get("detail")
                .and_then(|detail| detail.get("failure_kind"))
                .and_then(|kind| kind.as_str())
                .map(str::to_string);
            assert_eq!(failure_kind.as_deref(), Some("repeated_error_elided"));
        }
        // Success observation is never touched.
        assert_eq!(tool_result_observation(&messages[4]), success_obs);
    }

    #[test]
    fn collapse_repeated_failure_observations_leaves_a_single_repeat_alone() {
        let error_obs = generic_error_observation();
        let mut messages = vec![
            error_tool_result_message("result:err_2.1", error_obs.clone()),
            error_tool_result_message("result:err_2.2", error_obs.clone()),
        ];

        collapse_repeated_failure_observations(&mut messages);

        // Below the 3+ threshold: both copies stay intact.
        assert_eq!(tool_result_observation(&messages[0]), error_obs);
        assert_eq!(tool_result_observation(&messages[1]), error_obs);
    }

    fn user_message_with_images(
        content: &str,
        image_parts: Vec<crate::HostManagedModelImagePart>,
    ) -> HostManagedModelMessage {
        HostManagedModelMessage {
            role: HostManagedModelMessageRole::User,
            content: content.to_string(),
            content_ref: ironclaw_turns::LoopMessageRef::new(
                "msg:11111111-1111-1111-1111-111111111111",
            )
            .expect("valid message ref"),
            tool_result_provider_call: None,
            tool_result_content: None,
            image_parts,
        }
    }

    #[test]
    fn convert_messages_emits_image_url_parts_for_user_image_attachments() {
        let message = user_message_with_images(
            "what is in this image?",
            vec![crate::HostManagedModelImagePart {
                mime_type: "image/png".to_string(),
                bytes: vec![1, 2, 3, 4],
            }],
        );
        let identity = ProviderReplayIdentity::new("openai", "gpt-4o").expect("identity");

        let converted = convert_messages(vec![message], &identity, false).expect("convert");

        assert_eq!(converted.len(), 1);
        let chat = &converted[0];
        assert_eq!(chat.role, Role::User);
        // Text rides in `content`; the raw bytes are base64-encoded here at the
        // gateway into a `data:` ImageUrl part.
        assert_eq!(chat.content, "what is in this image?");
        assert_eq!(chat.content_parts.len(), 1);
        match &chat.content_parts[0] {
            ContentPart::ImageUrl { image_url } => {
                assert_eq!(image_url.url, "data:image/png;base64,AQIDBA==");
            }
            other => panic!("expected an ImageUrl part, got {other:?}"),
        }
    }

    #[test]
    fn each_tool_result_keeps_its_own_screenshot() {
        let image = |byte: u8| {
            image_url_parts(&[crate::HostManagedModelImagePart {
                mime_type: "image/jpeg".to_string(),
                bytes: vec![byte],
            }])
        };
        let messages = || {
            vec![
                ChatMessage::assistant("calling"),
                ChatMessage::tool_result("call_a", "computer_use_get_app_state", "tree"),
                ChatMessage::tool_result("call_b", "computer_use_click", "clicked"),
                ChatMessage::system("reminder"),
            ]
        };
        let images = || {
            HashMap::from([
                ("call_a".to_string(), image(1)),
                ("call_b".to_string(), image(2)),
            ])
        };
        let urls = |parts: &[ContentPart]| {
            parts
                .iter()
                .map(|part| match part {
                    ContentPart::ImageUrl { image_url } => image_url.url.clone(),
                    ContentPart::Text { text } => text.clone(),
                })
                .collect::<Vec<_>>()
        };
        let (one, two) = ("data:image/jpeg;base64,AQ==", "data:image/jpeg;base64,Ag==");

        // Native: each picture rides on its own tool message.
        let placed = place_tool_images(messages(), images(), true);
        assert_eq!(placed.len(), 4);
        assert_eq!(urls(&placed[1].content_parts), [one]);
        assert_eq!(urls(&placed[2].content_parts), [two]);

        // Otherwise: one user message after the run of tool results, in order.
        let placed = place_tool_images(messages(), images(), false);
        assert_eq!(placed.len(), 5);
        assert!(placed[1].content_parts.is_empty() && placed[2].content_parts.is_empty());
        assert_eq!(placed[3].role, Role::User);
        assert_eq!(placed[3].content, TOOL_SCREENSHOT_CAPTION);
        assert_eq!(urls(&placed[3].content_parts), [one, two]);
        assert_eq!(placed[4].role, Role::System);
    }

    #[test]
    fn convert_messages_text_only_user_carries_no_content_parts() {
        let message = user_message_with_images("hello", Vec::new());
        let identity = ProviderReplayIdentity::new("openai", "gpt-4o").expect("identity");

        let converted = convert_messages(vec![message], &identity, false).expect("convert");

        assert_eq!(converted[0].content, "hello");
        assert!(converted[0].content_parts.is_empty());
    }

    #[test]
    fn convert_messages_drops_image_parts_for_non_vision_model() {
        // Even with image bytes present, a text-only model must not receive
        // image content (it would error or ignore it); it keeps the text and
        // relies on the transcript's `<attachments>` pointer.
        let message = user_message_with_images(
            "what is in this image?",
            vec![crate::HostManagedModelImagePart {
                mime_type: "image/png".to_string(),
                bytes: vec![1, 2, 3, 4],
            }],
        );
        let identity =
            ProviderReplayIdentity::new("mistral", "mistral-7b-instruct").expect("identity");

        let converted = convert_messages(vec![message], &identity, false).expect("convert");

        assert_eq!(converted[0].content, "what is in this image?");
        assert!(
            converted[0].content_parts.is_empty(),
            "a non-vision model must not receive image parts"
        );
    }

    #[test]
    fn gateway_recovers_capability_calls_from_textual_tool_syntax_preserves_reasoning_details() {
        use ironclaw_llm::{ReasoningDetail, ReasoningDetails};

        let expected_reasoning = ReasoningDetails {
            id: Some("thinking_123".to_string()),
            content: vec![ReasoningDetail::Text {
                text: "Let me call the echo tool.".to_string(),
                signature: Some("sig_abc".to_string()),
            }],
        };

        let response = ToolCompletionResponse {
            content: Some(
                "Searching now.\nto=demo__echo weirdjson\n{\"message\":\"hello\"}".to_string(),
            ),
            tool_calls: Vec::new(),
            input_tokens: 1,
            output_tokens: 1,
            finish_reason: FinishReason::Stop,
            cache_read_input_tokens: 0,
            cache_creation_input_tokens: 0,
            reasoning: Some("text reasoning".to_string()),
            reasoning_details: Some(expected_reasoning.clone()),
        };

        let recovered =
            recover_textual_tool_calls_from_tool_response(response, &["demo__echo".to_string()])
                .expect("textual tool call recovery succeeded");

        assert_eq!(
            recovered.tool_calls.len(),
            1,
            "recovery must extract the textual tool call"
        );
        assert_eq!(recovered.tool_calls[0].name, "demo__echo");
        assert_eq!(
            recovered.reasoning_details,
            Some(expected_reasoning),
            "recovery must preserve typed reasoning_details onto the recovered response"
        );
    }

    #[test]
    fn provider_tool_arguments_parse_error_summary_falls_back_for_unknown_metadata() {
        let summary = provider_tool_arguments_parse_error_summary(
            "raw_provider_secret api_key=sk-live-secret malformed payload",
        );

        assert_eq!(
            summary,
            InvalidOutputReason::InvalidToolCallArguments.safe_summary()
        );
    }

    #[test]
    fn provider_tool_arguments_parse_error_summary_drops_raw_repair_detail() {
        let summary = provider_tool_arguments_parse_error_summary(
            "failed to parse tool-call arguments JSON: trailing characters at line 1 column 3\nRaw malformed tool-call arguments (verbatim, 42 bytes):\n{\"api_key\":\"sk-live-secret\"",
        );

        assert_eq!(
            summary,
            "failed to parse tool-call arguments JSON: trailing characters at line 1 column 3"
        );
    }

    #[test]
    fn provider_tool_arguments_parse_error_summary_rejects_unsafe_parser_detail() {
        let summary = provider_tool_arguments_parse_error_summary(
            "failed to parse tool-call arguments JSON: expected `,` or `}` at line 1 column 2",
        );

        assert_eq!(
            summary,
            InvalidOutputReason::InvalidToolCallArguments.safe_summary()
        );
    }

    #[test]
    fn provider_tool_repair_messages_preserves_reasoning_details_on_assistant_message() {
        use ironclaw_llm::{ReasoningDetail, ReasoningDetails};

        let expected_reasoning = ReasoningDetails {
            id: Some("thinking_456".to_string()),
            content: vec![ReasoningDetail::Encrypted(
                "encrypted_thinking_data".to_string(),
            )],
        };

        let response = ToolCompletionResponse {
            content: Some("Calling tool.".to_string()),
            tool_calls: vec![ToolCall {
                id: "call_1".to_string(),
                name: "demo__echo".to_string(),
                arguments: serde_json::json!({"message": "hello"}),
                reasoning: None,
                signature: None,
                arguments_parse_error: None,
            }],
            input_tokens: 1,
            output_tokens: 1,
            finish_reason: FinishReason::ToolUse,
            cache_read_input_tokens: 0,
            cache_creation_input_tokens: 0,
            reasoning: Some("text reasoning".to_string()),
            reasoning_details: Some(expected_reasoning.clone()),
        };

        let messages = provider_tool_repair_messages(&response, "tool arguments exceeded limit");

        let repair_assistant = messages
            .iter()
            .find(|m| m.role == Role::Assistant && m.tool_calls.is_some())
            .expect("repair messages must include an assistant tool call replay");

        assert_eq!(
            repair_assistant.reasoning_details,
            Some(expected_reasoning),
            "repaired assistant message must preserve typed reasoning_details"
        );
    }
}
