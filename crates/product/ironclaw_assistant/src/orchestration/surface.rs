//! `ProductSurface` decorator that routes threads through the orchestrator.
//!
//! - `thread.create` registers the new thread with the engine;
//! - `turn.submit` (a typed message) lifts the Stop hold, stamps user
//!   activity (which supersedes pending auto-resumes) and carries any pending
//!   next-message context;
//! - `run.cancel` (the Stop button) holds the thread and stops every
//!   delegated task beneath it before the run is cancelled;
//! - the `orchestrator.*` views and commands are answered here;
//! - a thread bound to another runtime (a profile on a CLI driver) has its
//!   submit, cancel and timeline answered by the engine, and its live stream
//!   and approval gates by the CLI bridge (`external.rs`).
//!
//! Everything else passes through untouched, so existing route shapes keep
//! working.

use std::sync::Arc;

use async_trait::async_trait;
use ironclaw_cli_providers::bridge::{CliBridge, GateAnswer, QuestionOutcome};
use ironclaw_cli_providers::session_import::SessionImporter;
use ironclaw_host_api::ids::ThreadId;
use ironclaw_orchestrator::engine::{CallContext, Engine};
use ironclaw_orchestrator::error::OrchestratorError;
use ironclaw_orchestrator::handoff::HANDOFF_SEP;
use ironclaw_orchestrator::model::{
    Author, QueueItemId, TaskId, ThreadRecord, ThreadScope, TransferDelivery,
};
use ironclaw_product_contracts::descriptors::EmptyProductCommandInput;
use ironclaw_product_contracts::device_roles::DEVICE_ROLES_VIEW_ID;
use ironclaw_product_contracts::inbound_requests::{
    AnchoredPart, ProductCancelRunRequest, ProductCreateThreadRequest, ProductGateResolution,
    ProductResolveGateRequest, ProductSubmitTurnRequest, anchored_parts,
};
use ironclaw_product_contracts::inbox::{
    INBOX_MUTATE_COMMAND_ID, INBOX_VIEW, InboxAction, InboxMutationRequest,
    THREAD_GOAL_SET_COMMAND_ID, THREAD_GOAL_VIEW, ThreadGoalSetRequest,
};
use ironclaw_product_contracts::nova_model::NOVA_MODEL_VIEW_ID;
// arch-exempt: large_file, OrchestratedProductSurface delegates mission logic to mission/ and only adds thin stream/notification hooks, plan #0000
use ironclaw_product_contracts::mission::*;
use ironclaw_product_contracts::orchestration::*;
use ironclaw_product_contracts::product_wire::RebornSubmitTurnResponse;
use ironclaw_product_contracts::profiles::*;
use ironclaw_product_contracts::surface::{
    ProductSurface, ProductSurfaceCaller, ProductSurfaceError, ProductSurfaceInvokeRequest,
    ProductSurfaceInvokeResponse, ProductSurfaceQueryPage, ProductSurfaceQueryRequest,
    ProductSurfaceStreamRequest, ProductSurfaceStreamResponse, ProductSurfaceValidationCode,
};
use ironclaw_product_contracts::thread_move::{
    THREAD_MOVE_DONE_COMMAND_ID, THREAD_MOVE_EXPORT_COMMAND_ID, THREAD_MOVE_IMPORT_COMMAND_ID,
};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use super::deciding::{Deciding, is_hers, resolved_by_person};
use super::external;
use super::inbox;
use super::parked;
use super::profiles::{self, ProfileHome};
use super::workspace::{self, NoWorkspaceFolders, WorkspaceFolders};
use crate::reborn_services::{
    CANCEL_RUN_COMMAND_ID, CREATE_THREAD_COMMAND_ID, RESOLVE_GATE_COMMAND_ID,
    SUBMIT_TURN_COMMAND_ID, THREAD_DELETE_CAPABILITY_ID, TIMELINE_VIEW,
};
use ironclaw_product_contracts::workspace_views::{
    PROJECT_FS_INDEX_VIEW, RebornProjectFsIndexRequest,
};

mod moves;
mod offload;
mod outgoing;
mod timeline;
mod uploads;

pub(in crate::orchestration) use moves::refusal;

use outgoing::Outgoing;

pub struct OrchestratedProductSurface {
    inner: Arc<dyn ProductSurface>,
    engine: Arc<Engine>,
    /// `None` when the process has no home folder: profile routes then fail.
    home: Option<ProfileHome>,
    /// Live turns and pending tool calls of CLI threads.
    // arch-exempt: optional_arc, deployments without CLI runtimes have no bridge, plan #25
    bridge: Option<Arc<CliBridge>>,
    /// Terminal session import; `None` when the process has no home folder
    /// (its routes then answer a correctable error).
    // arch-exempt: optional_arc, no HOME means nothing to import from, plan #session-import
    importer: Option<Arc<SessionImporter>>,
    /// Where each caller's `/workspace` lives on this disk, for workspace
    /// mentions; [`NoWorkspaceFolders`] until composition sets it.
    workspace: Arc<dyn WorkspaceFolders>,
    /// The backend's triage sessions folder: a playbook link naming one of
    /// its sessions brings that session's files inline (`mentions`).
    triage_sessions: Option<std::path::PathBuf>,
    /// Caller-scoped inbox invalidation hints emitted on marks, goals,
    /// profile threads, and session imports.
    inbox_hints: Arc<crate::inbox_hints::InboxHintBus>,
    /// The computed inbox per caller, until a hint or a command stales it.
    inbox_cache: inbox::InboxReadModel,
    /// One side chat is looked for and made at a time, so a thread gets one.
    side_chat_gate: tokio::sync::Mutex<()>,
    /// Caller-scoped Mission Control hints and ephemeral live verbs.
    mission_hints: Arc<crate::mission_hints::MissionHintBus>,
    /// Optional kernel/product gate readers for `mission.attention`.
    mission_gates: super::mission::MissionGateSources,
}

impl OrchestratedProductSurface {
    pub fn new(
        inner: Arc<dyn ProductSurface>,
        engine: Arc<Engine>,
        bridge: Option<Arc<CliBridge>>,
    ) -> Self {
        Self {
            inner,
            engine,
            home: ProfileHome::from_env(),
            bridge,
            importer: SessionImporter::from_env().map(Arc::new),
            workspace: Arc::new(NoWorkspaceFolders),
            triage_sessions: None,
            inbox_hints: Arc::new(crate::inbox_hints::InboxHintBus::new()),
            inbox_cache: Default::default(),
            side_chat_gate: Default::default(),
            mission_hints: Arc::new(crate::mission_hints::MissionHintBus::new()),
            mission_gates: super::mission::MissionGateSources::default(),
        }
    }

    /// Read triage playbook links that name a session under `folder`.
    pub fn with_triage_sessions(mut self, folder: Option<std::path::PathBuf>) -> Self {
        self.triage_sessions = folder;
        self
    }

    /// Resolve `@`-mentions of `/workspace/...` under `workspace`'s folder.
    pub fn with_workspace_folders(mut self, workspace: Arc<dyn WorkspaceFolders>) -> Self {
        self.workspace = workspace;
        self
    }

    /// Share the runtime's [`crate::inbox_hints::InboxHintBus`] so inbox
    /// mutations and orchestrated thread actions wake live subscribers.
    pub fn with_inbox_hints(mut self, inbox_hints: Arc<crate::inbox_hints::InboxHintBus>) -> Self {
        self.inbox_hints = inbox_hints;
        self
    }

    /// Share the runtime's [`crate::mission_hints::MissionHintBus`].
    pub fn with_mission_hints(
        mut self,
        mission_hints: Arc<crate::mission_hints::MissionHintBus>,
    ) -> Self {
        self.mission_hints = mission_hints;
        self
    }

    /// Inject live native gate readers for `mission.attention`.
    pub fn with_mission_gate_sources(
        mut self,
        mission_gates: super::mission::MissionGateSources,
    ) -> Self {
        self.mission_gates = mission_gates;
        self
    }
}

