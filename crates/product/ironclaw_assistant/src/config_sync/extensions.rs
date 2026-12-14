//! `mcp_servers` and `extensions` domain handlers: which hosted MCP servers
//! the person registered, and which catalog extensions are installed.
//!
//! Both go through the extension lifecycle authority ([`ExtensionSyncPort`],
//! wired by composition over the host's lifecycle manager) and stop at its
//! two first steps: sync registers a server and installs an extension. It
//! never calls activation, never binds a credential and never connects a
//! channel. No token, OAuth grant or bearer secret is read or carried, so
//! an extension that needs a sign-in arrives signed out and the status says
//! to sign in to it on that computer (Settings → Extensions). The host
//! records an install as wanted-on, so an extension that needs no sign-in
//! is usable there at once: tools only, which run when an agent calls them
//! and never by themselves.
//!
//! - `mcp_servers`: one item per registered server, keyed by its id, with
//!   its name, address and how it signs in. A server registered on one
//!   computer is registered (not installed) on the other. A registration
//!   cannot be edited or removed through the lifecycle: one that differs
//!   is named in the status, and removing a server on one computer does
//!   not remove it on the other.
//! - `extensions`: one item per installed extension with no channel
//!   surface (a channel answers from the computer it is connected on, so
//!   each computer connects its own and nothing answers twice), from the
//!   catalog or a registered server; an imported package (its bundle and
//!   consent are that computer's) is never listed. Installed on the other
//!   computer (a registered server's extension once `mcp_servers`, applied
//!   first, has registered it there). Removing an extension does not
//!   travel.

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use ironclaw_extension_contracts::hosted_mcp::{HostedMcpAuthSelection, RegisterHostedMcpRequest};
use ironclaw_extension_contracts::surface::CapabilitySurfaceKind;
use ironclaw_host_api::ids::{InvocationId, UserId};
use ironclaw_host_api::resource::ResourceScope;
use ironclaw_product_contracts::config_sync::{
    ConfigSyncDomain, ConfigSyncDomainDigest, ConfigSyncDomainPayload, DefinitionsDomainPayload,
};
use ironclaw_product_contracts::error::ProductOperationFailure;
use ironclaw_product_contracts::package_lifecycle::{
    LifecycleExtensionSource, LifecycleExtensionSummary, LifecyclePackageKind, LifecyclePackageRef,
    LifecycleProductPayload, LifecycleProductResponse,
};
use serde_json::{Value, json};

use super::stamps;
use super::{ConfigSyncContext, ConfigSyncDomainHandler, ConfigSyncError, DomainApplyResult};

/// What configuration sync may do with extensions on this computer: read
/// what is registered and installed, register a server, install an
/// extension. Nothing here calls activation, binds or signs in.
#[async_trait]
pub trait ExtensionSyncPort: Send + Sync {
    /// The caller's installed extensions (the lifecycle's `extension_list`).
    async fn installed(
        &self,
        caller: &UserId,
    ) -> Result<LifecycleProductResponse, ProductOperationFailure>;
    /// Every registered hosted MCP server, as its registration.
    async fn hosted_mcp_servers(
        &self,
    ) -> Result<Vec<RegisterHostedMcpRequest>, ProductOperationFailure>;
    /// Register a hosted MCP server (no install, no activation).
    async fn register_hosted_mcp(
        &self,
        request: RegisterHostedMcpRequest,
        scope: ResourceScope,
    ) -> Result<LifecycleProductResponse, ProductOperationFailure>;
    /// Install an extension for `caller` (the host's install step alone).
    async fn install(
        &self,
        package_ref: LifecyclePackageRef,
        caller: &UserId,
    ) -> Result<LifecycleProductResponse, ProductOperationFailure>;
}

fn store_error(domain: ConfigSyncDomain, error: impl std::fmt::Display) -> ConfigSyncError {
    ConfigSyncError::Store {
        domain,
        reason: error.to_string(),
    }
}

fn payload_of(
    domain: ConfigSyncDomain,
    payload: &ConfigSyncDomainPayload,
) -> Result<&DefinitionsDomainPayload, ConfigSyncError> {
    match (domain, payload) {
        (ConfigSyncDomain::McpServers, ConfigSyncDomainPayload::McpServers(p))
        | (ConfigSyncDomain::Extensions, ConfigSyncDomainPayload::Extensions(p)) => Ok(p),
        _ => Err(ConfigSyncError::validation(
            domain.as_str(),
            format!("expected {domain} payload"),
        )),
    }
}

