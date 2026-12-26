//! C-BUDGET (wiring-liveness only): the harness bypass path
//! (`build_default_planned_runtime`) wires the PRODUCTION
//! `build_default_budget_accountant` into `DefaultPlannedRuntimeParts::model_budget_accountant`,
//! and that accountant fires on a real coordinator-path turn.
//!
//! Budget SEMANTICS (ledger, thresholds, approval-unblock, `BudgetEvent`
//! cascade) are covered at crate tier via `build_reborn_runtime`
//! (`budget_e2e.rs` / `budget_approval_e2e.rs`) — not re-authored here. This
//! proves only that the accountant is live: on the turn's first model call it
//! seeds the run owner's daily USD cap, observable via the in-memory governor.

use crate::reborn_support;

use reborn_support::builder::RebornIntegrationHarness;
use reborn_support::reply::RebornScriptedReply;

/// Liveness proof: the wired accountant seeds the run owner's daily cap on
/// the turn's first model call, reaching coordinator → loop → model-port via
/// `DefaultPlannedRuntimeParts` wiring.
#[tokio::test]
async fn budget_accountant_seeds_user_cap_on_turn_model_call() {
    let h = RebornIntegrationHarness::test_default()
        .with_budget_accounting()
        .script([RebornScriptedReply::text("done")])
        .build()
        .await
        .expect("harness builds");
    h.submit_turn("do something").await.expect("turn completes");
    h.assert_budget_user_cap_seeded()
        .await
        .expect("wired budget accountant seeded the run owner's daily cap");
}
