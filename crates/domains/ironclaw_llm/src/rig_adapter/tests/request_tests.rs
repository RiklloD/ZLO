use super::*;

#[test]
fn test_effective_cache_retention_downgrades_unsupported_models() {
    assert_eq!(
        effective_cache_retention(CacheRetention::Short, "claude-2.1"),
        CacheRetention::None
    );
    assert_eq!(
        effective_cache_retention(CacheRetention::Long, "claude-instant-1.2"),
        CacheRetention::None
    );
    assert_eq!(
        effective_cache_retention(CacheRetention::Short, "claude-opus-4-6"),
        CacheRetention::Short
    );
    assert_eq!(
        effective_cache_retention(CacheRetention::Long, "anthropic/claude-sonnet-4-5"),
        CacheRetention::Long
    );
    assert_eq!(
        effective_cache_retention(CacheRetention::None, "claude-opus-4-6"),
        CacheRetention::None
    );
    assert_eq!(
        effective_cache_retention(CacheRetention::Short, "claude-fable-5-1"),
        CacheRetention::Short
    );
}

// -- supports_prompt_cache tests --

#[test]
fn test_supports_prompt_cache_supported_models() {
    // All Claude 3+ models per Anthropic docs
    assert!(supports_prompt_cache("claude-opus-4-6"));
    assert!(supports_prompt_cache("claude-sonnet-4-6"));
    assert!(supports_prompt_cache("claude-sonnet-4"));
    assert!(supports_prompt_cache("claude-haiku-4-5"));
    assert!(supports_prompt_cache("claude-3-5-sonnet-20241022"));
    assert!(supports_prompt_cache("claude-haiku-3"));
    assert!(supports_prompt_cache("Claude-Opus-4-5")); // case-insensitive
    assert!(supports_prompt_cache("anthropic/claude-sonnet-4-6")); // provider prefix
}

#[test]
fn test_supports_prompt_cache_unsupported_models() {
    // Legacy Claude models that predate caching
    assert!(!supports_prompt_cache("claude-2"));
    assert!(!supports_prompt_cache("claude-2.1"));
    assert!(!supports_prompt_cache("claude-instant-1.2"));
    // Non-Claude models
    assert!(!supports_prompt_cache("gpt-4o"));
    assert!(!supports_prompt_cache("llama3"));
}

/// Denylist regression: `supports_prompt_cache` must default new/unknown
/// Claude families to `true` rather than requiring each one be
/// allowlisted. Only the documented-unsupported `claude-2*` and
/// `claude-instant*` families are excluded.
#[test]
fn test_supports_prompt_cache_denylist_covers_new_model_families() {
    let supported = [
        "claude-fable-5-1",
        "claude-mythos-5-1",
        "anthropic/claude-fable-5-1",
        "claude-opus-5",
        "claude-sonnet-4-5",
        "claude-3-5-haiku",
    ];
    for model in supported {
        assert!(
            supports_prompt_cache(model),
            "expected {model} to support prompt caching"
        );
    }

    let unsupported = ["claude-2.1", "claude-instant-1.2", "anthropic/claude-2"];
    for model in unsupported {
        assert!(
            !supports_prompt_cache(model),
            "expected {model} to NOT support prompt caching"
        );
    }
}

#[test]
fn test_strip_unsupported_completion_params() {
    use rig::client::CompletionClient;
    use rig::providers::openai;

    let client: openai::Client = openai::Client::builder()
        .api_key("test-key")
        .base_url("http://localhost:0")
        .build()
        .unwrap();
    let client = client.completions_api();
    let model = client.completion_model("test-model");
    let adapter = RigAdapter::new(model, "test-model").with_unsupported_params(vec![
        "temperature".to_string(),
        "stop_sequences".to_string(),
    ]);

    let mut req = CompletionRequest::new(vec![ChatMessage::user("hi")]);
    req.temperature = Some(0.7);
    req.max_tokens = Some(100);
    req.stop_sequences = Some(vec!["STOP".to_string()]);

    adapter.strip_unsupported_completion_params(&mut req);

    assert!(req.temperature.is_none(), "temperature should be stripped");
    assert_eq!(req.max_tokens, Some(100), "max_tokens should be preserved");
    assert!(
        req.stop_sequences.is_none(),
        "stop_sequences should be stripped"
    );
}

