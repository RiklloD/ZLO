//! Unattended (trigger-fired) runs never wait on a gate: nobody is present to
//! sign in or approve, so the background-run notifier declines the gate the
//! moment the run parks, through the same approval/auth deny paths a person
//! uses. The decline carries a host-authored reason (fixed sentences plus the
//! validated extension id) that becomes the parked call's model-visible
//! result, so the run ends with a recorded reason instead of parking forever.

use std::sync::Arc;

use ironclaw_host_api::turn::{DenialFeedback, TurnActor};
use ironclaw_turns::{IdempotencyKey, TurnRunState, TurnStatus};

use crate::approval_interaction::{
    ApprovalInteractionDecision, ApprovalInteractionService, ResolveApprovalInteractionRequest,
};
use crate::auth_interaction::{
    AuthInteractionDecision, AuthInteractionService, ResolveAuthInteractionRequest,
};

const APPROVAL_REASON: &str = "This scheduled run needs approval, and nobody is present to \
     approve it, so the step was declined. Run it interactively to approve it.";

/// The services that decline an unattended run's gate. Either may be absent
/// (ingress-only and test graphs); that gate kind then parks and prompts.
#[derive(Clone, Default)]
pub(super) struct UnattendedGateDecline {
    pub(super) approvals: Option<Arc<dyn ApprovalInteractionService>>,
    pub(super) auth: Option<Arc<dyn AuthInteractionService>>,
}

impl UnattendedGateDecline {
    /// Decline the approval or sign-in gate `state` is parked on. `true` when
    /// it was declined (the run is moving again); `false` leaves the normal
    /// prompt path in charge.
    pub(super) async fn decline(&self, creator: &TurnActor, state: &TurnRunState) -> bool {
        let Some(gate_ref) = state.gate_ref.clone() else {
            return false;
        };
        let actor = state.actor.clone().unwrap_or_else(|| creator.clone());
        let Ok(idempotency_key) =
            IdempotencyKey::new(format!("unattended-decline:{}", gate_ref.as_str()))
        else {
            return false;
        };
        let result = match (state.status, &self.approvals, &self.auth) {
            (TurnStatus::BlockedApproval, Some(approvals), _) => approvals
                .resolve(ResolveApprovalInteractionRequest {
                    scope: state.scope.clone(),
                    actor,
                    run_id_hint: Some(state.run_id),
                    gate_ref,
                    decision: ApprovalInteractionDecision::Deny {
                        feedback: reason(APPROVAL_REASON.to_string()),
                    },
                    idempotency_key,
                })
                .await
                .map(drop),
            (TurnStatus::BlockedAuth, _, Some(auth)) => {
                let Some(feedback) = reason(sign_in_reason(state)) else {
                    return false;
                };
                auth.resolve(ResolveAuthInteractionRequest {
                    scope: state.scope.clone(),
                    actor,
                    run_id_hint: Some(state.run_id),
                    gate_ref,
                    decision: AuthInteractionDecision::DenyWithFeedback { feedback },
                    idempotency_key,
                })
                .await
                .map(drop)
            }
            _ => return false,
        };
        match result {
            Ok(()) => true,
            Err(error) => {
                tracing::debug!(
                    run_id = %state.run_id,
                    ?error,
                    "declining an unattended run's gate failed; prompting instead"
                );
                false
            }
        }
    }
}

/// "needs sign-in to <ext>", naming each requesting extension once.
fn sign_in_reason(state: &TurnRunState) -> String {
    let mut extensions: Vec<&str> = Vec::new();
    for requirement in &state.credential_requirements {
        let extension = requirement.requester_extension.as_str();
        if !extensions.contains(&extension) {
            extensions.push(extension);
        }
    }
    let target = if extensions.is_empty() {
        String::new()
    } else {
        format!(" to {}", extensions.join(", "))
    };
    format!(
        "This scheduled run needs sign-in{target}, and nobody is present to sign in, so the \
         step was declined. Reconnect it in Settings → Plugins (Extensions in the browser), then run it again."
    )
}

fn reason(text: String) -> Option<DenialFeedback> {
    DenialFeedback::new(text)
        .inspect_err(|error| tracing::debug!(%error, "unattended decline reason rejected"))
        .ok()
}
