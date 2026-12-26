//! Foreign errors and verdicts mapped into this crate's vocabulary.
//!
//! Free functions only, and deliberately so: every one is pure over its input
//! (or, for the two lease/approval cleanups, does one compensating store call)
//! and holds no reference to [`CapabilityHost`]. Nothing here may make a policy
//! decision — it only renames one that was already made.

use ironclaw_authorization::CapabilityLeaseStorePort;
use ironclaw_host_api::{
    decision::{DenyReason, Obligation},
    dispatch::{CredentialSetupGap, DispatchAuthRequirement, DispatchError},
    ids::{CapabilityGrantId, CapabilityId, InvocationId},
    resource::ResourceScope,
};
use ironclaw_runtime_policy::PlannerError;
use ironclaw_safety::{
    file_change_display_text, sanitize_display_text, shell_command_display_text,
};
use tracing::{debug, warn};

use crate::helpers::{CapabilityInvocationStateTransition, capability_lease_error_kind};
use crate::trust::TrustEvaluationError;
use crate::{
    CapabilityInvocationError, CapabilityObligationError, CapabilityObligationFailureKind,
};

/// Map a kernel trust-classification failure to the model-visible invocation
/// error, preserving today's outcome kinds: the "unknown capability" case →
/// `UnknownCapability` (host `MissingRuntime`); every other variant →
/// `AuthorizationDenied` (host `Authorization`).
pub(super) fn trust_error_to_invocation_error(
    capability_id: &CapabilityId,
    error: TrustEvaluationError,
) -> CapabilityInvocationError {
    debug!(
        capability_id = %capability_id,
        trust_error = error.message(),
        "kernel trust classification refused to produce a decision"
    );
    if error.is_unknown_capability() {
        CapabilityInvocationError::UnknownCapability {
            capability: capability_id.clone(),
        }
    } else {
        CapabilityInvocationError::AuthorizationDenied {
            capability: capability_id.clone(),
            reason: DenyReason::InternalInvariantViolation,
            detail: None,
        }
    }
}

/// Map an in-fold runtime-policy planner refusal to the model-visible
/// `AuthorizationDenied` (host `Authorization`), matching today's
/// `runtime_policy_failure`.
pub(super) fn runtime_policy_error_to_invocation_error(
    capability_id: &CapabilityId,
    error: PlannerError,
) -> CapabilityInvocationError {
    // The verdict collapses to `PolicyDenied`, but a bare `PolicyDenied` tells the
    // model nothing about *why*. So the model-visible `detail` carries a
    // plain-language explanation of the refusal — deliberately NOT the raw
    // `PlannerError` Display, which leaks internal `ProcessBackendKind::`/
    // `NetworkMode::`/`SecretMode::` enum tokens the model must never see (see
    // `planner_error_kind`). The full enum-token message stays server-side via
    // `debug!` (never `info!`/`warn!`) for operator diagnosis.
    debug!(
        capability_id = %capability_id,
        %error,
        "runtime-policy planner refused capability dispatch (fail-closed)"
    );
    CapabilityInvocationError::AuthorizationDenied {
        capability: capability_id.clone(),
        reason: DenyReason::PolicyDenied,
        detail: Some(planner_error_model_reason(&error).to_string()),
    }
}

/// Sanitized, model-visible explanation of a runtime-policy planner refusal:
/// a plain-language reason the model can surface or explain, deliberately free
/// of the internal `ProcessBackendKind::`/`NetworkMode::`/`SecretMode::` planner
/// enum tokens (see [`planner_error_kind`] and #6386). Rides the
/// `AuthorizationDenied { detail }` field.
fn planner_error_model_reason(error: &PlannerError) -> &'static str {
    match error {
        PlannerError::ProcessEffectsRequiredButProcessBackendIsNone { .. } => {
            "this capability needs to run a process, but process execution is disabled by policy for this runtime"
        }
        PlannerError::NetworkRequiredButNetworkModeIsDeny { .. } => {
            "this capability needs network access, but network egress is disabled by policy for this runtime"
        }
        PlannerError::SecretAccessRequiredButSecretModeIsDeny { .. } => {
            "this capability needs secret access, but secret access is disabled by policy for this runtime"
        }
    }
}

