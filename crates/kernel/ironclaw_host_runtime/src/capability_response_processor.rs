//! Canonical mapping from inline capability-host responses to runtime outcomes.
//!
//! Fresh invocation, approval resume, and auth resume all cross this seam; the
//! spawn path also reuses its error mapping while keeping successful spawn
//! outcomes in `spawn_capability`. The processor owns response interpretation
//! only; authorization, dispatch, obligation settlement, and durable/model
//! projection remain with their existing owners.

use ironclaw_capabilities::{CapabilityInvocationError, CapabilityObligationFailureKind};
use ironclaw_extension_registry::ExtensionRegistry;
use ironclaw_host_api::{
    capability::RuntimeCredentialAccountSetup,
    decision::RuntimeCredentialAuthRequirement,
    dispatch::{CapabilityDispatchResult, CredentialSetupGap, DispatchFailureDetail},
    host_remediation::HostRemediation,
    ids::{CapabilityId, InvocationId, SecretHandle},
    resource::ResourceScope,
    result_meta::FailureKind,
};

use crate::production::{
    DefaultHostRuntime, auth_required_outcome, capability_is_standard_write, failure_from,
};
use crate::{
    HostRuntimeError, RuntimeApprovalGate, RuntimeBlockedReason, RuntimeCapabilityCompleted,
    RuntimeCapabilityFailure, RuntimeCapabilityOutcome, RuntimeCredentialAccountRequest,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum InlineInvocationMode {
    Fresh,
    ApprovalResume,
    AuthResume,
}

pub(super) struct CapabilityResponseContext<'a> {
    pub registry: &'a ExtensionRegistry,
    pub capability_id: CapabilityId,
    pub scope: &'a ResourceScope,
    pub invocation_id: InvocationId,
    pub mode: InlineInvocationMode,
}

pub(super) async fn process_capability_response(
    runtime: &DefaultHostRuntime,
    context: CapabilityResponseContext<'_>,
    response: Result<CapabilityDispatchResult, CapabilityInvocationError>,
) -> Result<RuntimeCapabilityOutcome, HostRuntimeError> {
    match response {
        Ok(dispatch) => Ok(completed_or_output_violation_outcome(
            dispatch,
            context.capability_id,
            context.registry,
        )),
        Err(CapabilityInvocationError::AuthorizationRequiresAuth {
            capability,
            requirement,
        }) => {
            let ironclaw_host_api::dispatch::DispatchAuthRequirement {
                required_secrets,
                credential_requirements,
                model_visible_cause,
            } = *requirement;
            if let Some(gap) = unserviceable_auth_gate(
                runtime,
                context.scope,
                &required_secrets,
                &credential_requirements,
            )
            .await
            {
                // The capability host already parked the invocation record as
                // `BlockedAuth` and kept any claimed approval lease for an
                // auth-resume; nothing will ever resume it, so both settle
                // here. A resumed invocation owns them, so a failed settle
                // must propagate (same rule as dispatch failures).
                let failure = failed_response(
                    CapabilityInvocationError::ObligationFailed {
                        capability,
                        kind: CapabilityObligationFailureKind::ProviderNotConfigured { gap },
                    },
                    context.registry,
                    context.capability_id,
                );
                let lease = runtime
                    .revoke_claimed_leases(context.scope, context.invocation_id)
                    .await;
                let transition = runtime
                    .fail_run(
                        &failure,
                        context.scope,
                        context.invocation_id,
                        "SetupRequired",
                    )
                    .await;
                if matches!(
                    context.mode,
                    InlineInvocationMode::ApprovalResume | InlineInvocationMode::AuthResume
                ) {
                    lease?;
                    transition?;
                }
                return Ok(RuntimeCapabilityOutcome::Failed(failure));
            }
            Ok(auth_required_outcome(
                capability,
                required_secrets,
                credential_requirements,
                model_visible_cause.map(Box::new),
            ))
        }
        Err(CapabilityInvocationError::AuthorizationRequiresApproval { capability }) => {
            match context.mode {
                InlineInvocationMode::Fresh => match runtime
                    .lookup_approval_request_id(context.scope, context.invocation_id)
                    .await
                {
                    Ok(Some(approval_request_id)) => Ok(
                        RuntimeCapabilityOutcome::ApprovalRequired(RuntimeApprovalGate {
                            approval_request_id,
                            capability_id: capability,
                            reason: RuntimeBlockedReason::ApprovalRequired,
                        }),
                    ),
                    Ok(None) => Ok(RuntimeCapabilityOutcome::Failed(
                        RuntimeCapabilityFailure::new(
                            capability,
                            FailureKind::Authorization,
                            Some(
                                "approval required but no approval request was persisted"
                                    .to_string(),
                            ),
                        ),
                    )),
                    Err(host_error) => {
                        // Surface persistence outages as Unavailable rather than
                        // pretending the approval was never persisted; otherwise a
                        // transient run-state failure looks indistinguishable from
                        // the (separately bug-prone) cap-host-skipped-persist path.
                        tracing::warn!(
                            capability_id = %capability,
                            error = %host_error,
                            "approval request lookup failed; surfacing as host runtime unavailability"
                        );
                        Err(host_error)
                    }
                },
                // A resume must never start a second approval loop. Surface a
                // failed resume if the capability kernel asks for approval again.
                InlineInvocationMode::ApprovalResume | InlineInvocationMode::AuthResume => {
                    Ok(RuntimeCapabilityOutcome::Failed(failed_response(
                        CapabilityInvocationError::AuthorizationRequiresApproval { capability },
                        context.registry,
                        context.capability_id,
                    )))
                }
            }
        }
        Err(error) => {
            // Dispatch failures are model-visible. Fresh invocations use a
            // best-effort durable transition because the corresponding record
            // may already be absent; replacing the actionable provider failure
            // with HostRuntimeError::Unavailable would hide the real cause.
            // Resumed invocations own an existing blocked record, so a failed
            // terminal transition must propagate as host unavailability rather
            // than leaving that record eligible for a later resume.
            let is_dispatch_error = matches!(error, CapabilityInvocationError::Dispatch { .. });
            let failure = failed_response(error, context.registry, context.capability_id);
            if is_dispatch_error {
                let transition = runtime
                    .fail_run(&failure, context.scope, context.invocation_id, "Dispatch")
                    .await;
                if matches!(
                    context.mode,
                    InlineInvocationMode::ApprovalResume | InlineInvocationMode::AuthResume
                ) {
                    transition?;
                }
            }
            Ok(RuntimeCapabilityOutcome::Failed(failure))
        }
    }
}

