//! The Responses-API projection of a run: wait / retrieve over the run's
//! transcript, its projected status, and its parked client-tool calls.
//!
//! Evicted from composition's `llm_admin/openai_compat_serve.rs` (Wave 4C).
//! Everything here is OpenAI wire semantics over vocabulary this crate already
//! speaks (`ironclaw_threads` records, `ironclaw_product_contracts`
//! projections, `ironclaw_host_api` turn ids). The runtime half — the thread
//! service, the turn coordinator and the external-tool catalog, two of which
//! sit on this crate's `BoundaryRule` forbidden list — reaches it through
//! [`OpenAiCompatRunReadPort`], which composition implements.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use ironclaw_host_api::ids::ThreadId;
use ironclaw_host_api::turn::{IdempotencyKey, TurnGateRef, TurnScope};
use ironclaw_loop_contracts::LoopModelUsage;
use ironclaw_product_contracts::outbound::{
    ProductOutboundEnvelope, ProductOutboundPayload, ProductProjectionItem, ProductProjectionState,
    ProjectionCursor,
};
use ironclaw_product_contracts::projection::{
    ProjectionReadRequest, ProjectionStream, ProjectionSubscriptionRequest,
};
use ironclaw_threads::{
    MessageKind, MessageStatus, SessionThreadError, ThreadMessageId, ThreadMessageRecord,
    ThreadScope, ToolResultReferenceEnvelope,
};
use sha2::{Digest, Sha256};

use crate::{
    OpenAiCompatActorScope, OpenAiCompatCost, OpenAiCompatErrorKind, OpenAiCompatHttpError,
    OpenAiCompatResourceBinding, OpenAiCompatResourceMapping, OpenAiPromptTokensDetails,
    OpenAiResponseErrorObject, OpenAiResponseId, OpenAiResponseInputTokensDetails,
    OpenAiResponseObject, OpenAiResponseOutputItem, OpenAiResponseOutputItemStatus,
    OpenAiResponseProjection, OpenAiResponseReadRequest, OpenAiResponseStatus, OpenAiResponseUsage,
    OpenAiResponseWaitRequest, OpenAiResponsesMessageRole, OpenAiResponsesProjectionReader,
    OpenAiUsage,
};

const PROJECTION_POLL_INTERVAL: Duration = Duration::from_millis(100);
const PENDING_EXTERNAL_TOOL_FALLBACK_DELAY: Duration = Duration::from_secs(10);

/// A tool call as the Responses surface renders it: a call the run made
/// (recovered from its provider-call record) or one parked on the client.
#[derive(Debug, Clone, PartialEq)]
pub struct OpenAiCompatToolCall {
    pub call_id: String,
    pub name: String,
    pub arguments: serde_json::Value,
}

/// The slice of persisted run state the Responses surface reads.
#[derive(Debug, Clone, PartialEq)]
pub struct OpenAiCompatRunStateView {
    /// The run is parked on a client-supplied (external) tool call.
    pub blocked_external_tool: bool,
    /// The run's cumulative provider-reported usage, when any.
    pub model_usage: Option<LoopModelUsage>,
}

/// Runtime reads the Responses projection needs, implemented by host
/// composition over the thread service, the turn coordinator and the
/// external-tool catalog.
#[async_trait]
pub trait OpenAiCompatRunReadPort: Send + Sync {
    /// Whether a finalized assistant message exists for the run.
    async fn run_completed(
        &self,
        scope: ThreadScope,
        thread_id: ThreadId,
        turn_run_id: String,
    ) -> Result<bool, SessionThreadError>;

    /// The thread's history projection (keeps `turn_run_id`).
    async fn thread_history(
        &self,
        scope: ThreadScope,
        thread_id: ThreadId,
    ) -> Result<Vec<ThreadMessageRecord>, SessionThreadError>;

    /// The provider calls behind the given tool-result messages, from the
    /// context projection (which keeps `tool_result_provider_call`). The
    /// provider-protocol name stays on the host side of this port.
    async fn provider_calls(
        &self,
        scope: ThreadScope,
        thread_id: ThreadId,
        message_ids: Vec<ThreadMessageId>,
    ) -> Result<HashMap<ThreadMessageId, OpenAiCompatToolCall>, SessionThreadError>;