/// Internal (audit-only) `error_kind` for a runtime-policy planner refusal, kept
/// distinct from the sanitized model-visible `DenyReason::PolicyDenied` that
/// `runtime_policy_error_to_invocation_error` produces. Mirrors the strings
/// host_runtime's deleted `RuntimePolicyEvaluationError::kind` recorded on the
/// blocked-run failure so the process-invocation audit record is unchanged (e.g.
/// `"process_backend_none"`); the planner enum name never reaches the model.
pub(super) fn planner_error_kind(error: &PlannerError) -> &'static str {
    match error {
        PlannerError::ProcessEffectsRequiredButProcessBackendIsNone { .. } => {
            "process_backend_none"
        }
        PlannerError::NetworkRequiredButNetworkModeIsDeny { .. } => "network_denied",
        PlannerError::SecretAccessRequiredButSecretModeIsDeny { .. } => "secret_denied",
    }
}

/// What a card shows of a program's input; what is cut is said.
const PROGRAM_INPUT_MAX_CHARS: usize = 4_000;

/// The program a call would run or store (`zlo_script`, or a `t3_schedule`
/// that carries a script), with what it may use and is given; or what a
/// `t3_schedule` changes of these in a stored one. The program is whole and
/// only redacted, never cut: a yes lets all of it run. Its size is bounded
/// where the tool takes it (`ironclaw_host_api::script::MAX_SCRIPT_SOURCE_BYTES`);
/// one over that never runs, and the card says so instead of showing part of it.
fn program_display_text(capability_id: &str, input: &serde_json::Value) -> Option<String> {
    let name = capability_id.rsplit('.').next().unwrap_or(capability_id);
    let given = |field: &str| input.get(field).filter(|value| !value.is_null());
    let program = match name {
        "zlo_script" => Some(given("code")?),
        "t3_schedule" => given("script"),
        _ => return None,
    };
    let program = program
        .and_then(serde_json::Value::as_str)
        .filter(|program| !program.trim().is_empty());
    if program.is_none() && (name == "zlo_script" || given("uses").or(given("input")).is_none()) {
        return None;
    }
    if program.is_some_and(|p| p.len() > ironclaw_host_api::script::MAX_SCRIPT_SOURCE_BYTES) {
        return Some("[too long to run, so it is not shown]".to_string());
    }
    let mut parts = Vec::new();
    for field in ["title", "id"] {
        if let Some(line) = given(field).and_then(serde_json::Value::as_str) {
            parts.push(line.lines().next().unwrap_or_default().to_string());
        }
    }
    if let Some(uses) = given("uses").and_then(serde_json::Value::as_array) {
        let uses: Vec<&str> = uses.iter().filter_map(serde_json::Value::as_str).collect();
        parts.push(format!("Uses: {}", uses.join(" · ")));
    }
    if let Some(when) = given("schedule") {
        parts.push(format!("When: {when}"));
    }
    if let Some(data) = given("input") {
        let data = data.to_string();
        let shown: String = data.chars().take(PROGRAM_INPUT_MAX_CHARS).collect();
        let more = data.chars().count() - shown.chars().count();
        parts.push(match more {
            0 => format!("Input: {shown}"),
            more => format!("Input: {shown}… ({more} more characters)"),
        });
    }
    parts.push(
        program
            .unwrap_or("(Its program stays as it is.)")
            .to_string(),
    );
    let text = parts.join("\n\n");
    // Characters that make text read in another order than it runs.
    let text: String = text
        .chars()
        .map(|c| match c {
            '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' => {
                '\u{FFFD}'
            }
            c => c,
        })
        .collect();
    Some(sanitize_display_text(&text))
}

