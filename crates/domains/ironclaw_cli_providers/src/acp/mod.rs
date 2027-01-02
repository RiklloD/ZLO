//! Coding agents that speak the Agent Client Protocol on stdio, on one
//! driver: OpenCode, Cursor, Copilot, Gemini CLI, Grok Build, Kimi
//! Code, Qwen Code and Kiro ([`agents::AGENTS`]). Antigravity keeps a driver
//! of its own for what only `agy` does.
//!
//! One agent process per turn: `initialize`, then the thread's session
//! resumed (`session/resume`, else `session/load`) or a new one, then
//! `session/prompt`. The thread's `native_session_id` is a key of ours;
//! `<state_dir>/sessions/<key>` holds the agent's own id, and the transcript
//! is IronClaw's journal.
//!
//! Tools fail closed: the client offers no file system or terminal, the
//! session is set to ask first where the agent has a setting for it, and
//! every `session/request_permission` is an IronClaw approval (Antigravity's
//! [`crate::antigravity::approve`]), a denial without a bridge.
//!
//! [`host`] is the process, [`open`] the session's opening, [`turn`] the
//! prompt; [`updates`], [`forms`], [`failure`] and [`wire`] are pure.
//!
//! Models are the agent's own, read from a session that is opened and closed
//! without a prompt. A message sent while a turn runs is queued.

pub mod agents;
mod closed;
mod compact;
mod failure;
mod forms;
mod host;
mod kimi;
mod open;
mod turn;
mod updates;
mod wire;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use ironclaw_host_api::ids::ThreadId;
use ironclaw_orchestrator::model::{RuntimeId, ThreadRecord, ThreadScope, now_ms};
use ironclaw_orchestrator::runtime::*;
use ironclaw_product_contracts::orchestration::{ThreadAction, ThreadActionOutcome};
use serde_json::{Value, json};
use tokio::sync::watch;

use crate::antigravity::context::{McpToken, mcp_server_name};
use crate::bridge::CliBridge;
use crate::context_meter::Notes;
use crate::journal;
use crate::rpc::{self, RpcClient, RpcError};
use crate::slot::{ReportGuard, Slots};
use agents::{AcpAgent, Reach};
use host::Host;
use turn::{Briefing, Levels, Noted, Turn, session_notes};
use wire::Session;

/// How long a model list is reused, and how long a failed read is.
const CATALOG_TTL: Duration = Duration::from_secs(600);
const CATALOG_RETRY: Duration = Duration::from_secs(60);
/// The whole model read; the picker waits for it when nothing is cached.
const PROBE_TIMEOUT: Duration = Duration::from_secs(15);
const CONFIG_TIMEOUT: Duration = Duration::from_secs(60);
/// A prompt runs as long as the agent works on it; Stop ends it sooner.
const PROMPT_TIMEOUT: Duration = Duration::from_secs(6 * 3600);
/// An agent that says nothing, runs nothing and asks nothing for this long
/// is stuck.
const QUIET_LIMIT: Duration = Duration::from_secs(30 * 60);

#[derive(Debug, Clone)]
pub struct AcpConfig {
    pub agent: AcpAgent,
    pub binary: PathBuf,
    /// Where a session works when the turn names no folder.
    pub work_dir: PathBuf,
    pub state_dir: PathBuf,
    /// Where attached files land; the only folder inline media is read from.
    pub attachments_root: Option<PathBuf>,
    /// Where the agent keeps its own files.
    pub home: PathBuf,
    /// How long a turn may stand still before it is ended.
    pub quiet_limit: Duration,
    /// Where Gemini CLI keeps an administrator's settings.
    pub system_settings: PathBuf,
}

impl AcpConfig {
    pub fn new(home: &Path, agent: AcpAgent, binary: PathBuf) -> Self {
        let state_dir = home.join(".ironclaw").join("acp").join(agent.id);
        Self {
            agent,
            binary,
            work_dir: state_dir.join("work"),
            state_dir,
            attachments_root: Some(home.join(".ironclaw").join("attachments")),
            home: home.to_path_buf(),
            quiet_limit: QUIET_LIMIT,
            system_settings: closed::gemini_system_settings(),
        }
    }

