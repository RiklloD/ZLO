//! Orchestrator operation descriptors: the delegated-task, thread-queue,
//! fork and merge-back reads and mutations the WebUI routes call through the
//! product surface. Declared here (not in the product crate) per the
//! transport/product boundary, like [`crate::notification_setup`]; the
//! behavior lives in `ironclaw_assistant`'s orchestration decorator over the
//! `ironclaw_orchestrator` engine.
//!
//! Outputs are the engine's JSON documents (camelCase, the T3 orchestrator
//! wire): correctable failures come back as `{"ok": false, "error": <code>,
//! "message": ...}` with HTTP 200 so clients can show the reason; a thread
//! or task the caller does not own is a 404.

use serde::{Deserialize, Serialize};

use crate::descriptors::{ProductSurfaceCommandDescriptor, ProductView};

/// Body-free thread selector for the thread-scoped reads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrchestratorThreadRequest {
    pub thread_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrchestratorTaskRequest {
    pub task_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrchestratorTaskCancelRequest {
    pub task_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// One queue mutation. `action`: `add` (text, attachments), `edit`
/// (item_id, text, attachments), `remove` (item_id), `reorder` (item_id,
/// before_id; none = end), `clear`, `hold`, `release`, `promote` (item_id:
/// steer it into the running turn), `send_now` (item_id: steer it, or start
/// it on an idle thread without releasing a held queue).
///
/// `attachments` on `add`/`edit` land as files beside the thread and the
/// queued text names them (what a CLI send does), so a queued message keeps
/// its files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrchestratorQueueMutationRequest {
    pub thread_id: String,
    pub action: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<crate::inbound_requests::ProductInboundAttachment>,
    /// `add`/`edit`: the folders the sender grants for the message's file
    /// @-mentions, as on a send (`ProductSubmitTurnRequest::mention_roots`).
    /// The message is prepared with them when it is queued.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mention_roots: Vec<String>,
}

/// Fork `thread_id` from run `run` (1-based; latest when absent).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrchestratorForkRequest {
    pub thread_id: String,
    /// Seed the fork with a bounded digest of the conversation instead of
    /// branching the runtime's session (a fresh, smaller context).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub summary: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

/// A thread's git worktree. `action`: `status` (the binding with branch,
/// ahead/behind and dirty files), `create` (start the thread in a new
/// worktree made from `source_dir`, default the thread's working folder;
/// only committed work is in it), `merge` (bring its branch into the
/// checkout it came from; `strategy` merge | squash | cherry_pick,
/// `on_conflict` abort | leave), `remove` (remove the folder; unmerged
/// commits keep their branch) or `clean` (remove folder and branch only
/// while they hold no work). Nothing is ever forced.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrchestratorWorktreeRequest {
    pub thread_id: String,
    pub action: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strategy: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_conflict: Option<String>,
}

/// Switch the provider/model of `thread_id`'s next turns. Model `default`
/// clears the pick. The answer says whether the thread switched in place,
/// moved runtime before its first turn, or continued in a fork.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrchestratorRouteRequest {
    pub thread_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Reasoning effort of the thread's next turns, one of its provider's
    /// `efforts`; `default` clears it. Alone it changes nothing else.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// Replaces the user's model-picker preferences (hidden providers and
    /// models, favorites) instead of switching the thread's route.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub picker: Option<serde_json::Value>,
    /// Turns idle compaction of Claude CLI threads on or off (engine-wide,
    /// like `picker`) instead of switching the thread's route.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_compact: Option<bool>,
}

/// Merge fork `thread_id` back into its source (or `target_thread_id`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrchestratorMergeBackRequest {
    pub thread_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<u32>,
}

/// Delegated tasks of one thread.
pub const ORCHESTRATOR_THREAD_TASKS_VIEW: ProductView<
    OrchestratorThreadRequest,
    serde_json::Value,
