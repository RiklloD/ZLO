//! Rig-backed providers show an answer while it is written, and lose nothing
//! of it: what comes back is what the same provider's whole answer gives.
//! Every case goes through the factory, over a real socket.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};

use crate::config::RegistryProviderConfig;
use crate::error::LlmError;
use crate::provider::{
    ChatMessage, FinishReason, LlmProvider, ToolCompletionRequest, ToolCompletionResponse,
    ToolDefinition,
};
use crate::registry::ProviderProtocol;
use crate::sse_test_server::{
    CapturedRequest, DeltaRecorder, Reply, ScriptedFrame, captured, serve_each,
};

const SSE: &str = "text/event-stream";
const JSON: &str = "application/json";

fn provider(protocol: ProviderProtocol, base_url: &str, silence: u64) -> Arc<dyn LlmProvider> {
    let config = RegistryProviderConfig::generic(
        protocol,
        "a_provider",
        Some(secrecy::SecretString::from("test-key".to_string())),
        base_url,
        "a-model",
    );
    crate::create_registry_provider_inner(&config, silence).expect("factory")
}

fn asked() -> ToolCompletionRequest {
    let tool = ToolDefinition {
        name: "search".to_string(),
        description: "Search".to_string(),
        parameters: json!({"type": "object", "properties": {"query": {"type": "string"}},
                           "required": ["query"]}),
    };
    ToolCompletionRequest::new(vec![ChatMessage::user("hi")], vec![tool])
}

fn reply(content_type: &'static str, frames: Vec<ScriptedFrame>) -> Reply {
    Reply {
        status: 200,
        content_type,
        frames,
    }
}

fn data(parts: &[Value], done: bool) -> Vec<ScriptedFrame> {
    let parts = parts.iter().cloned().map(ScriptedFrame::data);
    let done = done.then(|| ScriptedFrame::now(": still here\n\ndata: [DONE]\n\n"));
    parts.chain(done).collect()
}

/// One streamed call against `replies`: what came back, what was shown, and
/// the requests that went out.
async fn streamed(
    protocol: ProviderProtocol,
    replies: Vec<Reply>,
) -> (
    Result<ToolCompletionResponse, LlmError>,
    Arc<DeltaRecorder>,
    Vec<CapturedRequest>,
) {
    let (base_url, receivers) = serve_each(replies).await;
    let provider = provider(protocol, &base_url, 5);
    let sink = Arc::new(DeltaRecorder::default());
    let out = provider
        .complete_with_tools_streaming(asked(), sink.clone())
        .await;
    let mut requests = Vec::new();
    for receiver in receivers {
        requests.push(captured(receiver).await);
    }
    (out, sink, requests)
}

/// The streamed answer is the whole one, and all of its words were shown.
async fn same(
    protocol: ProviderProtocol,
    kind: &'static str,
    parts: Vec<ScriptedFrame>,
    whole: Value,
) {
    let (out, sink, requests) = streamed(protocol, vec![reply(kind, parts)]).await;
    let live = out.unwrap_or_else(|error| panic!("{protocol:?}: {error}"));
    let request = &requests[0];
    let asks = request.body["stream"] == true
        || request
            .request_line
            .contains(":streamGenerateContent?key=test-key&alt=sse");
    assert!(asks, "{protocol:?}: {request:?}");

    let (base_url, _) = serve_each(vec![reply(
        JSON,
        vec![ScriptedFrame::now(whole.to_string())],
    )])
    .await;
    let plain = provider(protocol, &base_url, 5)
        .complete_with_tools(asked())
        .await;
    let plain = plain.unwrap_or_else(|error| panic!("{protocol:?}, whole: {error}"));
    assert_eq!(format!("{live:?}"), format!("{plain:?}"), "{protocol:?}");
    assert_eq!(sink.text().concat(), plain.content.unwrap_or_default());
    // rig keeps no thought of Ollama's; it is shown all the same.
    let thoughts = whole.to_string().contains("Rain came.");
    let shown = sink.reasoning().concat();
    assert_eq!(shown, if thoughts { "Rain came." } else { "" });
}

