//! Config-driven memory provider factory (issue #3537 / #5264).
//!
//! This is the memory analog of `ironclaw_embeddings::factory::create_provider`:
//! a pure-data connection config + a runtime [`MemoryProviderDeps`] struct feed an
//! function that `match`es the resolved [`MemoryProviderBinding`] and builds the
//! matching concrete [`MemoryService`] — native (filesystem) or a third party
//! (currently mem0, over its real `reqwest` transport). Missing credentials or an
//! unknown id yield `None` (fail-closed), exactly like the embeddings factory.
//!
//! Composition is the one layer that may name concrete provider crates
//! (`ironclaw_memory_native`, `ironclaw_memory_mem0`); `ironclaw_host_runtime`'s
//! [`MemoryServiceResolver`] stays provider-agnostic and only stores the
//! `Arc<dyn MemoryService>` instances this factory builds.
//!
//! [`resolve_memory_provider`] is the build-time wiring used at startup:
//! resolve policy → build + register a bound third-party provider → load the
//! BOUND provider's manifest bundle (its registrable package + declared
//! lifecycle). Production third-party bindings stay fail-closed/override-gated
//! by the upstream [`MemoryBindingPolicy`]; this factory never relaxes that —
//! it only constructs a provider for a binding the policy already permitted.

use std::sync::Arc;

use ironclaw_extension_contracts::memory::{MemoryDescriptor, MemoryScheduledTrigger};
use ironclaw_extension_registry::ExtensionPackage;
use ironclaw_filesystem::RootFilesystem;
use ironclaw_host_runtime::memory_binding::{MemoryBindingPolicy, MemoryProviderBinding};
use ironclaw_host_runtime::memory_native_extension as memory_extension;
use ironclaw_host_runtime::memory_provider::MemoryServiceResolver;
use ironclaw_host_runtime::{FirstPartyCapabilityHandler, NativeMemoryToolHandler};
#[cfg(any(test, feature = "memory-mem0"))]
use ironclaw_memory::MemoryService;
use ironclaw_memory::PromptWriteSafetyEventSink;
#[cfg(all(test, feature = "memory-mem0"))]
use ironclaw_memory_mem0::MEM0_MEMORY_EXTENSION_ID;
#[cfg(feature = "memory-mem0")]
use ironclaw_memory_mem0::{Mem0Config, Mem0HttpTransport, Mem0MemoryService, Mem0Transport};
#[cfg(test)]
use ironclaw_memory_native::NativeMemoryService;
#[cfg(feature = "memory-mem0")]
use secrecy::ExposeSecret;
use secrecy::SecretString;

const LOG_TARGET: &str = "ironclaw_reborn::memory";

/// Connection settings for the configured third-party memory provider.
///
/// Pure data, populated from the `[memory]` config section + env, mirroring
/// `EmbeddingsConfig`'s `openai_api_key` / `*_base_url` shape: the base URL comes
/// from config/env, the API key is a [`SecretString`] from an env var. Selection
/// (which provider serves a profile) stays in the binding policy; this only
/// carries the chosen provider's connection details.
#[derive(Clone, Default)]
pub struct Mem0ConnectionConfig {
    /// mem0 base URL for the self-hosted mem0 OSS server, from
    /// `[memory].mem0_base_url` or the `MEMORY_MEM0_BASE_URL` env var. There is
    /// NO default: mem0 stays off unless it is explicitly bound AND given a base
    /// URL here; a bound-but-unset mem0 fails closed in the factory.
    pub base_url: Option<String>,
    /// Optional mem0 API key, from `MEMORY_MEM0_API_KEY`. `None` for a self-hosted
    /// server with `AUTH_DISABLED=true` (the default). When set, held as a
    /// [`SecretString`] so it is redacted in `Debug`/logs and exposed only when
    /// building the transport.
    pub api_key: Option<SecretString>,
    /// Optional mem0 `app_id` partition, from `MEMORY_MEM0_APP_ID`.
    pub app_id: Option<String>,
}

impl std::fmt::Debug for Mem0ConnectionConfig {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Mem0ConnectionConfig")
            .field("base_url", &self.base_url)
            .field("api_key", &self.api_key.as_ref().map(|_| "<redacted>"))
            .field("app_id", &self.app_id)
            .finish()
    }
}

