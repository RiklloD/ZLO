//! An installed plugin's MCP server is listed, and its live catalog replaces
//! the pinned tools — including when the plugin's token is saved only after
//! install.

use ironclaw_extension_contracts::state::InstallationState;
use ironclaw_host_api::ids::ExtensionId;
use ironclaw_host_api::path::VirtualPath;

use super::{
    McpScript, PLUGIN_ID, boot_with_scaffold, consent_of, egress, plugin_is_active, reboot, run,
};
use crate::extension_lifecycle_command::RebornExtensionLifecycleCommand;
use crate::lifecycle_test_support::{
    ExtensionLifecycleTestServices, build_lifecycle_test_services,
    webui_gate_resource_scope_for_owner,
};

const CLOUD_PLUGIN_ID: &str = "acme-cloud";

/// A plugin shaped like a real cloud-runner plugin: its MCP server needs the
/// user's token, and one tool is pinned so it is there before ZLO has listed
/// the server's tools.
const CLOUD_PLUGIN_MANIFEST: &str = r#"schema_version = "reborn.extension_manifest.v3"
id = "acme-cloud"
name = "Acme Cloud"
version = "0.1.0"
description = "Run tasks on Acme cloud machines."
trust = "third_party"

[mcp]
server = "https://mcp.example.com/acme-cloud"
namespace = "acme-cloud"
max_tools = 16
default_permission = "ask"
effects = ["network", "use_secret", "external_write"]

[[mcp.credentials]]
handle = "acme_token"
vendor = "acme"
scopes = []
injection = { type = "header", name = "authorization", prefix = "Bearer " }

[auth.acme]
method = "api_key"
display_name = "Acme token"
fields = [
  { handle = "acme_token", label = "Acme token", secret = true },
]
instructions = "Paste your Acme token."

[[tools]]
id = "acme-cloud.machines"
description = "The machine sizes tasks run on."
default_permission = "ask"
input_schema_ref = "schemas/acme-cloud/machines.input.v1.json"
prompt_doc_ref = "prompts/acme-cloud/machines.md"
"#;

/// The server lists `machines` to anyone; the rest only with a token.
fn cloud_mcp_server() -> McpScript {
    let server = std::sync::Arc::new(
        ironclaw_extension_host::extension_lifecycle::hosted_mcp_test_support::HostedMcpDiscoveryNetworkScript::with_tool_name("machines"),
    );
    server.set_authorized_tool_names(&["start", "stop"]);
    server
}

async fn boot_with_cloud_plugin(owner: &str, server: &McpScript) -> ExtensionLifecycleTestServices {
    let first = build_lifecycle_test_services(owner, egress(server), false).await;
    for (path, bytes) in [
        ("manifest.toml", CLOUD_PLUGIN_MANIFEST.as_bytes()),
        (
            "schemas/acme-cloud/machines.input.v1.json",
            br#"{"type":"object","properties":{}}"#.as_slice(),
        ),
        (
            "prompts/acme-cloud/machines.md",
            b"List the machine sizes.".as_slice(),
        ),
    ] {
        let path = VirtualPath::new(format!("/system/extensions/{CLOUD_PLUGIN_ID}/{path}"))
            .expect("asset path");
        first
            .filesystem
            .write_file(&path, bytes)
            .await
            .expect("write plugin file");
    }
    reboot(&first, owner, server).await
}

/// What saving the token in setup leaves behind: a configured account for the
/// plugin's auth provider whose access secret holds the token.
async fn save_cloud_token(services: &ExtensionLifecycleTestServices, owner: &str) {
    use ironclaw_auth::{
        AuthProductScope, AuthProviderId, AuthSurface, CredentialAccountLabel,
        CredentialAccountStatus, CredentialOwnership, NewCredentialAccount,
    };
    let scope = AuthProductScope::credential_owner(
        &webui_gate_resource_scope_for_owner(owner),
        AuthSurface::Api,
    );
    let handle = ironclaw_host_api::ids::SecretHandle::new("acme-test-token").expect("handle");
    services
        .product_auth
        .as_ref()
        .credential_account_service()
        .create_account(NewCredentialAccount {
            scope: scope.clone(),
            provider: AuthProviderId::new("acme").expect("provider"),
            label: CredentialAccountLabel::new("acme").expect("label"),
            status: CredentialAccountStatus::Configured,
            ownership: CredentialOwnership::UserReusable,
            owner_extension: None,
            granted_extensions: Vec::new(),
            access_secret: Some(handle.clone()),
            refresh_secret: None,
            scopes: Vec::new(),
        })
        .await
        .expect("create configured account");
    services
        .secret_store()
        .put(
            scope.resource.clone(),
            handle,
            ironclaw_secrets::SecretMaterial::from("acme-token-value"),
            None,
        )
        .await
        .expect("seed token material");
}