fn chunk(delta: Value, finish: Value) -> Value {
    json!({"id": "c1", "object": "chat.completion.chunk", "created": 7, "model": "a-model",
           "choices": [{"index": 0, "delta": delta, "logprobs": null, "finish_reason": finish}],
           "usage": null})
}

fn chat(message: Value, finish: &str, usage: &Value) -> Value {
    json!({"id": "c1", "object": "chat.completion", "created": 7, "model": "a-model",
           "choices": [{"index": 0, "message": message, "logprobs": null, "finish_reason": finish}],
           "usage": usage})
}

#[tokio::test]
async fn a_live_answer_is_the_whole_one_in_every_protocol() {
    let usage = json!({"prompt_tokens": 11, "completion_tokens": 5, "total_tokens": 16,
        "prompt_cache_hit_tokens": 0, "prompt_cache_miss_tokens": 11,
        "prompt_tokens_details": {"cached_tokens": 3}});
    let last = json!({"id": "c1", "created": 7, "model": "a-model", "choices": [], "usage": usage});
    let chats = [
        ProviderProtocol::OpenAiCompletions,
        ProviderProtocol::DeepSeek,
        ProviderProtocol::OpenRouter,
    ];
    for protocol in chats {
        // Words, cut by a limit: the reason is kept.
        let parts = [
            chunk(json!({"role": "assistant", "content": ""}), Value::Null),
            chunk(json!({"content": "Bed 4 ", "reasoning": null}), Value::Null),
            chunk(json!({"content": "is dry — "}), Value::Null),
            chunk(json!({"content": "über 3 °C"}), Value::Null),
            chunk(json!({}), json!("length")),
            last.clone(),
        ];
        let whole = json!({"role": "assistant", "content": "Bed 4 is dry — über 3 °C"});
        same(
            protocol,
            SSE,
            data(&parts, true),
            chat(whole, "length", &usage),
        )
        .await;

        // Two tools, their arguments in pieces.
        let call = |index: u64, id: &str, name: &str, arguments: &str| {
            json!({"index": index, "id": id, "type": "function",
                   "function": {"name": name, "arguments": arguments}})
        };
        let more = |index: u64, arguments: &str| json!({"tool_calls": [{"index": index, "function": {"arguments": arguments}}]});
        let parts = [
            chunk(
                json!({"role": "assistant", "content": null,
                "tool_calls": [call(0, "t0", "search", "")]}),
                Value::Null,
            ),
            chunk(more(0, "{\"query\":"), Value::Null),
            chunk(more(0, "\"beds\"}"), Value::Null),
            chunk(
                json!({"tool_calls": [call(1, "t1", "search", "{\"que")]}),
                Value::Null,
            ),
            chunk(more(1, "ry\":\"rain\"}"), Value::Null),
            chunk(json!({}), json!("tool_calls")),
            last.clone(),
        ];
        let whole = json!({"role": "assistant", "content": "", "tool_calls": [
            {"index": 0, "id": "t0", "type": "function",
             "function": {"name": "search", "arguments": "{\"query\":\"beds\"}"}},
            {"index": 1, "id": "t1", "type": "function",
             "function": {"name": "search", "arguments": "{\"query\":\"rain\"}"}}]});
        same(
            protocol,
            SSE,
            data(&parts, true),
            chat(whole, "tool_calls", &usage),
        )
        .await;
    }

    // A thought before the words, as each of them calls it. No [DONE]: that
    // it said how it ended is enough.
    for (protocol, name) in [
        (ProviderProtocol::OpenAiCompletions, "reasoning_content"),
        (ProviderProtocol::DeepSeek, "reasoning_content"),
        (ProviderProtocol::OpenRouter, "reasoning"),
    ] {
        let parts = [
            chunk(
                json!({"role": "assistant", "content": "", name: "Rain "}),
                Value::Null,
            ),
            chunk(json!({name: "came."}), Value::Null),
            chunk(json!({"content": "No."}), json!("stop")),
            last.clone(),
        ];
        let whole = json!({"role": "assistant", "content": "No.", name: "Rain came."});
        same(
            protocol,
            SSE,
            data(&parts, false),
            chat(whole, "stop", &usage),
        )
        .await;
    }
    // What OpenRouter wants back with the next question, signature and all.
    let piece = |text: Value, signature: Value| {
        json!({"reasoning": text, "reasoning_details": [{"type": "reasoning.text", "index": 0,
               "format": "anthropic-claude-v1", "text": text, "signature": signature}]})
    };
    let parts = [
        chunk(piece(json!("Rain "), Value::Null), Value::Null),
        chunk(piece(json!("came."), Value::Null), Value::Null),
        chunk(piece(Value::Null, json!("s1gned")), Value::Null),
        chunk(json!({"content": "No."}), json!("stop")),
        last,
    ];
    let whole = json!({"role": "assistant", "content": "No.", "reasoning": "Rain came.",
        "reasoning_details": [{"type": "reasoning.text", "index": 0, "text": "Rain came.",
                               "format": "anthropic-claude-v1", "signature": "s1gned"}]});
    same(
        ProviderProtocol::OpenRouter,
        SSE,
        data(&parts, true),
        chat(whole, "stop", &usage),
    )
    .await;
}

