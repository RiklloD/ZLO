//! LLM request metrics at the outermost position of the provider chain.

use std::sync::Arc;
use std::time::Instant;

use async_trait::async_trait;
use ironclaw_llm::provider_routing::ModelRoute;
use ironclaw_llm::{
    CompletionRequest, CompletionResponse, CompletionStreamSink, LlmError, LlmProvider,
    ModelFallbackRoute, ModelMetadata, ToolCompletionRequest, ToolCompletionResponse,
};
use rust_decimal::Decimal;

use super::{LlmRequestLabels, LlmResponseRecord, LlmTokenUsage, OperatorMetrics};

/// Wraps the composed provider chain and records one sample per completion
/// call: provider and served model as labels, token usage on success (a
/// response-cache replay is counted as a hit instead), a closed-vocabulary
/// error kind on failure. Every other method delegates
/// unchanged — a wrapper delegates the complete provider trait
/// (`ironclaw_llm/CONTRACT.md`).
///
/// Labels come from request-scoped evidence, not from the chain's metadata
/// methods (which describe the primary):
///
/// - **provider** — a routed request (`"<provider_id>::<model>"`, the
///   [`ModelRoute`] the `ProviderRouter` dispatches on) is attributed to the
///   provider it names; any other request to the chain's own `provider_id()`
///   (`failover` when the chain is a failover set).
/// - **model** — the response's `served_by_model` when a failover chain
///   stamped one (the provider that served this very request), otherwise
///   `effective_model_name` for the request.
pub struct MetricsLlmProvider {
    inner: Arc<dyn LlmProvider>,
    metrics: Arc<OperatorMetrics>,
}

impl MetricsLlmProvider {
    pub fn new(inner: Arc<dyn LlmProvider>, metrics: Arc<OperatorMetrics>) -> Self {
        Self { inner, metrics }
    }

    fn record<T>(
        &self,
        requested_model: Option<&str>,
        started: Instant,
        result: &Result<T, LlmError>,
        usage: impl FnOnce(&T) -> LlmResponseRecord,
        served_by: impl FnOnce(&T) -> Option<&str>,
    ) {
        let elapsed = started.elapsed();
        let outcome = match result {
            Ok(response) => Ok(usage(response)),
            Err(error) => Err(llm_error_kind(error)),
        };
        let routed_provider = requested_model
            .and_then(ModelRoute::parse)
            .and_then(|route| route.provider_id().map(str::to_string));
        let (provider, provider_configured) = match routed_provider {
            Some(provider) => (provider, false),
            None => (self.inner.provider_id(), true),
        };
        let model = result
            .as_ref()
            .ok()
            .and_then(served_by)
            .map(str::to_string)
            .unwrap_or_else(|| self.inner.effective_model_name(requested_model));
        self.metrics.record_llm_request(
            LlmRequestLabels {
                provider: &provider,
                provider_configured,
                model: &model,
            },
            outcome,
            elapsed,
        );
    }
}

fn completion_usage(response: &CompletionResponse) -> LlmResponseRecord {
    if !response.usage_source.is_provider() {
        // Replayed by `CachedProvider`: its counts were counted when the
        // provider first served them.
        return LlmResponseRecord::ResponseCacheHit;
    }
    LlmResponseRecord::Provider(LlmTokenUsage {
        input: u64::from(response.input_tokens),
        output: u64::from(response.output_tokens),
        cache_read: u64::from(response.cache_read_input_tokens),
        cache_write: u64::from(response.cache_creation_input_tokens),
    })
}

/// Tool completions are never served from the response cache.
fn tool_completion_usage(response: &ToolCompletionResponse) -> LlmResponseRecord {
    LlmResponseRecord::Provider(LlmTokenUsage {
        input: u64::from(response.input_tokens),
        output: u64::from(response.output_tokens),
        cache_read: u64::from(response.cache_read_input_tokens),
        cache_write: u64::from(response.cache_creation_input_tokens),
    })
}