#[test]
fn test_strip_unsupported_tool_params() {
    use rig::client::CompletionClient;
    use rig::providers::openai;

    let client: openai::Client = openai::Client::builder()
        .api_key("test-key")
        .base_url("http://localhost:0")
        .build()
        .unwrap();
    let client = client.completions_api();
    let model = client.completion_model("test-model");
    let adapter = RigAdapter::new(model, "test-model")
        .with_unsupported_params(vec!["temperature".to_string(), "max_tokens".to_string()]);

    let mut req = ToolCompletionRequest::new(vec![ChatMessage::user("hi")], vec![]);
    req.temperature = Some(0.5);
    req.max_tokens = Some(200);

    adapter.strip_unsupported_tool_params(&mut req);

    assert!(req.temperature.is_none(), "temperature should be stripped");
    assert!(req.max_tokens.is_none(), "max_tokens should be stripped");
}

fn make_rig_request(additional_params: Option<serde_json::Value>) -> RigRequest {
    RigRequest {
        preamble: None,
        chat_history: OneOrMany::one(RigMessage::user("test")),
        documents: Vec::new(),
        tools: Vec::new(),
        temperature: None,
        max_tokens: None,
        tool_choice: None,
        additional_params,
        model: None,
        output_schema: None,
    }
}

#[test]
fn test_merge_additional_params_into_empty() {
    let mut req = make_rig_request(None);
    merge_additional_params(&mut req, Some(&serde_json::json!({"think": true})));
    let params = req.additional_params.expect("should be Some");
    assert_eq!(params["think"], true);
}

#[test]
fn test_merge_additional_params_preserves_existing() {
    let mut req = make_rig_request(Some(
        serde_json::json!({"cache_control": {"type": "ephemeral"}}),
    ));
    merge_additional_params(&mut req, Some(&serde_json::json!({"think": true})));
    let params = req.additional_params.expect("should remain Some");
    let obj = params.as_object().expect("should be object");
    assert_eq!(obj["cache_control"]["type"], "ephemeral");
    assert_eq!(obj["think"], true);
}

#[test]
fn test_merge_additional_params_existing_key_wins() {
    let mut req = make_rig_request(Some(serde_json::json!({"think": false})));
    merge_additional_params(&mut req, Some(&serde_json::json!({"think": true})));
    let params = req.additional_params.expect("should remain Some");
    assert_eq!(
        params["think"], false,
        "existing value should not be overwritten"
    );
}

#[test]
fn test_merge_additional_params_noop_when_none() {
    let mut req = make_rig_request(None);
    merge_additional_params(&mut req, None);
    assert!(req.additional_params.is_none());
}

#[test]
fn test_inject_model_override_sets_typed_request_model() {
    let mut req = make_rig_request(None);
    inject_model_override(&mut req, Some("test-model"));

    assert_eq!(req.model.as_deref(), Some("test-model"));
    assert!(req.additional_params.is_none());
}

#[test]
fn test_inject_model_override_preserves_existing_additional_params() {
    let mut req = make_rig_request(Some(serde_json::json!({
        "cache_control": { "type": "ephemeral" },
    })));
    inject_model_override(&mut req, Some("override-model"));

    let params = req.additional_params.expect("should remain Some");
    let obj = params.as_object().expect("should be object");
    assert_eq!(
        obj.get("cache_control"),
        Some(&serde_json::json!({ "type": "ephemeral" }))
    );
    assert!(obj.get("model").is_none());
    assert_eq!(req.model.as_deref(), Some("override-model"));
}

#[test]
fn test_inject_model_override_noop_when_none() {
    let mut req = make_rig_request(None);
    inject_model_override(&mut req, None);
    assert!(req.additional_params.is_none());
}
