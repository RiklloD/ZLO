use super::*;
use async_trait::async_trait;
use chrono::Utc;
use ironclaw_assistant::{
    notification_channels_set_operator_tool_info, outbound_delivery_synthetic_provider,
};
use ironclaw_extension_host::product_extension_host_api_contract_registry;
use ironclaw_extension_registry::{
    ExtensionInstallation, ExtensionInstallationError, ExtensionInstallationId,
    ExtensionInstallationStore, ExtensionInstallationStorePort, ExtensionManifest,
    ExtensionManifestRecord, ExtensionPackage, ExtensionRegistry, ManifestSource,
    MembershipDeactivation,
};
use ironclaw_filesystem::{DiskFilesystem, InMemoryBackend};
use ironclaw_host_api::{host_port::HostPortCatalog, path::VirtualPath};

fn capability_provider_contracts() -> ironclaw_extension_registry::HostApiContractRegistry {
    let mut contracts = ironclaw_extension_registry::HostApiContractRegistry::new();
    contracts
        .register(std::sync::Arc::new(
            ironclaw_extension_registry::CapabilityProviderHostApiContract::new()
                .expect("capability provider contract"),
        ))
        .expect("register capability provider contract");
    contracts
}

#[tokio::test]
async fn operator_tool_catalog_reads_shared_registry_updates() {
    let registry = Arc::new(SharedExtensionRegistry::new(ExtensionRegistry::new()));
    let synthetic_provider = outbound_delivery_synthetic_provider().expect("synthetic provider id");
    // No owner source: every registry tool is tenant-visible (the
    // assembly-without-extension-management case).
    let catalog = ActiveRegistryOperatorToolCatalog::new(
        Arc::clone(&registry),
        vec![
            notification_channels_set_operator_tool_info(synthetic_provider.clone())
                .expect("synthetic tool info"),
        ],
        None,
    );
    let caller = UserId::new("caller").expect("caller id");

    assert!(
        catalog
            .list_operator_tools(&caller)
            .await
            .iter()
            .any(|tool| {
                tool.capability_id.as_str()
                    == ironclaw_assistant::OUTBOUND_NOTIFICATION_CHANNELS_SET_CAPABILITY_ID
                    && tool.provider == synthetic_provider
            }),
        "synthetic outbound delivery capability must use the Settings > Tools provider key"
    );

    registry
        .insert(test_extension_package("dynamic-tools", "echo"))
        .expect("insert dynamic extension");

    let tools = catalog.list_operator_tools(&caller).await;

    assert!(
        tools
            .iter()
            .any(|tool| tool.capability_id.as_str() == "dynamic-tools.echo"),
        "catalog must read the shared registry at list time so lifecycle updates are visible"
    );
}