/// Runtime wiring the memory provider factory needs (the `ProviderDeps` analog).
///
/// Each field is consulted only by the matching arm: `filesystem` /
/// `prompt_write_safety_sink` by the native arm, `mem0` / `mem0_transport_override`
/// by the mem0 arm. The startup wiring builds only third-party providers (native
/// is resolved per-invocation by the resolver), so it leaves `filesystem` /
/// `prompt_write_safety_sink` as `None`; see [`MemoryProviderDeps::for_third_party`].
pub struct MemoryProviderDeps {
    /// Native-arm filesystem. `None` when the factory builds only third-party
    /// (REST) providers — the startup path, where the resolver builds native
    /// per-invocation with the request filesystem instead.
    pub filesystem: Option<Arc<dyn RootFilesystem>>,
    /// Native-arm prompt-write safety sink. `None` at startup (the native arm is
    /// not built there); the resolver supplies it per-invocation.
    pub prompt_write_safety_sink: Option<Arc<dyn PromptWriteSafetyEventSink>>,
    /// mem0 connection settings for the mem0 arm.
    pub mem0: Mem0ConnectionConfig,
    /// Test seam: a pre-built mem0 transport (an in-memory mock). Production
    /// leaves this `None`, so the factory builds a real `reqwest` transport from
    /// [`Mem0ConnectionConfig`]; tests inject a mock to exercise the wiring
    /// without a live mem0 endpoint. Gated with the provider itself — there is no
    /// mem0 transport type to hold when `memory-mem0` is not compiled in.
    #[cfg(feature = "memory-mem0")]
    pub mem0_transport_override: Option<Arc<dyn Mem0Transport>>,
}

impl MemoryProviderDeps {
    /// Deps for the startup third-party registration path: no native filesystem
    /// (native is per-invocation), no transport override (build the real one).
    pub fn for_third_party(mem0: Mem0ConnectionConfig) -> Self {
        Self {
            filesystem: None,
            prompt_write_safety_sink: None,
            mem0,
            #[cfg(feature = "memory-mem0")]
            mem0_transport_override: None,
        }
    }
}

/// Build the provider for a resolved [`MemoryProviderBinding`],
/// or `None` (fail-closed).
///
/// - `Native` → the host-bundled [`NativeMemoryService`] over `deps.filesystem`
///   (used by this factory's tests and any eager-native caller; the startup
///   wiring resolves native per-invocation through the resolver, so it does not
///   route native here). `None` if no filesystem was supplied.
/// - `ThirdParty(id)` → the matching provider — currently only the mem0 id — from
///   its connection config over its real transport (or an injected mock). An
///   unknown id, or missing/invalid mem0 connection settings, yield `None`.
/// - `Disabled` → `None`.
#[cfg(test)]
pub(crate) fn create_provider(
    binding: &MemoryProviderBinding,
    deps: &MemoryProviderDeps,
) -> Option<Arc<dyn MemoryService>> {
    match binding {
        MemoryProviderBinding::Native => deps.filesystem.clone().map(|filesystem| {
            Arc::new(NativeMemoryService::from_filesystem(
                filesystem,
                deps.prompt_write_safety_sink.clone(),
            )) as Arc<dyn MemoryService>
        }),
        MemoryProviderBinding::ThirdParty { extension_id } => {
            create_third_party_provider(extension_id.as_str(), deps)
        }
        MemoryProviderBinding::Disabled => None,
    }
}

#[cfg(test)]
fn create_third_party_provider(
    extension_id: &str,
    deps: &MemoryProviderDeps,
) -> Option<Arc<dyn MemoryService>> {
    #[cfg(feature = "memory-mem0")]
    if extension_id == MEM0_MEMORY_EXTENSION_ID {
        return create_mem0_provider(deps).map(|provider| provider as Arc<dyn MemoryService>);
    }
    // No provider is registered for this third-party id — or the `memory-mem0`
    // feature is not compiled in — so the memory binding fails closed.
    #[cfg(not(feature = "memory-mem0"))]
    let _ = deps;
    tracing::warn!(
        target: LOG_TARGET,
        extension_id,
        "no memory provider is registered for this third-party extension id (or the `memory-mem0` feature is not compiled in); the memory binding fails closed"
    );
    None
}