    /// The folder of `thread`'s own attachments.
    fn attached(&self, thread: &ThreadId) -> Option<PathBuf> {
        let name = thread.as_str();
        let plain = |c: char| c.is_ascii_alphanumeric() || c == '-';
        let root = self.attachments_root.as_ref()?;
        (!name.is_empty() && name.chars().all(plain)).then(|| root.join(name))
    }

    fn session_file(&self, key: &str) -> PathBuf {
        self.state_dir.join("sessions").join(key)
    }

    fn transcript(&self, key: &str) -> PathBuf {
        self.state_dir
            .join("transcripts")
            .join(format!("{key}.jsonl"))
    }
}

#[derive(Clone, Default)]
struct Catalog {
    until: Option<Instant>,
    signed_in: bool,
    models: Vec<String>,
    efforts: Vec<String>,
}

struct ActiveTurn {
    /// The agent's process group; a turn may have to start it again.
    pgid: Arc<AtomicI32>,
    session: SharedSession,
    /// Withdraws what waits for the person.
    stop: watch::Sender<bool>,
    done: watch::Receiver<bool>,
}

/// The live connection and the agent's session id, once it is open.
type SharedSession = Arc<Mutex<Option<(RpcClient, String)>>>;

pub struct AcpRuntime {
    id: RuntimeId,
    config: Arc<AcpConfig>,
    sink: Weak<dyn TurnEventSink>,
    // arch-exempt: optional_arc, a host without the gateway denies every permission, plan #25
    bridge: Option<Arc<CliBridge>>,
    active: Slots<ActiveTurn>,
    noted: Noted,
    levels: Levels,
    sent: Arc<crate::context_meter::SentContexts>,
    skills: Arc<crate::skill_listing::CliSkills>,
    /// ZLO's MCP server goes by an unguessable name, so a server configured
    /// elsewhere cannot pass for it.
    mcp_server: Arc<str>,
    catalog: tokio::sync::Mutex<Catalog>,
    /// Each thread's folder from its latest turn, for a restart.
    work_dirs: Mutex<HashMap<ThreadId, PathBuf>>,
    efforts: crate::last_effort::LastEfforts,
}

impl AcpRuntime {
    pub fn new(
        config: AcpConfig,
        sink: Weak<dyn TurnEventSink>,
        bridge: Option<Arc<CliBridge>>,
        skills: &crate::skill_listing::CliSkillUsage,
    ) -> Result<Self, ironclaw_orchestrator::error::OrchestratorError> {
        Ok(Self {
            id: RuntimeId::new(config.agent.id)?,
            skills: Arc::new(crate::skill_listing::CliSkills::new(
                skills.clone(),
                config.agent.id,
            )),
            config: Arc::new(config),
            sink,
            bridge,
            active: Slots::default(),
            noted: Noted::default(),
            levels: Levels::default(),
            sent: Arc::default(),
            mcp_server: mcp_server_name().into(),
            catalog: tokio::sync::Mutex::default(),
            work_dirs: Mutex::default(),
            efforts: Default::default(),
        })
    }

    fn work_dir(&self, thread: &ThreadId) -> PathBuf {
        self.last_work_dir(thread)
            .unwrap_or_else(|| self.config.work_dir.clone())
    }

    fn last_work_dir(&self, thread: &ThreadId) -> Option<PathBuf> {
        self.work_dirs
            .lock()
            .ok() // silent-ok: a poisoned map only follows a panic elsewhere; the shared folder is used
            .and_then(|dirs| dirs.get(thread).cloned())
    }