/// Import from these folders instead of the process's home (tests).
#[cfg(test)]
pub(crate) fn set_importer(
    surface: &mut OrchestratedProductSurface,
    importer: Arc<SessionImporter>,
) {
    surface.importer = Some(importer);
}

fn to_json<T: serde::Serialize>(value: T) -> Result<Value, OrchestratorError> {
    Ok(serde_json::to_value(value)?)
}

/// Largest message, @-mention context included, sent to IronClaw's loop:
/// its submit validation caps message content at 64 KiB.
const MENTION_LOOP_LIMIT: usize = 64 * 1024;
/// The same for CLI engines, under T3 Code's 120 000-character prompt cap
/// with room for the attached-file lines added after it.
const MENTION_CLI_LIMIT: usize = 100_000;
/// The most a queued message is prepared to: the native loop's cap, so it
/// still goes out if the thread switches to IronClaw's loop while queued.
const QUEUED_CAP: usize = MENTION_LOOP_LIMIT;
/// Messages of a mentioned thread read for its digest.
const MENTION_THREAD_TIMELINE: u64 = 40;

/// Mentioned threads and profiles, read as the sender: the orchestrator's
/// record for the title and the scoped timeline view for its messages, so a
/// thread the caller does not own reads as missing; profiles from the
/// caller's own active ones.
struct CallerThreads<'a> {
    surface: &'a OrchestratedProductSurface,
    caller: &'a ProductSurfaceCaller,
    scope: &'a ThreadScope,
    /// The profile the sending thread runs on (`None`: the default one).
    current_profile: Option<&'a str>,
}

#[derive(serde::Deserialize, Default)]
#[serde(default)]
struct DigestPage {
    messages: Vec<DigestMessage>,
    summary_artifacts: Vec<DigestSummary>,
}

/// Timeline message kinds a digest keeps; CLI histories may carry others.
#[derive(serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum DigestKind {
    User,
    Assistant,
    #[serde(other)]
    Other,
}

#[derive(serde::Deserialize)]
struct DigestMessage {
    kind: DigestKind,
    #[serde(default)]
    content: Option<String>,
}

#[derive(serde::Deserialize)]
struct DigestSummary {
    content: String,
}

#[async_trait]
impl super::mentions::MentionLookups for CallerThreads<'_> {
    async fn digest(&self, thread_id: &str) -> Option<super::mentions::ThreadDigest> {
        let id = ThreadId::new(thread_id).ok()?;
        let title = match self.surface.engine.owned_thread(&id, self.scope).await {
            Ok(thread) => thread.title,
            Err(error) => {
                tracing::debug!(%error, "mentioned thread has no orchestrator record");
                None
            }
        };
        let request = ProductSurfaceQueryRequest {
            view_id: TIMELINE_VIEW.id.to_string(),
            input: serde_json::json!({
                "thread_id": id.as_str(),
                "limit": MENTION_THREAD_TIMELINE,
            }),
            cursor: None,
            limit: None,
        };
        let page = match self.surface.query(self.caller.clone(), request).await {
            Ok(page) => page,
            Err(error) => {
                tracing::debug!(?error, "mentioned thread is not readable by the caller");
                return None;
            }
        };
        let item = page.items.into_iter().next()?;
        let page: DigestPage = match serde_json::from_value(item) {
            Ok(page) => page,
            Err(error) => {
                tracing::debug!(%error, "mentioned thread timeline did not decode");
                return None;
            }
        };
        let messages = page
            .messages
            .into_iter()
            .filter_map(|m| {
                let who = match m.kind {
                    DigestKind::User => "User",
                    DigestKind::Assistant => "Assistant",
                    DigestKind::Other => return None,
                };
                m.content.filter(|c| !c.trim().is_empty()).map(|c| (who, c))
            })
            .collect();
        Some(super::mentions::ThreadDigest {
            title,
            summary: page.summary_artifacts.into_iter().last().map(|s| s.content),
            messages,
        })
    }

    async fn profile(&self, profile_id: &str) -> Option<super::mentions::ProfileDigest> {
        let id = ironclaw_orchestrator::profiles::parse_profile_slug(profile_id).ok()?;
        let owner = ironclaw_orchestrator::profiles::ProfileOwner::from(self.scope);
        let record = match self
            .surface
            .engine
            .store()
            .profile(&owner, &id, false)
            .await
        {
            Ok(Some(record)) => record,
            Ok(None) => return None,
            Err(error) => {
                tracing::debug!(%error, "mentioned profile could not be read");
                return None;
            }
        };
        let folder = match self.surface.home() {
            Ok(home) => home.folder(&record).to_string_lossy().into_owned(),
            Err(_) => record.settings.working_folder.clone().unwrap_or_default(),
        };
        let current = self.current_profile.unwrap_or(DEFAULT_PROFILE_ID);
        Some(super::mentions::ProfileDigest {
            display_name: record.settings.display_name,
            folder,
            soul: record.settings.soul,
            default_model: record.settings.default_model,
            is_current: record.profile_id.as_str() == current,
        })
    }
}

pub(crate) fn scope_of(caller: &ProductSurfaceCaller) -> ThreadScope {
    ThreadScope {
        tenant_id: caller.tenant_id.clone(),
        user_id: caller.user_id.clone(),
        agent_id: caller.agent_id.clone(),
        project_id: caller.project_id.clone(),
    }
}

pub(super) fn decode<T: DeserializeOwned>(input: Value) -> Result<T, ProductSurfaceError> {
    serde_json::from_value(input).map_err(|error| {
        tracing::debug!(%error, "orchestrator request rejected");
        ProductSurfaceError::validation("body", ProductSurfaceValidationCode::InvalidValue)
    })
}

/// Correctable failures are answered as the T3 error document; ownership
/// misses are 404; storage faults stay sanitized 5xx.
pub(super) fn answer(
    result: Result<Value, OrchestratorError>,
) -> Result<Value, ProductSurfaceError> {
    match result {
        Ok(value) => Ok(value),
        Err(error) if error.code().ends_with("not_found") => Err(ProductSurfaceError::not_found()),
        Err(error) if error.is_correctable() => Ok(error.to_tool_json()),
        Err(error) => Err(ProductSurfaceError::internal_from(error)),
    }
}

fn page(value: Value) -> ProductSurfaceQueryPage {
    ProductSurfaceQueryPage {
        items: vec![value],
        next_cursor: None,
    }
}

/// Orchestrator bookkeeping must never break the user's turn: log and go on.
fn soft(step: &str, result: Result<impl Sized, OrchestratorError>) {
    if let Err(error) = result {
        tracing::warn!(step, %error, "orchestrator bookkeeping failed");
    }
}

/// The thread's telemetry document; measurements stay `null` until reported.
async fn telemetry_view(
    engine: &Engine,
    thread: &ThreadRecord,
) -> Result<Value, OrchestratorError> {
    let latest = engine.store().telemetry(&thread.thread_id).await?;
    let (t, updated_at) = match latest {
        Some(r) => (r.telemetry, Some(r.updated_at)),
        None => (Default::default(), None),
    };
    let response = ThreadTelemetryResponse {
        thread_id: thread.thread_id.as_str().to_string(),
        runtime_id: thread.runtime_id.as_str().to_string(),
        provider: t.provider.clone().or_else(|| thread.provider.clone()),
        model: t.model.clone().or_else(|| thread.model.clone()),
        context_used: t.context_used,
        context_max: t.context_max,
        context_pct: t.context_pct(),
        tps: t.tps,
        cache_hit_rate: t.cache_hit_rate,
        updated_at,
    };
    Ok(serde_json::to_value(response)?)
}

impl OrchestratedProductSurface {
    /// Whether `caller` may read thread `id`: the same scoped timeline read
    /// the thread view answers with, so a thread of anyone else's reads as
    /// missing. Mentions expand only for a thread the sender owns.
    async fn caller_reads_thread(&self, caller: &ProductSurfaceCaller, id: &ThreadId) -> bool {
        let probe = ProductSurfaceQueryRequest {
            view_id: TIMELINE_VIEW.id.to_string(),
            input: serde_json::json!({"thread_id": id.as_str(), "limit": 1}),
            cursor: None,
            limit: None,
        };
        match self.query(caller.clone(), probe).await {
            Ok(_) => true,
            Err(error) => {
                tracing::debug!(?error, "mentions: sender cannot read the thread");
                false
            }
        }
    }

