//! Embedding request metrics, beside the chat metrics in [`super::llm`].
//!
//! Embedding calls land in the same families as chat calls —
//! `ironclaw_llm_requests_total`, `ironclaw_llm_request_duration_seconds`,
//! `ironclaw_llm_errors_total` — and their tokens in
//! `ironclaw_llm_tokens_total` under the closed `kind="embedding"`, so an
//! operator separates them by `kind` (and by the embedding model label)
//! without a parallel family. Their USD cost is charged to the same usage
//! budget ledger chat spend is (`ironclaw_loop_host::BudgetedEmbeddingProvider`).

use std::sync::Arc;
use std::time::Instant;

use async_trait::async_trait;
use ironclaw_llm::embeddings::{
    EmbeddingError, EmbeddingLimits, EmbeddingProvider, EmbeddingRequest, EmbeddingResponse,
};

use super::{LlmRequestLabels, LlmResponseRecord, OperatorMetrics};

/// Wraps the deployment's embedding provider (innermost, so only calls that
/// reached the provider are counted — a call the usage budget refused never
/// does) and records one sample per call. Delegates every other method.
pub struct MetricsEmbeddingProvider {
    inner: Arc<dyn EmbeddingProvider>,
    provider_id: String,
    metrics: Arc<OperatorMetrics>,
}

impl MetricsEmbeddingProvider {
    /// `provider_id` is the registry id serving the embeddings (`openai`,
    /// `ollama`, …) — the trait has no provider identity of its own.
    pub fn new(
        inner: Arc<dyn EmbeddingProvider>,
        provider_id: impl Into<String>,
        metrics: Arc<OperatorMetrics>,
    ) -> Self {
        Self {
            inner,
            provider_id: provider_id.into(),
            metrics,
        }
    }
}

/// Stable, payload-free error label.
fn embedding_error_kind(error: &EmbeddingError) -> &'static str {
    match error {
        EmbeddingError::InvalidRequest { .. } => "invalid_request",
        EmbeddingError::InvalidConfig { .. } => "invalid_config",
        EmbeddingError::MissingCredential { .. } | EmbeddingError::Unauthorized { .. } => {
            "auth_failed"
        }
        EmbeddingError::CredentialUnavailable { .. } => "credential_unavailable",
        EmbeddingError::RateLimited { .. } => "rate_limited",
        EmbeddingError::Http { .. } => "http",
        EmbeddingError::Transport { .. } => "transport",
        EmbeddingError::InvalidResponse { .. } => "invalid_response",
        EmbeddingError::BudgetExhausted | EmbeddingError::BudgetUnavailable { .. } => "budget",
    }
}

#[async_trait]
impl EmbeddingProvider for MetricsEmbeddingProvider {
    fn model_name(&self) -> &str {
        self.inner.model_name()
    }

    fn dimension(&self) -> u32 {
        self.inner.dimension()
    }

    fn limits(&self) -> EmbeddingLimits {
        self.inner.limits()
    }

    fn fingerprint(&self) -> String {
        self.inner.fingerprint()
    }

    fn estimate_input_tokens(&self, request: &EmbeddingRequest) -> u64 {
        self.inner.estimate_input_tokens(request)
    }

    async fn embed(&self, request: EmbeddingRequest) -> Result<EmbeddingResponse, EmbeddingError> {
        let started = Instant::now();
        let result = self.inner.embed(request).await;
        let outcome = match &result {
            Ok(response) => Ok(LlmResponseRecord::Embedding {
                input_tokens: match response.usage.prompt_tokens {
                    0 => response.usage.total_tokens,
                    prompt => prompt,
                },
            }),
            Err(error) => Err(embedding_error_kind(error)),
        };
        self.metrics.record_llm_request(
            LlmRequestLabels {
                provider: &self.provider_id,
                provider_configured: true,
                model: self.inner.model_name(),
            },
            outcome,
            started.elapsed(),
        );
        result
    }
}