#[tokio::test]
async fn ollama_and_gemini_answer_live_too() {
    let line = |message: Value| {
        json!({"model": "a-model", "created_at": "2026-12-22T10:00:00Z",
                                       "message": message, "done": false})
    };
    let call = json!([{"function": {"name": "search", "arguments": {"query": "beds"}}}]);
    let end = |message: Value| {
        json!({"model": "a-model", "created_at": "2026-12-22T10:00:09Z",
        "message": message, "done": true, "done_reason": "length",
        "prompt_eval_count": 11, "eval_count": 5})
    };
    let text = [
        line(json!({"role": "assistant", "content": "", "thinking": "Rain "})),
        line(json!({"role": "assistant", "content": "", "thinking": "came."})),
        line(json!({"role": "assistant", "content": "Bed 4 "})),
        line(json!({"role": "assistant", "content": "is dry über alles"})),
        line(json!({"role": "assistant", "content": "", "tool_calls": call})),
        end(json!({"role": "assistant", "content": ""})),
    ]
    .map(|line| format!("{line}\n"))
    .concat();
    // The network cuts it where it likes, in the middle of a letter too.
    let cut = text.find('ü').expect("a letter of two bytes") - 7;
    let (one, two) = text.split_at(cut);
    let frames = vec![
        ScriptedFrame::now(one),
        ScriptedFrame::after(Duration::from_millis(30), two),
    ];
    let whole = end(
        json!({"role": "assistant", "content": "Bed 4 is dry über alles",
                           "thinking": "Rain came.", "tool_calls": call}),
    );
    same(
        ProviderProtocol::Ollama,
        "application/x-ndjson",
        frames,
        whole,
    )
    .await;

    let part = |parts: Value, finish: Option<&str>| {
        let mut candidate = json!({"content": {"parts": parts, "role": "model"}, "index": 0});
        if let Some(finish) = finish {
            candidate["finishReason"] = json!(finish);
        }
        json!({"candidates": [candidate], "modelVersion": "a-model", "responseId": "r1",
               "usageMetadata": {"promptTokenCount": 11, "candidatesTokenCount": 5,
                                 "totalTokenCount": 16}})
    };
    let call = json!({"functionCall": {"name": "search", "args": {"query": "beds"}},
                      "thoughtSignature": "c2lnbmVk"});
    let parts = [
        part(json!([{"text": "Rain ", "thought": true}]), None),
        part(json!([{"text": "came.", "thought": true}]), None),
        part(json!([{"text": "Bed 4 "}]), None),
        part(json!([{"text": "is dry."}, call]), Some("STOP")),
    ];
    let whole = part(
        json!([{"text": "Rain came.", "thought": true}, {"text": "Bed 4 is dry."}, call]),
        Some("STOP"),
    );
    same(ProviderProtocol::Gemini, SSE, data(&parts, false), whole).await;
}