    /// The person resolved a gate of `thread`: a project Nova had given back
    /// to them goes on with her.
    async fn person_answered(&self, thread: Option<&ThreadId>) {
        if let Some(id) = thread {
            let now = ironclaw_orchestrator::model::now_ms();
            soft(
                "back to Nova",
                self.engine.store().care_answered(id, now).await,
            );
        }
    }

    /// The caller's thread, when it runs off IronClaw's loop.
    async fn external(&self, id: &ThreadId, scope: &ThreadScope) -> Option<ThreadRecord> {
        let thread = self.engine.external_thread(id).await.ok().flatten()?;
        self.engine.owned_thread(id, scope).await.ok()?;
        Some(thread)
    }

    /// A queued message from `typed` and `attachments`: the text the queue
    /// shows (typed words, then the landed files' lines) and, when it has
    /// @-mentions, the text it goes out as, prepared as a send prepares it
    /// with `roots` the sender grants.
    async fn queued_message(
        &self,
        caller: &ProductSurfaceCaller,
        thread: &ThreadRecord,
        scope: &ThreadScope,
        typed: String,
        attachments: Vec<ironclaw_product_contracts::inbound_requests::ProductInboundAttachment>,
        roots: &[String],
    ) -> Result<(String, Option<String>), ProductSurfaceError> {
        let cli = thread.runtime_id.as_str() != super::runtime::IRONCLAW_RUNTIME_ID;
        if self
            .engine
            .is_hosted(thread)
            .map_err(ProductSurfaceError::internal_from)?
            && (!attachments.is_empty() || typed.contains("[@"))
        {
            return Err(ProductSurfaceError::validation(
                "cloud_message",
                ProductSurfaceValidationCode::InvalidValue,
            ));
        }
        let prompt = if attachments.is_empty() {
            super::cli_attachments::Prompt {
                text: typed,
                ..Default::default()
            }
        } else {
            let mut body = ironclaw_product_contracts::inbound_requests::ProductSubmitTurnRequest {
                content: Some(typed.clone()),
                attachments,
                ..Default::default()
            };
            let uploaded = self
                .resolve_uploads(scope, &thread.thread_id, &mut body)
                .await?;
            let local = super::cli_attachments::take_local(&mut body, &uploaded).await?;
            let files = crate::DecodeInboundAttachments::decode_attachments(&body)?;
            let root = self
                .home()
                .map(|home| home.attachments())
                .map_err(ProductSurfaceError::internal_from)?;
            super::cli_attachments::prompt_with_files(
                &root,
                &thread.thread_id,
                &typed,
                files,
                local,
                QUEUED_CAP,
            )
            .await
            .map_err(ProductSurfaceError::internal_from)?
        };
        let shown = super::cli_attachments::join_tail(prompt.text.clone(), &prompt.tail);
        // A native thread's loop refuses a longer message; refused now, it
        // never blocks the queue later.
        if !cli && shown.len() > QUEUED_CAP {
            prompt.discard_files().await;
            return Err(ProductSurfaceError::validation(
                "text",
                ProductSurfaceValidationCode::TooLong,
            ));
        }
        let id = &thread.thread_id;
        let told =
            prompt.text.contains("[@") || self.project_named(id, &prompt.text, cli).await.is_some();
        if !told {
            return Ok((shown, None));
        }
        // As on a send: the sender's own scope reads the thread, or nothing
        // expands (`owned` checks the user, not the agent or project).
        let out = Outgoing {
            caller,
            scope,
            id: &thread.thread_id,
            roots,
            handoff: None,
        };
        let prepared = self.finish_message(&out, prompt, cli, QUEUED_CAP).await;
        Ok((shown, Some(prepared)))
    }

    async fn owned(
        &self,
        raw: &str,
        scope: &ThreadScope,
    ) -> Result<ThreadRecord, OrchestratorError> {
        let id = ThreadId::new(raw)?;
        self.engine.owned_thread(&id, scope).await
    }

    fn ctx(thread: &ThreadRecord, scope: &ThreadScope) -> CallContext {
        CallContext {
            thread_id: thread.thread_id.clone(),
            scope: scope.clone(),
            provider: thread.provider.clone(),
            model: thread.model.clone(),
            run_id: None,
            unattended: false,
        }
    }

    /// The task, when its parent thread belongs to the caller.
    async fn owned_task(
        &self,
        raw: &str,
        scope: &ThreadScope,
    ) -> Result<(TaskId, ThreadRecord), OrchestratorError> {
        let id = TaskId::new(raw)?;
        let task = self.engine.store().task(&id).await?.ok_or_else(|| {
            OrchestratorError::not_found("task_not_found", format!("No task {id}."))
        })?;
        let parent = self.engine.owned_thread(&task.parent_thread, scope).await?;
        Ok((id, parent))
    }

    async fn orchestrator_view(
        &self,
        view: &str,
        input: Value,
        scope: &ThreadScope,
    ) -> Result<Option<Value>, ProductSurfaceError> {
        let engine = &self.engine;
        let result = match view {
            v if v == ORCHESTRATOR_TASK_VIEW.id => {
                let req: OrchestratorTaskRequest = decode(input)?;
                answer(
                    async {
                        let (id, parent) = self.owned_task(&req.task_id, scope).await?;
                        engine.task_status(&Self::ctx(&parent, scope), &id).await
                    }
                    .await,
                )
            }
            v if v == ORCHESTRATOR_THREAD_TASKS_VIEW.id
                || v == ORCHESTRATOR_THREAD_QUEUE_VIEW.id
                || v == ORCHESTRATOR_THREAD_LINEAGE_VIEW.id
                || v == ORCHESTRATOR_THREAD_RUNS_VIEW.id =>
            {
                let req: OrchestratorThreadRequest = decode(input)?;
                answer(
                    async {
                        let thread = self.owned(&req.thread_id, scope).await?;
                        let id = &thread.thread_id;
                        match view {
                            v if v == ORCHESTRATOR_THREAD_TASKS_VIEW.id => {
                                engine.task_list(id).await
                            }
                            v if v == ORCHESTRATOR_THREAD_QUEUE_VIEW.id => {
                                engine.queue_list(id).await
                            }
                            v if v == ORCHESTRATOR_THREAD_LINEAGE_VIEW.id => {
                                engine.lineage(id).await
                            }
                            _ => engine.runs(&thread).await,
                        }
                    }
                    .await,
                )
            }
            v if v == ORCHESTRATOR_THREAD_ROUTE_VIEW.id => {
                let req: OrchestratorThreadRequest = decode(input)?;
                answer(
                    async {
                        let thread = self.owned(&req.thread_id, scope).await?;
                        engine.route_view(&thread).await
                    }
                    .await,
                )
            }
            v if v == ORCHESTRATOR_PROVIDERS_VIEW.id => answer(engine.providers_view(scope).await),
            v if super::cli_updates::is_view(v) => super::cli_updates::view(engine).await,
            v if super::schedules::is_view(v) => {
                super::schedules::view(engine, v, input, scope).await
            }
            v if v == ORCHESTRATOR_THREAD_TELEMETRY_VIEW.id => {
                let req: OrchestratorThreadRequest = decode(input)?;
                answer(
                    async {
                        let thread = self.owned(&req.thread_id, scope).await?;
                        telemetry_view(engine, &thread).await
                    }
                    .await,
                )
            }
            v if v == ORCHESTRATOR_THREAD_CONTEXT_VIEW.id => {
                let req: OrchestratorThreadRequest = decode(input)?;
                answer(
                    async {
                        let thread = self.owned(&req.thread_id, scope).await?;
                        to_json(engine.context_report(&thread).await?)
                    }
                    .await,
                )
            }
            v if v == PROFILES_CLOUD_VIEW.id => {
                answer(async { to_json(profiles::clouds(engine, scope).await?) }.await)
            }
            v if v == PROFILE_ICON_VIEW.id => answer(
                async {
                    let req: ProfileRequest = serde_json::from_value(input)?;
                    to_json(profiles::icon(engine, self.home()?, scope, &req.profile_id).await?)
                }
                .await,
            ),
            v if v == PROFILES_VIEW.id || v == PROFILE_VIEW.id => answer(
                async {
                    let home = self.home()?;
                    if v == PROFILES_VIEW.id {
                        to_json(profiles::list(engine, home, scope).await?)
                    } else {
                        let req: ProfileRequest = serde_json::from_value(input)?;
                        to_json(profiles::get(engine, home, scope, &req.profile_id).await?)
                    }
                }
                .await,
            ),
            _ => return Ok(None),
        };
        result.map(Some)
    }

