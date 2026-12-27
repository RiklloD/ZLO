//! Fixtures several test files of this crate share.
#![allow(dead_code)] // each test binary uses its own subset

use chrono::Utc;
use ironclaw_host_api::action::NetworkPolicy;
use ironclaw_host_api::capability::{
    CapabilityDescriptor, CapabilityGrant, CapabilitySet, EffectKind, GrantConstraints,
    PermissionMode,
};
use ironclaw_host_api::ids::{
    CapabilityGrantId, CapabilityId, CorrelationId, ExtensionId, InvocationId, ProjectId, TenantId,
    UserId,
};
use ironclaw_host_api::mount::MountView;
use ironclaw_host_api::resource::{ResourceCeiling, ResourceScope};
use ironclaw_host_api::runtime::{RuntimeKind, TrustClass};
use ironclaw_host_api::scope::{ExecutionContext, Principal};
use ironclaw_trust::{AuthorityCeiling, EffectiveTrustClass, TrustDecision, TrustProvenance};
use serde_json::json;

pub(crate) fn execution_context(grants: CapabilitySet) -> ExecutionContext {
    let invocation_id = InvocationId::new();
    let resource_scope = ResourceScope {
        tenant_id: TenantId::new("tenant1").unwrap(),
        user_id: UserId::new("user1").unwrap(),
        agent_id: None,
        project_id: Some(ProjectId::new("project1").unwrap()),
        mission_id: None,
        thread_id: None,
        invocation_id,
    };
    ExecutionContext {
        run_id: None,
        origin: None,
        invocation_id,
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
        extension_id: ExtensionId::new("caller").unwrap(),
        runtime: RuntimeKind::Wasm,
        trust: TrustClass::Sandbox,
        grants,
        mounts: MountView::default(),
        resource_scope,
    }
}

pub(crate) fn grant_for(
    capability: CapabilityId,
    grantee: Principal,
    allowed_effects: Vec<EffectKind>,
) -> CapabilityGrant {
    CapabilityGrant {
        id: CapabilityGrantId::new(),
        capability,
        grantee,
        issued_by: Principal::HostRuntime,
        constraints: GrantConstraints {
            allowed_effects,
            mounts: MountView::default(),
            network: NetworkPolicy::default(),
            secrets: Vec::new(),
            resource_ceiling: None,
            expires_at: None,
            max_invocations: None,
        },
    }
}

pub(crate) fn trust_decision(
    allowed_effects: Vec<EffectKind>,
    max_resource_ceiling: Option<ResourceCeiling>,
) -> TrustDecision {
    TrustDecision {
        effective_trust: EffectiveTrustClass::sandbox(),
        authority_ceiling: AuthorityCeiling {
            allowed_effects,
            max_resource_ceiling,
        },
        provenance: TrustProvenance::Default,
        evaluated_at: Utc::now(),
    }
}

pub(crate) fn wasm_descriptor() -> CapabilityDescriptor {
    CapabilityDescriptor {
        id: CapabilityId::new("echo.say").unwrap(),
        provider: ExtensionId::new("echo").unwrap(),
        runtime: RuntimeKind::Wasm,
        trust_ceiling: TrustClass::Sandbox,
        description: "Echo text".to_string(),
        parameters_schema: json!({"type": "object"}),
        effects: vec![EffectKind::DispatchCapability],
        default_permission: PermissionMode::Allow,
        runtime_credentials: Vec::new(),
        network_targets: Vec::new(),
        max_egress_bytes: None,
        resource_profile: None,
        origin_gate_matrix: None,
        standard_op: None,
    }
}
