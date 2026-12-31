//! What Nova may ask of one computer's Mission Control, carried out where the
//! work is: the same request runs here for this computer's Nova and, over the
//! link, for a linked computer's ([`MissionDesk`]).
//!
//! Every change goes through the operation the person's own click uses
//! (`MISSION_*`, submit turn, cancel run, inbox and schedule mutations).
//! Three things hold here, whoever asks:
//! - nothing answers a gate: a project waiting for the person takes no words
//!   until they answered, and there is no request that approves anything;
//! - a run the person did not start reads and proposes, nothing else;
//! - a profile private to Nova gives up no title, result or question.
//!
//! ZLO itself (its settings, plugins, updates) goes the same way (`super::app`).

use std::sync::{Arc, Weak};

use async_trait::async_trait;
use ironclaw_host_api::ids::{ActivityId, CapabilityId, ThreadId};
use ironclaw_orchestrator::engine::Engine;
use ironclaw_orchestrator::error::OrchestratorError;
use ironclaw_orchestrator::inbox::InboxThread;
use ironclaw_orchestrator::mission_desk::MissionDesk;
use ironclaw_orchestrator::model::{Millis, ThreadRecord, ThreadScope, now_ms};
use ironclaw_orchestrator::profiles::ProfileOwner;
use ironclaw_orchestrator::rules::RuleRecord;
use ironclaw_product_contracts::inbound_requests::ProductInboundAttachment;
use ironclaw_product_contracts::mission::*;
use ironclaw_product_contracts::profiles::{ApprovalMode, DEFAULT_PROFILE_ID};
use ironclaw_product_contracts::surface::{
    ProductSurface, ProductSurfaceCaller, ProductSurfaceError, ProductSurfaceInvokeRequest,
    ProductSurfaceQueryRequest,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

use super::NovaSurfaceHandle;
use super::app::Deed;

pub(super) type Result<T> = std::result::Result<T, OrchestratorError>;

/// One request. `project` is a thread id or its reference here
/// ([`super::words::thread_ref`]).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub(super) enum NovaOp {
    /// [`NovaState`].
    State,
    /// [`Found`]: which thread a reference names.
    Locate { project: String },
    /// [`ProjectView`].
    Project { project: String },
    /// [`super::code::ChangeView`]: what its last result changed in the code.
    Change { project: String },
    /// [`SearchPage`], newest first.
    Search(Search),
    /// [`super::routing::ReachPage`]: what new work of these profiles starts
    /// with here.
    Reach { profile_ids: Vec<String> },
    /// [`MissionStartResponse`].
    Start {
        #[serde(default)]
        work: MissionWork,
        profile_id: String,
        prompt: String,
        goal: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        effort: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        own_worktree: Option<bool>,
        /// The person's own message this goes back to.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        said: Option<String>,
        /// Files of the person's message that go with it.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        files: Vec<ProductInboundAttachment>,
    },
    /// [`Opened`]: a profile for something none of them is for.
    Open(NewArea),
    /// [`Closed`]: a profile is deleted. Its projects and files are kept.
    Close { profile_id: String },
    /// [`Moved`]: a profile goes to the Games view, or back.
    Move { profile_id: String, to_games: bool },
    /// What the person wants kept, or no longer.
    Keep(MissionKeepRequest),
    /// [`Told`].
    Tell {
        project: String,
        message: String,
        /// Once its running turn is over, instead of into it.
        #[serde(default)]
        after: bool,
        /// The person's own message this goes back to.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        said: Option<String>,
        /// Files of the person's message that go with it.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        files: Vec<ProductInboundAttachment>,
    },
    /// [`Stopped`].
    Stop { project: String },
    /// [`Tidied`].
    Tidy(Tidy),
    /// The routines of this computer (`super::routines`).
    Routines,
    /// One change to a routine (`super::routines`).
    Routine(super::routines::RoutineChange),
    /// [`super::care::Decided`]: a computer she does not run on asks her
    /// about a project there that she looks after. The one request that goes
    /// to her instead of coming from her.
    Decide { prompt: String },
    /// What the person said holds, from the computer she runs on.
    Rules { rules: Vec<RuleRecord> },
    /// ZLO's settings here, read: the arguments of `list` or `get`.
    Settings { query: Value },
    /// One setting, changed.
    Set { key: String, value: Value },
    /// [`super::app::Done`]: what ZLO can do besides its settings.
    App { deed: Deed },
    /// Show something on the person's screen from this computer's map.
    Present { directive: MissionPresentDirective },
}