> = ProductView::unpaginated("orchestrator.thread_tasks");
/// One task (status, result, usage). Reading a finished result acknowledges it.
pub const ORCHESTRATOR_TASK_VIEW: ProductView<OrchestratorTaskRequest, serde_json::Value> =
    ProductView::unpaginated("orchestrator.task");
/// The thread's durable queue and hold state.
pub const ORCHESTRATOR_THREAD_QUEUE_VIEW: ProductView<
    OrchestratorThreadRequest,
    serde_json::Value,
> = ProductView::unpaginated("orchestrator.thread_queue");
/// Forks out of and merges into/out of the thread.
pub const ORCHESTRATOR_THREAD_LINEAGE_VIEW: ProductView<
    OrchestratorThreadRequest,
    serde_json::Value,
> = ProductView::unpaginated("orchestrator.thread_lineage");
/// Runs (turns) with status, and the per-turn usage log.
pub const ORCHESTRATOR_THREAD_RUNS_VIEW: ProductView<OrchestratorThreadRequest, serde_json::Value> =
    ProductView::unpaginated("orchestrator.thread_runs");

/// The thread's provider/model route and every provider it can switch to:
/// `{threadId, runtime, provider, model, fresh, providers: [{provider, name,
/// runtime, authenticated, models}]}`.
pub const ORCHESTRATOR_THREAD_ROUTE_VIEW: ProductView<
    OrchestratorThreadRequest,
    serde_json::Value,
> = ProductView::unpaginated("orchestrator.thread_route");

/// Every provider the caller's threads can run on, with the model-picker
/// preferences: `{providers, picker}`, shaped like the thread route's. For
/// screens without a thread (profile defaults, a fresh install).
pub const ORCHESTRATOR_PROVIDERS_VIEW: ProductView<serde_json::Value, serde_json::Value> =
    ProductView::unpaginated("orchestrator.providers");

/// Latest per-turn telemetry of a thread (the desktop status bar).
pub const ORCHESTRATOR_THREAD_TELEMETRY_VIEW: ProductView<
    OrchestratorThreadRequest,
    ThreadTelemetryResponse,
> = ProductView::unpaginated("orchestrator.thread_telemetry");

/// Context fill, generation speed and cache hit rate of the thread's latest
/// turn, whichever runtime ran it. Every measurement is `null` until a
/// runtime has reported one; `updatedAt` is unix milliseconds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadTelemetryResponse {
    pub thread_id: String,
    pub runtime_id: String,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub context_used: Option<u64>,
    pub context_max: Option<u64>,
    pub context_pct: Option<f64>,
    pub tps: Option<f64>,
    pub cache_hit_rate: Option<f64>,
    pub updated_at: Option<i64>,
}

/// What fills a thread's context window (the desktop meter's popover).
pub const ORCHESTRATOR_THREAD_CONTEXT_VIEW: ProductView<
    OrchestratorThreadRequest,
    ThreadContextReport,
> = ProductView::unpaginated("orchestrator.thread_context");