fn digest(
    domain: ConfigSyncDomain,
    items: &BTreeMap<String, Value>,
) -> Result<ConfigSyncDomainDigest, ConfigSyncError> {
    Ok(ConfigSyncDomainDigest {
        hash: super::items::domain_hash(&stamps::hashes(domain, items)?),
        updated_at: None,
        item_count: items.len() as u64,
    })
}

fn export(
    domain: ConfigSyncDomain,
    items: BTreeMap<String, Value>,
) -> Result<ConfigSyncDomainPayload, ConfigSyncError> {
    let payload = DefinitionsDomainPayload {
        hash: digest(domain, &items)?.hash,
        items,
        stamps: BTreeMap::new(),
    };
    Ok(match domain {
        ConfigSyncDomain::McpServers => ConfigSyncDomainPayload::McpServers(payload),
        _ => ConfigSyncDomainPayload::Extensions(payload),
    })
}

fn outcome(applied: u64, held: u64, warnings: Vec<String>) -> DomainApplyResult {
    let mut result = if applied == 0 {
        DomainApplyResult::unchanged(held)
    } else {
        DomainApplyResult::applied(applied, 0)
    };
    result.outcome.warnings = warnings;
    result
}

/// The registered hosted MCP servers.
pub struct McpServersDomainHandler {
    port: Arc<dyn ExtensionSyncPort>,
}

impl McpServersDomainHandler {
    pub fn new(port: Arc<dyn ExtensionSyncPort>) -> Self {
        Self { port }
    }

    async fn read(&self) -> Result<BTreeMap<String, Value>, ConfigSyncError> {
        const D: ConfigSyncDomain = ConfigSyncDomain::McpServers;
        let servers = self
            .port
            .hosted_mcp_servers()
            .await
            .map_err(|e| store_error(D, e))?;
        servers
            .into_iter()
            .map(|server| {
                let value = serde_json::to_value(&server)
                    .map_err(|source| ConfigSyncError::Serialization { domain: D, source })?;
                Ok((server.desired_id.as_str().to_string(), value))
            })
            .collect()
    }

    fn request(key: &str, value: &Value) -> Result<RegisterHostedMcpRequest, ConfigSyncError> {
        let request: RegisterHostedMcpRequest =
            serde_json::from_value(value.clone()).map_err(|e| {
                ConfigSyncError::validation("mcp_servers.items", format!("`{key}`: {e}"))
            })?;
        if request.desired_id.as_str() != key
            || matches!(
                request.auth_selection,
                None | Some(HostedMcpAuthSelection::Auto)
            )
        {
            return Err(ConfigSyncError::validation(
                "mcp_servers.items",
                format!("`{key}` must carry its own id and a settled sign-in kind"),
            ));
        }
        Ok(request)
    }
}

#[async_trait]
impl ConfigSyncDomainHandler for McpServersDomainHandler {
    fn domain(&self) -> ConfigSyncDomain {
        ConfigSyncDomain::McpServers
    }

    async fn manifest(
        &self,
        _ctx: &ConfigSyncContext,
    ) -> Result<ConfigSyncDomainDigest, ConfigSyncError> {
        digest(self.domain(), &self.read().await?)
    }

    async fn export(
        &self,
        _ctx: &ConfigSyncContext,
    ) -> Result<ConfigSyncDomainPayload, ConfigSyncError> {
        export(self.domain(), self.read().await?)
    }

    fn validate(&self, payload: &ConfigSyncDomainPayload) -> Result<(), ConfigSyncError> {
        let p = payload_of(self.domain(), payload)?;
        for (key, value) in &p.items {
            Self::request(key, value)?;
        }
        Ok(())
    }