    /// Serve from `home` instead of `$HOME` (profiles, landed attachments).
    pub fn with_home(mut self, home: ProfileHome) -> Self {
        self.home = Some(home);
        self
    }

    fn home(&self) -> Result<&ProfileHome, OrchestratorError> {
        self.home.as_ref().ok_or_else(|| {
            OrchestratorError::request("profiles_unavailable", "The backend has no home folder.")
        })
    }

    /// `profiles.thread_create`: a new thread that belongs to one profile.
    async fn create_profile_thread(
        &self,
        caller: ProductSurfaceCaller,
        request: ProductSurfaceInvokeRequest,
        scope: &ThreadScope,
    ) -> Result<Value, ProductSurfaceError> {
        let body: ProfileThreadCreateRequest = decode(request.input.clone())?;
        let profile = answer(
            profiles::require_active(&self.engine, scope, &body.profile_id)
                .await
                .and_then(|id| to_json(id.as_str())),
        )?;
        let Some(profile_id) = profile.as_str().map(str::to_string) else {
            return Ok(profile); // the correctable error document
        };
        let create = ProductCreateThreadRequest {
            client_action_id: body.client_action_id,
            requested_thread_id: None,
            project_id: caller.project_id.as_ref().map(|p| p.as_str().to_string()),
        };
        let input = serde_json::to_value(create).map_err(ProductSurfaceError::internal_from)?;
        let operation_id = ironclaw_host_api::ids::CapabilityId::new(CREATE_THREAD_COMMAND_ID)
            .map_err(ProductSurfaceError::internal_from)?;
        let response = self
            .inner
            .invoke(
                caller,
                ProductSurfaceInvokeRequest {
                    operation_id,
                    input,
                    activity_id: request.activity_id,
                },
            )
            .await?;
        let thread = response.output["thread"]["thread_id"]
            .as_str()
            .and_then(|raw| ThreadId::new(raw).ok())
            .ok_or_else(|| ProductSurfaceError::internal_from("create thread returned no id"))?;
        answer(
            async {
                let id = ironclaw_orchestrator::profiles::parse_profile_slug(&profile_id)?;
                self.engine.ensure_thread(&thread, scope, None).await?;
                self.engine.store().set_thread_profile(&thread, &id).await?;
                // A profile on a CLI provider runs its threads there. If the
                // profile's default provider is not authenticated on this
                // computer (e.g. a synced profile whose new thread is about to
                // be routed to an explicitly picked model), keep the thread
                // created and attached so `/route` can bind the picked engine
                // instead of failing creation and stranding an orphan thread.
                soft(
                    "bind default route",
                    profiles::bind_default_route(&self.engine, &thread).await,
                );
                to_json(ProfileThreadCreateResponse {
                    thread_id: thread.to_string(),
                    profile_id,
                })
            }
            .await,
        )
    }

    /// The side chat of a thread: the one last spoken in, else a new one.
    /// Several apps may put the first question at the same moment.
    async fn side_chat(
        &self,
        caller: &ProductSurfaceCaller,
        req: &OrchestratorForkRequest,
        scope: &ThreadScope,
    ) -> Result<Value, ProductSurfaceError> {
        let _one = self.side_chat_gate.lock().await;
        let (engine, home) = (&self.engine, self.home.as_ref());
        let (cache, hints) = (&self.inbox_cache, &self.inbox_hints);
        let list = inbox::list(engine, home, &self.inner, caller, cache, hints).await?;
        let kept = list
            .rows
            .iter()
            .filter(|row| row.side_chat_of.as_deref() == Some(req.thread_id.as_str()))
            .max_by_key(|row| row.last_activity_at);
        if let Some(chat) = kept {
            return Ok(serde_json::json!({
                "ok": true, "forkThreadId": chat.thread_id, "title": chat.title,
            }));
        }
        let made = answer(
            async {
                let source = self.owned(&req.thread_id, scope).await?;
                let ctx = Self::ctx(&source, scope);
                engine
                    .fork(
                        &ctx,
                        &source,
                        None,
                        req.title.as_deref(),
                        None,
                        Author::User,
                    )
                    .await
            }
            .await,
        )?;
        let Some(chat) = made["forkThreadId"].as_str() else {
            return Ok(made); // Refused: the answer says why.
        };
        // Before anything is said in it: the mark is what makes it answer and nothing else.
        let mark = InboxMutationRequest {
            thread_id: chat.to_string(),
            action: InboxAction::MarkSideChat,
            until: None,
            side_chat_of: Some(req.thread_id.clone()),
        };
        let marked = self
            .inbox_command(
                caller,
                INBOX_MUTATE_COMMAND_ID,
                serde_json::to_value(mark).map_err(ProductSurfaceError::internal_from)?,
            )
            .await?;
        // A mark that was refused is an answer too.
        Ok(match marked {
            Some(refused) if refused.get("error").is_some() => refused,
            _ => made,
        })
    }