#[cfg(feature = "memory-mem0")]
fn create_mem0_provider(deps: &MemoryProviderDeps) -> Option<Arc<Mem0MemoryService>> {
    let config = Mem0Config {
        app_id: deps.mem0.app_id.clone(),
    };

    // Test seam: a pre-built transport (mock) bypasses real `reqwest`
    // construction and the base-URL check (there is no URL to check).
    if let Some(transport) = deps.mem0_transport_override.clone() {
        return Some(Arc::new(Mem0MemoryService::new(transport, config)));
    }

    let Some(base_url) = deps.mem0.base_url.as_deref() else {
        tracing::warn!(
            target: LOG_TARGET,
            "mem0 memory binding selected but no base URL is set (MEMORY_MEM0_BASE_URL / [memory].mem0_base_url); failing closed"
        );
        return None;
    };
    // The API key is OPTIONAL: a self-hosted mem0 OSS server with
    // `AUTH_DISABLED=true` (the default local deployment) needs none, so an unset
    // `MEMORY_MEM0_API_KEY` is no longer fail-closed. When set, it is forwarded as
    // an `Authorization: Token <key>` header (the hosted cloud / an auth-enabled
    // self-hosted server).
    let api_key = deps.mem0.api_key.as_ref().map(|key| key.expose_secret());

    match Mem0HttpTransport::new(base_url, api_key) {
        Ok(transport) => Some(Arc::new(Mem0MemoryService::new(
            Arc::new(transport) as Arc<dyn Mem0Transport>,
            config,
        ))),
        Err(error) => {
            tracing::warn!(
                target: LOG_TARGET,
                %error,
                "failed to build the mem0 transport (rejected base URL or API key); failing closed"
            );
            None
        }
    }
}

/// The fully resolved memory provider for this runtime's lifetime.
///
/// The **bound provider's manifest is the single source of truth** for the
/// memory surface: `package` is that provider's registrable always-on package
/// (its `[[tools]]` are what the model sees; `None` ⇒ NO memory tools are
/// registered at all), and `lifecycle` is the hook set its `[memory]` section
/// declares (empty ⇒ the host never initiates a memory call). `resolver` is
/// what the registered tools build their `MemoryService` through at dispatch.
#[derive(Clone)]
pub struct ResolvedMemoryProvider {
    pub resolver: MemoryServiceResolver,
    pub package: Option<ExtensionPackage>,
    pub lifecycle: MemoryDescriptor,
    /// The bound provider's first-party tool handler, registered for exactly
    /// the capability ids `package` declares. `None` ⇒ no memory tools are
    /// dispatchable (matching their absence from the surface).
    pub tool_handler: Option<Arc<dyn FirstPartyCapabilityHandler>>,
    /// The bound provider's own memory guidance for the model (#7185),
    /// resolved from its bundle. `None` when unbound or the provider
    /// declares no `guidance_doc`.
    pub guidance: Option<String>,
    /// Resolved prompt text for each scheduled pass op the bound provider
    /// declares, by trigger (#7664). Empty when unbound or the provider
    /// schedules nothing. The cadence and tool selection stay on `lifecycle`;
    /// only the asset needed resolving, and it resolved fail-closed.
    pub scheduled_pass_prompts: Vec<(MemoryScheduledTrigger, String)>,
}

impl ResolvedMemoryProvider {
    /// Give a NATIVE binding semantic search: its tools and the resolver the
    /// host's memory calls go through both build the native service with
    /// `embedder`, so writes embed their chunks and searches fuse vector
    /// similarity with full text. Any other binding (third party, disabled)
    /// is returned unchanged — the embedder is native's implementation detail.
    pub(crate) fn with_native_embedder(
        mut self,
        embedder: Arc<dyn ironclaw_memory_native::MemoryEmbedder>,
    ) -> Self {
        if !matches!(
            self.resolver.resolved_binding(),
            MemoryProviderBinding::Native
        ) {
            return self;
        }
        let Some(package) = self.package.as_ref() else {
            return self;
        };
        let tool_handler: Arc<dyn FirstPartyCapabilityHandler> = Arc::new(
            NativeMemoryToolHandler::from_package(package)
                .with_embedder(Some(Arc::clone(&embedder))),
        );
        self.tool_handler = Some(tool_handler);
        self.resolver = self.resolver.with_native_embedder(embedder);
        self
    }

