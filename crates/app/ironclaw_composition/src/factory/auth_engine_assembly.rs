use super::*;
use crate::factory::ComposedNotificationInbox;
use ironclaw_extension_host::ProviderInstanceReadiness;
use ironclaw_host_api::dispatch::CredentialSetupGap;

/// Display name sent with RFC 7591 dynamic client registration: the name a person reads on a vendor's consent screen.
const DCR_CLIENT_NAME: &str = "ZLO";

/// The static vendor-callback base path (`{base}/{vendor}/callback`); the
/// serve layer mounts the matching `{provider}` route.
const PRODUCT_AUTH_OAUTH_ROUTE_BASE: &str = "/api/reborn/product-auth/oauth";

#[derive(Clone)]
pub(super) struct OAuthProviderComposition {
    pub(super) engine: Option<Arc<AuthEngine>>,
    pub(super) client: Option<Arc<dyn AuthProviderClient>>,
    pub(super) gate_driver: Option<Arc<OAuthGateFlowDriver>>,
    /// Readiness for the vendors the caller named, resolved live from the
    /// same credential chain this composition handed the engine.
    pub(super) provider_instance_readiness: Arc<dyn ProviderInstanceReadinessPort>,
}

/// Weak, deliberately.
///
/// The resolver owns `ExtensionLifecycleManager` as its channel-reactivation
/// handle, and the manager owns the readiness port that reads through this
/// slot. A strong handle here would close the cycle
/// `manager -> readiness -> credentials -> slot -> resolver -> manager` and
/// leak the manager's whole filesystem/secret-store graph past shutdown.
/// `ExtensionLifecycleManager::attach_channel_config` downgrades for exactly
/// this reason; this mirrors it. The runtime holds the strong handle
/// (`RebornRuntime::channel_config_service`) for as long as it lives.
#[derive(Clone, Default)]
pub(super) struct AdminConfigurationCredentialSlot {
    inner: Arc<std::sync::OnceLock<std::sync::Weak<ComposedExtensionAdminConfigurationResolver>>>,
}

impl AdminConfigurationCredentialSlot {
    pub(super) fn fill(&self, service: &Arc<ComposedExtensionAdminConfigurationResolver>) {
        if self.inner.set(Arc::downgrade(service)).is_err() {
            tracing::debug!(
                "admin configuration credential slot already filled; keeping the first resolver"
            );
        }
    }

    fn get(&self) -> Option<Arc<ComposedExtensionAdminConfigurationResolver>> {
        self.inner.get().and_then(std::sync::Weak::upgrade)
    }
}

impl fmt::Debug for AdminConfigurationCredentialSlot {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AdminConfigurationCredentialSlot")
            .field("filled", &self.get().is_some())
            .finish()
    }
}

#[derive(Clone, Default)]
pub(super) struct CompositionClientCredentials {
    values: BTreeMap<String, SecretString>,
    admin_configuration: Option<AdminConfigurationCredentialSlot>,
}

impl CompositionClientCredentials {
    pub(super) fn register_static(&mut self, handle: impl Into<String>, value: SecretString) {
        self.values.insert(handle.into(), value);
    }

    fn with_admin_configuration(&mut self, slot: AdminConfigurationCredentialSlot) {
        self.admin_configuration = Some(slot);
    }

    /// Administrator configuration first, deployment (env/config.toml)
    /// material second.
    ///
    /// An operator who enters vendor client credentials in the Web UI is
    /// making a later, more specific statement than whatever the image was
    /// built or deployed with, and on a multi-install deployment it is the
    /// only statement that can differ per install. Reading the static value
    /// first would silently pin every install to the baked client and leave
    /// the configured one unused.
    async fn resolve_handle(&self, handle: &str) -> Result<Option<SecretString>, AuthProductError> {
        if let Some(service) = self
            .admin_configuration
            .as_ref()
            .and_then(|slot| slot.get())
        {
            let configured = service
                .credential_handle_value(handle)
                .await
                .map_err(|error| {
                    // `debug!`: readiness resolves this on every GSuite
                    // dispatch, and warn-level output corrupts the TUI.
                    tracing::debug!(
                        %error,
                        handle,
                        "administrator client-credential lookup failed"
                    );
                    AuthProductError::BackendUnavailable
                })?;
            let deployment = self.values.get(handle);
            // Both sources holding the same handle is a deployment that is
            // configured twice and expected not to occur. It resolves
            // deterministically (administrator wins) rather than failing, but
            // it is worth being able to see after the fact: the symptom of
            // the wrong one winning is an `invalid_client` from the vendor,
            // which says nothing about where the client came from.
            // `debug!`, not `warn!` — this runs per request and warn-level
            // output corrupts the REPL surface.
            if configured.is_some() && deployment.is_some() {
                tracing::debug!(
                    handle,
                    "vendor client-credential handle is set in both administrator \
                     configuration and deployment config; administrator value wins"
                );
            }
            if let Some(value) = prefer_configured(configured, deployment) {
                return Ok(Some(value));
            }
            return Ok(None);
        }
        Ok(self.values.get(handle).cloned())
    }
}