    /// The run's parked external tool calls. Empty when none are recorded.
    async fn pending_external_calls(
        &self,
        turn_run_id: &str,
    ) -> Result<Vec<OpenAiCompatToolCall>, OpenAiCompatHttpError>;

    /// Whether persisted run state is readable at all. Without it, a parked
    /// run is recognized from projection events instead.
    fn tracks_run_state(&self) -> bool;

    /// The run's persisted state; `Ok(None)` when the run is not found in the
    /// caller's scope (or run state is not tracked).
    async fn run_state(
        &self,
        actor_scope: &OpenAiCompatActorScope,
        thread_id: ThreadId,
        turn_run_id: &str,
    ) -> Result<Option<OpenAiCompatRunStateView>, OpenAiCompatHttpError>;
}

/// A response run's projected `output` items plus whether the run's final
/// assistant message has been finalized (i.e. the run is complete).
#[derive(Debug, Clone)]
pub struct OpenAiResponseRunOutput {
    pub items: Vec<OpenAiResponseOutputItem>,
    pub assistant_finalized: bool,
}

/// [`OpenAiResponsesProjectionReader`] over a run's transcript, its projection
/// events, and its persisted state.
pub struct OpenAiResponsesThreadProjectionReader {
    runs: Arc<dyn OpenAiCompatRunReadPort>,
    projection_stream: Arc<dyn ProjectionStream>,
    poll_interval: Duration,
}

impl OpenAiResponsesThreadProjectionReader {
    pub fn new(
        runs: Arc<dyn OpenAiCompatRunReadPort>,
        projection_stream: Arc<dyn ProjectionStream>,
    ) -> Self {
        Self {
            runs,
            projection_stream,
            poll_interval: PROJECTION_POLL_INTERVAL,
        }
    }

    /// Override the wait loop's poll interval (tests poll fast).
    pub fn with_poll_interval(mut self, poll_interval: Duration) -> Self {
        self.poll_interval = poll_interval;
        self
    }

    /// The parked external tool calls for a run, rendered as `function_call`
    /// output items. Empty when the run has no recorded pending calls.
    async fn pending_external_tool_items(
        &self,
        submitted_run_id: &str,
    ) -> Result<Vec<OpenAiResponseOutputItem>, OpenAiCompatHttpError> {
        Ok(self
            .runs
            .pending_external_calls(submitted_run_id)
            .await?
            .into_iter()
            .map(|call| OpenAiResponseOutputItem::FunctionCall {
                id: format!("fc_{}", call.call_id),
                status: Some(OpenAiResponseOutputItemStatus::Completed),
                call_id: call.call_id,
                name: call.name,
                arguments: serde_json::to_string(&call.arguments)
                    .unwrap_or_else(|_| "{}".to_string()),
            })
            .collect())
    }

    async fn has_pending_external_tool_calls(
        &self,
        submitted_run_id: &str,
    ) -> Result<bool, OpenAiCompatHttpError> {
        Ok(!self
            .runs
            .pending_external_calls(submitted_run_id)
            .await?
            .is_empty())
    }

    async fn can_surface_pending_external_tool_fallback(
        &self,
        request: &ProjectionReadRequest,
        actor_scope: &OpenAiCompatActorScope,
        submitted_run_id: &str,
    ) -> Result<bool, OpenAiCompatHttpError> {
        if !self.runs.tracks_run_state() {
            return Ok(true);
        }
        self.run_blocked_external_tool_from_state(request, actor_scope, submitted_run_id)
            .await
    }

    /// Read the run's cumulative token usage from persisted run state and render
    /// it as an OpenAI-compatible `usage` object (with USD cost). Best-effort:
    /// returns `None` when run state is not tracked, the run can't be read, or
    /// the run reported no usage (replay stubs, usage-less providers). The model
    /// is priced by the caller's requested model — which, once model selection
    /// routes it, is also the model that actually ran.
    async fn read_run_usage(
        &self,
        projection_read: &ProjectionReadRequest,
        actor_scope: &OpenAiCompatActorScope,
        submitted_run_id: &str,
        requested_model: &str,
    ) -> Option<OpenAiResponseUsage> {
        if !self.runs.tracks_run_state() {
            return None;
        }
        let state = self
            .runs
            .run_state(
                actor_scope,
                projection_read.scope.thread_id.clone(),
                submitted_run_id,
            )
            .await
            // silent-ok: best-effort usage read — a missing/unreadable run
            // state yields no usage object, not a request failure.
            .ok()??;
        let usage = state.model_usage?;
        Some(OpenAiResponseUsage::from_model_usage(
            &usage,
            requested_model,
        ))
    }

