//! Fixtures several test files of this crate share.
#![allow(dead_code)] // each test binary uses its own subset

use axum::body::Body;
use axum::http::Request;
use http_body_util::BodyExt;
use ironclaw_host_api::ids::{AgentId, ProjectId, TenantId, UserId};
use ironclaw_host_api::product_adapter::auth::{AuthRequirement, ProtocolAuthEvidence};
use ironclaw_openai_compat::{
    OpenAiCompatActorScope, OpenAiCompatAuthenticatedCaller, OpenAiResponseId,
    OpenAiResponseObject, OpenAiResponseOutputItem, OpenAiResponseOutputItemStatus,
    OpenAiResponseStatus, OpenAiResponseUsage, OpenAiResponsesMessageRole,
};
use ironclaw_product_contracts::inbound::ProductInboundAck;
use ironclaw_turns::{AcceptedMessageRef, TurnRunId};
use serde_json::{Value, json};

pub(crate) fn accepted_ack() -> ProductInboundAck {
    ProductInboundAck::Accepted {
        accepted_message_ref: AcceptedMessageRef::new("msg:test").expect("accepted ref"),
        submitted_run_id: TurnRunId::new(),
        submission: None,
    }
}

pub(crate) fn assert_error_body_excludes_redaction_sentinels(rendered: &str) {
    for forbidden in [
        "RAW_TOOL_INPUT_SENTINEL",
        "provider stack",
        "/host/path",
        "/Users/alice",
        "SECRET_SENTINEL",
        "secret-token",
        "sk-live",
        "runtime trace",
    ] {
        assert!(
            !rendered.contains(forbidden),
            "error body leaked forbidden detail {forbidden:?}: {rendered}"
        );
    }
}

pub(crate) fn caller() -> OpenAiCompatAuthenticatedCaller {
    OpenAiCompatAuthenticatedCaller::new(
        OpenAiCompatActorScope::new(
            TenantId::new("tenant-a").expect("tenant"),
            UserId::new("test-user").expect("user"),
            Some(AgentId::new("agent-a").expect("agent")),
            Some(ProjectId::new("project-a").expect("project")),
        ),
        ProtocolAuthEvidence::test_verified_for_tenant(
            AuthRequirement::BearerToken,
            "test-user",
            TenantId::new("tenant-a").expect("tenant"),
        ),
    )
    .expect("caller")
}

pub(crate) fn completed_response(id: OpenAiResponseId, model: String) -> OpenAiResponseObject {
    OpenAiResponseObject {
        id,
        object: "response".to_string(),
        created_at: 1_777_777_777,
        status: OpenAiResponseStatus::Completed,
        model,
        output: vec![OpenAiResponseOutputItem::Message {
            id: "msg_1".to_string(),
            status: Some(OpenAiResponseOutputItemStatus::Completed),
            role: OpenAiResponsesMessageRole::Assistant,
            content: json!([{"type": "output_text", "text": "ok"}]),
        }],
        error: None,
        incomplete_details: None,
        usage: Some(OpenAiResponseUsage {
            input_tokens_details: None,
            cost: None,
            input_tokens: 1,
            output_tokens: 1,
            total_tokens: 2,
        }),
    }
}

pub(crate) fn deferred_busy_ack() -> ProductInboundAck {
    ProductInboundAck::DeferredBusy {
        accepted_message_ref: AcceptedMessageRef::new("msg:busy").expect("accepted ref"),
        active_run_id: TurnRunId::new(),
        busy: None,
    }
}

pub(crate) fn get_request(path: &str) -> Request<Body> {
    Request::builder()
        .method("GET")
        .uri(path)
        .body(Body::empty())
        .expect("request")
}

pub(crate) async fn json_body(response: axum::response::Response) -> Value {
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    serde_json::from_slice(&bytes).expect("json")
}

pub(crate) fn rejected_busy_ack() -> ProductInboundAck {
    ProductInboundAck::RejectedBusy {
        accepted_message_ref: AcceptedMessageRef::new("msg:rejected-busy").expect("accepted ref"),
        active_run_id: None,
        busy: None,
    }
}

pub(crate) fn response_create_request(body: Value) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri("/v1/responses")
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .expect("request")
}