impl fmt::Debug for CompositionClientCredentials {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CompositionClientCredentials")
            .field("handles", &self.values.keys().collect::<Vec<_>>())
            .finish()
    }
}

/// Administrator-configured material wins; deployment material is the
/// fallback.
///
/// Extracted so the precedence itself is pinned by a test rather than
/// inferred from the order of two `if let`s.
fn prefer_configured(
    administrator: Option<SecretString>,
    deployment: Option<&SecretString>,
) -> Option<SecretString> {
    administrator.or_else(|| deployment.cloned())
}

/// Provider-instance readiness answered by the auth engine itself.
///
/// The gate and the engine must not be able to disagree, so this does not
/// re-derive the answer: it asks the engine's recipe-driven
/// `oauth_client_availability` probe, which resolves client material per call
/// through the same chain a flow would use (administrator configuration
/// written a moment ago, then deployment configuration read at boot).
#[derive(Clone)]
pub(super) struct ClientCredentialProviderReadiness {
    /// `None` when the deployment has no OAuth callback base:
    /// `compose_auth_engine` then builds no engine, no client and no gate
    /// driver, so no OAuth flow can start for any vendor. Reporting a vendor
    /// ready there would let an extension install and publish tools whose
    /// authorization can never be obtained.
    // arch-exempt: optional_arc, a deployment with no OAuth callback base composes no engine (and no gate driver), plan #8102
    engine: Option<Arc<AuthEngine>>,
    /// Vendors this gate watches, with the operator remediation for each.
    remediation: BTreeMap<VendorId, String>,
}

impl ClientCredentialProviderReadiness {
    pub(super) fn new(
        engine: Option<Arc<AuthEngine>>,
        remediation: BTreeMap<VendorId, String>,
    ) -> Self {
        Self {
            engine,
            remediation,
        }
    }
}

impl fmt::Debug for ClientCredentialProviderReadiness {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ClientCredentialProviderReadiness")
            .field("vendors", &self.remediation.keys().collect::<Vec<_>>())
            .field("engine", &self.engine.is_some())
            .finish()
    }
}

#[async_trait::async_trait]
impl ProviderInstanceReadinessPort for ClientCredentialProviderReadiness {
    async fn remediation_for(&self, provider: &VendorId) -> Option<String> {
        match self.readiness_for(provider).await {
            ProviderInstanceReadiness::Ready => None,
            ProviderInstanceReadiness::NotConfigured { remediation } => Some(remediation),
            // Fail closed: an unreadable configuration store is not evidence
            // that a client exists, and activation must not publish tools
            // whose credentials we could not confirm.
            ProviderInstanceReadiness::Unavailable => self.remediation.get(provider).cloned(),
        }
    }

    async fn readiness_for(&self, provider: &VendorId) -> ProviderInstanceReadiness {
        // A vendor nobody asked us to watch is not this gate's business.
        let Some(remediation) = self.remediation.get(provider) else {
            return ProviderInstanceReadiness::Ready;
        };
        let Some(engine) = self.engine.as_ref() else {
            return ProviderInstanceReadiness::NotConfigured {
                remediation: remediation.clone(),
            };
        };
        match engine
            .oauth_client_availability(None, None, provider.as_str())
            .await
        {
            // No static client to be missing (dynamic registration or a
            // non-OAuth recipe): ready by construction.
            Ok(
                ironclaw_auth::OAuthClientAvailability::Available
                | ironclaw_auth::OAuthClientAvailability::NoRecipe
                | ironclaw_auth::OAuthClientAvailability::InvalidRecipe
                | ironclaw_auth::OAuthClientAvailability::RecipeUnreadable,
            ) => ProviderInstanceReadiness::Ready,
            Ok(ironclaw_auth::OAuthClientAvailability::NotConfigured) => {
                ProviderInstanceReadiness::NotConfigured {
                    remediation: remediation.clone(),
                }
            }
            Err(error) => {
                // `debug!`: this runs on every dispatch, and warn-level output
                // corrupts the TUI. The cause stays here, off the wire.
                tracing::debug!(
                    %error,
                    vendor = provider.as_str(),
                    "vendor client-credential readiness lookup failed"
                );
                ProviderInstanceReadiness::Unavailable
            }
        }
    }
}

#[async_trait::async_trait]
impl EngineClientCredentialsSource for CompositionClientCredentials {
    async fn resolve(
        &self,
        vendor: &str,
        credentials: &RecipeClientCredentials,
    ) -> Result<EngineOAuthClientMaterial, AuthProductError> {
        use secrecy::ExposeSecret as _;

        let Some(client_id) = self
            .resolve_handle(credentials.client_id_handle.as_str())
            .await?
        else {
            tracing::debug!(
                vendor,
                handle = credentials.client_id_handle.as_str(),
                "vendor OAuth client id is not configured"
            );
            return Err(AuthProductError::MalformedConfig);
        };
        let client_secret = match &credentials.client_secret_handle {
            None => None,
            Some(handle) => self.resolve_handle(handle.as_str()).await?,
        };
        Ok(EngineOAuthClientMaterial {
            client_id: OAuthClientId::new(client_id.expose_secret())?,
            client_secret,
        })
    }
}

