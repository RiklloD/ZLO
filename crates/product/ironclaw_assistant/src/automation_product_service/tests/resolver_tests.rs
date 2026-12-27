//! Tests for `RebornAutomationProductService::resolve_run_thread_scope`.
//!
//! Split from `automation.rs` to keep that file under the project's 800-900
//! line file-size target (architecture rule #5).  The listing-service tests
//! remain in `automation.rs`; this file owns resolver-only coverage.

use std::{sync::Arc, time::Duration};

use crate::{AutomationProductService, ProductAgentBoundCaller};
use ironclaw_host_api::ids::{ThreadId, UserId};
use ironclaw_product_contracts::surface::ProductSurfaceErrorCode;
use ironclaw_triggers::{InMemoryTriggerRepository, TriggerId, TriggerRecord, TriggerState};

use super::{ScriptedOutcome, ScriptedRepository, caller, seed_accepted_run, service_over};

fn make_record(caller: &ProductAgentBoundCaller) -> TriggerRecord {
    super::make_record(
        TriggerId::new(),
        caller,
        TriggerState::Scheduled,
        "Resolver test trigger",
        "0 9 * * *",
    )
}

/// A repository whose thread lookup answers `outcome`.
fn thread_lookup(outcome: ScriptedOutcome) -> Arc<ScriptedRepository> {
    Arc::new(ScriptedRepository {
        get: None,
        scoped: ScriptedOutcome::FailBackend,
        batch: ScriptedOutcome::FailBackend,
        thread_lookup: Some(outcome),
        limits: None,
    })
}

#[tokio::test]
async fn resolve_run_thread_scope_returns_matching_trigger_scope_via_direct_lookup() {
    // Positive path: a run row with a known thread_id exists and the trigger
    // belongs to the caller.  Uses InMemoryTriggerRepository (the real impl)
    // to verify the full chain from service → repository → returned scope.
    let repo = Arc::new(InMemoryTriggerRepository::default());
    let c = caller();
    let record = make_record(&c);
    let thread_id = ThreadId::new("01890f0f-test-7000-8000-000000000001").expect("valid thread id");
    seed_accepted_run(&repo, record.clone(), thread_id.clone()).await;

    let service = service_over(repo);
    let resolved = service
        .resolve_run_thread_scope(c.clone(), &thread_id)
        .await
        .expect("resolver succeeds")
        .expect("thread run is visible");

    assert_eq!(resolved.agent_id, record.agent_id);
    assert_eq!(resolved.project_id, record.project_id);
    assert_eq!(resolved.creator_user_id, record.creator_user_id);
}

#[tokio::test]
async fn resolve_run_thread_scope_returns_none_for_run_belonging_to_different_creator() {
    // Visibility-predicate test: a run exists in the repo, but its trigger was
    // created by a different user than the caller.  The resolver must return
    // Ok(None) — no authz bypass.
    let repo = Arc::new(InMemoryTriggerRepository::default());
    let c = caller(); // caller is user-alpha

    let other_caller = ProductAgentBoundCaller {
        tenant_id: c.tenant_id.clone(),
        user_id: UserId::new("user-beta").expect("valid user"),
        agent_id: c.agent_id.clone(),
        project_id: c.project_id.clone(),
    };
    // The trigger belongs to user-beta (other_caller).
    let thread_id = ThreadId::new("01890f0f-test-7000-8000-000000000099").expect("valid thread id");
    seed_accepted_run(&repo, make_record(&other_caller), thread_id.clone()).await;

    // The caller (user-alpha) asks about a thread that belongs to user-beta's
    // trigger.  Must get None, not the scope of user-beta's trigger.
    let service = service_over(repo);
    let result = service
        .resolve_run_thread_scope(c, &thread_id)
        .await
        .expect("resolver must not error");

    assert!(
        result.is_none(),
        "resolver must return None when the trigger belongs to a different creator_user_id"
    );
}

#[tokio::test]
async fn resolve_run_thread_scope_returns_none_for_unknown_thread_id() {
    let repo = Arc::new(InMemoryTriggerRepository::default());
    let c = caller();
    let unknown_thread =
        ThreadId::new("01890f0f-test-7000-8000-000000009999").expect("valid thread id");
    let service = service_over(repo);
    let result = service
        .resolve_run_thread_scope(c, &unknown_thread)
        .await
        .expect("resolver must not error on unknown thread");
    assert!(result.is_none());
}

#[tokio::test]
async fn resolve_run_thread_scope_backend_error_maps_to_unavailable() {
    let service = service_over(thread_lookup(ScriptedOutcome::FailBackend));
    let thread_id = ThreadId::new("01890f0f-test-7000-8000-000000000001").expect("valid thread id");
    let error = service
        .resolve_run_thread_scope(caller(), &thread_id)
        .await
        .expect_err("backend error must propagate as 503");
    assert_eq!(error.code, ProductSurfaceErrorCode::Unavailable);
    assert_eq!(error.status_code, 503);
    assert!(error.retryable);
}

/// Pin the contract that a trigger whose `agent_id` is NULL is NOT visible
/// to any `ProductAgentBoundCaller`.
///
/// `ProductAgentBoundCaller.agent_id` is a required (non-Option) field, so
/// `list_scoped_triggers` is always called with `agent_id = Some(caller_agent)`.
/// The NULL-safe equality in every backend therefore never returns a NULL-agent
/// trigger for such a caller, and `trigger_is_caller_visible` must match that
/// by requiring `trigger.agent_id == Some(caller.agent_id)`.  A NULL-agent
/// trigger has no caller that can own it through this path.
#[tokio::test]
async fn resolve_run_thread_scope_returns_none_for_trigger_with_no_agent_id() {
    let repo = Arc::new(InMemoryTriggerRepository::default());
    let c = caller();

    let mut null_agent_record = make_record(&c);
    null_agent_record.agent_id = None;
    let thread_id = ThreadId::new("01890f0f-test-7000-8000-000000null01").expect("valid thread id");
    seed_accepted_run(&repo, null_agent_record, thread_id.clone()).await;

    // The resolver must return None: even though the run row exists and the
    // caller's tenant/user/project match, the NULL trigger agent_id does not
    // equal Some(caller.agent_id), so the visibility predicate rejects it.
    let service = service_over(repo);
    let result = service
        .resolve_run_thread_scope(c, &thread_id)
        .await
        .expect("resolver must not error");

    assert!(
        result.is_none(),
        "NULL-agent trigger must be invisible to any ProductAgentBoundCaller"
    );
}

#[tokio::test]
async fn resolve_run_thread_scope_timeout_maps_to_unavailable() {
    let service = super::service_with_backend_timeout(
        thread_lookup(ScriptedOutcome::Hang),
        super::missing_lookup(),
        Duration::from_millis(10),
    );
    let thread_id = ThreadId::new("01890f0f-test-7000-8000-000000000001").expect("valid thread id");
    let error = tokio::time::timeout(
        Duration::from_secs(2),
        service.resolve_run_thread_scope(caller(), &thread_id),
    )
    .await
    .expect("service timeout should complete promptly")
    .expect_err("stalled repository should time out");
    assert_eq!(error.code, ProductSurfaceErrorCode::Unavailable);
    assert_eq!(error.status_code, 503);
    assert!(error.retryable);
}