    /// Project a single response run into OpenAI Responses `output` items: every
    /// tool call paired with its raw output, then the run's finalized assistant
    /// message. Tool items always precede the assistant message regardless of
    /// transcript sequence — the assistant draft's sequence is reserved when the
    /// turn starts, which can predate the tool results it later produces.
    ///
    /// The data is joined from two thread-service reads because neither one
    /// alone carries everything: the history projection keeps `turn_run_id`
    /// (run attribution) plus the tool-result envelope content (the raw
    /// `model_observation`) but strips `tool_result_provider_call`, while the
    /// context projection preserves the provider call (function name, arguments,
    /// call id) but drops `turn_run_id`. Joining by `message_id` recovers both.
    pub async fn read_run_output(
        &self,
        request: &ProjectionReadRequest,
        turn_run_id: String,
        public_id: &OpenAiResponseId,
    ) -> Result<OpenAiResponseRunOutput, OpenAiCompatHttpError> {
        let thread_scope = thread_scope_from_projection_read(request)?;
        let thread_id = request.scope.thread_id.clone();

        let history = self
            .runs
            .thread_history(thread_scope.clone(), thread_id.clone())
            .await
            .map_err(map_thread_read_error)?;

        let run_messages: Vec<&ThreadMessageRecord> = history
            .iter()
            .filter(|message| message.turn_run_id.as_deref() == Some(turn_run_id.as_str()))
            .collect();

        // Tool calls/outputs, in transcript order. Finalized only: history can
        // surface redacted/deleted messages, and matching the finalized status
        // these rows are appended with avoids leaking redacted tool activity
        // (including a `tool_result_ref` fallback call id).
        let mut tool_results: Vec<&ThreadMessageRecord> = run_messages
            .iter()
            .copied()
            .filter(|message| {
                message.kind == MessageKind::ToolResultReference
                    && message.status == MessageStatus::Finalized
            })
            .collect();
        tool_results.sort_by_key(|message| message.sequence);
        // The run's single finalized assistant reply (drafts dedup by run).
        let assistant = run_messages
            .iter()
            .copied()
            .filter(|message| {
                message.kind == MessageKind::Assistant && message.status == MessageStatus::Finalized
            })
            .max_by_key(|message| message.sequence);

        let message_ids: Vec<ThreadMessageId> = tool_results
            .iter()
            .map(|message| message.message_id)
            .collect();
        let provider_calls = if message_ids.is_empty() {
            HashMap::new()
        } else {
            self.runs
                .provider_calls(thread_scope, thread_id, message_ids)
                .await
                .map_err(map_thread_read_error)?
        };

        let mut items = Vec::with_capacity(tool_results.len() * 2 + 1);
        for message in tool_results {
            push_tool_output_items(&mut items, message, &provider_calls);
        }
        if let Some(message) = assistant {
            items.push(OpenAiResponseOutputItem::Message {
                id: format!("msg_{}", public_id.as_str()),
                status: Some(OpenAiResponseOutputItemStatus::Completed),
                role: OpenAiResponsesMessageRole::Assistant,
                content: serde_json::json!([{
                    "type": "output_text",
                    "text": message.content.clone().unwrap_or_default(),
                }]),
            });
        }

        Ok(OpenAiResponseRunOutput {
            items,
            assistant_finalized: assistant.is_some(),
        })
    }

    /// Cheap completion gate for the wait poll loop: the run has produced its
    /// final reply once a finalized assistant message exists for it. Kept
    /// separate from [`Self::read_run_output`] so polling does not repeatedly
    /// read the full transcript while waiting.
    async fn run_completed(
        &self,
        request: &ProjectionReadRequest,
        turn_run_id: String,
    ) -> Result<bool, OpenAiCompatHttpError> {
        let thread_scope = thread_scope_from_projection_read(request)?;
        self.runs
            .run_completed(thread_scope, request.scope.thread_id.clone(), turn_run_id)
            .await
            .map_err(map_thread_read_error)
    }

