use super::*;

/// An approval, then an auth gate, then the finished call. The re-dispatch after
/// the auth gate must carry the approval's request id and resume token, so the
/// host still matches the one-shot approval lease. `gate_resume` is what the
/// auth gate itself returns; the approval's token wins over it.
async fn auth_resume_after_approval_carries_the_approval(
    gate_resume: Option<CapabilityAuthResume>,
) {
    let approval_request_id = ApprovalRequestId::new();
    let resume_token =
        CapabilityResumeToken::new("resume-token:approval-auth-test").expect("valid token");
    let correlation_id = CorrelationId::new();
    let original_input_ref =
        CapabilityInputRef::new("input:approval-auth-original").expect("valid");
    let auth_gate_ref = LoopGateRef::new("gate:auth-after-approval").expect("valid");
    let completed_ref = LoopResultRef::new("result:auth-after-approval-done").expect("valid");

    let approval_resume = CapabilityApprovalResume {
        approval_request_id,
        resume_token: resume_token.clone(),
        correlation_id,
        input_ref: original_input_ref.clone(),
    };

    let host = MockHost::new(vec![calls_response()]).with_batch_outcomes(vec![
        // Phase 1: approval gate blocks with resume metadata
        ironclaw_host_api::resolution::ResolutionBatch {
            resolutions: vec![
                resolution::approval_required(
                    LoopGateRef::new(format!("gate:approval-{approval_request_id}"))
                        .expect("valid"),
                    "approval required".to_string(),
                    Some(approval_resume.clone()),
                )
                .resolution,
            ],
            stopped_on_suspension: true,
        },
        // Phase 2: auth gate blocks after approval-resume re-dispatch
        ironclaw_host_api::resolution::ResolutionBatch {
            resolutions: vec![
                resolution::auth_required(
                    auth_gate_ref.clone(),
                    Vec::new(),
                    "auth required after approval".to_string(),
                    gate_resume,
                )
                .resolution,
            ],
            stopped_on_suspension: true,
        },
        // Phase 3: auth-resume re-dispatch completes
        ironclaw_host_api::resolution::ResolutionBatch {
            resolutions: vec![resolution::completed(
                completed_ref.clone(),
                "completed after auth resume".to_string(),
                ironclaw_loop_contracts::CapabilityProgress::MadeProgress,
                true,
                0,
                None,
                None,
            )],
            stopped_on_suspension: false,
        },
    ]);
    let executor = CanonicalAgentLoopExecutor;

    // ── Phase 1: model turn → approval gate → Blocked ────────────────────────
    let initial_state = LoopExecutionState::initial_for_run(host.run_context());
    let phase1_exit = executor
        .execute_family(&crate::families::default(), &host, initial_state)
        .await
        .expect("phase 1 must block on approval gate");
    assert!(
        matches!(phase1_exit, LoopExit::Blocked(_)),
        "expected Blocked exit from approval gate; got {phase1_exit:?}"
    );
    assert_eq!(
        host.model_requests().len(),
        1,
        "phase 1 must make exactly one model call"
    );

    // BeforeBlock checkpoint carries pending_approval_resume with the resume token.
    let phase1_bb = final_staged_state_for_kind(&host, LoopCheckpointKind::BeforeBlock);
    let pending_approval = phase1_bb
        .pending_approval_resume
        .as_ref()
        .expect("phase 1 BeforeBlock must carry pending_approval_resume");
    assert_eq!(
        pending_approval.resume_token, resume_token,
        "phase 1 pending_approval_resume.resume_token must match the scripted token"
    );
    assert_eq!(
        pending_approval.approval_request_id, approval_request_id,
        "phase 1 pending_approval_resume.approval_request_id must match"
    );

    // ── Phase 2: approval-resume → auth gate → Blocked ───────────────────────
    let phase2_exit = executor
        .execute_family(&crate::families::default(), &host, phase1_bb)
        .await
        .expect("phase 2 must block on auth gate");
    assert!(
        matches!(phase2_exit, LoopExit::Blocked(_)),
        "expected Blocked exit from auth gate; got {phase2_exit:?}"
    );
    // No new model call — approval-resume re-dispatched before the model.
    assert_eq!(
        host.model_requests().len(),
        1,
        "phase 2 (approval-resume) must not trigger a new model call"
    );

    // BeforeBlock checkpoint for phase 2 carries pending_auth_resume.
    // It must propagate the resume_token and prior_approval from the approval.
    let phase2_bb_states: Vec<_> = host
        .staged_payloads()
        .into_iter()
        .filter(|p| p.kind == LoopCheckpointKind::BeforeBlock)
        .map(|p| {
            LoopExecutionState::from_checkpoint_payload(&p.payload, CheckpointKind::BeforeBlock)
                .expect("phase 2 BeforeBlock payload")
        })
        .collect();
    assert!(
        phase2_bb_states.len() >= 2,
        "expected at least two BeforeBlock checkpoints (phase 1 + phase 2)"
    );
    let phase2_bb = phase2_bb_states.last().expect("at least one").clone();
    let pending_auth = phase2_bb
        .pending_auth_resume
        .as_ref()
        .expect("phase 2 BeforeBlock must carry pending_auth_resume");
    assert_eq!(
        pending_auth.resume_token,
        Some(resume_token.clone()),
        "pending_auth_resume.resume_token must carry the approval resume token"
    );
    let pending_auth_pa = pending_auth
        .prior_approval
        .as_ref()
        .expect("pending_auth_resume.prior_approval must be set when approval preceded auth");
    assert_eq!(
        pending_auth_pa.approval_request_id, approval_request_id,
        "pending_auth_resume.prior_approval.approval_request_id must match the approval request"
    );
    assert!(
        phase2_bb.pending_approval_resume.is_none(),
        "phase 2 auth gate must fold prior approval into pending_auth_resume and clear pending_approval_resume"
    );

    // ── Phase 3: auth-resume → Completed ─────────────────────────────────────
    let phase3_exit = executor
        .execute_family(&crate::families::default(), &host, phase2_bb)
        .await
        .expect("phase 3 must complete after auth resume");
    assert!(
        matches!(phase3_exit, LoopExit::Completed(_)),
        "expected Completed exit after auth resume; got {phase3_exit:?}"
    );
    // Still no additional model call.
    assert_eq!(
        host.model_requests().len(),
        1,
        "phase 3 (auth-resume) must not trigger a new model call"
    );

    // Three total batch invocations: phase 1 (approval block) + phase 2 (auth
    // block) + phase 3 (completed).
    let batch_invocations = host.batch_invocations();
    assert_eq!(
        batch_invocations.len(),
        3,
        "expected three batch invocations (phase 1 approval + phase 2 auth + phase 3 complete)"
    );

    // Phase 1 invocation: plain, no approval_resume and no auth_resume.
    assert_eq!(
        batch_invocations[0].invocations[0].approval_resume, None,
        "phase 1 invocation must not carry approval_resume (set on the outcome, not the request)"
    );
    assert_eq!(
        batch_invocations[0].invocations[0].auth_resume, None,
        "phase 1 invocation must not carry auth_resume"
    );

    // Phase 2 invocation: this is the approval-resume re-dispatch.
    // approval_resume is set; auth_resume is not (auth hasn't happened yet).
    assert_eq!(
        batch_invocations[1].invocations[0].auth_resume, None,
        "phase 2 (approval-resume) invocation must not carry auth_resume"
    );

    // Phase 3 invocation: this is the auth-resume re-dispatch.
    // auth_resume must be set and carry the original resume_token + prior_approval.
    let phase3_auth_resume = batch_invocations[2].invocations[0]
        .auth_resume
        .as_ref()
        .expect("phase 3 (auth-resume) invocation must carry auth_resume");
    assert_eq!(
        phase3_auth_resume.resume_token.as_ref(),
        Some(&resume_token),
        "auth_resume.resume_token must match the original approval resume token"
    );
    let phase3_pa = phase3_auth_resume
        .prior_approval
        .as_ref()
        .expect("phase 3 auth_resume.prior_approval must be set");
    assert_eq!(
        phase3_pa.approval_request_id, approval_request_id,
        "auth_resume.prior_approval.approval_request_id must match the original approval request id"
    );
    // correlation_id is observability-only: it is regenerated when the
    // approval is rebuilt from the gate ref, so it is not compared here.

    // Final state: pending_auth_resume cleared and result recorded.
    let final_state = final_staged_state(&host);
    assert!(
        final_state.pending_auth_resume.is_none(),
        "pending_auth_resume must be cleared after successful auth-resume re-dispatch"
    );
    assert_eq!(
        final_state.result_refs,
        vec![completed_ref],
        "completed result ref must be recorded"
    );
}