    fn unbound(resolver: MemoryServiceResolver) -> Self {
        Self {
            resolver,
            package: None,
            lifecycle: MemoryDescriptor::default(),
            tool_handler: None,
            guidance: None,
            scheduled_pass_prompts: Vec::new(),
        }
    }
}

/// Resolve the bound memory provider from the (optional) binding policy: build
/// and register a third-party provider instance when one is bound, and load
/// the BOUND provider's manifest bundle (package + declared lifecycle).
///
/// At startup: config → policy → (here) factory builds the provider →
/// registered in the resolver → `resolve_provider` returns it. Native is
/// resolved per-invocation by the resolver, so only its bundle is loaded here.
/// Fail-closed: a disabled binding, an unknown third-party id, or a permitted
/// third-party binding whose provider cannot be built (missing creds /
/// rejected URL) yields NO package and an EMPTY lifecycle — no memory tools
/// are advertised and no lifecycle hook is ever called, rather than
/// advertising tools that fail at call time.
pub fn resolve_memory_provider(
    policy: Option<MemoryBindingPolicy>,
    deps: &MemoryProviderDeps,
) -> Result<ResolvedMemoryProvider, crate::RebornBuildError> {
    // `deps` feeds only third-party provider construction (mem0 today); with
    // every provider feature off, no arm consumes it.
    #[cfg(not(feature = "memory-mem0"))]
    let _ = deps;
    let binding = policy
        .as_ref()
        .map(|policy| policy.binding().clone())
        .unwrap_or_default();
    let resolver = MemoryServiceResolver::from_optional_policy(policy);
    match binding {
        MemoryProviderBinding::Native => {
            let bundle = memory_extension::native_memory_provider_bundle().map_err(|error| {
                crate::RebornBuildError::InvalidConfig {
                    reason: format!("native memory provider package is invalid: {error}"),
                }
            })?;
            let tool_handler: Arc<dyn FirstPartyCapabilityHandler> =
                Arc::new(NativeMemoryToolHandler::from_package(&bundle.package));
            Ok(ResolvedMemoryProvider {
                resolver,
                package: Some(bundle.package),
                lifecycle: bundle.lifecycle,
                tool_handler: Some(tool_handler),
                guidance: bundle.guidance,
                scheduled_pass_prompts: bundle.scheduled_pass_prompts,
            })
        }
        MemoryProviderBinding::Disabled => Ok(ResolvedMemoryProvider::unbound(resolver)),
        MemoryProviderBinding::ThirdParty { extension_id } => {
            #[cfg(feature = "memory-mem0")]
            if extension_id.as_str() == memory_extension::MEM0_MEMORY_EXTENSION_ID {
                // The CONCRETE provider instance backs both halves: coerced
                // into the lifecycle resolver, and held typed by mem0's tool
                // handler (which calls its inherent tool operations).
                return Ok(match create_mem0_provider(deps) {
                    Some(provider) => {
                        let bundle = memory_extension::mem0_memory_provider_bundle(
                            ironclaw_memory_mem0::MANIFEST_TOML,
                            ironclaw_memory_mem0::MEMORY_ASSETS,
                        )
                        .map_err(|error| {
                            crate::RebornBuildError::InvalidConfig {
                                reason: format!("mem0 memory provider package is invalid: {error}"),
                            }
                        })?;
                        let tool_handler: Arc<dyn FirstPartyCapabilityHandler> =
                            Arc::new(Mem0MemoryToolHandler {
                                provider: Arc::clone(&provider),
                            });
                        ResolvedMemoryProvider {
                            resolver: resolver.with_third_party_provider(
                                extension_id.as_str(),
                                provider as Arc<dyn MemoryService>,
                            ),
                            package: Some(bundle.package),
                            lifecycle: bundle.lifecycle,
                            tool_handler: Some(tool_handler),
                            guidance: bundle.guidance,
                            scheduled_pass_prompts: bundle.scheduled_pass_prompts,
                        }
                    }
                    // create_mem0_provider already logged why; fail closed —
                    // no tools registered, no lifecycle hooks called.
                    None => ResolvedMemoryProvider::unbound(resolver),
                });
            }
            // Unknown third-party id, or the bound provider's feature is not
            // compiled in: fail closed with no tools and no lifecycle hooks.
            tracing::warn!(
                target: LOG_TARGET,
                extension_id = extension_id.as_str(),
                "no memory provider is registered for this third-party extension id (or its \
                 provider feature is not compiled in); the memory binding fails closed"
            );
            Ok(ResolvedMemoryProvider::unbound(resolver))
        }
    }
}

