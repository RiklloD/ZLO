//! Adapters that hand the deployment's embedding provider to its consumers:
//! native memory's embedding port and the OpenAI-compatible `/v1/embeddings`
//! port. Building the provider (registry resolution, the late-bound operator
//! key source) is `ironclaw_operator::embeddings`; retry classification is
//! `ironclaw_llm`'s `EmbeddingError::is_transient`. Only the adapters stay here:
//! composition is the layer that may name both `ironclaw_memory_native` and
//! `ironclaw_openai_compat`.

use std::sync::Arc;

use async_trait::async_trait;
use ironclaw_host_api::ids::InvocationId;
use ironclaw_host_api::resource::ResourceScope;
use ironclaw_llm::embeddings::{EmbeddingError, EmbeddingProvider, EmbeddingRequest};
use ironclaw_loop_host::BudgetedEmbeddingProvider;
use ironclaw_openai_compat::{
    OpenAiCompatAuthenticatedCaller, OpenAiCompatEmbeddingBatch, OpenAiCompatEmbeddingModel,
    OpenAiCompatEmbeddings, OpenAiCompatErrorKind, OpenAiCompatHttpError,
};

use crate::RebornBuildError;

const LOG_TARGET: &str = "ironclaw_reborn::embeddings";

/// `[embeddings]` under a usage budget bound where the model-call accountant is.
#[derive(Debug, Clone)]
pub(crate) struct DeploymentEmbeddings {
    pub(crate) assembly: ironclaw_operator::embeddings::EmbeddingAssembly,
    pub(crate) budget: ironclaw_loop_host::EmbeddingBudgetSlot,
}

/// Resolve `[embeddings]`; a section that does not resolve fails startup.
pub(crate) fn build_embedding_assembly(
    section: &ironclaw_config::EmbeddingsSection,
    providers_file: Option<&std::path::Path>,
) -> Result<DeploymentEmbeddings, RebornBuildError> {
    let budget = ironclaw_loop_host::EmbeddingBudgetSlot::default();
    let (slot, price) = (budget.clone(), section.price_per_1k_tokens_usd);
    let assembly = ironclaw_operator::embeddings::build_embedding_assembly(section, providers_file)
        .map_err(invalid_embeddings)?
        .decorate(|inner| Arc::new(BudgetedEmbeddingProvider::priced(inner, slot, price)));
    Ok(DeploymentEmbeddings { assembly, budget })
}

fn invalid_embeddings(error: impl std::fmt::Display) -> RebornBuildError {
    RebornBuildError::InvalidConfig {
        reason: format!("[embeddings]: {error}"),
    }
}

/// Native memory's embedding port over the deployment's embedding provider.
struct MemoryEmbedderAdapter {
    provider: Arc<dyn EmbeddingProvider>,
    fingerprint: ironclaw_memory_native::MemoryEmbeddingFingerprint,
}

/// The memory port over `provider`. Fails startup when the provider's
/// vector-space fingerprint is not storable (empty, too long, control chars).
pub(crate) fn memory_embedder(
    provider: Arc<dyn EmbeddingProvider>,
) -> Result<Arc<dyn ironclaw_memory_native::MemoryEmbedder>, RebornBuildError> {
    let fingerprint =
        ironclaw_memory_native::MemoryEmbeddingFingerprint::new(provider.fingerprint())
            .map_err(invalid_embeddings)?;
    Ok(Arc::new(MemoryEmbedderAdapter {
        provider,
        fingerprint,
    }))
}

fn memory_resource_scope(
    scope: &ironclaw_memory::MemoryDocumentScope,
) -> Result<ResourceScope, ironclaw_memory_native::MemoryEmbeddingError> {
    use ironclaw_host_api::ids::{AgentId, ProjectId, TenantId, UserId};
    let invalid = |error: ironclaw_host_api::error::HostApiError| {
        ironclaw_memory_native::MemoryEmbeddingError::new(format!("memory scope: {error}"))
    };
    Ok(ResourceScope {
        tenant_id: TenantId::new(scope.tenant_id()).map_err(invalid)?,
        user_id: UserId::new(scope.user_id()).map_err(invalid)?,
        agent_id: scope
            .agent_id()
            .map(AgentId::new)
            .transpose()
            .map_err(invalid)?,
        project_id: scope
            .project_id()
            .map(ProjectId::new)
            .transpose()
            .map_err(invalid)?,
        mission_id: None,
        thread_id: None,
        invocation_id: InvocationId::new(),
    })
}

#[async_trait]
impl ironclaw_memory_native::MemoryEmbedder for MemoryEmbedderAdapter {
    fn dimension(&self) -> u32 {
        self.provider.dimension()
    }

    fn max_batch(&self) -> usize {
        self.provider.limits().max_inputs
    }

    fn max_input_bytes(&self) -> usize {
        self.provider.limits().max_input_bytes
    }

    fn fingerprint(&self) -> ironclaw_memory_native::MemoryEmbeddingFingerprint {
        self.fingerprint.clone()
    }

