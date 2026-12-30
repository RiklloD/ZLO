//! Per-thread provider routing for IronClaw's own loop.
//!
//! [`RebornProviderRoutes`] is both halves of it: the source the model
//! gateway's `ProviderRouter` asks for a provider's client, and the list of
//! routable providers with their models that the model picker shows. A
//! provider is routable when the operator stored a key for it; the ChatGPT
//! plan, which has no key, when it is signed in and not the active one.
//!
//! Clients and model lists are cached for [`CACHE_TTL`], so a key or catalog
//! edit reaches new turns within that window without a restart.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use ironclaw_config::{LlmSlotSelection, RebornBootConfig};
use ironclaw_llm::provider_routing::RoutedProviderSource;
use ironclaw_llm::reasoning_effort;
use ironclaw_llm::registry::{ProviderDefinition, ProviderProtocol, ProviderRegistry};
use ironclaw_llm::{LlmError, LlmProvider, SessionManager};
use ironclaw_product_contracts::operator_llm::{NativeModelRoute, NativeModelRoutes};

use crate::LlmKeyStore;
use crate::llm_admin::llm_catalog::{
    RebornLlmCatalogError, apply_stored_api_key, resolve_llm_selection_allow_missing_key,
};

const CACHE_TTL: Duration = Duration::from_secs(600);
const LIST_MODELS_TIMEOUT: Duration = Duration::from_secs(8);

type Cache<T> = Mutex<HashMap<String, (Instant, T)>>;

pub struct RebornProviderRoutes {
    providers_path: PathBuf,
    config_path: PathBuf,
    keys: LlmKeyStore,
    session: Arc<SessionManager>,
    clients: Cache<Arc<dyn LlmProvider>>,
    models: Cache<Vec<String>>,
    /// The live (hot-swapped) default provider, bound once the gateway is
    /// assembled: it says whether turns run on a real provider or on the
    /// stand-in left when the configured default could not be built.
    live: OnceLock<Arc<dyn LlmProvider>>,
}

impl RebornProviderRoutes {
    pub fn new(boot: &RebornBootConfig, keys: LlmKeyStore, session: Arc<SessionManager>) -> Self {
        Self {
            providers_path: boot.home().providers_file_path(),
            config_path: boot.home().config_file_path(),
            keys,
            session,
            clients: Mutex::default(),
            models: Mutex::default(),
            live: OnceLock::new(),
        }
    }

    /// Bind the live default provider (the swappable handle the gateway
    /// drives). A second bind is ignored: the handle itself swaps.
    pub fn bind_live_provider(&self, provider: Arc<dyn LlmProvider>) {
        // silent-ok: the first bound handle is the one the gateway drives.
        let _already_bound = self.live.set(provider);
    }

    fn registry(&self) -> Result<ProviderRegistry, String> {
        ProviderRegistry::try_load_from_path(Some(self.providers_path.as_path()))
            .map_err(|error| error.to_string())
    }

    /// The provider ZLO's default model is on, from the config file.
    fn active_id(&self) -> Option<String> {
        // silent-ok: an unreadable config reads as no active provider, as in
        // `primary`.
        ironclaw_config::RebornConfigFile::load(&self.config_path)
            .ok()
            .flatten()
            .and_then(|file| file.default_llm_slot().and_then(|s| s.provider_id.clone()))
    }

    /// The ChatGPT plan's sign-in is on this computer.
    fn plan_signed_in(&self, def: &ProviderDefinition) -> bool {
        let selection = LlmSlotSelection {
            provider_id: Some(def.id.clone()),
            ..Default::default()
        };
        // silent-ok: what cannot be resolved cannot run a turn either.
        resolve_llm_selection_allow_missing_key(&selection, Some(self.providers_path.as_path()))
            .ok()
            .and_then(|config| config.openai_codex)
            .is_some_and(|codex| codex.session_path.exists())
    }

