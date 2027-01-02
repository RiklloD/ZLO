//! Mission Control wire DTOs, views, and commands.
//!
//! Shared between the gateway (`ironclaw_assistant`, `ironclaw_webui`) and
//! clients in Rust, so there are no mirror DTOs; the desktop app reads the same
//! JSON (`tools/ironclaw_blood/client/mission.blood`).
//!
//! Hierarchy: Profile -> Project (root thread + goal in v1) -> Task (depth-1
//! delegated child) -> Subagents (depth >= 2 count/dots).
//! Settled work is excluded from `MissionMap` (represented only as counts and
//! recent core notches) and lives in the paginated searchable ledger
//! (`MISSION_LEDGER_VIEW`).

use ironclaw_host_api::agent_plan::PlanEntryStatus;
use serde::{Deserialize, Serialize};

use crate::descriptors::{ProductSurfaceCommandDescriptor, ProductView};
use crate::inbound_requests::ProductInboundAttachment;
use crate::inbox::{GoalRecord, InboxEngine};

/// Maximum UTF-8 character length of a stored outcome summary.
pub const MAX_OUTCOME_CHARS: usize = 280;

/// Most results from before the last that a project tells of.
pub const MAX_EARLIER_RESULTS: usize = 6;

/// Maximum number of documents one finished turn is said to hand over.
pub const MAX_MADE_FILES: usize = 3;

/// Maximum number of recent settled timestamps returned for profile core notches.
pub const MAX_RECENT_SETTLED_NOTCHES: usize = 18;

/// Maximum UTF-8 character length returned by `mission.read_answer`.
pub const MAX_READ_ANSWER_CHARS: usize = 4_000;

/// Most steps of a plan the map lists; the counts are of all of them.
pub const MAX_PLAN_STEPS: usize = 24;

/// Maximum UTF-8 character length of one listed step.
pub const MAX_PLAN_STEP_CHARS: usize = 120;

/// How far a working thread is, by the steps it set itself. Lives as long as
/// the turn that made it, in memory only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkPlan {
    pub done: u32,
    pub total: u32,
    /// The step under way, as it reads while it runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub now: Option<String>,
    /// When the step under way was begun, in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<i64>,
    /// How many steps come before the first in `steps`.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub before: u32,
    /// At most [`MAX_PLAN_STEPS`], the one under way among them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<WorkStep>,
}

/// What tells work that goes on from work that hangs, held in memory only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkPulse {
    /// When anything last came from its agent.
    pub heard_at: i64,
    /// How many of its last calls were the same few over and over, without
    /// changing anything or finishing a step; 0 while it gets on.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub again: u32,
}

/// One step of a [`WorkPlan`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkStep {
    pub what: String,
    pub status: PlanEntryStatus,
}

fn is_zero(count: &u32) -> bool {
    *count == 0
}

/// How an outcome summary was produced.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutcomeSource {
    TaskModel,
    ChildResult,
    Excerpt,
    Error,
}

/// Lifecycle state of a project (root thread) on the Mission Control map.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MapProjectState {
    /// Lead thread is planning or starting work.
    Planning,
    /// Lead or at least one task is active, queued, or waiting.
    Open,
    /// All work finished and the person has not read the outcome yet.
    CompleteUnread,
    /// All work finished and the person has read it; dims and settles later.
    CompleteRead,
    /// Idle past the park threshold or stopped by the person.
    Parked,
}

/// Lifecycle state of a task (delegated child thread) on the map.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MapTaskState {
    Queued,
    Working,
    NeedsYou,
    Limited,
    NewResult,
    Done,
    Broken,
}

/// Remote or local computer where a project or task executes.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct MapEnvironment {
    pub environment_id: String,
    pub label: String,
    #[serde(default = "default_true")]
    pub reachable: bool,
}

fn default_true() -> bool {
    true
}

/// A document a finished turn hands over: its answer names it, and it is
/// there on the computer the turn ran on.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct MadeFile {
    pub name: String,
    /// Absolute, on the computer the turn ran on.
    pub path: String,
}