    /// Drain the projection event stream for the run's latest status. Used while
    /// polling so a failed/cancelled run surfaces even before (or without) a
    /// finalized assistant message.
    async fn read_projected_response_status(
        &self,
        request: &ProjectionReadRequest,
        actor_scope: &OpenAiCompatActorScope,
        submitted_run_id: &str,
        after_cursor: Option<ProjectionCursor>,
    ) -> Result<ProjectedResponseStatusRead, OpenAiCompatHttpError> {
        let events = self
            .projection_stream
            .drain(ProjectionSubscriptionRequest {
                actor: request.actor.clone(),
                scope: request.scope.clone(),
                after_cursor,
            })
            .await?;
        let next_cursor = events.last().map(|event| event.projection_cursor().clone());
        let blocked_external_tool = if self.runs.tracks_run_state() {
            self.run_blocked_external_tool_from_state(request, actor_scope, submitted_run_id)
                .await?
        } else {
            run_blocked_external_tool_from_projection_events(&events, submitted_run_id)
        };
        Ok(ProjectedResponseStatusRead {
            status: response_status_from_projection_events(&events, submitted_run_id),
            blocked_external_tool,
            next_cursor,
        })
    }

    async fn run_blocked_external_tool_from_state(
        &self,
        request: &ProjectionReadRequest,
        actor_scope: &OpenAiCompatActorScope,
        submitted_run_id: &str,
    ) -> Result<bool, OpenAiCompatHttpError> {
        Ok(self
            .runs
            .run_state(
                actor_scope,
                request.scope.thread_id.clone(),
                submitted_run_id,
            )
            .await?
            .is_some_and(|state| state.blocked_external_tool))
    }

    /// The completed response for a run whose output is ready to hand back:
    /// its transcript items, optionally followed by its parked client-tool
    /// calls, priced with its usage.
    async fn completed_response(
        &self,
        request: &OpenAiResponseWaitRequest,
        submitted_run_id: &str,
        include_pending_external_tools: bool,
    ) -> Result<OpenAiResponseProjection, OpenAiCompatHttpError> {
        let usage = self
            .read_run_usage(
                &request.projection_read,
                &request.actor_scope,
                submitted_run_id,
                &request.requested_model,
            )
            .await;
        let mut projection = self
            .read_run_output(
                &request.projection_read,
                submitted_run_id.to_string(),
                &request.public_id,
            )
            .await?;
        if include_pending_external_tools {
            projection
                .items
                .extend(self.pending_external_tool_items(submitted_run_id).await?);
        }
        Ok(OpenAiResponseProjection::new(openai_response_object(
            request.public_id.clone(),
            request.mapping.created_at,
            request.requested_model.clone(),
            OpenAiResponseStatus::Completed,
            projection.items,
            usage,
        )))
    }
}

#[async_trait]
impl OpenAiResponsesProjectionReader for OpenAiResponsesThreadProjectionReader {
    async fn wait_for_response_completion(
        &self,
        request: OpenAiResponseWaitRequest,
    ) -> Result<OpenAiResponseProjection, OpenAiCompatHttpError> {
        // The run id is read from the response's bound refs (the mapping is
        // bound before the wait). A create carries the accepted ack too, but an
        // external-tool resume reuses the parked run with no new ack.
        let submitted_run_id = turn_run_ref_from_binding(&request.mapping)?;
        let mut projection_after_cursor = request.projection_read.after_cursor.clone();
        let pending_external_tool_fallback_at =
            tokio::time::Instant::now() + PENDING_EXTERNAL_TOOL_FALLBACK_DELAY;
        loop {
            // Cheap completion gate first; only read the full transcript
            // projection (tool calls/outputs + assistant message) once the run
            // has produced its finalized reply.
            if self
                .run_completed(&request.projection_read, submitted_run_id.clone())
                .await?
            {
                return self
                    .completed_response(&request, &submitted_run_id, false)
                    .await;
            }
            let projected = self
                .read_projected_response_status(
                    &request.projection_read,
                    &request.actor_scope,
                    &submitted_run_id,
                    projection_after_cursor.clone(),
                )
                .await?;
            if let Some(next_cursor) = projected.next_cursor {
                projection_after_cursor = Some(next_cursor);
            }
            // A run parked on a client tool is "complete" from the API client's
            // view: surface the parked call(s) as `function_call` items (plus any
            // already-completed tool output for the run) and stop waiting. The
            // client resolves them with a `function_call_output` continuation.
            if projected.blocked_external_tool {
                return self
                    .completed_response(&request, &submitted_run_id, true)
                    .await;
            }
            if self
                .has_pending_external_tool_calls(&submitted_run_id)
                .await?
                && tokio::time::Instant::now() >= pending_external_tool_fallback_at
                && self
                    .can_surface_pending_external_tool_fallback(
                        &request.projection_read,
                        &request.actor_scope,
                        &submitted_run_id,
                    )
                    .await?
            {
                return self
                    .completed_response(&request, &submitted_run_id, true)
                    .await;
            }
            if let Some(status) = projected.status
                && matches!(
                    status,
                    OpenAiResponseStatus::Failed | OpenAiResponseStatus::Cancelled
                )
            {
                let usage = self
                    .read_run_usage(
                        &request.projection_read,
                        &request.actor_scope,
                        &submitted_run_id,
                        &request.requested_model,
                    )
                    .await;
                return Ok(OpenAiResponseProjection::new(openai_response_object(
                    request.public_id,
                    request.mapping.created_at,
                    request.requested_model,
                    status,
                    Vec::new(),
                    usage,
                )));
            }
            tokio::time::sleep(self.poll_interval).await;
        }
    }