    async fn orchestrator_command(
        &self,
        caller: &ProductSurfaceCaller,
        operation: &str,
        input: Value,
        scope: &ThreadScope,
    ) -> Result<Option<Value>, ProductSurfaceError> {
        let engine = &self.engine;
        let result = match operation {
            PROFILE_CREATE_COMMAND_ID | PROFILE_UPDATE_COMMAND_ID => {
                let req: ProfileWriteRequest = decode(input)?;
                let create = operation == PROFILE_CREATE_COMMAND_ID;
                answer(
                    async {
                        to_json(profiles::write(engine, self.home()?, scope, req, create).await?)
                    }
                    .await,
                )
            }
            PROFILE_DELETE_COMMAND_ID => {
                let req: ProfileRequest = decode(input)?;
                answer(
                    profiles::delete(engine, scope, &req.profile_id)
                        .await
                        .map(|()| serde_json::json!({"ok": true})),
                )
            }
            PROFILE_CLOUD_SET_COMMAND_ID => {
                let req: ProfileCloudSetRequest = decode(input)?;
                answer(async { to_json(profiles::set_cloud(engine, scope, req).await?) }.await)
            }
            PROFILE_IMPORT_HERMES_COMMAND_ID => {
                let _: EmptyProductCommandInput = decode(input)?;
                answer(
                    async { to_json(profiles::import_hermes(engine, self.home()?, scope).await?) }
                        .await,
                )
            }
            ORCHESTRATOR_SCHEDULE_MUTATE_COMMAND_ID => {
                super::schedules::mutate(engine, decode(input)?, scope).await
            }
            ORCHESTRATOR_PROVIDERS_RESCAN_COMMAND_ID => answer(
                async {
                    let report = engine.rediscover_runtimes().await;
                    let mut view = engine.providers_view(scope).await?;
                    if let Some(map) = view.as_object_mut() {
                        map.insert("added".into(), serde_json::json!(report.added));
                        map.insert(
                            "restartNeeded".into(),
                            serde_json::json!(report.restart_needed),
                        );
                    }
                    Ok(view)
                }
                .await,
            ),
            c if super::cli_updates::is_command(c) => {
                super::cli_updates::command(engine, c, input).await
            }
            ORCHESTRATOR_TASK_CANCEL_COMMAND_ID => {
                let req: OrchestratorTaskCancelRequest = decode(input)?;
                answer(
                    async {
                        let (id, parent) = self.owned_task(&req.task_id, scope).await?;
                        let reason = req.reason.as_deref().unwrap_or("cancelled by user");
                        engine
                            .cancel_task(&Self::ctx(&parent, scope), &id, reason)
                            .await
                    }
                    .await,
                )
            }
            ORCHESTRATOR_QUEUE_MUTATE_COMMAND_ID => {
                let mut req: OrchestratorQueueMutationRequest = decode(input)?;
                // A queued message is made ready now, as a send makes one:
                // its files land and the shown text names them, and the
                // text it goes out as has its @-mentions expanded inside
                // the folders the sender grants (`prepared`).
                let mut written: Option<(String, Option<String>)> = None;
                if matches!(req.action.as_str(), "add" | "edit") {
                    let thread = match self.owned(&req.thread_id, scope).await {
                        Ok(thread) => thread,
                        Err(error) => return answer(Err(error)).map(Some),
                    };
                    let attachments = std::mem::take(&mut req.attachments);
                    let roots = std::mem::take(&mut req.mention_roots);
                    let typed = req.text.as_deref().unwrap_or("").to_string();
                    written = Some(
                        self.queued_message(caller, &thread, scope, typed, attachments, &roots)
                            .await?,
                    );
                }
                answer(
                    async {
                        let thread = self.owned(&req.thread_id, scope).await?;
                        let id = &thread.thread_id;
                        let item = || -> Result<QueueItemId, OrchestratorError> {
                            QueueItemId::new(req.item_id.clone().unwrap_or_default())
                        };
                        let (text, prepared) = match &written {
                            Some((text, prepared)) => (text.as_str(), prepared.as_deref()),
                            None => ("", None),
                        };
                        match req.action.as_str() {
                            "add" => {
                                engine
                                    .queue_add_prepared(id, text, prepared, Author::User)
                                    .await
                            }
                            "edit" => engine.queue_edit(id, &item()?, text, prepared).await,
                            "promote" => {
                                engine
                                    .queue_promote(
                                        &thread,
                                        &item()?,
                                        ironclaw_orchestrator::runtime::SteerHow::Steer,
                                    )
                                    .await
                            }
                            "send_now" => engine.queue_send_now(&thread, &item()?).await,
                            "remove" => engine.queue_remove(id, &item()?).await,
                            "reorder" => {
                                let before =
                                    req.before_id.clone().map(QueueItemId::new).transpose()?;
                                engine.queue_reorder(id, &item()?, before.as_ref()).await
                            }
                            "clear" => engine.queue_clear(id).await,
                            "hold" => engine.queue_hold(id, true).await,
                            "release" => engine.queue_hold(id, false).await,
                            other => Err(OrchestratorError::invalid(format!(
                                "unknown queue action {other}"
                            ))),
                        }
                    }
                    .await,
                )
            }
            ORCHESTRATOR_ROUTE_COMMAND_ID => {
                let req: OrchestratorRouteRequest = decode(input)?;
                answer(
                    async {
                        // The engine's own settings: they belong to no thread.
                        if let Some(enabled) = req.own_worktrees {
                            return engine.set_own_worktrees(enabled).await;
                        }
                        if let Some(picker) = req.picker.clone() {
                            return engine.set_model_picker(picker).await;
                        }
                        if let Some(enabled) = req.idle_compact {
                            return engine.set_idle_compact(enabled).await;
                        }
                        let thread = self.owned(&req.thread_id, scope).await?;
                        let target = ironclaw_orchestrator::delegation::Target {
                            provider: req.provider.clone(),
                            model: req.model.clone(),
                            reasoning_effort: req.effort.clone(),
                            ..Default::default()
                        };
                        engine.set_route(&thread, &target).await
                    }
                    .await,
                )
            }
            ORCHESTRATOR_FORK_COMMAND_ID => {
                let req: OrchestratorForkRequest = decode(input)?;
                if req.side_chat {
                    return self.side_chat(caller, &req, scope).await.map(Some);
                }
                answer(
                    async {
                        let source = self.owned(&req.thread_id, scope).await?;
                        if req.summary {
                            return engine
                                .fork_from_summary(
                                    &Self::ctx(&source, scope),
                                    &source,
                                    req.title.as_deref(),
                                    Author::User,
                                )
                                .await;
                        }
                        let target = ironclaw_orchestrator::delegation::Target {
                            provider: req.provider.clone(),
                            model: req.model.clone(),
                            ..Default::default()
                        };
                        engine
                            .fork(
                                &Self::ctx(&source, scope),
                                &source,
                                req.run.map(|r| r as usize),
                                req.title.as_deref(),
                                Some(&target),
                                Author::User,
                            )
                            .await
                    }
                    .await,
                )
            }
            ORCHESTRATOR_MERGE_BACK_COMMAND_ID => {
                let req: OrchestratorMergeBackRequest = decode(input)?;
                answer(
                    async {
                        let fork = self.owned(&req.thread_id, scope).await?;
                        let target = req
                            .target_thread_id
                            .as_deref()
                            .map(ThreadId::new)
                            .transpose()?;
                        engine
                            .merge_back(
                                &Self::ctx(&fork, scope),
                                &fork,
                                target.as_ref(),
                                req.run.map(|r| r as usize),
                                // A person's merge starts nothing: the fork's
                                // work rides on their next message there.
                                Some(TransferDelivery::NextMessage),
                                Author::User,
                            )
                            .await
                    }
                    .await,
                )
            }
            ORCHESTRATOR_WORKTREE_COMMAND_ID => {
                let req: OrchestratorWorktreeRequest = decode(input)?;
                answer(
                    async {
                        use ironclaw_orchestrator::worktree::{MergeStrategy, OnConflict};
                        let thread = self.owned(&req.thread_id, scope).await?;
                        match req.action.as_str() {
                            "status" => engine.worktree_status(&thread).await,
                            "create" => {
                                let source = req
                                    .source_dir
                                    .as_deref()
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .map(std::path::PathBuf::from);
                                engine.start_worktree(&thread, source).await
                            }
                            "merge" => {
                                engine
                                    .merge_worktree(
                                        &thread,
                                        MergeStrategy::parse(req.strategy.as_deref())?,
                                        OnConflict::parse(req.on_conflict.as_deref())?,
                                        // A person's merge: no thread is mid-turn.
                                        None,
                                    )
                                    .await
                            }
                            "remove" => engine.remove_worktree(&thread).await,
                            // Remove it only when it holds no work.
                            "clean" => engine.clean_worktree(&thread).await,
                            other => Err(OrchestratorError::invalid(format!(
                                "unknown worktree action {other}"
                            ))),
                        }
                    }
                    .await,
                )
            }
            ORCHESTRATOR_OFFLOAD_COMMAND_ID => answer(self.offload(decode(input)?, scope).await),
            THREAD_MOVE_EXPORT_COMMAND_ID
            | THREAD_MOVE_IMPORT_COMMAND_ID
            | THREAD_MOVE_DONE_COMMAND_ID => {
                self.thread_move(caller, operation, input, scope).await
            }
            ORCHESTRATOR_THREAD_ACTION_COMMAND_ID => {
                let req: OrchestratorThreadActionRequest = decode(input)?;
                answer(
                    async {
                        let thread = self.owned(&req.thread_id, scope).await?;
                        to_json(engine.thread_action(&thread, req.action).await?)
                    }
                    .await,
                )
            }
            _ => return Ok(None),
        };
        result.map(Some)
    }
}

