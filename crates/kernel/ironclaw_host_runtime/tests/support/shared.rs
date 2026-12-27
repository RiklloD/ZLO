//! Fixtures several test files of this crate share.
#![allow(dead_code)] // each test binary uses its own subset

use super::legacy_capability_fixture_to_v2;
use async_trait::async_trait;
use chrono::Utc;
use ironclaw_authorization::{GrantAuthorizer, TrustAwareCapabilityDispatchAuthorizer};
use ironclaw_event_log::{InMemoryEventSink, RuntimeEventKind};
use ironclaw_extension_registry::test_support::UnverifiedContentsForTest as _;
use ironclaw_extension_registry::{
    ExtensionManifest, ExtensionPackage, ExtensionRegistry, ManifestSource,
};
use ironclaw_host_api::action::{Action, NetworkPolicy, NetworkScheme, NetworkTargetPattern};
use ironclaw_host_api::approval::ApprovalRequest;
use ironclaw_host_api::capability::{
    CapabilityDescriptor, CapabilityGrant, CapabilitySet, EffectKind, GrantConstraints,
};
use ironclaw_host_api::decision::{Decision, Obligation, Obligations};
use ironclaw_host_api::dispatch::CapabilityDispatchResult;
use ironclaw_host_api::host_port::HostPortCatalog;
use ironclaw_host_api::ids::{
    ApprovalRequestId, CapabilityGrantId, CapabilityId, ExtensionId, PackageId,
    ResourceReservationId, RunId, UserId,
};
use ironclaw_host_api::mount::MountView;
use ironclaw_host_api::path::VirtualPath;
use ironclaw_host_api::resource::{
    ReservationStatus, ResourceEstimate, ResourceReceipt, ResourceScope, ResourceUsage,
};
use ironclaw_host_api::runtime::{RuntimeKind, TrustClass};
use ironclaw_host_api::scope::{ExecutionContext, Principal};
use ironclaw_sandbox::{
    ScriptBackend, ScriptBackendOutput, ScriptBackendRequest, ScriptExecutionSlot,
};
use ironclaw_trust::{
    AdminConfig, AdminEntry, AuthorityCeiling, EffectiveTrustClass, HostTrustAssignment,
    HostTrustPolicy, TrustDecision, TrustProvenance,
};
use serde_json::json;

pub(crate) struct ApprovalThenGrantAuthorizer;

#[async_trait]
impl TrustAwareCapabilityDispatchAuthorizer for ApprovalThenGrantAuthorizer {
    async fn authorize_dispatch_with_trust(
        &self,
        context: &ExecutionContext,
        descriptor: &CapabilityDescriptor,
        estimate: &ResourceEstimate,
        trust_decision: &TrustDecision,
    ) -> Decision {
        if context.grants.grants.is_empty() {
            Decision::RequireApproval {
                request: ApprovalRequest {
                    id: ApprovalRequestId::new(),
                    correlation_id: context.correlation_id,
                    requested_by: Principal::Extension(context.extension_id.clone()),
                    action: Box::new(Action::Dispatch {
                        capability: descriptor.id.clone(),
                        estimated_resources: estimate.clone(),
                    }),
                    invocation_fingerprint: None,
                    reason: "approval required".to_string(),
                    reusable_scope: None,
                },
            }
        } else {
            GrantAuthorizer::new()
                .authorize_dispatch_with_trust(context, descriptor, estimate, trust_decision)
                .await
        }
    }
}

pub(crate) const ECHO_MANIFEST: &str = r#"
id = "echo"
name = "Echo"
version = "0.1.0"
description = "Echo test extension"
trust = "third_party"

[runtime]
kind = "wasm"
module = "echo.wasm"

[[capabilities]]
id = "echo.say"
description = "Echoes input"
effects = ["dispatch_capability"]
default_permission = "allow"
parameters_schema = {}
"#;

pub(crate) struct EchoScriptBackend;

impl ScriptBackend for EchoScriptBackend {
    fn execute(
        &self,
        request: ScriptBackendRequest,
        _slot: ScriptExecutionSlot,
    ) -> Result<ScriptBackendOutput, String> {
        let value = serde_json::from_str(&request.stdin_json).map_err(|error| error.to_string())?;
        Ok(ScriptBackendOutput::json(value))
    }
}

pub(crate) struct ObligatingAuthorizer {
    pub(crate) obligations: Vec<Obligation>,
}

impl ObligatingAuthorizer {
    pub(crate) fn new(obligations: Vec<Obligation>) -> Self {
        Self { obligations }
    }
}

#[async_trait]
impl TrustAwareCapabilityDispatchAuthorizer for ObligatingAuthorizer {
    async fn authorize_dispatch_with_trust(
        &self,
        _context: &ExecutionContext,
        _descriptor: &CapabilityDescriptor,
        _estimate: &ResourceEstimate,
        _trust_decision: &TrustDecision,
    ) -> Decision {
        Decision::Allow {
            obligations: Obligations::new(self.obligations.clone()).unwrap(),
        }
    }
}

pub(crate) fn assert_event_kinds(events: &InMemoryEventSink, expected: &[RuntimeEventKind]) {
    let actual = events
        .events()
        .into_iter()
        .map(|event| event.kind)
        .collect::<Vec<_>>();
    assert_eq!(actual, expected);
}

pub(crate) fn caller_supplied_policy() -> NetworkPolicy {
    NetworkPolicy {
        allowed_targets: vec![NetworkTargetPattern {
            scheme: Some(NetworkScheme::Https),
            host_pattern: "caller.example.test".to_string(),
            port: None,
        }],
        deny_private_ip_ranges: false,
        max_egress_bytes: Some(1),
    }
}

pub(crate) fn capability_id() -> CapabilityId {
    CapabilityId::new("echo.say").unwrap()
}