    /// The agent's session answer, from a session opened only to read it.
    async fn probe(&self) -> Result<Value, RpcError> {
        let started = async {
            tokio::fs::create_dir_all(&self.config.work_dir)
                .await
                .ok()?; // silent-ok: the spawn below fails on the missing folder
            Host::start(&self.config, &self.config.work_dir, &Reach::Folder)
                .inspect_err(|error| tracing::debug!(%error, "acp: model probe not started"))
                .ok() // silent-ok: logged; reported as closed
        };
        let mut host = started.await.ok_or(RpcError::Closed)?;
        let read = async {
            let mut session = Session::default();
            let params = open::initialize_params(false);
            let init = host
                .ask(&mut session, "initialize", params, PROBE_TIMEOUT)
                .await?;
            let base = json!({"cwd": self.config.work_dir});
            let agent = (&self.config.agent, &init);
            let setup = ("session/new", &base);
            session.setup =
                open::enter(&mut host, &mut session, agent, setup, &mut Vec::new()).await?;
            // Leave no empty session behind in the agent's own history.
            if init["agentCapabilities"]["sessionCapabilities"]["delete"].is_object() {
                let gone = json!({"sessionId": session.setup["sessionId"]});
                if let Err(error) = host
                    .ask(&mut session, "session/delete", gone, PROBE_TIMEOUT)
                    .await
                {
                    tracing::debug!(error = %error.label(), "acp: probe session not deleted");
                }
            }
            Ok(session.setup)
        };
        let answer = tokio::time::timeout(PROBE_TIMEOUT, read)
            .await
            .unwrap_or(Err(RpcError::Timeout)); // silent-ok: the timeout is the error
        host.close().await;
        answer
    }

    async fn models(&self) -> Catalog {
        let mut cached = self.catalog.lock().await;
        if cached.until.is_some_and(|until| Instant::now() < until) {
            return cached.clone();
        }
        match self.probe().await {
            Ok(session) => {
                if let (Some(model), Ok(mut levels)) =
                    (wire::current_model(&session), self.levels.lock())
                {
                    levels.insert(model, wire::efforts(&session));
                }
                *cached = Catalog {
                    until: Some(Instant::now() + CATALOG_TTL),
                    signed_in: true,
                    models: wire::models(&session),
                    efforts: wire::efforts(&session),
                };
                // An agent that names no models runs on its own choice.
                if cached.models.is_empty() {
                    cached.models.push("default".to_string());
                }
            }
            Err(error) => {
                tracing::debug!(agent = self.config.agent.id, error = %error.label(), "acp: model list unavailable");
                if failure::kind(&error) == Some(failure::Kind::SignIn) {
                    *cached = Catalog::default();
                }
                cached.until = Some(Instant::now() + CATALOG_RETRY);
            }
        }
        cached.clone()
    }

    /// Ask the agent to cancel, then end its processes if it does not settle.
    async fn stop(&self, thread: &ThreadId) {
        if !self.active.stop_admitted(thread).await {
            return;
        }
        let Some(((pgid, stop), session, mut done)) = self.active.with_turn(thread, |t| {
            (
                (Arc::clone(&t.pgid), t.stop.clone()),
                Arc::clone(&t.session),
                t.done.clone(),
            )
        }) else {
            return;
        };
        if let Ok(open) = session.lock()
            && let Some((client, id)) = open.as_ref()
            && let Err(error) = client.notify("session/cancel", Some(json!({"sessionId": id})))
        {
            tracing::debug!(error = %error.label(), "acp: cancel not sent");
        }
        // After the cancel, so the agent does not take a withdrawn question
        // for a refusal and go on.
        stop.send_replace(true);
        if tokio::time::timeout(rpc::KILL_GRACE, done.wait_for(|d| *d))
            .await
            .is_err()
        {
            rpc::kill_group(pgid.load(Ordering::SeqCst), "acp: stop");
            if done.wait_for(|d| *d).await.is_err() {
                tracing::debug!("acp: the turn's task ended first");
            }
        }
    }
}

#[async_trait]
impl TurnRuntime for AcpRuntime {
    fn id(&self) -> RuntimeId {
        self.id.clone()
    }

    fn capabilities(&self) -> RuntimeCapabilities {
        RuntimeCapabilities {
            native_fork: false,
            steer_in_turn: false,
            reports_restart_cuts: false,
            host_files: true,
        }
    }

    fn supports_work_dir(&self) -> bool {
        true
    }

    fn default_work_dir(&self) -> Option<PathBuf> {
        Some(self.config.work_dir.clone())
    }

    fn injected_context(
        &self,
        thread: &ThreadId,
        profile: Option<&TurnProfile>,
        goal: Option<&str>,
    ) -> ironclaw_orchestrator::context_report::ContextSample {
        self.sent.sample(thread, || {
            let mcp = self.bridge.as_ref().is_some_and(|b| b.mcp_url().is_some());
            (
                session_notes(profile, mcp.then_some(&*self.mcp_server))
                    .then(crate::turn_notes(goal, None)),
                mcp,
            )
        })
    }