/// The gap that makes an auth gate one nobody can act on, or `None` when the
/// user can be shown something (or the host cannot tell, and keeps the gate).
///
/// This is the one place an auth gate is raised, so the rule holds for every
/// source of `AuthRequired` — a missing product-auth account, a runtime 401, a
/// first-party handler.
///
/// The gate is judged against what its prompt can actually draw, by the rule
/// the prompt builder itself uses
/// ([`RuntimeCredentialAuthRequirement::promptable`]): one challenge, so a
/// pasted token, pairing code or device link only for a gate's sole
/// requirement, and an OAuth link for any OAuth requirement. A gate is dead
/// when it names no secret the user could supply AND either nothing in it is
/// promptable (a retired setup kind; several tokens at once), or every
/// promptable requirement has a confirmed gap — the resolver's setup probe
/// says the install cannot offer that setup. The first promptable
/// requirement's gap names the fix.
///
/// A gate carrying neither secrets nor requirements is kept: it comes from a
/// credential obligation whose handle is deliberately not product-visible,
/// supplied through the extension's credential setup. The truly empty case —
/// nothing credential-shaped on file at all — never reaches here: the
/// capability host already turned it into the `UndeclaredCredential` setup
/// failure (`ironclaw_capabilities` `dispatch_error_to_invocation_error`).
async fn unserviceable_auth_gate(
    runtime: &DefaultHostRuntime,
    scope: &ResourceScope,
    required_secrets: &[SecretHandle],
    credential_requirements: &[RuntimeCredentialAuthRequirement],
) -> Option<CredentialSetupGap> {
    if !required_secrets.is_empty() || credential_requirements.is_empty() {
        return None;
    }
    let promptable: Vec<&RuntimeCredentialAuthRequirement> =
        RuntimeCredentialAuthRequirement::promptable(credential_requirements).collect();
    let Some((first, rest)) = promptable.split_first() else {
        let all_retired = credential_requirements
            .iter()
            .all(|requirement| requirement.setup == RuntimeCredentialAccountSetup::Retired);
        return Some(if all_retired {
            CredentialSetupGap::RetiredSetup
        } else {
            CredentialSetupGap::SeveralCredentialsRequired
        });
    };
    let first_gap = requirement_setup_gap(runtime, scope, first).await?;
    for requirement in rest {
        requirement_setup_gap(runtime, scope, requirement).await?;
    }
    Some(first_gap)
}