/// What a finished turn changed in the code it works on; the change itself is
/// read as `GitDiffScope::Result` of its thread.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CodeChange {
    pub files: u32,
    pub added: u32,
    pub removed: u32,
    /// Another turn worked in the same folder meanwhile: some may be its.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub mixed: bool,
    /// The person took it back since.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub undone: bool,
}

/// Static warning indicator when a running turn crosses a tool-call or spend
/// threshold (runaway-agent visibility without animation cost).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskHeat {
    pub tool_calls: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd_cents: Option<u64>,
    pub reason: String,
}

/// One delegated task inside a project (depth-1 child thread).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MapTask {
    pub thread_id: String,
    pub title: String,
    pub state: MapTaskState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_since: Option<i64>,
    pub last_activity_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit_reset_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome_source: Option<OutcomeSource>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub made: Vec<MadeFile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changed: Option<CodeChange>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_verb: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<WorkPlan>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pulse: Option<WorkPulse>,
    pub engine: InboxEngine,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runs_on: Option<MapEnvironment>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_branch: Option<String>,
    #[serde(default)]
    pub live_subagents: u32,
    #[serde(default)]
    pub total_subagents: u32,
    #[serde(default)]
    pub activity_seq: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heat: Option<TaskHeat>,
}

/// One project inside a profile (in v1, `project_id == lead_thread_id`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MapProject {
    pub project_id: String,
    pub lead_thread_id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<GoalRecord>,
    /// Pinned on the map: retains its slot and never auto-settles or parks.
    #[serde(default)]
    pub keep: bool,
    pub state: MapProjectState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome_source: Option<OutcomeSource>,
    /// What came of its turns before `outcome` that the person has not seen,
    /// the latest first (at most [`MAX_EARLIER_RESULTS`]); while it works,
    /// `outcome` is among them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub earlier: Vec<EarlierResult>,
    /// How many more there are.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub earlier_more: u32,
    /// What the person would most likely ask for now.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub next: Vec<String>,
    /// What the person settled in it when they were asked, the latest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub decided: Vec<SettledQuestion>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub made: Vec<MadeFile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changed: Option<CodeChange>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_verb: Option<String>,
    /// The project's own thread's; its tasks have theirs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<WorkPlan>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pulse: Option<WorkPulse>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_since: Option<i64>,
    pub last_activity_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_ended_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visited_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit_reset_at: Option<i64>,
    pub engine: InboxEngine,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runs_on: Option<MapEnvironment>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_branch: Option<String>,
    #[serde(default)]
    pub live_subagents: u32,
    #[serde(default)]
    pub total_subagents: u32,
    #[serde(default)]
    pub activity_seq: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heat: Option<TaskHeat>,
    /// `None`: the person sees to it themselves.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nova: Option<NovaCare>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tasks: Vec<MapTask>,
}

/// Nova's part in a project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NovaCare {
    pub state: NovaCareState,
    /// What came of it, or what the person has to do.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// She called it finished, and its work is not on the main branch yet: it
    /// does not settle by itself.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub left: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NovaCareState {
    /// She sees it through: what it asks and where it stops is hers.
    Looking,
    /// She saw it finished.
    Done,
    /// Only the person can go on from here.
    HandedBack,
}

/// What came of a turn that others followed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EarlierResult {
    pub text: String,
    pub at: i64,
}

/// A question an agent asked and the person's answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettledQuestion {
    pub question: String,
    pub answer: String,
    pub at: i64,
}

/// Where a profile stands as a whole, and what could come next: a line the
/// background model keeps from what came of its work.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileStanding {
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub next: Vec<String>,
    pub written_at: i64,
}

/// A day the person has to keep or have something ready by.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissionDate {
    pub date_id: String,
    /// As `2027-01-14`: the day where the person is.
    pub day: String,
    pub what: String,
    /// The work it came up in; none when the person named it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
}

/// What holds for all work of a profile: a word of the person's, or what
/// they answered when an agent asked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeldWord {
    pub id: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question: Option<String>,
    pub at: i64,
    /// It holds in every profile.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub everywhere: bool,
}

