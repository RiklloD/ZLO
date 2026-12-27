//! `GateHandlingStrategy` — decides what to do when a capability invocation
//! returns a gate (approval, auth, resource, or await-dependent-run).
//!
//! Mutates `gate_state` (e.g. record gate fingerprints for resume).
//! Async because future strategies may consult host state for grant-history
//! or auth-flow lookups.
//!
//! Sanitization at the host port boundary means strategies never see raw
//! input, secrets, or auth state.

use async_trait::async_trait;
use ironclaw_host_api::turn::LoopGateRef;
use ironclaw_loop_contracts::LoopFailureKind;

use crate::state::{GateStrategyState, LoopExecutionState};

/// Decides what to do when a capability invocation comes back with a gate.
///
/// `&self` only — strategies are value-immutable. The new `gate_state`
/// slot value is carried in the returned [`GateOutcome`]; the executor
/// swaps it into the next whole state.
#[async_trait]
pub(crate) trait GateHandlingStrategy: Send + Sync {
    async fn handle(&self, state: &LoopExecutionState, gate: &GateSummary) -> GateOutcome;
}

/// Reference baseline `GateHandlingStrategy`: always `Block`.
///
/// The executor checkpoints (`BeforeBlock`) and returns
/// `LoopExit::Blocked`. Loop families that want skip-and-continue or abort
/// semantics swap this strategy.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct DefaultGateHandlingStrategy;

#[async_trait]
impl GateHandlingStrategy for DefaultGateHandlingStrategy {
    async fn handle(&self, state: &LoopExecutionState, _gate: &GateSummary) -> GateOutcome {
        GateOutcome::Block {
            gate: state.gate_state.clone(),
        }
    }
}

/// Gate handling for unbound run profiles (unbound-turn design §4.6):
/// unbound surfaces are non-gating, so an approval, auth, resource, or
/// dependent-run gate that fires anyway — policy drift, auth expiry mid-run —
/// fails the run with the typed `gate_not_supported` outcome instead of
/// parking it with no surface to resolve on. The ONE deliberate exemption is
/// the ExternalTool gate: its resolver is the submitting client itself, so it
/// parks exactly like the default strategy.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct GateNotSupportedStrategy;

#[async_trait]
impl GateHandlingStrategy for GateNotSupportedStrategy {
    async fn handle(&self, state: &LoopExecutionState, gate: &GateSummary) -> GateOutcome {
        match gate.kind {
            GateKind::ExternalTool => GateOutcome::Block {
                gate: state.gate_state.clone(),
            },
            GateKind::Approval
            | GateKind::Auth
            | GateKind::Resource
            | GateKind::AwaitDependentRun => GateOutcome::Abort {
                gate: state.gate_state.clone(),
                failure_kind: LoopFailureKind::GateNotSupported,
            },
        }
    }
}

/// Loop-side projection of a host capability gate — kind + opaque ref only.
/// The strategy never sees raw input, secrets, or auth state (per
/// `contracts/turns-agent-loop.md` §6 + `contracts/lightweight-agent-loop.md`
/// §8).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct GateSummary {
    pub(crate) kind: GateKind,
    pub(crate) gate_ref: LoopGateRef,
}

/// Wire-stable gate classification. Snake_case names are part of the public
/// contract — they appear in checkpoints and observability events.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum GateKind {
    Approval,
    Auth,
    Resource,
    AwaitDependentRun,
    ExternalTool,
}

/// Strategy decision for a gate, plus the new `gate_state` slot value.
///
/// Variants:
/// - `Block` — the executor checkpoints (`BeforeBlock`) and returns
///   `LoopExit::Blocked`. The standard production path.
/// - `SkipAndContinue` — drop this call's result entirely and proceed with
///   the rest of the batch. This outcome is valid only for `Auth` and
///   `Resource` gates. For `Approval`, `AwaitDependentRun`, and `ExternalTool`
///   gates, the executor enforces the contract by converting it to `Abort`
///   with `LoopFailureKind::DriverBug`.
/// - `Abort` — return `LoopExit::Failed { reason_kind: failure_kind }`.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case", tag = "outcome")]
pub(crate) enum GateOutcome {
    Block {
        gate: GateStrategyState,
    },
    SkipAndContinue {
        gate: GateStrategyState,
    },
    Abort {
        gate: GateStrategyState,
        failure_kind: LoopFailureKind,
    },
}

