//! Buffered completions: bounded by the adapter's own deadline (not a 60 s
//! HTTP total timeout), and reported as alive to a streaming caller.

use super::*;

/// A rig model that answers after `delay`.
#[derive(Clone)]
struct SlowCompletionModel {
    delay: Duration,
}

impl CompletionModel for SlowCompletionModel {
    type Response = serde_json::Value;
    type StreamingResponse = ();
    type Client = ();

    fn make(_client: &Self::Client, _model: impl Into<String>) -> Self {
        unimplemented!("constructed directly in tests")
    }

    async fn completion(
        &self,
        _request: RigRequest,
    ) -> Result<rig::completion::CompletionResponse<Self::Response>, CompletionError> {
        tokio::time::sleep(self.delay).await;
        Ok(rig::completion::CompletionResponse {
            choice: OneOrMany::one(AssistantContent::text("done")),
            usage: RigUsage::new(),
            raw_response: serde_json::json!({}),
            message_id: None,
        })
    }

    async fn stream(
        &self,
        _request: RigRequest,
    ) -> Result<StreamingCompletionResponse<Self::StreamingResponse>, CompletionError> {
        Err(CompletionError::ProviderError(
            "streaming path must not be used".to_string(),
        ))
    }
}

fn slow_adapter(delay_secs: u64) -> RigAdapter<SlowCompletionModel> {
    RigAdapter::new(
        SlowCompletionModel {
            delay: Duration::from_secs(delay_secs),
        },
        "slow-model",
    )
}

fn request() -> CompletionRequest {
    CompletionRequest::new(vec![ChatMessage::user("hi")])
}

fn tool_request() -> ToolCompletionRequest {
    ToolCompletionRequest::new(vec![ChatMessage::user("hi")], vec![])
}

#[derive(Default)]
struct ProgressCountingSink {
    reports: AtomicUsize,
}

#[async_trait]
impl CompletionStreamSink for ProgressCountingSink {
    async fn text_delta(&self, _delta: String) {}

    async fn progress(&self) {
        self.reports.fetch_add(1, Ordering::Relaxed);
    }
}

#[test]
fn buffered_timeout_raises_only_the_default_request_timeout() {
    use crate::config::{
        BUFFERED_COMPLETION_TIMEOUT_SECS, DEFAULT_REQUEST_TIMEOUT_SECS, buffered_completion_timeout,
    };

    assert_eq!(
        buffered_completion_timeout(DEFAULT_REQUEST_TIMEOUT_SECS),
        Duration::from_secs(BUFFERED_COMPLETION_TIMEOUT_SECS)
    );
    // An explicit setting is kept, shorter or longer.
    assert_eq!(buffered_completion_timeout(2), Duration::from_secs(2));
    assert_eq!(buffered_completion_timeout(900), Duration::from_secs(900));
}

/// Regression: every rig-backed route (OpenAI-compatible, OpenRouter,
/// DeepSeek, Ollama, Gemini key) is buffered, and its HTTP client carried the
/// 60 s default as a total timeout, so any answer that took longer was cut.
#[tokio::test(start_paused = true)]
async fn buffered_completion_outlives_the_default_request_timeout() {
    let adapter =
        slow_adapter(120).with_request_timeout(crate::config::DEFAULT_REQUEST_TIMEOUT_SECS);

    let response = adapter
        .complete(request())
        .await
        .expect("a two-minute answer must not be cut at 60 s");
    assert_eq!(response.content, "done");
    let response = adapter
        .complete_with_tools(tool_request())
        .await
        .expect("a two-minute tool answer must not be cut at 60 s");
    assert_eq!(response.content.as_deref(), Some("done"));
}

