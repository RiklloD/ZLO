// arch-exempt: large_file, Codex provider-wire logic still lacks a dedicated owner/module aggregation; one match arm is forced by the new Role::HostReminder variant (#6985), with no new concern in this file, plan #6985
//! OpenAI Codex Responses API client.
//!
//! Implements `LlmProvider` using the Responses API at
//! `chatgpt.com/backend-api/codex/responses` -- the endpoint that works
//! with ChatGPT subscription OAuth tokens.
//!
//! This mirrors OpenClaw's Responses API flow translated to Rust.

use async_trait::async_trait;
use eventsource_stream::Eventsource;
use futures::{Stream, StreamExt};
use reqwest::Client;
use rust_decimal::Decimal;
use serde::Deserialize;
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::RwLock;

use crate::error::LlmError;
use crate::provider::{
    ChatMessage, CompletionRequest, CompletionResponse, CompletionStreamSink, ContentPart,
    FinishReason, LlmProvider, ModelMetadata, Role, ToolCall, ToolCompletionRequest,
    ToolCompletionResponse, ToolDefinition, prompt_cache_key_from_metadata,
};

/// OpenAI Codex Responses API provider.
///
/// Sends requests to `{api_base_url}/responses` using SSE streaming,
/// with JWT-based auth headers matching OpenClaw's approach.
/// Token + account ID pair, updated atomically.
struct AuthState {
    token: String,
    account_id: String,
}

pub struct OpenAiCodexProvider {
    client: Client,
    stream_idle_timeout: Duration,
    model: String,
    api_base_url: String,
    auth: RwLock<AuthState>,
    unsupported_params: HashSet<String>,
    route: ResponsesRoute,
    /// Operator-configured headers (e.g. `OpenAI-Organization`,
    /// `OpenAI-Project`) sent on every API-key request.
    extra_headers: reqwest::header::HeaderMap,
    /// `GET {api_base_url}/models` discovery for the API-key route; the
    /// subscription routes list the plan's models from the Codex cache.
    models_endpoint: Option<crate::rig_adapter::ModelsEndpoint>,
}

/// Which Responses API route (and so which auth, wire extras, and billing)
/// this provider speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ResponsesRoute {
    /// ChatGPT backend (`chatgpt.com/backend-api/codex`): JWT with a
    /// `chatgpt-account-id` header; subscription-billed.
    ChatGptBackend,
    /// Sign in with ChatGPT plan usage on the public API: no account header,
    /// function tools grouped in one namespace (the route's requirement);
    /// subscription-billed.
    Plan,
    /// OpenAI platform API key (`OPENAI_API_KEY`) on the public API: Bearer
    /// key, plain function tools, `max_output_tokens`/`temperature`/
    /// JSON-object mode honored, billed per token.
    ApiKey,
}

/// The namespace plan-mode requests group IronClaw's function tools in.
const PLAN_TOOL_NAMESPACE: &str = "ironclaw";

impl OpenAiCodexProvider {
    /// Create a new provider.
    ///
    /// Extracts the `chatgpt_account_id` from the JWT token.
    /// `request_timeout_secs` bounds the wait for streaming response headers and
    /// the idle gap between SSE events. The client has no overall request timeout,
    /// so an active stream can run longer than this interval.
    pub fn new(
        model: &str,
        api_base_url: &str,
        token: &str,
        request_timeout_secs: u64,
    ) -> Result<Self, LlmError> {
        let account_id = extract_account_id(token)?;
        Self::build(model, api_base_url, token, account_id, request_timeout_secs)
    }

    /// A provider on the Sign in with ChatGPT route. Plan tokens carry no
    /// `chatgpt_account_id` claim, so nothing is extracted.
    pub fn new_plan(
        model: &str,
        api_base_url: &str,
        token: &str,
        request_timeout_secs: u64,
    ) -> Result<Self, LlmError> {
        let mut provider = Self::build(
            model,
            api_base_url,
            token,
            String::new(),
            request_timeout_secs,
        )?;
        provider.route = ResponsesRoute::Plan;
        Ok(provider)
    }

    /// A provider for an OpenAI platform API key on the public Responses API
    /// (`{api_base_url}/responses`). Streams natively (SSE) with exact finish
    /// reasons, round-trips encrypted reasoning items, and sends the derived
    /// `prompt_cache_key`. `request_timeout_secs` bounds response headers and
    /// the idle gap between SSE events; there is no total wall-clock cap.
    pub(crate) fn new_api_key(
        model: &str,
        api_base_url: &str,
        api_key: &str,
        request_timeout_secs: u64,
    ) -> Result<Self, LlmError> {
        let mut provider = Self::build(
            model,
            api_base_url,
            api_key,
            String::new(),
            request_timeout_secs,
        )?;
        provider.route = ResponsesRoute::ApiKey;
        provider.models_endpoint = Some(crate::rig_adapter::ModelsEndpoint {
            provider_id: provider.provider_label().to_string(),
            url: format!("{}/models", provider.api_base_url),
            auth: crate::rig_adapter::ModelsAuth::Bearer(api_key.to_string()),
            shape: crate::rig_adapter::ModelsShape::OpenAiData,
            extra_headers: reqwest::header::HeaderMap::new(),
        });
        provider.client = crate::url_check::build_http_client(
            provider.provider_label(),
            api_base_url,
            crate::config::hardened_streaming_client_builder(),
        )?;
        Ok(provider)
    }