    /// The plan as one of several to pick, while another provider is active.
    async fn plan_route(&self, def: &ProviderDefinition) -> NativeModelRoute {
        // Its list needs no client (see `primary`).
        let models = ironclaw_llm::openai_codex_provider::plan_models(&def.default_model).await;
        let (efforts, model_efforts) = efforts_for(def, &models);
        NativeModelRoute {
            provider_id: def.id.clone(),
            name: display_name(def),
            models,
            efforts,
            model_efforts,
        }
    }

    async fn route_for(&self, def: &ProviderDefinition) -> NativeModelRoute {
        let name = display_name(def);
        let models = self.models_for(def).await;
        let (efforts, model_efforts) = efforts_for(def, &models);
        NativeModelRoute {
            provider_id: def.id.clone(),
            name,
            models,
            efforts,
            model_efforts,
        }
    }

    async fn models_for(&self, def: &ProviderDefinition) -> Vec<String> {
        if let Some(hit) = cached(&self.models, &def.id) {
            return hit;
        }
        let listed = match self.provider(&def.id).await {
            Ok(client) => tokio::time::timeout(LIST_MODELS_TIMEOUT, client.list_models()).await,
            Err(error) => Ok(Err(error)),
        };
        let (mut models, cacheable) = match listed {
            Ok(Ok(models)) if !models.is_empty() => (models, true),
            Ok(Ok(_)) => {
                tracing::debug!(provider_id = %def.id, "model list returned empty; using the default model");
                (Vec::new(), false)
            }
            Ok(Err(error)) => {
                tracing::debug!(provider_id = %def.id, %error, "model list unavailable; using the default model");
                (Vec::new(), false)
            }
            Err(_) => {
                tracing::debug!(provider_id = %def.id, "model list timed out; using the default model");
                (Vec::new(), false)
            }
        };
        if !models.contains(&def.default_model) {
            models.insert(0, def.default_model.clone());
        }
        if cacheable {
            store(&self.models, &def.id, models.clone());
        }
        models
    }
}

/// The efforts of a provider's default model, and of each listed model
/// (`ironclaw_llm` knows which levels each model takes on each protocol).
fn efforts_for(
    def: &ProviderDefinition,
    models: &[String],
) -> (Vec<String>, BTreeMap<String, Vec<String>>) {
    let of = |model: &str| reasoning_effort::efforts_for(def.protocol, &def.id, model);
    let per_model = models.iter().map(|m| (m.clone(), of(m))).collect();
    (of(&def.default_model), per_model)
}

fn cached<T: Clone>(cache: &Cache<T>, key: &str) -> Option<T> {
    let map = cache.lock().unwrap_or_else(PoisonError::into_inner);
    map.get(key)
        .filter(|(at, _)| at.elapsed() < CACHE_TTL)
        .map(|(_, value)| value.clone())
}

fn store<T>(cache: &Cache<T>, key: &str, value: T) {
    cache
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(key.to_string(), (Instant::now(), value));
}

fn route_error(provider_id: &str, reason: impl Into<String>) -> LlmError {
    LlmError::RequestFailed {
        provider: provider_id.to_string(),
        reason: reason.into(),
    }
}

/// A provider the catalog cannot build from the current configuration (an
/// unknown id — a CLI runtime id reaching IronClaw's own loop is one — or an
/// unbuildable entry) is a configuration fault, not an availability one: the
/// model gateway fails the run at once instead of retrying it.
fn catalog_route_error(provider_id: &str, error: &RebornLlmCatalogError) -> LlmError {
    if error.is_configuration_fault() {
        return LlmError::ProviderNotConfigured {
            provider: provider_id.to_string(),
            reason: error.to_string(),
        };
    }
    route_error(provider_id, error.to_string())
}