/// Everything the OAuth provider composition needs, as one value.
pub(super) struct ProviderClientCompositionInput<'bundles> {
    pub(super) configs: Vec<OAuthProviderBackendConfig>,
    pub(super) dcr_callback: Option<OAuthDcrCallbackConfig>,
    pub(super) secret_store: Arc<dyn SecretStorePort>,
    pub(super) runtime_ports: ProductAuthProviderRuntimePorts,
    pub(super) admin_configuration_credentials: AdminConfigurationCredentialSlot,
    pub(super) first_party_bundles: &'bundles [ironclaw_extension_host::FirstPartyPackageBundle],
    pub(super) installation_store: Arc<dyn ExtensionInstallationStorePort>,
    /// Vendors whose activation and dispatch are gated on host-level client
    /// credentials, mapped to the operator remediation shown when absent.
    pub(super) provider_instance_remediation: BTreeMap<VendorId, String>,
}

pub(super) fn compose_provider_client(
    input: ProviderClientCompositionInput<'_>,
) -> Result<OAuthProviderComposition, RebornBuildError> {
    let ProviderClientCompositionInput {
        configs,
        dcr_callback,
        secret_store,
        runtime_ports,
        admin_configuration_credentials,
        first_party_bundles,
        installation_store,
        provider_instance_remediation,
    } = input;
    let static_recipes = Arc::new(StaticAuthRecipeResolver::new(
        ironclaw_extension_host::AvailableExtensionCatalog::bundled_vendor_recipes(
            first_party_bundles,
        )
        .map_err(|error| RebornBuildError::InvalidConfig {
            reason: format!("bundled vendor auth recipes could not be resolved: {error}"),
        })?,
    ));

    let mut client_credentials = CompositionClientCredentials::default();
    for config in &configs {
        register_vendor_client_config(&mut client_credentials, static_recipes.as_ref(), config);
    }
    client_credentials.with_admin_configuration(admin_configuration_credentials);
    let callback_base = dcr_callback
        .map(|dcr| {
            EngineCallbackBase::new(format!(
                "{}{PRODUCT_AUTH_OAUTH_ROUTE_BASE}",
                dcr.callback_origin.trim_end_matches('/')
            ))
            .map_err(|error| RebornBuildError::InvalidConfig {
                reason: format!("OAuth callback origin rejected: {error}"),
            })
        })
        .transpose()?
        .or_else(|| {
            configs
                .iter()
                .find_map(|config| callback_base_from_redirect(config.client.redirect_uri.as_str()))
        });

    compose_auth_engine(
        Arc::new(CompositionAuthRecipeResolver {
            static_recipes,
            installed_recipes: ironclaw_extension_host::InstalledManifestAuthRecipeResolver::new(
                installation_store,
            ),
        }),
        client_credentials,
        callback_base,
        secret_store,
        runtime_ports,
        provider_instance_remediation,
    )
}

/// The recipe resolver production auth composition uses: bundled recipes for
/// built-in callers, the durable installed manifest for installed callers.
/// Exposed for seams that need recipe resolution outside the engine itself —
/// the device-link flow driver resolves the recipe's display name through it.
pub(crate) fn compose_recipe_resolver(
    first_party_bundles: &[ironclaw_extension_host::FirstPartyPackageBundle],
    installation_store: Arc<dyn ExtensionInstallationStorePort>,
) -> Result<Arc<dyn AuthRecipeResolver>, RebornBuildError> {
    let static_recipes = Arc::new(StaticAuthRecipeResolver::new(
        ironclaw_extension_host::AvailableExtensionCatalog::bundled_vendor_recipes(
            first_party_bundles,
        )
        .map_err(|error| RebornBuildError::InvalidConfig {
            reason: format!("bundled vendor auth recipes could not be resolved: {error}"),
        })?,
    ));
    Ok(Arc::new(CompositionAuthRecipeResolver {
        static_recipes,
        installed_recipes: ironclaw_extension_host::InstalledManifestAuthRecipeResolver::new(
            installation_store,
        ),
    }))
}

/// Routes built-in callers to bundled recipes and installed callers to their
/// own durable manifest. These paths must never fall back across the requester
/// boundary: doing so would let an installed extension borrow another recipe.
#[derive(Clone, Debug)]
pub(super) struct CompositionAuthRecipeResolver {
    pub(super) static_recipes: Arc<StaticAuthRecipeResolver>,
    pub(super) installed_recipes: ironclaw_extension_host::InstalledManifestAuthRecipeResolver,
}

#[async_trait::async_trait]
impl AuthRecipeResolver for CompositionAuthRecipeResolver {
    async fn resolve(
        &self,
        requester_extension: Option<&ExtensionId>,
        caller: Option<&ironclaw_host_api::ids::UserId>,
        vendor: &str,
    ) -> Option<ironclaw_auth::ResolvedVendorAuthRecipe> {
        match requester_extension {
            Some(requester_extension) => {
                self.installed_recipes
                    .resolve(Some(requester_extension), caller, vendor)
                    .await
            }
            None => self.static_recipes.resolve(None, caller, vendor).await,
        }
    }