/// One profile seat on the Mission Control map.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MapProfile {
    pub profile_id: String,
    pub display_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub section: Option<String>,
    /// What the profile is for ([`crate::profiles::ProfileSettings::about`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub about: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub standing: Option<ProfileStanding>,
    /// The days ahead, the soonest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dates: Vec<MissionDate>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub holds: Vec<HeldWord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_branch: Option<String>,
    /// New work here can have a git worktree of its own; whether it gets one
    /// unasked. `None`: it always works in the folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub own_worktree: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_activity_at: Option<i64>,
    #[serde(default)]
    pub settled_count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_settled_at: Option<i64>,
    /// Unix ms of up to 18 settled projects in the last 14 days (core notches).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recent_settled_notches: Vec<i64>,
    #[serde(default)]
    pub private_to_nova: bool,
    /// It stands in the Games view, not in the main garden.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub in_games: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub projects: Vec<MapProject>,
    /// Idle or stopped projects collapsed into the profile's single "Parked" node.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parked_projects: Vec<MapProject>,
}

/// Source kind of an attention item requiring human action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttentionKind {
    Approval,
    CliApproval,
    SignIn,
    Question,
    Secret,
    LinkComputer,
    CheckFailed,
    Broken,
}

impl AttentionKind {
    /// True when preselecting a choice or allowing Nova suggestions is forbidden
    /// for safety (prompt-injection defense: section 9.3).
    pub const fn forbids_preselect(self) -> bool {
        matches!(
            self,
            Self::Approval | Self::CliApproval | Self::SignIn | Self::Secret | Self::LinkComputer
        )
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Approval => "approval",
            Self::CliApproval => "cli_approval",
            Self::SignIn => "sign_in",
            Self::Question => "question",
            Self::Secret => "secret",
            Self::LinkComputer => "link_computer",
            Self::CheckFailed => "check_failed",
            Self::Broken => "broken",
        }
    }
}

/// One selectable choice on an attention card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttentionChoice {
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Set only on `Question` / `CheckFailed` / `Broken`; always false on
    /// approvals, sign-ins, secrets, and link requests.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub recommended: bool,
}

/// One item in the backend-joined attention queue ("Needs you").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttentionItem {
    pub kind: AttentionKind,
    pub source_ref: String,
    pub thread_id: String,
    pub root_thread_id: String,
    pub profile_id: String,
    pub project_title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent_title: Option<String>,
    /// Tool name for approvals so identical gates within one project stack.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    pub question: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub choices: Vec<AttentionChoice>,
    /// Choice id suggested by Nova on a `Question`; never set on gated kinds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nova_suggestion: Option<String>,
    pub raised_at: i64,
    /// Number of queued or blocked sibling tasks waiting behind this item.
    #[serde(default)]
    pub blocks: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seen_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nudged_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    /// Form field id for `Question` items (e.g. `"q1"`), so clients can submit
    /// an answer directly from the overview queue without refetching the timeline.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question_field_id: Option<String>,
    /// The question named by `question_field_id` takes an answer in the
    /// person's own words, beside its choices or instead of them.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub question_open: bool,
    /// An approval's question and exactly what a yes lets through, for the
    /// place where it is answered; `question` is the same in one line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval: Option<crate::approval_prompt::ApprovalAsk>,
}

/// Whole-map read model returned by `mission.map`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissionMap {
    pub revision: u64,
    #[serde(default)]
    pub profiles: Vec<MapProfile>,
    /// Which computer does what, as this one knows it. An older ZLO says
    /// nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub devices: Option<crate::device_roles::MapDevices>,
    #[serde(default)]
    pub attention: Vec<AttentionItem>,
    /// Hers, on the computer she runs on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nova_thread_id: Option<String>,
    /// What the person had before them when they last turned to Nova.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub looked_at: Option<LookedAt>,
    /// Whether this engine keeps a side chat to answering, so that another
    /// computer may ask in one here. An older engine leaves it out.
    #[serde(default)]
    pub side_chats: bool,
}

