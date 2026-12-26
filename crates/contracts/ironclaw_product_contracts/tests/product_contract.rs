//! Contract tests for the product-tier vocabulary.
//!
//! These two moved verbatim from `ironclaw_host_api`'s `host_api_contract.rs`
//! with the `ProductSurface` membrane they pin; the assertions are unchanged.
#![deny(clippy::let_underscore_must_use)]

use serde_json::json;

use ironclaw_extension_contracts::external::ExternalConversationRef;
use ironclaw_host_api::product_adapter::{AdapterInstallationId, ProductAdapterId};
use ironclaw_host_api::turn::{ReplyTargetBindingRef, TurnRunId};
use ironclaw_product_contracts::outbound::{
    ProductOutboundEnvelope, ProductOutboundPayload, ProductOutboundTarget, ProductProjectionItem,
    ProductProjectionState, ProjectionCursor,
};
use ironclaw_product_contracts::projection::ProjectionStreamSubscription;
use ironclaw_product_contracts::surface::{
    ProductSurfaceEventSubscription, ProductSurfaceStreamResponse,
};

#[test]
fn projection_text_distinguishes_live_from_finalized_transcript_rows() {
    let run_id = TurnRunId::new();
    let decoded: ProductProjectionState = serde_json::from_value(json!({
        "thread_id": "thread-1",
        "items": [{"text": {"id": "live-1", "run_id": run_id, "body": "partial"}}]
    }))
    .expect("legacy live text remains readable");
    assert!(matches!(
        decoded.items.as_slice(),
        [ProductProjectionItem::Text {
            finalized: false,
            ..
        }]
    ));

    let finalized = ProductProjectionState::new(
        "thread-1",
        vec![ProductProjectionItem::Text {
            id: "message-1".to_string(),
            run_id: Some(run_id),
            body: "final".to_string(),
            finalized: true,
            narration: false,
        }],
    )
    .expect("finalized text state");
    let value = serde_json::to_value(&finalized).expect("serialize finalized text");
    assert_eq!(value["items"][0]["text"]["finalized"], true);
    assert_eq!(
        serde_json::from_value::<ProductProjectionState>(value).expect("round trip finalized text"),
        finalized
    );
}

/// Live text a run went on past is flagged `narration`; the durable
/// finalized row never is, and the contract refuses the contradiction on
/// construction and on the wire alike.
#[test]
fn projection_text_narration_is_live_only() {
    let run_id = TurnRunId::new();
    let narration = ProductProjectionState::new(
        "thread-1",
        vec![ProductProjectionItem::Text {
            id: format!("text:{run_id}:1"),
            run_id: Some(run_id),
            body: "Let me look.".to_string(),
            finalized: false,
            narration: true,
        }],
    )
    .expect("live narration state");
    let value = serde_json::to_value(&narration).expect("serialize narration");
    assert_eq!(value["items"][0]["text"]["narration"], true);
    assert!(
        value["items"][0]["text"].get("finalized").is_none(),
        "a false flag is not serialized"
    );
    assert_eq!(
        serde_json::from_value::<ProductProjectionState>(value).expect("round trip narration"),
        narration
    );

    let contradiction = ProductProjectionState::new(
        "thread-1",
        vec![ProductProjectionItem::Text {
            id: "message-1".to_string(),
            run_id: Some(run_id),
            body: "final".to_string(),
            finalized: true,
            narration: true,
        }],
    );
    assert!(
        contradiction.is_err(),
        "a finalized row flagged as narration is refused on construction"
    );
    let wire = serde_json::from_value::<ProductProjectionState>(json!({
        "thread_id": "thread-1",
        "items": [{"text": {"id": "message-1", "run_id": run_id, "body": "final", "finalized": true, "narration": true}}]
    }));
    assert!(
        wire.is_err(),
        "a finalized row flagged as narration is refused on the wire"
    );
}

#[test]
fn product_stream_continuation_is_process_local_not_wire_state() {
    let (_sender, receiver) = tokio::sync::mpsc::channel(1);
    let response = ProductSurfaceStreamResponse {
        events: vec![json!({"kind": "projection_update"})],
        next_cursor: Some("cursor-1".to_string()),
        subscription: Some(ProductSurfaceEventSubscription::new(receiver)),
    };

    let encoded = serde_json::to_value(response).expect("stream response serializes");
    assert_eq!(
        encoded,
        json!({
            "events": [{"kind": "projection_update"}],
            "next_cursor": "cursor-1"
        }),
        "the in-process continuation handle must never cross the wire"
    );
    let decoded: ProductSurfaceStreamResponse =
        serde_json::from_value(encoded).expect("wire response deserializes");
    assert!(decoded.subscription.is_none());
}

#[test]
fn product_stream_continuation_debug_and_identity_are_stable() {
    let (_sender, receiver) = tokio::sync::mpsc::channel(1);
    let subscription = ProductSurfaceEventSubscription::new(receiver);
    let (_other_sender, other_receiver) = tokio::sync::mpsc::channel(1);
    let other_subscription = ProductSurfaceEventSubscription::new(other_receiver);

    assert_eq!(subscription, subscription);
    assert_ne!(subscription, other_subscription);
    assert_eq!(
        format!("{subscription:?}"),
        "ProductSurfaceEventSubscription { .. }"
    );
}