    async fn apply(
        &self,
        ctx: &ConfigSyncContext,
        payload: &ConfigSyncDomainPayload,
    ) -> Result<DomainApplyResult, ConfigSyncError> {
        let p = payload_of(self.domain(), payload)?;
        let local = self.read().await?;
        let caller = &ctx.caller;
        let scope = ResourceScope {
            tenant_id: caller.tenant_id.clone(),
            user_id: caller.user_id.clone(),
            agent_id: caller.agent_id.clone(),
            project_id: caller.project_id.clone(),
            mission_id: None,
            thread_id: None,
            invocation_id: InvocationId::new(),
        };
        let mut applied = 0;
        let mut warnings = Vec::new();
        for (key, value) in &p.items {
            let request = Self::request(key, value)?;
            let name = request.desired_name.clone();
            match local.get(key) {
                Some(ours) if ours == value => {}
                Some(_) => warnings.push(format!(
                    "MCP server “{name}” is set up differently on {}; remove it there to take the other computer's",
                    ctx.here
                )),
                None => match self.port.register_hosted_mcp(request, scope.clone()).await {
                    Ok(_) => {
                        applied += 1;
                        warnings.push(format!(
                            "MCP server “{name}” was added to {}: install it in Settings → Extensions there to use it",
                            ctx.here
                        ));
                    }
                    Err(error) => {
                        tracing::debug!(key, %error, "config sync: MCP server not registered");
                        warnings.push(format!(
                            "MCP server “{name}” could not be added on {}: {error}",
                            ctx.here
                        ));
                    }
                },
            }
        }
        Ok(outcome(applied, p.items.len() as u64, warnings))
    }
}

/// The installed catalog extensions (never a channel).
pub struct ExtensionsDomainHandler {
    port: Arc<dyn ExtensionSyncPort>,
}

/// Whether an installed extension travels: tools only, and only what the
/// other computer can install by id (the catalog, a registered server).
fn carried(summary: &LifecycleExtensionSummary) -> bool {
    let id = summary.package_ref.id.as_str();
    let installable = match summary.source {
        LifecycleExtensionSource::Registry | LifecycleExtensionSource::HostBundled => true,
        LifecycleExtensionSource::Installed => id.starts_with("mcp-"),
    };
    installable
        && summary.package_ref.kind == LifecyclePackageKind::Extension
        && !summary
            .surface_kinds
            .contains(&CapabilitySurfaceKind::Channel)
}

impl ExtensionsDomainHandler {
    pub fn new(port: Arc<dyn ExtensionSyncPort>) -> Self {
        Self { port }
    }

    async fn read(
        &self,
        ctx: &ConfigSyncContext,
    ) -> Result<BTreeMap<String, Value>, ConfigSyncError> {
        let response = self
            .port
            .installed(&ctx.caller.user_id)
            .await
            .map_err(|e| store_error(self.domain(), e))?;
        let Some(LifecycleProductPayload::ExtensionList { extensions, .. }) = response.payload
        else {
            return Ok(BTreeMap::new());
        };
        Ok(extensions
            .iter()
            .filter(|installed| carried(&installed.summary))
            .map(|installed| {
                let summary = &installed.summary;
                (
                    summary.package_ref.id.as_str().to_string(),
                    json!({
                        "name": summary.name,
                        "sign_in": !summary.credential_requirements.is_empty(),
                    }),
                )
            })
            .collect())
    }
}

#[async_trait]
impl ConfigSyncDomainHandler for ExtensionsDomainHandler {
    fn domain(&self) -> ConfigSyncDomain {
        ConfigSyncDomain::Extensions
    }

    async fn manifest(
        &self,
        ctx: &ConfigSyncContext,
    ) -> Result<ConfigSyncDomainDigest, ConfigSyncError> {
        digest(self.domain(), &self.read(ctx).await?)
    }

    async fn export(
        &self,
        ctx: &ConfigSyncContext,
    ) -> Result<ConfigSyncDomainPayload, ConfigSyncError> {
        export(self.domain(), self.read(ctx).await?)
    }

    fn validate(&self, payload: &ConfigSyncDomainPayload) -> Result<(), ConfigSyncError> {
        let p = payload_of(self.domain(), payload)?;
        for key in p.items.keys() {
            LifecyclePackageRef::new(LifecyclePackageKind::Extension, key.clone()).map_err(
                |e| ConfigSyncError::validation("extensions.items", format!("`{key}`: {e}")),
            )?;
        }
        Ok(())
    }

