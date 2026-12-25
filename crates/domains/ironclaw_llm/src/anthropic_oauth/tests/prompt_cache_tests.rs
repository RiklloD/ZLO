//! Denylist-gate cache-retention regression, and what consecutive requests of
//! one conversation can read back from the provider's prompt cache.
//!
//! Split out of `anthropic_oauth/tests.rs` (arch file-size budget) — a child
//! of that module, so `use super::*` reaches both `anthropic_oauth.rs`'s
//! items and `tests.rs`'s own capture-server helpers
//! (`capture_one_request`, `captured_json`).

use super::*;

/// Regression for the allowlist->denylist gate change: a model family
/// released after `supports_prompt_cache` was written (matching none of the
/// old hardcoded "claude-3"/"claude-4"/"claude-sonnet"/... prefixes) must
/// still emit explicit cache breakpoints under `Short` retention instead of
/// being silently downgraded to no caching.
#[tokio::test]
async fn oauth_new_model_family_keeps_short_retention_cache_control() {
    let (base_url, captured) = capture_one_request().await;
    let mut config = RegistryProviderConfig::generic(
        crate::registry::ProviderProtocol::Anthropic,
        "anthropic_oauth",
        None,
        &base_url,
        "claude-fable-5-1",
    );
    config.oauth_token = Some(SecretString::from("test-token".to_string()));
    config.cache_retention = CacheRetention::Short;
    let provider =
        AnthropicProvider::new_oauth(&config, crate::config::DEFAULT_REQUEST_TIMEOUT_SECS)
            .expect("provider");

    #[expect(
        clippy::let_underscore_must_use,
        reason = "only the captured request body is asserted; the capture server's canned reply need not parse"
    )]
    let _ = provider
        .complete(CompletionRequest::new(vec![
            ChatMessage::system("You are helpful."),
            ChatMessage::user("Question"),
        ]))
        .await;
    let body = captured_json(captured).await;

    let system = body["system"]
        .as_array()
        .expect("system serialized as blocks when caching is on");
    assert_eq!(
        system.last().expect("system block")["cache_control"]["type"],
        "ephemeral"
    );
}

/// The body one production request puts on the wire.
async fn wire_body(messages: Vec<ChatMessage>) -> serde_json::Value {
    let (base_url, captured) = capture_one_request().await;
    let provider = provider_with_retention(&base_url, CacheRetention::Short);
    let tools = vec![ToolDefinition {
        name: "alpha".to_string(),
        description: "First tool".to_string(),
        parameters: serde_json::json!({"type": "object", "properties": {}}),
    }];
    #[expect(
        clippy::let_underscore_must_use,
        reason = "only the captured request body is asserted; the capture server's canned reply need not parse"
    )]
    let _ = provider
        .complete_with_tools(ToolCompletionRequest::new(messages, tools))
        .await;
    captured_json(captured).await
}

/// The conversation as the prompt cache sees it: one `role` + block entry per
/// position (a plain string is one text block) without the markers, and the
/// positions that carry one.
fn cache_view(body: &serde_json::Value) -> (Vec<(String, serde_json::Value)>, Vec<usize>) {
    let mut blocks = Vec::new();
    let mut marked = Vec::new();
    for message in body["messages"].as_array().expect("messages") {
        let role = message["role"].as_str().expect("role");
        let content = match &message["content"] {
            serde_json::Value::String(text) => {
                vec![serde_json::json!({"type": "text", "text": text})]
            }
            content => content.as_array().expect("content blocks").clone(),
        };
        for mut block in content {
            if block
                .as_object_mut()
                .expect("block object")
                .remove("cache_control")
                .is_some()
            {
                marked.push(blocks.len());
            }
            blocks.push((role.to_string(), block));
        }
    }
    (blocks, marked)
}

/// The position up to which `next` reads the cache that `earlier` requests
/// filled: an entry ends at one of their markers, is a prefix of `next`, and is
/// found at most 20 positions back from one of `next`'s own markers. (These
/// conversations have no parallel calls, so every block is a position.)
fn reads_up_to(earlier: &[serde_json::Value], next: &serde_json::Value) -> Option<usize> {
    let (next_blocks, next_marks) = cache_view(next);
    earlier
        .iter()
        .flat_map(|body| {
            let (blocks, marks) = cache_view(body);
            marks
                .into_iter()
                .filter(|entry| next_blocks.starts_with(&blocks[..=*entry]))
                .filter(|entry| next_marks.iter().any(|m| m >= entry && m - entry < 20))
                .collect::<Vec<_>>()
        })
        .max()
}

fn tool_round(id: &str) -> [ChatMessage; 2] {
    [
        ChatMessage::assistant_with_tool_calls(
            None,
            vec![ToolCall {
                id: id.to_string(),
                name: "alpha".to_string(),
                arguments: serde_json::json!({}),
                ..ToolCall::default()
            }],
        ),
        ChatMessage::tool_result(id, "alpha", "tool says hi"),
    ]
}