#[async_trait]
impl RoutedProviderSource for RebornProviderRoutes {
    async fn provider(&self, provider_id: &str) -> Result<Arc<dyn LlmProvider>, LlmError> {
        // The plan is active again: its live client alone keeps the sign-in
        // fresh, a second one could rotate the token under it.
        if let Some(live) = self.live.get()
            && !is_unconfigured_stand_in(live.as_ref())
            && self.active_id().as_deref() == Some(provider_id)
            && self
                .registry()
                .ok() // silent-ok: read again below, where it is an error
                .and_then(|r| r.find(provider_id).map(|def| def.protocol))
                == Some(ProviderProtocol::OpenAiCodex)
        {
            return Ok(Arc::clone(live));
        }
        if let Some(hit) = cached(&self.clients, provider_id) {
            return Ok(hit);
        }
        let selection = LlmSlotSelection {
            provider_id: Some(provider_id.to_string()),
            ..Default::default()
        };
        let mut config = resolve_llm_selection_allow_missing_key(
            &selection,
            Some(self.providers_path.as_path()),
        )
        .map_err(|error| catalog_route_error(provider_id, &error))?;
        let key = self
            .keys
            .read(provider_id)
            .await
            .map_err(|error| route_error(provider_id, error.to_string()))?;
        if let Some(key) = key {
            apply_stored_api_key(&mut config, key);
        }
        let (client, ..) =
            ironclaw_llm::build_provider_chain(&config, Arc::clone(&self.session)).await?;
        store(&self.clients, provider_id, Arc::clone(&client));
        Ok(client)
    }
}

/// The short name a model picker shows for a provider: its setup name, or
/// "ChatGPT" for the ChatGPT plan, else the catalog description.
fn display_name(def: &ProviderDefinition) -> String {
    if def.protocol == ProviderProtocol::OpenAiCodex {
        return "ChatGPT".to_string();
    }
    def.setup
        .as_ref()
        .map(|setup| setup.display_name().to_string())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| def.description.clone())
}

/// The stand-in a boot without a working default runs on: it names itself
/// [`ironclaw_llm::UNCONFIGURED_PROVIDER_ID`] and answers every call with
/// "not configured".
fn is_unconfigured_stand_in(provider: &dyn LlmProvider) -> bool {
    provider.provider_id() == ironclaw_llm::UNCONFIGURED_PROVIDER_ID
        || provider
            .model_name()
            .eq_ignore_ascii_case(ironclaw_llm::UNCONFIGURED_PROVIDER_ID)
}

#[async_trait]
impl NativeModelRoutes for RebornProviderRoutes {
    async fn routes(&self) -> Vec<NativeModelRoute> {
        // silent-ok: the picker shows the active provider alone when the
        // catalog or the key store cannot be read; the cause is logged.
        let ids = match self.keys.stored_provider_ids().await {
            Ok(ids) => ids,
            Err(error) => {
                tracing::debug!(%error, "routable providers: key store unavailable");
                return Vec::new();
            }
        };
        let registry = match self.registry() {
            Ok(registry) => registry,
            Err(error) => {
                tracing::debug!(%error, "routable providers: catalog unavailable");
                return Vec::new();
            }
        };
        let mut routes = Vec::new();
        // `all()` keeps both a built-in and a `providers.json` entry with the
        // same id; `find` returns the one that wins, so each id lists once.
        let mut seen = std::collections::HashSet::new();
        let defs = registry
            .all()
            .iter()
            .filter(|def| ids.contains(&def.id) && seen.insert(def.id.clone()))
            .filter_map(|def| registry.find(&def.id));
        for def in defs {
            routes.push(self.route_for(def).await);
        }
        let active = self.active_id();
        for def in registry.all() {
            if def.protocol == ProviderProtocol::OpenAiCodex
                && active.as_deref() != Some(def.id.as_str())
                && !routes.iter().any(|route| route.provider_id == def.id)
                && self.plan_signed_in(def)
            {
                routes.push(self.plan_route(def).await);
            }
        }
        routes.sort_by_key(|route| route.name.to_lowercase());
        routes
    }

    async fn primary_authenticated(&self) -> bool {
        self.live
            .get()
            .is_none_or(|live| !is_unconfigured_stand_in(live.as_ref()))
    }