    async fn resolve_checked(
        &self,
        requester_extension: Option<&ExtensionId>,
        caller: Option<&ironclaw_host_api::ids::UserId>,
        vendor: &str,
    ) -> Result<Option<ironclaw_auth::ResolvedVendorAuthRecipe>, AuthProductError> {
        match requester_extension {
            Some(requester_extension) => {
                self.installed_recipes
                    .resolve_checked(Some(requester_extension), caller, vendor)
                    .await
            }
            None => {
                self.static_recipes
                    .resolve_checked(None, caller, vendor)
                    .await
            }
        }
    }
}

fn register_vendor_client_config(
    credentials: &mut CompositionClientCredentials,
    recipes: &StaticAuthRecipeResolver,
    config: &OAuthProviderBackendConfig,
) {
    use secrecy::ExposeSecret as _;

    let Some(resolved) = recipes.recipe_for_vendor(&config.vendor) else {
        tracing::warn!(
            vendor = config.vendor,
            "no bundled recipe for configured OAuth vendor; client material not wired"
        );
        return;
    };
    // Matched exhaustively rather than with a `let ... else`, so a new auth
    // method has to state whether deployment-configured client material means
    // anything to it. `device_link` is the case that proves the point: it is
    // the one method with no client-credential concept at all — the recipe is
    // display metadata and the handshake runs inside the extension's adapter —
    // so it is a quiet, expected no-op, not the anomaly the `warn!` describes.
    // Left on the fallthrough it would emit "recipe is not oauth2_code" at
    // every boot of a deployment that legitimately configured a device-link
    // vendor.
    use ironclaw_extension_contracts::recipe::VendorAuthRecipe;
    let recipe = match &resolved.recipe {
        VendorAuthRecipe::Oauth2Code(recipe) => recipe,
        VendorAuthRecipe::DeviceLink(_) => {
            tracing::debug!(
                vendor = config.vendor,
                "vendor recipe is device_link; it holds no client credentials, nothing to wire"
            );
            return;
        }
        VendorAuthRecipe::ApiKey(_) => {
            tracing::warn!(
                vendor = config.vendor,
                "configured OAuth vendor's recipe is not oauth2_code; client material not wired"
            );
            return;
        }
    };
    let Some(handles) = &recipe.client_credentials else {
        tracing::debug!(
            vendor = config.vendor,
            "vendor recipe uses dynamic client registration; static client material ignored"
        );
        return;
    };
    credentials.register_static(
        handles.client_id_handle.as_str(),
        SecretString::from(config.client.client_id.as_str().to_string()),
    );
    if let (Some(secret_handle), Some(secret)) =
        (&handles.client_secret_handle, &config.client.client_secret)
    {
        credentials.register_static(
            secret_handle.as_str(),
            SecretString::from(secret.expose_secret().to_string()),
        );
    }
}

fn callback_base_from_redirect(redirect: &str) -> Option<EngineCallbackBase> {
    let prefix = redirect.strip_suffix("/callback")?;
    let (base, _vendor) = prefix.rsplit_once('/')?;
    EngineCallbackBase::new(base).ok()
}

fn compose_auth_engine(
    recipes: Arc<dyn AuthRecipeResolver>,
    client_credentials: CompositionClientCredentials,
    callback_base: Option<EngineCallbackBase>,
    secret_store: Arc<dyn SecretStorePort>,
    runtime_ports: ProductAuthProviderRuntimePorts,
    provider_instance_remediation: BTreeMap<VendorId, String>,
) -> Result<OAuthProviderComposition, RebornBuildError> {
    let Some(callback_base) = callback_base else {
        tracing::debug!("no OAuth callback base configured; auth engine not composed");
        return Ok(OAuthProviderComposition {
            engine: None,
            client: None,
            gate_driver: None,
            provider_instance_readiness: Arc::new(ClientCredentialProviderReadiness::new(
                None,
                provider_instance_remediation,
            )),
        });
    };
    let egress: Arc<dyn RuntimeHttpEgress> = Arc::new(ObligationStagedAuthEgress::new(
        runtime_ports.runtime_http_egress(),
        runtime_ports.obligation_handler(),
    ));
    let engine = Arc::new(AuthEngine::new(AuthEngineDeps {
        recipes,
        client_credentials: Arc::new(client_credentials),
        egress,
        secret_store: Arc::clone(&secret_store),
        callback_base,
        dcr_client_name: DCR_CLIENT_NAME.to_string(),
    }));
    let gate_driver = Arc::new(OAuthGateFlowDriver::new(
        Arc::clone(&engine),
        Arc::clone(&secret_store),
    ));
    tracing::debug!("product-auth auth engine composed");
    Ok(OAuthProviderComposition {
        client: Some(Arc::clone(&engine) as Arc<dyn AuthProviderClient>),
        provider_instance_readiness: Arc::new(ClientCredentialProviderReadiness::new(
            Some(Arc::clone(&engine)),
            provider_instance_remediation,
        )),
        engine: Some(engine),
        gate_driver: Some(gate_driver),
    })
}