/// Append what the call would do to an approval's `reason`, under a label a
/// reader takes it from (`ApprovalAsk::for_request`): the command, the file it
/// changes and how, the address, or the words it sends. The approval outlives the live
/// tool row, so this is where a person still finds it after a restart. Every
/// place that raises an approval for a call adds it.
pub fn add_capability_input_display_hint(
    reason: &mut String,
    capability_id: &CapabilityId,
    input: &serde_json::Value,
) {
    let capability_id = capability_id.as_str();
    let field = |name: &str| input.get(name).and_then(serde_json::Value::as_str);
    if let Some(program) = program_display_text(capability_id, input) {
        reason.push_str("\n\nProgram:\n");
        reason.push_str(&program);
        return;
    }
    let is_shell = capability_id == "shell" || capability_id.ends_with(".shell");
    let (label, shown) = if is_shell {
        ("Command", field("command").map(shell_command_display_text))
    } else if let Some(path) = field("path") {
        ("File", workspace_path(path).map(shell_command_display_text))
    } else if let Some(url) = field("url").or_else(|| field("endpoint")) {
        ("Address", Some(shell_command_display_text(url)))
    } else {
        // Words meant for somebody: what they say is what a yes sends.
        let words = [
            ("Task", "task"),
            ("Message", "message"),
            ("Prompt", "prompt"),
        ]
        .into_iter()
        .find_map(|(label, name)| Some((label, field(name)?)));
        // Failing those, the name of the thing it is about.
        let named = || {
            [
                ("Plugin", "extension_id"),
                ("Title", "title"),
                ("Subject", "subject"),
                ("Name", "name"),
            ]
            .into_iter()
            .find_map(|(label, name)| Some((label, field(name)?.to_string())))
        };
        let words = words.map(|(label, words)| match field("title") {
            Some(title) => (label, format!("{title}\n\n{words}")),
            None => (label, words.to_string()),
        });
        let Some((label, words)) = words.or_else(named) else {
            return;
        };
        (label, Some(shell_command_display_text(&words)))
    };
    let Some(shown) = shown.filter(|shown| !shown.text.is_empty()) else {
        return;
    };
    reason.push_str("\n\n");
    reason.push_str(label);
    // Another computer than the one that asks.
    if let Some(on) = field("environment").map(shell_command_display_text)
        && !is_shell
        && !on.text.is_empty()
        && !on.text.contains([':', '\n'])
    {
        reason.push_str(" on ");
        reason.push_str(&on.text);
    }
    reason.push_str(":\n");
    reason.push_str(&shown.text);
    if shown.truncated {
        reason.push_str("\n[truncated]");
    }
    // After an empty line, as `ApprovalAsk::of_tool` reads it.
    if let Some(change) = field("path")
        .filter(|path| !is_shell && !path.contains('\n'))
        .and_then(|path| file_change_display_text(path, input))
    {
        reason.push_str("\n\n");
        reason.push_str(&change);
    }
}

/// A path inside the agent's own folder, without the mount it hangs under.
/// Any other absolute path is redacted like the rest of a display text.
fn workspace_path(path: &str) -> Option<&str> {
    let path = path
        .strip_prefix("/workspace/")
        .or_else(|| path.strip_prefix("/project/"))
        .unwrap_or(path);
    (!path.contains("..")).then_some(path)
}

/// Cleans up a claimed lease after a resume-path error using best-effort
/// abort-or-revoke semantics.
///
/// - If `error` is a `BlockAuth` (non-terminal auth gate), aborts the
///   `Dispatching` lease back to `Claimed` so the next `auth_resume_json`
///   call can reuse it without a new human approval.
/// - Otherwise revokes the lease terminally.
///
/// Both operations are best-effort: failures are logged as warnings and do
/// not propagate — the caller should already be returning an error.
///
/// `revoke_context` names the failure site ("obligation failure" or
/// "dispatch failure") and is included in the revoke warn message.
pub(super) async fn cleanup_claimed_lease_after_resume_error(
    capability_leases: &dyn CapabilityLeaseStorePort,
    scope: &ResourceScope,
    claimed_grant_id: CapabilityGrantId,
    invocation_id: InvocationId,
    capability_id: &CapabilityId,
    error: &CapabilityInvocationError,
    revoke_context: &str,
) {
    if is_block_auth_transition(error) {
        if let Err(abort_error) = capability_leases
            .abort_dispatch_claimed(scope, claimed_grant_id)
            .await
        {
            warn!(
                lease_id = %claimed_grant_id,
                invocation_id = %invocation_id,
                capability_id = %capability_id,
                abort_error_kind = capability_lease_error_kind(&abort_error),
                "capability lease abort-dispatch failed after non-terminal auth bounce; lease may remain Dispatching",
            );
        }
    } else if let Err(revoke_error) = capability_leases.revoke(scope, claimed_grant_id).await {
        warn!(
            lease_id = %claimed_grant_id,
            invocation_id = %invocation_id,
            capability_id = %capability_id,
            revoke_error_kind = capability_lease_error_kind(&revoke_error),
            "capability lease revoke failed after {revoke_context}; lease may remain claimed",
        );
    }
}