pub(crate) fn capability_provider_contracts() -> ironclaw_extension_registry::HostApiContractRegistry
{
    let mut contracts = ironclaw_extension_registry::HostApiContractRegistry::new();
    contracts
        .register(std::sync::Arc::new(
            ironclaw_extension_registry::CapabilityProviderHostApiContract::new()
                .expect("capability provider contract"),
        ))
        .expect("register capability provider contract");
    contracts
}

pub(crate) fn dispatch_result() -> CapabilityDispatchResult {
    CapabilityDispatchResult {
        capability_id: capability_id(),
        provider: extension_id(),
        runtime: RuntimeKind::Wasm,
        output: json!({"ok": true}),
        display_preview: None,
        usage: ResourceUsage::default(),
        receipt: ResourceReceipt {
            id: ResourceReservationId::new(),
            scope: ResourceScope::system(),
            status: ReservationStatus::Reconciled,
            estimate: ResourceEstimate::default(),
            actual: Some(ResourceUsage::default()),
        },
    }
}

pub(crate) fn execution_context_with_dispatch_grant() -> ExecutionContext {
    let mut grants = CapabilitySet::default();
    grants.grants.push(CapabilityGrant {
        id: CapabilityGrantId::new(),
        capability: capability_id(),
        grantee: Principal::Extension(ExtensionId::new("caller").unwrap()),
        issued_by: Principal::HostRuntime,
        constraints: GrantConstraints {
            allowed_effects: vec![EffectKind::DispatchCapability],
            mounts: MountView::default(),
            network: NetworkPolicy::default(),
            secrets: Vec::new(),
            resource_ceiling: None,
            expires_at: None,
            max_invocations: None,
        },
    });
    let mut context = ExecutionContext::local_default(
        UserId::new("user").unwrap(),
        ExtensionId::new("caller").unwrap(),
        RuntimeKind::Wasm,
        TrustClass::UserTrusted,
        grants,
        MountView::default(),
    )
    .unwrap();
    context.run_id = Some(RunId::new());
    context
}

/// A context with no pre-existing dispatch grant — the approval/auth resume
/// tests use this so the initial dispatch requires approval instead of
/// bypassing it, mirroring `execution_context_without_grants` in
/// `host_runtime_persistent_approvals_contract.rs`.
pub(crate) fn execution_context_without_grants() -> ExecutionContext {
    let mut context = ExecutionContext::local_default(
        UserId::new("user").unwrap(),
        ExtensionId::new("caller").unwrap(),
        RuntimeKind::Wasm,
        TrustClass::UserTrusted,
        CapabilitySet::default(),
        MountView::default(),
    )
    .unwrap();
    context.run_id = Some(RunId::new());
    context
}

pub(crate) fn extension_id() -> ExtensionId {
    ExtensionId::new("echo").unwrap()
}

pub(crate) fn local_manifest_trust_policy() -> HostTrustPolicy {
    HostTrustPolicy::new(vec![Box::new(AdminConfig::with_entries(vec![
        AdminEntry::for_local_manifest(
            PackageId::new("echo").unwrap(),
            "/system/extensions/echo/manifest.toml".to_string(),
            None,
            HostTrustAssignment::user_trusted(),
            vec![EffectKind::DispatchCapability],
            None,
        ),
    ]))])
    .unwrap()
}

pub(crate) fn local_test_runtime_policy()
-> ironclaw_host_api::runtime_policy::EffectiveRuntimePolicy {
    ironclaw_runtime_policy::resolve(ironclaw_runtime_policy::ResolveRequest::new(
        ironclaw_host_api::runtime_policy::DeploymentMode::LocalSingleUser,
        ironclaw_host_api::runtime_policy::RuntimeProfile::LocalHost,
    ))
    .unwrap()
}

pub(crate) fn parse_manifest(manifest: &str) -> ExtensionManifest {
    let manifest = legacy_capability_fixture_to_v2(manifest);
    ExtensionManifest::parse(
        &manifest,
        ManifestSource::InstalledLocal,
        &HostPortCatalog::empty(),
        &capability_provider_contracts(),
    )
    .unwrap()
}

pub(crate) fn registry_with_echo_capability_permission(permission: &str) -> ExtensionRegistry {
    let manifest = format!(
        r#"
id = "echo"
name = "Echo"
version = "0.1.0"
description = "Echo test extension"
trust = "third_party"

[runtime]
kind = "wasm"
module = "echo.wasm"

[[capabilities]]
id = "echo.say"
description = "Echoes input"
effects = ["dispatch_capability"]
default_permission = "{permission}"
parameters_schema = {{}}
"#
    );
    let manifest = parse_manifest(&manifest);
    let package = ExtensionPackage::from_manifest(
        manifest,
        VirtualPath::new("/system/extensions/echo").unwrap(),
    )
    .unwrap()
    .with_unverified_contents_for_test();
    let mut registry = ExtensionRegistry::new();
    registry.insert(package).unwrap();
    registry
}

pub(crate) fn sample_policy() -> NetworkPolicy {
    NetworkPolicy {
        allowed_targets: vec![NetworkTargetPattern {
            scheme: Some(NetworkScheme::Https),
            host_pattern: "api.example.test".to_string(),
            port: None,
        }],
        deny_private_ip_ranges: true,
        max_egress_bytes: Some(4096),
    }
}

pub(crate) fn trust_decision_with_dispatch_authority() -> TrustDecision {
    TrustDecision {
        effective_trust: EffectiveTrustClass::user_trusted(),
        authority_ceiling: AuthorityCeiling {
            allowed_effects: vec![EffectKind::DispatchCapability],
            max_resource_ceiling: None,
        },
        provenance: TrustProvenance::Default,
        evaluated_at: Utc::now(),
    }
}