/// Stable, payload-free error label. Never the error's `Display`, which can
/// carry provider reasons.
fn llm_error_kind(error: &LlmError) -> &'static str {
    match error {
        LlmError::RequestFailed { .. } => "request_failed",
        LlmError::ProviderNotConfigured { .. } => "provider_not_configured",
        LlmError::InvalidRequest { .. } => "invalid_request",
        LlmError::RateLimited { .. } => "rate_limited",
        LlmError::BadGateway { .. } => "bad_gateway",
        LlmError::InvalidResponse { .. } => "invalid_response",
        LlmError::EmptyResponse { .. } => "empty_response",
        LlmError::StreamInterrupted { .. } => "stream_interrupted",
        LlmError::ContextLengthExceeded { .. } => "context_length_exceeded",
        LlmError::ModelNotAvailable { .. } => "model_not_available",
        LlmError::QuotaExceeded { .. } => "quota_exceeded",
        LlmError::AuthFailed { .. } => "auth_failed",
        LlmError::SessionExpired { .. } => "session_expired",
        LlmError::SessionRenewalFailed { .. } => "session_renewal_failed",
        LlmError::Http(_) => "http",
        LlmError::Json(_) => "json",
        LlmError::Io(_) => "io",
    }
}

#[async_trait]
impl LlmProvider for MetricsLlmProvider {
    fn provider_id(&self) -> String {
        self.inner.provider_id()
    }

    fn model_name(&self) -> &str {
        self.inner.model_name()
    }

    fn cost_per_token(&self) -> (Decimal, Decimal) {
        self.inner.cost_per_token()
    }

    async fn complete(&self, request: CompletionRequest) -> Result<CompletionResponse, LlmError> {
        let requested = request.model.clone();
        let started = Instant::now();
        let result = self.inner.complete(request).await;
        self.record(
            requested.as_deref(),
            started,
            &result,
            completion_usage,
            |response| response.served_by_model.as_deref(),
        );
        result
    }

    async fn complete_streaming(
        &self,
        request: CompletionRequest,
        sink: Arc<dyn CompletionStreamSink>,
    ) -> Result<CompletionResponse, LlmError> {
        let requested = request.model.clone();
        let started = Instant::now();
        let result = self.inner.complete_streaming(request, sink).await;
        self.record(
            requested.as_deref(),
            started,
            &result,
            completion_usage,
            |response| response.served_by_model.as_deref(),
        );
        result
    }

    async fn complete_with_tools(
        &self,
        request: ToolCompletionRequest,
    ) -> Result<ToolCompletionResponse, LlmError> {
        let requested = request.model.clone();
        let started = Instant::now();
        let result = self.inner.complete_with_tools(request).await;
        self.record(
            requested.as_deref(),
            started,
            &result,
            tool_completion_usage,
            |response| response.served_by_model.as_deref(),
        );
        result
    }

    async fn complete_with_tools_streaming(
        &self,
        request: ToolCompletionRequest,
        sink: Arc<dyn CompletionStreamSink>,
    ) -> Result<ToolCompletionResponse, LlmError> {
        let requested = request.model.clone();
        let started = Instant::now();
        let result = self
            .inner
            .complete_with_tools_streaming(request, sink)
            .await;
        self.record(
            requested.as_deref(),
            started,
            &result,
            tool_completion_usage,
            |response| response.served_by_model.as_deref(),
        );
        result
    }

    async fn list_models(&self) -> Result<Vec<String>, LlmError> {
        self.inner.list_models().await
    }

    async fn list_model_catalog(
        &self,
    ) -> Result<Vec<ironclaw_llm::models::DiscoveredModel>, LlmError> {
        self.inner.list_model_catalog().await
    }

    async fn model_metadata(&self) -> Result<ModelMetadata, LlmError> {
        self.inner.model_metadata().await
    }

    fn effective_model_name(&self, requested_model: Option<&str>) -> String {
        self.inner.effective_model_name(requested_model)
    }

    fn fallback_route(
        &self,
        fallback_index: u32,
        requested_model: Option<&str>,
    ) -> Result<ModelFallbackRoute, LlmError> {
        self.inner.fallback_route(fallback_index, requested_model)
    }

    fn active_model_name(&self) -> String {
        self.inner.active_model_name()
    }

    fn set_model(&self, model: &str) -> Result<(), LlmError> {
        self.inner.set_model(model)
    }

    fn calculate_cost(&self, input_tokens: u32, output_tokens: u32) -> Decimal {
        self.inner.calculate_cost(input_tokens, output_tokens)
    }

    fn cache_write_multiplier(&self) -> Decimal {
        self.inner.cache_write_multiplier()
    }

    fn cache_read_discount(&self) -> Decimal {
        self.inner.cache_read_discount()
    }
}