    /// Identity reported in typed errors and `provider_id()`.
    fn provider_label(&self) -> &'static str {
        match self.route {
            ResponsesRoute::ApiKey => "openai",
            ResponsesRoute::ChatGptBackend | ResponsesRoute::Plan => "openai_codex",
        }
    }

    /// For the API-key route, carry the request's sampling limits and native
    /// JSON-object mode onto the Responses body. The subscription routes
    /// keep their established wire shape (the ChatGPT backend rejects these
    /// fields).
    fn apply_api_key_request_options(
        &self,
        body: &mut serde_json::Value,
        max_tokens: Option<u32>,
        temperature: Option<f32>,
        response_format: Option<&crate::provider::CompletionResponseFormat>,
    ) {
        if self.route != ResponsesRoute::ApiKey {
            return;
        }
        if let Some(max_tokens) = max_tokens {
            body["max_output_tokens"] = serde_json::json!(max_tokens);
        }
        let model = body["model"].as_str().unwrap_or(&self.model).to_string();
        // The public API takes `reasoning` and `text.verbosity` only on
        // reasoning models (o-series, GPT-5+); a non-reasoning model
        // (`gpt-4.1`, `gpt-4o`) rejects them, and reasoning models in turn
        // reject a sampling temperature.
        if !crate::reasoning_effort::openai_reasoning(&model) {
            if let Some(object) = body.as_object_mut() {
                object.remove("reasoning");
                object.remove("include");
            }
            if let Some(text) = body
                .get_mut("text")
                .and_then(serde_json::Value::as_object_mut)
            {
                text.remove("verbosity");
            }
            if body["text"]
                .as_object()
                .is_some_and(serde_json::Map::is_empty)
                && let Some(object) = body.as_object_mut()
            {
                object.remove("text");
            }
            if let Some(temperature) = temperature {
                body["temperature"] = serde_json::json!(temperature);
            }
        }
        if matches!(
            response_format,
            Some(crate::provider::CompletionResponseFormat::JsonObject)
        ) {
            body["text"]["format"] = serde_json::json!({ "type": "json_object" });
        }
    }

    fn ensure_response_format_supported(
        &self,
        format: Option<&crate::provider::CompletionResponseFormat>,
    ) -> Result<(), LlmError> {
        if self.route == ResponsesRoute::ApiKey {
            return Ok(());
        }
        crate::provider::ensure_openai_responses_response_format_supported(
            format,
            self.provider_label(),
        )
    }

    fn build(
        model: &str,
        api_base_url: &str,
        token: &str,
        account_id: String,
        request_timeout_secs: u64,
    ) -> Result<Self, LlmError> {
        Ok(Self {
            client: crate::config::hardened_streaming_client_builder()
                .build()
                .map_err(|e| LlmError::RequestFailed {
                    provider: "openai_codex".to_string(),
                    reason: format!("Failed to create HTTP client: {e}"),
                })?,
            stream_idle_timeout: Duration::from_secs(request_timeout_secs),
            model: model.to_string(),
            api_base_url: api_base_url.trim_end_matches('/').to_string(),
            auth: RwLock::new(AuthState {
                token: token.to_string(),
                account_id,
            }),
            unsupported_params: HashSet::new(),
            route: ResponsesRoute::ChatGptBackend,
            extra_headers: reqwest::header::HeaderMap::new(),
            models_endpoint: None,
        })
    }

    /// Operator-configured headers for the API-key route (organization /
    /// project selection, gateways). Applied before the provider's own auth
    /// and protocol headers, which always win.
    pub(crate) fn with_extra_headers(mut self, headers: reqwest::header::HeaderMap) -> Self {
        if let Some(endpoint) = self.models_endpoint.as_mut() {
            endpoint.extra_headers = headers.clone();
        }
        self.extra_headers = headers;
        self
    }

    pub(crate) fn with_unsupported_params(mut self, unsupported_params: Vec<String>) -> Self {
        self.unsupported_params = unsupported_params.into_iter().collect();
        self
    }

    /// Update the access token after a refresh.
    pub async fn update_token(&self, token: &str) -> Result<(), LlmError> {
        let account_id = if self.route == ResponsesRoute::ChatGptBackend {
            extract_account_id(token)?
        } else {
            String::new()
        };
        *self.auth.write().await = AuthState {
            token: token.to_string(),
            account_id,
        };
        tracing::debug!("Updated Codex provider token");
        Ok(())
    }

    /// Build request headers matching OpenClaw's `buildHeaders`.
    async fn build_headers(&self) -> Result<reqwest::header::HeaderMap, LlmError> {
        use reqwest::header::{
            ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue, USER_AGENT,
        };

        let auth = self.auth.read().await;

        let mut headers: HeaderMap = self.extra_headers.clone();
        headers.insert(
            AUTHORIZATION,
            HeaderValue::from_str(&format!("Bearer {}", auth.token)).map_err(|e| {
                LlmError::RequestFailed {
                    provider: self.provider_label().to_string(),
                    reason: format!("Invalid token for header: {e}"),
                }
            })?,
        );
        if self.route == ResponsesRoute::ChatGptBackend {
            headers.insert(
                HeaderName::from_static("chatgpt-account-id"),
                HeaderValue::from_str(&auth.account_id).map_err(|e| LlmError::RequestFailed {
                    provider: "openai_codex".to_string(),
                    reason: format!("Invalid account ID for header: {e}"),
                })?,
            );
            headers.insert(
                HeaderName::from_static("openai-beta"),
                HeaderValue::from_static("responses=experimental"),
            );
        }
        headers.insert(
            HeaderName::from_static("originator"),
            HeaderValue::from_static("ironclaw"),
        );
        headers.insert(
            USER_AGENT,
            HeaderValue::from_static(concat!("ironclaw/", env!("CARGO_PKG_VERSION"))),
        );
        headers.insert(ACCEPT, HeaderValue::from_static("text/event-stream"));
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));

        Ok(headers)
    }

    /// The model a request runs: its override (a plan model the picker
    /// chose), else the configured one.
    fn request_model<'a>(&'a self, requested: Option<&'a str>) -> &'a str {
        crate::provider::normalized_model_override(requested).unwrap_or(&self.model)
    }

    /// Build the request body for the Responses API.
    fn build_request_body(
        &self,
        model: &str,
        messages: &[ChatMessage],
        tools: Option<&[ToolDefinition]>,
        tool_choice: Option<&str>,
        response_format: Option<&crate::provider::CompletionResponseFormat>,
        metadata: &std::collections::HashMap<String, String>,
    ) -> serde_json::Value {
        // Separate system messages into `instructions`
        let instructions: String = messages
            .iter()
            .filter(|m| m.role == Role::System)
            .map(|m| m.content.as_str())
            .collect::<Vec<_>>()
            .join("\n\n");

        // Convert non-system messages to Responses API format
        let input: Vec<serde_json::Value> = crate::responses_reasoning::input_messages(messages)
            .into_iter()
            .enumerate()
            .flat_map(|(i, m)| convert_message(m, i))
            .collect();

        let mut body = serde_json::json!({
            "model": model,
            "store": false,
            "stream": true,
            "input": input,
            "text": { "verbosity": "medium" },
        });

        if let Some(format) = crate::provider::openai_responses_json_schema_format(response_format)
        {
            body["text"]["format"] = format;
        }

        if crate::reasoning_models::supports_openai_reasoning(model) {
            body["reasoning"] = crate::responses_reasoning::summary_request(metadata);
            body["include"] = serde_json::json!(["reasoning.encrypted_content"]);
        }

        if !instructions.is_empty() {
            body["instructions"] = serde_json::Value::String(instructions);
        }

        if let Some(tools) = tools
            && !tools.is_empty()
        {
            let tools_json: Vec<serde_json::Value> =
                tools.iter().map(convert_tool_definition).collect();
            body["tools"] = serde_json::Value::Array(tools_json);
            body["tool_choice"] = match tool_choice.unwrap_or("auto") {
                mode @ ("auto" | "required" | "none") => serde_json::json!(mode),
                // A named tool: the Responses API object form, using the same
                // sanitized provider-facing name the tools array declares.
                specific => serde_json::json!({
                    "type": "function",
                    "name": sanitize_tool_name(specific),
                }),
            };
            body["parallel_tool_calls"] = serde_json::Value::Bool(true);
        }

        if self.route == ResponsesRoute::Plan {
            namespace_tools(&mut body);
        }

        // Stable per-conversation routing key for OpenAI's prompt cache. Only
        // the thread id qualifies: a per-run key would fragment the cache
        // across a conversation's turns instead of reusing it.
        if let Some(prompt_cache_key) =
            prompt_cache_key_from_metadata(&self.unsupported_params, metadata)
        {
            body["prompt_cache_key"] = serde_json::Value::String(prompt_cache_key);
        }

        body
    }

    /// Send a request; if the server rejects replayed reasoning (an expired
    /// or foreign blob), retry once without it so the turn still runs.
    async fn send_with_reasoning_recovery(
        &self,
        body: serde_json::Value,
        sink: Option<Arc<dyn CompletionStreamSink>>,
    ) -> Result<ParsedResponse, LlmError> {
        // Borrow the body for the first attempt; only a rejected replay pays
        // for rewriting it, and that rewrite reuses the owned body in place.
        if !has_reasoning_items(&body) {
            return self.send_request_with_sink(&body, sink).await;
        }
        match self.send_request_with_sink(&body, sink.clone()).await {
            Err(LlmError::RequestFailed { reason, .. })
                if reason.contains("encrypted_content") || reason.contains("reasoning") =>
            {
                tracing::debug!(%reason, "replayed codex reasoning rejected; retrying without it");
                let mut stripped = body;
                strip_reasoning_items(&mut stripped);
                self.send_request_with_sink(&stripped, sink).await
            }
            other => other,
        }
    }

    /// Send a request and parse the SSE response stream.
    async fn send_request_with_sink(
        &self,
        body: &serde_json::Value,
        sink: Option<Arc<dyn CompletionStreamSink>>,
    ) -> Result<ParsedResponse, LlmError> {
        let url = format!("{}/responses", self.api_base_url);
        let headers = self.build_headers().await?;
        // Errors name the model this request asked for, not the default.
        let model = body["model"].as_str().unwrap_or(&self.model).to_string();

        tracing::debug!(
            url = %url,
            model = %model,
            "Sending Responses API request"
        );

        let response = tokio::time::timeout(
            self.stream_idle_timeout,
            self.client.post(&url).headers(headers).json(body).send(),
        )
        .await
        .map_err(|_| LlmError::RequestFailed {
            provider: self.provider_label().to_string(),
            reason: format!(
                "timed out waiting {}s for streaming response headers",
                self.stream_idle_timeout.as_secs()
            ),
        })?
        .map_err(|e| LlmError::RequestFailed {
            provider: self.provider_label().to_string(),
            reason: format!("HTTP request failed: {e}"),
        })?;

        let status = response.status();
        if !status.is_success() {
            // Extract Retry-After header before consuming the response body.
            // Supports both delay-seconds (RFC 7231 §7.1.3) and HTTP-date formats.
            let retry_after = response
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| {
                    if let Ok(secs) = v.trim().parse::<u64>() {
                        return Some(std::time::Duration::from_secs(secs));
                    }
                    if let Ok(dt) = chrono::DateTime::parse_from_rfc2822(v.trim()) {
                        let now = chrono::Utc::now();
                        let delta = dt.signed_duration_since(now);
                        return Some(std::time::Duration::from_secs(
                            delta.num_seconds().max(0) as u64
                        ));
                    }
                    None
                });

            // silent-ok: the bounded provider error body is diagnostic only;
            // status-based classification remains authoritative if reading it
            // times out or fails.
            let response_body = tokio::time::timeout(
                Duration::from_secs(5),
                crate::error::read_bounded_provider_error_body(response),
            )
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default();
            let body_text = String::from_utf8_lossy(&response_body);
            return Err(crate::error::map_provider_http_error(
                crate::error::ProviderHttpError {
                    adapter: if self.route == ResponsesRoute::ApiKey {
                        crate::error::ProductionModelAdapter::OpenAiResponses
                    } else {
                        crate::error::ProductionModelAdapter::OpenAiCodex
                    },
                    model: &model,
                    status: status.as_u16(),
                    body: body_text.as_ref(),
                    retry_after,
                },
            ));
        }

        let stream = response
            .bytes_stream()
            .map(|chunk| chunk.map_err(|error| error.to_string()));
        parse_sse_stream(
            stream,
            self.stream_idle_timeout,
            sink,
            self.provider_label(),
        )
        .await
    }

    async fn complete_inner(
        &self,
        request: CompletionRequest,
        sink: Option<Arc<dyn CompletionStreamSink>>,
    ) -> Result<CompletionResponse, LlmError> {
        self.ensure_response_format_supported(request.response_format.as_ref())?;
        let mut request = request;
        crate::provider::strip_unsupported_completion_params(
            &self.unsupported_params,
            &mut request,
        );
        let mut messages = request.messages;
        crate::provider::sanitize_tool_messages(&mut messages);
        let mut body = self.build_request_body(
            self.request_model(request.model.as_deref()),
            &messages,
            None,
            None,
            request.response_format.as_ref(),
            &request.metadata,
        );
        self.apply_api_key_request_options(
            &mut body,
            request.max_tokens,
            request.temperature,
            request.response_format.as_ref(),
        );
        let parsed = self.send_with_reasoning_recovery(body, sink).await?;

        Ok(CompletionResponse {
            served_by_model: None,
            content: parsed.text_content,
            input_tokens: parsed.input_tokens,
            output_tokens: parsed.output_tokens,
            finish_reason: parsed.finish_reason,
            reasoning: parsed.reasoning,
            cache_read_input_tokens: parsed.cached_input_tokens,
            cache_creation_input_tokens: 0,
            usage_source: ironclaw_host_api::resource::ModelUsageSource::Provider,
        })
    }

    async fn complete_with_tools_inner(
        &self,
        request: ToolCompletionRequest,
        sink: Option<Arc<dyn CompletionStreamSink>>,
    ) -> Result<ToolCompletionResponse, LlmError> {
        self.ensure_response_format_supported(request.response_format.as_ref())?;
        let mut request = request;
        crate::provider::strip_unsupported_tool_params(&self.unsupported_params, &mut request);
        let mut messages = request.messages;
        crate::provider::sanitize_tool_messages(&mut messages);
        let name_map: std::collections::HashMap<String, String> = request
            .tools
            .iter()
            .filter_map(|tool| {
                let sanitized = sanitize_tool_name(&tool.name);
                (sanitized != tool.name).then(|| (sanitized, tool.name.clone()))
            })
            .collect();
        let mut body = self.build_request_body(
            self.request_model(request.model.as_deref()),
            &messages,
            Some(&request.tools),
            request.tool_choice.as_deref(),
            request.response_format.as_ref(),
            &request.metadata,
        );
        self.apply_api_key_request_options(
            &mut body,
            request.max_tokens,
            request.temperature,
            request.response_format.as_ref(),
        );
        let mut parsed = self.send_with_reasoning_recovery(body, sink).await?;

        for tool_call in &mut parsed.tool_calls {
            if let Some(original) = name_map.get(&tool_call.name) {
                tool_call.name = original.clone();
            }
        }
        crate::tool_schema::strip_unset_optional_fields(
            &mut parsed.tool_calls,
            &request.tools,
            crate::tool_schema::PlaceholderStrippingMode::NullAndEmptyStrings,
        );
        // `parse_sse_response` already resolved the provider's own status
        // against the parsed tool calls: a clean stop with calls is
        // `ToolUse`, while a truncated (`Length`) or filtered response stays
        // what the provider said so its partial calls are never executed.
        let finish_reason = parsed.finish_reason;

        Ok(ToolCompletionResponse {
            served_by_model: None,
            content: (!parsed.text_content.is_empty()).then_some(parsed.text_content),
            tool_calls: parsed.tool_calls,
            input_tokens: parsed.input_tokens,
            output_tokens: parsed.output_tokens,
            finish_reason,
            cache_read_input_tokens: parsed.cached_input_tokens,
            cache_creation_input_tokens: 0,
            reasoning: parsed.reasoning,
            reasoning_details: None,
        })
    }
}

#[async_trait]
impl LlmProvider for OpenAiCodexProvider {
    fn provider_id(&self) -> String {
        self.provider_label().to_string()
    }

    fn model_name(&self) -> &str {
        &self.model
    }

    fn cost_per_token(&self) -> (Decimal, Decimal) {
        match self.route {
            // API keys are billed per token at the model's list price.
            ResponsesRoute::ApiKey => ironclaw_common::llm_costs::model_cost(&self.model)
                .unwrap_or_else(ironclaw_common::llm_costs::default_cost),
            // Subscription routes are flat-rate.
            ResponsesRoute::ChatGptBackend | ResponsesRoute::Plan => (Decimal::ZERO, Decimal::ZERO),
        }
    }

    fn calculate_cost(&self, input_tokens: u32, output_tokens: u32) -> Decimal {
        let (input, output) = self.cost_per_token();
        input * Decimal::from(input_tokens) + output * Decimal::from(output_tokens)
    }

    async fn complete(&self, request: CompletionRequest) -> Result<CompletionResponse, LlmError> {
        self.complete_inner(request, None).await
    }

    async fn complete_streaming(
        &self,
        request: CompletionRequest,
        sink: Arc<dyn CompletionStreamSink>,
    ) -> Result<CompletionResponse, LlmError> {
        self.complete_inner(request, Some(sink)).await
    }

    async fn complete_with_tools(
        &self,
        request: ToolCompletionRequest,
    ) -> Result<ToolCompletionResponse, LlmError> {
        self.complete_with_tools_inner(request, None).await
    }

    async fn complete_with_tools_streaming(
        &self,
        request: ToolCompletionRequest,
        sink: Arc<dyn CompletionStreamSink>,
    ) -> Result<ToolCompletionResponse, LlmError> {
        self.complete_with_tools_inner(request, Some(sink)).await
    }

    async fn list_models(&self) -> Result<Vec<String>, LlmError> {
        match self.models_endpoint.as_ref() {
            Some(endpoint) => endpoint.fetch_models().await,
            None => Ok(plan_models(&self.model).await),
        }
    }

    async fn model_metadata(&self) -> Result<ModelMetadata, LlmError> {
        Ok(ModelMetadata {
            id: self.model.clone(),
            context_length: None,
        })
    }

    fn set_model(&self, _model: &str) -> Result<(), LlmError> {
        Err(LlmError::RequestFailed {
            provider: self.provider_label().to_string(),
            reason: "Cannot change model on Codex provider at runtime".to_string(),
        })
    }

    fn effective_model_name(&self, requested_model: Option<&str>) -> String {
        self.request_model(requested_model).to_string()
    }
}