/// Wraps the production egress so every engine vendor call runs with its
/// request-carried network policy staged as an invoke obligation.
struct ObligationStagedAuthEgress {
    inner: Arc<dyn RuntimeHttpEgress>,
    obligations: Arc<dyn CapabilityObligationHandler>,
}

impl ObligationStagedAuthEgress {
    fn new(
        inner: Arc<dyn RuntimeHttpEgress>,
        obligations: Arc<dyn CapabilityObligationHandler>,
    ) -> Self {
        Self { inner, obligations }
    }

    async fn stage(
        &self,
        request: &RuntimeHttpEgressRequest,
    ) -> Result<(), RuntimeHttpEgressError> {
        authorize_auth_egress(
            Arc::clone(&self.obligations),
            &request.scope,
            &request.capability_id,
            &request.network_policy,
        )
        .await
        .map_err(|_| RuntimeHttpEgressError::Request {
            reason: "auth egress network policy could not be staged".to_string(),
            request_bytes: 0,
            response_bytes: 0,
        })
    }

    async fn discard(&self, request: &RuntimeHttpEgressRequest) {
        discard_auth_egress_policy(
            Arc::clone(&self.obligations),
            &request.scope,
            &request.capability_id,
            &request.network_policy,
        )
        .await;
    }
}

impl fmt::Debug for ObligationStagedAuthEgress {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ObligationStagedAuthEgress")
            .finish()
    }
}

#[async_trait::async_trait]
impl RuntimeHttpEgress for ObligationStagedAuthEgress {
    async fn execute(
        &self,
        request: RuntimeHttpEgressRequest,
    ) -> Result<RuntimeHttpEgressResponse, RuntimeHttpEgressError> {
        self.stage(&request).await?;
        let result = self.inner.execute(request.clone()).await;
        self.discard(&request).await;
        result
    }

    async fn execute_credential_exchange(
        &self,
        request: RuntimeHttpEgressRequest,
    ) -> Result<RuntimeHttpEgressResponse, RuntimeHttpEgressError> {
        self.stage(&request).await?;
        let result = self
            .inner
            .execute_credential_exchange(request.clone())
            .await;
        // Success or failure, the staged policy must not outlive the call.
        self.discard(&request).await;
        result
    }
}

async fn authorize_auth_egress(
    handler: Arc<dyn CapabilityObligationHandler>,
    scope: &ResourceScope,
    capability_id: &ironclaw_host_api::ids::CapabilityId,
    policy: &NetworkPolicy,
) -> Result<(), AuthProductError> {
    let context = auth_execution_context(scope.clone())?;
    let estimate = ResourceEstimate {
        network_egress_bytes: policy.max_egress_bytes,
        ..ResourceEstimate::default()
    };
    handler
        .satisfy(CapabilityObligationRequest {
            phase: CapabilityObligationPhase::Invoke,
            context: &context,
            capability_id,
            estimate: &estimate,
            obligations: &[Obligation::ApplyNetworkPolicy {
                policy: policy.clone(),
            }],
        })
        .await
        .map_err(|error| {
            tracing::warn!(
                target: "ironclaw::reborn::oauth",
                obligation_error = ?error,
                "auth egress network policy could not be staged"
            );
            AuthProductError::BackendUnavailable
        })
}

async fn discard_auth_egress_policy(
    handler: Arc<dyn CapabilityObligationHandler>,
    scope: &ResourceScope,
    capability_id: &ironclaw_host_api::ids::CapabilityId,
    policy: &NetworkPolicy,
) {
    let context = match auth_execution_context(scope.clone()) {
        Ok(context) => context,
        Err(error) => {
            tracing::warn!(
                target: "ironclaw::reborn::oauth",
                ?error,
                "skipped auth egress-policy discard: execution context unavailable"
            );
            return;
        }
    };
    let estimate = ResourceEstimate {
        network_egress_bytes: policy.max_egress_bytes,
        ..ResourceEstimate::default()
    };
    if let Err(error) = handler
        .abort(CapabilityObligationAbortRequest {
            phase: CapabilityObligationPhase::Invoke,
            context: &context,
            capability_id,
            estimate: &estimate,
            obligations: &[Obligation::ApplyNetworkPolicy {
                policy: policy.clone(),
            }],
            outcome: &CapabilityObligationOutcome::default(),
        })
        .await
    {
        tracing::warn!(
            obligation_error = ?error,
            "failed to discard staged auth egress policy after vendor call"
        );
    }
}