    async fn read_response(
        &self,
        request: OpenAiResponseReadRequest,
    ) -> Result<OpenAiResponseObject, OpenAiCompatHttpError> {
        let submitted_run_id = turn_run_ref_from_binding(&request.mapping)?;
        let mut projection = self
            .read_run_output(
                &request.projection_read,
                submitted_run_id.clone(),
                &request.public_id,
            )
            .await?;
        let projected = if projection.assistant_finalized {
            None
        } else {
            Some(
                self.read_projected_response_status(
                    &request.projection_read,
                    &request.actor_scope,
                    &submitted_run_id,
                    request.projection_read.after_cursor.clone(),
                )
                .await?,
            )
        };
        let model = request
            .requested_model
            .clone()
            .unwrap_or_else(|| "reborn".to_string());
        // A retrieve on a run still parked on a client tool surfaces the pending
        // `function_call` item(s) with a completed status, mirroring the create
        // path so a client polling `GET /responses/{id}` sees the same shape.
        let status = if projected
            .as_ref()
            .is_some_and(|projected| projected.blocked_external_tool)
        {
            projection
                .items
                .extend(self.pending_external_tool_items(&submitted_run_id).await?);
            OpenAiResponseStatus::Completed
        } else {
            match (
                projection.assistant_finalized,
                projected.and_then(|p| p.status),
            ) {
                (true, _) => OpenAiResponseStatus::Completed,
                (
                    false,
                    Some(OpenAiResponseStatus::Completed | OpenAiResponseStatus::InProgress),
                ) => OpenAiResponseStatus::InProgress,
                (false, Some(status)) => status,
                (false, None) => OpenAiResponseStatus::InProgress,
            }
        };
        let usage = self
            .read_run_usage(
                &request.projection_read,
                &request.actor_scope,
                &submitted_run_id,
                &model,
            )
            .await;
        Ok(openai_response_object(
            request.public_id,
            request.mapping.created_at,
            model,
            status,
            projection.items,
            usage,
        ))
    }
}

struct ProjectedResponseStatusRead {
    status: Option<OpenAiResponseStatus>,
    /// Whether the run's latest projected status is `blocked_external_tool`.
    /// Surfaced separately because that wire status has no `OpenAiResponseStatus`
    /// — the Responses surface renders it as a completed turn with pending
    /// `function_call` items.
    blocked_external_tool: bool,
    next_cursor: Option<ProjectionCursor>,
}

/// Append a tool call and its raw output to `items`. When the provider-call side
/// channel is available, both a `function_call` (name/arguments) and the paired
/// `function_call_output` are emitted; otherwise only the output is emitted,
/// keyed by the opaque tool-result ref so the call id still correlates.
fn push_tool_output_items(
    items: &mut Vec<OpenAiResponseOutputItem>,
    message: &ThreadMessageRecord,
    provider_calls: &HashMap<ThreadMessageId, OpenAiCompatToolCall>,
) {
    let output = tool_result_output(message);
    match provider_calls.get(&message.message_id) {
        Some(provider_call) => {
            let call_id = provider_call.call_id.clone();
            let arguments = serde_json::to_string(&provider_call.arguments)
                .unwrap_or_else(|_| "{}".to_string());
            items.push(OpenAiResponseOutputItem::FunctionCall {
                id: format!("fc_{call_id}"),
                status: Some(OpenAiResponseOutputItemStatus::Completed),
                call_id: call_id.clone(),
                name: provider_call.name.clone(),
                arguments,
            });
            items.push(OpenAiResponseOutputItem::FunctionCallOutput {
                id: format!("fco_{call_id}"),
                status: Some(OpenAiResponseOutputItemStatus::Completed),
                call_id,
                output,
            });
        }
        None => {
            let call_id = message
                .tool_result_ref
                .clone()
                .unwrap_or_else(|| format!("call_{}", message.sequence));
            items.push(OpenAiResponseOutputItem::FunctionCallOutput {
                id: format!("fco_{call_id}"),
                status: Some(OpenAiResponseOutputItemStatus::Completed),
                call_id,
                output,
            });
        }
    }
}

