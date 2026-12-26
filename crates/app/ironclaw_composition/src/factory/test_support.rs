use super::*;

#[cfg(feature = "test-support")]
use ironclaw_host_api::{
    action::NetworkPolicy,
    capability::{CapabilityGrant, EffectKind, GrantConstraints},
    ids::{CapabilityGrantId, ExtensionId},
    scope::Principal,
};
#[cfg(feature = "test-support")]
use ironclaw_trust::{AuthorityCeiling, EffectiveTrustClass, TrustDecision, TrustProvenance};

/// Harness-facing wiring for
/// `RebornRuntime::start_channel_host_assembly_for_test`: the test group
/// supplies its own run-world services; everything else is production.
#[cfg(any(test, feature = "test-support"))]
pub struct ChannelHostAssemblyTestWiring {
    pub thread_service: Arc<dyn SessionThreadService>,
    pub turn_coordinator: Arc<dyn ironclaw_turns::TurnCoordinator>,
    /// The steering queue the harness's runs drain. A busy channel message
    /// steers into exactly this queue (production wires the runtime's one
    /// queue the same way); a separate queue would strand every steer.
    pub input_enqueue: Arc<dyn ironclaw_loop_host::HostInputEnqueuePort>,
    pub identity: ironclaw_extension_host::channel_host::ChannelHostIdentity,
    pub run_delivery_settings: ironclaw_assistant::RunDeliverySettings,
    /// The reply projection the group's runs feed. Publication is started on
    /// the delivery coordinator exactly once, so the harness hands the
    /// projection its milestones actually land in.
    pub reply_projection: Arc<ironclaw_assistant::projection::reply::ReplyProjection>,
}