    async fn embed(
        &self,
        scope: &ironclaw_memory::MemoryDocumentScope,
        texts: Vec<String>,
    ) -> Result<Vec<Vec<f32>>, ironclaw_memory_native::MemoryEmbeddingError> {
        let scope = memory_resource_scope(scope)?;
        self.provider
            .embed(EmbeddingRequest::new(scope, texts))
            .await
            .map(|response| response.embeddings)
            .map_err(|error| {
                use ironclaw_memory_native::MemoryEmbeddingError as E;
                if matches!(error, EmbeddingError::BudgetExhausted) {
                    E::budget_exhausted()
                } else if error.is_transient() {
                    E::transient(error.to_string(), error.retry_after())
                } else {
                    E::new(error.to_string())
                }
            })
    }
}

/// `POST /v1/embeddings` port over the deployment's embedding provider.
pub(crate) struct OpenAiCompatEmbeddingsAdapter {
    provider: Arc<dyn EmbeddingProvider>,
}

impl OpenAiCompatEmbeddingsAdapter {
    pub(crate) fn new(provider: Arc<dyn EmbeddingProvider>) -> Self {
        Self { provider }
    }
}

/// The `/v1/embeddings` port over an embedding provider — what
/// `build_openai_compat_route_mount` mounts, exposed so the integration tier
/// can mount the same adapter over a deterministic provider.
pub fn openai_compat_embeddings_port(
    provider: Arc<dyn EmbeddingProvider>,
) -> Arc<dyn OpenAiCompatEmbeddings> {
    Arc::new(OpenAiCompatEmbeddingsAdapter::new(provider))
}

fn caller_resource_scope(caller: &OpenAiCompatAuthenticatedCaller) -> ResourceScope {
    let scope = caller.scope();
    ResourceScope {
        tenant_id: scope.tenant_id().clone(),
        user_id: scope.user_id().clone(),
        agent_id: scope.agent_id().cloned(),
        project_id: scope.project_id().cloned(),
        mission_id: None,
        thread_id: None,
        invocation_id: InvocationId::new(),
    }
}

/// Provider failures are the deployment's, not the caller's: they map to
/// sanitized 503/429 errors, with the cause kept server-side in a debug log.
fn map_embedding_error(error: EmbeddingError) -> OpenAiCompatHttpError {
    tracing::debug!(target: LOG_TARGET, %error, "embedding request failed");
    match error {
        EmbeddingError::InvalidRequest { .. } => OpenAiCompatHttpError::invalid_request(None),
        EmbeddingError::RateLimited { .. } => {
            OpenAiCompatHttpError::from_kind(429, true, OpenAiCompatErrorKind::RateLimited, None)
        }
        EmbeddingError::BudgetExhausted => {
            OpenAiCompatHttpError::from_kind(429, false, OpenAiCompatErrorKind::RateLimited, None)
        }
        EmbeddingError::Http { .. }
        | EmbeddingError::Transport { .. }
        | EmbeddingError::InvalidResponse { .. } => OpenAiCompatHttpError::from_kind(
            503,
            true,
            OpenAiCompatErrorKind::ServiceUnavailable,
            None,
        ),
        EmbeddingError::MissingCredential { .. }
        | EmbeddingError::CredentialUnavailable { .. }
        | EmbeddingError::Unauthorized { .. }
        | EmbeddingError::BudgetUnavailable { .. }
        | EmbeddingError::InvalidConfig { .. } => OpenAiCompatHttpError::from_kind(
            503,
            false,
            OpenAiCompatErrorKind::ServiceUnavailable,
            None,
        ),
    }
}

#[async_trait]
impl OpenAiCompatEmbeddings for OpenAiCompatEmbeddingsAdapter {
    fn model(&self) -> OpenAiCompatEmbeddingModel {
        let limits = self.provider.limits();
        OpenAiCompatEmbeddingModel {
            id: self.provider.model_name().to_string(),
            dimension: self.provider.dimension(),
            max_inputs: limits.max_inputs,
            max_input_bytes: limits.max_input_bytes,
        }
    }

    async fn embed(
        &self,
        caller: &OpenAiCompatAuthenticatedCaller,
        inputs: Vec<String>,
    ) -> Result<OpenAiCompatEmbeddingBatch, OpenAiCompatHttpError> {
        let response = self
            .provider
            .embed(EmbeddingRequest::new(caller_resource_scope(caller), inputs))
            .await
            .map_err(map_embedding_error)?;
        Ok(OpenAiCompatEmbeddingBatch {
            embeddings: response.embeddings,
            prompt_tokens: response.usage.prompt_tokens,
            total_tokens: response.usage.total_tokens,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unresolvable_section_fails_startup_with_a_config_error() {
        let section = ironclaw_config::EmbeddingsSection {
            provider: "anthropic".to_string(),
            model: "text-embedding-3-small".to_string(),
            dimension: None,
            base_url: None,
            price_per_1k_tokens_usd: None,
        };
        let error = build_embedding_assembly(&section, None).unwrap_err();
        assert!(error.to_string().contains("[embeddings]"), "{error}");
    }

    #[test]
    fn provider_failures_never_surface_as_caller_errors() {
        let cases = [
            (EmbeddingError::RateLimited { retry_after: None }, 429),
            (EmbeddingError::BudgetExhausted, 429),
            (EmbeddingError::Http { status: 500 }, 503),
            (EmbeddingError::Unauthorized { status: 401 }, 503),
            (
                EmbeddingError::MissingCredential {
                    provider_id: "openai".to_string(),
                },
                503,
            ),
        ];
        for (error, status) in cases {
            assert_eq!(map_embedding_error(error).status_code(), status);
        }
    }
}