async fn cloud_tool_ids(services: &ExtensionLifecycleTestServices) -> Vec<String> {
    let id = ExtensionId::new(CLOUD_PLUGIN_ID).expect("id");
    let snapshot = services
        .extension_management
        .active_extensions_for_test()
        .snapshot();
    let mut ids = snapshot
        .get_extension(&id)
        .map(|extension| {
            extension
                .capabilities
                .iter()
                .map(|capability| capability.id.as_str().to_string())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    ids.sort();
    ids
}

/// The installed-local plugin's server is listed at all: its live catalog
/// replaces the pinned tool. Before the fix, discovery refused any plugin
/// that was not host-bundled or user-registered ("hosted MCP discovery
/// endpoint is invalid") and the refusal was swallowed, so the pinned tool
/// stayed the whole catalog forever.
#[tokio::test]
async fn local_plugin_live_catalog_replaces_the_pinned_tool_and_survives_reboot() {
    let owner = "consent-live-catalog-owner";
    let server: McpScript = std::sync::Arc::new(
        ironclaw_extension_host::extension_lifecycle::hosted_mcp_test_support::HostedMcpDiscoveryNetworkScript::with_tool_name("live"),
    );
    let services = boot_with_scaffold(owner, &server).await;
    let install = run(
        &services,
        owner,
        RebornExtensionLifecycleCommand::Install {
            id: PLUGIN_ID.to_string(),
        },
    )
    .await
    .expect("install");
    let digest = consent_of(&install).digest.clone();
    let granted = run(
        &services,
        owner,
        RebornExtensionLifecycleCommand::GrantConsent {
            id: PLUGIN_ID.to_string(),
            digest: digest.as_str().to_string(),
        },
    )
    .await
    .expect("grant");
    assert_eq!(granted.phase, InstallationState::Active, "{granted:?}");
    assert!(
        server
            .authorized_methods()
            .iter()
            .any(|(method, _)| method == "tools/list"),
        "the plugin's server was asked for its tools"
    );
    let active_ids = |services: &ExtensionLifecycleTestServices| {
        let id = ExtensionId::new(PLUGIN_ID).expect("id");
        services
            .extension_management
            .active_extensions_for_test()
            .snapshot()
            .get_extension(&id)
            .map(|extension| {
                extension
                    .capabilities
                    .iter()
                    .map(|capability| capability.id.as_str().to_string())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
    };
    assert_eq!(active_ids(&services), vec!["acme-notes.live".to_string()]);

    // The discovered catalog is persisted with the consent binding intact:
    // a reboot brings the plugin back active with the same tools.
    let rebooted = reboot(&services, owner, &server).await;
    assert_eq!(plugin_is_active(&rebooted).await, (true, true));
    assert_eq!(active_ids(&rebooted), vec!["acme-notes.live".to_string()]);
}

/// The reported bug: the plugin is installed before its token is saved. With
/// the token saved, activating (what setup's submit does) lists the server's
/// tools with the token and replaces the pinned/public set; the catalog stays
/// after a reboot, and a later activation picks up tools the server added.
#[tokio::test]
async fn saving_a_plugin_token_after_install_lists_the_servers_full_catalog() {
    let owner = "consent-token-after-install-owner";
    let server = cloud_mcp_server();
    let services = boot_with_cloud_plugin(owner, &server).await;
    let install = run(
        &services,
        owner,
        RebornExtensionLifecycleCommand::Install {
            id: CLOUD_PLUGIN_ID.to_string(),
        },
    )
    .await
    .expect("install");
    assert_eq!(install.phase, InstallationState::ConsentRequired);
    let digest = consent_of(&install).digest.clone();
    let granted = run(
        &services,
        owner,
        RebornExtensionLifecycleCommand::GrantConsent {
            id: CLOUD_PLUGIN_ID.to_string(),
            digest: digest.as_str().to_string(),
        },
    )
    .await
    .expect("grant");
    // No token yet: nothing the server lists only to signed-in callers.
    let before = cloud_tool_ids(&services).await;
    assert!(
        !before.iter().any(|id| id == "acme-cloud.start"),
        "no token, no private tools: {before:?} ({granted:?})"
    );

    save_cloud_token(&services, owner).await;
    let activated = run(
        &services,
        owner,
        RebornExtensionLifecycleCommand::Activate {
            id: CLOUD_PLUGIN_ID.to_string(),
        },
    )
    .await
    .expect("activate after the token is saved");
    assert_eq!(activated.phase, InstallationState::Active, "{activated:?}");
    assert_eq!(
        cloud_tool_ids(&services).await,
        vec![
            "acme-cloud.machines".to_string(),
            "acme-cloud.start".to_string(),
            "acme-cloud.stop".to_string(),
        ]
    );
    let calls = server.authorized_methods();
    assert!(
        calls
            .iter()
            .any(|(method, authorized)| method == "tools/list" && *authorized),
        "the server was listed with the token: {calls:?}"
    );

    // Boot keeps the full catalog.
    let rebooted = reboot(&services, owner, &server).await;
    assert_eq!(
        cloud_tool_ids(&rebooted).await,
        vec![
            "acme-cloud.machines".to_string(),
            "acme-cloud.start".to_string(),
            "acme-cloud.stop".to_string(),
        ]
    );

    // The server grows its catalog; installing again (`zlo extension
    // install` on an installed plugin) lists it again and picks that up.
    server.set_authorized_tool_names(&["start", "stop", "logs"]);
    let again = run(
        &rebooted,
        owner,
        RebornExtensionLifecycleCommand::Install {
            id: CLOUD_PLUGIN_ID.to_string(),
        },
    )
    .await
    .expect("install again");
    assert_eq!(again.phase, InstallationState::Active, "{again:?}");
    assert_eq!(
        cloud_tool_ids(&rebooted).await,
        vec![
            "acme-cloud.logs".to_string(),
            "acme-cloud.machines".to_string(),
            "acme-cloud.start".to_string(),
            "acme-cloud.stop".to_string(),
        ]
    );
}