/// mem0's first-party tool handler — PURE BEHAVIOR. Lives in composition (the
/// one layer allowed to name the mem0 crate) while the tool logic itself is
/// mem0's inherent operations; the wire shapes come from `ironclaw_memory`'s
/// shared output helpers. The host-owned `MemoryToolGuard` wrapped around it
/// at registration already enforced the manifest-derived mount authority and
/// input normalization, and bounds the output.
#[cfg(feature = "memory-mem0")]
#[derive(Debug)]
struct Mem0MemoryToolHandler {
    provider: Arc<Mem0MemoryService>,
}

#[cfg(feature = "memory-mem0")]
#[async_trait::async_trait]
impl FirstPartyCapabilityHandler for Mem0MemoryToolHandler {
    async fn dispatch(
        &self,
        request: ironclaw_host_runtime::FirstPartyCapabilityRequest,
    ) -> Result<
        ironclaw_host_runtime::FirstPartyCapabilityResult,
        ironclaw_host_runtime::FirstPartyCapabilityError,
    > {
        use ironclaw_host_api::dispatch::RuntimeDispatchErrorKind;
        use ironclaw_host_runtime::{
            FirstPartyCapabilityError, finish_memory_tool_result, map_memory_service_error,
            memory_invocation_for_request,
        };
        use ironclaw_memory::{
            MEMORY_READ_CAPABILITY_ID, MEMORY_SEARCH_CAPABILITY_ID, MEMORY_TREE_CAPABILITY_ID,
            MEMORY_WRITE_CAPABILITY_ID, MemoryServiceProfileSetRequest, MemoryServiceReadRequest,
            MemoryServiceSearchRequest, MemoryServiceTreeRequest, MemoryServiceWriteRequest,
            PROFILE_SET_CAPABILITY_ID, profile_set_response_output, read_response_output,
            search_response_output, tree_response_output, write_response_output,
        };

        let start = std::time::Instant::now();
        let invocation = memory_invocation_for_request(&request);
        let output = match request.capability_id.as_str() {
            PROFILE_SET_CAPABILITY_ID => {
                let parsed = MemoryServiceProfileSetRequest::from_tool_input(&request.input)
                    .map_err(map_memory_service_error)?;
                let response = self
                    .provider
                    .profile_set(invocation, parsed)
                    .await
                    .map_err(map_memory_service_error)?;
                profile_set_response_output(response)
            }
            MEMORY_SEARCH_CAPABILITY_ID => {
                let parsed = MemoryServiceSearchRequest::from_tool_input(&request.input)
                    .map_err(map_memory_service_error)?;
                let response = self
                    .provider
                    .search(invocation, parsed)
                    .await
                    .map_err(map_memory_service_error)?;
                search_response_output(response)
            }
            MEMORY_WRITE_CAPABILITY_ID => {
                let parsed = MemoryServiceWriteRequest::from_tool_input(&request.input)
                    .map_err(map_memory_service_error)?;
                let response = self
                    .provider
                    .write(invocation, parsed)
                    .await
                    .map_err(map_memory_service_error)?;
                write_response_output(response)
            }
            MEMORY_READ_CAPABILITY_ID => {
                let parsed = MemoryServiceReadRequest::from_tool_input(&request.input)
                    .map_err(map_memory_service_error)?;
                let response = self
                    .provider
                    .read(invocation, parsed)
                    .await
                    .map_err(map_memory_service_error)?;
                read_response_output(response)
            }
            MEMORY_TREE_CAPABILITY_ID => {
                let parsed = MemoryServiceTreeRequest::from_tool_input(&request.input)
                    .map_err(map_memory_service_error)?;
                let response = self
                    .provider
                    .tree(invocation, parsed)
                    .await
                    .map_err(map_memory_service_error)?;
                tree_response_output(response)
            }
            // Declared but not implemented by this provider: fail closed.
            _ => {
                return Err(FirstPartyCapabilityError::new(
                    RuntimeDispatchErrorKind::OperationFailed,
                ));
            }
        };
        finish_memory_tool_result(output, start)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ironclaw_filesystem::InMemoryBackend;
    use ironclaw_host_api::ids::ExtensionId;

    #[cfg(feature = "memory-mem0")]
    fn mem0_binding() -> MemoryProviderBinding {
        MemoryProviderBinding::ThirdParty {
            extension_id: ExtensionId::new(MEM0_MEMORY_EXTENSION_ID).unwrap(),
        }
    }

    #[test]
    fn native_binding_builds_native_when_a_filesystem_is_supplied() {
        let deps = MemoryProviderDeps {
            filesystem: Some(Arc::new(InMemoryBackend::new())),
            prompt_write_safety_sink: None,
            mem0: Mem0ConnectionConfig::default(),
            #[cfg(feature = "memory-mem0")]
            mem0_transport_override: None,
        };
        assert!(create_provider(&MemoryProviderBinding::Native, &deps).is_some());
    }

    #[test]
    fn native_binding_without_a_filesystem_fails_closed() {
        let deps = MemoryProviderDeps::for_third_party(Mem0ConnectionConfig::default());
        assert!(create_provider(&MemoryProviderBinding::Native, &deps).is_none());
    }

    #[test]
    fn disabled_binding_is_none() {
        let deps = MemoryProviderDeps::for_third_party(Mem0ConnectionConfig::default());
        assert!(create_provider(&MemoryProviderBinding::Disabled, &deps).is_none());
    }

    #[cfg(feature = "memory-mem0")]
    #[test]
    fn mem0_binding_without_credentials_fails_closed() {
        // The mem0 id is recognized, but with no base URL / API key and no
        // injected transport there is nothing to build → None (fail-closed).
        let deps = MemoryProviderDeps::for_third_party(Mem0ConnectionConfig::default());
        assert!(create_provider(&mem0_binding(), &deps).is_none());
    }

    #[cfg(feature = "memory-mem0")]
    #[test]
    fn mem0_binding_with_a_blocked_base_url_fails_closed() {
        let deps = MemoryProviderDeps::for_third_party(Mem0ConnectionConfig {
            base_url: Some("https://169.254.169.254".to_string()),
            api_key: Some(SecretString::from("m0-key".to_string())),
            app_id: None,
        });
        assert!(create_provider(&mem0_binding(), &deps).is_none());
    }

    #[cfg(feature = "memory-mem0")]
    #[test]
    fn mem0_binding_with_real_connection_builds_a_provider() {
        // A well-formed base URL + key builds the real transport-backed provider.
        let deps = MemoryProviderDeps::for_third_party(Mem0ConnectionConfig {
            base_url: Some("https://mem0.example.com".to_string()),
            api_key: Some(SecretString::from("m0-key".to_string())),
            app_id: Some("ironclaw-test".to_string()),
        });
        assert!(create_provider(&mem0_binding(), &deps).is_some());
    }

    #[cfg(feature = "memory-mem0")]
    #[test]
    fn mem0_binding_with_a_local_base_url_and_no_key_builds_a_provider() {
        // The default self-hosted mem0 OSS deployment: a localhost base URL and NO
        // API key (the server runs with AUTH_DISABLED=true). The key is optional,
        // so this must build a provider rather than fail closed.
        let deps = MemoryProviderDeps::for_third_party(Mem0ConnectionConfig {
            base_url: Some("http://localhost:8888".to_string()),
            api_key: None,
            app_id: None,
        });
        assert!(create_provider(&mem0_binding(), &deps).is_some());
    }

    #[test]
    fn unknown_third_party_id_fails_closed() {
        let deps = MemoryProviderDeps::for_third_party(Mem0ConnectionConfig::default());
        let binding = MemoryProviderBinding::ThirdParty {
            extension_id: ExtensionId::new("acme.honcho").unwrap(),
        };
        assert!(create_provider(&binding, &deps).is_none());
    }

    /// Binding-shape regression for the resolved provider: `Disabled` and an
    /// unknown third party register NO package and an EMPTY lifecycle (no
    /// tools advertised, no hooks called); native registers its package with
    /// the full declared lifecycle.
    #[test]
    fn resolve_memory_provider_native_binds_package_and_lifecycle() {
        let deps = MemoryProviderDeps::for_third_party(Mem0ConnectionConfig::default());
        let native = resolve_memory_provider(None, &deps).expect("native default resolves");
        let package = native.package.expect("native registers its package");
        assert_eq!(package.manifest.id.as_str(), "ironclaw.memory");
        assert!(!native.lifecycle.lifecycle.is_empty());

        let policy = MemoryBindingPolicy::resolve(
            ironclaw_host_runtime::memory_binding::MemoryBindingInput {
                provider: Some("memory.disabled".to_string()),
                ..ironclaw_host_runtime::memory_binding::MemoryBindingInput::native_default(
                    ironclaw_host_runtime::memory_binding::MemoryDeploymentProfile::Standalone,
                )
            },
        )
        .expect("disabled policy resolves");
        let disabled = resolve_memory_provider(Some(policy), &deps).expect("disabled resolves");
        assert!(
            disabled.package.is_none(),
            "Disabled registers NO memory tools"
        );
        assert!(disabled.lifecycle.lifecycle.is_empty());

        let policy = MemoryBindingPolicy::resolve(
            ironclaw_host_runtime::memory_binding::MemoryBindingInput {
                provider: Some("acme.honcho".to_string()),
                ..ironclaw_host_runtime::memory_binding::MemoryBindingInput::native_default(
                    ironclaw_host_runtime::memory_binding::MemoryDeploymentProfile::Standalone,
                )
            },
        )
        .expect("third-party policy resolves");
        let unknown = resolve_memory_provider(Some(policy), &deps).expect("unknown resolves");
        assert!(unknown.package.is_none());
        assert!(unknown.lifecycle.lifecycle.is_empty());
    }

    /// `[embeddings]` reaches a native binding (tools + resolver) and nothing
    /// else: a disabled binding stays without tools or an embedder.
    #[test]
    fn native_embedder_is_applied_only_to_a_native_binding() {
        struct NeverCalled;
        #[async_trait::async_trait]
        impl ironclaw_llm::embeddings::EmbeddingProvider for NeverCalled {
            fn model_name(&self) -> &str {
                "never-called"
            }
            fn dimension(&self) -> u32 {
                4
            }
            fn limits(&self) -> ironclaw_llm::embeddings::EmbeddingLimits {
                ironclaw_llm::embeddings::EmbeddingLimits::default()
            }
            fn fingerprint(&self) -> String {
                "test:never-called:4:native".to_string()
            }
            async fn embed(
                &self,
                _request: ironclaw_llm::embeddings::EmbeddingRequest,
            ) -> Result<
                ironclaw_llm::embeddings::EmbeddingResponse,
                ironclaw_llm::embeddings::EmbeddingError,
            > {
                Err(ironclaw_llm::embeddings::EmbeddingError::Transport {
                    reason: "not used by this test".to_string(),
                })
            }
        }
        let provider: Arc<dyn ironclaw_llm::embeddings::EmbeddingProvider> = Arc::new(NeverCalled);
        let embedder = crate::embeddings::memory_embedder(provider).expect("valid fingerprint");
        let deps = MemoryProviderDeps::for_third_party(Mem0ConnectionConfig::default());

        let native = resolve_memory_provider(None, &deps).expect("native resolves");
        let plain_handler = native.tool_handler.clone().expect("native has tools");
        assert!(native.resolver.native_embedder().is_none());
        let semantic = native.with_native_embedder(Arc::clone(&embedder));
        assert!(semantic.resolver.native_embedder().is_some());
        let semantic_handler = semantic.tool_handler.expect("native keeps its tools");
        assert!(
            !Arc::ptr_eq(&plain_handler, &semantic_handler),
            "the native tool handler is rebuilt with the embedder"
        );

        let policy = MemoryBindingPolicy::resolve(
            ironclaw_host_runtime::memory_binding::MemoryBindingInput {
                provider: Some("memory.disabled".to_string()),
                ..ironclaw_host_runtime::memory_binding::MemoryBindingInput::native_default(
                    ironclaw_host_runtime::memory_binding::MemoryDeploymentProfile::Standalone,
                )
            },
        )
        .expect("disabled policy resolves");
        let disabled = resolve_memory_provider(Some(policy), &deps)
            .expect("disabled resolves")
            .with_native_embedder(embedder);
        assert!(disabled.tool_handler.is_none());
        assert!(disabled.resolver.native_embedder().is_none());
    }
}