fn auth_execution_context(
    resource_scope: ResourceScope,
) -> Result<ironclaw_host_api::scope::ExecutionContext, AuthProductError> {
    let context = ironclaw_host_api::scope::ExecutionContext {
        run_id: None,
        invocation_id: resource_scope.invocation_id,
        correlation_id: CorrelationId::new(),
        process_id: None,
        parent_process_id: None,
        tenant_id: resource_scope.tenant_id.clone(),
        user_id: resource_scope.user_id.clone(),
        authenticated_actor_user_id: None,
        agent_id: resource_scope.agent_id.clone(),
        project_id: resource_scope.project_id.clone(),
        mission_id: resource_scope.mission_id.clone(),
        thread_id: resource_scope.thread_id.clone(),
        origin: None,
        extension_id: ExtensionId::new("ironclaw_auth").map_err(|error| {
            tracing::warn!(%error, "auth execution-context extension id invalid");
            AuthProductError::BackendUnavailable
        })?,
        runtime: RuntimeKind::System,
        trust: TrustClass::System,
        grants: CapabilitySet::default(),
        mounts: MountView::default(),
        resource_scope,
    };
    context.validate().map_err(|error| {
        tracing::warn!(%error, "auth execution-context validation failed");
        AuthProductError::InvalidRequest {
            reason: "auth execution context validation failed".to_string(),
        }
    })?;
    Ok(context)
}

/// The channel-pairing registry, filled once the extension host that owns it
/// exists (after this resolver is built). Unfilled means no pairing service
/// exists on this deployment.
pub(super) type PairingRegistrySlot =
    Arc<std::sync::OnceLock<Arc<ironclaw_extension_host::channel_pairing::ChannelPairingRegistry>>>;

#[derive(Clone)]
pub(super) struct ProductAuthRuntimeCredentialResolver {
    accounts: Arc<dyn RuntimeCredentialAccountSelectionService>,
    refresher: Arc<dyn RuntimeCredentialAccountRefreshService>,
    /// The product-auth bundle, read at call time for its device-link driver
    /// (attached after the extension host exists).
    product_auth: Arc<RebornProductAuthServices>,
    /// The recipe-driven auth engine, which answers "can an OAuth sign-in
    /// start for this provider" from the requester's recipe and the same
    /// client-credential chain it uses to start one.
    // arch-exempt: optional_arc, a deployment with no OAuth callback base composes no engine (and no gate driver), plan #8102
    oauth_engine: Option<Arc<AuthEngine>>,
    pairing: PairingRegistrySlot,
}

impl ProductAuthRuntimeCredentialResolver {
    pub(super) fn new(
        product_auth: Arc<RebornProductAuthServices>,
        oauth_engine: Option<Arc<AuthEngine>>,
        pairing: PairingRegistrySlot,
    ) -> Self {
        Self {
            accounts: product_auth.runtime_credential_account_selection_service(),
            refresher: product_auth.runtime_credential_account_refresh_service(),
            product_auth,
            oauth_engine,
            pairing,
        }
    }

    /// Whether this install can offer the user anything to act on for a
    /// missing credential with this setup — the answer behind both the
    /// resolver's `ProviderNotConfigured` and the host's pre-gate check.
    ///
    /// - pasted token: the requirement-derived token card is always
    ///   serviceable;
    /// - OAuth: needs an auth engine (an OAuth callback address), a resolvable
    ///   and valid sign-in recipe, and the client credentials it names; an
    ///   unreadable credential store is a backend fault, never a gap;
    /// - pairing: needs a pairing service registered for the requester;
    /// - device link: needs the device-link driver;
    /// - retired: never serviceable.
    async fn setup_gap(
        &self,
        request: &RuntimeCredentialAccountRequest<'_>,
    ) -> Result<Option<CredentialSetupGap>, CredentialStageError> {
        use ironclaw_host_api::capability::RuntimeCredentialAccountSetup as Setup;
        match request.setup {
            Setup::ManualToken => Ok(None),
            Setup::Retired => Ok(Some(CredentialSetupGap::RetiredSetup)),
            Setup::Pairing => {
                let registered = self.pairing.get().is_some_and(|registry| {
                    registry.get(request.requester_extension.as_str()).is_some()
                });
                Ok((!registered).then_some(CredentialSetupGap::PairingUnavailable))
            }
            Setup::DeviceLink => Ok(self
                .product_auth
                .device_link_driver()
                .is_none()
                .then_some(CredentialSetupGap::DeviceLinkUnavailable)),
            Setup::OAuth { .. } => {
                self.oauth_setup_gap(request.scope, request.provider, request.requester_extension)
                    .await
            }
        }
    }

    async fn oauth_setup_gap(
        &self,
        scope: &ResourceScope,
        provider: &VendorId,
        requester_extension: &ExtensionId,
    ) -> Result<Option<CredentialSetupGap>, CredentialStageError> {
        // No auth engine (no OAuth callback base): no OAuth sign-in can
        // start for any vendor, and no gate driver exists to offer one. The
        // missing piece is the callback address — client credentials would
        // not help, and dynamically registered vendors never need them.
        let Some(engine) = self.oauth_engine.as_ref() else {
            return Ok(Some(CredentialSetupGap::CallbackOriginMissing));
        };
        let availability = engine
            .oauth_client_availability(
                Some(requester_extension),
                Some(&scope.user_id),
                provider.as_str(),
            )
            .await
            .map_err(|error| {
                tracing::debug!(
                    provider = %provider,
                    requester_extension = %requester_extension,
                    %error,
                    "OAuth client availability could not be read; reporting a backend fault"
                );
                CredentialStageError::Backend
            })?;
        Ok(match availability {
            ironclaw_auth::OAuthClientAvailability::Available => None,
            ironclaw_auth::OAuthClientAvailability::NotConfigured => {
                Some(CredentialSetupGap::ClientCredentialsMissing)
            }
            ironclaw_auth::OAuthClientAvailability::NoRecipe => {
                Some(CredentialSetupGap::SignInRecipeMissing)
            }
            ironclaw_auth::OAuthClientAvailability::InvalidRecipe => {
                Some(CredentialSetupGap::SignInRecipeInvalid)
            }
            // Undecidable: keep the gate rather than tell the user to fix a
            // recipe that may be fine.
            ironclaw_auth::OAuthClientAvailability::RecipeUnreadable => None,
        })
    }
}

