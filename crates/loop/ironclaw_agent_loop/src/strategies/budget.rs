//! Budget strategy contract.

use std::time::Duration;

use crate::state::LoopExecutionState;

/// Hard caps on loop execution iterations and elapsed wall-clock time.
///
/// Model-call and capability-call caps belong to
/// `ResolvedRunProfile.resource_budget_policy` / `ResourceBudgetPolicy`, not
/// this strategy. This stays sync because it is pure read-only policy with no
/// host consult; tenant/profile-backed budget logic should be resolved into
/// the run profile, or added later behind an explicit async contract change.
pub(crate) trait BudgetStrategy: Send + Sync {
    /// Maximum number of iterations before the loop is forcibly failed.
    fn iteration_limit(&self, state: &LoopExecutionState) -> u32;

    /// Optional wall-clock cap. `None` means no time limit.
    fn wall_clock_limit(&self, state: &LoopExecutionState) -> Option<Duration>;
}

/// Default iteration ceiling: a runaway backstop, not an operational budget.
///
/// Real turns must never hit this. `ResourceBudgetPolicy.max_model_calls`,
/// `.max_capability_invocations`, and (for the interactive tier)
/// `.max_wall_clock_seconds` are the primary operational bounds, enforced
/// every iteration by `BudgetStage`; `DefaultStopConditionStrategy`'s
/// terminating non-progress check is a second, content-aware backstop
/// alongside them. This iteration count is the last-resort ceiling behind
/// both. Long agentic coding turns legitimately run hundreds of model calls
/// — a small cap here fails the turn closed mid-work.
pub(crate) const DEFAULT_ITERATION_BACKSTOP: u32 = 1_024;

/// Reference baseline `BudgetStrategy`: runaway-backstop iteration cap with
/// no wall-clock limit.
///
/// Loop families that need shorter or longer budgets construct this struct
/// directly.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DefaultBudgetStrategy {
    /// Hard ceiling on iteration count. Default
    /// [`DEFAULT_ITERATION_BACKSTOP`].
    pub iteration_limit: u32,
    /// Optional wall-clock cap. Default `None` (no limit).
    pub wall_clock_limit: Option<Duration>,
}

impl Default for DefaultBudgetStrategy {
    fn default() -> Self {
        Self {
            iteration_limit: DEFAULT_ITERATION_BACKSTOP,
            wall_clock_limit: None,
        }
    }
}

impl BudgetStrategy for DefaultBudgetStrategy {
    fn iteration_limit(&self, _: &LoopExecutionState) -> u32 {
        self.iteration_limit
    }

    fn wall_clock_limit(&self, _: &LoopExecutionState) -> Option<Duration> {
        self.wall_clock_limit
    }
}

#[cfg(test)]
mod tests {
    use crate::test_support::test_run_context;

    use super::*;

    #[test]
    fn default_budget_strategy_is_a_runaway_backstop_with_no_wall_clock() {
        let strategy = DefaultBudgetStrategy::default();
        let state = LoopExecutionState::initial_for_run(&test_run_context("budget-strategy"));

        // The default cap is a runaway backstop, not an operational per-turn
        // budget: real work must never hit it (operational limits come from
        // the resource governor and stop conditions).
        assert_eq!(strategy.iteration_limit(&state), DEFAULT_ITERATION_BACKSTOP);
        assert!(strategy.iteration_limit(&state) >= 1_024);
        assert_eq!(strategy.wall_clock_limit(&state), None);
    }
}