#[tokio::test]
async fn auth_resume_after_approval_carries_resume_token_and_approval_request_id() {
    auth_resume_after_approval_carries_the_approval(None).await;
}

#[tokio::test]
async fn auth_resume_after_approval_carries_prior_approval_identity() {
    auth_resume_after_approval_carries_the_approval(Some(CapabilityAuthResume {
        gate_ref: LoopGateRef::new("gate:auth-own-token").expect("valid"),
        resume_token: Some(CapabilityResumeToken::new("resume-token:auth-gate").expect("valid")),
        disposition: None,
        prior_approval: None,
    }))
    .await;
}

#[tokio::test]
async fn auth_resume_slot_targets_matching_activity_not_first_capability_match() {
    // Two calls can share one capability id. The resume slot belongs only to
    // the parked activity and must not be attached to, or cleared by, an
    // ordinary sibling that happens to use the same capability.
    //
    // Drive CapabilityStage directly because the prompt stage normally emits
    // the one parked resume call by itself.
    let approval_request_id = ApprovalRequestId::new();
    let resume_token =
        CapabilityResumeToken::new("resume-token:batch-dup-guard").expect("valid token");
    let correlation_id = CorrelationId::new();
    let input_ref = CapabilityInputRef::new("input:batch-dup-guard").expect("valid");

    // The ordinary sibling completes first; the resumed sibling then returns a
    // retry-fated backend failure. Clearing by capability id would erase the
    // resume origin and incorrectly dispatch a replacement call.
    let host = MockHost::new(Vec::new()).with_batch_outcomes(vec![
        ironclaw_host_api::resolution::ResolutionBatch {
            resolutions: vec![
                resolution::completed(
                    LoopResultRef::new("result:first").expect("valid"),
                    "first done".to_string(),
                    ironclaw_loop_contracts::CapabilityProgress::MadeProgress,
                    false,
                    0,
                    None,
                    None,
                ),
                resolution::failed(
                    FailureKind::Backend,
                    "resumed sibling failed".to_string(),
                    diagnostic_failure_detail("resumed sibling failed"),
                ),
            ],
            stopped_on_suspension: false,
        },
    ]);

    let family = crate::families::default();
    let ctx = StageContext {
        planner: family.planner(),
        host: &host,
    };

    // State with pending_auth_resume set — capability_id() matches both calls below.
    let mut state = LoopExecutionState::initial_for_run(host.run_context());
    state.pending_auth_resume = Some(PendingAuthResume {
        gate_ref: LoopGateRef::new("gate:batch-dup-auth").expect("valid"),
        capability_id: capability_id(),
        surface_version: surface_version(),
        input_ref: input_ref.clone(),
        effective_capability_ids: vec![],
        provider_replay: None,
        resume_token: Some(resume_token.clone()),
        activity_id: CapabilityActivityId::new(),
        prior_approval: Some(crate::state::AuthResumeApprovalIdentity {
            approval_request_id,
            correlation_id,
        }),
        disposition: None,
    });

    // Two calls to the same capability_id — extracted from the two_calls_response fixture.
    let calls = match two_calls_response().output {
        ParentLoopOutput::CapabilityCalls(calls) => calls,
        ParentLoopOutput::AssistantReply(_) => panic!("expected calls fixture"),
    };
    state
        .pending_auth_resume
        .as_mut()
        .expect("seeded auth resume")
        .activity_id = calls[1].activity_id;

    let surface = ironclaw_loop_contracts::LoopCapabilityPort::visible_capabilities(
        &host,
        VisibleCapabilityRequest,
    )
    .await
    .expect("visible surface");

    let step = CapabilityStage
        .process(
            ctx,
            CapabilityInput {
                speculative_reads: Default::default(),
                state,
                surface,
                calls,
            },
        )
        .await
        .expect("capability stage");

    let final_state = match step {
        TurnCompletedStep::Continue { state, .. } => state,
        TurnCompletedStep::Exit(exit) => {
            panic!("expected Continue from CapabilityStage; got Exit({exit:?})")
        }
    };
    assert!(
        final_state.pending_auth_resume.is_none(),
        "pending_auth_resume must be consumed after the auth-resume slot is dispatched"
    );

    let batch_invocations = host.batch_invocations();
    assert_eq!(
        batch_invocations.len(),
        1,
        "expected exactly one batch invocation"
    );
    let invocations = &batch_invocations[0].invocations;
    assert_eq!(invocations.len(), 2, "batch must have two calls");

    assert_eq!(
        invocations[0].auth_resume, None,
        "the ordinary first call must not consume a sibling activity's resume slot"
    );

    let second_auth = invocations[1]
        .auth_resume
        .as_ref()
        .expect("the matching second activity must carry auth_resume");
    assert_eq!(
        second_auth.resume_token.as_ref(),
        Some(&resume_token),
        "second call auth_resume.resume_token must match"
    );
    let second_prior_approval = second_auth
        .prior_approval
        .as_ref()
        .expect("second call auth_resume.prior_approval must be set");
    assert_eq!(
        second_prior_approval.approval_request_id, approval_request_id,
        "second call auth_resume.prior_approval.approval_request_id must match"
    );
    assert!(
        host.single_invocations().is_empty(),
        "the resumed sibling failure must remain resume-origin and suppress retry"
    );
}