/// A place in the garden: a project or task (`thread_id`), else a profile;
/// neither is the whole of it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GardenPlace {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    /// The environment id of the computer it is on. `None`: the one asked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub computer: Option<String>,
}

/// What the person had before them as they turned to Nova: what "this" is.
/// Held in memory only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LookedAt {
    #[serde(flatten)]
    pub place: GardenPlace,
    pub at: i64,
}

/// Response of `mission.attention`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissionAttentionResponse {
    pub revision: u64,
    #[serde(default)]
    pub items: Vec<AttentionItem>,
}

/// Payload-light SSE hint kind on `/api/webchat/v2/mission/events`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MissionHintKind {
    Structure,
    Attention,
    Outcome,
    Activity,
    Present,
}

/// What a working thread is doing and how far it is, held in memory only
/// (never written to DB).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissionLiveVerb {
    pub thread_id: String,
    pub verb: String,
    pub activity_seq: u64,
    /// None: it has no plan (or no longer one).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<WorkPlan>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pulse: Option<WorkPulse>,
}

/// Navigation or confirmation directive emitted by Nova's `mission.present`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MissionPresentAction {
    FlyToProfile,
    FlyToProject,
    OpenSheet,
    SurfaceDecision,
    ConfirmStart,
    /// Open the work a profile has put away (`profile_id`; none: every
    /// profile's), on one project in it (`thread_id`) when that is given.
    OpenHistory,
    /// Set the person out on the walk through everything that waits, broke
    /// or came in.
    CatchUp,
    /// Open one of the app's side places (`place`).
    OpenPlace,
    /// Keep `message` for `thread_id` until the computer it is on answers.
    HoldWords,
    /// Keep `pending_start` until the computer it names answers.
    HoldStart,
    /// Open `file`, one of the documents `thread_id` made.
    OpenFile,
    /// Open what the last result of `thread_id` changed in the code.
    OpenChange,
    /// Put `message`, the person's own question, to the side chat of
    /// `thread_id` and open it there.
    OpenSideChat,
    /// Open a page of Settings (`settings`), on one thing there if it names one.
    OpenSettings,
    /// An action this build does not know (a newer gateway's): ignored.
    #[serde(other)]
    Unknown,
}

/// A place in the app beside the garden, for
/// [`MissionPresentAction::OpenPlace`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MissionPlace {
    Activity,
    Agents,
    Browser,
    Routines,
    Computers,
    /// A place this build does not know (a newer gateway's): ignored.
    #[serde(other)]
    Unknown,
}

/// A page of Settings, for [`MissionPresentAction::OpenSettings`]. The names
/// are the app's own (`tools/ironclaw_blood/app/nav/nav.blood`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SettingsPage {
    General,
    Appearance,
    Voice,
    Notifications,
    Providers,
    Profiles,
    Threads,
    Memory,
    Skills,
    Plugins,
    Hooks,
    Permissions,
    Keys,
    Automations,
    Projects,
    Files,
    Computers,
    Usage,
    Traces,
    Operator,
    Nova,
}

impl SettingsPage {
    pub const NAMES: [&'static str; 21] = [
        "general",
        "appearance",
        "voice",
        "notifications",
        "providers",
        "profiles",
        "threads",
        "memory",
        "skills",
        "plugins",
        "hooks",
        "permissions",
        "keys",
        "automations",
        "projects",
        "files",
        "computers",
        "usage",
        "traces",
        "operator",
        "nova",
    ];
}

/// Where in Settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissionSettingsPlace {
    pub page: SettingsPage,
    /// A profile's, a model provider's or a plugin's id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item: Option<String>,
}

/// Proposed project start awaiting explicit human confirmation (when Nova
/// tries to start work outside a direct user turn).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissionPendingStart {
    pub profile_id: String,
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<String>,
    /// Environment id of the linked computer it is for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub computer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub own_worktree: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissionPresentDirective {
    pub action: MissionPresentAction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attention_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nova_suggestion: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_start: Option<MissionPendingStart>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// With [`MissionPresentAction::OpenPlace`]: which one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub place: Option<MissionPlace>,
    /// With [`MissionPresentAction::OpenFile`]: its path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    /// With [`MissionPresentAction::OpenSettings`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings: Option<MissionSettingsPlace>,
}

