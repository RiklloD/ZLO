//! Strategy trait contracts for the Reborn agent loop.
//!
//! Most strategies receive `&LoopExecutionState` and return an outcome enum
//! that carries the new value of their own slot. Stop handling is split into
//! completed-turn observation, which updates `stop_state`, and terminal
//! decision, which is state-read-only.
//!
//! The decision enums are in-process only (checkpoints store
//! `LoopExecutionState`). Most are `#[non_exhaustive]`; later
//! changes should extend them without forcing consumers to assume the current
//! variants are closed.
//!
//! Pure policy traits with no host or future host consult may stay sync.
//! Gate and recovery traits are async because they can consult host/runtime
//! state such as grant history, auth flow status, route health, or
//! circuit-breaker counters.

mod active_task_compaction;
mod budget;
mod capability;
mod compaction;
mod context;
mod drain;
pub(crate) mod gate;
mod model;
mod progress;
pub(crate) mod recovery;
mod reply_admission;
mod stop;

pub(crate) use active_task_compaction::ActiveTaskPreservingCompactionStrategy;
pub(crate) use budget::{BudgetStrategy, DEFAULT_ITERATION_BACKSTOP, DefaultBudgetStrategy};
pub(crate) use capability::{CapabilityFilter, CapabilityStrategy, DefaultCapabilityStrategy};
#[cfg(test)]
pub(crate) use compaction::DefaultCompactionStrategy;
pub(crate) use compaction::{
    BudgetFractionStrategy, CompactionDecision, CompactionForceStrategy, CompactionStrategy,
};
#[cfg(test)]
pub(crate) use context::ContextPlan;
pub(crate) use context::{
    ContextStrategy, DefaultContextStrategy, invalid_model_output_repair_control_message,
    model_error_observation_control_message, terminal_warning_control_message,
};
pub(crate) use drain::{DefaultInputDrainStrategy, InputDrainStrategy};
pub(crate) use gate::{
    DefaultGateHandlingStrategy, GateHandlingStrategy, GateKind, GateNotSupportedStrategy,
    GateOutcome, GateSummary,
};
pub(crate) use model::{
    DefaultModelStrategy, ModelPreference, ModelStrategy, StructuredResultModelStrategy,
};
pub(crate) use progress::RepeatedOutputProgressStrategy;
pub(crate) use recovery::{
    CapabilityErrorSummary, DefaultRecoveryStrategy, ModelErrorClass, ModelErrorSummary,
    RecoveryOutcome, RecoveryStrategy, RetryAlteration, RetryScope, SanitizedStrategySummary,
    capability_error_to_failure_kind, model_error_to_failure_kind,
};
pub(crate) use reply_admission::{
    DefaultReplyAdmissionStrategy, ReplyAdmissionOutcome, ReplyAdmissionStrategy,
    StructuredOutputReplyAdmissionStrategy,
};
pub(crate) use stop::{
    CapabilityBatchTurnSummary, DefaultStopConditionStrategy, StopConditionStrategy, StopKind,
    StopOutcome, StructuredResultStopStrategy, TurnEndKind, TurnSummary,
};

#[cfg(test)]
mod tests {
    use crate::test_support::test_run_context;

    use super::*;
    use crate::state::{GateStrategyState, LoopExecutionState, RecoveryStrategyState};

    #[test]
    fn strategy_outcomes_compose_through_owned_loop_state_slots() {
        let state = LoopExecutionState::initial_for_run(&test_run_context("strategy-composition"));

        let gate_outcome = GateOutcome::Block {
            gate: GateStrategyState::default(),
        };
        let recovery_outcome = RecoveryOutcome::Retry {
            recovery: RecoveryStrategyState::with_attempts_for(
                crate::state::RecoveryAttemptClass::ModelTransient,
                2,
            ),
            scope: RetryScope::Call,
            alter: Some(RetryAlteration::ShrinkContext),
        };
        let stop_outcome = StopOutcome::Stop {
            kind: StopKind::NoProgressDetected,
        };

        let mut next_state = state.clone();
        if let GateOutcome::Block { gate } = gate_outcome {
            next_state.gate_state = gate;
        }
        if let RecoveryOutcome::Retry { recovery, .. } = recovery_outcome {
            next_state.recovery_state = recovery;
        }
        if let StopOutcome::Stop { kind } = stop_outcome {
            assert_eq!(kind, StopKind::NoProgressDetected);
        }

        let value = serde_json::to_value(&next_state).expect("serialize loop state");
        assert_eq!(
            value["recovery_state"]["attempts_by_class"]["model_transient"],
            2
        );
        assert_eq!(value["stop_state"]["turns_completed"], 0);
        assert_eq!(value["gate_state"], serde_json::json!({}));

        let restored: LoopExecutionState =
            serde_json::from_value(value).expect("deserialize loop state");
        assert_eq!(
            restored.recovery_state,
            RecoveryStrategyState::with_attempts_for(
                crate::state::RecoveryAttemptClass::ModelTransient,
                2,
            )
        );
        assert_eq!(restored.stop_state, Default::default());
        assert_eq!(restored.gate_state, GateStrategyState::default());
    }
}