impl fmt::Debug for ProductAuthRuntimeCredentialResolver {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ProductAuthRuntimeCredentialResolver")
            .field("accounts", &"<credential_account_service>")
            .finish()
    }
}

#[async_trait::async_trait]
impl RuntimeCredentialAccountResolver for ProductAuthRuntimeCredentialResolver {
    async fn resolve_access_secret(
        &self,
        request: RuntimeCredentialAccountRequest<'_>,
    ) -> Result<RuntimeCredentialAccessSecret, CredentialStageError> {
        let probe = request;
        match self.resolve_configured_account(request).await {
            // The account is missing or unusable. When this install cannot
            // offer the user anything to act on for it, an auth gate could
            // never render a sign-in and the run would park forever: fail as
            // a setup fault naming the gap instead.
            Err(CredentialStageError::AuthRequired) => match self.setup_gap(&probe).await? {
                Some(gap) => {
                    tracing::debug!(
                        provider = %probe.provider,
                        requester_extension = %probe.requester_extension,
                        ?gap,
                        "runtime product-auth account missing and its setup cannot be offered"
                    );
                    Err(CredentialStageError::ProviderNotConfigured { gap })
                }
                None => Err(CredentialStageError::AuthRequired),
            },
            result => result,
        }
    }

    async fn credential_setup_gap(
        &self,
        request: RuntimeCredentialAccountRequest<'_>,
    ) -> Result<Option<CredentialSetupGap>, CredentialStageError> {
        self.setup_gap(&request).await
    }
}

impl ProductAuthRuntimeCredentialResolver {
    /// Select, refresh, and validate the caller's account for `request`.
    async fn resolve_configured_account(
        &self,
        request: RuntimeCredentialAccountRequest<'_>,
    ) -> Result<RuntimeCredentialAccessSecret, CredentialStageError> {
        let selection_request = runtime_credential_account_selection_request(
            request.scope,
            request.provider,
            request.setup.clone(),
            request.provider_scopes,
            request.requester_extension,
        )?;
        let account = self
            .accounts
            .select_unique_configured_runtime_account(selection_request.clone())
            .await
            .map_err(|error| {
                tracing::debug!(
                    provider = %request.provider,
                    requester_extension = %request.requester_extension,
                    auth_error = ?error,
                    "runtime product-auth account selection failed"
                );
                map_account_error(error)
            })?;
        tracing::debug!(
            provider = %request.provider,
            requester_extension = %request.requester_extension,
            has_access_secret = account.access_secret.is_some(),
            has_refresh_secret = account.refresh_secret.is_some(),
            status = ?account.status,
            "runtime product-auth account selected"
        );
        let account = self
            .refresher
            .refresh_configured_runtime_account(selection_request, account, self.accounts.as_ref())
            .await
            .map_err(|error| {
                tracing::debug!(
                    provider = %request.provider,
                    requester_extension = %request.requester_extension,
                    auth_error = ?error,
                    "runtime product-auth account refresh failed"
                );
                map_account_error(error)
            })?;
        tracing::debug!(
            provider = %request.provider,
            requester_extension = %request.requester_extension,
            has_access_secret = account.access_secret.is_some(),
            has_refresh_secret = account.refresh_secret.is_some(),
            status = ?account.status,
            "runtime product-auth account refresh resolved"
        );
        if account.status != CredentialAccountStatus::Configured {
            return Err(CredentialStageError::AuthRequired);
        }
        let handle = account.access_secret.ok_or(CredentialStageError::Backend)?;
        Ok(RuntimeCredentialAccessSecret {
            scope: account.scope.resource,
            handle,
        })
    }
}