/// A thread's context window broken down by what fills it. `categories`
/// always sum to `used`; when `source` is `provider` the total is the
/// provider's own count and only the split is estimated.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadContextReport {
    pub thread_id: String,
    pub runtime_id: String,
    pub used: u64,
    pub max: Option<u64>,
    pub level: ContextLevel,
    pub source: ContextSource,
    pub categories: Vec<ContextCategoryUsage>,
    /// Tool definitions by owner, largest first.
    pub tool_owners: Vec<ContextToolOwnerUsage>,
    /// Message that compacts this thread when sent (the runtime's own
    /// compaction command); `None` when it has no manual compaction.
    pub compact_prompt: Option<String>,
    /// The runtime compacts by itself near the limit.
    pub auto_compacts: bool,
    pub updated_at: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextCategory {
    /// Identity: the base system prompt and the profile's SOUL.
    SystemPrompt,
    /// Extra instructions: skills, delegation, reply visuals, AGENTS.md.
    Instructions,
    ToolDefinitions,
    UserMessages,
    AssistantMessages,
    ToolResults,
    CompactionSummaries,
    Attachments,
    /// Provider-counted tokens nothing above accounts for (a CLI's own
    /// system prompt and built-in tools).
    Unattributed,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextCategoryUsage {
    pub category: ContextCategory,
    pub tokens: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", content = "name", rename_all = "snake_case")]
pub enum ContextToolOwner {
    Builtin,
    Mcp(String),
    Extension(String),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextToolOwnerUsage {
    pub owner: ContextToolOwner,
    pub tokens: u64,
    pub tools: u32,
}

/// Where `used` comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextSource {
    /// The provider's usage report of the latest model call.
    Provider,
    /// A token estimate over what ZLO knows the prompt holds.
    Estimated,
}

/// Meter state: warning from 80 % of the window, exceeded from 100 %.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextLevel {
    Normal,
    Warning,
    Exceeded,
}

impl ContextLevel {
    pub const WARNING_RATIO: f64 = 0.8;

    /// `Normal` when the window is unknown.
    pub fn of(used: u64, max: Option<u64>) -> Self {
        match max {
            Some(max) if max > 0 && used >= max => Self::Exceeded,
            Some(max) if max > 0 && used as f64 >= max as f64 * Self::WARNING_RATIO => {
                Self::Warning
            }
            _ => Self::Normal,
        }
    }
}

/// Look again for coding-agent CLIs installed since the backend started and
/// register the new ones (never replacing a registered one). Answers
/// `{added, restartNeeded, providers, picker, idleCompact}`: the providers
/// view after it, and the runtime ids a newer program would replace once
/// the backend restarts.
pub const ORCHESTRATOR_PROVIDERS_RESCAN_COMMAND_ID: &str = "orchestrator.providers_rescan";
pub const ORCHESTRATOR_PROVIDERS_RESCAN_COMMAND: ProductSurfaceCommandDescriptor<
    serde_json::Value,
    serde_json::Value,
> = ProductSurfaceCommandDescriptor::new(ORCHESTRATOR_PROVIDERS_RESCAN_COMMAND_ID);

pub const ORCHESTRATOR_TASK_CANCEL_COMMAND_ID: &str = "orchestrator.task_cancel";
pub const ORCHESTRATOR_TASK_CANCEL_COMMAND: ProductSurfaceCommandDescriptor<
    OrchestratorTaskCancelRequest,
    serde_json::Value,
> = ProductSurfaceCommandDescriptor::new(ORCHESTRATOR_TASK_CANCEL_COMMAND_ID);

pub const ORCHESTRATOR_QUEUE_MUTATE_COMMAND_ID: &str = "orchestrator.queue_mutate";
pub const ORCHESTRATOR_QUEUE_MUTATE_COMMAND: ProductSurfaceCommandDescriptor<
    OrchestratorQueueMutationRequest,
    serde_json::Value,
> = ProductSurfaceCommandDescriptor::new(ORCHESTRATOR_QUEUE_MUTATE_COMMAND_ID);

pub const ORCHESTRATOR_FORK_COMMAND_ID: &str = "orchestrator.thread_fork";
pub const ORCHESTRATOR_FORK_COMMAND: ProductSurfaceCommandDescriptor<
    OrchestratorForkRequest,
    serde_json::Value,
> = ProductSurfaceCommandDescriptor::new(ORCHESTRATOR_FORK_COMMAND_ID);

pub const ORCHESTRATOR_ROUTE_COMMAND_ID: &str = "orchestrator.thread_route_set";
pub const ORCHESTRATOR_ROUTE_COMMAND: ProductSurfaceCommandDescriptor<
    OrchestratorRouteRequest,
    serde_json::Value,
> = ProductSurfaceCommandDescriptor::new(ORCHESTRATOR_ROUTE_COMMAND_ID);

pub const ORCHESTRATOR_MERGE_BACK_COMMAND_ID: &str = "orchestrator.thread_merge_back";
pub const ORCHESTRATOR_MERGE_BACK_COMMAND: ProductSurfaceCommandDescriptor<
    OrchestratorMergeBackRequest,
    serde_json::Value,
> = ProductSurfaceCommandDescriptor::new(ORCHESTRATOR_MERGE_BACK_COMMAND_ID);

/// What a schedule mutation does. `create` binds the schedule to
/// `thread_id`: its runs post there (or, with `bind_to_current_thread:
/// false`, into a fresh thread per run on that thread's profile and model).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrchestratorScheduleAction {
    Create,
    Update,
    Delete,
    RunNow,
    /// Webhook schedules: a new backend-made signing secret; the URL stays.
    RotateSecret,
}