impl OrchestratedProductSurface {
    /// `inbox.list` and `goals.get` (they need the caller, not only its scope).
    async fn inbox_view(
        &self,
        caller: &ProductSurfaceCaller,
        view: &str,
        input: Value,
    ) -> Result<Option<Value>, ProductSurfaceError> {
        let engine = &self.engine;
        if let Some(result) =
            super::session_import::view(self.importer.as_ref(), engine, caller, view).await
        {
            return answer(result).map(Some);
        }
        Ok(Some(match view {
            v if v == INBOX_VIEW.id => {
                let (home, cache) = (self.home.as_ref(), &self.inbox_cache);
                let hints = &self.inbox_hints;
                to_json(inbox::list(engine, home, &self.inner, caller, cache, hints).await?)
                    .map_err(ProductSurfaceError::internal_from)?
            }
            v if v == THREAD_GOAL_VIEW.id => {
                let req: OrchestratorThreadRequest = decode(input)?;
                answer(
                    inbox::goal(engine, caller, &req.thread_id)
                        .await
                        .and_then(to_json),
                )?
            }
            v if v == MISSION_MAP_VIEW_ID
                || v == MISSION_ATTENTION_VIEW_ID
                || v == MISSION_LEDGER_VIEW_ID
                || v == DEVICE_ROLES_VIEW_ID
                || v == NOVA_MODEL_VIEW_ID
                || v == super::devices::NAMED_VIEW_ID =>
            {
                let out = super::mission::dispatch_query(
                    engine,
                    caller,
                    self.home.as_ref(),
                    &self.mission_gates,
                    &self.mission_hints,
                    v,
                    input,
                )
                .await?;
                match out {
                    Some(v) => v,
                    None => return Ok(None),
                }
            }
            _ => return Ok(None),
        }))
    }

    async fn inbox_command(
        &self,
        caller: &ProductSurfaceCaller,
        operation: &str,
        input: Value,
    ) -> Result<Option<Value>, ProductSurfaceError> {
        let engine = &self.engine;
        if let Some(result) = super::session_import::command(
            self.importer.as_ref(),
            engine,
            caller,
            operation,
            input.clone(),
        )
        .await
        {
            let value = answer(result)?;
            self.inbox_hints.notify_caller(caller, None);
            return Ok(Some(value));
        }
        Ok(Some(match operation {
            INBOX_MUTATE_COMMAND_ID => {
                let req: InboxMutationRequest = decode(input)?;
                let thread_id = req.thread_id.clone();
                let home = self.home.as_ref();
                let (cache, hints) = (&self.inbox_cache, &self.inbox_hints);
                let value = answer(
                    inbox::mutate(engine, home, &self.inner, caller, cache, hints, req)
                        .await?
                        .and_then(to_json),
                )?;
                self.inbox_hints
                    .notify_caller(caller, Some(thread_id.clone()));
                self.mission_hints.notify_caller(
                    caller,
                    MissionHintKind::Structure,
                    Some(thread_id),
                );
                value
            }
            THREAD_GOAL_SET_COMMAND_ID => {
                let req: ThreadGoalSetRequest = decode(input)?;
                let thread_id = req.thread_id.clone();
                let value = answer(inbox::set_goal(engine, caller, req).await.and_then(to_json))?;
                self.inbox_hints
                    .notify_caller(caller, Some(thread_id.clone()));
                self.mission_hints.notify_caller(
                    caller,
                    MissionHintKind::Structure,
                    Some(thread_id),
                );
                value
            }
            _ => {
                return super::mission::dispatch_command(
                    self,
                    engine,
                    caller,
                    &self.mission_gates,
                    &self.inbox_hints,
                    &self.mission_hints,
                    operation,
                    input,
                )
                .await;
            }
        }))
    }
}