async fn requirement_setup_gap(
    runtime: &DefaultHostRuntime,
    scope: &ResourceScope,
    requirement: &RuntimeCredentialAuthRequirement,
) -> Option<CredentialSetupGap> {
    if requirement.setup == RuntimeCredentialAccountSetup::Retired {
        return Some(CredentialSetupGap::RetiredSetup);
    }
    let probe = runtime.credential_setup_probe()?;
    match probe
        .credential_setup_gap(RuntimeCredentialAccountRequest {
            scope,
            provider: &requirement.provider,
            setup: &requirement.setup,
            provider_scopes: &requirement.provider_scopes,
            requester_extension: &requirement.requester_extension,
        })
        .await
    {
        Ok(gap) => gap,
        Err(error) => {
            // An unreadable configuration is not evidence of a gap.
            tracing::debug!(
                ?error,
                provider = %requirement.provider,
                "credential setup probe failed; keeping the auth gate"
            );
            None
        }
    }
}

fn failed_response(
    error: CapabilityInvocationError,
    registry: &ExtensionRegistry,
    capability_id: CapabilityId,
) -> RuntimeCapabilityFailure {
    let is_standard_write = capability_is_standard_write(registry, &capability_id);
    if let CapabilityInvocationError::ObligationFailed {
        kind: CapabilityObligationFailureKind::ProviderNotConfigured { gap },
        ..
    } = error
    {
        return provider_not_configured_failure(registry, capability_id, gap)
            .with_is_standard_write(is_standard_write);
    }
    failure_from(error, capability_id).with_is_standard_write(is_standard_write)
}

/// The model-visible failure for a call whose missing credential the user can
/// never be offered anything to act on for: no sign-in link, token prompt,
/// pairing code, or device link can be produced on this install (`gap`).
/// Raising an auth gate here would park the run behind a prompt nobody can
/// act on, so the call ends as a correctable failure the model relays instead.
///
/// The remediation rides the host-authored channel, which the loop labels
/// trusted, so every byte of it is host text: a fixed sentence set per `gap`
/// plus the capability's `ExtensionId`, a validated identifier (no spaces, no
/// prose). The manifest's display name is package-authored and never appears
/// here, nor in the public summary.
fn provider_not_configured_failure(
    registry: &ExtensionRegistry,
    capability_id: CapabilityId,
    gap: CredentialSetupGap,
) -> RuntimeCapabilityFailure {
    let extension = registry
        .get_capability(&capability_id)
        .map(|descriptor| format!("extension `{}`", descriptor.provider.as_str()))
        .unwrap_or_else(|| "extension".to_string());
    const RETRY_FAILS: &str = "Calling this tool again before that will fail the same way.";
    let (remediation, summary) = match gap {
        CredentialSetupGap::ClientCredentialsMissing => (
            format!(
                "The {extension} isn't connected: no OAuth client is configured on this install \
                 for its sign-in provider, so no sign-in link can be offered. Tell the user an \
                 administrator must add the OAuth client credentials for this extension in \
                 Settings → Plugins (Extensions in the browser), then try again. {RETRY_FAILS}"
            ),
            "extension is not connected because this install has no OAuth client configured for it",
        ),
        CredentialSetupGap::CallbackOriginMissing => (
            format!(
                "The {extension} isn't connected, and sign-in isn't available on this install: \
                 no OAuth callback address is configured, so no sign-in link can be offered for \
                 any extension. Tell the user the operator must run this install as `zlo \
                 serve` with {WEBUI_BASE_URL_ENV} set to its public base URL and restart it \
                 (a standalone `zlo run` offers no OAuth sign-in), then try again. {RETRY_FAILS}"
            ),
            "extension is not connected because this install has no OAuth callback address configured",
        ),
        CredentialSetupGap::SignInRecipeMissing => (
            format!(
                "The {extension} isn't connected: this install has no sign-in method for its \
                 provider (no sign-in recipe is available for it), so no sign-in link can be \
                 offered. Tell the user an administrator should check in Settings → Plugins (Extensions in the browser) \
                 that the extension is installed and enabled, reinstalling it if needed, then \
                 try again. {RETRY_FAILS}"
            ),
            "extension is not connected because no sign-in method is available for it",
        ),
        CredentialSetupGap::SignInRecipeInvalid => (
            format!(
                "The {extension} isn't connected: its sign-in recipe is not a usable OAuth \
                 sign-in, so no sign-in link can be offered. Tell the user an administrator must \
                 update or reinstall the extension in Settings → Plugins (Extensions in the browser), then try again. \
                 {RETRY_FAILS}"
            ),
            "extension is not connected because its sign-in recipe is not usable",
        ),
        CredentialSetupGap::PairingUnavailable => (
            format!(
                "The {extension} isn't connected: it links accounts by pairing, and pairing is \
                 not available for it on this install, so no pairing code can be offered. Tell \
                 the user an administrator must install and activate the extension's channel in \
                 Settings → Plugins (Extensions in the browser), then try again. {RETRY_FAILS}"
            ),
            "extension is not connected because account pairing is not available for it",
        ),
        CredentialSetupGap::DeviceLinkUnavailable => (
            format!(
                "The {extension} isn't connected: it signs in by linking a device, and device \
                 linking is not available on this install, so no link can be offered. Tell the \
                 user the operator must enable device linking on this install, then try again. \
                 {RETRY_FAILS}"
            ),
            "extension is not connected because device linking is not available on this install",
        ),
        CredentialSetupGap::RetiredSetup => (
            format!(
                "The {extension} isn't connected: it asks for a kind of sign-in this version no \
                 longer supports, so no sign-in can be offered. Tell the user an administrator \
                 must update or reinstall the extension in Settings → Plugins (Extensions in the browser), then try \
                 again. {RETRY_FAILS}"
            ),
            "extension is not connected because it asks for a sign-in kind this version no longer supports",
        ),
        CredentialSetupGap::UndeclaredCredential => (
            format!(
                "The {extension} reported that the request needs sign-in, but it declares no \
                 credential this install could ask the user for, so no sign-in can be offered. \
                 Tell the user an administrator must configure the extension's credentials in \
                 Settings → Plugins, or update the extension so it declares them, then try \
                 again. {RETRY_FAILS}"
            ),
            "extension asked for sign-in but declares no credential to sign in with",
        ),
        CredentialSetupGap::SeveralCredentialsRequired => (
            format!(
                "The {extension} isn't connected: it needs several credentials at once, and a \
                 sign-in prompt can ask for only one, so none can be offered here. Tell the user \
                 to add the extension's credentials together on its setup page in Settings → \
                 Plugins (Extensions in the browser), then try again. {RETRY_FAILS}"
            ),
            "extension needs several credentials, which a sign-in prompt cannot ask for together",
        ),
    };
    let failure = RuntimeCapabilityFailure::new(
        capability_id,
        FailureKind::SetupRequired,
        Some(summary.to_string()),
    );
    match HostRemediation::new(remediation) {
        Ok(text) => failure.with_detail(DispatchFailureDetail::HostRemediation { text }),
        Err(error) => {
            // Host constants plus a validated id: the guard rejecting it would
            // be a host bug. The summary above still names the cause.
            tracing::debug!(
                %error,
                "credential-setup remediation rejected by the host-remediation guard"
            );
            failure
        }
    }
}