/// The raw tool output for a tool-result message: the model-visible
/// `model_observation` JSON when present, falling back to the safe summary.
///
/// Parsing is best-effort: the envelope shape is deserialized directly without
/// the strict `from_json_str` validation, so a version mismatch or a legacy
/// `model_observation`/`result_ref` shape still yields the intended
/// `model_observation`/`safe_summary` rather than leaking the entire raw
/// envelope. Only content that does not deserialize as an envelope at all
/// (`safe_summary` itself is still validated on deserialize) falls back to the
/// raw string.
fn tool_result_output(message: &ThreadMessageRecord) -> serde_json::Value {
    let Some(content) = message.content.as_deref() else {
        return serde_json::Value::Null;
    };
    match serde_json::from_str::<ToolResultReferenceEnvelope>(content) {
        Ok(envelope) => envelope.model_observation.unwrap_or_else(|| {
            serde_json::Value::String(envelope.safe_summary.as_str().to_string())
        }),
        Err(_) => serde_json::Value::String(content.to_string()),
    }
}

fn map_thread_read_error(error: SessionThreadError) -> OpenAiCompatHttpError {
    match error {
        SessionThreadError::UnknownThread { .. }
        | SessionThreadError::ThreadScopeMismatch { .. } => {
            OpenAiCompatHttpError::not_found(Some("response_id".to_string()))
        }
        error => {
            tracing::warn!(
                target: "ironclaw::reborn::openai_compat",
                error = %error,
                "failed to read thread projection for OpenAI-compatible response"
            );
            OpenAiCompatHttpError::from_kind(
                503,
                true,
                OpenAiCompatErrorKind::ServiceUnavailable,
                None,
            )
        }
    }
}

fn turn_run_ref_from_binding(
    mapping: &OpenAiCompatResourceMapping,
) -> Result<String, OpenAiCompatHttpError> {
    let OpenAiCompatResourceBinding::Bound { internal_refs } = &mapping.binding else {
        return Err(OpenAiCompatHttpError::conflict(Some(
            "response_id".to_string(),
        )));
    };
    let Some(turn_run_ref) = internal_refs.turn_run_ref.as_ref() else {
        return Err(OpenAiCompatHttpError::not_found(Some(
            "response_id".to_string(),
        )));
    };
    Ok(turn_run_ref.as_str().to_string())
}

fn response_status_from_projection_events(
    events: &[ProductOutboundEnvelope],
    submitted_run_id: &str,
) -> Option<OpenAiResponseStatus> {
    events.iter().rev().find_map(|event| match event.payload() {
        ProductOutboundPayload::ProjectionSnapshot { state }
        | ProductOutboundPayload::ProjectionUpdate { state } => {
            response_status_from_projection_state(state, submitted_run_id)
        }
        ProductOutboundPayload::FinalReply(_)
        | ProductOutboundPayload::Progress(_)
        | ProductOutboundPayload::CapabilityActivity(_)
        | ProductOutboundPayload::CapabilityDisplayPreview(_)
        | ProductOutboundPayload::GatePrompt(_)
        | ProductOutboundPayload::AuthPrompt(_)
        | ProductOutboundPayload::KeepAlive => None,
    })
}