#[async_trait]
impl ProductSurface for OrchestratedProductSurface {
    async fn invoke(
        &self,
        caller: ProductSurfaceCaller,
        mut request: ProductSurfaceInvokeRequest,
    ) -> Result<ProductSurfaceInvokeResponse, ProductSurfaceError> {
        let scope = scope_of(&caller);
        if request.operation_id.as_str()
            == ironclaw_attachments::transfer::ATTACHMENT_CHUNK_COMMAND.id
        {
            let ack = self.upload_chunk(&scope, decode(request.input)?).await?;
            return Ok(ProductSurfaceInvokeResponse {
                output: serde_json::to_value(ack).map_err(ProductSurfaceError::internal_from)?,
            });
        }
        // Any command may change what the caller's inbox shows.
        let _stale_inbox = self.inbox_cache.invalidate_when_done(&caller);
        let operation = request.operation_id.as_str().to_string();
        if let Some(output) = self
            .inbox_command(&caller, &operation, request.input.clone())
            .await?
        {
            return Ok(ProductSurfaceInvokeResponse { output });
        }
        if let Some(output) =
            super::repo_surface::command(&self.engine, &caller, &operation, request.input.clone())
                .await
        {
            let input = &request.input;
            if input.get("action").and_then(Value::as_str) == Some("undo_result") {
                // The garden says of a change that it was taken back.
                let thread = input.get("thread_id").and_then(Value::as_str);
                let thread = thread.map(str::to_string);
                self.mission_hints
                    .notify_caller(&caller, MissionHintKind::Outcome, thread);
            }
            return Ok(ProductSurfaceInvokeResponse { output: output? });
        }
        if let Some(output) = self
            .orchestrator_command(&caller, &operation, request.input.clone(), &scope)
            .await?
        {
            // The garden has a planet for each: it shows the change at once,
            // whoever made it.
            if [
                PROFILE_CREATE_COMMAND_ID,
                PROFILE_UPDATE_COMMAND_ID,
                PROFILE_DELETE_COMMAND_ID,
            ]
            .contains(&operation.as_str())
            {
                self.inbox_hints.notify_caller(&caller, None);
                self.mission_hints
                    .notify_caller(&caller, MissionHintKind::Structure, None);
            }
            return Ok(ProductSurfaceInvokeResponse { output });
        }
        if operation == crate::reborn_services::PROJECT_FS_READ_COMMAND_ID {
            let wanted = decode(request.input.clone())?;
            if let Some(file) =
                super::made::read(&self.engine, &*self.workspace, &scope, &wanted).await?
            {
                let output =
                    serde_json::to_value(file).map_err(ProductSurfaceError::internal_from)?;
                return Ok(ProductSurfaceInvokeResponse { output });
            }
        }
        // A moved thread is closed to a retry of one of its runs too.
        if operation == crate::reborn_services::RETRY_RUN_COMMAND_ID
            && let Some(id) = request
                .input
                .get("thread_id")
                .and_then(Value::as_str)
                .and_then(|raw| ThreadId::new(raw).ok())
        {
            self.engine
                .refuse_moved(&id)
                .await
                .map_err(moves::refusal)?;
        }
        match operation.as_str() {
            PROFILE_THREAD_CREATE_COMMAND_ID => {
                let output = self.create_profile_thread(caller, request, &scope).await?;
                Ok(ProductSurfaceInvokeResponse { output })
            }
            SUBMIT_TURN_COMMAND_ID => {
                if let Ok(mut body) =
                    serde_json::from_value::<ProductSubmitTurnRequest>(request.input.clone())
                    && let Some(id) = body
                        .thread_id
                        .as_deref()
                        .and_then(|raw| ThreadId::new(raw).ok())
                {
                    // A moved thread is closed: refused before anything here
                    // changes (a pending handoff stays pending).
                    self.engine
                        .refuse_moved(&id)
                        .await
                        .map_err(moves::refusal)?;
                    soft("Nova's one chat", self.engine.person_spoke_on(&id).await);
                    let uploaded = self.resolve_uploads(&scope, &id, &mut body).await?;
                    soft(
                        "register thread",
                        self.engine.ensure_thread(&id, &scope, None).await,
                    );
                    // A thread that never got its profile's route (created
                    // before routes were bound on create, or while its CLI
                    // was not ready) takes it before its first turn; the
                    // runtime below is read after this.
                    soft(
                        "bind default route",
                        profiles::bind_default_route(&self.engine, &id).await,
                    );
                    if !is_hers(body.client_action_id.as_deref()) {
                        super::nova_tools::care::person_wrote(&self.engine, &scope, &id).await;
                    }
                    soft("user prompt", self.engine.on_user_prompt(&id).await);
                    if let Some(words) = body.content.as_deref() {
                        soft(
                            "first name",
                            super::inbox::name_from_first_words(&self.engine, &scope, &id, words)
                                .await,
                        );
                    }
                    // A worktree made before this first message waits on a
                    // placeholder branch; it is named from the message
                    // while the turn runs.
                    if let Some(text) = body.content.as_deref() {
                        super::branch_names::name_soon(
                            &self.engine,
                            &self.inner,
                            &self.inbox_hints,
                            &caller,
                            &id,
                            text,
                        );
                    }
                    let mut changed = false;
                    let roots = std::mem::take(&mut body.mention_roots);
                    changed |= !roots.is_empty();
                    // Resolve ownership before consuming a handoff or reading
                    // files. A cloud turn only takes the actual message.
                    let thread = match self.engine.owned_thread(&id, &scope).await {
                        Ok(thread) => Some(thread),
                        // Not this person's here: nothing of it is used, and
                        // the surface below answers with its own check.
                        Err(error) if error.code() == "thread_not_found" => None,
                        Err(error) => return Err(ProductSurfaceError::internal_from(error)),
                    };
                    let hosted = match &thread {
                        Some(thread) => self
                            .engine
                            .is_hosted(thread)
                            .map_err(ProductSurfaceError::internal_from)?,
                        None => false,
                    };
                    if hosted
                        && (!body.attachments.is_empty()
                            || body.content.as_deref().is_some_and(|t| t.contains("[@")))
                    {
                        return Err(ProductSurfaceError::validation(
                            "cloud_message",
                            ProductSurfaceValidationCode::InvalidValue,
                        ));
                    }
                    let handoff = if hosted || thread.is_none() {
                        None
                    } else {
                        match self.engine.take_next_message_context(&id).await {
                            Ok(context) => context,
                            Err(error) => {
                                soft("next-message context", Err::<(), _>(error));
                                None
                            }
                        }
                    };
                    // A message without a model runs on the thread's pick
                    // (`/route`), else on its profile's default; the thread's
                    // effort pick rides along on IronClaw's loop.
                    let unpicked = body
                        .model
                        .as_deref()
                        .is_none_or(|m| m.trim().is_empty() || m == "default");
                    if unpicked && let Some(thread) = &thread {
                        let mut model = thread.model.clone();
                        let mut provider = thread.provider.clone();
                        if model.is_none() {
                            match profiles::default_model(&self.engine, &id).await {
                                Ok(Some((p, m))) => {
                                    provider = p;
                                    model = Some(m);
                                }
                                Ok(None) => {}
                                Err(error) => soft("profile default model", Err::<(), _>(error)),
                            }
                        }
                        let mut on = thread.clone();
                        (on.provider, on.model) = (provider.clone(), model.clone());
                        let effort = match self.engine.turn_effort(&on).await {
                            Ok(effort) => effort,
                            Err(error) => {
                                soft("thread effort", Err::<(), _>(error));
                                None
                            }
                        };
                        let model = super::runtime::native_turn_model_on(
                            thread,
                            provider.as_deref(),
                            model,
                            effort.as_deref(),
                        );
                        if model.is_some() {
                            body.model = model;
                            changed = true;
                        }
                    }
                    let local = super::cli_attachments::take_local(&mut body, &uploaded).await?;
                    let root = || {
                        self.home()
                            .map(|home| home.attachments())
                            .map_err(ProductSurfaceError::internal_from)
                    };
                    // Files resolve first, so @-mention context is sized with
                    // room for their lines; then the handoff goes in front.
                    // What the runtime's cap leaves once the handoff is in
                    // front: the files' window text is sized to it.
                    let room = |cli: bool| {
                        outgoing::cap(cli).saturating_sub(
                            handoff.as_ref().map_or(0, |c| c.len() + HANDOFF_SEP.len()),
                        )
                    };
                    let outgoing = Outgoing {
                        caller: &caller,
                        scope: &scope,
                        id: &id,
                        roots: &roots,
                        handoff: handoff.as_deref(),
                    };
                    let external = if hosted {
                        thread
                    } else {
                        self.external(&id, &scope).await
                    };
                    if let Some(thread) = external {
                        // CLI engines take text: files land on disk and the
                        // prompt names their paths (T3 Code's model).
                        let files = crate::DecodeInboundAttachments::decode_attachments(&body)?;
                        let said = body.content.clone().unwrap_or_default();
                        let mut prompt = super::cli_attachments::Prompt {
                            text: body.content.unwrap_or_default(),
                            ..Default::default()
                        };
                        if !files.is_empty() || !local.is_empty() {
                            prompt = super::cli_attachments::prompt_with_files(
                                &root()?,
                                &id,
                                &prompt.text,
                                files,
                                local,
                                room(true),
                            )
                            .await
                            .map_err(ProductSurfaceError::internal_from)?;
                        }
                        let text = self
                            .finish_message(&outgoing, prompt, true, outgoing::cap(true))
                            .await;
                        // A retried submit answers what the first one did.
                        let turn = self
                            .engine
                            .user_turn_once(&thread, &text, body.client_action_id.as_deref())
                            .await
                            .map_err(ProductSurfaceError::internal_from)?;
                        // Their words are the answer to what it still asks.
                        if let Some(bridge) = &self.bridge {
                            let said = QuestionOutcome::Replied(said);
                            parked::over(self.engine.store(), bridge, &id, &said).await;
                        }
                        let output = external::submit_response(&id, turn)
                            .ok_or_else(|| ProductSurfaceError::internal_from("submit ref"))?;
                        return Ok(ProductSurfaceInvokeResponse {
                            output: serde_json::to_value(output)
                                .map_err(ProductSurfaceError::internal_from)?,
                        });
                    }
                    let anchored = body.content.as_deref().is_some_and(|text| {
                        anchored_parts(text)
                            .iter()
                            .any(|part| matches!(part, AnchoredPart::Attachment(_)))
                    });
                    let mut tail = String::new();
                    if !local.is_empty() || anchored {
                        let root = if local.is_empty() {
                            None
                        } else {
                            Some(root()?)
                        };
                        tail = super::cli_attachments::resolve_for_loop(
                            root.as_deref(),
                            &id,
                            &mut body,
                            local,
                            room(false),
                        )
                        .await
                        .map_err(ProductSurfaceError::internal_from)?;
                        changed = true;
                    }
                    let typed = body.content.take();
                    if typed.is_some() || handoff.is_some() {
                        let prompt = super::cli_attachments::Prompt {
                            text: typed.clone().unwrap_or_default(),
                            tail,
                            ..Default::default()
                        };
                        let finished = self
                            .finish_message(&outgoing, prompt, false, outgoing::cap(false))
                            .await;
                        changed |= typed.as_deref() != Some(finished.as_str());
                        body.content = Some(finished);
                    }
                    if changed && let Ok(input) = serde_json::to_value(&body) {
                        request.input = input;
                    }
                    let response = self.inner.invoke(caller, request).await?;
                    // Taken (not a replay or a refusal): a settled or
                    // snoozed thread comes back.
                    if matches!(
                        RebornSubmitTurnResponse::deserialize(&response.output),
                        Ok(RebornSubmitTurnResponse::Submitted { .. }
                            | RebornSubmitTurnResponse::DeferredBusy { .. })
                    ) {
                        soft("unpark", self.engine.on_user_turn_accepted(&id).await);
                    }
                    return Ok(response);
                }
                self.inner.invoke(caller, request).await
            }
            THREAD_DELETE_CAPABILITY_ID => {
                // End a CLI thread's background work (idle compaction) and
                // remove its worktree when that holds no work.
                if let Some(id) = request
                    .input
                    .get("thread_id")
                    .and_then(Value::as_str)
                    .and_then(|raw| ThreadId::new(raw).ok())
                    && let Ok(owned) = self.engine.owned_thread(&id, &scope).await
                {
                    if let Some(thread) = self.external(&id, &scope).await {
                        soft("delete cleanup", self.engine.forget_external(&thread).await);
                    }
                    let cleaned = self.engine.clean_worktree(&owned).await;
                    soft("worktree delete cleanup", cleaned);
                }
                self.inner.invoke(caller, request).await
            }
            CANCEL_RUN_COMMAND_ID => {
                if let Ok(body) =
                    serde_json::from_value::<ProductCancelRunRequest>(request.input.clone())
                    && let Some(id) = body
                        .thread_id
                        .as_deref()
                        .and_then(|raw| ThreadId::new(raw).ok())
                    && self.engine.owned_thread(&id, &scope).await.is_ok()
                {
                    if let Some(thread) = self.external(&id, &scope).await {
                        self.engine
                            .user_stop_external(&thread)
                            .await
                            .map_err(ProductSurfaceError::internal_from)?;
                        let run = body.run_id.as_deref().unwrap_or_default();
                        return Ok(ProductSurfaceInvokeResponse {
                            output: serde_json::to_value(external::cancel_response(run))
                                .map_err(ProductSurfaceError::internal_from)?,
                        });
                    }
                    soft("user stop", self.engine.on_user_stop(&id).await);
                }
                self.inner.invoke(caller, request).await
            }
            RESOLVE_GATE_COMMAND_ID => {
                let bridge = self.bridge.as_deref();
                let deciding = Deciding::of(
                    self.engine.store(),
                    bridge,
                    &self.mission_gates,
                    &request.input,
                )
                .await;
                let resolved = resolved_by_person(&request.input);
                if let Some(bridge) = &self.bridge
                    && let Ok(body) =
                        serde_json::from_value::<ProductResolveGateRequest>(request.input.clone())
                    && let Some(id) = body
                        .thread_id
                        .as_deref()
                        .and_then(|raw| ThreadId::new(raw).ok())
                    && let Some(thread) = self.external(&id, &scope).await
                {
                    let gate_ref = body.gate_ref.as_deref().unwrap_or_default();
                    // A question gate takes answers ("answered") or a dismissal.
                    let answer = if gate_ref
                        .starts_with(ironclaw_host_api::agent_plan::QUESTION_GATE_REF_PREFIX)
                    {
                        match body.resolution.as_deref() {
                            Some("answered") => external::CliGateAnswer::Question(body.answer),
                            // A yes to a question answers nothing: taken for
                            // a dismissal, the agent went on without one.
                            Some("approved") => {
                                return Err(ProductSurfaceError::validation(
                                    "resolution",
                                    ProductSurfaceValidationCode::InvalidValue,
                                ));
                            }
                            _ => external::CliGateAnswer::Question(None),
                        }
                    } else {
                        // The same ingress validation as a native gate: feedback
                        // is bounded, and refused on anything but a decline.
                        external::CliGateAnswer::Approval(
                            match crate::product_surface_inbound::parse_gate_resolution(
                                body.resolution.clone(),
                                body.always,
                                body.credential_ref.clone(),
                                body.feedback.clone(),
                            )? {
                                ProductGateResolution::Approved { .. } => GateAnswer::Approve,
                                ProductGateResolution::Declined { feedback } => {
                                    GateAnswer::Decline { feedback }
                                }
                                // A CLI tool call has no credential to provide;
                                // anything but an approval declines it.
                                ProductGateResolution::CredentialProvided { .. } => {
                                    GateAnswer::Decline { feedback: None }
                                }
                            },
                        )
                    };
                    let run = body.run_id.as_deref().unwrap_or_default();
                    let parked = match &answer {
                        external::CliGateAnswer::Question(said) => {
                            let said = said.clone();
                            parked::answer(&self.engine, bridge, &thread, gate_ref, said).await?
                        }
                        external::CliGateAnswer::Approval(_) => false,
                    };
                    let response = if parked {
                        external::resumed(run)
                    } else {
                        external::resolve_gate(bridge, &id, run, gate_ref, answer)?
                    };
                    soft("keep decision", deciding.keep(self.engine.store()).await);
                    self.person_answered(resolved.as_ref()).await;
                    self.mission_hints.notify_caller(
                        &caller,
                        MissionHintKind::Attention,
                        Some(id.to_string()),
                    );
                    return Ok(ProductSurfaceInvokeResponse {
                        output: serde_json::to_value(response)
                            .map_err(ProductSurfaceError::internal_from)?,
                    });
                }
                let res = self.inner.invoke(caller.clone(), request).await?;
                soft("keep decision", deciding.keep(self.engine.store()).await);
                self.person_answered(resolved.as_ref()).await;
                self.mission_hints
                    .notify_caller(&caller, MissionHintKind::Attention, None);
                Ok(res)
            }
            CREATE_THREAD_COMMAND_ID => {
                let response = self.inner.invoke(caller, request).await?;
                if let Some(id) = response.output["thread"]["thread_id"]
                    .as_str()
                    .and_then(|raw| ThreadId::new(raw).ok())
                {
                    // A thread created with no route starts on the person's
                    // default profile's provider and model — the pick the
                    // new-thread screen shows — not on IronClaw's loop with
                    // that profile's provider name riding along (a CLI
                    // runtime id there is no LLM provider). A failed bind
                    // leaves the thread on the loop; a run then fails fast
                    // with "no model is configured" rather than retrying.
                    let registered = self.engine.ensure_thread(&id, &scope, None).await;
                    let bound = registered.is_ok();
                    soft("register thread", registered);
                    if bound {
                        soft(
                            "bind default route",
                            profiles::bind_default_route(&self.engine, &id).await,
                        );
                    }
                }
                Ok(response)
            }
            _ => self.inner.invoke(caller, request).await,
        }
    }