#[tokio::test]
async fn truncated_batch_gate_preserves_unlaunched_sibling_auth_resume() {
    // Distinct from the full-batch case above: the host reports only the first
    // call's gate, so the second same-capability activity has not run yet.
    // Staging that first gate must not overwrite the second activity's parked
    // auth token.
    let resume_token =
        CapabilityResumeToken::new("resume-token:truncated-sibling").expect("valid token");
    let gate_ref = LoopGateRef::new("gate:truncated-prefix-auth").expect("valid gate ref");
    let host = MockHost::new(Vec::new()).with_batch_outcomes(vec![
        ironclaw_host_api::resolution::ResolutionBatch {
            resolutions: vec![
                resolution::auth_required(
                    gate_ref,
                    Vec::new(),
                    "prefix needs auth".to_string(),
                    None,
                )
                .resolution,
            ],
            stopped_on_suspension: true,
        },
    ]);
    let family = crate::families::default();
    let ctx = StageContext {
        planner: family.planner(),
        host: &host,
    };
    let calls = match two_calls_response().output {
        ParentLoopOutput::CapabilityCalls(calls) => calls,
        ParentLoopOutput::AssistantReply(_) => panic!("expected calls fixture"),
    };
    let parked_activity_id = calls[1].activity_id;
    let mut state = LoopExecutionState::initial_for_run(host.run_context());
    state.pending_auth_resume = Some(PendingAuthResume {
        gate_ref: LoopGateRef::new("gate:parked-sibling-auth").expect("valid gate ref"),
        capability_id: capability_id(),
        surface_version: surface_version(),
        input_ref: CapabilityInputRef::new("input:parked-sibling-auth").expect("valid input"),
        effective_capability_ids: Vec::new(),
        provider_replay: None,
        resume_token: Some(resume_token.clone()),
        activity_id: parked_activity_id,
        prior_approval: None,
        disposition: None,
    });
    let surface = ironclaw_loop_contracts::LoopCapabilityPort::visible_capabilities(
        &host,
        VisibleCapabilityRequest,
    )
    .await
    .expect("visible surface");

    let step = CapabilityStage
        .process(
            ctx,
            CapabilityInput {
                speculative_reads: Default::default(),
                state,
                surface,
                calls,
            },
        )
        .await
        .expect("capability stage");
    let TurnCompletedStep::Continue { state, .. } = step else {
        panic!("the prefix gate must become model-visible without replacing the parked slot");
    };
    let surviving = state
        .pending_auth_resume
        .as_ref()
        .expect("unlaunched sibling resume must survive");
    assert_eq!(surviving.activity_id, parked_activity_id);
    assert_eq!(surviving.resume_token.as_ref(), Some(&resume_token));

    let invocations = host.batch_invocations();
    assert_eq!(invocations.len(), 1);
    assert_eq!(invocations[0].invocations.len(), 2);
    assert_eq!(invocations[0].invocations[0].auth_resume, None);
    assert_eq!(
        invocations[0].invocations[1]
            .auth_resume
            .as_ref()
            .and_then(|resume| resume.resume_token.as_ref()),
        Some(&resume_token)
    );
}