    fn runs_host_tools_only(&self) -> bool {
        self.config.agent.closes()
    }

    fn compaction(&self) -> RuntimeCompaction {
        let command = self.config.agent.compact;
        RuntimeCompaction {
            manual_prompt: command,
            automatic: command.is_some(),
        }
    }

    async fn thread_action(
        &self,
        thread: &ThreadRecord,
        action: ThreadAction,
    ) -> Result<ThreadActionOutcome, RuntimeError> {
        match action {
            ThreadAction::Compact => self.compact(thread).await,
            ThreadAction::Review { .. } => Err(RuntimeError::Unsupported("review")),
        }
    }

    async fn create_thread(&self, request: CreateThread) -> Result<CreatedThread, RuntimeError> {
        let thread_id = ThreadId::new(uuid::Uuid::new_v4().to_string())
            .map_err(|e| RuntimeError::Rejected(e.to_string()))?;
        Ok(CreatedThread {
            thread_id,
            native_session_id: Some(uuid::Uuid::new_v4().to_string()),
            provider: Some(self.config.agent.id.to_string()),
            model: request.model,
        })
    }

    async fn start_turn(
        &self,
        thread: &ThreadRecord,
        input: TurnInput,
    ) -> Result<TurnAdmission, RuntimeError> {
        // Claimed before any await: a start racing this one gets `Busy`.
        let Some(claim) = self.active.claim(&thread.thread_id) else {
            return Ok(TurnAdmission::Busy);
        };
        let key = thread.native_session_id.clone().ok_or_else(|| {
            RuntimeError::Rejected(format!("thread has no {} session", self.config.agent.name))
        })?;
        let listed = self
            .skills
            .listed_profile(&thread.thread_id, input.profile.as_ref(), &input.text)
            .await;
        let briefing = Briefing {
            turn: Notes::default()
                .instructions(listed.requested)
                .then(crate::thread_notes(thread, &input)),
            profile: listed.profile,
            recalled: crate::recalled_block(&input),
        };
        let profile_dir = input.profile.as_ref().and_then(|p| p.folder.clone());
        let work_dir = input
            .work_dir
            .or(profile_dir)
            .unwrap_or_else(|| self.config.work_dir.clone());
        self.efforts
            .keep(&thread.thread_id, input.effort.as_deref());
        if let Ok(mut dirs) = self.work_dirs.lock() {
            dirs.insert(thread.thread_id.clone(), work_dir.clone());
        }
        tokio::fs::create_dir_all(&self.config.work_dir)
            .await
            .map_err(|e| RuntimeError::Unavailable(format!("work dir: {}", e.kind())))?;

        let run_id = uuid::Uuid::new_v4().to_string();
        let thread_id = thread.thread_id.clone();
        let started = TurnAdmission::Started {
            run_id: Some(run_id.clone()),
        };
        if claim.is_cancelled() {
            crate::slot::report_cancelled(claim, self.sink.clone(), thread_id, run_id);
            return Ok(started);
        }
        let reach = match (thread.host_tools_only(), self.config.attached(&thread_id)) {
            (true, _) => Reach::Only(self.mcp_server.to_string()),
            (false, Some(dir)) => Reach::Attached(dir),
            (false, None) => Reach::Folder,
        };
        if let Reach::Only(server) = &reach {
            closed::prepare(&self.config, server).await?;
        }
        let mut host = Host::start(&self.config, &work_dir, &reach)?;
        let session = SharedSession::default();
        let (done_tx, done) = watch::channel(false);
        let (stop, stopping) = watch::channel(false);
        let pgid = Arc::new(AtomicI32::new(host.pgid));
        let cancelled = claim.cancel_flag();
        if !claim.fill(ActiveTurn {
            pgid: Arc::clone(&pgid),
            session: Arc::clone(&session),
            stop,
            done,
        }) {
            // Stopped while the agent spawned.
            host.close().await;
            crate::slot::report_cancelled(claim, self.sink.clone(), thread_id, run_id);
            return Ok(started);
        }
        let mcp = McpToken::for_turn(
            self.bridge.as_ref(),
            (&thread_id, &run_id),
            &self.mcp_server,
        );
        let turn = Turn {
            config: Arc::clone(&self.config),
            key,
            model: input.model.or_else(|| thread.model.clone()),
            effort: input.effort,
            text: input.text,
            briefing,
            sent: Arc::clone(&self.sent),
            noted: Arc::clone(&self.noted),
            levels: Arc::clone(&self.levels),
            work_dir,
            reach,
            mcp,
            cancelled,
            stopping,
            session,
            pgid,
            bridge: self.bridge.clone(),
            thread_id: thread_id.clone(),
            run_id: run_id.clone(),
            skills: Arc::clone(&self.skills),
        };
        let sink = self.sink.clone();
        let mut report = ReportGuard::new(
            sink.clone(),
            self.bridge.clone(),
            thread_id.clone(),
            run_id.clone(),
            self.config.agent.id,
        );
        tokio::spawn(async move {
            if let Some(sink) = sink.upgrade() {
                sink.turn_started(&thread_id, Some(run_id.clone()), now_ms())
                    .await;
            }
            if let Some(bridge) = &turn.bridge {
                bridge.turn_started(&thread_id, &run_id);
                bridge.turn_works_in(&thread_id, &run_id, &turn.work_dir);
            }
            let (outcome, telemetry) = turn.run(&mut host).await;
            // The shared handle would keep the agent's input open.
            if let Ok(mut open) = turn.session.lock() {
                *open = None;
            }
            host.close().await;
            report.disarm();
            if let Some(bridge) = &turn.bridge {
                bridge.turn_ended(
                    &thread_id,
                    &run_id,
                    outcome.status.as_str(),
                    outcome.error.as_deref(),
                );
            }
            drop(claim);
            if let Some(sink) = sink.upgrade() {
                if let Some(telemetry) = telemetry {
                    sink.turn_telemetry(&thread_id, telemetry, now_ms()).await;
                }
                sink.turn_finished(&thread_id, Some(run_id), outcome, now_ms())
                    .await;
            }
            done_tx.send_replace(true);
        });
        Ok(started)
    }

