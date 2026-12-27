#![deny(clippy::let_underscore_must_use)]
use ironclaw_authorization::*;
use ironclaw_host_api::{
    action::{NetworkScheme, NetworkTargetPattern},
    capability::{
        CapabilityDescriptor, CapabilitySet, EffectKind, RuntimeCredentialAccountSetup,
        RuntimeCredentialRequirement, RuntimeCredentialRequirementSource,
    },
    decision::{Decision, DenyReason, Obligation},
    http::RuntimeCredentialTarget,
    ids::{ExtensionId, SecretHandle, VendorId},
    resource::ResourceEstimate,
    scope::Principal,
};
#[path = "support/shared.rs"]
mod shared;
use shared::{execution_context, grant_for, wasm_descriptor};

#[tokio::test]
async fn capability_access_uses_declared_runtime_credential_handles() {
    let declared = SecretHandle::new("github_token").unwrap();
    let other = SecretHandle::new("other_token").unwrap();
    let descriptor = CapabilityDescriptor {
        effects: vec![EffectKind::DispatchCapability, EffectKind::UseSecret],
        runtime_credentials: vec![runtime_credential(
            declared.clone(),
            github_audience(),
            true,
        )],
        ..wasm_descriptor()
    };
    let mut grant = grant_for(
        descriptor.id.clone(),
        Principal::Extension(ExtensionId::new("caller").unwrap()),
        vec![EffectKind::DispatchCapability, EffectKind::UseSecret],
    );
    grant.constraints.secrets = vec![other, declared.clone()];

    let decision = GrantAuthorizer::new()
        .authorize_dispatch(
            &execution_context(CapabilitySet {
                grants: vec![grant],
            }),
            &descriptor,
            &ResourceEstimate::default(),
        )
        .await;

    let Decision::Allow { obligations } = decision else {
        panic!("expected allow decision, got {decision:?}");
    };
    assert_eq!(
        obligations.as_slice(),
        &[Obligation::InjectSecretOnce { handle: declared }]
    );
}

#[tokio::test]
async fn capability_access_denies_runtime() {
    for (case, effects_2, input, input_2) in [
        (
            "when declared runtime credential is not granted",
            vec![EffectKind::DispatchCapability, EffectKind::UseSecret],
            vec![EffectKind::DispatchCapability, EffectKind::UseSecret],
            "other_token",
        ),
        (
            "runtime credentials without use secret effect",
            vec![EffectKind::DispatchCapability],
            vec![EffectKind::DispatchCapability],
            "github_token",
        ),
    ] {
        let descriptor = CapabilityDescriptor {
            effects: effects_2,
            runtime_credentials: vec![runtime_credential(
                SecretHandle::new("github_token").unwrap(),
                github_audience(),
                true,
            )],
            ..wasm_descriptor()
        };
        let mut grant = grant_for(
            descriptor.id.clone(),
            Principal::Extension(ExtensionId::new("caller").unwrap()),
            input,
        );
        grant.constraints.secrets = vec![SecretHandle::new(input_2).unwrap()];

        let decision = GrantAuthorizer::new()
            .authorize_dispatch(
                &execution_context(CapabilitySet {
                    grants: vec![grant],
                }),
                &descriptor,
                &ResourceEstimate::default(),
            )
            .await;

        assert_eq!(
            decision,
            Decision::Deny {
                reason: DenyReason::PolicyDenied
            },
            "{case}"
        );
    }
}

#[tokio::test]
async fn capability_access_injects_all_declared_runtime_credentials() {
    let first = SecretHandle::new("github_token").unwrap();
    let second = SecretHandle::new("uploads_token").unwrap();
    let descriptor = CapabilityDescriptor {
        effects: vec![EffectKind::DispatchCapability, EffectKind::UseSecret],
        runtime_credentials: vec![
            runtime_credential(first.clone(), github_audience(), true),
            runtime_credential(
                second.clone(),
                NetworkTargetPattern {
                    scheme: Some(NetworkScheme::Https),
                    host_pattern: "uploads.github.com".to_string(),
                    port: None,
                },
                true,
            ),
        ],
        ..wasm_descriptor()
    };
    let mut grant = grant_for(
        descriptor.id.clone(),
        Principal::Extension(ExtensionId::new("caller").unwrap()),
        vec![EffectKind::DispatchCapability, EffectKind::UseSecret],
    );
    grant.constraints.secrets = vec![first.clone(), second.clone()];

    let decision = GrantAuthorizer::new()
        .authorize_dispatch(
            &execution_context(CapabilitySet {
                grants: vec![grant],
            }),
            &descriptor,
            &ResourceEstimate::default(),
        )
        .await;

    let Decision::Allow { obligations } = decision else {
        panic!("expected allow decision, got {decision:?}");
    };
    assert_eq!(
        obligations.as_slice(),
        &[
            Obligation::InjectSecretOnce { handle: first },
            Obligation::InjectSecretOnce { handle: second },
        ]
    );
}