fn response_status_from_projection_state(
    state: &ProductProjectionState,
    submitted_run_id: &str,
) -> Option<OpenAiResponseStatus> {
    state.items.iter().rev().find_map(|item| match item {
        ProductProjectionItem::RunStatus { run_id, status, .. }
            if run_id.to_string() == submitted_run_id =>
        {
            response_status_from_projection_run_status(status)
        }
        ProductProjectionItem::Text { .. }
        | ProductProjectionItem::Thinking { .. }
        | ProductProjectionItem::CapabilityActivity(_)
        | ProductProjectionItem::WorkSummary { .. }
        | ProductProjectionItem::RunStatus { .. }
        | ProductProjectionItem::Gate { .. }
        | ProductProjectionItem::SkillActivation { .. }
        | ProductProjectionItem::CliDetail { .. }
        | ProductProjectionItem::Plan { .. }
        | ProductProjectionItem::Question { .. } => None,
    })
}

fn response_status_from_projection_run_status(status: &str) -> Option<OpenAiResponseStatus> {
    match status {
        "running" => Some(OpenAiResponseStatus::InProgress),
        "completed" => Some(OpenAiResponseStatus::Completed),
        "failed" | "killed" => Some(OpenAiResponseStatus::Failed),
        "cancelled" => Some(OpenAiResponseStatus::Cancelled),
        _ => None,
    }
}

/// Whether the run's most recent projected status is `blocked_external_tool` —
/// the wire status of a run parked on a client-supplied tool call. Has no
/// `OpenAiResponseStatus` mapping, so it is surfaced as a separate signal.
fn run_blocked_external_tool_from_projection_events(
    events: &[ProductOutboundEnvelope],
    submitted_run_id: &str,
) -> bool {
    events
        .iter()
        .rev()
        .find_map(|event| match event.payload() {
            ProductOutboundPayload::ProjectionSnapshot { state }
            | ProductOutboundPayload::ProjectionUpdate { state } => {
                run_status_wire_from_projection_state(state, submitted_run_id)
            }
            _ => None,
        })
        .is_some_and(|status| status == "blocked_external_tool")
}

/// The latest `RunStatus` wire status the state carries for the run.
pub(crate) fn run_status_wire_from_projection_state(
    state: &ProductProjectionState,
    submitted_run_id: &str,
) -> Option<String> {
    state.items.iter().rev().find_map(|item| match item {
        ProductProjectionItem::RunStatus { run_id, status, .. }
            if run_id.to_string() == submitted_run_id =>
        {
            Some(status.clone())
        }
        _ => None,
    })
}

fn openai_response_object(
    id: OpenAiResponseId,
    created_at: u64,
    model: String,
    status: OpenAiResponseStatus,
    output: Vec<OpenAiResponseOutputItem>,
    usage: Option<OpenAiResponseUsage>,
) -> OpenAiResponseObject {
    let error = if matches!(status, OpenAiResponseStatus::Failed) {
        Some(OpenAiResponseErrorObject::from_kind(
            OpenAiCompatErrorKind::Internal,
        ))
    } else {
        None
    };
    OpenAiResponseObject {
        id,
        object: "response".to_string(),
        created_at,
        status,
        model,
        output,
        error,
        incomplete_details: None,
        usage,
    }
}

fn thread_scope_from_projection_read(
    projection_read: &ProjectionReadRequest,
) -> Result<ThreadScope, OpenAiCompatHttpError> {
    let Some(agent_id) = projection_read.scope.agent_id.clone() else {
        return Err(OpenAiCompatHttpError::internal());
    };
    Ok(ThreadScope {
        tenant_id: projection_read.scope.tenant_id.clone(),
        agent_id,
        project_id: projection_read.scope.project_id.clone(),
        owner_user_id: projection_read
            .scope
            .explicit_owner_user_id()
            .cloned()
            .or_else(|| Some(projection_read.actor.user_id.clone())),
        mission_id: None,
    })
}

/// The turn scope a run submitted for `actor_scope` on `thread_id` lives
/// under. Mirrors the inbound submit's scope (owner = caller user) so the
/// coordinator's exact-scope run-state lookup resolves.
pub fn openai_compat_run_turn_scope(
    actor_scope: &OpenAiCompatActorScope,
    thread_id: ThreadId,
) -> TurnScope {
    TurnScope::new_with_owner(
        actor_scope.tenant_id().clone(),
        actor_scope.agent_id().cloned(),
        actor_scope.project_id().cloned(),
        thread_id,
        Some(actor_scope.user_id().clone()),
    )
}

