//! A message into a settled or snoozed IronClaw thread brings it back, but
//! only once the inner surface took it: a replayed, refused or failed
//! `turn.submit` leaves the thread where the person put it.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use ironclaw_host_api::ids::{ActivityId, CapabilityId, TenantId, ThreadId, UserId};
use ironclaw_host_api::turn::{AcceptedMessageRef, EventCursor, TurnRunId, TurnStatus};
use ironclaw_orchestrator::engine::Engine;
use ironclaw_orchestrator::model::now_ms;
use ironclaw_orchestrator::profiles::ProfileOwner;
use ironclaw_product_contracts::inbox::InboxAction;
use ironclaw_product_contracts::product_wire::RebornSubmitTurnResponse;
use ironclaw_product_contracts::surface::{
    ProductSurface, ProductSurfaceCaller, ProductSurfaceError, ProductSurfaceInvokeRequest,
    ProductSurfaceInvokeResponse, ProductSurfaceQueryPage, ProductSurfaceQueryRequest,
    ProductSurfaceStreamRequest, ProductSurfaceStreamResponse,
};
use serde_json::json;

use super::surface::{OrchestratedProductSurface, scope_of};
use crate::reborn_services::SUBMIT_TURN_COMMAND_ID;

/// IronClaw's own surface, answering each submit with a preset outcome.
struct Answering(Mutex<Option<RebornSubmitTurnResponse>>);

#[async_trait]
impl ProductSurface for Answering {
    async fn invoke(
        &self,
        _: ProductSurfaceCaller,
        _: ProductSurfaceInvokeRequest,
    ) -> Result<ProductSurfaceInvokeResponse, ProductSurfaceError> {
        match self.0.lock().unwrap().clone() {
            Some(answer) => Ok(ProductSurfaceInvokeResponse {
                output: serde_json::to_value(answer).unwrap(),
            }),
            None => Err(ProductSurfaceError::not_found()),
        }
    }
    async fn query(
        &self,
        _: ProductSurfaceCaller,
        _: ProductSurfaceQueryRequest,
    ) -> Result<ProductSurfaceQueryPage, ProductSurfaceError> {
        Err(ProductSurfaceError::not_found())
    }
    async fn stream_events(
        &self,
        _: ProductSurfaceCaller,
        _: ProductSurfaceStreamRequest,
    ) -> Result<ProductSurfaceStreamResponse, ProductSurfaceError> {
        Ok(ProductSurfaceStreamResponse {
            events: Vec::new(),
            next_cursor: None,
            subscription: None,
        })
    }
}

#[tokio::test]
async fn only_a_taken_submit_unsettles_or_wakes_the_thread() {
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(
        libsql::Builder::new_local(dir.path().join("o.db"))
            .build()
            .await
            .unwrap(),
    );
    let runtime = Arc::new(ironclaw_libsql_runtime::LibSqlRuntime::new(db).unwrap());
    let engine = Engine::open_libsql(runtime, "ironclaw").await.unwrap();
    let inner = Arc::new(Answering(Mutex::new(None)));
    let surface = OrchestratedProductSurface::new(inner.clone(), Arc::clone(&engine), None);

    let caller = ProductSurfaceCaller::new(
        TenantId::new("t").unwrap(),
        UserId::new("owner").unwrap(),
        None,
        None,
    );
    let owner = ProfileOwner::from(&scope_of(&caller));
    let thread = ThreadId::new("t-1").unwrap();
    engine
        .ensure_thread(&thread, &scope_of(&caller), None)
        .await
        .unwrap();

    let message = AcceptedMessageRef::new("m-1").unwrap();
    let run_id = TurnRunId::new();
    let submitted = RebornSubmitTurnResponse::Submitted {
        thread_id: thread.clone(),
        accepted_message_ref: message.clone(),
        turn_id: run_id.to_string(),
        run_id,
        status: TurnStatus::Running,
        resolved_run_profile_id: "default".into(),
        resolved_run_profile_version: 1,
        event_cursor: EventCursor(0),
        delivery: None,
    };
    let replayed = RebornSubmitTurnResponse::AlreadySubmitted {
        thread_id: thread.clone(),
        accepted_message_ref: message.clone(),
        run_id,
        status: TurnStatus::Completed,
        event_cursor: EventCursor(0),
    };
    let refused = RebornSubmitTurnResponse::RejectedBusy {
        thread_id: thread.clone(),
        accepted_message_ref: message,
        active_run_id: None,
        status: None,
        event_cursor: None,
        notice: "busy".into(),
    };

    for action in [InboxAction::Settle, InboxAction::Snooze] {
        let parked = || async {
            let records = engine.store().inbox_records(&owner).await.unwrap();
            let r = &records[thread.as_str()];
            r.settled_at.is_some() || r.snooze_until.is_some()
        };
        engine
            .store()
            .inbox_mark(
                &owner,
                &thread,
                action,
                Some(now_ms() + 3_600_000),
                now_ms(),
            )
            .await
            .unwrap();
        for (answer, taken) in [
            (Some(replayed.clone()), false),
            (Some(refused.clone()), false),
            (None, false),
            (Some(submitted.clone()), true),
        ] {
            *inner.0.lock().unwrap() = answer.clone();
            let sent = surface
                .invoke(
                    caller.clone(),
                    ProductSurfaceInvokeRequest {
                        operation_id: CapabilityId::new(SUBMIT_TURN_COMMAND_ID).unwrap(),
                        input: json!({"thread_id": "t-1", "client_action_id": "a1", "content": "hi"}),
                        activity_id: ActivityId::new(),
                    },
                )
                .await;
            assert_eq!(sent.is_ok(), answer.is_some(), "{answer:?}");
            assert_eq!(parked().await, !taken, "{action:?} after {answer:?}");
        }
    }
}