/// Half an answer is no answer, however it came to be half.
#[tokio::test]
async fn an_answer_that_breaks_off_is_a_failure_and_never_a_short_answer() {
    let half = [chunk(
        json!({"role": "assistant", "content": "Bed 4 "}),
        Value::Null,
    )];
    let chat = ProviderProtocol::OpenAiCompletions;
    let (out, sink, _) = streamed(chat, vec![reply(SSE, data(&half, false))]).await;
    assert!(
        matches!(out, Err(LlmError::StreamInterrupted { .. })),
        "{out:?}"
    );
    assert_eq!(sink.text(), ["Bed 4 "], "what came was shown");

    let mut frames = data(&half, false);
    frames.push(ScriptedFrame::now("data: {\"choices\":[{\"del\n\n"));
    let (out, ..) = streamed(chat, vec![reply(SSE, frames)]).await;
    assert!(
        matches!(out, Err(LlmError::StreamInterrupted { .. })),
        "{out:?}"
    );

    let line = json!({"model": "a-model", "created_at": "t", "done": false,
                      "message": {"role": "assistant", "content": "Bed 4 "}});
    let frames = vec![ScriptedFrame::now(format!("{line}\n"))];
    let (out, ..) = streamed(
        ProviderProtocol::Ollama,
        vec![reply("application/x-ndjson", frames)],
    )
    .await;
    assert!(
        matches!(out, Err(LlmError::StreamInterrupted { .. })),
        "{out:?}"
    );

    // A provider that gives up in the middle is heard: its reason decides
    // what is done about it, as if it had refused at once.
    let mut parts = half.to_vec();
    parts.push(json!({"error": {"code": 429, "message": "Rate limit exceeded"}, "choices": []}));
    let (out, ..) = streamed(
        ProviderProtocol::OpenRouter,
        vec![reply(SSE, data(&parts, true))],
    )
    .await;
    assert!(matches!(out, Err(LlmError::RateLimited { .. })), "{out:?}");
}

/// Comments that keep the line open are not the model saying something.
#[tokio::test]
async fn a_model_that_falls_silent_is_not_waited_for_forever() {
    let mut frames = data(&[chunk(json!({"content": "Bed"}), Value::Null)], false);
    let still = || ScriptedFrame::after(Duration::from_millis(300), ": still here\n\n");
    frames.extend(std::iter::repeat_with(still).take(20));
    let (base_url, _) = serve_each(vec![reply(SSE, frames)]).await;
    let provider = provider(ProviderProtocol::OpenAiCompletions, &base_url, 1);
    let began = std::time::Instant::now();
    let sink = Arc::new(DeltaRecorder::default());
    let out = provider.complete_with_tools_streaming(asked(), sink).await;
    assert!(
        matches!(out, Err(LlmError::StreamInterrupted { .. })),
        "{out:?}"
    );
    assert!(
        began.elapsed() < Duration::from_secs(3),
        "{:?}",
        began.elapsed()
    );

    // One that keeps talking may take longer than that in all.
    let words = (0..6).map(|n| {
        ScriptedFrame::data(chunk(json!({"content": format!("{n} ")}), Value::Null))
            .delayed(Duration::from_millis(300))
    });
    let end = ScriptedFrame::data(chunk(json!({}), json!("stop")));
    let (base_url, _) = serve_each(vec![reply(SSE, words.chain([end]).collect())]).await;
    let provider = self::provider(ProviderProtocol::OpenAiCompletions, &base_url, 1);
    let sink = Arc::new(DeltaRecorder::default());
    let out = provider.complete_with_tools_streaming(asked(), sink).await;
    assert_eq!(
        out.expect("a slow answer").content.as_deref(),
        Some("0 1 2 3 4 5 ")
    );
}