    async fn apply(
        &self,
        ctx: &ConfigSyncContext,
        payload: &ConfigSyncDomainPayload,
    ) -> Result<DomainApplyResult, ConfigSyncError> {
        let p = payload_of(self.domain(), payload)?;
        let local = self.read(ctx).await?;
        let mut applied = 0;
        let mut warnings = Vec::new();
        for (key, value) in &p.items {
            if local.contains_key(key) {
                continue;
            }
            let name = value.get("name").and_then(Value::as_str).unwrap_or(key);
            let package_ref = LifecyclePackageRef::new(LifecyclePackageKind::Extension, key)
                .map_err(|e| ConfigSyncError::validation("extensions.items", e.to_string()))?;
            match self.port.install(package_ref, &ctx.caller.user_id).await {
                Ok(_) => {
                    applied += 1;
                    let sign_in = value
                        .get("sign_in")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    warnings.push(if sign_in {
                        format!(
                            "{name} was installed on {}: sign in to it there (Settings → Extensions)",
                            ctx.here
                        )
                    } else {
                        format!("{name} was installed on {}", ctx.here)
                    });
                }
                Err(error) => {
                    tracing::debug!(key, %error, "config sync: extension not installed");
                    warnings.push(format!(
                        "{name} could not be installed on {}: {error}",
                        ctx.here
                    ));
                }
            }
        }
        Ok(outcome(applied, p.items.len() as u64, warnings))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use ironclaw_extension_contracts::hosted_mcp::HostedMcpEndpoint;
    use ironclaw_extension_contracts::lifecycle_id::LifecyclePackageId;
    use ironclaw_extension_contracts::state::InstallationState;
    use ironclaw_host_api::ids::TenantId;
    use ironclaw_product_contracts::package_lifecycle::{
        LifecycleExtensionRuntimeKind, LifecycleInstalledExtensionSummary,
    };
    use ironclaw_product_contracts::surface::ProductSurfaceCaller;

    use super::*;

    /// A lifecycle that records every call sync makes, with every argument.
    #[derive(Default)]
    struct Recorded {
        installed: Vec<LifecycleInstalledExtensionSummary>,
        servers: Vec<RegisterHostedMcpRequest>,
        calls: Mutex<Vec<String>>,
    }

    fn response(payload: Option<LifecycleProductPayload>) -> LifecycleProductResponse {
        LifecycleProductResponse {
            package_ref: None,
            phase: InstallationState::Installed,
            blockers: Vec::new(),
            message: None,
            payload,
            consent: None,
        }
    }

    #[async_trait]
    impl ExtensionSyncPort for Recorded {
        async fn installed(
            &self,
            caller: &UserId,
        ) -> Result<LifecycleProductResponse, ProductOperationFailure> {
            assert_eq!(caller.as_str(), "alice");
            Ok(response(Some(LifecycleProductPayload::ExtensionList {
                extensions: self.installed.clone(),
                count: self.installed.len(),
            })))
        }
        async fn hosted_mcp_servers(
            &self,
        ) -> Result<Vec<RegisterHostedMcpRequest>, ProductOperationFailure> {
            Ok(self.servers.clone())
        }
        async fn register_hosted_mcp(
            &self,
            request: RegisterHostedMcpRequest,
            scope: ResourceScope,
        ) -> Result<LifecycleProductResponse, ProductOperationFailure> {
            self.calls.lock().expect("calls").push(format!(
                "register {} {} {} as {}",
                request.desired_id.as_str(),
                request.endpoint.as_str(),
                serde_json::to_string(&request.auth_selection).expect("auth"),
                scope.user_id.as_str()
            ));
            Ok(response(None))
        }
        async fn install(
            &self,
            package_ref: LifecyclePackageRef,
            caller: &UserId,
        ) -> Result<LifecycleProductResponse, ProductOperationFailure> {
            self.calls.lock().expect("calls").push(format!(
                "install {} as {}",
                package_ref.id.as_str(),
                caller.as_str()
            ));
            Ok(response(None))
        }
    }

    fn summary(
        id: &str,
        source: LifecycleExtensionSource,
        surfaces: &[CapabilitySurfaceKind],
    ) -> LifecycleInstalledExtensionSummary {
        LifecycleInstalledExtensionSummary {
            summary: LifecycleExtensionSummary {
                package_ref: LifecyclePackageRef::new(LifecyclePackageKind::Extension, id)
                    .expect("ref"),
                name: id.to_uppercase(),
                version: "1".into(),
                description: String::new(),
                source,
                runtime_kind: LifecycleExtensionRuntimeKind::WasmTool,
                surface_kinds: surfaces.to_vec(),
                channel_directions: None,
                channel_connection: None,
                channel_presentation: None,
                visible_capability_ids: Vec::new(),
                visible_read_only_capability_ids: Vec::new(),
                credential_requirements: Vec::new(),
                onboarding: None,
            },
            phase: InstallationState::Active,
            install_scope: None,
        }
    }

    fn server(id: &str, endpoint: &str) -> RegisterHostedMcpRequest {
        RegisterHostedMcpRequest {
            desired_id: LifecyclePackageId::new(id).expect("id"),
            desired_name: format!("{id} server"),
            endpoint: HostedMcpEndpoint::new(endpoint).expect("endpoint"),
            auth_selection: Some(HostedMcpAuthSelection::Bearer),
        }
    }

    fn ctx() -> ConfigSyncContext {
        ConfigSyncContext {
            caller: ProductSurfaceCaller::new(
                TenantId::new("tenant-a").expect("tenant"),
                UserId::new("alice").expect("user"),
                None,
                None,
            ),
            data_folder: "/data".into(),
            home_dir: "/home/alice".into(),
            page: super::super::items::PageRequest::default(),
            merge_back: false,
            peer_environment_id: Some("peer".into()),
            here: "studio".into(),
            notes: Arc::new(super::super::notes::SettingsNotes::new(Arc::new(
                ironclaw_filesystem::InMemoryBackend::new(),
            ))),
        }
    }

    #[tokio::test]
    async fn only_installed_tools_from_the_catalog_or_a_registered_server_travel_and_arrive_by_install_alone()
     {
        use CapabilitySurfaceKind::{Auth, Channel, Tool};
        use LifecycleExtensionSource::{HostBundled, Installed, Registry};
        let mac = Arc::new(Recorded {
            installed: vec![
                summary("github", Registry, &[Tool, Auth]),
                summary("slack", Registry, &[Tool, Channel]),
                summary("my-import", Installed, &[Tool]),
                summary("mcp-docs", Installed, &[Tool]),
                summary("web-access", HostBundled, &[Tool]),
            ],
            ..Recorded::default()
        });
        let other = Arc::new(Recorded {
            installed: vec![summary("web-access", HostBundled, &[Tool])],
            ..Recorded::default()
        });
        let from = ExtensionsDomainHandler::new(mac.clone());
        let to = ExtensionsDomainHandler::new(other.clone());
        let payload = from.export(&ctx()).await.expect("export");
        let ConfigSyncDomainPayload::Extensions(p) = &payload else {
            panic!("extensions payload");
        };
        // A channel answers where it is connected; an import is its
        // computer's own: neither is listed.
        assert_eq!(
            p.items.keys().map(String::as_str).collect::<Vec<_>>(),
            ["github", "mcp-docs", "web-access"]
        );
        to.validate(&payload).expect("valid");
        let result = to.apply(&ctx(), &payload).await.expect("apply");
        assert_eq!(result.outcome.applied_count, 2);
        // The install step alone, for what is missing, as the caller.
        assert_eq!(
            *other.calls.lock().expect("calls"),
            ["install github as alice", "install mcp-docs as alice"]
        );
        assert!(mac.calls.lock().expect("calls").is_empty());
    }

    #[tokio::test]
    async fn a_server_is_registered_once_with_its_sign_in_kind_and_a_differing_one_is_named() {
        let mac = Arc::new(Recorded {
            servers: vec![
                server("docs", "https://docs.example.com/mcp"),
                server("crm", "https://crm.example.com/mcp"),
            ],
            ..Recorded::default()
        });
        let other = Arc::new(Recorded {
            servers: vec![server("crm", "https://crm.other.example.com/mcp")],
            ..Recorded::default()
        });
        let payload = McpServersDomainHandler::new(mac)
            .export(&ctx())
            .await
            .expect("export");
        let handler = McpServersDomainHandler::new(other.clone());
        handler.validate(&payload).expect("valid");
        let result = handler.apply(&ctx(), &payload).await.expect("apply");
        assert_eq!(
            *other.calls.lock().expect("calls"),
            ["register docs https://docs.example.com/mcp {\"kind\":\"bearer\"} as alice"]
        );
        assert!(
            result
                .outcome
                .warnings
                .iter()
                .any(|w| w.contains("crm server") && w.contains("studio")),
            "{:?}",
            result.outcome.warnings
        );
        // A registration that would probe on arrival (no settled sign-in
        // kind) is refused before anything is written.
        let mut odd = server("x", "https://x.example.com/mcp");
        odd.auth_selection = Some(HostedMcpAuthSelection::Auto);
        let bad = ConfigSyncDomainPayload::McpServers(DefinitionsDomainPayload {
            hash: String::new(),
            items: BTreeMap::from([("x".to_string(), serde_json::to_value(odd).expect("json"))]),
            stamps: BTreeMap::new(),
        });
        assert!(handler.validate(&bad).is_err());
    }
}