/// #5459 P1 leak fix: the settings/tools catalog is read by any
/// authenticated member, so it MUST hide another user's private tool. With
/// an owner source wired, `list_operator_tools(bob)` excludes alice's
/// private capability while `list_operator_tools(alice)` includes it; a
/// tenant-shared tool is visible to both. This is the caller-level pin for
/// the confirmed enumeration/metadata-disclosure blocker.
#[tokio::test]
async fn operator_tool_catalog_hides_foreign_private_tools() {
    use ironclaw_extension_host::AvailableExtensionCatalog;
    use ironclaw_extension_registry::{ExtensionLifecycleService, ExtensionManifestRef};
    use tokio::sync::Mutex;

    fn manifest_record(ext: &str, capability: &str) -> ExtensionManifestRecord {
        let toml = format!(
            "schema_version = \"reborn.extension_manifest.v2\"\n\
             id = \"{ext}\"\nname = \"{ext}\"\nversion = \"0.1.0\"\n\
             description = \"test\"\ntrust = \"third_party\"\n\n\
             [runtime]\nkind = \"wasm\"\nmodule = \"wasm/{ext}.wasm\"\n\n\
             [[host_api]]\nid = \"ironclaw.capability_provider/v1\"\n\
             section = \"capability_provider.tools\"\n\n\
             [capability_provider.tools]\n\n\
             [[capability_provider.tools.capabilities]]\nid = \"{ext}.{capability}\"\ndescription = \"{capability}\"\n\
             effects = [\"network\"]\ndefault_permission = \"ask\"\nvisibility = \"model\"\n\
             input_schema_ref = \"schemas/{capability}.input.json\"\n\
             output_schema_ref = \"schemas/{capability}.output.json\"\n"
        );
        ExtensionManifestRecord::from_toml(
            toml,
            ManifestSource::HostBundled,
            &HostPortCatalog::empty(),
            None,
            &product_extension_host_api_contract_registry().expect("contracts"),
            None,
        )
        .expect("manifest record")
    }

    let alice = UserId::new("alice").expect("alice id");
    let bob = UserId::new("bob").expect("bob id");

    // Store: alice privately owns `market-data`; `hacker-news` is tenant-shared.
    // Wrapped so the test can inject an owner-read failure (#5525 review).
    let store = Arc::new(OwnerReadFailingStore::new().await);
    for (ext, capability, owner) in [
        (
            "market-data",
            "snp500",
            InstallationOwner::user(alice.clone()),
        ),
        ("hacker-news", "top_stories", InstallationOwner::Tenant),
    ] {
        let ext_id = ExtensionId::new(ext).expect("ext id");
        store
            .upsert_manifest_and_installation(
                manifest_record(ext, capability),
                ExtensionInstallation::new(
                    ExtensionInstallationId::new(ext).expect("installation id"),
                    ext_id.clone(),
                    ExtensionManifestRef::new(ext_id, None),
                    Vec::new(),
                    Utc::now(),
                    owner,
                )
                .expect("installation"),
            )
            .await
            .expect("upsert manifest + installation");
    }
    let installation_store: Arc<dyn ExtensionInstallationStorePort> = store.clone();

    // Registry the catalog reads: both extensions' capabilities are
    // published, plus one anomalous capability with NO installation row.
    let registry = Arc::new(SharedExtensionRegistry::new(ExtensionRegistry::new()));
    registry
        .insert(test_extension_package("market-data", "snp500"))
        .expect("insert market-data");
    registry
        .insert(test_extension_package("hacker-news", "top_stories"))
        .expect("insert hacker-news");
    registry
        .insert(test_extension_package("orphan-tool", "probe"))
        .expect("insert orphan-tool");

    let trust_policy = Arc::new(
        ironclaw_trust::HostTrustPolicy::new(vec![Box::new(ironclaw_trust::AdminConfig::new())])
            .expect("trust policy"),
    );
    let port = Arc::new(RebornLocalExtensionManagementPort::new(
        ironclaw_extension_host::ExtensionLifecycleManagerDependencies {
            filesystem: Arc::new(DiskFilesystem::new()),
            catalog: AvailableExtensionCatalog::from_packages(Vec::new()),
            installation_store,
            lifecycle_service: Arc::new(Mutex::new(ExtensionLifecycleService::new(
                ExtensionRegistry::new(),
            ))),
            active_extensions: ironclaw_extension_host::ActiveExtensionPublisher::new(
                Arc::clone(&registry),
                trust_policy,
                Arc::new(ironclaw_trust::InvalidationBus::new()),
            ),
            credential_cleanup: None,
            tenant_operator_user_id: UserId::new("operator").expect("operator user id"),
            hosted_mcp_dependencies: ironclaw_extension_host::HostedMcpPreparationDependencies {
                runtime_ports: None,
                catalog_safety: ironclaw_extension_host::McpCatalogAdmissionPolicy::new(Arc::new(
                    ironclaw_safety::Sanitizer::new(),
                )),
                oauth_client_profiles: Arc::new(ironclaw_auth::EmptyOAuthClientProfileRegistry),
            },
        },
    ));

    let catalog = ActiveRegistryOperatorToolCatalog::new(registry, Vec::new(), Some(port));

    let ids_for = |tools: Vec<RebornOperatorToolInfo>| {
        tools
            .into_iter()
            .map(|t| t.capability_id.as_str().to_string())
            .collect::<Vec<_>>()
    };
    let bob_ids = ids_for(catalog.list_operator_tools(&bob).await);
    assert!(
        bob_ids.contains(&"hacker-news.top_stories".to_string()),
        "tenant-shared tool must be visible to every member: {bob_ids:?}"
    );
    assert!(
        !bob_ids.contains(&"market-data.snp500".to_string()),
        "alice's PRIVATE tool must not appear in bob's settings/tools catalog: {bob_ids:?}"
    );
    assert!(
        !bob_ids.contains(&"orphan-tool.probe".to_string()),
        "an installable capability without an owner row must fail closed: {bob_ids:?}"
    );

    let alice_ids = ids_for(catalog.list_operator_tools(&alice).await);
    assert!(
        alice_ids.contains(&"market-data.snp500".to_string())
            && alice_ids.contains(&"hacker-news.top_stories".to_string()),
        "the owner sees her own private tool plus shared tools: {alice_ids:?}"
    );
    assert!(
        !alice_ids.contains(&"orphan-tool.probe".to_string()),
        "the owner-row fail-closed default applies to every caller: {alice_ids:?}"
    );

    // #5525 review: when the owner map cannot be read at all, the
    // owner-aware assembly must hide every install-backed registry tool
    // (fail closed) instead of treating the empty map as all-shared.
    store
        .fail_list_installations
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let degraded_ids = ids_for(catalog.list_operator_tools(&bob).await);
    assert!(
        degraded_ids.is_empty(),
        "unreadable owner data must hide install-backed registry tools: {degraded_ids:?}"
    );

    // The next healthy read recovers the shared surface.
    let recovered_ids = ids_for(catalog.list_operator_tools(&bob).await);
    assert!(
        recovered_ids.contains(&"hacker-news.top_stories".to_string())
            && !recovered_ids.contains(&"market-data.snp500".to_string()),
        "a healthy re-read restores shared visibility only: {recovered_ids:?}"
    );
}