/// One schedule mutation from the desktop. `schedule` is the `t3_schedule`
/// spec (`{type:'interval', everyMs}`, `{type:'fixed_time', timeOfDay,
/// weekdays, timezone}`, `{type:'cron', expression, timezone}` or
/// `{type:'webhook'}`); `signature` is `{header, prefix, encoding,
/// generate: true}` — the desktop never sends a secret — or `null` to
/// turn signing off.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrchestratorScheduleMutationRequest {
    pub action: OrchestratorScheduleAction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule_id: Option<String>,
    /// `create` only: the caller's thread the schedule belongs to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bind_to_current_thread: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// `None` (key absent): keep the stored signature. `Some(None)`
    /// (`"signature": null`): turn signing off. `Some(Some(v))`: set it.
    #[serde(
        default,
        deserialize_with = "deserialize_present",
        skip_serializing_if = "Option::is_none"
    )]
    pub signature: Option<Option<serde_json::Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_request_id: Option<String>,
    /// The computer-use reading tools (`computer_use.<engine>.<tool>`) the
    /// schedule's runs may use with nobody present. Absent keeps the stored
    /// list on update; `[]` clears it. Checked against the engine attached
    /// now; acting tools are refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub computer_use_reads: Option<Vec<String>>,
}

/// For `Option<Option<T>>` fields: a present key (even `null`) is `Some`,
/// so "set to null" stays apart from "absent". Pair with `#[serde(default)]`.
pub fn deserialize_present<'de, D, T>(d: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Ok(Some(Option::deserialize(d)?))
}

/// Validate a schedule spec (and optionally its prompt) without storing it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrchestratorSchedulePreviewRequest {
    pub schedule: serde_json::Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrchestratorScheduleRequest {
    pub schedule_id: String,
}

/// Every schedule of the caller (`t3_schedule` rows, agent- or
/// desktop-made): `{ok, schedules: [...]}`. Webhook URLs are masked.
pub const ORCHESTRATOR_SCHEDULES_VIEW: ProductView<serde_json::Value, serde_json::Value> =
    ProductView::unpaginated("orchestrator.schedules");

/// `{ok, schedule, describe, nextRuns: [unix ms; ≤3]}` or the error document.
pub const ORCHESTRATOR_SCHEDULE_PREVIEW_VIEW: ProductView<
    OrchestratorSchedulePreviewRequest,
    serde_json::Value,
> = ProductView::unpaginated("orchestrator.schedule_preview");

/// A webhook schedule's full URL and signing secret, for an explicit
/// Reveal/Copy. Never logged; the list view carries neither.
pub const ORCHESTRATOR_SCHEDULE_SECRET_VIEW: ProductView<
    OrchestratorScheduleRequest,
    serde_json::Value,
> = ProductView::unpaginated("orchestrator.schedule_secret");

pub const ORCHESTRATOR_SCHEDULE_MUTATE_COMMAND_ID: &str = "orchestrator.schedule_mutate";
pub const ORCHESTRATOR_SCHEDULE_MUTATE_COMMAND: ProductSurfaceCommandDescriptor<
    OrchestratorScheduleMutationRequest,
    serde_json::Value,