/// Blocks a run on `gate`, then answers its resume with a transient `Backend`
/// failure. The failure must reach the model as a tool error: a retry would
/// drop the resume context and end the run. Returns the state the run blocked in.
async fn backend_failure_on_resume_reaches_the_model(
    gate: ironclaw_host_api::resolution::Resolution,
) -> LoopExecutionState {
    let batch =
        |resolution, stopped_on_suspension| ironclaw_host_api::resolution::ResolutionBatch {
            resolutions: vec![resolution],
            stopped_on_suspension,
        };
    let error = "transient backend error during resume";
    // No single outcomes are scripted, so a retry would fail the run.
    let host = MockHost::new(vec![calls_response(), reply_response()]).with_batch_outcomes(vec![
        batch(gate, true),
        batch(
            resolution::failed(
                FailureKind::Backend,
                error.to_string(),
                diagnostic_failure_detail(error),
            ),
            false,
        ),
    ]);
    let executor = CanonicalAgentLoopExecutor;

    let initial_state = LoopExecutionState::initial_for_run(host.run_context());
    let exit = executor
        .execute_family(&crate::families::default(), &host, initial_state)
        .await
        .expect("the run must block on the gate");
    assert!(matches!(exit, LoopExit::Blocked(_)), "got {exit:?}");
    let blocked = final_staged_state_for_kind(&host, LoopCheckpointKind::BeforeBlock);

    let exit = executor
        .execute_family(&crate::families::default(), &host, blocked.clone())
        .await
        .expect("a backend failure on resume must not end the run");
    assert!(matches!(exit, LoopExit::Completed(_)), "got {exit:?}");
    assert!(
        host.single_invocations().is_empty(),
        "a retry could run the side effect twice"
    );
    assert_eq!(
        host.progress_events()
            .into_iter()
            .filter(|event| matches!(
                event,
                LoopProgressEvent::FailureRecovered {
                    sequence: 1,
                    stage: LoopRecoveryStage::Capability,
                    class: LoopRecoveryClass::Capability(FailureKind::Backend),
                    disposition: LoopRecoveryDisposition::ModelVisible,
                }
            ))
            .count(),
        1,
    );
    blocked
}