    /// Nothing joins a running turn: the engine queues the message, or the
    /// turn is stopped and started over with it.
    async fn steer(
        &self,
        thread: &ThreadRecord,
        text: &str,
        how: SteerHow,
    ) -> Result<SteerOutcome, RuntimeError> {
        if how == SteerHow::Steer {
            return Ok(SteerOutcome::Rejected);
        }
        self.stop(&thread.thread_id).await;
        // The thread keeps the folder its turns work in.
        let work_dir = self.last_work_dir(&thread.thread_id);
        let input = TurnInput {
            text: text.to_string(),
            memory: None,
            origin: TurnOrigin::UserPrompt,
            model: None,
            goal: None,
            effort: self.efforts.of(&thread.thread_id),
            profile: None,
            files: Vec::new(),
            work_dir,
            linked_machines: None,
            holds: None,
            briefing: None,
        };
        Ok(match self.start_turn(thread, input).await? {
            TurnAdmission::Busy => SteerOutcome::Rejected,
            _ => SteerOutcome::Restarted,
        })
    }

    async fn cancel(&self, thread: &ThreadRecord, _reason: &str) -> Result<(), RuntimeError> {
        self.stop(&thread.thread_id).await;
        Ok(())
    }

    async fn history(
        &self,
        thread: &ThreadRecord,
        limit: usize,
    ) -> Result<Vec<HistoryMessage>, RuntimeError> {
        match thread.native_session_id.as_deref() {
            Some(key) => journal::read(&self.config.transcript(key), limit).await,
            None => Ok(Vec::new()),
        }
    }

    async fn catalog(&self, _scope: &ThreadScope) -> Result<Vec<CatalogProvider>, RuntimeError> {
        let listed = self.models().await;
        Ok(vec![CatalogProvider {
            provider: self.config.agent.id.to_string(),
            name: self.config.agent.name.to_string(),
            authenticated: listed.signed_in,
            current: false,
            models: listed.models,
            efforts: listed.efforts,
            model_efforts: self
                .levels
                .lock()
                .map(|levels| levels.clone())
                .unwrap_or_default(), // silent-ok: a poisoned map only follows a panic elsewhere; the shared levels are shown
            brand: None,
            launch: None,
        }])
    }
}

// The agent here is a shell script, which Windows starts as no program.
#[cfg(all(test, unix))]
mod tests;