/// The plan's models: `configured` first, then what the same ChatGPT
/// account's Codex CLI last fetched (`$CODEX_HOME/models_cache.json`),
/// listed models the public API serves. The plan has no list endpoint of its
/// own; without that cache only `configured` is offered. Reads a file only,
/// so callers need no signed-in client.
pub async fn plan_models(configured: &str) -> Vec<String> {
    let mut models = vec![configured.to_string()];
    let Some(path) = std::env::var_os("CODEX_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| dirs::home_dir().map(|home| home.join(".codex")))
        .map(|dir| dir.join("models_cache.json"))
    else {
        return models;
    };
    // silent-ok: the cache is optional; the configured model stays listed.
    let Ok(bytes) = tokio::fs::read(&path).await else {
        return models;
    };
    for model in plan_models_from_cache(&bytes) {
        if !models.contains(&model) {
            models.push(model);
        }
    }
    models
}

/// Listed, API-served model slugs from a Codex CLI `models_cache.json`.
fn plan_models_from_cache(bytes: &[u8]) -> Vec<String> {
    #[derive(Deserialize)]
    struct Cache {
        #[serde(default)]
        models: Vec<CachedModel>,
    }
    #[derive(Deserialize)]
    struct CachedModel {
        slug: String,
        #[serde(default)]
        visibility: Option<String>,
        #[serde(default)]
        supported_in_api: Option<bool>,
    }
    match serde_json::from_slice::<Cache>(bytes) {
        Ok(cache) => cache
            .models
            .into_iter()
            .filter(|m| m.visibility.as_deref().is_none_or(|v| v == "list"))
            .filter(|m| m.supported_in_api != Some(false))
            .map(|m| m.slug)
            .collect(),
        Err(error) => {
            tracing::debug!(%error, "Codex models cache unreadable; listing the configured model");
            Vec::new()
        }
    }
}

// ---------------------------------------------------------------------------
// JWT account ID extraction
// ---------------------------------------------------------------------------

/// Extract `chatgpt_account_id` from a JWT token's payload.
///
/// Matches OpenClaw's `extractAccountId` which reads:
/// `payload["https://api.openai.com/auth"]["chatgpt_account_id"]`
fn extract_account_id(token: &str) -> Result<String, LlmError> {
    let parts: Vec<&str> = token.split('.').collect();
    if parts.len() < 2 {
        return Err(LlmError::RequestFailed {
            provider: "openai_codex".to_string(),
            reason: "JWT token has fewer than 2 parts".to_string(),
        });
    }

    use base64::Engine;
    let engine = base64::engine::general_purpose::URL_SAFE_NO_PAD;

    // JWT base64url may need padding
    let payload_b64 = parts[1];
    let decoded = engine
        .decode(payload_b64)
        .map_err(|e| LlmError::RequestFailed {
            provider: "openai_codex".to_string(),
            reason: format!("Failed to decode JWT payload: {e}"),
        })?;

    let payload: serde_json::Value =
        serde_json::from_slice(&decoded).map_err(|e| LlmError::RequestFailed {
            provider: "openai_codex".to_string(),
            reason: format!("Failed to parse JWT payload as JSON: {e}"),
        })?;

    let account_id = payload
        .get("https://api.openai.com/auth")
        .and_then(|auth| auth.get("chatgpt_account_id"))
        .and_then(|v| v.as_str())
        .ok_or_else(|| LlmError::RequestFailed {
            provider: "openai_codex".to_string(),
            reason: "JWT payload missing chatgpt_account_id claim".to_string(),
        })?;

    Ok(account_id.to_string())
}

/// Plan route: function tools go inside one `namespace` tool, and every
/// replayed `function_call` (and a named `tool_choice`) names it.
fn namespace_tools(body: &mut serde_json::Value) {
    if let Some(tools) = body.get_mut("tools").map(serde_json::Value::take) {
        body["tools"] = serde_json::json!([{
            "type": "namespace",
            "name": PLAN_TOOL_NAMESPACE,
            "description": "IronClaw tools",
            "tools": tools,
        }]);
    }
    if let Some(choice) = body.get_mut("tool_choice")
        && choice.get("type").and_then(|t| t.as_str()) == Some("function")
    {
        choice["namespace"] = serde_json::json!(PLAN_TOOL_NAMESPACE);
    }
    if let Some(items) = body.get_mut("input").and_then(|i| i.as_array_mut()) {
        for item in items {
            if item.get("type").and_then(|t| t.as_str()) == Some("function_call") {
                item["namespace"] = serde_json::json!(PLAN_TOOL_NAMESPACE);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Message conversion (matching OpenClaw's convertResponsesMessages)
// ---------------------------------------------------------------------------

/// Convert a single `ChatMessage` to Responses API `input` items.
///
/// Returns a Vec because assistant messages with tool_calls produce
/// one `function_call` item per tool call.
fn convert_message(msg: &ChatMessage, index: usize) -> Vec<serde_json::Value> {
    match msg.role {
        Role::System => {
            // System messages are handled separately as `instructions`
            vec![]
        }
        Role::User | Role::HostReminder => {
            // Text first, then each image as a Responses API `input_image`
            // (the gateway puts only image parts in `content_parts`).
            let mut content = vec![serde_json::json!({
                "type": "input_text",
                "text": msg.content,
            })];
            content.extend(msg.content_parts.iter().filter_map(|part| match part {
                ContentPart::ImageUrl { image_url } => Some(serde_json::json!({
                    "type": "input_image",
                    "image_url": image_url.url,
                })),
                ContentPart::Text { .. } => None,
            }));
            vec![serde_json::json!({
                "role": "user",
                "content": content,
            })]
        }
        Role::Assistant => {
            // Check if this message has tool calls
            if let Some(ref tool_calls) = msg.tool_calls {
                // The turn's reasoning items first, then the pre-tool
                // commentary (the Responses API's own output order), then one
                // function_call item per tool call. Dropping the commentary
                // hides from the model what it already told the user, so it
                // repeats the same preamble on every tool round.
                let reasoning = tool_calls
                    .iter()
                    .flat_map(|tc| reasoning_items_from_signature(tc.signature.as_deref()));
                let commentary = (!msg.content.trim().is_empty()).then(|| {
                    serde_json::json!({
                        "type": "message",
                        "role": "assistant",
                        "id": format!("msg_{index}"),
                        "status": "completed",
                        "content": [{
                            "type": "output_text",
                            "text": msg.content,
                            "annotations": [],
                        }],
                    })
                });
                reasoning
                    .chain(commentary)
                    .chain(tool_calls.iter().map(|tc| {
                        let args_str = if tc.arguments.is_string() {
                            tc.arguments.as_str().unwrap_or("{}").to_string()
                        } else {
                            tc.arguments.to_string()
                        };
                        serde_json::json!({
                            "type": "function_call",
                            "call_id": tc.id,
                            "name": sanitize_tool_name(&tc.name),
                            "arguments": args_str,
                        })
                    }))
                    .collect()
            } else {
                // Plain text assistant message
                vec![serde_json::json!({
                    "type": "message",
                    "role": "assistant",
                    "id": format!("msg_{index}"),
                    "status": "completed",
                    "content": [{
                        "type": "output_text",
                        "text": msg.content,
                        "annotations": [],
                    }],
                })]
            }
        }
        Role::Tool => {
            let call_id = msg.tool_call_id.as_deref().unwrap_or("unknown");
            vec![serde_json::json!({
                "type": "function_call_output",
                "call_id": call_id,
                "output": crate::codex_chatgpt::function_call_output(msg),
            })]
        }
    }
}

// ---------------------------------------------------------------------------
// Encrypted reasoning carry-over
//
// With `store: false` the model only keeps its chain of thought across tool
// calls if the client sends the `reasoning` items back before their
// `function_call`s. They ride on the first tool call's opaque `signature`
// (persisted with the call and replayed only on the same provider + model),
// tagged so a signature from another provider is never mistaken for them.
// ---------------------------------------------------------------------------

const REASONING_SIGNATURE_KEY: &str = "codex_reasoning";

/// A carry the persisted envelope would refuse (over its size cap, or a blob
/// that happens to look like a secret) is dropped: the turn still runs, it
/// only loses continuity for that step.
fn attach_reasoning_items(tool_calls: &mut [ToolCall], items: &[serde_json::Value]) {
    let Some(first) = tool_calls.first_mut() else {
        return;
    };
    if items.is_empty() || first.signature.is_some() {
        return;
    }
    let encoded = serde_json::json!({ REASONING_SIGNATURE_KEY: items }).to_string();
    match ironclaw_safety::validate_optional_provider_metadata_text(
        Some(&encoded),
        "codex reasoning",
        ironclaw_safety::PROVIDER_METADATA_TEXT_MAX_BYTES,
    ) {
        Ok(()) => first.signature = Some(encoded),
        Err(error) => tracing::debug!(
            bytes = encoded.len(),
            %error,
            "codex reasoning carry not persistable; dropped"
        ),
    }
}

fn reasoning_items_from_signature(signature: Option<&str>) -> Vec<serde_json::Value> {
    signature
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
        .and_then(|mut value| {
            value
                .get_mut(REASONING_SIGNATURE_KEY)
                .map(serde_json::Value::take)
        })
        .and_then(|items| match items {
            serde_json::Value::Array(items) => Some(items),
            _ => None,
        })
        .unwrap_or_default()
}

/// Drop replayed reasoning items (recovery when the server rejects a blob).
fn has_reasoning_items(body: &serde_json::Value) -> bool {
    body.get("input")
        .and_then(|v| v.as_array())
        .is_some_and(|input| {
            input
                .iter()
                .any(|item| item.get("type").and_then(|t| t.as_str()) == Some("reasoning"))
        })
}

fn strip_reasoning_items(body: &mut serde_json::Value) -> bool {
    let Some(input) = body.get_mut("input").and_then(|v| v.as_array_mut()) else {
        return false;
    };
    let before = input.len();
    input.retain(|item| item.get("type").and_then(|t| t.as_str()) != Some("reasoning"));
    input.len() != before
}

/// Plan or quota exhaustion: the user has to wait or switch, so retrying
/// only burns time (`subscription_sharing_usage_limit_exceeded`,
/// `usage_limit_reached`, `insufficient_quota`).
fn is_usage_limit_code(code: &str) -> bool {
    code.contains("usage_limit") || code == "insufficient_quota"
}

/// Sanitize a tool name to match the OpenAI Responses API pattern `^[a-zA-Z0-9_-]+$`.
/// Replaces any invalid character (e.g. dots in MCP tool names) with underscores.
fn sanitize_tool_name(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// Convert a `ToolDefinition` to Responses API tool format.
///
/// Applies the shared `tool_schema.rs` shaping entrypoint with the
/// `StrictOpenAi` policy, which performs strict-mode object normalization and
/// the top-level union flatten that the Responses API requires. The flatten
/// can append a hint to the tool description, so we pass an owned clone
/// through and read it back.
fn convert_tool_definition(tool: &ToolDefinition) -> serde_json::Value {
    use crate::tool_schema::{ToolSchemaPolicy, shape_tool_schema};

    let mut description = tool.description.clone();
    let parameters = shape_tool_schema(
        ToolSchemaPolicy::StrictOpenAi,
        &tool.parameters,
        &mut description,
    );

    serde_json::json!({
        "type": "function",
        "name": sanitize_tool_name(&tool.name),
        "description": description,
        "parameters": parameters,
    })
}

// ---------------------------------------------------------------------------
// SSE response parsing (matching OpenClaw's processResponsesStream)
// ---------------------------------------------------------------------------

/// Parsed result from the SSE stream.
#[derive(Debug)]
struct ParsedResponse {
    text_content: String,
    reasoning: Option<String>,
    tool_calls: Vec<ToolCall>,
    input_tokens: u32,
    cached_input_tokens: u32,
    output_tokens: u32,
    finish_reason: FinishReason,
}

/// SSE event data from the Responses API.
#[derive(Debug, Deserialize)]
struct SseEvent {
    #[serde(rename = "type")]
    event_type: String,
    #[serde(flatten)]
    data: serde_json::Value,
}

/// Tracking state for an in-progress function call.
#[derive(Debug, Default)]
struct FunctionCallState {
    call_id: String,
    name: String,
    arguments: String,
}

/// Function calls a Responses stream has opened, keyed by item id. Shared by
/// the incremental streaming loop (which announces each closed call through
/// [`CompletionStreamSink::tool_call_ready`]) and the full-body parser (the
/// authority for the final response), so both fold the same events the same
/// way.
#[derive(Debug, Default)]
struct FunctionCallTracker {
    active: std::collections::HashMap<String, FunctionCallState>,
}

/// A function call closed by `response.output_item.done`.
struct ClosedFunctionCall {
    call: ToolCall,
    /// The arguments parsed as JSON. Unparseable arguments are kept as a
    /// JSON string (the established final-response behavior) and are never
    /// announced early.
    arguments_are_json: bool,
}

fn function_call_arguments(raw: &str) -> (serde_json::Value, bool) {
    match serde_json::from_str(raw) {
        Ok(arguments) => (arguments, true),
        Err(_) => (serde_json::Value::String(raw.to_string()), false),
    }
}

fn tool_call_from_parts(call_id: String, name: String, arguments: serde_json::Value) -> ToolCall {
    ToolCall {
        id: call_id,
        name,
        arguments,
        reasoning: None,
        signature: None,
        arguments_parse_error: None,
    }
}

impl FunctionCallTracker {
    /// Fold one `function_call` lifecycle event. Returns `true` when the
    /// event belonged to the function-call lifecycle (other than item
    /// completion, which goes through [`Self::close`]).
    fn observe(&mut self, event_type: &str, data: &serde_json::Value) -> bool {
        match event_type {
            "response.output_item.added" => {
                if let Some(item) = data.get("item").filter(|item| {
                    item.get("type").and_then(|t| t.as_str()) == Some("function_call")
                }) {
                    let item_id = item
                        .get("id")
                        .or_else(|| item.get("call_id"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let name = item
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let call_id = item
                        .get("call_id")
                        .and_then(|v| v.as_str())
                        .unwrap_or(&item_id)
                        .to_string();
                    self.active.insert(
                        item_id,
                        FunctionCallState {
                            call_id,
                            name,
                            arguments: String::new(),
                        },
                    );
                }
                true
            }
            "response.function_call_arguments.delta" => {
                if let Some(delta) = data.get("delta").and_then(|d| d.as_str()) {
                    let item_id = data.get("item_id").and_then(|v| v.as_str()).unwrap_or("");
                    if let Some(state) = self.active.get_mut(item_id) {
                        state.arguments.push_str(delta);
                    }
                }
                true
            }
            "response.function_call_arguments.done" => {
                // Arguments are finalized, item_id used to match
                if let Some(args_str) = data.get("arguments").and_then(|a| a.as_str()) {
                    let item_id = data.get("item_id").and_then(|v| v.as_str()).unwrap_or("");
                    if let Some(state) = self.active.get_mut(item_id) {
                        state.arguments = args_str.to_string();
                    }
                }
                true
            }
            _ => false,
        }
    }

    /// Close the `function_call` item an `output_item.done` event carries.
    fn close(&mut self, item: &serde_json::Value) -> ClosedFunctionCall {
        let item_id = item.get("id").and_then(|v| v.as_str()).unwrap_or("");
        let (call_id, name, raw_arguments) = match self.active.remove(item_id) {
            Some(state) => (state.call_id, state.name, state.arguments),
            // Fallback: extract directly from the item
            None => (
                item.get("call_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or(item_id)
                    .to_string(),
                item.get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                item.get("arguments")
                    .and_then(|v| v.as_str())
                    .unwrap_or("{}")
                    .to_string(),
            ),
        };
        let (arguments, arguments_are_json) = function_call_arguments(&raw_arguments);
        ClosedFunctionCall {
            call: tool_call_from_parts(call_id, name, arguments),
            arguments_are_json,
        }
    }

    /// Calls still open when the stream ended, as the final parser keeps them.
    fn into_remaining(self) -> impl Iterator<Item = ToolCall> {
        self.active
            .into_values()
            .filter(|state| !state.name.is_empty())
            .map(|state| {
                let (arguments, _) = function_call_arguments(&state.arguments);
                tool_call_from_parts(state.call_id, state.name, arguments)
            })
    }
}

/// The tool call to announce for a streamed Responses event: a
/// `function_call` item that just closed with a name and JSON arguments.
fn ready_function_call(tracker: &mut FunctionCallTracker, event: &SseEvent) -> Option<ToolCall> {
    if tracker.observe(&event.event_type, &event.data)
        || event.event_type != "response.output_item.done"
    {
        return None;
    }
    let item = event
        .data
        .get("item")
        .filter(|item| item.get("type").and_then(|t| t.as_str()) == Some("function_call"))?;
    let closed = tracker.close(item);
    (closed.arguments_are_json && !closed.call.name.is_empty()).then_some(closed.call)
}

/// Consume the Responses API incrementally, publishing text deltas while
/// folding every event once into the same accumulator the buffered-body
/// parser uses, which stays the authority for tool calls, usage, finish
/// reasons, and terminal validation.
async fn parse_sse_stream<S>(
    stream: S,
    idle_timeout: Duration,
    sink: Option<Arc<dyn CompletionStreamSink>>,
    provider: &str,
) -> Result<ParsedResponse, LlmError>
where
    S: Stream<Item = Result<bytes::Bytes, String>> + Unpin,
{
    let mut stream = stream.eventsource();
    let mut folder = SseResponseFolder::new(provider);
    let mut function_calls = FunctionCallTracker::default();

    loop {
        let event = tokio::time::timeout(idle_timeout, stream.next())
            .await
            .map_err(|_| LlmError::StreamInterrupted {
                provider: provider.to_string(),
                reason: format!("SSE stream was idle for {} seconds", idle_timeout.as_secs()),
            })?;
        let Some(event) = event else {
            break;
        };
        let event = event.map_err(|error| LlmError::StreamInterrupted {
            provider: provider.to_string(),
            reason: format!("Failed to read SSE stream: {error}"),
        })?;
        let data = event.data.trim();
        if data.is_empty() {
            continue;
        }
        if data == "[DONE]" {
            break;
        }

        let parsed = match serde_json::from_str::<SseEvent>(data) {
            Ok(parsed) => parsed,
            Err(error) => {
                tracing::trace!(data, %error, "Skipping unparseable SSE event");
                continue;
            }
        };
        if let Some(sink) = sink.as_ref() {
            let delta = parsed
                .data
                .get("delta")
                .and_then(|delta| delta.as_str())
                .filter(|delta| !delta.is_empty());
            match (parsed.event_type.as_str(), delta) {
                ("response.output_text.delta", Some(delta)) => {
                    sink.text_delta(delta.to_string()).await;
                }
                ("response.reasoning_summary_text.delta", Some(delta)) => {
                    sink.reasoning_delta(delta.to_string()).await;
                }
                // Other model output fragments (tool arguments) show
                // nothing but prove the call is alive.
                (event_type, _) if event_type.ends_with(".delta") => sink.progress().await,
                _ => {}
            }
            // A closed function call is announced before `response.completed`
            // so callers can overlap read-only tool I/O with generation; the
            // folder stays the authority for the final response.
            if let Some(call) = ready_function_call(&mut function_calls, &parsed) {
                sink.tool_call_ready(call).await;
            }
        }

        folder.apply(&parsed)?;
        if matches!(
            parsed.event_type.as_str(),
            "response.completed" | "response.incomplete"
        ) {
            break;
        }
    }

    folder.finish()
}

/// Parse a full SSE body as the Codex route (test shorthand).
#[cfg(test)]
fn parse_sse_response(body: &str) -> Result<ParsedResponse, LlmError> {
    parse_sse_response_for(body, "openai_codex")
}

/// Parse a buffered SSE response body into a `ParsedResponse`; errors name
/// `provider`. Production streams fold through [`parse_sse_stream`]; this
/// line-oriented reader feeds the same [`SseResponseFolder`] for fixtures.
#[cfg(test)]
fn parse_sse_response_for(body: &str, provider: &str) -> Result<ParsedResponse, LlmError> {
    let mut folder = SseResponseFolder::new(provider);
    for line in body.lines() {
        let line = line.trim();

        // Skip empty lines and comments
        if line.is_empty() || line.starts_with(':') {
            continue;
        }

        // Parse SSE data lines
        let data_str = if let Some(stripped) = line.strip_prefix("data: ") {
            stripped.trim()
        } else if let Some(stripped) = line.strip_prefix("data:") {
            stripped.trim()
        } else {
            continue;
        };

        // Skip [DONE] marker
        if data_str == "[DONE]" {
            break;
        }

        // Parse JSON
        let event: SseEvent = match serde_json::from_str(data_str) {
            Ok(e) => e,
            Err(e) => {
                tracing::trace!(data = data_str, error = %e, "Skipping unparseable SSE event");
                continue;
            }
        };
        folder.apply(&event)?;
    }
    folder.finish()
}

/// Single-pass accumulator over Responses API SSE events. The streaming
/// parser feeds each event as it arrives, so the body is never buffered and
/// re-parsed; the buffered-body parser feeds the same events from text.
struct SseResponseFolder<'p> {
    provider: &'p str,
    text_content: String,
    reasoning_summary: String,
    tool_calls: Vec<ToolCall>,
    reasoning_items: Vec<serde_json::Value>,
    input_tokens: u32,
    cached_input_tokens: u32,
    output_tokens: u32,
    // The provider's own terminal word: `incomplete_details.reason`, else
    // the response status, else a content refusal.
    reported_finish: Option<FinishReason>,
    saw_refusal: bool,
    function_calls: FunctionCallTracker,
    response_status: Option<String>,
    // Whether a terminal `response.completed` event was observed. A stream
    // that ends without it (mid-stream disconnect) is truncated and must not
    // be reported as a successful `Stop` — see the truncated-stream guard
    // in `finish`.
    saw_completed: bool,
}

impl<'p> SseResponseFolder<'p> {
    fn new(provider: &'p str) -> Self {
        Self {
            provider,
            text_content: String::new(),
            reasoning_summary: String::new(),
            tool_calls: Vec::new(),
            reasoning_items: Vec::new(),
            input_tokens: 0,
            cached_input_tokens: 0,
            output_tokens: 0,
            reported_finish: None,
            saw_refusal: false,
            function_calls: FunctionCallTracker::default(),
            response_status: None,
            saw_completed: false,
        }
    }

    /// Fold one event; a terminal provider failure returns its typed error.
    fn apply(&mut self, event: &SseEvent) -> Result<(), LlmError> {
        match event.event_type.as_str() {
            // Text output
            "response.output_text.delta" => {
                if let Some(delta) = event.data.get("delta").and_then(|d| d.as_str()) {
                    self.text_content.push_str(delta);
                }
            }
            event_type
                if crate::responses_reasoning::apply_summary_event(
                    &mut self.reasoning_summary,
                    event_type,
                    &event.data,
                ) => {}

            // Function-call lifecycle (added / argument deltas / done)
            event_type if self.function_calls.observe(event_type, &event.data) => {}

            // Output item done (finalize function call)
            "response.output_item.done" => {
                if let Some(item) = event.data.get("item") {
                    let item_type = item.get("type").and_then(|t| t.as_str()).unwrap_or("");
                    if item_type == "reasoning" {
                        if let Some(encrypted) = item
                            .get("encrypted_content")
                            .and_then(|v| v.as_str())
                            .filter(|v| !v.is_empty())
                        {
                            // `id` is dropped: with store=false a replayed id 404s.
                            self.reasoning_items.push(serde_json::json!({
                            "type": "reasoning",
                            "summary": item.get("summary").cloned().unwrap_or_else(|| serde_json::json!([])),
                            "encrypted_content": encrypted,
                        }));
                        }
                    } else if item_type == "function_call" {
                        self.tool_calls.push(self.function_calls.close(item).call);
                    }
                }
            }

            // A refusal content part: the model declined under policy.
            "response.refusal.delta" | "response.refusal.done" => {
                self.saw_refusal = true;
            }

            // Terminal response: `response.completed`, or `response.incomplete`
            // when generation stopped early (`max_output_tokens`,
            // `content_filter`).
            "response.completed" | "response.incomplete" => {
                self.saw_completed = true;
                if let Some(response) = event.data.get("response") {
                    // Extract usage
                    if let Some(usage) = response.get("usage") {
                        self.input_tokens = usage
                            .get("input_tokens")
                            .and_then(|v| v.as_u64())
                            .unwrap_or(0) as u32;
                        self.cached_input_tokens = crate::provider::responses_cached_tokens(usage);
                        self.output_tokens = usage
                            .get("output_tokens")
                            .and_then(|v| v.as_u64())
                            .unwrap_or(0) as u32;
                    }
                    self.reported_finish = response
                        .get("incomplete_details")
                        .and_then(|details| details.get("reason"))
                        .and_then(|reason| reason.as_str())
                        .map(|reason| {
                            crate::provider::map_provider_finish_token(reason)
                                .unwrap_or(FinishReason::Unknown)
                        });
                    // Extract status
                    if let Some(status) = response.get("status").and_then(|s| s.as_str()) {
                        self.response_status = Some(status.to_string());
                    }
                }
            }

            // Response failed
            "response.failed" => {
                let response = event.data.get("response");
                let error = response
                    .and_then(|r| r.get("error"))
                    .filter(|e| !e.is_null())
                    .or_else(|| {
                        response
                            .and_then(|r| r.get("status_details"))
                            .and_then(|d| d.get("error"))
                    });
                let reason = error
                    .and_then(|e| e.get("message"))
                    .and_then(|m| m.as_str())
                    .unwrap_or("Unknown error");
                if error
                    .and_then(|e| e.get("code"))
                    .and_then(|c| c.as_str())
                    .is_some_and(is_usage_limit_code)
                {
                    return Err(LlmError::QuotaExceeded {
                        provider: self.provider.to_string(),
                        reason: reason.to_string(),
                    });
                }
                // Prefer ContextLengthExceeded for context-overflow failures
                // so the loop's context-shrink recovery fires.
                if crate::error::is_context_length_error_message(&reason.to_ascii_lowercase()) {
                    let (used, limit) =
                        crate::error::parse_context_token_counts(&reason.to_ascii_lowercase());
                    return Err(LlmError::ContextLengthExceeded { used, limit });
                }
                return Err(LlmError::RequestFailed {
                    provider: self.provider.to_string(),
                    reason: format!("Response failed: {reason}"),
                });
            }

            // Error event
            "error" => {
                // The fields sit under `error` on the live API; older
                // streams put them at the top level.
                let error = event.data.get("error").unwrap_or(&event.data);
                let code = error
                    .get("code")
                    .and_then(|c| c.as_str())
                    .unwrap_or("unknown");
                let message = error
                    .get("message")
                    .and_then(|m| m.as_str())
                    .unwrap_or("Unknown error");
                if is_usage_limit_code(code) {
                    return Err(LlmError::QuotaExceeded {
                        provider: self.provider.to_string(),
                        reason: message.to_string(),
                    });
                }
                // A context-overflow surfaced as an SSE error must become
                // ContextLengthExceeded so the loop's context-shrink recovery
                // fires instead of a generic failure.
                if crate::error::is_context_length_error_message(&message.to_ascii_lowercase()) {
                    let (used, limit) =
                        crate::error::parse_context_token_counts(&message.to_ascii_lowercase());
                    return Err(LlmError::ContextLengthExceeded { used, limit });
                }
                return Err(LlmError::RequestFailed {
                    provider: self.provider.to_string(),
                    reason: format!("Error {code}: {message}"),
                });
            }

            _ => {
                // Ignore unhandled event types (e.g. response.created,
                // response.output_item.added for messages, etc.)
            }
        }
        Ok(())
    }

    fn finish(mut self) -> Result<ParsedResponse, LlmError> {
        // Finalize any remaining active function calls
        self.tool_calls.extend(self.function_calls.into_remaining());

        // Truncated-stream guard: the Responses API always emits a terminal
        // `response.completed` (errors return early above). If the stream ended
        // without one, the connection was dropped mid-response. Returning the
        // partial content as a successful `Stop` would let a dropped connection
        // masquerade as a normal completion, so surface a typed retryable stream
        // interruption instead.
        if !self.saw_completed {
            let produced = if self.text_content.is_empty() && self.tool_calls.is_empty() {
                "before any output"
            } else {
                "after partial output"
            };
            return Err(LlmError::StreamInterrupted {
                provider: self.provider.to_string(),
                reason: format!("stream ended {produced} before response.completed"),
            });
        }

        attach_reasoning_items(&mut self.tool_calls, &self.reasoning_items);

        // Map the provider's terminal word to a finish reason. A clean stop with
        // tool calls refines to `ToolUse`; a truncated or filtered response keeps
        // the provider's word even when it carried (partial) tool calls, so those
        // calls are never executed (`resolve_finish_reason`).
        let status_finish = match self.response_status.as_deref() {
            Some("incomplete") => Some(FinishReason::Length),
            Some("completed") | None => Some(FinishReason::Stop),
            Some(_) => Some(FinishReason::Unknown),
        };
        let reported = if self.saw_refusal {
            Some(FinishReason::ContentFilter)
        } else {
            self.reported_finish.or(status_finish)
        };
        let finish_reason =
            crate::provider::resolve_finish_reason(reported, !self.tool_calls.is_empty());

        Ok(ParsedResponse {
            text_content: self.text_content,
            reasoning: crate::responses_reasoning::finish_summary(self.reasoning_summary),
            tool_calls: self.tool_calls,
            input_tokens: self.input_tokens,
            cached_input_tokens: self.cached_input_tokens,
            output_tokens: self.output_tokens,
            finish_reason,
        })
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codex_test_helpers::make_test_jwt;
    use futures::stream;

    struct RecordingStreamSink {
        sender: tokio::sync::mpsc::UnboundedSender<String>,
    }

    #[async_trait]
    impl CompletionStreamSink for RecordingStreamSink {
        async fn text_delta(&self, delta: String) {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "a test that stopped observing deltas has dropped the receiver"
            )]
            let _ = self.sender.send(delta);
        }
    }

    #[tokio::test]
    async fn streaming_parser_publishes_deltas_and_preserves_terminal_metadata() {
        let stream = stream::iter(vec![
            Ok(bytes::Bytes::from_static(
                b"data: {\"type\":\"response.output_text.delta\",\"delta\":\"Hello \"}\n\n",
            )),
            Ok(bytes::Bytes::from_static(
                b"data: {\"type\":\"response.output_text.delta\",\"delta\":\"world\"}\n\n",
            )),
            Ok(bytes::Bytes::from_static(
                b"data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",\"usage\":{\"input_tokens\":4,\"output_tokens\":2}}}\n\n",
            )),
        ]);
        let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
        let sink = Arc::new(RecordingStreamSink { sender });

        let parsed = parse_sse_stream(stream, Duration::from_secs(1), Some(sink), "openai_codex")
            .await
            .expect("completed stream");

        assert_eq!(receiver.recv().await.as_deref(), Some("Hello "));
        assert_eq!(receiver.recv().await.as_deref(), Some("world"));
        assert_eq!(parsed.text_content, "Hello world");
        assert_eq!(parsed.input_tokens, 4);
        assert_eq!(parsed.output_tokens, 2);
        assert_eq!(parsed.finish_reason, FinishReason::Stop);
    }

    #[tokio::test]
    async fn streaming_parser_rejects_partial_eof_after_publishing_delta() {
        let stream = stream::iter(vec![Ok(bytes::Bytes::from_static(
            b"data: {\"type\":\"response.output_text.delta\",\"delta\":\"partial\"}\n\n",
        ))]);
        let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
        let sink = Arc::new(RecordingStreamSink { sender });

        let result =
            parse_sse_stream(stream, Duration::from_secs(1), Some(sink), "openai_codex").await;

        assert_eq!(receiver.recv().await.as_deref(), Some("partial"));
        assert!(matches!(result, Err(LlmError::StreamInterrupted { .. })));
    }

    #[tokio::test]
    async fn streaming_parser_rejects_an_idle_stream_without_total_wall_clock_timeout() {
        let stream = futures::stream::pending::<Result<bytes::Bytes, String>>();

        let result = parse_sse_stream(stream, Duration::from_millis(1), None, "openai_codex").await;

        assert!(matches!(
            result,
            Err(LlmError::StreamInterrupted { reason, .. }) if reason.contains("idle")
        ));
    }

    #[test]
    fn test_extract_account_id_success() {
        let jwt = make_test_jwt("acct_abc123");
        let result = extract_account_id(&jwt);
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), "acct_abc123");
    }

    #[test]
    fn test_extract_account_id_missing_claim() {
        use base64::Engine;
        let engine = base64::engine::general_purpose::URL_SAFE_NO_PAD;
        let header = engine.encode(b"{\"alg\":\"RS256\"}");
        let payload = engine.encode(b"{\"sub\":\"user123\"}");
        let sig = engine.encode(b"sig");
        let jwt = format!("{header}.{payload}.{sig}");

        let result = extract_account_id(&jwt);
        assert!(result.is_err());
    }

    #[test]
    fn test_extract_account_id_invalid_jwt() {
        let result = extract_account_id("not-a-jwt");
        assert!(result.is_err());
    }

    #[test]
    fn test_convert_user_message() {
        let msg = ChatMessage::user("Hello world");
        let items = convert_message(&msg, 0);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["role"], "user");
        assert_eq!(items[0]["content"][0]["type"], "input_text");
        assert_eq!(items[0]["content"][0]["text"], "Hello world");
    }

    #[test]
    fn test_convert_user_message_carries_images_as_input_image() {
        let msg = ChatMessage::user_with_parts(
            "What is on screen?",
            vec![ContentPart::ImageUrl {
                image_url: crate::provider::ImageUrl {
                    url: "data:image/png;base64,AQID".to_string(),
                    detail: None,
                },
            }],
        );
        let items = convert_message(&msg, 0);
        assert_eq!(items[0]["content"][0]["text"], "What is on screen?");
        assert_eq!(items[0]["content"][1]["type"], "input_image");
        assert_eq!(
            items[0]["content"][1]["image_url"],
            "data:image/png;base64,AQID"
        );
    }

    #[test]
    fn a_tool_result_screenshot_rides_inside_its_function_call_output() {
        let mut msg = ChatMessage::tool_result("call_1", "computer_use_get_app_state", "tree");
        msg.content_parts = vec![ContentPart::ImageUrl {
            image_url: crate::provider::ImageUrl {
                url: "data:image/jpeg;base64,AQID".to_string(),
                detail: None,
            },
        }];
        let items = convert_message(&msg, 0);
        let output = &items[0]["output"];
        assert_eq!(output[0]["type"], "input_text");
        assert_eq!(output[0]["text"], "tree");
        assert_eq!(output[1]["type"], "input_image");
        assert_eq!(output[1]["image_url"], "data:image/jpeg;base64,AQID");

        // Without a picture the output stays a plain string.
        let items = convert_message(&ChatMessage::tool_result("call_2", "t", "ok"), 0);
        assert_eq!(items[0]["output"], "ok");
    }

    #[test]
    fn test_convert_system_message_excluded() {
        let msg = ChatMessage::system("You are helpful");
        let items = convert_message(&msg, 0);
        assert!(items.is_empty());
    }

    #[test]
    fn test_convert_assistant_text_message() {
        let msg = ChatMessage::assistant("Sure, I can help");
        let items = convert_message(&msg, 3);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["type"], "message");
        assert_eq!(items[0]["role"], "assistant");
        assert_eq!(items[0]["id"], "msg_3");
        assert_eq!(items[0]["content"][0]["type"], "output_text");
    }

    #[test]
    fn test_convert_assistant_with_tool_calls() {
        let tool_calls = vec![
            ToolCall {
                id: "call_1".to_string(),
                name: "search".to_string(),
                arguments: serde_json::json!({"query": "test"}),
                reasoning: None,
                signature: None,
                arguments_parse_error: None,
            },
            ToolCall {
                id: "call_2".to_string(),
                name: "read".to_string(),
                arguments: serde_json::json!({"path": "/tmp"}),
                reasoning: None,
                signature: None,
                arguments_parse_error: None,
            },
        ];
        let msg =
            ChatMessage::assistant_with_tool_calls(Some("Let me check".to_string()), tool_calls);
        let items = convert_message(&msg, 0);
        // Regression: the pre-tool commentary must replay as an assistant
        // message ahead of the calls, or the model never sees what it
        // already told the user and repeats its preamble every tool round.
        assert_eq!(items.len(), 3);
        assert_eq!(items[0]["type"], "message");
        assert_eq!(items[0]["role"], "assistant");
        assert_eq!(items[0]["content"][0]["type"], "output_text");
        assert_eq!(items[0]["content"][0]["text"], "Let me check");
        assert_eq!(items[1]["type"], "function_call");
        assert_eq!(items[1]["call_id"], "call_1");
        assert_eq!(items[1]["name"], "search");
        assert_eq!(items[2]["type"], "function_call");
        assert_eq!(items[2]["call_id"], "call_2");
    }

    /// The Responses API's own output order survives replay: the turn's
    /// reasoning items, then the pre-tool text, then the calls.
    #[test]
    fn convert_assistant_orders_reasoning_then_text_then_calls() {
        let signature = serde_json::json!({
            REASONING_SIGNATURE_KEY: [{"type": "reasoning", "id": "rs_1", "encrypted_content": "blob"}]
        })
        .to_string();
        let call = ToolCall {
            id: "call_1".to_string(),
            name: "search".to_string(),
            arguments: serde_json::json!({}),
            reasoning: None,
            signature: Some(signature),
            arguments_parse_error: None,
        };
        let msg =
            ChatMessage::assistant_with_tool_calls(Some("Searching.".to_string()), vec![call]);
        let kinds: Vec<String> = convert_message(&msg, 0)
            .iter()
            .map(|item| item["type"].as_str().unwrap_or_default().to_string())
            .collect();
        assert_eq!(kinds, ["reasoning", "message", "function_call"]);
    }

    #[test]
    fn convert_assistant_tool_calls_without_text_emits_no_message_item() {
        let call = ToolCall {
            id: "call_1".to_string(),
            name: "search".to_string(),
            arguments: serde_json::json!({}),
            reasoning: None,
            signature: None,
            arguments_parse_error: None,
        };
        for content in [None, Some("   ".to_string())] {
            let msg = ChatMessage::assistant_with_tool_calls(content, vec![call.clone()]);
            let items = convert_message(&msg, 0);
            assert_eq!(items.len(), 1);
            assert_eq!(items[0]["type"], "function_call");
        }
    }

    #[test]
    fn test_convert_tool_result_message() {
        let msg = ChatMessage::tool_result("call_1", "search", "found 3 results");
        let items = convert_message(&msg, 0);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["type"], "function_call_output");
        assert_eq!(items[0]["call_id"], "call_1");
        assert_eq!(items[0]["output"], "found 3 results");
    }

    #[test]
    fn test_convert_tool_definition() {
        let tool = ToolDefinition {
            name: "my_tool".to_string(),
            description: "Does things".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "x": { "type": "string" }
                }
            }),
        };
        let json = convert_tool_definition(&tool);
        assert_eq!(json["type"], "function");
        assert_eq!(json["name"], "my_tool");
        assert_eq!(json["description"], "Does things");
    }

    /// Caller-level regression: the Responses API strict validator rejects
    /// `not` / `if` / `then` / `else` anywhere in a tool schema ("Unimplemented
    /// keys: ['not']"), which 400s the whole request. Strict shaping must
    /// strip them at every depth, both on the flatten path and the plain path.
    #[test]
    fn test_convert_tool_definition_strips_strict_unsupported_keywords() {
        fn find_forbidden(value: &serde_json::Value, path: &str, hits: &mut Vec<String>) {
            match value {
                serde_json::Value::Object(map) => {
                    for (key, child) in map {
                        let here = format!("{path}.{key}");
                        // `properties` keys are field names, not keywords.
                        let is_field_map = path.ends_with(".properties");
                        if !is_field_map
                            && [
                                "not",
                                "if",
                                "then",
                                "else",
                                "dependentRequired",
                                "dependentSchemas",
                                "oneOf",
                            ]
                            .contains(&key.as_str())
                        {
                            hits.push(here.clone());
                        }
                        find_forbidden(child, &here, hits);
                    }
                }
                serde_json::Value::Array(items) => {
                    for (i, child) in items.iter().enumerate() {
                        find_forbidden(child, &format!("{path}[{i}]"), hits);
                    }
                }
                _ => {}
            }
        }

        let plain = ToolDefinition {
            name: "edit".to_string(),
            description: "edit".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "not": { "type": "string", "description": "a field literally named not" },
                    "old_string": { "type": "string", "not": { "const": "null" } },
                    "mode": { "oneOf": [{ "type": "string" }, { "type": "null" }] },
                    "edits": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": { "x": { "type": "string", "not": { "const": "" } } },
                            "if": { "required": ["x"] },
                            "then": { "required": ["x"] }
                        }
                    }
                },
                "required": ["old_string"],
                "additionalProperties": false
            }),
        };
        let flattened = ToolDefinition {
            name: "json".to_string(),
            description: "json".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": { "operation": { "type": "string" } },
                "oneOf": [
                    {
                        "properties": {
                            "operation": { "const": "parse" },
                            "data": { "type": "string", "not": { "const": "" } }
                        },
                        "required": ["operation", "data"],
                        "not": { "required": ["file_path"] }
                    }
                ],
                "additionalProperties": false
            }),
        };

        for tool in [plain, flattened] {
            let json = convert_tool_definition(&tool);
            let mut hits = Vec::new();
            find_forbidden(&json["parameters"], "$", &mut hits);
            assert!(
                hits.is_empty(),
                "{}: strict-unsupported keywords survived: {hits:?}",
                tool.name
            );
        }

        // A property literally named `not` is data, not a keyword: keep it.
        let json = convert_tool_definition(&ToolDefinition {
            name: "edit".to_string(),
            description: "edit".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": { "not": { "type": "string" } }
            }),
        });
        assert!(json["parameters"]["properties"].get("not").is_some());

        // Nested `oneOf` relaxes to `anyOf` rather than being lost.
        let json = convert_tool_definition(&ToolDefinition {
            name: "mode".to_string(),
            description: "mode".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": { "mode": { "oneOf": [{ "type": "string" }, { "type": "integer" }] } },
                "required": ["mode"]
            }),
        });
        assert_eq!(
            json["parameters"]["properties"]["mode"]["anyOf"],
            serde_json::json!([{ "type": "string" }, { "type": "integer" }])
        );
    }

    /// Caller-level regression test: drives `convert_tool_definition` end to
    /// end with a GitHub-Copilot-shaped MCP tool definition and asserts that
    /// the resulting Responses API JSON would no longer trip the 400. This
    /// is the test that would have caught the original failure mode. The
    /// underlying flatten is `flatten_top_level` in `tool_schema.rs`; its
    /// helper-level tests live in `rig_adapter/tests/schema_tests.rs`.
    #[test]
    fn test_convert_tool_definition_handles_top_level_oneof_dispatcher() {
        let tool = ToolDefinition {
            name: "github".to_string(),
            description: "GitHub MCP umbrella tool".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "oneOf": [
                    {
                        "properties": {
                            "action": { "const": "create_issue" },
                            "title":  { "type": "string" },
                            "body":   { "type": "string" }
                        },
                        "required": ["action", "title"]
                    },
                    {
                        "properties": {
                            "action": { "const": "list_issues" },
                            "repo":   { "type": "string" }
                        },
                        "required": ["action", "repo"]
                    }
                ]
            }),
        };
        let json = convert_tool_definition(&tool);

        let params = &json["parameters"];
        assert_eq!(params["type"], "object", "top-level type must be object");
        assert!(
            params.get("oneOf").is_none(),
            "top-level oneOf must not survive into the request body"
        );
        assert!(
            params.get("anyOf").is_none() && params.get("allOf").is_none(),
            "no other top-level union keywords either"
        );
        assert_eq!(params["additionalProperties"], true);

        let description = json["description"].as_str().unwrap();
        assert!(
            description.starts_with("GitHub MCP umbrella tool"),
            "original description must come first"
        );
        assert!(
            description.contains("Upstream JSON schema"),
            "advisory hint must be appended"
        );
        assert!(
            description.contains("create_issue") && description.contains("list_issues"),
            "variant info must be retained in the hint so the LLM can choose"
        );
    }

    #[test]
    fn test_parse_sse_text_response() {
        let sse_body = r#"data: {"type":"response.output_item.added","item":{"type":"message","role":"assistant","id":"msg_1"}}

data: {"type":"response.output_text.delta","delta":"Hello "}

data: {"type":"response.output_text.delta","delta":"world!"}

data: {"type":"response.completed","response":{"status":"completed","usage":{"input_tokens":10,"input_tokens_details":{"cached_tokens":8},"output_tokens":5}}}

"#;
        let result = parse_sse_response(sse_body);
        assert!(result.is_ok());
        let parsed = result.unwrap();
        assert_eq!(parsed.text_content, "Hello world!");
        assert_eq!(parsed.input_tokens, 10);
        assert_eq!(parsed.cached_input_tokens, 8);
        assert_eq!(parsed.output_tokens, 5);
        assert_eq!(parsed.finish_reason, FinishReason::Stop);
        assert!(parsed.tool_calls.is_empty());
    }

    #[test]
    fn test_parse_sse_reasoning_summary_response() {
        let sse_body = r#"data: {"type":"response.reasoning_summary_text.delta","delta":"Thinking Steps\n"}

data: {"type":"response.reasoning_summary_text.delta","delta":"[] Inspect context."}

data: {"type":"response.output_text.delta","delta":"Done."}

data: {"type":"response.completed","response":{"status":"completed","usage":{"input_tokens":10,"output_tokens":5}}}

"#;
        let parsed = parse_sse_response(sse_body).unwrap();
        assert_eq!(parsed.text_content, "Done.");
        assert_eq!(
            parsed.reasoning.as_deref(),
            Some("Thinking Steps\n[] Inspect context.")
        );
    }

    /// Regression: encrypted reasoning was requested but dropped, so the model
    /// re-planned from scratch on every computer-use step. It must survive the
    /// parse and come back before its function_call on the next request.
    #[test]
    fn encrypted_reasoning_rides_the_tool_call_into_the_next_request() {
        let sse_body = r#"data: {"type":"response.output_item.done","item":{"type":"reasoning","id":"rs_1","summary":[],"encrypted_content":"gAAAAABencryptedblob"}}

data: {"type":"response.output_item.done","item":{"type":"function_call","id":"fc_1","call_id":"call_abc","name":"computer_use_click","arguments":"{}"}}

data: {"type":"response.completed","response":{"status":"completed","usage":{"input_tokens":15,"output_tokens":8}}}

"#;
        let parsed = parse_sse_response(sse_body).unwrap();
        let call = parsed.tool_calls[0].clone();
        assert!(call.signature.is_some(), "reasoning carried on the call");

        let assistant = ChatMessage::assistant_with_tool_calls(None, vec![call]);
        let items = convert_message(&assistant, 1);
        let types: Vec<&str> = items.iter().filter_map(|i| i["type"].as_str()).collect();
        assert_eq!(types, ["reasoning", "function_call"]);
        assert_eq!(items[0]["encrypted_content"], "gAAAAABencryptedblob");
        assert!(
            items[0].get("id").is_none(),
            "store=false ids are not replayed"
        );

        let mut body = serde_json::json!({ "input": items });
        assert!(strip_reasoning_items(&mut body));
        assert_eq!(body["input"].as_array().map(Vec::len), Some(1));
    }

    /// Regression: the live API nests `code`/`message` under `error`, so a
    /// plan usage limit surfaced as "Error unknown: Unknown error" and was
    /// retried as transient for minutes.
    #[test]
    fn test_parse_sse_usage_limit_error_is_quota_exceeded() {
        let sse_body = r#"data: {"type":"error","error":{"type":"invalid_request_error","code":"subscription_sharing_usage_limit_exceeded","message":"The ChatGPT user has reached their Subscription Sharing usage limit.","param":null},"sequence_number":3}

"#;
        match parse_sse_response(sse_body) {
            Err(LlmError::QuotaExceeded { reason, .. }) => {
                assert!(reason.contains("usage limit"), "{reason}");
            }
            other => panic!("expected QuotaExceeded, got {other:?}"),
        }

        let failed = r#"data: {"type":"response.failed","response":{"status":"failed","error":{"code":"server_error","message":"boom"}}}

"#;
        match parse_sse_response(failed) {
            Err(LlmError::RequestFailed { reason, .. }) => assert!(reason.contains("boom")),
            other => panic!("expected RequestFailed, got {other:?}"),
        }
    }

    #[test]
    fn test_parse_sse_tool_call_response() {
        let sse_body = r#"data: {"type":"response.output_item.added","item":{"type":"function_call","id":"fc_1","call_id":"call_abc","name":"search"}}

data: {"type":"response.function_call_arguments.delta","item_id":"fc_1","delta":"{\"query\":"}

data: {"type":"response.function_call_arguments.delta","item_id":"fc_1","delta":"\"test\"}"}

data: {"type":"response.output_item.done","item":{"type":"function_call","id":"fc_1","call_id":"call_abc","name":"search","arguments":"{\"query\":\"test\"}"}}

data: {"type":"response.completed","response":{"status":"completed","usage":{"input_tokens":15,"output_tokens":8}}}

"#;
        let result = parse_sse_response(sse_body);
        assert!(result.is_ok());
        let parsed = result.unwrap();
        assert!(parsed.text_content.is_empty());
        assert_eq!(parsed.tool_calls.len(), 1);
        assert_eq!(parsed.tool_calls[0].id, "call_abc");
        assert_eq!(parsed.tool_calls[0].name, "search");
        assert_eq!(
            parsed.tool_calls[0].arguments,
            serde_json::json!({"query": "test"})
        );
        assert_eq!(parsed.finish_reason, FinishReason::ToolUse);
    }

    #[test]
    fn test_parse_sse_error_response() {
        let sse_body = r#"data: {"type":"error","code":"rate_limit_exceeded","message":"Too many requests"}

"#;
        let result = parse_sse_response(sse_body);
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("rate_limit_exceeded"));
    }

    #[test]
    fn test_parse_sse_failed_response() {
        let sse_body = r#"data: {"type":"response.failed","response":{"status":"failed","status_details":{"error":{"message":"Model overloaded"}}}}

"#;
        let result = parse_sse_response(sse_body);
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("Model overloaded"));
    }

    #[test]
    fn test_parse_sse_incomplete_status() {
        let sse_body = r#"data: {"type":"response.output_text.delta","delta":"partial"}

data: {"type":"response.completed","response":{"status":"incomplete","usage":{"input_tokens":5,"output_tokens":2}}}

"#;
        let result = parse_sse_response(sse_body);
        assert!(result.is_ok());
        let parsed = result.unwrap();
        assert_eq!(parsed.text_content, "partial");
        assert_eq!(parsed.finish_reason, FinishReason::Length);
    }

    /// `[DONE]` stops parsing (events after it are ignored), but on its own
    /// it is NOT a completion signal — the Responses API always emits
    /// `response.completed` before the SSE terminator. A `[DONE]` that arrives
    /// without a preceding `response.completed` is a truncated stream and must
    /// surface as a retryable error rather than a successful `Stop`.
    #[test]
    fn test_parse_sse_done_marker_without_completed_is_truncated() {
        let sse_body = r#"data: {"type":"response.output_text.delta","delta":"hello"}

data: [DONE]

data: {"type":"response.output_text.delta","delta":" ignored"}

"#;
        let result = parse_sse_response(sse_body);
        assert!(
            result.is_err(),
            "[DONE] without response.completed is truncated"
        );
        assert!(matches!(
            result.unwrap_err(),
            LlmError::StreamInterrupted { .. }
        ));
    }

    /// `[DONE]` after a proper `response.completed` is the normal terminator:
    /// parsing stops, later events are ignored, and the completed response is
    /// returned successfully.
    #[test]
    fn test_parse_sse_completed_then_done_marker() {
        let sse_body = r#"data: {"type":"response.output_text.delta","delta":"hello"}

data: {"type":"response.completed","response":{"status":"completed","usage":{"input_tokens":1,"output_tokens":1}}}

data: [DONE]

data: {"type":"response.output_text.delta","delta":" ignored"}

"#;
        let result = parse_sse_response(sse_body);
        assert!(result.is_ok());
        let parsed = result.unwrap();
        assert_eq!(parsed.text_content, "hello");
    }

    /// Regression: a stream that ends WITHOUT a terminal `response.completed`
    /// event (mid-stream disconnect) must NOT be reported as a successful
    /// `Stop`. Partial content that ends abruptly is a truncated stream and
    /// must surface as a typed retryable stream interruption.
    #[test]
    fn test_parse_sse_truncated_stream_with_partial_text_is_error() {
        let sse_body = r#"data: {"type":"response.output_item.added","item":{"type":"message","role":"assistant","id":"msg_1"}}

data: {"type":"response.output_text.delta","delta":"partial answer that got cut"}

"#;
        let result = parse_sse_response(sse_body);
        assert!(
            result.is_err(),
            "truncated stream must not be reported as success"
        );
        match result.unwrap_err() {
            LlmError::StreamInterrupted { reason, .. } => {
                assert!(
                    reason.contains("response.completed"),
                    "reason should explain the missing terminal event: {reason}"
                );
            }
            other => panic!("expected StreamInterrupted, got {other:?}"),
        }
    }

    /// Regression: a stream with no events at all (no content, no terminal
    /// completion) must surface as a typed stream interruption.
    #[test]
    fn test_parse_sse_truncated_stream_empty_is_error() {
        let sse_body = ":keepalive\n\n";
        let result = parse_sse_response(sse_body);
        assert!(
            result.is_err(),
            "empty truncated stream must not be reported as success"
        );
        assert!(matches!(
            result.unwrap_err(),
            LlmError::StreamInterrupted { .. }
        ));
    }

    /// A stream that produced tool calls but ended WITHOUT a terminal
    /// `response.completed` is still truncated and must surface as a retryable
    /// error, not a successful `ToolUse`.
    #[test]
    fn test_parse_sse_truncated_stream_with_tool_calls_is_error() {
        let sse_body = r#"data: {"type":"response.output_item.added","item":{"type":"function_call","id":"fc_1","call_id":"call_abc","name":"search"}}

data: {"type":"response.output_item.done","item":{"type":"function_call","id":"fc_1","call_id":"call_abc","name":"search","arguments":"{\"query\":\"test\"}"}}

"#;
        let result = parse_sse_response(sse_body);
        assert!(
            result.is_err(),
            "truncated stream with tool calls must not be reported as success"
        );
        assert!(matches!(
            result.unwrap_err(),
            LlmError::StreamInterrupted { .. }
        ));
    }

    /// An SSE `error` event whose message is a context-overflow error must map
    /// to `ContextLengthExceeded` (not generic `RequestFailed`) so the loop's
    /// context-shrink recovery fires.
    #[test]
    fn test_parse_sse_error_context_length_maps_to_context_exceeded() {
        let sse_body = r#"data: {"type":"error","code":"context_length_exceeded","message":"This model's maximum context length is 128000 tokens. However, your messages resulted in 150000 tokens."}

"#;
        let result = parse_sse_response(sse_body);
        match result {
            Err(LlmError::ContextLengthExceeded { used, limit }) => {
                assert_eq!(used, 150000);
                assert_eq!(limit, 128000);
            }
            other => panic!("expected ContextLengthExceeded, got {other:?}"),
        }
    }

    /// A `response.failed` event whose error message is a context-overflow
    /// error must also map to `ContextLengthExceeded`.
    #[test]
    fn test_parse_sse_failed_context_length_maps_to_context_exceeded() {
        let sse_body = r#"data: {"type":"response.failed","response":{"status":"failed","status_details":{"error":{"message":"prompt is too long: 200000 tokens > 128000 maximum"}}}}

"#;
        let result = parse_sse_response(sse_body);
        match result {
            Err(LlmError::ContextLengthExceeded { used, limit }) => {
                assert_eq!(used, 200000);
                assert_eq!(limit, 128000);
            }
            other => panic!("expected ContextLengthExceeded, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn test_provider_new() {
        let jwt = make_test_jwt("acct_test");
        let provider = OpenAiCodexProvider::new(
            "gpt-5.3-codex",
            "https://chatgpt.com/backend-api/codex",
            &jwt,
            300,
        );
        assert!(provider.is_ok());
        let provider = provider.unwrap();
        assert_eq!(provider.model_name(), "gpt-5.3-codex");
        assert_eq!(provider.cost_per_token(), (Decimal::ZERO, Decimal::ZERO));
        assert_eq!(provider.calculate_cost(1000, 500), Decimal::ZERO);
    }

    #[tokio::test]
    async fn test_update_token() {
        let jwt1 = make_test_jwt("acct_old");
        let provider = OpenAiCodexProvider::new(
            "gpt-5.3-codex",
            "https://chatgpt.com/backend-api/codex",
            &jwt1,
            300,
        )
        .unwrap();

        let jwt2 = make_test_jwt("acct_new");
        let result = provider.update_token(&jwt2).await;
        assert!(result.is_ok());

        // Verify account_id was updated
        let auth = provider.auth.read().await;
        assert_eq!(auth.account_id, "acct_new");
    }

    #[test]
    fn test_build_request_body_structure() {
        let jwt = make_test_jwt("acct_test");
        let provider = OpenAiCodexProvider::new(
            "gpt-5.3-codex",
            "https://chatgpt.com/backend-api/codex",
            &jwt,
            300,
        )
        .unwrap();

        let messages = vec![
            ChatMessage::system("You are helpful"),
            ChatMessage::user("Hello"),
        ];

        let body = provider.build_request_body(
            &provider.model,
            &messages,
            None,
            None,
            None,
            &std::collections::HashMap::new(),
        );

        assert_eq!(body["model"], "gpt-5.3-codex");
        assert_eq!(body["store"], false);
        assert_eq!(body["stream"], true);
        assert_eq!(body["instructions"], "You are helpful");
        // input should only contain the user message, not system
        let input = body["input"].as_array().unwrap();
        assert_eq!(input.len(), 1);
        assert_eq!(input[0]["role"], "user");
        // No tools
        assert!(body.get("tools").is_none());
        // No thread_id in metadata -> no prompt_cache_key on the wire.
        assert!(body.get("prompt_cache_key").is_none());
    }

    #[test]
    fn test_build_request_body_includes_prompt_cache_key_from_thread_id_metadata() {
        let jwt = make_test_jwt("acct_test");
        let provider = OpenAiCodexProvider::new(
            "gpt-5.3-codex",
            "https://chatgpt.com/backend-api/codex",
            &jwt,
            300,
        )
        .unwrap();

        let messages = vec![ChatMessage::user("Hello")];
        let mut metadata = std::collections::HashMap::new();
        metadata.insert(
            crate::provider::PROMPT_CACHE_KEY_METADATA.to_string(),
            "thread-abc-123".to_string(),
        );

        let body =
            provider.build_request_body(&provider.model, &messages, None, None, None, &metadata);

        assert_eq!(body["prompt_cache_key"], "thread-abc-123");
    }

    /// One-shot loopback capture server: returns the base URL and a handle
    /// resolving to the captured request body. Replies 400 — these tests
    /// assert the request wire shape, not response handling. Mirrors
    /// `anthropic_oauth::tests::capture_one_request`.
    async fn capture_one_request() -> (String, tokio::sync::oneshot::Receiver<String>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("loopback listener");
        let base_url = format!(
            "http://{}",
            listener.local_addr().expect("loopback address")
        );
        let (tx, rx) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept request");
            let mut request = Vec::new();
            let mut buffer = [0_u8; 4096];
            loop {
                let read = socket.read(&mut buffer).await.expect("read request");
                if read == 0 {
                    return;
                }
                request.extend_from_slice(&buffer[..read]);
                let Some(header_end) = request.windows(4).position(|bytes| bytes == b"\r\n\r\n")
                else {
                    continue;
                };
                let headers =
                    std::str::from_utf8(&request[..header_end]).expect("request headers are UTF-8");
                let content_length = headers
                    .lines()
                    .find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        name.eq_ignore_ascii_case("content-length")
                            .then_some(value.trim())
                    })
                    .expect("content length header")
                    .parse::<usize>()
                    .expect("content length is numeric");
                let body_start = header_end + 4;
                if request.len() < body_start + content_length {
                    continue;
                }
                tx.send(
                    String::from_utf8(request[body_start..body_start + content_length].to_vec())
                        .expect("request body is UTF-8"),
                )
                .expect("test receives captured request");
                socket
                    .write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n")
                    .await
                    .expect("write test response");
                return;
            }
        });
        (base_url, rx)
    }

    async fn captured_json(rx: tokio::sync::oneshot::Receiver<String>) -> serde_json::Value {
        let body = tokio::time::timeout(std::time::Duration::from_secs(5), rx)
            .await
            .expect("request capture timed out")
            .expect("captured request body");
        serde_json::from_str(&body).expect("captured body is JSON")
    }

    /// Wire-level pin: the public `complete()` path must carry the
    /// `prompt_cache_key` metadata all the way onto the wire, not just
    /// through `build_request_body` called directly.
    #[tokio::test]
    async fn complete_public_path_sends_prompt_cache_key_metadata_on_the_wire() {
        let (base_url, captured) = capture_one_request().await;
        let jwt = make_test_jwt("acct_test");
        let provider = OpenAiCodexProvider::new("gpt-5.3-codex", &base_url, &jwt, 5).unwrap();

        let mut request = CompletionRequest::new(vec![ChatMessage::user("hello")]);
        request.metadata.insert(
            crate::provider::PROMPT_CACHE_KEY_METADATA.to_string(),
            "hashed-cache-key-abc".to_string(),
        );

        #[expect(
            clippy::let_underscore_must_use,
            reason = "only the captured request body is asserted; the capture server's canned reply need not parse"
        )]
        let _ = provider.complete(request).await;
        let body = captured_json(captured).await;

        assert_eq!(body["prompt_cache_key"], "hashed-cache-key-abc");
    }

    /// Same wire-level pin for the tool-use entry point: `complete_with_tools`
    /// builds its request body through a different call site than `complete`,
    /// so it needs its own coverage.
    #[tokio::test]
    async fn complete_with_tools_public_path_sends_prompt_cache_key_metadata_on_the_wire() {
        let (base_url, captured) = capture_one_request().await;
        let jwt = make_test_jwt("acct_test");
        let provider = OpenAiCodexProvider::new("gpt-5.3-codex", &base_url, &jwt, 5).unwrap();

        let mut request = ToolCompletionRequest::new(
            vec![ChatMessage::user("search for x")],
            vec![ToolDefinition {
                name: "search".to_string(),
                description: "Search for things".to_string(),
                parameters: serde_json::json!({"type": "object"}),
            }],
        );
        request.metadata.insert(
            crate::provider::PROMPT_CACHE_KEY_METADATA.to_string(),
            "hashed-cache-key-xyz".to_string(),
        );

        #[expect(
            clippy::let_underscore_must_use,
            reason = "only the captured request body is asserted; the capture server's canned reply need not parse"
        )]
        let _ = provider.complete_with_tools(request).await;
        let body = captured_json(captured).await;

        assert_eq!(body["prompt_cache_key"], "hashed-cache-key-xyz");
    }

    /// A plan model picked per turn, with its effort, reaches the wire
    /// through the router: the request's model wins over the configured one.
    #[tokio::test]
    async fn a_routed_plan_model_and_effort_reach_the_wire() {
        struct NoRoutes;
        #[async_trait]
        impl crate::provider_routing::RoutedProviderSource for NoRoutes {
            async fn provider(&self, id: &str) -> Result<Arc<dyn LlmProvider>, LlmError> {
                Err(LlmError::RequestFailed {
                    provider: id.to_string(),
                    reason: "no routes in this test".to_string(),
                })
            }
        }
        let (base_url, captured) = capture_one_request().await;
        let jwt = make_test_jwt("acct_test");
        let provider = OpenAiCodexProvider::new("gpt-6.1-sol", &base_url, &jwt, 5).unwrap();
        let router =
            crate::provider_routing::ProviderRouter::new(Arc::new(provider), Arc::new(NoRoutes));
        assert_eq!(
            router.effective_model_name(Some("::gpt-6-sol::high")),
            "gpt-6-sol"
        );

        let mut request = CompletionRequest::new(vec![ChatMessage::user("hello")]);
        request.model = Some("::gpt-6-sol::high".to_string());
        #[expect(
            clippy::let_underscore_must_use,
            reason = "only the captured request body is asserted; the capture server's canned reply need not parse"
        )]
        let _ = router.complete(request).await;
        let body = captured_json(captured).await;

        assert_eq!(body["model"], "gpt-6-sol");
        assert_eq!(body["reasoning"]["effort"], "high");
    }

    #[test]
    fn plan_models_come_from_the_listed_api_models_of_the_codex_cache() {
        let cache = serde_json::json!({ "models": [
            { "slug": "gpt-6.1-sol", "visibility": "list", "supported_in_api": true },
            { "slug": "gpt-reserve", "visibility": "hide", "supported_in_api": true },
            { "slug": "gpt-6-luna", "visibility": "list" },
            { "slug": "cli-only", "visibility": "list", "supported_in_api": false },
        ]});
        assert_eq!(
            plan_models_from_cache(cache.to_string().as_bytes()),
            ["gpt-6.1-sol", "gpt-6-luna"]
        );
        assert!(plan_models_from_cache(b"not json").is_empty());
    }

    #[tokio::test]
    async fn complete_public_path_omits_prompt_cache_key_when_unsupported() {
        let (base_url, captured) = capture_one_request().await;
        let jwt = make_test_jwt("acct_test");
        let provider = OpenAiCodexProvider::new("gpt-5.3-codex", &base_url, &jwt, 5)
            .unwrap()
            .with_unsupported_params(vec!["prompt_cache_key".to_string()]);

        let mut request = CompletionRequest::new(vec![ChatMessage::user("hello")]);
        request.metadata.insert(
            crate::provider::PROMPT_CACHE_KEY_METADATA.to_string(),
            "hashed-cache-key-abc".to_string(),
        );

        #[expect(
            clippy::let_underscore_must_use,
            reason = "only the captured request body is asserted; the capture server's canned reply need not parse"
        )]
        let _ = provider.complete(request).await;
        let body = captured_json(captured).await;

        assert!(body.get("prompt_cache_key").is_none());
    }

    #[test]
    fn test_build_request_body_with_tools() {
        let jwt = make_test_jwt("acct_test");
        let provider = OpenAiCodexProvider::new(
            "gpt-5.3-codex",
            "https://chatgpt.com/backend-api/codex",
            &jwt,
            300,
        )
        .unwrap();

        let messages = vec![ChatMessage::user("Search for X")];
        let tools = vec![ToolDefinition {
            name: "search".to_string(),
            description: "Search for things".to_string(),
            parameters: serde_json::json!({"type": "object"}),
        }];

        let body = provider.build_request_body(
            &provider.model,
            &messages,
            Some(&tools),
            None,
            None,
            &std::collections::HashMap::new(),
        );

        assert!(body.get("tools").is_some());
        let tools_arr = body["tools"].as_array().unwrap();
        assert_eq!(tools_arr.len(), 1);
        assert_eq!(tools_arr[0]["type"], "function");
        assert_eq!(body["tool_choice"], "auto");
        assert_eq!(body["parallel_tool_calls"], true);
    }

    #[test]
    fn plan_wire_namespaces_tools_and_replayed_calls() {
        let provider =
            OpenAiCodexProvider::new_plan("gpt-5.5", "https://api.openai.com/v1", "opaque", 300)
                .unwrap();
        let messages = vec![
            ChatMessage::user("hi"),
            ChatMessage::assistant_with_tool_calls(
                None,
                vec![ToolCall {
                    id: "c1".into(),
                    name: "echo".into(),
                    arguments: serde_json::json!({}),
                    reasoning: None,
                    arguments_parse_error: None,
                    signature: None,
                }],
            ),
            ChatMessage::tool_result("c1", "echo", "ok"),
        ];
        let tools = vec![ToolDefinition {
            name: "echo".to_string(),
            description: "Echo".to_string(),
            parameters: serde_json::json!({"type": "object"}),
        }];
        let body = provider.build_request_body(
            &provider.model,
            &messages,
            Some(&tools),
            Some("echo"),
            None,
            &std::collections::HashMap::new(),
        );
        assert_eq!(body["tools"][0]["type"], "namespace");
        assert_eq!(body["tools"][0]["tools"][0]["name"], "echo");
        assert_eq!(body["tool_choice"]["namespace"], PLAN_TOOL_NAMESPACE);
        let call = body["input"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["type"] == "function_call")
            .unwrap();
        assert_eq!(call["namespace"], PLAN_TOOL_NAMESPACE);
        assert_eq!(body["store"], false);
    }

    #[test]
    fn test_build_request_body_encodes_native_response_schema() {
        let jwt = make_test_jwt("acct_test");
        let provider = OpenAiCodexProvider::new(
            "gpt-5.3-codex",
            "https://chatgpt.com/backend-api/codex",
            &jwt,
            300,
        )
        .unwrap();
        let schema = crate::provider::JsonSchemaResponseFormat::strict(
            "suggestions",
            serde_json::json!({"type": "object", "properties": {"items": {"type": "array"}}}),
        );
        let format = crate::provider::CompletionResponseFormat::JsonSchema(schema.clone());

        let body = provider.build_request_body(
            &provider.model,
            &[ChatMessage::user("Return suggestions")],
            None,
            None,
            Some(&format),
            &std::collections::HashMap::new(),
        );

        assert_eq!(
            body["text"]["format"],
            serde_json::json!({
                "type": "json_schema",
                "name": "suggestions",
                "schema": schema.schema,
                "strict": true,
            })
        );
    }

    #[test]
    fn test_parse_sse_multiple_tool_calls() {
        let sse_body = r#"data: {"type":"response.output_item.added","item":{"type":"function_call","id":"fc_1","call_id":"call_1","name":"read_file"}}

data: {"type":"response.function_call_arguments.done","item_id":"fc_1","arguments":"{\"path\":\"/tmp/a\"}"}

data: {"type":"response.output_item.done","item":{"type":"function_call","id":"fc_1","call_id":"call_1","name":"read_file","arguments":"{\"path\":\"/tmp/a\"}"}}

data: {"type":"response.output_item.added","item":{"type":"function_call","id":"fc_2","call_id":"call_2","name":"read_file"}}

data: {"type":"response.function_call_arguments.done","item_id":"fc_2","arguments":"{\"path\":\"/tmp/b\"}"}

data: {"type":"response.output_item.done","item":{"type":"function_call","id":"fc_2","call_id":"call_2","name":"read_file","arguments":"{\"path\":\"/tmp/b\"}"}}

data: {"type":"response.completed","response":{"status":"completed","usage":{"input_tokens":20,"output_tokens":12}}}

"#;
        let result = parse_sse_response(sse_body);
        assert!(result.is_ok());
        let parsed = result.unwrap();
        assert_eq!(parsed.tool_calls.len(), 2);
        assert_eq!(parsed.tool_calls[0].id, "call_1");
        assert_eq!(parsed.tool_calls[0].name, "read_file");
        assert_eq!(parsed.tool_calls[1].id, "call_2");
        assert_eq!(parsed.tool_calls[1].name, "read_file");
        assert_eq!(parsed.finish_reason, FinishReason::ToolUse);
    }

    /// Regression test: tool names with dots (e.g. MCP tools) must be sanitized
    /// to match OpenAI's `^[a-zA-Z0-9_-]+$` pattern.
    #[test]
    fn test_sanitize_tool_name_replaces_dots() {
        assert_eq!(super::sanitize_tool_name("memory_search"), "memory_search");
        assert_eq!(
            super::sanitize_tool_name("mcp.server.tool"),
            "mcp_server_tool"
        );
        assert_eq!(super::sanitize_tool_name("tool@v2"), "tool_v2");
        assert_eq!(super::sanitize_tool_name("my-tool"), "my-tool");
    }

    /// Regression test: convert_tool_definition sanitizes the name.
    #[test]
    fn test_convert_tool_definition_sanitizes_name() {
        let tool = ToolDefinition {
            name: "mcp.server.search".to_string(),
            description: "Search".to_string(),
            parameters: serde_json::json!({"type": "object", "properties": {}}),
        };
        let json = super::convert_tool_definition(&tool);
        assert_eq!(json["name"], "mcp_server_search");
    }

    /// Regression test: function_call items sanitize tool names.
    #[test]
    fn test_convert_message_sanitizes_tool_call_name() {
        let tool_calls = vec![ToolCall {
            id: "call_1".to_string(),
            name: "mcp.server.search".to_string(),
            arguments: serde_json::json!({"q": "test"}),
            reasoning: None,
            signature: None,
            arguments_parse_error: None,
        }];
        let msg = ChatMessage::assistant_with_tool_calls(None, tool_calls);
        let items = super::convert_message(&msg, 0);
        assert_eq!(items[0]["name"], "mcp_server_search");
    }

    /// Regression: sanitized tool names in API responses must be reverse-mapped
    /// back to original names so the tool registry can look them up.
    #[test]
    fn test_sanitized_name_reverse_mapping() {
        use std::collections::HashMap;

        let tools = [
            ToolDefinition {
                name: "mcp.server.search".to_string(),
                description: "Search".to_string(),
                parameters: serde_json::json!({"type": "object", "properties": {}}),
            },
            ToolDefinition {
                name: "memory_search".to_string(),
                description: "Memory".to_string(),
                parameters: serde_json::json!({"type": "object", "properties": {}}),
            },
        ];

        // Build name map (same logic as complete_with_tools)
        let name_map: HashMap<String, String> = tools
            .iter()
            .filter_map(|t| {
                let sanitized = super::sanitize_tool_name(&t.name);
                if sanitized != t.name {
                    Some((sanitized, t.name.clone()))
                } else {
                    None
                }
            })
            .collect();

        // Only the MCP tool should appear (its name changed)
        assert_eq!(name_map.len(), 1);
        assert_eq!(
            name_map.get("mcp_server_search"),
            Some(&"mcp.server.search".to_string())
        );

        // Simulate a tool call coming back with the sanitized name
        let mut tc = ToolCall {
            id: "call_1".to_string(),
            name: "mcp_server_search".to_string(),
            arguments: serde_json::json!({}),
            reasoning: None,
            signature: None,
            arguments_parse_error: None,
        };
        if let Some(original) = name_map.get(&tc.name) {
            tc.name = original.clone();
        }
        assert_eq!(tc.name, "mcp.server.search");
    }

    /// Regression test for #1969: orphaned tool results must be sanitized
    /// before building the request body, otherwise the Responses API returns
    /// HTTP 400 because function_call_output references a non-existent call_id.
    #[test]
    fn test_build_request_sanitizes_orphaned_tool_results() {
        use crate::provider::sanitize_tool_messages;

        // An orphaned tool result: no preceding assistant message with a
        // matching tool_call for "call_orphan".
        let mut messages = vec![
            ChatMessage::system("You are helpful"),
            ChatMessage::user("hello"),
            ChatMessage::assistant("I'll use a tool"),
            ChatMessage::tool_result("call_orphan", "search", "found 3 results"),
        ];

        // Before sanitization the message is Role::Tool with a tool_call_id.
        assert_eq!(messages[3].role, Role::Tool);
        assert_eq!(messages[3].tool_call_id, Some("call_orphan".to_string()));

        sanitize_tool_messages(&mut messages);

        // After sanitization it must be rewritten to a user message.
        assert_eq!(messages[3].role, Role::User);
        assert!(messages[3].content.contains("[Tool `search` returned:"));
        assert!(messages[3].content.contains("found 3 results"));
        assert!(messages[3].tool_call_id.is_none());
        assert!(messages[3].name.is_none());

        // Verify the rewritten message converts to a user input item (not
        // a function_call_output that would cause HTTP 400).
        let jwt = make_test_jwt("acct_test");
        let provider = OpenAiCodexProvider::new(
            "gpt-5.3-codex",
            "https://chatgpt.com/backend-api/codex",
            &jwt,
            300,
        )
        .unwrap();

        let body = provider.build_request_body(
            &provider.model,
            &messages,
            None,
            None,
            None,
            &std::collections::HashMap::new(),
        );
        let input = body["input"].as_array().unwrap();

        // Should have 3 non-system items: user, assistant, rewritten-user
        assert_eq!(input.len(), 3);
        // The last item must be a user message, not a function_call_output
        assert_eq!(input[2]["role"], "user");
        assert!(
            input[2]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("[Tool `search` returned:")
        );
    }

    /// Regression: the host reminders that trail the transcript (memory
    /// recall, runtime clock) were sent after the last `function_call_output`
    /// as a user item, so every loop step read as a new user turn and the
    /// model re-ran `get_app_state` instead of acting. They now ride right
    /// after the user's message and the request ends on the tool output.
    #[test]
    fn trailing_host_reminders_ride_after_the_user_message_not_the_tool_output() {
        let call = ToolCall {
            id: "call_state".to_string(),
            name: "computer_use_get_app_state".to_string(),
            arguments: serde_json::json!({"app": "WhatsApp"}),
            reasoning: None,
            signature: None,
            arguments_parse_error: None,
        };
        let messages = vec![
            ChatMessage::system("instructions"),
            ChatMessage::user("read the group chat"),
            ChatMessage::assistant_with_tool_calls(None, vec![call]),
            ChatMessage::tool_result("call_state", "computer_use_get_app_state", "tree"),
            ChatMessage::host_reminder("Current date/time at loop start: 12:05"),
        ];
        let jwt = make_test_jwt("acct_test");
        let provider = OpenAiCodexProvider::new(
            "gpt-6.1-terra",
            "https://chatgpt.com/backend-api/codex",
            &jwt,
            300,
        )
        .unwrap();

        let body = provider.build_request_body(
            &provider.model,
            &messages,
            None,
            None,
            None,
            &std::collections::HashMap::new(),
        );
        let input = body["input"].as_array().unwrap();
        let shape: Vec<&str> = input
            .iter()
            .map(|item| {
                item["type"]
                    .as_str()
                    .or_else(|| item["role"].as_str())
                    .unwrap_or("?")
            })
            .collect();
        assert_eq!(
            shape,
            ["user", "user", "function_call", "function_call_output"]
        );
        assert!(
            input[1]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("Current date/time at loop start")
        );

        // Before any tool call there is nothing to protect: order unchanged.
        let first_step = provider.build_request_body(
            &provider.model,
            &[
                ChatMessage::user("read the group chat"),
                ChatMessage::host_reminder("clock"),
            ],
            None,
            None,
            None,
            &std::collections::HashMap::new(),
        );
        assert_eq!(first_step["input"].as_array().map(Vec::len), Some(2));
        assert!(
            first_step["input"][1]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("clock")
        );
    }
}

// OpenAI platform API-key route (`OPENAI_API_KEY`), kept out of this file
// for its size budget: `src/openai_codex_provider/api_key_tests.rs`.
#[cfg(test)]
mod api_key_tests;
