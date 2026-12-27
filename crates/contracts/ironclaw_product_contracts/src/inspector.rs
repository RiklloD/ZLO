//! Operator-only diagnostic vocabulary for the Web Debug Inspector.
//!
//! These DTOs cross the product boundary through the dedicated inspection
//! surface; snapshots and updates flow out, while cursors round-trip to resume
//! reads. They are deliberately separate from product projection events: raw
//! prompt components and tool details must never enter the normal product
//! stream.

use chrono::{DateTime, Utc};
use ironclaw_host_api::{
    ids::{TenantId, ThreadId, UserId},
    turn::{CapabilityActivityId, TurnRunId},
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::descriptors::ProductView;

pub const INSPECTOR_SNAPSHOT_VIEW: ProductView<DiagnosticRunRequest, serde_json::Value> =
    ProductView::unpaginated("inspector.snapshot");
pub const INSPECTOR_PROMPT_VIEW: ProductView<DiagnosticRunRequest, serde_json::Value> =
    ProductView::unpaginated("inspector.prompt");
pub const INSPECTOR_TOOL_VIEW: ProductView<DiagnosticToolRequest, serde_json::Value> =
    ProductView::unpaginated("inspector.tool");
pub const INSPECTOR_UPDATES_VIEW: ProductView<DiagnosticRunRequest, serde_json::Value> =
    ProductView::unpaginated("inspector.updates");

pub const PROMPT_COMPONENT_CONTENT_MAX_BYTES: usize = 64 * 1024;
pub const PROMPT_COMPONENT_TOTAL_MAX_BYTES: usize = 256 * 1024;
pub const RECONSTRUCTED_PROMPT_MAX_BYTES: usize = 256 * 1024;
pub const TOOL_ARGUMENTS_MAX_BYTES: usize = 64 * 1024;
pub const TOOL_RESULT_MAX_BYTES: usize = 50 * 1024;
/// Bounded lookahead retained while scanning a tool-result prefix for secrets.
/// This covers the leak detector's largest structurally validated candidate so
/// a value crossing the visible retention boundary remains detectable.
pub const TOOL_RESULT_REDACTION_CONTEXT_BYTES: usize = 64 * 1024;
pub const TOOL_RESULT_DIAGNOSTIC_CAPTURE_MAX_BYTES: usize =
    TOOL_RESULT_MAX_BYTES + TOOL_RESULT_REDACTION_CONTEXT_BYTES;
pub const DIAGNOSTIC_LABEL_MAX_BYTES: usize = 256;
pub const DIAGNOSTIC_SUMMARY_MAX_BYTES: usize = 2 * 1024;
pub const MAX_PROMPT_COMPONENTS: usize = 128;
pub const MAX_ACTIVE_SKILLS: usize = 64;
pub const MAX_MODELS_IN_STATS: usize = 64;
// Keep the process-wide defaults conservative because retained tool payloads
// may each contain both bounded arguments and a bounded result.
pub const DEFAULT_MAX_ACTIVITY_ENTRIES: usize = 1_000;
pub const DEFAULT_MAX_TRACKED_SESSIONS: usize = 8;
/// Retained runs per `(tenant, user, thread)`, and therefore how many turns
/// back the inspector can actually answer for.
///
/// This is a hard ceiling as well as a default: `DiagnosticStoreLimits` may
/// only shrink a limit, never raise it, so capture can never be inflated at
/// runtime. Capture is unconditional — it runs whether or not an operator
/// opened the inspector — so each increment is resident process memory, up to
/// roughly 2.5 MiB per run once bounded prompt and tool payloads are counted.
///
/// The browser's turn-navigation window must not exceed this, or navigation
/// offers turns the host cannot serve. `MAX_INSPECTOR_RUNS_PER_THREAD` in
/// `crates/product/ironclaw_webui/frontend/src/pages/chat/inspector/inspector-activity.ts`
/// mirrors it, pinned by `reborn_inspector_retention_alignment`.
pub const DEFAULT_MAX_RETAINED_RUNS_PER_SESSION: usize = 4;
pub const DEFAULT_MAX_MODEL_CALLS_PER_RUN: usize = 128;
pub const DEFAULT_MAX_TOOL_EXECUTIONS_PER_RUN: usize = 16;
pub const DEFAULT_MAX_RETAINED_UPDATES_PER_RUN: usize = 1_024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct DiagnosticModelCallId(Uuid);

impl DiagnosticModelCallId {
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }

    pub fn from_uuid(value: Uuid) -> Self {
        Self(value)
    }

    pub fn as_uuid(self) -> Uuid {
        self.0
    }
}

impl Default for DiagnosticModelCallId {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Display for DiagnosticModelCallId {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}", self.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct DiagnosticStreamId(Uuid);

impl DiagnosticStreamId {
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }

    pub fn as_uuid(self) -> Uuid {
        self.0
    }