/// Regression: the reminders of a prompt (recalled memory, the clock) are gone
/// from the next request, so a marker behind them made every prompt of a plain
/// chat write the whole conversation into the cache again.
#[tokio::test]
async fn each_prompt_and_tool_step_reads_what_the_one_before_wrote() {
    let reminders = |turn: &str| {
        [
            ChatMessage::host_reminder(format!("memory recalled for {turn}")),
            ChatMessage::host_reminder(format!("clock at {turn}")),
        ]
    };
    let mut transcript = vec![
        ChatMessage::system("You are helpful."),
        ChatMessage::user("First question"),
    ];
    let mut bodies = Vec::new();

    bodies.push(wire_body([&transcript[..], &reminders("turn 1")].concat()).await);
    transcript.push(ChatMessage::assistant("First answer"));
    transcript.push(ChatMessage::user("Second question"));
    bodies.push(wire_body([&transcript[..], &reminders("turn 2")].concat()).await);
    // A tool step with loop guidance behind its result, then one without.
    transcript.extend(tool_round("call_1"));
    bodies.push(wire_body([&transcript[..], &reminders("step 1")].concat()).await);
    transcript.extend(tool_round("call_2"));
    bodies.push(wire_body(transcript.clone()).await);
    transcript.push(ChatMessage::assistant("Second answer"));
    transcript.push(ChatMessage::user("Third question"));
    bodies.push(wire_body([&transcript[..], &reminders("turn 3")].concat()).await);

    for next in 1..bodies.len() {
        let written_up_to = cache_view(&bodies[next - 1]).1.last().copied();
        assert!(written_up_to.is_some());
        assert_eq!(
            reads_up_to(&bodies[..next], &bodies[next]),
            written_up_to,
            "request {next} does not read what the one before it wrote"
        );
    }
}

/// Regression: the host replaces old tool results with a short note while the
/// loop runs. What came before the note is still in the cache, but the newest
/// entry there is more than 20 positions behind the tail.
#[tokio::test]
async fn a_shortened_old_tool_result_keeps_the_conversation_before_it_cached() {
    let mut transcript = vec![
        ChatMessage::system("You are helpful."),
        ChatMessage::user("Read the files"),
    ];
    let mut bodies = Vec::new();
    for round in 0..14 {
        transcript.extend(tool_round(&format!("call_{round}")));
        bodies.push(wire_body(transcript.clone()).await);
    }
    // The result of round 3 (system, user, then two messages a round).
    let shortened = 2 + 3 * 2 + 1;
    transcript[shortened].content = "[Cleared old tool output]".to_string();
    transcript.extend(tool_round("call_14"));
    let next = wire_body(transcript).await;

    // All that precedes the note: the second marker of round 10 wrote an entry
    // that ends there. (The system prompt is not part of the view.)
    assert_eq!(reads_up_to(&bodies, &next), Some(shortened - 1 - 1));
}

/// Parallel calls are one position for the lookback, and so are their results:
/// the second marker is 15 positions back, not 15 blocks. With the system
/// prompt and the tools that makes the four markers the API allows.
#[tokio::test]
async fn the_second_marker_counts_parallel_calls_as_one_position() {
    let mut messages = vec![
        ChatMessage::system("You are helpful."),
        ChatMessage::user("Read the files"),
    ];
    for round in 0..10 {
        let ids: Vec<String> = (0..8).map(|call| format!("call_{round}_{call}")).collect();
        let calls = ids
            .iter()
            .map(|id| ToolCall {
                id: id.clone(),
                name: "alpha".to_string(),
                arguments: serde_json::json!({}),
                ..ToolCall::default()
            })
            .collect();
        messages.push(ChatMessage::assistant_with_tool_calls(None, calls));
        messages.extend(
            ids.iter()
                .map(|id| ChatMessage::tool_result(id, "alpha", "tool says hi")),
        );
    }
    let body = wire_body(messages).await;
    let (blocks, marked) = cache_view(&body);

    // Position 20 is the last run of results, position 5 the calls of round 2.
    assert_eq!(marked, [5 * 8, blocks.len() - 1]);
    assert_eq!(blocks[5 * 8].1["id"], "call_2_7");
    assert_eq!(body.to_string().matches("cache_control").count(), 4);
}

/// The model still reads the reminders where they were, after the person's
/// words, and as the same text: the blocks joined are the former string.
#[tokio::test]
async fn reminders_follow_the_message_as_one_unmarked_text_block() {
    let first = ChatMessage::host_reminder("memory");
    let second = ChatMessage::host_reminder("clock");
    let body = wire_body(vec![
        ChatMessage::user("Question"),
        first.clone(),
        second.clone(),
    ])
    .await;

    assert_eq!(
        body["messages"],
        serde_json::json!([{"role": "user", "content": [
            {"type": "text", "text": "Question", "cache_control": {"type": "ephemeral"}},
            {"type": "text", "text": format!("\n\n{}\n\n{}", first.content, second.content)},
        ]}])
    );
}

/// A message without visible characters gets no block of its own (the API
/// rejects one), and a transcript that ends in reminders alone is marked at
/// the message before them.
#[tokio::test]
async fn reminders_without_a_text_to_follow_leave_the_marker_on_the_message_before() {
    for tail in [
        vec![ChatMessage::host_reminder("clock")],
        vec![ChatMessage::user(" "), ChatMessage::host_reminder("clock")],
    ] {
        let mut messages = vec![
            ChatMessage::user("Question"),
            ChatMessage::assistant("Answer"),
        ];
        messages.extend(tail);
        let (blocks, marked) = cache_view(&wire_body(messages).await);
        assert_eq!(blocks.len(), 3, "{blocks:?}");
        assert_eq!(marked, [1]);
    }
}