/// One SSE frame on `mission.events`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissionHintEvent {
    pub revision: u64,
    /// The first revision this frame stands for, where several came within a
    /// moment and went out as one: only what lies before it was missed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<u64>,
    pub kind: MissionHintKind,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub thread_ids: Vec<String>,
    /// The newest of them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_verb: Option<MissionLiveVerb>,
    /// What other threads were doing in the same frame, one of each.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub also: Vec<MissionLiveVerb>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub present: Option<MissionPresentDirective>,
    /// A question about the app's own preferences.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_settings: Option<crate::app_settings::AppSettingsAsk>,
}

/// Paginated settled history row (`mission.ledger`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissionLedgerRow {
    pub thread_id: String,
    pub profile_id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal_objective: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome_source: Option<OutcomeSource>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub made: Vec<MadeFile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changed: Option<CodeChange>,
    pub settled_at: i64,
    pub last_activity_at: i64,
    #[serde(default)]
    pub task_count: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissionLedgerRequest {
    /// Whose settled work; none: every profile's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissionLedgerPage {
    #[serde(default)]
    pub rows: Vec<MissionLedgerRow>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    #[serde(default)]
    pub total_count: u64,
}

/// Action on an attention mark row (`orch_attention_marks`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttentionMarkAction {
    Seen,
    Nudged,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissionAttentionMarkRequest {
    pub kind: AttentionKind,
    pub source_ref: String,
    pub action: AttentionMarkAction,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissionMarkReadRequest {
    pub thread_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissionSettleRequest {
    pub thread_ids: Vec<String>,
    /// True to settle, false to undo settle / reopen onto the map.
    pub settle: bool,
}

/// What the person wants kept, or no longer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum MissionKeepRequest {
    /// A day ahead. The same thing on another day has moved, and `moves`
    /// says so for one in other words.
    Date {
        profile_id: String,
        day: String,
        what: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thread_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        moves: Option<String>,
    },
    /// A word that holds for all work of a profile; without one, everywhere.
    Rule {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        profile_id: Option<String>,
        text: String,
    },
    /// A [`MissionDate`] or [`HeldWord`], by its id.
    Drop { id: String },
}

/// Who asked for a project. Whoever it was, the project runs at its
/// profile's own access mode: Nova starts work only on the person's own
/// words, in their message or on the proposal they confirmed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MissionOrigin {
    #[default]
    Person,
    Nova,
    Schedule,
}

/// A self-contained task that can use a remote checkout. The host alone
/// decides placement. Missing hints and existing clients stay local.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MissionWork {
    #[default]
    Local,
    Code,
    Review,
}

/// The actual route on admission. A queued request has not started work.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissionPlacement {
    pub runtime: String,
    pub model: Option<String>,
    pub cloud: bool,
    pub queued: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissionStartRequest {
    #[serde(default)]
    pub work: MissionWork,
    pub profile_id: String,
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<String>,
    #[serde(default)]
    pub origin: MissionOrigin,
    /// Must be true (or originate from a live person message in Nova's thread)
    /// when `origin == MissionOrigin::Nova`.
    #[serde(default)]
    pub confirmed: bool,
    /// Sent again under the same id (its answer got lost), it is one start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_action_id: Option<String>,
    /// Reasoning effort it runs at; left out, the default. Of Nova only one
    /// of the levels she may choose.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// In a git worktree and branch of its own (`true`), or in the profile's
    /// folder itself (`false`). Left out, as the setting says. A profile
    /// whose folder is no repository always works in the folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub own_worktree: Option<bool>,
    /// Files of its first message, as on a send
    /// ([`ProductSubmitTurnRequest::attachments`](crate::inbound_requests::ProductSubmitTurnRequest)).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<ProductInboundAttachment>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissionStartResponse {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placement: Option<MissionPlacement>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    pub profile_id: String,
    #[serde(default)]
    pub needs_confirmation: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmation_reason: Option<String>,
    /// The branch of the worktree it got.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_branch: Option<String>,
    /// The effort that was asked for, or the closest below it its model has.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// How many files its first message took. An engine from before files
    /// went with a start says none.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub attached: u32,
}