/// The deployment setting that supplies the OAuth callback origin
/// (`.env.example`; read by `zlo serve` when it composes product auth).
const WEBUI_BASE_URL_ENV: &str = "IRONCLAW_REBORN_WEBUI_BASE_URL";

/// Single choke point for every path that turns a successful capability
/// dispatch into a `Completed` outcome. [`process_capability_response`] above
/// has exactly three callers — `invoke_capability` (Fresh), `resume_capability`
/// (ApprovalResume), and `auth_resume_capability` (AuthResume), the only
/// resume paths that can complete a capability rather than suspend or fail it
/// — and all three route their successful-dispatch case through this function
/// instead of constructing `Completed` themselves, so the standard-op output
/// check cannot be skipped on one entry path while covered on another (see
/// `.claude/rules/review-discipline.md`).
///
/// A capability bound to a standard messaging op (`descriptor.standard_op`)
/// has its dispatch output checked against that op's canonical output schema
/// before `Completed` is allowed to stick. A violation becomes a
/// model-visible `Failed` outcome instead, using the same
/// [`FailureKind::InvalidResult`] kind wasm `InvalidResult` dispatch
/// errors already produce, so the model can retry or report rather than the
/// run completing with a shape no downstream consumer validated. Bespoke
/// capabilities (`standard_op: None`) and an unknown capability id
/// (descriptor lookup miss — already errors elsewhere) are returned untouched.
fn completed_or_output_violation_outcome(
    dispatch: CapabilityDispatchResult,
    capability_id: CapabilityId,
    registry: &ExtensionRegistry,
) -> RuntimeCapabilityOutcome {
    let standard_op = registry
        .get_capability(&capability_id)
        .and_then(|descriptor| descriptor.standard_op);
    let completed = RuntimeCapabilityCompleted {
        capability_id: capability_id.clone(),
        output: dispatch.output,
        display_preview: dispatch.display_preview,
        usage: dispatch.usage,
    };

    if let Some(op) = standard_op
        && let Some(issues) =
            crate::standard_op_output::standard_op_output_violations(op, &completed.output)
    {
        return RuntimeCapabilityOutcome::Failed(RuntimeCapabilityFailure::new(
            capability_id,
            FailureKind::InvalidResult,
            Some(format!(
                "standard op output failed validation: {}",
                issues.join("; ")
            )),
        ));
    }

    RuntimeCapabilityOutcome::Completed(Box::new(completed))
}