/// Returns `true` when the error will transition the run to `BlockedAuth`
/// (a non-terminal, retriable auth gate).  Used to decide whether to skip
/// the post-claim lease revoke so `auth_resume_json` can reuse the same
/// Claimed lease without requiring a new human approval.
fn is_block_auth_transition(error: &CapabilityInvocationError) -> bool {
    matches!(
        error.invocation_state_transition(),
        Some(CapabilityInvocationStateTransition::BlockAuth { .. })
    )
}

pub(super) fn prepare_obligation_error_to_invocation(
    capability_id: &ironclaw_host_api::ids::CapabilityId,
    error: CapabilityObligationError,
) -> CapabilityInvocationError {
    match error {
        CapabilityObligationError::Unsupported { obligations } => {
            CapabilityInvocationError::UnsupportedObligations {
                capability: capability_id.clone(),
                obligations,
            }
        }
        CapabilityObligationError::AuthRequired {
            credential_requirements,
        } => CapabilityInvocationError::AuthorizationRequiresAuth {
            capability: capability_id.clone(),
            requirement: Box::new(DispatchAuthRequirement {
                required_secrets: Vec::new(),
                credential_requirements,
                model_visible_cause: None,
            }),
        },
        CapabilityObligationError::Failed { kind } => CapabilityInvocationError::ObligationFailed {
            capability: capability_id.clone(),
            kind,
        },
    }
}

pub(super) fn completion_obligation_error_to_invocation(
    capability_id: &ironclaw_host_api::ids::CapabilityId,
    error: CapabilityObligationError,
) -> CapabilityInvocationError {
    match error {
        CapabilityObligationError::AuthRequired { .. } => {
            CapabilityInvocationError::ObligationFailed {
                capability: capability_id.clone(),
                kind: CapabilityObligationFailureKind::Secret,
            }
        }
        other => prepare_obligation_error_to_invocation(capability_id, other),
    }
}

pub(super) fn obligation_invocation_error_kind(error: &CapabilityInvocationError) -> &'static str {
    // `invocation_state_transition` returns `None` for `CapabilityInvocationError::Dispatch`
    // because PR #4236 handles those failures via the disposition policy on the
    // outcome path. The obligation call sites only see this function for
    // diagnostic logging; fall back to a stable "Dispatch" label in that case.
    error
        .invocation_state_transition()
        .map(CapabilityInvocationStateTransition::error_kind)
        .unwrap_or("Dispatch")
}

/// Map a dispatch failure into the invocation vocabulary, after enriching an
/// empty runtime `AuthRequired` from the invocation's credential obligation
/// (see [`enrich_dispatch_error_credential_requirements`]).
///
/// One more renaming happens here: a runtime "authentication required" for an
/// invocation that carries **no** credential-shaped obligation at all — no
/// secret injected, no product-auth account, no first-party staged
/// credential — would park on a gate naming no secret and no requirement,
/// which nobody can ever act on (an MCP server's 401/403 for an extension with
/// no runtime credentials). Authorization already decided there was nothing to
/// inject, so it is the typed setup gap
/// `ProviderNotConfigured { UndeclaredCredential }`, whose remediation the host
/// words. The runtime's own cause is untrusted text and is dropped here (it
/// never rode a trusted channel). An invocation with any credential
/// obligation keeps the gate, even when the gate does not list the handle.
pub(super) fn dispatch_error_to_invocation_error(
    error: DispatchError,
    obligations: &[Obligation],
) -> CapabilityInvocationError {
    match enrich_dispatch_error_credential_requirements(error, obligations) {
        DispatchError::AuthRequired {
            capability,
            requirement,
        } if requirement.required_secrets.is_empty()
            && requirement.credential_requirements.is_empty()
            && !obligations.iter().any(is_credential_obligation) =>
        {
            debug!(
                capability_id = %capability,
                "runtime required authentication but the invocation carries no credential to sign in with"
            );
            CapabilityInvocationError::ObligationFailed {
                capability,
                kind: CapabilityObligationFailureKind::ProviderNotConfigured {
                    gap: CredentialSetupGap::UndeclaredCredential,
                },
            }
        }
        other => CapabilityInvocationError::from(other),
    }
}