/// The idempotency key of resuming the run parked on `gate_ref` with the
/// client's external-tool output: stable per gate, never the raw gate string.
pub fn openai_compat_external_tool_resume_idempotency_key(
    gate_ref: &TurnGateRef,
) -> Result<IdempotencyKey, OpenAiCompatHttpError> {
    const PREFIX: &str = "openai-compat-ext-resume-v1";

    // Key by structured, length-framed fields rather than raw concatenation so
    // later field additions cannot collide with an existing gate string.
    let digest = digest_idempotency_parts(&[
        b"openai-compat",
        b"external-tool-resume",
        b"v1",
        gate_ref.as_str().as_bytes(),
    ]);
    IdempotencyKey::new(format!("{PREFIX}-{digest}")).map_err(|error| {
        tracing::debug!(%error, "external-tool resume idempotency key rejected");
        OpenAiCompatHttpError::internal()
    })
}

fn digest_idempotency_parts(parts: &[&[u8]]) -> String {
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update((part.len() as u64).to_be_bytes());
        hasher.update(part);
    }
    URL_SAFE_NO_PAD.encode(hasher.finalize())
}

/// Total prompt/input tokens including cache-creation writes. `cache_read` is
/// already a subset of `LoopModelUsage::input_tokens` and must NOT be added
/// again; `cache_creation` is a separate write-side count that OpenAI folds
/// into the reported input/prompt total. Shared chokepoint for both
/// OpenAI-compatible usage shapes (Responses `input_tokens` and Chat
/// Completions `prompt_tokens`) so this accounting has exactly one
/// definition.
fn total_prompt_tokens_with_cache_creation(usage: &LoopModelUsage) -> u32 {
    usage
        .input_tokens
        .saturating_add(usage.cache_creation_input_tokens)
}

impl OpenAiUsage {
    /// The Chat Completions `usage` object from a run's cumulative token
    /// totals (unbound-turns prepared-chat lane, §4.3). Shares the
    /// cache-creation accounting with [`OpenAiResponseUsage::from_model_usage`]
    /// so the two OpenAI-compatible wire shapes never drift.
    pub fn from_model_usage(usage: &LoopModelUsage) -> Self {
        let prompt_tokens = total_prompt_tokens_with_cache_creation(usage);
        Self {
            prompt_tokens,
            completion_tokens: usage.output_tokens,
            total_tokens: prompt_tokens.saturating_add(usage.output_tokens),
            prompt_tokens_details: (usage.cache_read_input_tokens > 0).then_some(
                OpenAiPromptTokensDetails {
                    cached_tokens: usage.cache_read_input_tokens,
                },
            ),
            cost: None,
        }
    }
}

impl OpenAiResponseUsage {
    /// The Responses `usage` object from a run's cumulative token totals,
    /// priced for the given effective model.
    pub fn from_model_usage(usage: &LoopModelUsage, model: &str) -> Self {
        let total_input = total_prompt_tokens_with_cache_creation(usage);
        Self {
            input_tokens: total_input,
            output_tokens: usage.output_tokens,
            total_tokens: total_input.saturating_add(usage.output_tokens),
            input_tokens_details: (usage.cache_read_input_tokens > 0).then_some(
                OpenAiResponseInputTokensDetails {
                    cached_tokens: usage.cache_read_input_tokens,
                },
            ),
            cost: Some(response_cost_from_model_usage(usage, model)),
        }
    }
}

/// Price a run's token usage in USD for the given model. Fresh input and
/// cache-creation tokens bill at the input rate; cache-read tokens bill at the
/// provider's cache-read discount; output at the output rate. Unknown models
/// fall back to the cost table's default (≈GPT-4o), so a new paid model never
/// silently prices at zero.
fn response_cost_from_model_usage(usage: &LoopModelUsage, model: &str) -> OpenAiCompatCost {
    use ironclaw_common::llm_costs::{format_usd, price_usage};

    let cost = price_usage(
        model,
        usage.input_tokens,
        usage.output_tokens,
        usage.cache_read_input_tokens,
        usage.cache_creation_input_tokens,
    );
    OpenAiCompatCost {
        input_cost_usd: format_usd(cost.input_cost),
        cached_input_cost_usd: format_usd(cost.cached_input_cost),
        output_cost_usd: format_usd(cost.output_cost),
        total_cost_usd: format_usd(cost.total_cost),
        currency: OpenAiCompatCost::USD.to_string(),
    }
}

#[cfg(test)]
#[path = "run_projection_tests.rs"]
mod tests;