pub(crate) fn auth_continuation_dispatcher(
    turn_coordinator: Arc<dyn ironclaw_turns::TurnCoordinator>,
    blocked_auth_gate_source: Option<
        Arc<dyn ironclaw_processes::ProcessGateQuerySource<Error = ironclaw_turns::TurnError>>,
    >,
    notification_inbox: Option<ComposedNotificationInbox>,
) -> Arc<dyn RebornAuthContinuationDispatcher> {
    let fanout_notification_inbox = notification_inbox.as_ref().map(Arc::clone);
    let dispatcher = ProductAuthTurnGateResumeDispatcher::new(Arc::clone(&turn_coordinator));
    let dispatcher = match notification_inbox {
        Some(inbox) => dispatcher.with_notification_inbox(inbox),
        None => dispatcher,
    };
    let single_run: Arc<dyn RebornAuthContinuationDispatcher> = Arc::new(dispatcher);
    match blocked_auth_gate_source {
        // Local paths fan a completed flow out to the caller's other
        // provider-blocked runs (pair/authorize once, all waiting chats
        // continue). Production-shaped builders pass None until their
        // turn-state snapshot source is wired.
        Some(gate_source) => {
            let fanout = ironclaw_assistant::BlockedAuthResumeFanout::new(
                single_run,
                gate_source,
                turn_coordinator,
            );
            let fanout = match fanout_notification_inbox {
                Some(inbox) => fanout.with_notification_inbox(inbox),
                None => fanout,
            };
            Arc::new(fanout)
        }
        None => single_run,
    }
}

pub(super) struct ProductAuthServicesCompositionInput {
    pub(super) ports: RebornProductAuthServicePorts,
    pub(super) turn_coordinator: Arc<dyn ironclaw_turns::TurnCoordinator>,
    pub(super) blocked_auth_snapshot_source: Option<
        Arc<dyn ironclaw_processes::ProcessGateQuerySource<Error = ironclaw_turns::TurnError>>,
    >,
    pub(super) provider_composition: OAuthProviderComposition,
    pub(super) security_audit_sink: Option<Arc<dyn ironclaw_event_log::SecurityAuditSink>>,
    pub(super) secret_store: Arc<dyn SecretStorePort>,
    pub(super) nearai_mcp_host_managed_scope: Option<AuthProductScope>,
    pub(super) credential_account_visibility_policy:
        Option<Arc<dyn ironclaw_auth::RuntimeCredentialAccountVisibilityPolicy>>,
    /// Durable auth-flow records for composition-owned product auth.
    pub(super) flow_record_source: Option<Arc<dyn ironclaw_auth::AuthFlowRecordSource>>,
    pub(super) notification_inbox: Option<ComposedNotificationInbox>,
}

pub(super) fn compose_product_auth_services(
    input: ProductAuthServicesCompositionInput,
) -> Result<
    (
        RebornProductAuthServices,
        Arc<dyn RebornAuthContinuationDispatcher>,
    ),
    RebornBuildError,
> {
    let ProductAuthServicesCompositionInput {
        ports,
        turn_coordinator,
        blocked_auth_snapshot_source,
        provider_composition,
        security_audit_sink,
        secret_store,
        nearai_mcp_host_managed_scope,
        credential_account_visibility_policy,
        flow_record_source,
        notification_inbox,
    } = input;
    let builder_owned_durable_auth = flow_record_source.is_some();
    let ports = match provider_composition.client {
        Some(provider_client) => ports.with_provider_client(provider_client),
        None if builder_owned_durable_auth => ports.with_current_provider_client(),
        None => ports,
    };
    let base_continuation = auth_continuation_dispatcher(
        turn_coordinator,
        blocked_auth_snapshot_source,
        notification_inbox,
    );
    let mut services = ports.into_services(Arc::clone(&base_continuation), secret_store);
    if let Some(sink) = security_audit_sink {
        services = services.with_security_audit_sink(sink);
    }
    if let Some(policy) = credential_account_visibility_policy {
        services = services.with_credential_account_visibility_policy(policy);
    }
    if let Some(engine) = provider_composition.engine {
        services = services.with_auth_engine(engine);
    }
    if let Some(driver) = provider_composition.gate_driver {
        services = services.with_oauth_gate_driver(driver);
    }
    if let Some(scope) = nearai_mcp_host_managed_scope {
        services = services
            .with_host_managed_nearai_credential_scope(scope)
            .map_err(|error| RebornBuildError::InvalidConfig {
                reason: format!("host-managed NEAR AI credential scope is invalid: {error}"),
            })?;
    }
    if let Some(source) = flow_record_source {
        services = services.with_flow_record_source(source);
    }
    Ok((services, base_continuation))
}

#[cfg(test)]
mod client_credential_precedence_tests {
    use super::*;
    use secrecy::ExposeSecret as _;

    fn secret(value: &str) -> SecretString {
        SecretString::from(value.to_string())
    }

    /// An operator entering vendor client credentials in the Web UI is making
    /// a later and more specific statement than the image's deployment
    /// configuration, and on a deployment where each install brings its own
    /// OAuth client it is the only statement that can differ per install.
    #[test]
    fn administrator_configuration_outranks_deployment_material() {
        let resolved = prefer_configured(Some(secret("admin-client")), Some(&secret("env-client")))
            .expect("a value resolves");
        assert_eq!(resolved.expose_secret(), "admin-client");
    }

    /// Deployments that bake client material and never open the Web UI form
    /// must keep working untouched.
    #[test]
    fn deployment_material_is_the_fallback() {
        let resolved =
            prefer_configured(None, Some(&secret("env-client"))).expect("a value resolves");
        assert_eq!(resolved.expose_secret(), "env-client");
    }

    #[test]
    fn neither_source_resolves_to_nothing() {
        assert!(prefer_configured(None, None).is_none());
    }
}