impl NovaOp {
    /// Whether it names a file by where it lies on a disk.
    fn names_a_path(&self) -> bool {
        match self {
            Self::Start { files, .. } | Self::Tell { files, .. } => {
                files.iter().any(|file| file.path.is_some())
            }
            _ => false,
        }
    }

    /// Reading, showing and proposing: what a run the person did not start
    /// may do. (An unattended start only proposes, `Desk::start`.)
    fn is_open_to_all(&self) -> bool {
        match self {
            Self::State
            | Self::Locate { .. }
            | Self::Project { .. }
            | Self::Change { .. }
            | Self::Search(_)
            | Self::Reach { .. }
            | Self::Routines
            | Self::Decide { .. }
            | Self::Rules { .. }
            | Self::Settings { .. }
            | Self::Start { .. } => true,
            Self::App { deed } => deed.only_looks(),
            // Words kept for later are words sent, and a start is a start. A
            // document or a change opens when the person asks to see it, and a
            // side chat when they ask something.
            Self::Present { directive } => !matches!(
                directive.action,
                MissionPresentAction::HoldWords
                    | MissionPresentAction::HoldStart
                    | MissionPresentAction::OpenFile
                    | MissionPresentAction::OpenChange
                    | MissionPresentAction::OpenSideChat
                    | MissionPresentAction::OpenSettings
            ),
            Self::Set { .. }
            | Self::Open(_)
            | Self::Close { .. }
            | Self::Move { .. }
            | Self::Keep(_)
            | Self::Tell { .. }
            | Self::Stop { .. }
            | Self::Tidy(_)
            | Self::Routine(_) => false,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(super) struct Search {
    #[serde(default)]
    pub query: Option<String>,
    #[serde(default)]
    pub profile_id: Option<String>,
    /// Only work active since then (unix ms).
    #[serde(default)]
    pub since: Option<Millis>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum TidyAction {
    MarkRead,
    PutAway,
    BringBack,
    Keep,
    Unkeep,
    /// Nova sees it through from now on ([`super::care`]).
    LookAfter,
    LeaveToPerson,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum TidyAll {
    Read,
    Finished,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Tidy {
    pub action: TidyAction,
    #[serde(default)]
    pub projects: Vec<String>,
    #[serde(default)]
    pub all: Option<TidyAll>,
    /// With `all`: only this profile.
    #[serde(default)]
    pub profile_id: Option<String>,
}

/// One computer's map with what Nova needs beside it.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(super) struct NovaState {
    /// Private profiles hold no words ([`strip_private`]).
    pub map: MissionMap,
    /// Per profile: what it is for, from its `about` or its soul.
    #[serde(default)]
    pub purposes: std::collections::BTreeMap<String, String>,
    /// CPU in use, in percent.
    #[serde(default)]
    pub load: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capacity: Option<ironclaw_orchestrator::placement::GardenCapacity>,
    /// Projects over whose branch is not in main yet; `None` when that could
    /// not be read, or an older ZLO does not say.
    #[serde(default)]
    pub unmerged: Option<Vec<Unmerged>>,
    /// What the person said holds, for the other computer to keep to as
    /// well ([`super::kept::look_around`]). No page shows it to Nova.
    #[serde(default)]
    pub rules: Vec<RuleRecord>,
}

/// A project whose own branch has commits that are not in main.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Unmerged {
    pub thread_id: String,
    pub profile_id: String,
    pub title: String,
    pub branch: String,
}

/// The branch a project works on in its own worktree, read as it is now.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct OwnBranch {
    pub name: String,
    /// It has commits that are not in main yet.
    pub unmerged: bool,
    /// Files changed and not committed.
    pub uncommitted: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Found {
    pub thread_id: String,
    pub profile_id: String,
    /// The project it belongs to (itself, unless it is a task).
    pub project_id: String,
    pub put_away: bool,
    /// Whether it can be asked in a side chat (a cloud's conversation cannot
    /// be branched). `None` from an engine too old to keep one to answering.
    #[serde(default)]
    pub side_chat: Option<bool>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(super) struct ProjectView {
    pub thread_id: String,
    pub profile_id: String,
    pub title: String,
    #[serde(default)]
    pub goal: Option<String>,
    /// Its place on the map; `None` when it is put away or a bare thread.
    #[serde(default)]
    pub project: Option<MapProject>,
    /// What it waits on the person for.
    #[serde(default)]
    pub waits: Vec<AttentionItem>,
    #[serde(default)]
    pub put_away_at: Option<Millis>,
    #[serde(default)]
    pub last_opened_at: Option<Millis>,
    #[serde(default)]
    pub last_active_at: Millis,
    #[serde(default)]
    pub outcome: Option<String>,
    /// The documents its last answer hands over.
    #[serde(default)]
    pub made: Vec<MadeFile>,
    #[serde(default)]
    pub branch: Option<OwnBranch>,
    /// What its last turn changed in the code it works on.
    #[serde(default)]
    pub changed: Option<CodeChange>,
    #[serde(default)]
    pub answer: Option<String>,
    #[serde(default)]
    pub truncated: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(super) struct SearchPage {
    #[serde(default)]
    pub rows: Vec<SearchRow>,
    /// How many matched, the shown ones included.
    #[serde(default)]
    pub total: usize,
    /// No row had every word: these have some of them.
    #[serde(default)]
    pub loose: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct SearchRow {
    pub thread_id: String,
    pub profile_id: String,
    pub title: String,
    #[serde(default)]
    pub outcome: Option<String>,
    #[serde(default)]
    pub made: Vec<MadeFile>,
    #[serde(default)]
    pub put_away_at: Option<Millis>,
    #[serde(default)]
    pub last_opened_at: Option<Millis>,
    pub last_active_at: Millis,
    /// It was made and has not run yet.
    #[serde(default)]
    pub never_ran: bool,
}

/// A profile the person needs for something new in their life.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct NewArea {
    pub name: String,
    /// What it is for, in a line of the person's words.
    pub about: String,
    /// Who the agent there is, and what holds for all its work.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub soul: Option<String>,
    /// Where its files are already, when the person said so.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    // What of its settings the person named; the rest is as in their other
    // profiles (`super::areas`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub section: Option<String>,
    /// The profile whose settings it gets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub like: Option<String>,
    /// An agent or a model, in their words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access: Option<ApprovalMode>,
}

/// A profile that was made, and how it is set up. An older ZLO says its id
/// alone.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Opened {
    pub profile_id: String,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub access: Option<ApprovalMode>,
    #[serde(default)]
    pub section: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Closed {
    pub name: String,
    /// Routines of it that ran until then.
    #[serde(default)]
    pub paused: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Moved {
    pub name: String,
    /// It was in the other garden until now.
    pub changed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Told {
    pub how: Delivered,
    /// They answered what the project asked the person. Not a way of its own
    /// in [`Delivered`]: an older ZLO on the other end could not read it.
    #[serde(default)]
    pub answered: bool,
    /// How many files went with them. An older ZLO, which passes files over,
    /// says none.
    #[serde(default)]
    pub files: usize,
}

/// What became of the words sent to a project.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Delivered {
    /// It was idle: a new turn runs them.
    Started,
    /// Part of its running turn.
    Steered,
    /// Waiting for its running turn to end.
    Queued,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Stopped {
    /// It, or a task of it, was working.
    pub was_working: bool,
    /// Read back after the stop.
    pub still_working: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(super) struct Tidied {
    /// Titles changed (a private profile's are counted, not named).
    pub titles: Vec<String>,
    pub unnamed: usize,
    /// Titles left out because they are working or wait for the person.
    #[serde(default)]
    pub left_out: Vec<String>,
}

impl Tidied {
    pub(super) fn count(&self) -> usize {
        self.titles.len() + self.unnamed
    }
}

/// This computer's Mission Control, for Nova here and on linked computers.
pub(super) struct Desk {
    pub engine: Weak<Engine>,
    pub handle: Arc<NovaSurfaceHandle>,
}

/// One request being carried out for `caller`.
pub(super) struct Call<'a> {
    pub engine: &'a Arc<Engine>,
    /// ZLO's own settings and controls; none where she acts by herself.
    pub handle: Option<&'a NovaSurfaceHandle>,
    pub surface: Arc<dyn ProductSurface>,
    pub caller: ProductSurfaceCaller,
    pub scope: ThreadScope,
    /// The run is not the person's own message.
    pub unattended: bool,
    /// Nova acts by herself on a project left to her ([`super::care`]).
    pub hers: bool,
}

pub(super) fn request(code: &'static str, message: impl Into<String>) -> OrchestratorError {
    OrchestratorError::request(code, message)
}

pub(super) fn wrong_effort() -> OrchestratorError {
    OrchestratorError::invalid(format!(
        "effort is {}, or left out; the levels below and above those are the person's to pick, \
         in the project itself",
        ironclaw_orchestrator::efforts::NOVA_EFFORTS.join(", ")
    ))
}

/// A product operation's refusal, in words Nova can pass on.
fn refused(what: &str, error: ProductSurfaceError) -> OrchestratorError {
    tracing::debug!(?error, what, "mission request refused");
    match error.status_code {
        404 => OrchestratorError::not_found("not_found", format!("{what}: it is not there.")),
        400..=499 => request("refused", format!("{what}: ZLO refused it.")),
        _ => request(
            "unavailable",
            format!("{what}: ZLO could not do it just now."),
        ),
    }
}

fn encode<T: Serialize>(value: T) -> Result<Value> {
    Ok(serde_json::to_value(value)?)
}

/// Whether `kind` waits for the person's own word (the rest are reports of
/// something that went wrong).
pub(super) fn is_gate(kind: AttentionKind) -> bool {
    !matches!(kind, AttentionKind::Broken | AttentionKind::CheckFailed)
}

pub(super) fn projects(map: &MissionMap) -> impl Iterator<Item = (&MapProfile, &MapProject)> {
    map.profiles.iter().flat_map(|profile| {
        profile
            .projects
            .iter()
            .chain(profile.parked_projects.iter())
            .map(move |project| (profile, project))
    })
}

#[async_trait]
impl MissionDesk for Desk {
    async fn briefing(&self, thread: &ThreadRecord, unattended: bool) -> Option<String> {
        let engine = self.engine.upgrade()?;
        super::digest::briefing(&engine, &self.handle, thread, unattended).await
    }

    async fn keep_promises(&self) {
        if let Some(engine) = self.engine.upgrade()
            && let Err(refusal) = super::promises::keep(&engine, &self.handle).await
        {
            tracing::debug!(why = %refusal.message, "what Nova owes not looked at");
        }
    }

    async fn look_around(&self) {
        if let Some(engine) = self.engine.upgrade() {
            super::kept::look_around(&engine, self.handle.memory()).await;
        }
    }

    async fn answer(&self, scope: &ThreadScope, unattended: bool, input: Value) -> Result<Value> {
        let op: NovaOp = serde_json::from_value(input).map_err(|error| {
            tracing::debug!(%error, "mission request from a linked computer not understood");
            request(
                "unknown_request",
                "This ZLO does not know that request yet.",
            )
        })?;
        // Another computer sends what is in a file, and never has one read here.
        if op.names_a_path() {
            return Err(request(
                "invalid_file",
                "Files from another computer come with their contents.",
            ));
        }
        // As the move's own route has it: no link takes projects away.
        if let NovaOp::App {
            deed: Deed::MoveProject { .. },
        } = op
        {
            return Err(request(
                "peer_refused",
                "A linked computer cannot move this one's projects.",
            ));
        }
        let engine = self
            .engine
            .upgrade()
            .ok_or_else(|| request("unavailable", "ZLO is shutting down."))?;
        let caller = ProductSurfaceCaller::new(
            scope.tenant_id.clone(),
            scope.user_id.clone(),
            scope.agent_id.clone(),
            scope.project_id.clone(),
        );
        Call::new(&engine, &self.handle, caller, unattended)?
            .run(op)
            .await
    }
}

impl<'a> Call<'a> {
    pub(super) fn new(
        engine: &'a Arc<Engine>,
        handle: &'a NovaSurfaceHandle,
        caller: ProductSurfaceCaller,
        unattended: bool,
    ) -> Result<Self> {
        let surface = handle
            .upgrade()
            .ok_or_else(|| request("unavailable", "Mission Control is not running yet."))?;
        Ok(Self {
            engine,
            handle: Some(handle),
            surface,
            scope: super::super::surface::scope_of(&caller),
            caller,
            unattended,
            hers: false,
        })
    }

    /// A new action's id; one of Nova's own is told by it.
    pub(super) fn action_id(&self) -> String {
        let id = uuid::Uuid::new_v4();
        match self.hers {
            true => format!("{}{id}", super::care::HER_ACTION),
            false => id.to_string(),
        }
    }

    pub(super) async fn run(&self, op: NovaOp) -> Result<Value> {
        if self.unattended && !op.is_open_to_all() {
            return Err(request(
                "not_the_persons_message",
                "Nothing was done: this message was not written by the person. Say what you \
                 would do and leave it to them.",
            ));
        }
        match op {
            NovaOp::State => encode(self.state().await?),
            NovaOp::Locate { project } => encode(self.locate(&project).await?),
            NovaOp::Project { project } => encode(self.project(&project).await?),
            NovaOp::Change { project } => encode(self.change(&project).await?),
            NovaOp::Search(search) => encode(self.search(search).await?),
            NovaOp::Reach { profile_ids } => encode(self.reach(&profile_ids).await?),
            NovaOp::Start {
                profile_id,
                prompt,
                goal,
                work,
                effort,
                own_worktree,
                said,
                files,
            } => {
                let hers = prompt.clone();
                let started = self
                    .start(MissionStartRequest {
                        work,
                        profile_id,
                        prompt,
                        goal: Some(goal),
                        effort,
                        own_worktree,
                        attachments: files,
                        ..Default::default()
                    })
                    .await?;
                if let Some(id) = started["thread_id"].as_str() {
                    self.passed_on(id, &hers, said.as_deref()).await;
                }
                Ok(started)
            }
            NovaOp::Open(area) => encode(self.open(area).await?),
            NovaOp::Close { profile_id } => encode(self.close(&profile_id).await?),
            NovaOp::Move {
                profile_id,
                to_games,
            } => encode(self.move_profile(&profile_id, to_games).await?),
            NovaOp::Keep(change) => {
                self.invoke("Keeping that", MISSION_KEEP_COMMAND_ID, change)
                    .await
            }
            NovaOp::Tell {
                project,
                message,
                after,
                said,
                files,
            } => {
                let (id, _) = self.resolve(&project).await?;
                self.passed_on(id.as_str(), &message, said.as_deref()).await;
                encode(self.tell(&project, message, after, files).await?)
            }
            NovaOp::Stop { project } => encode(self.stop(&project).await?),
            NovaOp::Tidy(tidy) => encode(self.tidy(tidy).await?),
            NovaOp::Routines => self.routines().await,
            NovaOp::Routine(change) => self.change_routine(change).await,
            NovaOp::Decide { prompt } => encode(self.decide(prompt).await?),
            NovaOp::Rules { rules } => {
                self.engine.store().merge_rules(rules).await?;
                encode(json!({}))
            }
            NovaOp::Settings { query } => self.read_settings(query).await,
            NovaOp::Set { key, value } => self.set_setting(key, value).await,
            NovaOp::App { deed } => encode(self.deed(deed).await?),
            NovaOp::Present { directive } => {
                self.invoke("Showing it", MISSION_PRESENT_COMMAND_ID, directive)
                    .await
            }
        }
    }

    /// Remember that `hers` is Nova's wording, and `theirs` what the person
    /// had said: who looks after the project, and memory, tell them apart.
    async fn passed_on(&self, thread: &str, hers: &str, theirs: Option<&str>) {
        let store = self.engine.store();
        let kept = async {
            let id = ThreadId::new(thread)?;
            store.nova_passed_on(&id, hers, theirs, now_ms()).await
        };
        if let Err(error) = kept.await {
            tracing::debug!(%error, "who worded a message not kept");
        }
    }

    /// One product operation, as the person.
    pub(super) async fn invoke(
        &self,
        what: &str,
        operation: &str,
        input: impl Serialize,
    ) -> Result<Value> {
        let operation_id = CapabilityId::new(operation)
            .map_err(|error| OrchestratorError::invalid(error.to_string()))?;
        let response = self
            .surface
            .invoke(
                self.caller.clone(),
                ProductSurfaceInvokeRequest {
                    operation_id,
                    input: serde_json::to_value(input)?,
                    activity_id: ActivityId::new(),
                },
            )
            .await
            .map_err(|error| refused(what, error))?;
        // The orchestrator's operations answer a correctable refusal as a
        // document.
        if response.output.get("ok") == Some(&Value::Bool(false)) {
            let why = response.output["message"].as_str().unwrap_or("refused");
            return Err(request("refused", format!("{what}: {why}")));
        }
        Ok(response.output)
    }

    pub(super) async fn query<T: DeserializeOwned>(&self, view: &str, input: Value) -> Result<T> {
        let page = self
            .surface
            // safety: ProductSurface::query is a read-only view fetch, not a DB transaction
            .query(
                self.caller.clone(),
                ProductSurfaceQueryRequest {
                    view_id: view.to_string(),
                    input,
                    cursor: None,
                    limit: None,
                },
            )
            .await
            .map_err(|error| refused("Reading Mission Control", error))?;
        let item = page.items.into_iter().next().unwrap_or(Value::Null);
        Ok(serde_json::from_value(item)?)
    }

    pub(super) fn owner(&self) -> ProfileOwner {
        ProfileOwner::from(&self.scope)
    }

    pub(super) async fn raw_map(&self) -> Result<MissionMap> {
        self.query(MISSION_MAP_VIEW_ID, json!({})).await
    }

    /// With what waits in the projects Nova looks after as well.
    pub(super) async fn whole_map(&self) -> Result<MissionMap> {
        self.query(MISSION_MAP_VIEW_ID, json!({"whole": true}))
            .await
    }
}

/// `project` is, or has a task that is, the thread `id`.
pub(super) fn holds(project: &MapProject, id: &str) -> bool {
    project.project_id == id || project.tasks.iter().any(|t| t.thread_id == id)
}

/// The profile a thread's work belongs to: its own, else the one of the
/// thread that handed it out.
pub(super) fn profile_of(threads: &[InboxThread], id: &ThreadId) -> String {
    let mut at = Some(id);
    // Bounded: a damaged tree must not hang a request.
    for _ in 0..8 {
        let Some(thread) = at.and_then(|id| threads.iter().find(|t| t.thread_id == *id)) else {
            break;
        };
        if let Some(profile) = &thread.profile_id {
            return profile.to_string();
        }
        at = thread.parent_thread_id.as_ref();
    }
    DEFAULT_PROFILE_ID.to_string()
}