#[tokio::test(start_paused = true)]
async fn buffered_completion_is_still_bounded() {
    // Default: the buffered ceiling.
    let started = tokio::time::Instant::now();
    let error = slow_adapter(3_600)
        .with_request_timeout(crate::config::DEFAULT_REQUEST_TIMEOUT_SECS)
        .complete_with_tools(tool_request())
        .await
        .expect_err("a hung provider must be cut off");
    assert!(
        matches!(&error, LlmError::RequestFailed { reason, .. } if reason.contains("timed out after 300 seconds")),
        "unexpected error: {error:?}"
    );
    assert_eq!(started.elapsed(), Duration::from_secs(300));

    // An explicit shorter request timeout is honoured.
    let started = tokio::time::Instant::now();
    slow_adapter(3_600)
        .with_request_timeout(2)
        .complete(request())
        .await
        .expect_err("an explicit 2 s timeout must apply");
    assert_eq!(started.elapsed(), Duration::from_secs(2));

    // An adapter built without the factory call is bounded all the same.
    slow_adapter(3_600)
        .complete(request())
        .await
        .expect_err("no adapter is unbounded");
}

/// A streaming caller of a buffered adapter hears that the call is alive, so
/// the host's idle watchdog does not kill it; the reports end with the call's
/// own deadline, so a hung provider is not kept alive for ever.
#[tokio::test(start_paused = true)]
async fn buffered_call_reports_progress_to_a_streaming_caller_until_its_deadline() {
    let sink = Arc::new(ProgressCountingSink::default());
    slow_adapter(120)
        .complete_with_tools_streaming(tool_request(), sink.clone())
        .await
        .expect("answer arrives");
    // Every 20 s over 120 s; the answer wins the tie on the last tick.
    assert_eq!(sink.reports.load(Ordering::Relaxed), 5);

    let sink = Arc::new(ProgressCountingSink::default());
    slow_adapter(120)
        .complete_streaming(request(), sink.clone())
        .await
        .expect("answer arrives");
    assert_eq!(sink.reports.load(Ordering::Relaxed), 5);

    let sink = Arc::new(ProgressCountingSink::default());
    slow_adapter(3_600)
        .with_request_timeout(50)
        .complete_with_tools_streaming(tool_request(), sink.clone())
        .await
        .expect_err("the deadline ends the call");
    assert_eq!(sink.reports.load(Ordering::Relaxed), 2);
}

/// A rig model that streams one tool call's arguments in two fragments.
#[derive(Clone)]
struct ToolDeltaStreamingModel;

impl CompletionModel for ToolDeltaStreamingModel {
    type Response = serde_json::Value;
    type StreamingResponse = ();
    type Client = ();

    fn make(_client: &Self::Client, _model: impl Into<String>) -> Self {
        Self
    }

    async fn completion(
        &self,
        _request: RigRequest,
    ) -> Result<rig::completion::CompletionResponse<Self::Response>, CompletionError> {
        Err(CompletionError::ProviderError(
            "non-streaming path must not be used".to_string(),
        ))
    }

    async fn stream(
        &self,
        _request: RigRequest,
    ) -> Result<StreamingCompletionResponse<Self::StreamingResponse>, CompletionError> {
        let fragment = |text: &str| {
            Ok(RawStreamingChoice::ToolCallDelta {
                id: "call-1".to_string(),
                internal_call_id: "internal-1".to_string(),
                content: rig::streaming::ToolCallDeltaContent::Delta(text.to_string()),
            })
        };
        let stream = futures::stream::iter(vec![
            fragment("{\"query\":"),
            fragment("\"ironclaw\"}"),
            Ok(RawStreamingChoice::ToolCall(RawStreamingToolCall::new(
                "call-1".to_string(),
                "search".to_string(),
                serde_json::json!({"query": "ironclaw"}),
            ))),
            Ok(RawStreamingChoice::FinalResponse(())),
        ]);
        Ok(StreamingCompletionResponse::stream(Box::pin(stream)))
    }
}

#[tokio::test]
async fn native_stream_reports_tool_argument_fragments_as_progress() {
    let sink = Arc::new(ProgressCountingSink::default());
    let adapter =
        with_native_streaming(RigAdapter::new(ToolDeltaStreamingModel, "tool-delta-model"));
    adapter
        .complete_with_tools_streaming(tool_request(), sink.clone())
        .await
        .expect("stream completes");
    assert_eq!(sink.reports.load(Ordering::Relaxed), 2);
}