    pub fn from_uuid(value: Uuid) -> Self {
        Self(value)
    }
}

impl Default for DiagnosticStreamId {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Display for DiagnosticStreamId {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}", self.0)
    }
}

#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(transparent)]
pub struct DiagnosticSequence(u64);

impl DiagnosticSequence {
    pub const ZERO: Self = Self(0);

    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    pub const fn as_u64(self) -> u64 {
        self.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DiagnosticCursor {
    pub stream_id: DiagnosticStreamId,
    pub sequence: DiagnosticSequence,
}

impl DiagnosticCursor {
    pub const fn new(stream_id: DiagnosticStreamId, sequence: DiagnosticSequence) -> Self {
        Self {
            stream_id,
            sequence,
        }
    }

    pub fn parse(value: &str) -> Result<Self, &'static str> {
        let (stream_id, sequence) = value
            .split_once(':')
            .ok_or("diagnostic cursor has an invalid shape")?;
        let stream_id = Uuid::parse_str(stream_id)
            .map(DiagnosticStreamId::from_uuid)
            .map_err(|_| "diagnostic cursor has an invalid stream id")?;
        let sequence = sequence
            .parse::<u64>()
            .map(DiagnosticSequence::new)
            .map_err(|_| "diagnostic cursor has an invalid sequence")?;
        Ok(Self::new(stream_id, sequence))
    }
}

impl std::fmt::Display for DiagnosticCursor {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}:{}", self.stream_id, self.sequence.as_u64())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiagnosticRunRequest {
    pub thread_id: String,
    pub run_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiagnosticToolRequest {
    pub thread_id: String,
    pub run_id: String,
    pub activity_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DiagnosticScope {
    pub tenant_id: TenantId,
    pub user_id: UserId,
    pub thread_id: ThreadId,
    pub run_id: TurnRunId,
}

impl DiagnosticScope {
    pub fn new(
        tenant_id: TenantId,
        user_id: UserId,
        thread_id: ThreadId,
        run_id: TurnRunId,
    ) -> Self {
        Self {
            tenant_id,
            user_id,
            thread_id,
            run_id,
        }
    }
}

/// UTF-8 text with explicit original-size and truncation metadata.
///
/// Construction is limited to the purpose-specific constructors so callers
/// cannot silently select an unbounded maximum.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct BoundedDiagnosticText {
    content: String,
    original_bytes: u64,
    truncated: bool,
}

impl std::fmt::Debug for BoundedDiagnosticText {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("BoundedDiagnosticText")
            .field("content", &"[diagnostic content redacted]")
            .field("retained_bytes", &self.content.len())
            .field("original_bytes", &self.original_bytes)
            .field("truncated", &self.truncated)
            .finish()
    }
}

impl BoundedDiagnosticText {
    pub fn label(value: impl Into<String>) -> Self {
        Self::bounded(value.into(), DIAGNOSTIC_LABEL_MAX_BYTES)
    }

    pub fn summary(value: impl Into<String>) -> Self {
        Self::bounded(value.into(), DIAGNOSTIC_SUMMARY_MAX_BYTES)
    }

    pub fn prompt_component(value: impl Into<String>) -> Self {
        Self::bounded(value.into(), PROMPT_COMPONENT_CONTENT_MAX_BYTES)
    }

    pub fn reconstructed_prompt(value: impl Into<String>) -> Self {
        Self::bounded(value.into(), RECONSTRUCTED_PROMPT_MAX_BYTES)
    }

    pub fn tool_arguments(value: impl Into<String>) -> Self {
        Self::bounded(value.into(), TOOL_ARGUMENTS_MAX_BYTES)
    }

    pub fn tool_result(value: impl Into<String>) -> Self {
        Self::bounded(value.into(), TOOL_RESULT_MAX_BYTES)
    }