#[tokio::test]
async fn capability_access_skips_missing_optional_runtime_credentials() {
    let required = SecretHandle::new("github_token").unwrap();
    let optional = SecretHandle::new("uploads_token").unwrap();
    let descriptor = CapabilityDescriptor {
        effects: vec![EffectKind::DispatchCapability, EffectKind::UseSecret],
        runtime_credentials: vec![
            runtime_credential(required.clone(), github_audience(), true),
            runtime_credential(
                optional,
                NetworkTargetPattern {
                    scheme: Some(NetworkScheme::Https),
                    host_pattern: "uploads.github.com".to_string(),
                    port: None,
                },
                false,
            ),
        ],
        ..wasm_descriptor()
    };
    let mut grant = grant_for(
        descriptor.id.clone(),
        Principal::Extension(ExtensionId::new("caller").unwrap()),
        vec![EffectKind::DispatchCapability, EffectKind::UseSecret],
    );
    grant.constraints.secrets = vec![required.clone()];

    let decision = GrantAuthorizer::new()
        .authorize_dispatch(
            &execution_context(CapabilitySet {
                grants: vec![grant],
            }),
            &descriptor,
            &ResourceEstimate::default(),
        )
        .await;

    let Decision::Allow { obligations } = decision else {
        panic!("expected allow decision, got {decision:?}");
    };
    assert_eq!(
        obligations.as_slice(),
        &[Obligation::InjectSecretOnce { handle: required }]
    );
}

#[tokio::test]
async fn capability_access_resolves_product_auth_account_runtime_credentials() {
    let slot = SecretHandle::new("github_runtime_token").unwrap();
    let descriptor = CapabilityDescriptor {
        effects: vec![EffectKind::DispatchCapability, EffectKind::UseSecret],
        runtime_credentials: vec![RuntimeCredentialRequirement {
            source: RuntimeCredentialRequirementSource::ProductAuthAccount {
                provider: VendorId::new("github").unwrap(),
                setup: Default::default(),
            },
            provider_scopes: vec!["repo".to_string()],
            ..runtime_credential(slot.clone(), github_audience(), true)
        }],
        ..wasm_descriptor()
    };
    let grant = grant_for(
        descriptor.id.clone(),
        Principal::Extension(ExtensionId::new("caller").unwrap()),
        vec![EffectKind::DispatchCapability, EffectKind::UseSecret],
    );

    let decision = GrantAuthorizer::new()
        .authorize_dispatch(
            &execution_context(CapabilitySet {
                grants: vec![grant],
            }),
            &descriptor,
            &ResourceEstimate::default(),
        )
        .await;

    let Decision::Allow { obligations } = decision else {
        panic!("expected allow decision, got {decision:?}");
    };
    assert_eq!(
        obligations.as_slice(),
        &[Obligation::InjectCredentialAccountOnce {
            handle: slot,
            provider: VendorId::new("github").unwrap(),
            setup: Default::default(),
            provider_scopes: vec!["repo".to_string()],
            requester_extension: ExtensionId::new("echo").unwrap(),
        }]
    );
}

#[tokio::test]
async fn capability_access_preserves_oauth_product_auth_account_setup() {
    let slot = SecretHandle::new("github_runtime_token").unwrap();
    let oauth_setup = RuntimeCredentialAccountSetup::OAuth {
        scopes: vec!["repo".to_string()],
    };
    let descriptor = CapabilityDescriptor {
        effects: vec![EffectKind::DispatchCapability, EffectKind::UseSecret],
        runtime_credentials: vec![RuntimeCredentialRequirement {
            source: RuntimeCredentialRequirementSource::ProductAuthAccount {
                provider: VendorId::new("github").unwrap(),
                setup: oauth_setup.clone(),
            },
            provider_scopes: vec!["repo".to_string()],
            ..runtime_credential(slot.clone(), github_audience(), true)
        }],
        ..wasm_descriptor()
    };
    let grant = grant_for(
        descriptor.id.clone(),
        Principal::Extension(ExtensionId::new("caller").unwrap()),
        vec![EffectKind::DispatchCapability, EffectKind::UseSecret],
    );

    let decision = GrantAuthorizer::new()
        .authorize_dispatch(
            &execution_context(CapabilitySet {
                grants: vec![grant],
            }),
            &descriptor,
            &ResourceEstimate::default(),
        )
        .await;

    let Decision::Allow { obligations } = decision else {
        panic!("expected allow decision, got {decision:?}");
    };
    assert_eq!(
        obligations.as_slice(),
        &[Obligation::InjectCredentialAccountOnce {
            handle: slot,
            provider: VendorId::new("github").unwrap(),
            setup: oauth_setup,
            provider_scopes: vec!["repo".to_string()],
            requester_extension: ExtensionId::new("echo").unwrap(),
        }]
    );
}

fn runtime_credential(
    handle: SecretHandle,
    audience: NetworkTargetPattern,
    required: bool,
) -> RuntimeCredentialRequirement {
    RuntimeCredentialRequirement {
        handle,
        source: Default::default(),
        provider_scopes: Vec::new(),
        audience,
        target: RuntimeCredentialTarget::Header {
            name: "authorization".to_string(),
            prefix: Some("Bearer ".to_string()),
        },
        placeholder_env: None,
        required,
    }
}

fn github_audience() -> NetworkTargetPattern {
    NetworkTargetPattern {
        scheme: Some(NetworkScheme::Https),
        host_pattern: "api.github.com".to_string(),
        port: None,
    }
}