    async fn query(
        &self,
        caller: ProductSurfaceCaller,
        request: ProductSurfaceQueryRequest,
    ) -> Result<ProductSurfaceQueryPage, ProductSurfaceError> {
        let scope = scope_of(&caller);
        if request.view_id == PROJECT_FS_INDEX_VIEW.id {
            let selector: RebornProjectFsIndexRequest = serde_json::from_value(request.input)
                .map_err(|error| {
                    tracing::debug!(%error, "workspace index request rejected");
                    ProductSurfaceError::validation(
                        "body",
                        ProductSurfaceValidationCode::InvalidValue,
                    )
                })?;
            let index = workspace::file_index(
                self.inner.as_ref(),
                &caller,
                selector,
                workspace::IndexLimits::default(),
            )
            .await?;
            return Ok(page(
                serde_json::to_value(index).map_err(ProductSurfaceError::internal_from)?,
            ));
        }
        if let Some(value) = self
            .inbox_view(&caller, &request.view_id, request.input.clone())
            .await?
        {
            return Ok(page(value));
        }
        if let Some(value) = super::repo_surface::view(
            &self.engine,
            &caller,
            &request.view_id,
            request.input.clone(),
        )
        .await
        {
            return Ok(page(value?));
        }
        if let Some(value) = self
            .orchestrator_view(&request.view_id, request.input.clone(), &scope)
            .await?
        {
            return Ok(page(value));
        }
        if request.view_id == TIMELINE_VIEW.id {
            return self.timeline(caller, request, &scope).await;
        }
        self.inner.query(caller, request).await
    }

    async fn stream_events(
        &self,
        caller: ProductSurfaceCaller,
        request: ProductSurfaceStreamRequest,
    ) -> Result<ProductSurfaceStreamResponse, ProductSurfaceError> {
        if request.stream_id.as_deref() == Some(MISSION_EVENTS_STREAM_ID) {
            return Ok(ProductSurfaceStreamResponse {
                events: Vec::new(),
                next_cursor: None,
                subscription: Some(self.mission_hints.subscribe_for_caller(&caller)),
            });
        }
        if let Some(bridge) = &self.bridge
            && let Some(id) = request
                .stream_id
                .as_deref()
                .and_then(|raw| ThreadId::new(raw).ok())
            && self.external(&id, &scope_of(&caller)).await.is_some()
        {
            let store = self.engine.store().clone();
            return external::live_stream(store, Arc::clone(bridge), id).await;
        }
        self.inner.stream_events(caller, request).await
    }
}