#[allow(
    dead_code,
    reason = "test-support helper methods are consumed selectively by downstream integration harnesses"
)]
impl RebornRuntimeStores {
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn local_runtime_for_test(&self) -> Option<&Self> {
        Some(self)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn approval_requests_for_test(&self) -> &Arc<ComposedApprovalRequestStore> {
        &self.approval_requests
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn capability_leases_for_test(&self) -> &Arc<ComposedCapabilityLeaseStore> {
        &self.capability_leases
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn capability_policy_for_test(&self) -> &Arc<BuiltinCapabilityPolicy> {
        &self.capability_policy
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn persistent_approval_policies_for_test(
        &self,
    ) -> &Arc<ComposedPersistentApprovalPolicyStore> {
        &self.persistent_approval_policies
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn tool_permission_overrides_for_test(
        &self,
    ) -> &Arc<ComposedToolPermissionOverrideStore> {
        &self.tool_permission_overrides
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn auto_approve_settings_for_test(&self) -> &Arc<ComposedAutoApproveSettingStore> {
        &self.auto_approve_settings
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn outbound_preferences_for_test(
        &self,
    ) -> &Arc<dyn CommunicationPreferenceRepository> {
        &self.outbound_preferences
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn outbound_state_for_test(
        &self,
    ) -> &Arc<dyn ironclaw_outbound::OutboundStateStorePort> {
        &self.outbound_state
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn delivered_gate_routes_for_test(&self) -> &Arc<dyn DeliveredGateRouteStore> {
        &self.delivered_gate_routes
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn triggered_run_delivery_for_test(&self) -> &Arc<dyn TriggeredRunDeliveryStore> {
        &self.triggered_run_delivery
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn in_memory_budget_event_sink_for_test(
        &self,
    ) -> &Arc<ironclaw_resources::InMemoryBudgetEventSink> {
        &self.in_memory_budget_event_sink
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn memory_mounts_for_test(&self) -> &MountView {
        &self.memory_mounts
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn system_extensions_lifecycle_mounts_for_test(&self) -> &MountView {
        &self.system_extensions_lifecycle_mounts
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn workspace_filesystem_for_test(
        &self,
    ) -> &Arc<ScopedFilesystem<CompositeRootFilesystem>> {
        &self.workspace_filesystem
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn extension_filesystem_for_test(&self) -> &Arc<CompositeRootFilesystem> {
        &self.extension_filesystem
    }

    /// The deployment's workspace mount policy, for tests that build a
    /// production-shaped capability-port factory.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn workspace_mount_policy_for_test(
        &self,
    ) -> &crate::runtime_mounts::WorkspaceMountPolicy {
        &self.workspace_mounts
    }

    /// The shared scoped secret store backing this composition.
    pub(crate) fn secret_store(&self) -> Arc<dyn ironclaw_secrets::SecretStorePort> {
        Arc::clone(&self.secret_store)
    }
}

#[cfg(feature = "test-support")]
pub struct ActiveExtensionAuthorityForTest {
    pub grants: Vec<CapabilityGrant>,
    pub provider_trust: Vec<(ExtensionId, TrustDecision)>,
}

#[cfg(feature = "test-support")]
pub(crate) async fn active_extension_authority_for_test(
    extension_management: &RebornLocalExtensionManagementPort,
    grantee: &ExtensionId,
) -> Result<ActiveExtensionAuthorityForTest, ironclaw_assistant::ProductSurfaceFailure> {
    let active_capabilities = extension_management
        .active_model_visible_capabilities()
        .await?;
    let grants = active_capabilities
        .iter()
        .map(|capability| CapabilityGrant {
            id: CapabilityGrantId::new(),
            capability: capability.id.clone(),
            grantee: Principal::Extension(grantee.clone()),
            issued_by: Principal::HostRuntime,
            constraints: active_extension_grant_constraints_for_test(capability),
        })
        .collect();
    let mut effects_by_provider: std::collections::BTreeMap<ExtensionId, Vec<EffectKind>> =
        std::collections::BTreeMap::new();
    for capability in &active_capabilities {
        let effects = effects_by_provider
            .entry(capability.provider.clone())
            .or_default();
        for effect in &capability.effects {
            if !effects.contains(effect) {
                effects.push(*effect);
            }
        }
    }
    let provider_trust = effects_by_provider
        .into_iter()
        .map(|(provider, allowed_effects)| {
            (
                provider,
                TrustDecision {
                    effective_trust: EffectiveTrustClass::user_trusted(),
                    authority_ceiling: AuthorityCeiling {
                        allowed_effects,
                        max_resource_ceiling: None,
                    },
                    provenance: TrustProvenance::AdminConfig,
                    evaluated_at: chrono::Utc::now(),
                },
            )
        })
        .collect();
    Ok(ActiveExtensionAuthorityForTest {
        grants,
        provider_trust,
    })
}

#[cfg(feature = "test-support")]
fn active_extension_grant_constraints_for_test(
    capability: &ironclaw_extension_host::ActiveExtensionCapability,
) -> GrantConstraints {
    GrantConstraints {
        allowed_effects: capability.effects.clone(),
        mounts: MountView::default(),
        network: active_extension_network_policy_for_test(capability),
        secrets: {
            let mut handles = Vec::new();
            for credential in &capability.runtime_credentials {
                if !handles.contains(&credential.handle) {
                    handles.push(credential.handle.clone());
                }
            }
            handles
        },
        resource_ceiling: None,
        expires_at: None,
        max_invocations: None,
    }
}

#[cfg(feature = "test-support")]
fn active_extension_network_policy_for_test(
    capability: &ironclaw_extension_host::ActiveExtensionCapability,
) -> NetworkPolicy {
    // Delegate to the production manifest-egress policy builder (the bundled
    // packages declare their egress in their manifests now — no per-provider
    // special-case, and no first-party dependency in this test-support seam).
    ironclaw_extension_host::capability_surface::extension_network_policy(capability)
}

/// Bundle returned by `RebornRuntime::standalone_attachment_test_support_for_test`
/// (C-ATTACH seam). Test-support only — zero bytes shipped in production builds.
#[cfg(feature = "test-support")]
#[derive(Clone)]
pub struct AttachmentTestSupport {
    pub read_port: Arc<dyn ironclaw_loop_host::LoopAttachmentReadPort>,
    pub lander: Arc<dyn ironclaw_attachments::InboundAttachmentLander>,
}

#[cfg(feature = "test-support")]
#[derive(Clone)]
pub struct RebornApprovalTestParts {
    pub approval_requests: Arc<dyn ironclaw_approvals::ApprovalRequestStorePort>,
    pub capability_leases: Arc<dyn ironclaw_authorization::CapabilityLeaseStorePort>,
    /// Durable model-visible gate-record store, shared across the group's threads
    /// so a gate raised on one thread can be read back on another.
    pub gate_record_store: Arc<dyn ironclaw_approvals::GateRecordStorePort>,
    /// Durable host-private replay-payload store (§5.3 Stage 2a-i), shared across
    /// the group's threads/turns so a gate/auth resume reconstitutes the input the
    /// original raise persisted. Backed by the same composite root as production
    /// `capability_wiring`, so the harness store round-trips identically.
    pub replay_payload_store: Arc<dyn ironclaw_capabilities::ReplayPayloadStorePort>,
}

/// Thin void wrapper over [`build_default_database_roots`] for
/// `#[cfg(feature = "test-support")]` callers that need to mount the standalone
/// database roots but don't need the opaque `DurableBackend` handle
/// (which is private to this module).
///
/// Used by `test_support::build_default_database_roots_for_test`.
#[cfg(feature = "test-support")]
pub(crate) async fn mount_default_database_roots(
    root: &Path,
    composite: &mut CompositeRootFilesystem,
) -> Result<(), RebornBuildError> {
    build_default_database_roots(root, composite)
        .await
        .map(|_| ())
}

/// Test-only (T5 restart-survival seam): open a FRESH standalone root
/// filesystem at an existing `storage_root`, for reconstructing the generic
/// channel-identity store the way production boot does
/// (`build_runtime_substrate` → `FilesystemChannelIdentityStore::new` over the
/// composed root). `libsql`-only: the `EmbeddedLibsql` non-libsql
/// arm mounts a fresh `InMemoryBackend`, which could only ever report
/// absence. Tests only; zero bytes in production.
#[cfg(feature = "test-support")]
pub(crate) async fn open_standalone_root_filesystem_for_test(
    storage_root: &Path,
) -> Result<Arc<dyn RootFilesystem>, RebornBuildError> {
    let workspace_root = storage_root.join("workspace");
    let bundle = build_filesystem(
        storage_root,
        &workspace_root,
        None,
        DurableStorageInput::EmbeddedLibsql,
    )
    .await?;
    Ok(bundle.filesystem)
}

/// Test-only (E-DURABLE seam): open a FRESH, independent
/// [`ExtensionInstallationStore`] at an existing standalone `storage_root`,
/// paralleling how `assert_reply_persists_after_reopen` opens a fresh libsql
/// handle rather than reusing the live one. Reuses the production
/// [`build_standalone_root_filesystem`] mounts and
/// [`ExtensionInstallationStore::default_state_path`] so the reopen
/// reads the exact durable `/system/extensions/.installations` state the
/// running harness wrote while extension package files still live on disk
/// (mirrors the production install-store load in [`build_runtime_substrate`],
/// above at the `extension_installation_store` binding). The store's virtual
/// state path has no identity dependency for standalone profiles, so no
/// tenant/user context is needed. Tests only; zero bytes in production builds.
#[cfg(feature = "test-support")]
pub(crate) async fn open_standalone_extension_installation_store_for_test(
    storage_root: &Path,
) -> Result<Arc<dyn ironclaw_extension_registry::ExtensionInstallationStorePort>, RebornBuildError>
{
    let workspace_root = storage_root.join("workspace");
    let bundle = build_filesystem(
        storage_root,
        &workspace_root,
        None,
        DurableStorageInput::EmbeddedLibsql,
    )
    .await?;
    let filesystem: Arc<dyn RootFilesystem> = bundle.filesystem;
    let state_path = ExtensionInstallationStore::default_state_path().map_err(|error| {
        RebornBuildError::InvalidConfig {
            reason: format!("extension installation state path invalid: {error}"),
        }
    })?;
    let host_ports =
        ironclaw_host_api::host_port::default_host_port_catalog().map_err(|error| {
            RebornBuildError::InvalidConfig {
                reason: format!("extension host port catalog could not be loaded: {error}"),
            }
        })?;
    let host_api_contracts = product_extension_host_api_contract_registry().map_err(|error| {
        RebornBuildError::InvalidConfig {
            reason: format!("extension host API contracts could not be loaded: {error}"),
        }
    })?;
    let store =
        ExtensionInstallationStore::load_at(filesystem, state_path, host_ports, host_api_contracts)
            .await
            .map_err(|error| RebornBuildError::InvalidConfig {
                reason: format!("extension installation state could not be reopened: {error}"),
            })?;
    Ok(Arc::new(store))
}

/// Test-only (C-DURABLE seam): open a FRESH, independent
/// [`ironclaw_approvals::ApprovalRequestStore`] at an existing standalone
/// `storage_root`, paralleling [`open_standalone_extension_installation_store_for_test`]
/// (same on-disk root; a sibling capability store). Reuses
/// [`mount_default_database_roots`] + the production [`crate::wrap_scoped`]
/// so the reopen mounts + scopes the SAME way `build_local_runtime` does when it
/// first builds `approval_requests` — the reopen path never drifts from
/// production. Tests only; zero bytes in production builds.
#[cfg(feature = "test-support")]
pub(crate) async fn open_standalone_approval_request_store_for_test(
    storage_root: &Path,
) -> Result<Arc<dyn ironclaw_approvals::ApprovalRequestStorePort>, RebornBuildError> {
    let mut composite = CompositeRootFilesystem::new();
    mount_default_database_roots(storage_root, &mut composite).await?;
    let scoped = crate::wrap_scoped(Arc::new(composite));
    Ok(Arc::new(ApprovalRequestStore::new(scoped)))
}

/// W6-COLD-SPOTS: fresh `CommunicationPreferenceRepository` reopen, mirrors
/// [`open_standalone_approval_request_store_for_test`]. Reuses
/// [`crate::outbound_store_assembly::build_outbound_stores`] — the same
/// composition-owned construction the
/// production `build_runtime_stores` path uses — so the reopen path
/// never drifts from production and needs no `disallowed_methods` exception.
/// Tests only.
#[cfg(feature = "test-support")]
pub(crate) async fn open_standalone_outbound_preferences_store_for_test(
    storage_root: &Path,
) -> Result<Arc<dyn CommunicationPreferenceRepository>, RebornBuildError> {
    let mut composite = CompositeRootFilesystem::new();
    mount_default_database_roots(storage_root, &mut composite).await?;
    Ok(
        crate::outbound_store_assembly::build_outbound_stores(Arc::new(composite))
            .outbound_preferences,
    )
}

/// Test-only (W5-WEBUI-API-1 seam): open FRESH, independent
/// [`ironclaw_approvals::ToolPermissionOverrideStore`] /
/// [`ironclaw_approvals::AutoApproveSettingStore`] /
/// [`ironclaw_approvals::PersistentApprovalPolicyStore`] handles at an
/// existing standalone `storage_root`, paralleling
/// [`open_standalone_approval_request_store_for_test`] (same on-disk root;
/// sibling capability stores). Reuses [`mount_default_database_roots`]
/// plus the production [`crate::wrap_scoped`] so the reopen mounts and scopes
/// the SAME way `build_runtime_stores` does when it first builds
/// `tool_permission_overrides` / `auto_approve_settings` /
/// `persistent_approval_policies` (above) — the reopen path never drifts from
/// production. Tests only; zero bytes in production builds.
#[cfg(feature = "test-support")]
pub(crate) async fn open_standalone_approval_settings_stores_for_test(
    storage_root: &Path,
) -> Result<
    (
        Arc<dyn ironclaw_approvals::CapabilityPermissionOverrideStorePort>,
        Arc<dyn ironclaw_approvals::AutoApproveSettingStorePort>,
        Arc<dyn ironclaw_approvals::PersistentApprovalPolicyStorePort>,
    ),
    RebornBuildError,
> {
    let mut composite = CompositeRootFilesystem::new();
    mount_default_database_roots(storage_root, &mut composite).await?;
    let scoped = crate::wrap_scoped(Arc::new(composite));
    let tool_permission_overrides: Arc<
        dyn ironclaw_approvals::CapabilityPermissionOverrideStorePort,
    > = Arc::new(ComposedToolPermissionOverrideStore::new(Arc::clone(
        &scoped,
    )));
    let auto_approve_settings: Arc<dyn ironclaw_approvals::AutoApproveSettingStorePort> =
        Arc::new(ComposedAutoApproveSettingStore::new(Arc::clone(&scoped)));
    let persistent_approval_policies: Arc<
        dyn ironclaw_approvals::PersistentApprovalPolicyStorePort,
    > = Arc::new(PersistentApprovalPolicyStore::new(scoped));
    Ok((
        tool_permission_overrides,
        auto_approve_settings,
        persistent_approval_policies,
    ))
}

/// Test-only (C-DURABLE seam): open a FRESH, independent
/// [`ironclaw_triggers::TriggerRepository`] at an existing standalone
/// `storage_root`, paralleling [`open_standalone_extension_installation_store_for_test`].
/// Reuses [`open_standalone_libsql_database`] (the same libSQL-open sequence
/// production uses) AND delegates to [`trigger_repository_for_durable_backend`] for
/// repository construction + migrations, so the reopen path shares the SAME
/// construction code as production standalone wiring — never a second place to
/// update if trigger repository setup changes. Tests only; zero bytes in
/// production builds.
#[cfg(feature = "test-support")]
pub(crate) async fn open_standalone_trigger_repository_for_test(
    storage_root: &Path,
) -> Result<Arc<dyn TriggerRepository>, RebornBuildError> {
    let mut composite = CompositeRootFilesystem::new();
    let backend = build_default_database_roots(storage_root, &mut composite).await?;
    trigger_repository_for_durable_backend(&backend).await
}

/// The ambient shared workspace view a test runtime carries.
///
/// A free function rather than a `RebornRuntimeStores` method: the
/// struct-member ratchet
/// (`ironclaw_architecture_tests::reborn_struct_test_support_ratchet`) counts
/// `#[cfg(test-support)]` *members* on production structs, while
/// `check_no_panics.py` requires the item-level `#[cfg]` for the `.expect()`
/// below. A gated free function satisfies both.
///
/// Panics under a per-caller policy, which has no shared view --- such a
/// deployment must be driven through the production seam instead.
#[cfg(test)]
pub(crate) fn workspace_mounts_for_test(stores: &RebornRuntimeStores) -> &MountView {
    shared_workspace_view(&stores.workspace_mounts)
        .expect("test runtime uses a shared workspace mount policy")
}

/// The skill view a lease-terms assertion must use, from the invocation's own scope. There is
/// deliberately no runtime field to read: production derives it per gate in
/// `PolicyApprovalLeaseTermsProvider::skill_mounts_for`, so a test must too.
#[cfg(test)]
pub(crate) fn skill_mounts_for_test(
    scope: &ironclaw_host_api::resource::ResourceScope,
) -> MountView {
    crate::runtime_mounts::db_backed_skill_management_mount_view(scope)
        .expect("skill mounts scope for test")
}

/// Returns `None` under a per-caller policy. Lives here rather than on
/// `WorkspaceMountPolicy` so the production type carries no test-only member.
#[cfg(test)]
pub(crate) fn shared_workspace_view(
    policy: &crate::runtime_mounts::WorkspaceMountPolicy,
) -> Option<&MountView> {
    match policy {
        crate::runtime_mounts::WorkspaceMountPolicy::Shared(view) => Some(view),
        crate::runtime_mounts::WorkspaceMountPolicy::PerCaller(_) => None,
    }
}