/// Turning to Nova: makes her thread if there is none.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissionNovaThreadRequest {
    /// From where, as far as the app says: then what was known of it before
    /// is over.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<GardenPlace>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissionNovaThreadResponse {
    pub thread_id: String,
    pub profile_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissionReadAnswerRequest {
    pub thread_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissionReadAnswerResponse {
    pub thread_id: String,
    pub profile_id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<String>,
    #[serde(default)]
    pub truncated: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissionAck {
    pub revision: u64,
}

pub const MISSION_MAP_VIEW_ID: &str = "mission.map";
pub const MISSION_MAP_VIEW: ProductView<serde_json::Value, MissionMap> =
    ProductView::new(MISSION_MAP_VIEW_ID, false);

pub const MISSION_ATTENTION_VIEW_ID: &str = "mission.attention";
pub const MISSION_ATTENTION_VIEW: ProductView<serde_json::Value, MissionAttentionResponse> =
    ProductView::new(MISSION_ATTENTION_VIEW_ID, false);

pub const MISSION_LEDGER_VIEW_ID: &str = "mission.ledger";
pub const MISSION_LEDGER_VIEW: ProductView<MissionLedgerRequest, MissionLedgerPage> =
    ProductView::new(MISSION_LEDGER_VIEW_ID, true);

pub const MISSION_EVENTS_STREAM_ID: &str = "mission.events";

pub const MISSION_MARK_ATTENTION_COMMAND_ID: &str = "mission.attention.mark";
pub const MISSION_MARK_ATTENTION_COMMAND: ProductSurfaceCommandDescriptor<
    MissionAttentionMarkRequest,
    MissionAck,
> = ProductSurfaceCommandDescriptor::new(MISSION_MARK_ATTENTION_COMMAND_ID);

pub const MISSION_MARK_READ_COMMAND_ID: &str = "mission.project.mark_read";
pub const MISSION_MARK_READ_COMMAND: ProductSurfaceCommandDescriptor<
    MissionMarkReadRequest,
    MissionAck,
> = ProductSurfaceCommandDescriptor::new(MISSION_MARK_READ_COMMAND_ID);

pub const MISSION_SETTLE_COMMAND_ID: &str = "mission.project.settle";
pub const MISSION_SETTLE_COMMAND: ProductSurfaceCommandDescriptor<
    MissionSettleRequest,
    MissionAck,
> = ProductSurfaceCommandDescriptor::new(MISSION_SETTLE_COMMAND_ID);

pub const MISSION_KEEP_COMMAND_ID: &str = "mission.keep";
pub const MISSION_KEEP_COMMAND: ProductSurfaceCommandDescriptor<MissionKeepRequest, MissionAck> =
    ProductSurfaceCommandDescriptor::new(MISSION_KEEP_COMMAND_ID);

pub const MISSION_START_COMMAND_ID: &str = "mission.start";
pub const MISSION_START_COMMAND: ProductSurfaceCommandDescriptor<
    MissionStartRequest,
    MissionStartResponse,
> = ProductSurfaceCommandDescriptor::new(MISSION_START_COMMAND_ID);

pub const MISSION_NOVA_THREAD_COMMAND_ID: &str = "mission.nova.thread";
pub const MISSION_NOVA_THREAD_COMMAND: ProductSurfaceCommandDescriptor<
    MissionNovaThreadRequest,
    MissionNovaThreadResponse,
> = ProductSurfaceCommandDescriptor::new(MISSION_NOVA_THREAD_COMMAND_ID);

pub const MISSION_PRESENT_COMMAND_ID: &str = "mission.present";
pub const MISSION_PRESENT_COMMAND: ProductSurfaceCommandDescriptor<
    MissionPresentDirective,
    MissionAck,
> = ProductSurfaceCommandDescriptor::new(MISSION_PRESENT_COMMAND_ID);

pub const MISSION_READ_ANSWER_COMMAND_ID: &str = "mission.read_answer";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mission_map_round_trips_and_enforces_preselect_policy() {
        assert!(AttentionKind::Approval.forbids_preselect());
        assert!(AttentionKind::CliApproval.forbids_preselect());
        assert!(AttentionKind::SignIn.forbids_preselect());
        assert!(AttentionKind::Secret.forbids_preselect());
        assert!(AttentionKind::LinkComputer.forbids_preselect());
        assert!(!AttentionKind::Question.forbids_preselect());
        assert!(!AttentionKind::CheckFailed.forbids_preselect());
        assert!(!AttentionKind::Broken.forbids_preselect());

        let map = MissionMap {
            revision: 42,
            profiles: vec![MapProfile {
                profile_id: "zlo".into(),
                display_name: "ZLO".into(),
                icon_revision: None,
                section: Some("Work".into()),
                about: Some("Builds ZLO itself".into()),
                standing: Some(ProfileStanding {
                    text: "The new start is quicker; its release waits.".into(),
                    next: vec!["Write the release notes".into()],
                    written_at: 1_700_000_000_000,
                }),
                dates: vec![MissionDate {
                    date_id: "d-1".into(),
                    day: "2027-01-14".into(),
                    what: "Release day".into(),
                    thread_id: None,
                }],
                holds: Vec::new(),
                git_branch: Some("main".into()),
                own_worktree: Some(true),
                folder: Some("/home/sam/zlo".into()),
                last_activity_at: Some(1_700_000_000_000),
                settled_count: 14,
                last_settled_at: Some(1_699_900_000_000),
                recent_settled_notches: vec![1_699_900_000_000],
                private_to_nova: false,
                in_games: false,
                projects: vec![MapProject {
                    project_id: "t-1".into(),
                    lead_thread_id: "t-1".into(),
                    title: "Cut cold start under 1.5s".into(),
                    goal: None,
                    keep: false,
                    state: MapProjectState::Open,
                    outcome: Some("Trimmed boot sequence by 640 ms.".into()),
                    outcome_source: Some(OutcomeSource::TaskModel),
                    earlier: vec![EarlierResult {
                        text: "The index is rebuilt on every start.".into(),
                        at: 1_699_999_000_000,
                    }],
                    earlier_more: 2,
                    next: vec!["Measure it on the old phone too".into()],
                    decided: Vec::new(),
                    made: Vec::new(),
                    changed: Some(CodeChange {
                        files: 6,
                        added: 120,
                        removed: 40,
                        mixed: false,
                        undone: false,
                    }),
                    live_verb: Some("Running cargo test".into()),
                    plan: Some(WorkPlan {
                        done: 1,
                        total: 3,
                        now: Some("Cache the index".into()),
                        since: Some(1_700_000_000_000),
                        before: 0,
                        steps: vec![WorkStep {
                            what: "Trace the start".into(),
                            status: PlanEntryStatus::Completed,
                        }],
                    }),
                    pulse: Some(WorkPulse {
                        heard_at: 1_700_000_004_000,
                        again: 0,
                    }),
                    working_since: Some(1_700_000_000_000),
                    last_activity_at: 1_700_000_005_000,
                    last_ended_at: None,
                    visited_at: None,
                    limit_reset_at: None,
                    engine: InboxEngine {
                        runtime_id: "ironclaw".into(),
                        provider: Some("anthropic".into()),
                        model: Some("claude-fable-5-2".into()),
                    },
                    runs_on: None,
                    worktree_branch: Some("perf/boot".into()),
                    live_subagents: 1,
                    total_subagents: 2,
                    activity_seq: 9,
                    nova: None,
                    heat: None,
                    tasks: vec![],
                }],
                parked_projects: vec![],
            }],
            attention: vec![AttentionItem {
                kind: AttentionKind::Question,
                source_ref: "call-1".into(),
                thread_id: "t-2".into(),
                root_thread_id: "t-1".into(),
                profile_id: "zlo".into(),
                project_title: "Cut cold start under 1.5s".into(),
                task_title: Some("Profile SQLite open".into()),
                subagent_title: None,
                tool_name: None,
                question: "Keep WAL synchronous=NORMAL?".into(),
                why: Some("Cuts boot write stall by 120 ms with crash safety intact.".into()),
                choices: vec![AttentionChoice {
                    id: "normal".into(),
                    label: "Keep NORMAL".into(),
                    description: None,
                    recommended: true,
                }],
                nova_suggestion: None,
                raised_at: 1_700_000_004_000,
                blocks: 2,
                seen_at: None,
                nudged_at: None,
                run_id: Some("run-1".into()),
                question_field_id: Some("q1".into()),
                question_open: true,
                approval: None,
            }],
            devices: Some(crate::device_roles::MapDevices {
                here: crate::environment_access::EnvironmentId::new(
                    "2d9e3b80-3c4d-4e5f-a0b1-223344556677",
                )
                .expect("id"),
                roles: Default::default(),
                portable: Some(true),
                manages: Vec::new(),
            }),
            nova_thread_id: Some("nova-root".into()),
            side_chats: true,
            looked_at: Some(LookedAt {
                place: GardenPlace {
                    computer: None,
                    profile_id: Some("zlo".into()),
                    thread_id: Some("t-1".into()),
                },
                at: 1_700_000_005_000,
            }),
        };

        let json = serde_json::to_string(&map).expect("serialize MissionMap");
        let back: MissionMap = serde_json::from_str(&json).expect("deserialize MissionMap");
        assert_eq!(back, map);
    }

    /// A gateway newer than the app may ask for something the app cannot
    /// do yet: the hint still reads, and nothing else on the stream is lost.
    #[test]
    fn a_directive_from_a_newer_gateway_still_reads() {
        let hint: MissionHintEvent = serde_json::from_value(serde_json::json!({
            "revision": 9, "kind": "present",
            "present": {"action": "open_the_pod_bay_doors", "place": "airlock"}
        }))
        .expect("an unknown action is no error");
        let present = hint.present.expect("a directive");
        assert_eq!(present.action, MissionPresentAction::Unknown);
        assert_eq!(present.place, Some(MissionPlace::Unknown));
        let history: MissionPresentDirective =
            serde_json::from_value(serde_json::json!({"action": "open_history"}))
                .expect("a known action");
        assert_eq!(history.action, MissionPresentAction::OpenHistory);
    }

    #[test]
    fn mission_hint_event_round_trips() {
        let hint = MissionHintEvent {
            revision: 7,
            from: Some(6),
            kind: MissionHintKind::Activity,
            thread_ids: vec!["t-1".into(), "t-2".into()],
            live_verb: Some(MissionLiveVerb {
                thread_id: "t-1".into(),
                verb: "Reading 3 files".into(),
                activity_seq: 11,
                plan: Some(WorkPlan {
                    done: 0,
                    total: 1,
                    now: None,
                    since: None,
                    before: 0,
                    steps: vec![],
                }),
                pulse: Some(WorkPulse {
                    heard_at: 1_700_000_000_000,
                    again: 3,
                }),
            }),
            also: vec![MissionLiveVerb {
                thread_id: "t-2".into(),
                verb: "Thinking".into(),
                activity_seq: 2,
                plan: None,
                pulse: None,
            }],
            present: None,
            app_settings: None,
        };
        let json = serde_json::to_string(&hint).expect("serialize hint");
        let back: MissionHintEvent = serde_json::from_str(&json).expect("deserialize hint");
        assert_eq!(back, hint);
        // One from an engine that knows neither plans nor merged frames.
        let old: MissionHintEvent = serde_json::from_value(serde_json::json!({
            "revision": 3, "kind": "activity",
            "live_verb": {"thread_id": "t-1", "verb": "Thinking", "activity_seq": 1}
        }))
        .expect("an older frame");
        assert_eq!((old.from, old.also.len()), (None, 0));
        assert!(old.live_verb.is_some_and(|verb| verb.plan.is_none()));
    }
}