#[test]
fn goal_records_without_a_check_still_deserialize_and_checks_round_trip() {
    use ironclaw_product_contracts::inbox::{
        GoalCheckAction, GoalCheckRecord, GoalCheckStatus, GoalRecord, GoalStatus,
        ThreadGoalSetRequest,
    };
    // A goal written before checks existed.
    let old: GoalRecord = serde_json::from_value(serde_json::json!({
        "objective": "ship it", "status": "active", "updated_at": 5
    }))
    .unwrap();
    assert_eq!(old.check, None);
    assert!(
        !serde_json::to_value(&old)
            .unwrap()
            .as_object()
            .unwrap()
            .contains_key("check"),
        "no check, no key: older clients read the same document"
    );
    let checked = GoalRecord {
        check: Some(GoalCheckRecord {
            revision: 3,
            command: "cargo test".into(),
            max_attempts: 5,
            timeout_secs: 120,
            status: GoalCheckStatus::AwaitingApproval,
            attempts: 1,
            exit_code: Some(101),
            output_tail: Some("1 failed".into()),
            ran_at: Some(9),
        }),
        status: GoalStatus::Active,
        ..old
    };
    let wire = serde_json::to_value(&checked).unwrap();
    assert_eq!(wire["check"]["status"], "awaiting_approval");
    assert_eq!(serde_json::from_value::<GoalRecord>(wire).unwrap(), checked);

    // An old client's set request is still a set; an empty one still clears.
    let set: ThreadGoalSetRequest =
        serde_json::from_value(serde_json::json!({"thread_id": "t", "objective": "x"})).unwrap();
    assert!(!set.is_clear());
    let clear: ThreadGoalSetRequest =
        serde_json::from_value(serde_json::json!({"thread_id": "t"})).unwrap();
    assert!(clear.is_clear());
    let act: ThreadGoalSetRequest = serde_json::from_value(
        serde_json::json!({"thread_id": "t", "check_action": "stop_retrying"}),
    )
    .unwrap();
    assert_eq!(act.check_action, Some(GoalCheckAction::StopRetrying));
    assert!(!act.is_clear(), "an action never clears the goal");
}

/// Of a live text that several waiting events tell, a subscriber that is behind
/// gets the newest; everything else, and the order, stays.
#[tokio::test]
async fn a_late_subscriber_gets_only_the_newest_of_a_waiting_live_text() {
    let text = |id: &str, body: &str, finalized: bool| ProductProjectionItem::Text {
        id: id.to_string(),
        run_id: None,
        body: body.to_string(),
        finalized,
        narration: false,
    };
    let thinking = |body: &str| ProductProjectionItem::Thinking {
        id: "thinking-1".to_string(),
        run_id: None,
        body: body.to_string(),
    };
    let update = |items: Vec<ProductProjectionItem>| ProductOutboundPayload::ProjectionUpdate {
        state: ProductProjectionState::new("thread-1", items).expect("state"),
    };
    let told = [
        update(vec![text("a", "one", false)]),
        update(vec![text("a", "one two", false)]),
        update(vec![text("a", "one two three", false)]),
        ProductOutboundPayload::KeepAlive,
        update(vec![text("a", "one two three four", false)]),
        update(vec![text("b", "five", false)]),
        update(vec![thinking("h")]),
        update(vec![thinking("hm")]),
        update(vec![text("c", "kept", true)]),
        update(vec![text("c", "kept", true)]),
        update(vec![text("b", "x", false), thinking("y")]),
        update(vec![text("b", "xx", false)]),
        update(vec![ProductProjectionItem::Text {
            id: "b".to_string(),
            run_id: None,
            body: "xx".to_string(),
            finalized: false,
            narration: true,
        }]),
    ];
    let (sender, receiver) = tokio::sync::mpsc::channel(told.len());
    for (n, payload) in told.iter().enumerate() {
        sender
            .send(Ok(ProductOutboundEnvelope::new(
                ProductAdapterId::new("webui_v2").expect("adapter"),
                AdapterInstallationId::new("install:alpha").expect("installation"),
                ProductOutboundTarget::new(
                    ReplyTargetBindingRef::new("reply:test").expect("reply target"),
                    ExternalConversationRef::new(None, "conversation:test", None, None)
                        .expect("conversation"),
                    None,
                ),
                ProjectionCursor::new(format!("cursor:{n}")).expect("cursor"),
                payload.clone(),
            )))
            .await
            .expect("the receiver is held");
    }
    drop(sender);
    let mut subscription = ProjectionStreamSubscription::new(receiver);
    let mut got = Vec::new();
    while let Some(event) = subscription.next().await {
        let event = event.expect("event");
        got.push((event.projection_cursor.as_str().to_string(), event.payload));
    }
    let kept = [2, 3, 4, 5, 7, 8, 9, 10, 11, 12]
        .map(|n: usize| (format!("cursor:{n}"), told[n].clone()))
        .to_vec();
    assert_eq!(got, kept);
}