impl GateOutcome {
    /// Validate the outcome against the originating gate kind before an
    /// executor honors it.
    pub(crate) fn validate_for_gate_kind(&self, kind: GateKind) -> Result<(), LoopFailureKind> {
        match (kind, self) {
            (GateKind::Approval, GateOutcome::SkipAndContinue { .. })
            | (GateKind::AwaitDependentRun, GateOutcome::SkipAndContinue { .. })
            | (GateKind::ExternalTool, GateOutcome::SkipAndContinue { .. }) => {
                Err(LoopFailureKind::DriverBug)
            }
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::test_support::test_run_context;

    use super::*;
    use crate::state::LoopExecutionState;

    fn sample_gate() -> GateStrategyState {
        GateStrategyState::default()
    }

    #[test]
    fn gate_kind_round_trips_snake_case() {
        for (variant, wire) in [
            (GateKind::Approval, "approval"),
            (GateKind::Auth, "auth"),
            (GateKind::Resource, "resource"),
            (GateKind::AwaitDependentRun, "await_dependent_run"),
            (GateKind::ExternalTool, "external_tool"),
        ] {
            let value = serde_json::to_value(variant).expect("serialize");
            assert_eq!(value, serde_json::json!(wire));
            let restored: GateKind = serde_json::from_value(value).expect("deserialize");
            assert_eq!(restored, variant);
        }
    }

    #[test]
    fn gate_summary_round_trips() {
        for kind in [
            GateKind::Approval,
            GateKind::Auth,
            GateKind::Resource,
            GateKind::AwaitDependentRun,
            GateKind::ExternalTool,
        ] {
            let summary = GateSummary {
                kind,
                gate_ref: LoopGateRef::new("gate:approval-demo").expect("valid"),
            };
            let value = serde_json::to_value(&summary).expect("serialize");
            let restored: GateSummary = serde_json::from_value(value).expect("deserialize");
            assert_eq!(restored, summary);
        }
    }

    #[test]
    fn gate_outcome_block_carries_gate_slot() {
        let outcome = GateOutcome::Block {
            gate: sample_gate(),
        };
        let value = serde_json::to_value(&outcome).expect("serialize");
        assert_eq!(value["gate"], serde_json::json!({}));
        let restored: GateOutcome = serde_json::from_value(value).expect("deserialize");
        assert_eq!(restored, outcome);
        // Field is named `gate` and is the strategy slot type.
        match restored {
            GateOutcome::Block { gate } => assert_eq!(gate, sample_gate()),
            other => panic!("unexpected variant: {other:?}"),
        }
    }

    #[test]
    fn gate_outcome_skip_and_continue_carries_gate_slot() {
        let outcome = GateOutcome::SkipAndContinue {
            gate: sample_gate(),
        };
        let value = serde_json::to_value(&outcome).expect("serialize");
        assert_eq!(value["gate"], serde_json::json!({}));
        let restored: GateOutcome = serde_json::from_value(value).expect("deserialize");
        assert_eq!(restored, outcome);
        match restored {
            GateOutcome::SkipAndContinue { gate } => assert_eq!(gate, sample_gate()),
            other => panic!("unexpected variant: {other:?}"),
        }
    }

    #[test]
    fn gate_outcome_abort_carries_gate_slot_and_failure_kind() {
        let outcome = GateOutcome::Abort {
            gate: sample_gate(),
            failure_kind: LoopFailureKind::PolicyDenied,
        };
        let value = serde_json::to_value(&outcome).expect("serialize");
        assert_eq!(value["gate"], serde_json::json!({}));
        let restored: GateOutcome = serde_json::from_value(value).expect("deserialize");
        assert_eq!(restored, outcome);
        match restored {
            GateOutcome::Abort { gate, failure_kind } => {
                assert_eq!(gate, sample_gate());
                assert_eq!(failure_kind, LoopFailureKind::PolicyDenied);
            }
            other => panic!("unexpected variant: {other:?}"),
        }
    }

    #[test]
    fn gate_rejects_skip_and_continue_outcome() {
        for (case, input) in [
            ("approval", GateKind::Approval),
            ("await dependent run", GateKind::AwaitDependentRun),
            ("external tool", GateKind::ExternalTool),
        ] {
            let outcome = GateOutcome::SkipAndContinue {
                gate: sample_gate(),
            };
            assert_eq!(
                outcome.validate_for_gate_kind(input),
                Err(LoopFailureKind::DriverBug),
                "{case}"
            );
        }
    }

    #[test]
    fn auth_and_resource_gates_allow_skip_and_continue_outcome() {
        let outcome = GateOutcome::SkipAndContinue {
            gate: sample_gate(),
        };
        assert_eq!(outcome.validate_for_gate_kind(GateKind::Auth), Ok(()));
        assert_eq!(outcome.validate_for_gate_kind(GateKind::Resource), Ok(()));
    }

    #[tokio::test]
    async fn default_gate_handling_strategy_blocks_for_every_kind() {
        let strategy = DefaultGateHandlingStrategy;
        let mut state = LoopExecutionState::initial_for_run(&test_run_context("default-gate"));
        state.gate_state = sample_gate();

        for kind in [
            GateKind::Approval,
            GateKind::Auth,
            GateKind::Resource,
            GateKind::AwaitDependentRun,
            GateKind::ExternalTool,
        ] {
            let summary = GateSummary {
                kind,
                gate_ref: LoopGateRef::new("gate:default-test").expect("valid"),
            };
            match strategy.handle(&state, &summary).await {
                GateOutcome::Block { gate } => assert_eq!(gate, sample_gate()),
                other => panic!("expected Block for {kind:?}, got {other:?}"),
            }
        }
    }

    #[tokio::test]
    async fn unbound_gate_handling_fails_gates_typed_except_external_tool() {
        let strategy = GateNotSupportedStrategy;
        let mut state = LoopExecutionState::initial_for_run(&test_run_context("default-gate"));
        state.gate_state = sample_gate();

        for kind in [
            GateKind::Approval,
            GateKind::Auth,
            GateKind::Resource,
            GateKind::AwaitDependentRun,
        ] {
            let summary = GateSummary {
                kind,
                gate_ref: LoopGateRef::new("gate:unbound-test").expect("valid"),
            };
            match strategy.handle(&state, &summary).await {
                GateOutcome::Abort { failure_kind, .. } => {
                    assert_eq!(failure_kind, LoopFailureKind::GateNotSupported);
                }
                other => panic!("expected typed abort for {kind:?}, got {other:?}"),
            }
        }

        let external = GateSummary {
            kind: GateKind::ExternalTool,
            gate_ref: LoopGateRef::new("gate:unbound-external").expect("valid"),
        };
        assert!(
            matches!(
                strategy.handle(&state, &external).await,
                GateOutcome::Block { .. }
            ),
            "the external-tool gate parks: its resolver is the submitting client"
        );
    }
}