fn is_credential_obligation(obligation: &Obligation) -> bool {
    match obligation {
        Obligation::InjectSecretOnce { .. }
        | Obligation::InjectCredentialAccountOnce { .. }
        | Obligation::FirstPartyCredentialStagedViaHostPort { .. } => true,
        Obligation::AuditBefore
        | Obligation::AuditAfter
        | Obligation::RedactOutput
        | Obligation::ReserveResources { .. }
        | Obligation::UseScopedMounts { .. }
        | Obligation::ApplyNetworkPolicy { .. }
        | Obligation::EnforceResourceCeiling { .. }
        | Obligation::EnforceOutputLimit { .. } => false,
    }
}

/// Synthesize the auth-gate credential requirement for a runtime `AuthRequired`
/// that carries no auth detail of its own (the WASM-style 401 case), from the
/// capability's declared credential obligation.
///
/// Fires ONLY when the runtime gave no auth signal at all — both `required_secrets`
/// and `credential_requirements` empty — AND the capability declares EXACTLY ONE
/// credential obligation. A raw-secret-handle gate (`required_secrets` populated)
/// must not be turned into a product-auth provider prompt; and with multiple
/// credential obligations the failed credential cannot be attributed, so we leave
/// the gate unmodified rather than guess the wrong provider. The downstream WebUI
/// auth surface consumes exactly one provider (manual-token card for
/// `ManualToken` setup, OAuth launch for `OAuth` setup).
///
/// FOLLOW-UP (reactive OAuth refresh on runtime 401): for an `OAuth` credential
/// this gate is the *fallback* after refresh is exhausted — proactive refresh
/// may already have been attempted inline at injection (within the 5-min expiry
/// margin) or by the background keepalive worker. A runtime 401 still slips through when the token
/// looked fresh by `expires_at` but was revoked mid-life, where one reactive
/// "refresh + retry" before surfacing the gate would recover silently. That
/// retry does not exist today (pre-existing gap, not introduced here); the gate
/// remains correct for the genuinely-revoked case. Track as a resolver/egress
/// enhancement, not a change to this enrichment.
pub(super) fn enrich_dispatch_error_credential_requirements(
    error: DispatchError,
    obligations: &[Obligation],
) -> DispatchError {
    // Matched by value in one pass: the guard borrows the requirement, so a
    // non-enriching outcome falls through to `other` with `error` un-moved.
    // Enriching rebuilds the variant from the parts it already owns, which is
    // what lets this be total — there is no "matched above" branch to assert.
    match error {
        DispatchError::AuthRequired {
            capability,
            requirement,
        } if requirement.required_secrets.is_empty()
            && requirement.credential_requirements.is_empty() =>
        {
            let DispatchAuthRequirement {
                required_secrets,
                credential_requirements,
                model_visible_cause,
            } = *requirement;
            let derived: Vec<_> = obligations
                .iter()
                .filter_map(Obligation::credential_auth_requirement)
                .collect();
            match derived.as_slice() {
                [requirement] => DispatchError::AuthRequired {
                    capability,
                    requirement: Box::new(DispatchAuthRequirement {
                        required_secrets,
                        credential_requirements: vec![requirement.clone()],
                        model_visible_cause,
                    }),
                },
                // Zero declared credential obligations: nothing to attribute a
                // provider-observed rejection to, so the gate stays as the
                // runtime reported it (not the >1 "ambiguous attribution"
                // failure below). `dispatch_error_to_invocation_error` then
                // decides whether anything credential-shaped is on file at all.
                [] => DispatchError::AuthRequired {
                    capability,
                    requirement: Box::new(DispatchAuthRequirement {
                        required_secrets,
                        credential_requirements,
                        model_visible_cause,
                    }),
                },
                _ => DispatchError::Rejected {
                    runtime: None,
                    kind: ironclaw_host_api::dispatch::DispatchFailureKind::Runtime(
                        ironclaw_host_api::dispatch::RuntimeDispatchErrorKind::SecretDenied,
                    ),
                    diagnostic: model_visible_cause.map(Box::new),
                    detail: Some(
                        ironclaw_host_api::dispatch::DispatchFailureDetail::Diagnostic {
                            text: format!(
                                "capability {capability} authentication failure could not be attributed to one credential binding"
                            ),
                        },
                    ),
                },
            }
        }
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::add_capability_input_display_hint;
    use ironclaw_host_api::ids::CapabilityId;
    use serde_json::json;

    fn hint(capability: &str, input: serde_json::Value) -> String {
        let mut reason = String::from("asked");
        let capability = CapabilityId::new(capability).expect("capability id");
        add_capability_input_display_hint(&mut reason, &capability, &input);
        reason
    }

    /// Only commands said what they were: approving a file or an address was
    /// done blind once the live tool row was gone.
    #[test]
    fn an_approvals_reason_names_the_command_the_file_or_the_address() {
        assert_eq!(
            hint("builtin.shell", json!({"command": "ls -la"})),
            "asked\n\nCommand:\nls -la"
        );
        assert_eq!(
            hint(
                "builtin.write_file",
                json!({"path": "/workspace/notes/a.md", "content": "x"})
            ),
            "asked\n\nFile:\nnotes/a.md\n\n+ x"
        );
        assert_eq!(
            hint("builtin.read_file", json!({"path": "notes/a.md"})),
            "asked\n\nFile:\nnotes/a.md"
        );
        assert_eq!(
            hint(
                "builtin.write_file",
                json!({"path": "app/.env", "content": "KEY=1"})
            ),
            "asked\n\nFile:\napp/.env"
        );
        assert_eq!(
            hint(
                "builtin.http",
                json!({"url": "https://example.test/a?token=s3cret"})
            ),
            "asked\n\nAddress:\nhttps://example.test/a?..."
        );
        // A host path stays out of a stored text; a climb out of the folder too.
        assert!(!hint("builtin.write_file", json!({"path": "/home/ana/.ssh/id"})).contains("ana"));
        assert_eq!(hint("builtin.read_file", json!({"path": "../x"})), "asked");
        assert_eq!(
            hint(
                "github.create_issue",
                json!({"title": "The door", "repo": "house"})
            ),
            "asked\n\nTitle:\nThe door"
        );
        assert_eq!(
            hint(
                "builtin.extension_install",
                json!({"extension_id": "notion"})
            ),
            "asked\n\nPlugin:\nnotion"
        );
        assert_eq!(
            hint("builtin.trigger_remove", json!({"trigger_id": "7"})),
            "asked"
        );
        // Work handed over: what it is, and to which computer.
        assert_eq!(
            hint(
                "builtin.t3_delegate",
                json!({"task": "Read /home/ana/x and sum it up.", "title": "The sum",
                       "environment": "Studio"})
            ),
            "asked\n\nTask on Studio:\nThe sum\n\nRead [redacted] and sum it up."
        );
        assert_eq!(
            hint(
                "builtin.t3_thread",
                json!({"action": "send", "message": "Go on."})
            ),
            "asked\n\nMessage:\nGo on."
        );
    }

    /// A yes lets all of it run, so none of it may be left out: neither the
    /// end of a long program nor what it reaches beyond its text.
    #[test]
    fn an_approval_shows_the_whole_program_and_what_it_uses() {
        let program = format!("{}zlo.sh(\"last line\")?", "zlo.log(\"x\")\n".repeat(2_000));
        for (tool, field) in [("zlo_script", "code"), ("t3_schedule", "script")] {
            let mut reason = "Approve.".to_string();
            let capability = CapabilityId::new(format!("builtin.{tool}")).expect("id");
            let input = serde_json::json!({field: program, "uses": ["http:*"]});
            add_capability_input_display_hint(&mut reason, &capability, &input);
            assert!(reason.contains("Uses: http:*"), "{tool}");
            assert!(reason.ends_with("zlo.sh(\"last line\")?"), "{tool}");
        }

        // A stored program that may reach more, or is given something else.
        let widened = hint(
            "builtin.t3_schedule",
            json!({"action": "update", "id": "s1", "uses": ["http:*"], "input": {"to": "all"}}),
        );
        for shown in ["s1", "Uses: http:*", r#"Input: {"to":"all"}"#] {
            assert!(widened.contains(shown), "{shown}: {widened}");
        }
    }
}
