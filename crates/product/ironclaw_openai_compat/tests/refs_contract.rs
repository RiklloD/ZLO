#![deny(clippy::let_underscore_must_use)]
use ironclaw_openai_compat::{
    OpenAiChatCompletionId, OpenAiCompatRequestFingerprint, OpenAiResponseId,
};
use serde_json::json;

#[test]
fn public_refs_are_typed_opaque_and_serde_validated() {
    let chat = OpenAiChatCompletionId::new("chatcmpl-public_1").expect("chat ref");
    let response = OpenAiResponseId::new("resp_public-1").expect("response ref");

    assert_eq!(
        serde_json::to_value(&chat).expect("chat json"),
        json!("chatcmpl-public_1")
    );
    assert_eq!(
        serde_json::from_value::<OpenAiResponseId>(json!("resp_public-1")).expect("response ref"),
        response
    );

    for invalid in [
        "resp_wrong_for_chat",
        " chatcmpl-leading-space",
        "chatcmpl-trailing-space ",
        "chatcmpl-/path",
        "chatcmpl-secret-token",
        "chatcmpl-\ncontrol",
    ] {
        assert!(
            OpenAiChatCompletionId::new(invalid).is_err(),
            "{invalid:?} must reject"
        );
    }
}

#[test]
fn request_fingerprint_is_stable_digest_not_payload_storage() {
    let body = br#"{"input":"RAW_PROMPT_SENTINEL secret-token"}"#;
    let same = OpenAiCompatRequestFingerprint::from_body_bytes(body);
    let same_again = OpenAiCompatRequestFingerprint::from_body_bytes(body);
    let different = OpenAiCompatRequestFingerprint::from_body_bytes(br#"{"input":"other"}"#);

    assert_eq!(same, same_again);
    assert_ne!(same, different);
    assert!(same.as_str().starts_with("sha256:"));
    assert!(!same.as_str().contains("RAW_PROMPT_SENTINEL"));
    assert!(!same.as_str().contains("secret-token"));
}

#[test]
fn ref_mapping_deserialization_revalidates_nested_refs() {
    let mapping = json!({
        "public_id": {"kind": "response", "id": "resp_valid"},
        "owner": {
            "tenant_id": "tenant-a",
            "user_id": "user-a",
            "agent_id": "agent-a",
            "project_id": "project-a"
        },
        "surface": "responses_v1",
        "request_fingerprint": OpenAiCompatRequestFingerprint::from_body_bytes(b"body"),
        "idempotency_key": "client-key",
        "binding": {
            "state": "bound",
            "internal_refs": {
                "product_action_ref": "action:ok",
                "turn_run_ref": "run:ok"
            }
        }
    });
    serde_json::from_value::<ironclaw_openai_compat::OpenAiCompatResourceMapping>(mapping)
        .expect("valid mapping");

    let invalid = json!({
        "public_id": {"kind": "response", "id": "resp_valid"},
        "owner": {
            "tenant_id": "tenant-a",
            "user_id": "user-a"
        },
        "surface": "responses_v1",
        "request_fingerprint": OpenAiCompatRequestFingerprint::from_body_bytes(b"body"),
        "idempotency_key": " client-key ",
        "binding": {
            "state": "bound",
            "internal_refs": {
                "product_action_ref": "action:ok"
            }
        }
    });
    let err =
        serde_json::from_value::<ironclaw_openai_compat::OpenAiCompatResourceMapping>(invalid)
            .expect_err("nested idempotency key must be revalidated");
    assert!(err.to_string().contains("leading or trailing whitespace"));

    let inconsistent = json!({
        "public_id": {"kind": "chat_completion", "id": "chatcmpl-valid"},
        "owner": {
            "tenant_id": "tenant-a",
            "user_id": "user-a"
        },
        "surface": "responses_v1",
        "request_fingerprint": OpenAiCompatRequestFingerprint::from_body_bytes(b"body"),
        "binding": {
            "state": "pending"
        }
    });
    let err =
        serde_json::from_value::<ironclaw_openai_compat::OpenAiCompatResourceMapping>(inconsistent)
            .expect_err("public ref kind must match the route surface");
    assert!(err.to_string().contains("mapping is inconsistent"));
}
