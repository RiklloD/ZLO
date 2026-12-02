//! The deployment's embedding provider, keyed by the operator-stored API key.
//!
//! Deployment shape only: the `[embeddings]` section picks a registry provider
//! and model; `ironclaw_llm` resolves and implements it; the API key is the
//! operator-stored key of that provider, read through [`LlmKeyStore`] per call
//! (cached briefly). No section means no provider and no consumer changes
//! behavior.
//!
//! The memory provider is resolved before durable storage exists, so the key
//! store is *bound late*: [`EmbeddingAssembly::bind_key_store`] runs once the
//! runtime's secret store is built. A call before that fails with
//! `CredentialUnavailable` — never with a silently keyless request.
//!
//! The built provider is metered ([`crate::MetricsEmbeddingProvider`], the
//! `llm_*` families with `kind="embedding"`); composition layers the usage
//! budget on top with [`EmbeddingAssembly::decorate`].

use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use ironclaw_llm::ProviderRegistry;
use ironclaw_llm::embeddings::{
    EmbeddingCredentialSource, EmbeddingError, EmbeddingProvider, EmbeddingsConfig,
    OpenAiCompatibleEmbeddings,
};
use secrecy::SecretString;

use crate::LlmKeyStore;

const LOG_TARGET: &str = "ironclaw_reborn::embeddings";
/// How long a read key is reused before the store is consulted again.
const KEY_CACHE_TTL: Duration = Duration::from_secs(30);

/// The built embedding provider plus the late-bound key slot it reads from.
#[derive(Clone)]
pub struct EmbeddingAssembly {
    provider: Arc<dyn EmbeddingProvider>,
    keys: Arc<OnceLock<LlmKeyStore>>,
}

impl std::fmt::Debug for EmbeddingAssembly {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EmbeddingAssembly")
            .field("model", &self.provider.model_name())
            .field("dimension", &self.provider.dimension())
            .field("key_store_bound", &self.keys.get().is_some())
            .finish()
    }
}

impl EmbeddingAssembly {
    pub fn provider(&self) -> Arc<dyn EmbeddingProvider> {
        Arc::clone(&self.provider)
    }

    /// Wrap the provider every consumer receives (e.g. in a usage-budget
    /// decorator). The key slot is unchanged.
    #[must_use]
    pub fn decorate(
        self,
        layer: impl FnOnce(Arc<dyn EmbeddingProvider>) -> Arc<dyn EmbeddingProvider>,
    ) -> Self {
        Self {
            provider: layer(self.provider),
            keys: self.keys,
        }
    }

    /// Bind the operator key store once the runtime's secret store exists.
    /// Idempotent: a second bind is ignored.
    pub fn bind_key_store(&self, keys: LlmKeyStore) {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "OnceLock first bind wins; every build binds the same runtime secret store"
        )]
        let _ = self.keys.set(keys);
    }
}

/// Resolve `[embeddings]` against the provider registry and build the
/// production provider. A section that does not resolve is an error.
pub fn build_embedding_assembly(
    section: &ironclaw_config::EmbeddingsSection,
    providers_file: Option<&Path>,
) -> Result<EmbeddingAssembly, EmbeddingError> {
    let registry = ProviderRegistry::load_from_path(providers_file);
    let config = EmbeddingsConfig {
        provider_id: section.provider.clone(),
        model: section.model.clone(),
        dimension: section.dimension,
        base_url: section.base_url.clone(),
    };
    let endpoint = config.resolve(&registry)?;
    let keys = Arc::new(OnceLock::new());
    let credentials = Arc::new(OperatorEmbeddingKeySource {
        provider_id: endpoint.provider_id.clone(),
        keys: Arc::clone(&keys),
        cache: Mutex::new(None),
    });
    tracing::debug!(
        target: LOG_TARGET,
        provider = %endpoint.provider_id,
        model = %endpoint.model,
        dimension = endpoint.dimension,
        "embedding provider configured"
    );
    let provider_id = endpoint.provider_id.clone();
    let provider = OpenAiCompatibleEmbeddings::production(endpoint, credentials)?;
    let metered = crate::MetricsEmbeddingProvider::new(
        Arc::new(provider),
        provider_id,
        crate::operator_metrics(),
    );
    Ok(EmbeddingAssembly {
        provider: Arc::new(metered),
        keys,
    })
}

struct CachedKey {
    read_at: Instant,
    key: Option<SecretString>,
}

/// The operator-stored API key of the embedding provider's registry id.
struct OperatorEmbeddingKeySource {
    provider_id: String,
    keys: Arc<OnceLock<LlmKeyStore>>,
    cache: Mutex<Option<CachedKey>>,
}

#[async_trait]
impl EmbeddingCredentialSource for OperatorEmbeddingKeySource {
    async fn api_key(&self) -> Result<Option<SecretString>, EmbeddingError> {
        {
            let cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(cached) = cache.as_ref()
                && cached.read_at.elapsed() < KEY_CACHE_TTL
            {
                return Ok(cached.key.clone());
            }
        }
        let Some(keys) = self.keys.get() else {
            return Err(EmbeddingError::CredentialUnavailable {
                reason: "the secret store is not ready".to_string(),
            });
        };
        let key = keys.read(&self.provider_id).await.map_err(|error| {
            EmbeddingError::CredentialUnavailable {
                reason: error.to_string(),
            }
        })?;
        *self.cache.lock().unwrap_or_else(PoisonError::into_inner) = Some(CachedKey {
            read_at: Instant::now(),
            key: key.clone(),
        });
        Ok(key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unresolvable_section_is_a_config_error() {
        let section = ironclaw_config::EmbeddingsSection {
            provider: "anthropic".to_string(),
            model: "text-embedding-3-small".to_string(),
            dimension: None,
            base_url: None,
            price_per_1k_tokens_usd: None,
        };
        assert!(build_embedding_assembly(&section, None).is_err());
    }

    #[tokio::test]
    async fn key_source_fails_closed_until_the_secret_store_is_bound() {
        let source = OperatorEmbeddingKeySource {
            provider_id: "openai".to_string(),
            keys: Arc::new(OnceLock::new()),
            cache: Mutex::new(None),
        };
        assert!(matches!(
            source.api_key().await,
            Err(EmbeddingError::CredentialUnavailable { .. })
        ));
    }
}