    async fn provider_ready(&self, provider_id: &str) -> bool {
        // silent-ok: an unreadable catalog or key store reads as not ready,
        // so sync keeps this computer's own default.
        let Some(def) = self
            .registry()
            .ok()
            .and_then(|r| r.find(provider_id).cloned())
        else {
            return false;
        };
        if self
            .keys
            .stored_provider_ids()
            .await
            .is_ok_and(|ids| ids.contains(&def.id))
        {
            return true;
        }
        let selection = LlmSlotSelection {
            provider_id: Some(def.id.clone()),
            ..Default::default()
        };
        let resolved = resolve_llm_selection_allow_missing_key(
            &selection,
            Some(self.providers_path.as_path()),
        );
        match def.protocol {
            ProviderProtocol::OpenAiCodex => self.plan_signed_in(&def),
            ProviderProtocol::GeminiOauth => resolved
                .ok()
                .and_then(|c| c.gemini_oauth)
                .is_some_and(|c| c.credentials_path.exists()),
            protocol => !def.api_key_required && !protocol.has_dedicated_config(),
        }
    }

    async fn primary(&self) -> Option<NativeModelRoute> {
        // silent-ok: the picker offers the active provider's default model
        // alone when its config or the catalog cannot be read.
        let active = ironclaw_config::RebornConfigFile::load(&self.config_path)
            .ok()
            .flatten()
            .and_then(|file| file.default_llm_slot().cloned())?;
        let registry = self.registry().ok()?;
        let def = registry.find(active.provider_id.as_deref()?)?;
        if def.protocol == ProviderProtocol::OpenAiCodex {
            // A second plan client could refresh (and rotate) the OAuth
            // token under the live one; the plan's list needs no client.
            let configured = active.model.as_deref().unwrap_or(&def.default_model);
            let models = ironclaw_llm::openai_codex_provider::plan_models(configured).await;
            let (efforts, model_efforts) = efforts_for(def, &models);
            return Some(NativeModelRoute {
                provider_id: def.id.clone(),
                name: display_name(def),
                models,
                efforts,
                model_efforts,
            });
        }
        let mut route = self.route_for(def).await;
        // The configured model leads the list (the profile's model).
        if let Some(model) = active.model.filter(|m| !m.is_empty()) {
            route.models.retain(|m| *m != model);
            route
                .model_efforts
                .entry(model.clone())
                .or_insert_with(|| reasoning_effort::efforts_for(def.protocol, &def.id, &model));
            route.models.insert(0, model);
        }
        Some(route)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ironclaw_llm::provider_routing::ModelRoute;

    #[test]
    fn each_listed_model_carries_the_levels_it_takes() {
        let registry = ProviderRegistry::try_load_from_path(None).unwrap();
        let anthropic = registry.find("anthropic").unwrap();
        let models = vec![
            "claude-opus-5-5".to_string(),
            "claude-3-5-haiku".to_string(),
        ];
        let (default_efforts, per_model) = efforts_for(anthropic, &models);
        assert!(
            default_efforts.is_empty(),
            "the catalog default (Sonnet 4) has no effort knob"
        );
        assert_eq!(
            per_model["claude-opus-5-5"],
            ["low", "medium", "high", "max"]
        );
        assert!(per_model["claude-3-5-haiku"].is_empty());
    }

    fn routes_over_empty_home(dir: &tempfile::TempDir) -> RebornProviderRoutes {
        use ironclaw_config::{RebornHome, RebornProfile};
        use ironclaw_product_contracts::test_support::fakes::FakeOperatorSecretValueStore;
        let home = RebornHome::resolve_from_env_parts(
            Some(dir.path().as_os_str().to_os_string()),
            None,
            None,
        )
        .expect("home");
        let boot = RebornBootConfig::new(home, RebornProfile::Standalone);
        let session = Arc::new(SessionManager::new(ironclaw_llm::SessionConfig {
            auth_base_url: "https://private.near.ai".to_string(),
            session_path: dir.path().join("session.json"),
        }));
        RebornProviderRoutes::new(
            &boot,
            LlmKeyStore::new(Arc::new(FakeOperatorSecretValueStore::new())),
            session,
        )
    }

    /// Regression (live, 2026-12-01): a profile default on a CLI runtime
    /// (`claude-cli`) reached IronClaw's own loop as a route. The catalog
    /// does not know the id, and the miss rode `RequestFailed` — an
    /// availability error — so the run retried every minute, forever. A
    /// provider the catalog cannot build is a configuration fault.
    #[tokio::test]
    async fn a_provider_the_catalog_does_not_know_is_not_configured_not_unavailable() {
        let dir = tempfile::tempdir().expect("tempdir");
        let routes = routes_over_empty_home(&dir);
        let error = match routes.provider("claude-cli").await {
            Ok(_) => panic!("a CLI runtime id is not an LLM provider"),
            Err(error) => error,
        };
        match &error {
            LlmError::ProviderNotConfigured { provider, reason } => {
                assert_eq!(provider, "claude-cli");
                assert!(
                    reason.contains("not found in the provider catalog"),
                    "{reason}"
                );
            }
            other => panic!("expected ProviderNotConfigured, got {other:?}"),
        }
        assert!(!ironclaw_llm::retry::is_retryable(&error));
    }

    /// Regression (Fedora, 2026-12-15): the default `openai_codex` failed to
    /// sign in at boot and the stand-in stayed active, yet the picker said
    /// the provider was signed in. Only a real live provider counts.
    #[tokio::test]
    async fn only_a_real_live_provider_counts_as_signed_in() {
        #[derive(Debug)]
        struct Live(&'static str);
        #[async_trait]
        impl LlmProvider for Live {
            fn provider_id(&self) -> String {
                self.0.to_string()
            }
            fn model_name(&self) -> &str {
                if self.0 == ironclaw_llm::UNCONFIGURED_PROVIDER_ID {
                    "unconfigured"
                } else {
                    "gpt-5"
                }
            }
            fn cost_per_token(&self) -> (rust_decimal::Decimal, rust_decimal::Decimal) {
                (rust_decimal::Decimal::ZERO, rust_decimal::Decimal::ZERO)
            }
            async fn complete(
                &self,
                _: ironclaw_llm::CompletionRequest,
            ) -> Result<ironclaw_llm::CompletionResponse, LlmError> {
                Err(route_error(self.0, "test"))
            }
            async fn complete_with_tools(
                &self,
                _: ironclaw_llm::ToolCompletionRequest,
            ) -> Result<ironclaw_llm::ToolCompletionResponse, LlmError> {
                Err(route_error(self.0, "test"))
            }
        }
        let dir = tempfile::tempdir().expect("tempdir");
        let routes = routes_over_empty_home(&dir);
        let swappable = Arc::new(ironclaw_llm::SwappableLlmProvider::new(Arc::new(Live(
            ironclaw_llm::UNCONFIGURED_PROVIDER_ID,
        ))));
        routes.bind_live_provider(Arc::clone(&swappable) as Arc<dyn LlmProvider>);
        assert!(!routes.primary_authenticated().await, "stand-in active");
        swappable.swap(Arc::new(Live("openai_codex")));
        assert!(routes.primary_authenticated().await, "real provider active");
    }

    /// The product side encodes the turn model, the LLM router decodes it;
    /// this crate sees both, so it pins that they agree.
    #[test]
    fn the_product_encoding_is_what_the_router_decodes() {
        let encoded = NativeModelRoute::turn_model(Some("glm"), Some("glm-5.3"), None).unwrap();
        let route = ModelRoute::parse(&encoded).expect("router decodes the product encoding");
        assert_eq!(
            (route.provider_id(), route.model()),
            (Some("glm"), Some("glm-5.3"))
        );
        assert_eq!(route.encode(), encoded);
        assert_eq!(NativeModelRoute::plain_model(&encoded), Some("glm-5.3"));

        let effort = NativeModelRoute::turn_model(None, None, Some("high")).unwrap();
        let route = ModelRoute::parse(&effort).expect("router decodes an effort-only pick");
        assert_eq!((route.provider_id(), route.model()), (None, None));
        assert_eq!(route.effort(), Some("high"));
        assert_eq!(NativeModelRoute::plain_model(&effort), None);
    }
}