> = ProductSurfaceCommandDescriptor::new(ORCHESTRATOR_SCHEDULE_MUTATE_COMMAND_ID);
pub const ORCHESTRATOR_WORKTREE_COMMAND_ID: &str = "orchestrator.thread_worktree";
pub const ORCHESTRATOR_WORKTREE_COMMAND: ProductSurfaceCommandDescriptor<
    OrchestratorWorktreeRequest,
    serde_json::Value,
> = ProductSurfaceCommandDescriptor::new(ORCHESTRATOR_WORKTREE_COMMAND_ID);
/// What a code review looks at (Codex `review/start` targets).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ReviewTarget {
    /// Staged, unstaged and untracked changes.
    UncommittedChanges,
    /// The current branch against `branch` (its merge base).
    BaseBranch { branch: String },
    /// One commit; `title` is a label for the person.
    Commit {
        sha: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
    },
    /// Free-form review instructions.
    Custom { instructions: String },
}

/// A runtime-native thread operation (`TurnRuntime::thread_action` in `ironclaw_orchestrator`).
///
/// An action that reads the work names the repository the client is
/// showing (`repo`, an absolute path): the runtime refuses with
/// [`ThreadActionRefusal::WorkspaceMismatch`] unless it is the root the
/// thread's session works in, so a review never inspects another checkout.
/// (Reverting a turn in the runtime's own session is a follow-up: pairing
/// it with the client's file restore needs a crash-safe two-phase record.)
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum ThreadAction {
    /// Review code as a turn of the thread; findings are its reply.
    Review { target: ReviewTarget, repo: String },
    /// Summarize the session's context now.
    Compact,
}

impl ThreadAction {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Review { .. } => "review",
            Self::Compact => "compact",
        }
    }
}

/// Why a runtime refused a [`ThreadAction`] without doing anything.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum ThreadActionRefusal {
    /// The session works in another repository than the client named.
    WorkspaceMismatch { runtime_root: String },
}

/// How a [`ThreadAction`] went.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ThreadActionOutcome {
    /// The action runs as a turn (`review`); it streams like one.
    Started { run_id: Option<String> },
    /// A turn or another action holds the session; nothing was done.
    Busy,
    /// Finished; `note` is a short line for the person.
    Done { note: String },
    /// Refused before anything changed.
    Refused { refusal: ThreadActionRefusal },
}

/// A runtime-native operation on one thread (`POST /threads/{id}/action`):
/// Codex review, revert of the last turn, or compaction. The answer is the
/// serialized [`ThreadActionOutcome`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrchestratorThreadActionRequest {
    pub thread_id: String,
    pub action: ThreadAction,
}

pub const ORCHESTRATOR_THREAD_ACTION_COMMAND_ID: &str = "orchestrator.thread_action";
pub const ORCHESTRATOR_THREAD_ACTION_COMMAND: ProductSurfaceCommandDescriptor<
    OrchestratorThreadActionRequest,
    serde_json::Value,
> = ProductSurfaceCommandDescriptor::new(ORCHESTRATOR_THREAD_ACTION_COMMAND_ID);

