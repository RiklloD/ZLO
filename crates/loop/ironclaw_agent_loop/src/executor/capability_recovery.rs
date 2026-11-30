use std::{future::Future, pin::Pin};

use ironclaw_loop_contracts::{CapabilityCallCandidate, LoopFailureKind};

use super::capabilities::{CapabilityStage, OutcomeStep};
use super::capability_outcomes::{SelectedParallelTerminal, finish_selected_parallel_terminal};
use super::{
    AgentLoopExecutorError, FailedExitDetails, StageContext, TurnCompletedStep,
    append_capability_safe_summary_ref, attach_failure_explanation, cancelled_exit_with_reason,
    failed_exit,
};
use crate::state::LoopExecutionState;

impl CapabilityStage {
    pub(super) async fn fail_unsupported_process_wait(
        &self,
        ctx: StageContext<'_>,
        mut state: LoopExecutionState,
        call: &CapabilityCallCandidate,
        _process_ref: &ironclaw_loop_contracts::LoopProcessRef,
    ) -> Result<OutcomeStep, AgentLoopExecutorError> {
        append_capability_safe_summary_ref(
            ctx.host,
            &mut state,
            call,
            "capability process wait is not supported".to_string(),
        )
        .await?;
        let explanation_message_ref =
            attach_failure_explanation(ctx, &mut state, LoopFailureKind::CapabilityProtocolError)
                .await?;
        let exit = failed_exit(
            ctx.host,
            state.clone(),
            LoopFailureKind::CapabilityProtocolError,
            None,
            FailedExitDetails {
                safe_summary: None,
                explanation_message_ref,
            },
        )?;
        Ok(OutcomeStep::Exit {
            exit,
            state: Some(Box::new(state)),
        })
    }

    pub(super) fn cancelled_for_batch_drain(
        &self,
        ctx: StageContext<'_>,
        state: LoopExecutionState,
    ) -> Result<OutcomeStep, AgentLoopExecutorError> {
        self.cancelled_for_batch_drain_with_reason(
            ctx,
            state,
            ironclaw_loop_contracts::LoopCancelledReasonKind::HostCancellation,
        )
    }

    /// Stop arrived while a batch was in flight and the batch was dropped.
    /// Every launched call gets a model-visible "stopped" result so the
    /// transcript keeps each provider tool call paired for the next turn,
    /// then the run exits cancelled through the normal Final checkpoint.
    // Stack depth: returns a heap future (see `ExecutorStage` docs in
    // `executor/pipeline.rs`). Unboxed: 13.3 KB; 2 slots in `CapabilityStage::process`.
    pub(super) fn stopped_mid_batch(
        &self,
        ctx: StageContext<'_>,
        mut state: LoopExecutionState,
        calls: &[CapabilityCallCandidate],
    ) -> Pin<Box<impl Future<Output = Result<TurnCompletedStep, AgentLoopExecutorError>>>> {
        Box::pin(async move {
            // Count the whole window as launched: we cannot know how far the
            // dropped batch got, and over-counting is the fail-safe direction.
            if !state
                .budget_ledger
                .settle_invocation_reservation(calls.len(), calls.len())
            {
                return Err(AgentLoopExecutorError::PlannerContract {
                    detail: "stopped capability batch cannot settle its budget reservation",
                });
            }
            for call in calls {
                append_capability_safe_summary_ref(
                    ctx.host,
                    &mut state,
                    call,
                    "capability stopped by the user before it finished".to_string(),
                )
                .await?;
            }
            let exit = cancelled_exit_with_reason(
                ctx.host,
                state.clone(),
                ironclaw_loop_contracts::LoopCancelledReasonKind::HostCancellation,
                None,
            )?;
            finish_selected_parallel_terminal(ctx, state, SelectedParallelTerminal::Loop(exit))
                .await
        })
    }

    /// A user steer arrived while a pure read-only capability batch was in
    /// flight and the batch was dropped. Record a paired model-visible skipped
    /// result for each call so the next iteration immediately drains the steer
    /// with valid `tool_use` / `tool_result` history.
    pub(super) fn steered_mid_batch(
        &self,
        ctx: StageContext<'_>,
        mut state: LoopExecutionState,
        calls: &[CapabilityCallCandidate],
        result_refs_start: usize,
        capability_batch: crate::strategies::CapabilityBatchTurnSummary,
    ) -> Pin<Box<impl Future<Output = Result<TurnCompletedStep, AgentLoopExecutorError>>>> {
        Box::pin(async move {
            if !state
                .budget_ledger
                .settle_invocation_reservation(calls.len(), calls.len())
            {
                return Err(AgentLoopExecutorError::PlannerContract {
                    detail: "steered capability batch cannot settle its budget reservation",
                });
            }
            for call in calls {
                append_capability_safe_summary_ref(
                    ctx.host,
                    &mut state,
                    call,
                    "capability skipped because the user sent a new steering message".to_string(),
                )
                .await?;
            }
            self.completed_turn(ctx, state, result_refs_start, capability_batch)
                .await
        })
    }

    pub(super) fn cancelled_for_batch_drain_with_reason(
        &self,
        ctx: StageContext<'_>,
        state: LoopExecutionState,
        reason_kind: ironclaw_loop_contracts::LoopCancelledReasonKind,
    ) -> Result<OutcomeStep, AgentLoopExecutorError> {
        // The unified batch drain merges every launched sibling before writing
        // the one authoritative Final checkpoint.
        let exit = cancelled_exit_with_reason(ctx.host, state.clone(), reason_kind, None)?;
        Ok(OutcomeStep::Exit {
            exit,
            state: Some(Box::new(state)),
        })
    }
}