/// Store wrapper that fails `list_installations` once when armed —
/// injects the owner-read failure the settings catalog must fail closed
/// on (#5525 review).
struct OwnerReadFailingStore {
    inner: ExtensionInstallationStore,
    fail_list_installations: std::sync::atomic::AtomicBool,
}

impl OwnerReadFailingStore {
    async fn new() -> Self {
        Self {
            inner: filesystem_installation_store().await,
            fail_list_installations: std::sync::atomic::AtomicBool::new(false),
        }
    }
}

async fn filesystem_installation_store() -> ExtensionInstallationStore {
    ExtensionInstallationStore::load_at(
        Arc::new(InMemoryBackend::new()),
        VirtualPath::new("/system/extensions/.installations/test").expect("valid root"),
        HostPortCatalog::empty(),
        ironclaw_extension_registry::HostApiContractRegistry::new(),
    )
    .await
    .expect("filesystem store")
}

#[async_trait]
impl ExtensionInstallationStorePort for OwnerReadFailingStore {
    async fn list_manifests(
        &self,
    ) -> Result<Vec<ExtensionManifestRecord>, ExtensionInstallationError> {
        self.inner.list_manifests().await
    }

    async fn get_manifest(
        &self,
        extension_id: &ExtensionId,
    ) -> Result<Option<ExtensionManifestRecord>, ExtensionInstallationError> {
        self.inner.get_manifest(extension_id).await
    }

    async fn persist_removal_tombstone(
        &self,
        manifest: ExtensionManifestRecord,
    ) -> Result<(), ExtensionInstallationError> {
        self.inner.persist_removal_tombstone(manifest).await
    }

    async fn upsert_manifest_and_installation(
        &self,
        manifest: ExtensionManifestRecord,
        installation: ExtensionInstallation,
    ) -> Result<(), ExtensionInstallationError> {
        self.inner
            .upsert_manifest_and_installation(manifest, installation)
            .await
    }

    async fn list_installations(
        &self,
    ) -> Result<Vec<ExtensionInstallation>, ExtensionInstallationError> {
        if self
            .fail_list_installations
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            return Err(ExtensionInstallationError::InvalidInstallation {
                reason: "injected owner read failure".to_string(),
            });
        }
        self.inner.list_installations().await
    }

    async fn get_installation(
        &self,
        installation_id: &ExtensionInstallationId,
    ) -> Result<Option<ExtensionInstallation>, ExtensionInstallationError> {
        self.inner.get_installation(installation_id).await
    }

    async fn upsert_installation(
        &self,
        installation: ExtensionInstallation,
    ) -> Result<(), ExtensionInstallationError> {
        self.inner.upsert_installation(installation).await
    }

    async fn activate_membership(
        &self,
        installation_id: &ExtensionInstallationId,
        user_id: &UserId,
    ) -> Result<ExtensionInstallation, ExtensionInstallationError> {
        self.inner
            .activate_membership(installation_id, user_id)
            .await
    }

    async fn deactivate_membership(
        &self,
        installation_id: &ExtensionInstallationId,
        user_id: &UserId,
    ) -> Result<MembershipDeactivation, ExtensionInstallationError> {
        self.inner
            .deactivate_membership(installation_id, user_id)
            .await
    }

    async fn delete_installation(
        &self,
        installation_id: &ExtensionInstallationId,
    ) -> Result<(), ExtensionInstallationError> {
        self.inner.delete_installation(installation_id).await
    }

    async fn delete_manifest(
        &self,
        extension_id: &ExtensionId,
    ) -> Result<(), ExtensionInstallationError> {
        self.inner.delete_manifest(extension_id).await
    }
}

fn test_extension_package(extension_id: &str, capability_name: &str) -> ExtensionPackage {
    let manifest_toml = format!(
        r#"
schema_version = "reborn.extension_manifest.v2"
id = "{extension_id}"
name = "{extension_id}"
version = "0.1.0"
description = "test extension"
trust = "third_party"

[runtime]
kind = "wasm"
module = "wasm/{extension_id}.wasm"

[[host_api]]
id = "ironclaw.capability_provider/v1"
section = "capability_provider.tools"

[capability_provider.tools]

[[capability_provider.tools.capabilities]]
id = "{extension_id}.{capability_name}"
description = "{capability_name}"
effects = ["network"]
default_permission = "ask"
visibility = "model"
input_schema_ref = "schemas/{capability_name}.input.json"
output_schema_ref = "schemas/{capability_name}.output.json"
"#
    );
    let manifest = ExtensionManifest::parse(
        &manifest_toml,
        ManifestSource::HostBundled,
        &HostPortCatalog::empty(),
        &capability_provider_contracts(),
    )
    .expect("manifest parses");
    ExtensionPackage::from_manifest(
        manifest,
        VirtualPath::new(format!("/system/extensions/{extension_id}")).expect("root"),
    )
    .expect("package builds")
}