// ── Rooms (multi-draft workspaces with a dormant Main Bot) ───────────────

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrchestratorRoomListRequest {
    #[serde(default)]
    pub include_archived: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrchestratorRoomRequest {
    pub room_id: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrchestratorRoomCreateRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial_thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub create_initial_draft: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrchestratorRoomUpdateRequest {
    pub room_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrchestratorRoomDraftAddRequest {
    pub room_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrchestratorRoomDraftUpdateRequest {
    pub room_id: String,
    pub thread_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_excluded: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detach: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrchestratorRoomLeadStartRequest {
    pub room_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
}

pub const ORCHESTRATOR_ROOMS_VIEW_ID: &str = "orchestrator.rooms";
pub const ORCHESTRATOR_ROOMS_VIEW: ProductView<OrchestratorRoomListRequest, serde_json::Value> =
    ProductView::new(ORCHESTRATOR_ROOMS_VIEW_ID, false);

pub const ORCHESTRATOR_ROOM_DETAIL_VIEW_ID: &str = "orchestrator.room_detail";
pub const ORCHESTRATOR_ROOM_DETAIL_VIEW: ProductView<OrchestratorRoomRequest, serde_json::Value> =
    ProductView::new(ORCHESTRATOR_ROOM_DETAIL_VIEW_ID, false);

pub const ORCHESTRATOR_ROOM_CREATE_COMMAND_ID: &str = "orchestrator.room_create";
pub const ORCHESTRATOR_ROOM_CREATE_COMMAND: ProductSurfaceCommandDescriptor<
    OrchestratorRoomCreateRequest,
    serde_json::Value,
> = ProductSurfaceCommandDescriptor::new(ORCHESTRATOR_ROOM_CREATE_COMMAND_ID);

pub const ORCHESTRATOR_ROOM_UPDATE_COMMAND_ID: &str = "orchestrator.room_update";
pub const ORCHESTRATOR_ROOM_UPDATE_COMMAND: ProductSurfaceCommandDescriptor<
    OrchestratorRoomUpdateRequest,
    serde_json::Value,
> = ProductSurfaceCommandDescriptor::new(ORCHESTRATOR_ROOM_UPDATE_COMMAND_ID);

pub const ORCHESTRATOR_ROOM_DRAFT_ADD_COMMAND_ID: &str = "orchestrator.room_draft_add";
pub const ORCHESTRATOR_ROOM_DRAFT_ADD_COMMAND: ProductSurfaceCommandDescriptor<
    OrchestratorRoomDraftAddRequest,
    serde_json::Value,
> = ProductSurfaceCommandDescriptor::new(ORCHESTRATOR_ROOM_DRAFT_ADD_COMMAND_ID);

pub const ORCHESTRATOR_ROOM_DRAFT_UPDATE_COMMAND_ID: &str = "orchestrator.room_draft_update";
pub const ORCHESTRATOR_ROOM_DRAFT_UPDATE_COMMAND: ProductSurfaceCommandDescriptor<
    OrchestratorRoomDraftUpdateRequest,
    serde_json::Value,
> = ProductSurfaceCommandDescriptor::new(ORCHESTRATOR_ROOM_DRAFT_UPDATE_COMMAND_ID);

pub const ORCHESTRATOR_ROOM_LEAD_START_COMMAND_ID: &str = "orchestrator.room_lead_start";
pub const ORCHESTRATOR_ROOM_LEAD_START_COMMAND: ProductSurfaceCommandDescriptor<
    OrchestratorRoomLeadStartRequest,
    serde_json::Value,
> = ProductSurfaceCommandDescriptor::new(ORCHESTRATOR_ROOM_LEAD_START_COMMAND_ID);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thread_actions_and_refusals_use_their_wire_names() {
        let action: ThreadAction = serde_json::from_value(serde_json::json!({
            "action": "review", "target": {"type": "uncommitted_changes"}, "repo": "/w"
        }))
        .unwrap();
        assert_eq!(
            action,
            ThreadAction::Review {
                target: ReviewTarget::UncommittedChanges,
                repo: "/w".into()
            }
        );
        // A review must name the repository it reads.
        assert!(
            serde_json::from_value::<ThreadAction>(serde_json::json!({
                "action": "review", "target": {"type": "uncommitted_changes"}
            }))
            .is_err()
        );
        // Revert is not part of this contract (yet).
        assert!(
            serde_json::from_value::<ThreadAction>(serde_json::json!({
                "action": "revert_turn", "run_id": "r1", "repo": "/w"
            }))
            .is_err()
        );
        let refused = ThreadActionOutcome::Refused {
            refusal: ThreadActionRefusal::WorkspaceMismatch {
                runtime_root: "/codex".into(),
            },
        };
        assert_eq!(
            serde_json::to_value(&refused).unwrap(),
            serde_json::json!({"status": "refused",
                "refusal": {"reason": "workspace_mismatch", "runtime_root": "/codex"}})
        );
    }
}