    pub fn retained_tool_result(
        value: impl Into<String>,
        original_bytes: u64,
    ) -> Result<Self, &'static str> {
        let value = value.into();
        let source_bytes = u64::try_from(value.len())
            .map_err(|_| "diagnostic text source byte length is not representable")?;
        if original_bytes < source_bytes {
            return Err("diagnostic text original byte length is smaller than source text");
        }
        let mut bounded = Self::bounded(value, TOOL_RESULT_MAX_BYTES);
        let retained_bytes = u64::try_from(bounded.content.len())
            .map_err(|_| "diagnostic text retained byte length is not representable")?;
        bounded.original_bytes = original_bytes;
        bounded.truncated = original_bytes > retained_bytes;
        Ok(bounded)
    }

    pub fn content(&self) -> &str {
        &self.content
    }

    pub const fn original_bytes(&self) -> u64 {
        self.original_bytes
    }

    pub const fn truncated(&self) -> bool {
        self.truncated
    }

    fn rebound(self, max_bytes: usize) -> Self {
        if self.content.len() <= max_bytes {
            return self;
        }
        let original_bytes = self.original_bytes;
        let mut bounded = Self::bounded(self.content, max_bytes);
        bounded.original_bytes = original_bytes;
        bounded.truncated = true;
        bounded
    }

    fn bounded(value: String, max_bytes: usize) -> Self {
        let original_bytes = u64::try_from(value.len()).unwrap_or(u64::MAX);
        if value.len() <= max_bytes {
            return Self {
                content: value,
                original_bytes,
                truncated: false,
            };
        }
        let mut end = max_bytes.min(value.len());
        while end > 0 && !value.is_char_boundary(end) {
            end -= 1;
        }
        Self {
            content: value[..end].to_string(), // safety: `end` is a verified UTF-8 boundary.
            original_bytes,
            truncated: true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PromptComponentKind {
    System,
    Identity,
    Instruction,
    Skill,
    Capability,
    Conversation,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PromptComponentDiagnostic {
    pub kind: PromptComponentKind,
    pub label: BoundedDiagnosticText,
    pub content: BoundedDiagnosticText,
    pub estimated_tokens: Option<u64>,
}

impl PromptComponentDiagnostic {
    pub fn new(
        kind: PromptComponentKind,
        label: impl Into<String>,
        content: impl Into<String>,
        estimated_tokens: Option<u64>,
    ) -> Self {
        Self {
            kind,
            label: BoundedDiagnosticText::label(label),
            content: BoundedDiagnosticText::prompt_component(content),
            estimated_tokens,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PromptDiagnostic {
    pub captured_at: DateTime<Utc>,
    pub components: Vec<PromptComponentDiagnostic>,
    pub components_truncated: bool,
    pub reconstructed_prompt: BoundedDiagnosticText,
    pub total_estimated_tokens: Option<u64>,
    pub message_count: u32,
    pub identity_message_count: u32,
    pub instruction_snippet_count: u32,
    pub active_skills: Vec<BoundedDiagnosticText>,
    pub active_skills_truncated: bool,
    pub capability_count: u32,
    pub requested_model: Option<BoundedDiagnosticText>,
    pub effective_model: Option<BoundedDiagnosticText>,
    pub context_limit: Option<u64>,
}

impl PromptDiagnostic {
    // arch-exempt: too_many_args, one validated path bounds the prompt DTO, plan #7219
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        captured_at: DateTime<Utc>,
        components: Vec<PromptComponentDiagnostic>,
        reconstructed_prompt: impl Into<String>,
        total_estimated_tokens: Option<u64>,
        message_count: u32,
        identity_message_count: u32,
        instruction_snippet_count: u32,
        active_skills: Vec<String>,
        capability_count: u32,
        requested_model: Option<String>,
        effective_model: Option<String>,
        context_limit: Option<u64>,
    ) -> Self {
        let active_skills_truncated = active_skills.len() > MAX_ACTIVE_SKILLS;
        let active_skills = active_skills
            .into_iter()
            .take(MAX_ACTIVE_SKILLS)
            .map(BoundedDiagnosticText::label)
            .collect();

        Self {
            captured_at,
            components,
            components_truncated: false,
            reconstructed_prompt: BoundedDiagnosticText::reconstructed_prompt(reconstructed_prompt),
            total_estimated_tokens,
            message_count,
            identity_message_count,
            instruction_snippet_count,
            active_skills,
            active_skills_truncated,
            capability_count,
            requested_model: requested_model.map(BoundedDiagnosticText::label),
            effective_model: effective_model.map(BoundedDiagnosticText::label),
            context_limit,
        }
        .into_bounded()
    }

    /// Reapplies every owning prompt limit at a trust boundary.
    ///
    /// The fields remain public wire DTO fields, so callers may construct this
    /// type without using [`Self::new`]. Store and transport boundaries should
    /// call this method before retaining an externally constructed value.
    pub fn into_bounded(mut self) -> Self {
        let original_component_count = self.components.len();
        let mut remaining = PROMPT_COMPONENT_TOTAL_MAX_BYTES;
        let mut bounded_components =
            Vec::with_capacity(original_component_count.min(MAX_PROMPT_COMPONENTS));
        for mut component in self.components.into_iter().take(MAX_PROMPT_COMPONENTS) {
            if remaining == 0 {
                break;
            }
            component.label = component.label.rebound(DIAGNOSTIC_LABEL_MAX_BYTES);
            component.content = component
                .content
                .rebound(PROMPT_COMPONENT_CONTENT_MAX_BYTES);
            let retained = component.content.content().len().min(remaining);
            component.content = component.content.rebound(retained);
            remaining = remaining.saturating_sub(component.content.content().len());
            bounded_components.push(component);
        }
        self.components_truncated |= bounded_components.len() < original_component_count;
        self.components = bounded_components;

        let original_skill_count = self.active_skills.len();
        self.active_skills = self
            .active_skills
            .into_iter()
            .take(MAX_ACTIVE_SKILLS)
            .map(|skill| skill.rebound(DIAGNOSTIC_LABEL_MAX_BYTES))
            .collect();
        self.active_skills_truncated |= self.active_skills.len() < original_skill_count;
        self.reconstructed_prompt = self
            .reconstructed_prompt
            .rebound(RECONSTRUCTED_PROMPT_MAX_BYTES);
        self.requested_model = self
            .requested_model
            .map(|model| model.rebound(DIAGNOSTIC_LABEL_MAX_BYTES));
        self.effective_model = self
            .effective_model
            .map(|model| model.rebound(DIAGNOSTIC_LABEL_MAX_BYTES));
        self
    }

    pub fn any_content_truncated(&self) -> bool {
        self.components_truncated
            || self.reconstructed_prompt.truncated()
            || self.active_skills_truncated
            || self
                .components
                .iter()
                .any(|component| component.label.truncated() || component.content.truncated())
            || self
                .active_skills
                .iter()
                .any(BoundedDiagnosticText::truncated)
            || self
                .requested_model
                .as_ref()
                .is_some_and(BoundedDiagnosticText::truncated)
            || self
                .effective_model
                .as_ref()
                .is_some_and(BoundedDiagnosticText::truncated)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ModelTokenUsage {
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub cache_read_input_tokens: Option<u64>,
    pub cache_creation_input_tokens: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InspectorModelCallStatus {
    Started,
    Succeeded,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ModelCallDiagnostic {
    pub call_id: DiagnosticModelCallId,
    pub iteration: u32,
    pub requested_model: BoundedDiagnosticText,
    pub effective_model: Option<BoundedDiagnosticText>,
    pub started_at: DateTime<Utc>,
    pub completed_at: Option<DateTime<Utc>>,
    pub duration_ms: Option<u64>,
    pub status: InspectorModelCallStatus,
    pub usage: Option<ModelTokenUsage>,
    pub failure_summary: Option<BoundedDiagnosticText>,
}

impl ModelCallDiagnostic {
    // arch-exempt: too_many_args, atomically construct one bounded model call, plan #7219
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        call_id: DiagnosticModelCallId,
        iteration: u32,
        requested_model: impl Into<String>,
        effective_model: Option<String>,
        started_at: DateTime<Utc>,
        completed_at: Option<DateTime<Utc>>,
        duration_ms: Option<u64>,
        status: InspectorModelCallStatus,
        usage: Option<ModelTokenUsage>,
        failure_summary: Option<String>,
    ) -> Self {
        Self {
            call_id,
            iteration,
            requested_model: BoundedDiagnosticText::label(requested_model),
            effective_model: effective_model.map(BoundedDiagnosticText::label),
            started_at,
            completed_at,
            duration_ms,
            status,
            usage,
            failure_summary: failure_summary.map(BoundedDiagnosticText::summary),
        }
    }

    pub fn into_bounded(mut self) -> Self {
        self.requested_model = self.requested_model.rebound(DIAGNOSTIC_LABEL_MAX_BYTES);
        self.effective_model = self
            .effective_model
            .map(|model| model.rebound(DIAGNOSTIC_LABEL_MAX_BYTES));
        self.failure_summary = self
            .failure_summary
            .map(|summary| summary.rebound(DIAGNOSTIC_SUMMARY_MAX_BYTES));
        self
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolExecutionStatus {
    Started,
    Succeeded,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ToolExecutionDiagnostic {
    pub activity_id: CapabilityActivityId,
    pub model_call_id: Option<DiagnosticModelCallId>,
    pub capability_name: BoundedDiagnosticText,
    pub arguments: Option<BoundedDiagnosticText>,
    pub result: Option<BoundedDiagnosticText>,
    pub status: ToolExecutionStatus,
    pub duration_ms: Option<u64>,
    pub output_bytes: Option<u64>,
    pub failure_category: Option<BoundedDiagnosticText>,
    pub failure_summary: Option<BoundedDiagnosticText>,
}

impl ToolExecutionDiagnostic {
    // arch-exempt: too_many_args, atomically construct one bounded tool record, plan #7219
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        activity_id: CapabilityActivityId,
        model_call_id: Option<DiagnosticModelCallId>,
        capability_name: impl Into<String>,
        arguments: Option<String>,
        result: Option<String>,
        status: ToolExecutionStatus,
        duration_ms: Option<u64>,
        output_bytes: Option<u64>,
        failure_category: Option<String>,
        failure_summary: Option<String>,
    ) -> Self {
        let result = result.map(BoundedDiagnosticText::tool_result);
        let output_bytes = result
            .as_ref()
            .map(BoundedDiagnosticText::original_bytes)
            .or(output_bytes);
        Self {
            activity_id,
            model_call_id,
            capability_name: BoundedDiagnosticText::label(capability_name),
            arguments: arguments.map(BoundedDiagnosticText::tool_arguments),
            result,
            status,
            duration_ms,
            output_bytes,
            failure_category: failure_category.map(BoundedDiagnosticText::label),
            failure_summary: failure_summary.map(BoundedDiagnosticText::summary),
        }
    }

    pub fn into_bounded(mut self) -> Self {
        self.capability_name = self.capability_name.rebound(DIAGNOSTIC_LABEL_MAX_BYTES);
        self.arguments = self
            .arguments
            .map(|arguments| arguments.rebound(TOOL_ARGUMENTS_MAX_BYTES));
        self.result = self
            .result
            .map(|result| result.rebound(TOOL_RESULT_MAX_BYTES));
        if let Some(result) = self.result.as_ref() {
            self.output_bytes = Some(result.original_bytes());
        }
        self.failure_category = self
            .failure_category
            .map(|category| category.rebound(DIAGNOSTIC_LABEL_MAX_BYTES));
        self.failure_summary = self
            .failure_summary
            .map(|summary| summary.rebound(DIAGNOSTIC_SUMMARY_MAX_BYTES));
        self
    }

    pub fn result_truncated(&self) -> bool {
        self.result
            .as_ref()
            .is_some_and(BoundedDiagnosticText::truncated)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagnosticActivityKind {
    TurnStarted,
    PromptPrepared,
    ModelCallStarted,
    ModelCallCompleted,
    ModelCallFailed,
    Progress,
    ToolStarted,
    ToolCompleted,
    ToolFailed,
    GateBlocked,
    FinalResponseCompleted,
    StreamDisconnected,
    StreamResumed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DiagnosticActivityEvent {
    pub occurred_at: DateTime<Utc>,
    pub kind: DiagnosticActivityKind,
    pub iteration: Option<u32>,
    pub activity_id: Option<CapabilityActivityId>,
    pub model_call_id: Option<DiagnosticModelCallId>,
    pub summary: Option<BoundedDiagnosticText>,
}

impl DiagnosticActivityEvent {
    pub fn new(
        occurred_at: DateTime<Utc>,
        kind: DiagnosticActivityKind,
        iteration: Option<u32>,
        activity_id: Option<CapabilityActivityId>,
        model_call_id: Option<DiagnosticModelCallId>,
        summary: Option<String>,
    ) -> Self {
        Self {
            occurred_at,
            kind,
            iteration,
            activity_id,
            model_call_id,
            summary: summary.map(BoundedDiagnosticText::summary),
        }
    }

    pub fn into_bounded(mut self) -> Self {
        self.summary = self
            .summary
            .map(|summary| summary.rebound(DIAGNOSTIC_SUMMARY_MAX_BYTES));
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DiagnosticActivityEntry {
    pub sequence: DiagnosticSequence,
    pub event: DiagnosticActivityEvent,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiagnosticMetricTotal {
    pub known_total: u64,
    pub unavailable_samples: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DiagnosticModelCount {
    pub model: BoundedDiagnosticText,
    pub calls: u64,
}

impl DiagnosticModelCount {
    pub fn new(model: impl Into<String>, calls: u64) -> Self {
        Self {
            model: BoundedDiagnosticText::label(model),
            calls,
        }
    }

    pub fn into_bounded(mut self) -> Self {
        self.model = self.model.rebound(DIAGNOSTIC_LABEL_MAX_BYTES);
        self
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct SessionDiagnosticStats {
    pub total_model_calls: u64,
    pub calls_per_model: Vec<DiagnosticModelCount>,
    pub calls_per_model_truncated: bool,
    pub input_tokens: DiagnosticMetricTotal,
    pub output_tokens: DiagnosticMetricTotal,
    pub cache_read_input_tokens: DiagnosticMetricTotal,
    pub cache_creation_input_tokens: DiagnosticMetricTotal,
    pub total_latency_ms: DiagnosticMetricTotal,
    pub total_tool_calls: u64,
    pub successful_tool_calls: u64,
    pub failed_tool_calls: u64,
}

impl SessionDiagnosticStats {
    pub fn into_bounded(mut self) -> Self {
        if self.calls_per_model.len() > MAX_MODELS_IN_STATS {
            self.calls_per_model.truncate(MAX_MODELS_IN_STATS);
            self.calls_per_model_truncated = true;
        }
        self.calls_per_model = self
            .calls_per_model
            .into_iter()
            .map(DiagnosticModelCount::into_bounded)
            .collect();
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum DiagnosticUpdateKind {
    PromptUpdated {
        component_count: u32,
        total_estimated_tokens: Option<u64>,
        truncated: bool,
    },
    ModelCall(ModelCallDiagnostic),
    ToolExecutionUpdated {
        activity_id: CapabilityActivityId,
        model_call_id: Option<DiagnosticModelCallId>,
        capability_name: BoundedDiagnosticText,
        status: ToolExecutionStatus,
        duration_ms: Option<u64>,
        output_bytes: Option<u64>,
        result_truncated: bool,
    },
    Activity(DiagnosticActivityEvent),
    Stats(SessionDiagnosticStats),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DiagnosticUpdateEnvelope {
    pub scope: DiagnosticScope,
    pub stream_id: DiagnosticStreamId,
    pub sequence: DiagnosticSequence,
    pub emitted_at: DateTime<Utc>,
    pub update: DiagnosticUpdateKind,
}

impl DiagnosticUpdateEnvelope {
    pub const fn cursor(&self) -> DiagnosticCursor {
        DiagnosticCursor::new(self.stream_id, self.sequence)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DiagnosticUpdateBatch {
    pub updates: Vec<DiagnosticUpdateEnvelope>,
    pub retention_floor: Option<DiagnosticCursor>,
    pub latest_cursor: Option<DiagnosticCursor>,
    pub rebase_required: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DiagnosticSnapshot {
    pub scope: DiagnosticScope,
    pub stream_id: DiagnosticStreamId,
    pub prompt: Option<PromptDiagnostic>,
    pub model_calls: Vec<ModelCallDiagnostic>,
    pub tool_executions: Vec<ToolExecutionDiagnostic>,
    pub activity: Vec<DiagnosticActivityEntry>,
    pub stats: SessionDiagnosticStats,
    pub latest_sequence: DiagnosticSequence,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DiagnosticSnapshotResponse {
    pub snapshot: Option<DiagnosticSnapshot>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DiagnosticPromptResponse {
    pub prompt: Option<PromptDiagnostic>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DiagnosticToolResponse {
    pub tool: Option<ToolExecutionDiagnostic>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_unit_enum_wire<T>(cases: &[(T, &str)])
    where
        T: Serialize,
    {
        for (value, wire_name) in cases {
            let encoded = serde_json::to_value(value).expect("serialize wire enum");
            assert_eq!(encoded, serde_json::Value::String((*wire_name).to_string()));
        }
    }

    #[test]
    fn bounded_text_preserves_utf8_and_reports_original_size() {
        let value = "€".repeat(TOOL_RESULT_MAX_BYTES);
        let bounded = BoundedDiagnosticText::tool_result(value.clone());
        assert!(bounded.truncated());
        assert!(bounded.content().len() <= TOOL_RESULT_MAX_BYTES);
        assert_eq!(
            bounded.content().chars().count(),
            TOOL_RESULT_MAX_BYTES / '€'.len_utf8()
        );
        assert_eq!(bounded.original_bytes(), value.len() as u64);
    }

    #[test]
    fn cursor_round_trips_through_the_opaque_wire_token() {
        let cursor = DiagnosticCursor::new(
            DiagnosticStreamId::from_uuid(Uuid::nil()),
            DiagnosticSequence::new(42),
        );
        assert_eq!(DiagnosticCursor::parse(&cursor.to_string()), Ok(cursor));
        assert!(DiagnosticCursor::parse("not-a-cursor").is_err());
    }

    #[test]
    fn diagnostic_cursor_round_trips_through_json() {
        let cursor = DiagnosticCursor::new(DiagnosticStreamId::new(), DiagnosticSequence::new(42));

        let encoded = serde_json::to_value(cursor).expect("serialize cursor");
        let decoded: DiagnosticCursor =
            serde_json::from_value(encoded).expect("deserialize cursor");

        assert_eq!(decoded, cursor);
    }

    #[test]
    fn unit_wire_enums_serialize_as_their_snake_case_names() {
        assert_unit_enum_wire(&[
            (PromptComponentKind::System, "system"),
            (PromptComponentKind::Identity, "identity"),
            (PromptComponentKind::Instruction, "instruction"),
            (PromptComponentKind::Skill, "skill"),
            (PromptComponentKind::Capability, "capability"),
            (PromptComponentKind::Conversation, "conversation"),
            (PromptComponentKind::Other, "other"),
        ]);
        assert_unit_enum_wire(&[
            (InspectorModelCallStatus::Started, "started"),
            (InspectorModelCallStatus::Succeeded, "succeeded"),
            (InspectorModelCallStatus::Failed, "failed"),
        ]);
        assert_unit_enum_wire(&[
            (ToolExecutionStatus::Started, "started"),
            (ToolExecutionStatus::Succeeded, "succeeded"),
            (ToolExecutionStatus::Failed, "failed"),
        ]);
        assert_unit_enum_wire(&[
            (DiagnosticActivityKind::TurnStarted, "turn_started"),
            (DiagnosticActivityKind::PromptPrepared, "prompt_prepared"),
            (
                DiagnosticActivityKind::ModelCallStarted,
                "model_call_started",
            ),
            (
                DiagnosticActivityKind::ModelCallCompleted,
                "model_call_completed",
            ),
            (DiagnosticActivityKind::ModelCallFailed, "model_call_failed"),
            (DiagnosticActivityKind::Progress, "progress"),
            (DiagnosticActivityKind::ToolStarted, "tool_started"),
            (DiagnosticActivityKind::ToolCompleted, "tool_completed"),
            (DiagnosticActivityKind::ToolFailed, "tool_failed"),
            (DiagnosticActivityKind::GateBlocked, "gate_blocked"),
            (
                DiagnosticActivityKind::FinalResponseCompleted,
                "final_response_completed",
            ),
            (
                DiagnosticActivityKind::StreamDisconnected,
                "stream_disconnected",
            ),
            (DiagnosticActivityKind::StreamResumed, "stream_resumed"),
        ]);
    }

    #[test]
    fn diagnostic_update_variants_serialize_with_their_tagged_wire_names() {
        let model_call_id = DiagnosticModelCallId::new();
        let updates = [
            (
                DiagnosticUpdateKind::PromptUpdated {
                    component_count: 2,
                    total_estimated_tokens: Some(3),
                    truncated: false,
                },
                "prompt_updated",
            ),
            (
                DiagnosticUpdateKind::ModelCall(ModelCallDiagnostic::new(
                    model_call_id,
                    1,
                    "requested-model",
                    Some("effective-model".to_string()),
                    Utc::now(),
                    Some(Utc::now()),
                    Some(4),
                    InspectorModelCallStatus::Succeeded,
                    Some(ModelTokenUsage {
                        input_tokens: Some(5),
                        output_tokens: Some(6),
                        ..ModelTokenUsage::default()
                    }),
                    None,
                )),
                "model_call",
            ),
            (
                DiagnosticUpdateKind::ToolExecutionUpdated {
                    activity_id: CapabilityActivityId::new(),
                    model_call_id: Some(model_call_id),
                    capability_name: BoundedDiagnosticText::label("filesystem.read"),
                    status: ToolExecutionStatus::Succeeded,
                    duration_ms: Some(7),
                    output_bytes: Some(8),
                    result_truncated: false,
                },
                "tool_execution_updated",
            ),
            (
                DiagnosticUpdateKind::Activity(DiagnosticActivityEvent::new(
                    Utc::now(),
                    DiagnosticActivityKind::Progress,
                    Some(1),
                    None,
                    Some(model_call_id),
                    Some("working".to_string()),
                )),
                "activity",
            ),
            (
                DiagnosticUpdateKind::Stats(SessionDiagnosticStats {
                    total_model_calls: 1,
                    calls_per_model: vec![DiagnosticModelCount::new("model", 1)],
                    ..SessionDiagnosticStats::default()
                }),
                "stats",
            ),
        ];

        for (update, wire_name) in updates {
            let encoded = serde_json::to_value(&update).expect("serialize diagnostic update");
            assert_eq!(encoded["type"], wire_name);
        }
    }

    #[test]
    fn bounded_text_debug_never_exposes_content() {
        let bounded = BoundedDiagnosticText::tool_result("super-secret-value");
        let debug = format!("{bounded:?}");
        assert!(!debug.contains("super-secret-value"));
        assert!(debug.contains("diagnostic content redacted"));
    }

    #[test]
    fn prompt_constructor_applies_component_and_skill_caps() {
        let components = (0..=MAX_PROMPT_COMPONENTS)
            .map(|index| {
                PromptComponentDiagnostic::new(
                    PromptComponentKind::Instruction,
                    format!("component-{index}"),
                    "x",
                    Some(1),
                )
            })
            .collect();
        let skills = (0..=MAX_ACTIVE_SKILLS)
            .map(|index| format!("skill-{index}"))
            .collect();
        let prompt = PromptDiagnostic::new(
            Utc::now(),
            components,
            "prompt",
            Some(1),
            1,
            0,
            1,
            skills,
            0,
            None,
            None,
            None,
        );
        assert_eq!(prompt.components.len(), MAX_PROMPT_COMPONENTS);
        assert!(prompt.components_truncated);
        assert_eq!(prompt.active_skills.len(), MAX_ACTIVE_SKILLS);
        assert!(prompt.active_skills_truncated);
    }

    #[test]
    fn prompt_component_content_truncation_does_not_claim_the_list_was_shortened() {
        let prompt = PromptDiagnostic::new(
            Utc::now(),
            vec![PromptComponentDiagnostic::new(
                PromptComponentKind::Instruction,
                "large-component",
                "x".repeat(PROMPT_COMPONENT_CONTENT_MAX_BYTES + 1),
                None,
            )],
            "prompt",
            None,
            1,
            0,
            1,
            Vec::new(),
            0,
            None,
            None,
            None,
        );

        assert_eq!(prompt.components.len(), 1);
        assert!(!prompt.components_truncated);
        assert!(prompt.components[0].content.truncated());
        assert!(prompt.any_content_truncated());
    }

    #[test]
    fn prompt_constructor_enforces_the_total_component_byte_budget() {
        let mut components = (0..3)
            .map(|index| {
                PromptComponentDiagnostic::new(
                    PromptComponentKind::Instruction,
                    format!("full-{index}"),
                    "x".repeat(PROMPT_COMPONENT_CONTENT_MAX_BYTES),
                    None,
                )
            })
            .collect::<Vec<_>>();
        components.push(PromptComponentDiagnostic::new(
            PromptComponentKind::Instruction,
            "partial-prefix",
            "x".repeat(40_000),
            None,
        ));
        components.push(PromptComponentDiagnostic::new(
            PromptComponentKind::Instruction,
            "partially-retained",
            "x".repeat(PROMPT_COMPONENT_CONTENT_MAX_BYTES),
            None,
        ));
        components.push(PromptComponentDiagnostic::new(
            PromptComponentKind::Instruction,
            "dropped",
            "x",
            None,
        ));

        let prompt = PromptDiagnostic::new(
            Utc::now(),
            components,
            "prompt",
            None,
            1,
            0,
            1,
            Vec::new(),
            0,
            None,
            None,
            None,
        );

        assert_eq!(prompt.components.len(), 5);
        assert_eq!(
            prompt
                .components
                .iter()
                .map(|component| component.content.content().len())
                .sum::<usize>(),
            PROMPT_COMPONENT_TOTAL_MAX_BYTES
        );
        assert_eq!(prompt.components[4].content.content().len(), 25_536);
        assert!(prompt.components[4].content.truncated());
        assert!(prompt.components_truncated);
    }

    #[test]
    fn tool_result_uses_its_original_length_over_caller_supplied_output_bytes() {
        assert_eq!(TOOL_RESULT_MAX_BYTES, 50 * 1024);
        assert_eq!(
            TOOL_RESULT_DIAGNOSTIC_CAPTURE_MAX_BYTES,
            TOOL_RESULT_MAX_BYTES + TOOL_RESULT_REDACTION_CONTEXT_BYTES
        );
        let tool = ToolExecutionDiagnostic::new(
            CapabilityActivityId::new(),
            None,
            "filesystem.read",
            None,
            Some("x".repeat(TOOL_RESULT_MAX_BYTES + 1)),
            ToolExecutionStatus::Succeeded,
            None,
            Some(7),
            None,
            None,
        );
        assert!(tool.result_truncated());
        assert_eq!(tool.output_bytes, Some((TOOL_RESULT_MAX_BYTES + 1) as u64));
    }

    #[test]
    fn retained_tool_result_rejects_original_size_smaller_than_source() {
        let source = "x".repeat(TOOL_RESULT_MAX_BYTES + 100);
        let error = BoundedDiagnosticText::retained_tool_result(
            source,
            u64::try_from(TOOL_RESULT_MAX_BYTES + 50).expect("size"),
        )
        .expect_err("source size cannot be understated after truncation");

        assert_eq!(
            error,
            "diagnostic text original byte length is smaller than source text",
        );
    }

    #[test]
    fn streamed_tool_updates_never_serialize_arguments_or_results() {
        let marker = "must-only-exist-in-the-dedicated-detail-response";
        let detail = ToolExecutionDiagnostic::new(
            CapabilityActivityId::new(),
            None,
            "builtin.echo",
            Some(format!(r#"{{"secret":"{marker}"}}"#)),
            Some(marker.to_string()),
            ToolExecutionStatus::Succeeded,
            Some(7),
            None,
            None,
            None,
        );
        let result_truncated = detail.result_truncated();
        let update = DiagnosticUpdateKind::ToolExecutionUpdated {
            activity_id: detail.activity_id,
            model_call_id: detail.model_call_id,
            capability_name: detail.capability_name,
            status: detail.status,
            duration_ms: detail.duration_ms,
            output_bytes: detail.output_bytes,
            result_truncated,
        };

        let serialized = serde_json::to_string(&update).expect("serialize tool update");
        assert!(!serialized.contains(marker));
        assert!(!serialized.contains("arguments"));
        assert!(!serialized.contains("result\""));
        assert!(serialized.contains("output_bytes"));
        assert!(serialized.contains("result_truncated"));
    }

    #[test]
    fn stats_bound_the_per_model_breakdown_and_mark_truncation() {
        let stats = SessionDiagnosticStats {
            calls_per_model: (0..=MAX_MODELS_IN_STATS)
                .map(|index| DiagnosticModelCount::new(format!("model-{index}"), 1))
                .collect(),
            ..SessionDiagnosticStats::default()
        }
        .into_bounded();
        assert_eq!(stats.calls_per_model.len(), MAX_MODELS_IN_STATS);
        assert!(stats.calls_per_model_truncated);
    }
}