#[tokio::test]
async fn resume_origin_backend_failure_does_not_die_as_scope_mismatch() {
    let request_id = ApprovalRequestId::new();
    let blocked = backend_failure_on_resume_reaches_the_model(
        resolution::approval_required(
            LoopGateRef::new(format!("gate:approval-{request_id}")).expect("valid"),
            "needs approval".to_string(),
            Some(CapabilityApprovalResume {
                approval_request_id: request_id,
                resume_token: CapabilityResumeToken::new("resume-token:sm-test").expect("valid"),
                correlation_id: CorrelationId::new(),
                input_ref: CapabilityInputRef::new("input:run-original:sm").expect("valid"),
            }),
        )
        .resolution,
    )
    .await;
    let pending = blocked.pending_approval_resume.expect("pending approval");
    assert_eq!(pending.approval_request_id, request_id);
}

#[tokio::test]
async fn auth_resume_origin_backend_failure_does_not_die_as_scope_mismatch() {
    let blocked = backend_failure_on_resume_reaches_the_model(
        resolution::auth_required(
            LoopGateRef::new("gate:auth-sm-test").expect("valid"),
            Vec::new(),
            "needs auth".to_string(),
            None,
        )
        .resolution,
    )
    .await;
    let pending = blocked.pending_auth_resume.expect("pending auth");
    assert_eq!(pending.capability_id, capability_id());
}
