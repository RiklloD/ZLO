//! Sign-in challenges only for a gate the run is still parked on.
//!
//! A sign-in challenge is materialized on demand when a blocked-auth prompt
//! renders (the OAuth gate driver creates the durable flow under its setup
//! lock). A message sent to the parked run denies that gate concurrently
//! (`steering` → [`super::AuthInteractionService`]). When the gate is denied
//! before the flow lands, nothing on the deny side can see the flow, so this
//! decorator re-reads the run AFTER the challenge exists: a run no longer
//! parked on that exact gate gets no link, and the stray flow is cancelled.
//! Together with the deny side's post-resume sweep this closes the race in
//! both orders — whichever of the two stores observes the other's write
//! first cleans up.

use std::sync::Arc;

use async_trait::async_trait;
use ironclaw_auth::AuthProductError;
use ironclaw_auth::product_prompt::{
    AuthChallengeProvider, AuthChallengeView, BlockedAuthFlowCanceller,
};
use ironclaw_host_api::decision::RuntimeCredentialAuthRequirement;
use ironclaw_host_api::ids::UserId;
use ironclaw_turns::{
    GetRunStateRequest, TurnCoordinator, TurnRunId, TurnRunState, TurnScope, TurnStatus,
};

/// See the module docs.
pub struct ParkedGateAuthChallenges {
    inner: Arc<dyn AuthChallengeProvider>,
    turn_coordinator: Arc<dyn TurnCoordinator>,
    flows: Option<Arc<dyn BlockedAuthFlowCanceller>>,
}

impl ParkedGateAuthChallenges {
    /// `flows` cancels a flow that landed for a gate the run already left;
    /// without it the stray flow simply expires (the link is still withheld).
    pub fn new(
        inner: Arc<dyn AuthChallengeProvider>,
        turn_coordinator: Arc<dyn TurnCoordinator>,
        flows: Option<Arc<dyn BlockedAuthFlowCanceller>>,
    ) -> Self {
        Self {
            inner,
            turn_coordinator,
            flows,
        }
    }
}

#[async_trait]
impl AuthChallengeProvider for ParkedGateAuthChallenges {
    async fn challenge_for_gate(
        &self,
        scope: &TurnScope,
        owner_user_id: &UserId,
        run_id: TurnRunId,
        gate_ref: &str,
        credential_requirements: &[RuntimeCredentialAuthRequirement],
    ) -> Result<Option<AuthChallengeView>, AuthProductError> {
        let Some(view) = self
            .inner
            .challenge_for_gate(
                scope,
                owner_user_id,
                run_id,
                gate_ref,
                credential_requirements,
            )
            .await?
        else {
            return Ok(None);
        };
        // Re-read the run AFTER the challenge (and any flow behind it)
        // exists; a snapshot taken before would miss a deny that resumed the
        // run meanwhile.
        let state = match self
            .turn_coordinator
            .get_run_state(GetRunStateRequest {
                scope: scope.clone(),
                run_id,
            })
            .await
        {
            Ok(state) => state,
            Err(error) => {
                // Cannot prove the gate closed: keep the challenge rather
                // than withholding a live sign-in on a transient read error.
                tracing::debug!(
                    %error,
                    %run_id,
                    "run state read after materializing a sign-in failed; keeping the challenge"
                );
                return Ok(Some(view));
            }
        };
        if parked_on_gate(&state, gate_ref) {
            return Ok(Some(view));
        }
        tracing::debug!(
            %run_id,
            status = ?state.status,
            "withholding a sign-in challenge for a gate the run already left"
        );
        if let Some(flows) = &self.flows
            && let Err(error) = flows
                .cancel_blocked_auth_flow(scope, owner_user_id, run_id, gate_ref)
                .await
        {
            tracing::debug!(
                %error,
                %run_id,
                "cancelling the sign-in flow of a gate the run already left failed"
            );
        }
        Ok(None)
    }
}

/// The run waits on exactly this auth gate.
fn parked_on_gate(state: &TurnRunState, gate_ref: &str) -> bool {
    state.status == TurnStatus::BlockedAuth
        && state
            .gate_ref
            .as_ref()
            .is_some_and(|parked| parked.as_str() == gate_ref)
}