/// Some servers know nothing of streams. They are asked for the whole answer,
/// and from then on for nothing else.
#[tokio::test]
async fn a_server_that_does_not_stream_is_asked_for_the_whole_answer() {
    let message = json!({"role": "assistant", "content": "Bed 4 is dry."});
    let whole = || {
        let body = chat(message.clone(), "stop", &Value::Null).to_string();
        reply(JSON, vec![ScriptedFrame::now(body)])
    };
    let refusal = Reply {
        status: 400,
        content_type: JSON,
        frames: vec![ScriptedFrame::now(
            json!({"error": {"message": "stream_options is not supported"}}).to_string(),
        )],
    };
    let (base_url, receivers) = serve_each(vec![refusal, whole(), whole()]).await;
    let provider = provider(ProviderProtocol::OpenAiCompletions, &base_url, 5);
    for _ in 0..2 {
        let sink = Arc::new(DeltaRecorder::default());
        let out = provider.complete_with_tools_streaming(asked(), sink).await;
        assert_eq!(
            out.expect("its answer").content.as_deref(),
            Some("Bed 4 is dry.")
        );
    }
    let mut asked_for = Vec::new();
    for receiver in receivers {
        asked_for.push(captured(receiver).await.body["stream"] == true);
    }
    assert_eq!(asked_for, [true, false, false]);

    // One that answers whole all the same is taken at its word.
    let (out, ..) = streamed(ProviderProtocol::OpenAiCompletions, vec![whole()]).await;
    let out = out.expect("its answer");
    assert_eq!(out.content.as_deref(), Some("Bed 4 is dry."));
    assert_eq!(out.finish_reason, FinishReason::Stop);

    // Any other refusal is the refusal it always was, and asked once.
    let full = Reply {
        status: 400,
        content_type: JSON,
        frames: vec![ScriptedFrame::now(
            json!({"error": {"message": "maximum context length is 8192 tokens"}}).to_string(),
        )],
    };
    let (out, ..) = streamed(ProviderProtocol::OpenAiCompletions, vec![full]).await;
    assert!(
        matches!(out, Err(LlmError::ContextLengthExceeded { .. })),
        "{out:?}"
    );
}

#[tokio::test]
async fn arguments_that_are_no_json_are_told_and_cost_no_answer() {
    let usage = json!({"prompt_tokens": 11, "completion_tokens": 5, "total_tokens": 16,
        "prompt_cache_hit_tokens": 0, "prompt_cache_miss_tokens": 11});
    let call = |arguments: &str| {
        json!({"role": "assistant", "content": "Let me look.", "tool_calls": [
            {"index": 0, "id": "t1", "type": "function",
             "function": {"name": "search", "arguments": arguments}}]})
    };
    let chats = [
        ProviderProtocol::OpenAiCompletions,
        ProviderProtocol::DeepSeek,
        ProviderProtocol::OpenRouter,
    ];
    // What the model wrote, what is read of it, and whether it is told.
    let written = [
        ("rain in may", json!({}), true),
        (r#"{"query": "rai"#, json!({}), true),
        (
            r#"{"query": "rain"}</tool>"#,
            json!({"query": "rain"}),
            false,
        ),
        ("", json!({}), false),
    ];
    for protocol in chats {
        for (raw, read, told) in &written {
            let cost = json!({"id": "c1", "created": 7, "model": "a-model", "choices": [],
                              "usage": usage});
            let parts = [chunk(call(raw), json!("tool_calls")), cost];
            let (live, ..) = streamed(protocol, vec![reply(SSE, data(&parts, true))]).await;
            let whole = chat(call(raw), "tool_calls", &usage).to_string();
            let whole = vec![reply(JSON, vec![ScriptedFrame::now(whole)])];
            let (base_url, _) = serve_each(whole).await;
            let provider = provider(protocol, &base_url, 5);
            let plain = provider.complete_with_tools(asked()).await;
            for answer in [live, plain] {
                let answer = answer.unwrap_or_else(|error| panic!("{protocol:?} {raw}: {error}"));
                assert_eq!(answer.content.as_deref(), Some("Let me look."));
                let [call] = answer.tool_calls.as_slice() else {
                    panic!("{protocol:?} {raw}: {:?}", answer.tool_calls);
                };
                assert_eq!((call.name.as_str(), &call.arguments), ("search", read));
                let why = call.arguments_parse_error.as_deref();
                assert_eq!(why.is_some_and(|why| why.contains(raw)), *told, "{why:?}");
            }
        }
    }
}
