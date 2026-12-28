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
//! [`approve`]), a denial without a bridge.
//!
//! Models are the agent's own, read from a session that is opened and closed
//! without a prompt. A message sent while a turn runs is queued.

pub mod agents;
mod wire;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use ironclaw_host_api::ids::ThreadId;
use ironclaw_host_os::process::GroupCommand as _;
use ironclaw_orchestrator::model::{RuntimeId, ThreadRecord, ThreadScope, now_ms};
use ironclaw_orchestrator::runtime::*;
use ironclaw_orchestrator::telemetry::TurnTelemetry;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, watch};

use crate::antigravity::approve::{self, PermissionScope};
use crate::antigravity::context::{McpToken, mcp_server_name};
use crate::antigravity::fold::{self, PromptFold};
use crate::antigravity::live::{self, LiveFold};
use crate::antigravity::{RECAP_MESSAGES, media, recap_text, store};
use crate::bridge::CliBridge;
use crate::context_meter::Notes;
use crate::rpc::{self, Inbound, RpcClient, RpcError};
use crate::slot::{GroupGuard, ReportGuard, Slots};
use crate::{interaction, journal, permissions};
use agents::AcpAgent;
use wire::Change;

const TOOLS_PROMPT: &str = include_str!("../../prompts/acp_tools.md");
/// How long a model list is reused, and how long a failed read is.
const CATALOG_TTL: Duration = Duration::from_secs(600);
const CATALOG_RETRY: Duration = Duration::from_secs(60);
/// The whole model read; the picker waits for it when nothing is cached.
const PROBE_TIMEOUT: Duration = Duration::from_secs(15);
const CONFIG_TIMEOUT: Duration = Duration::from_secs(60);
/// A prompt runs as long as the agent works on it; Stop ends it sooner.
const PROMPT_TIMEOUT: Duration = Duration::from_secs(6 * 3600);
/// ACP's "authentication required".
const AUTH_REQUIRED: i64 = -32000;

#[derive(Debug, Clone)]
pub struct AcpConfig {
    pub agent: AcpAgent,
    pub binary: PathBuf,
    /// Where a session works when the turn names no folder.
    pub work_dir: PathBuf,
    pub state_dir: PathBuf,
    /// Where attached files land; the only folder inline media is read from.
    pub attachments_root: Option<PathBuf>,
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
        }
    }

    fn session_file(&self, key: &str) -> PathBuf {
        self.state_dir.join("sessions").join(key)
    }

    fn transcript(&self, key: &str) -> PathBuf {
        self.state_dir
            .join("transcripts")
            .join(format!("{key}.jsonl"))
    }

    fn failed(&self, error: &RpcError) -> TurnOutcome {
        let name = self.agent.name;
        let text = error.message();
        if journal::mentions_usage_limit(text) {
            return TurnOutcome {
                usage_limit_resets_at: fold::reset_at(text, now_ms()),
                ..self.ended(format!("usage_limit: the {name} limit is reached"))
            };
        }
        if signed_out(error) {
            return self.ended(format!(
                "{name}: sign-in required (run `{}` in a terminal)",
                self.agent.login
            ));
        }
        // Raw agent messages can carry paths or provider bodies.
        tracing::debug!(agent = self.agent.id, message = text, "acp: request failed");
        self.ended(format!("{name} error ({})", error.label()))
    }

    fn ended(&self, error: String) -> TurnOutcome {
        TurnOutcome::ended(TurnEndStatus::Failed, Some(error))
    }

    /// How a prompt's answer ends the turn.
    fn outcome(
        &self,
        fold: &PromptFold,
        cancelled: bool,
        answer: &Result<Value, RpcError>,
    ) -> TurnOutcome {
        if cancelled {
            return TurnOutcome::ended(TurnEndStatus::Cancelled, None);
        }
        let stop = match answer {
            Ok(result) => result["stopReason"].as_str().unwrap_or("unknown"),
            Err(error) => return self.failed(error),
        };
        match stop {
            "end_turn" | "cancelled" => fold.outcome(false, answer),
            other => self.ended(format!("{} stopped: {other}", self.agent.name)),
        }
    }
}

fn signed_out(error: &RpcError) -> bool {
    matches!(error, RpcError::Remote { code, .. } if *code == AUTH_REQUIRED)
        || error
            .message()
            .to_ascii_lowercase()
            .contains("authentication required")
}

/// A running agent process and its connection.
struct Host {
    child: Child,
    pgid: i32,
    group: GroupGuard,
    client: RpcClient,
    inbound: mpsc::UnboundedReceiver<Inbound>,
}

impl Host {
    fn start(config: &AcpConfig, cwd: &Path) -> Result<Self, RuntimeError> {
        let name = config.agent.id;
        let unavailable = |what: String| RuntimeError::Unavailable(format!("{name}: {what}"));
        let mut command = Command::new(&config.binary);
        command
            .args(config.agent.args)
            .envs(config.agent.env.iter().copied())
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .lead_group()
            .kill_on_drop(true);
        let mut child =
            rpc::start(&mut command).map_err(|e| unavailable(format!("spawn: {}", e.kind())))?;
        let pgid =
            rpc::group_of(&child).ok_or_else(|| unavailable("exited at spawn".to_string()))?;
        let group = GroupGuard::new(pgid, "acp: dropped agent group");
        let (Some(stdin), Some(stdout), Some(stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            return Err(unavailable("no stdio".to_string()));
        };
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                tracing::debug!(target: "acp", agent = name, "stderr: {line}");
            }
        });
        let (client, inbound) = RpcClient::start(stdin, stdout, name);
        Ok(Self {
            child,
            pgid,
            group,
            client,
            inbound,
        })
    }

    /// Close the agent's input, then make sure its processes are gone.
    async fn close(self) {
        let Self {
            mut child,
            pgid,
            mut group,
            client,
            inbound,
        } = self;
        drop((client, inbound));
        store::close_host(&mut child, pgid).await;
        group.disarm();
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
    pgid: i32,
    session: SharedSession,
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
    primed: crate::Primed,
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
            primed: crate::Primed::default(),
            sent: Arc::default(),
            mcp_server: mcp_server_name().into(),
            catalog: tokio::sync::Mutex::default(),
            work_dirs: Mutex::default(),
            efforts: Default::default(),
        })
    }

    fn session_notes(&self, profile: Option<&TurnProfile>) -> Notes {
        crate::session_context(profile).instructions(Some(
            TOOLS_PROMPT.trim().replace("{server}", &self.mcp_server),
        ))
    }

    /// The agent's session answer, from a session opened only to read it.
    async fn probe(&self) -> Result<Value, RpcError> {
        let started = async {
            tokio::fs::create_dir_all(&self.config.work_dir)
                .await
                .ok()?; // silent-ok: the spawn below fails on the missing folder
            Host::start(&self.config, &self.config.work_dir)
                .inspect_err(|error| tracing::debug!(%error, "acp: model probe not started"))
                .ok() // silent-ok: logged; reported as closed
        };
        let host = started.await.ok_or(RpcError::Closed)?;
        let read = async {
            let init = host
                .client
                .request("initialize", store::initialize_params(), PROBE_TIMEOUT)
                .await?;
            let params = json!({"cwd": self.config.work_dir, "mcpServers": []});
            let session = host
                .client
                .request("session/new", params, PROBE_TIMEOUT)
                .await?;
            // Leave no empty session behind in the agent's own history.
            if init["agentCapabilities"]["sessionCapabilities"]["delete"].is_object() {
                let gone = json!({"sessionId": session["sessionId"]});
                if let Err(error) = host
                    .client
                    .request("session/delete", gone, PROBE_TIMEOUT)
                    .await
                {
                    tracing::debug!(error = %error.label(), "acp: probe session not deleted");
                }
            }
            Ok(session)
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
                if signed_out(&error) {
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
        let Some((pgid, session, mut done)) = self
            .active
            .with_turn(thread, |t| (t.pgid, Arc::clone(&t.session), t.done.clone()))
        else {
            return;
        };
        if let Ok(open) = session.lock()
            && let Some((client, id)) = open.as_ref()
            && let Err(error) = client.notify("session/cancel", Some(json!({"sessionId": id})))
        {
            tracing::debug!(error = %error.label(), "acp: cancel not sent");
        }
        if tokio::time::timeout(rpc::KILL_GRACE, done.wait_for(|d| *d))
            .await
            .is_err()
        {
            rpc::kill_group(pgid, "acp: stop");
            if done.wait_for(|d| *d).await.is_err() {
                tracing::debug!("acp: the turn's task ended first");
            }
        }
    }
}

/// One turn's protocol work, owned by its task.
struct Turn {
    config: Arc<AcpConfig>,
    key: String,
    model: Option<String>,
    effort: Option<String>,
    text: String,
    context: Option<String>,
    work_dir: PathBuf,
    mcp: Option<McpToken>,
    delivery: crate::context_meter::Delivery,
    cancelled: Arc<AtomicBool>,
    session: SharedSession,
    // arch-exempt: optional_arc, a host without the gateway denies every permission, plan #25
    bridge: Option<Arc<CliBridge>>,
    thread_id: ThreadId,
    run_id: String,
    skills: Arc<crate::skill_listing::CliSkills>,
}

/// An open session, ready for its prompt.
struct Opened {
    id: String,
    media: media::PromptMedia,
    model: Option<String>,
    recap: Option<String>,
}

impl Turn {
    async fn run(&self, host: &mut Host) -> (TurnOutcome, Option<TurnTelemetry>) {
        let opened = match self.open(&host.client).await {
            Ok(opened) => opened,
            Err(outcome) if !self.stopped() => return (outcome, None),
            Err(_) => return (TurnOutcome::ended(TurnEndStatus::Cancelled, None), None),
        };
        // A loaded session replays its history first: the journal has it.
        while host.inbound.try_recv().is_ok() {}
        let transcript = self.config.transcript(&self.key);
        let said = journal::message(HistoryRole::User, self.text.clone(), Vec::new());
        journal::append(&transcript, &fold::stamped(&self.run_id, [said])).await;

        let mut fold = PromptFold::default();
        fold.model = opened.model.clone();
        let mut live = LiveFold::default();
        let mut reads = self.skills.watch(&self.thread_id);
        let answer = match self.send(&host.client, &opened).await {
            Ok(Some(pending)) => {
                let mut prompt = std::pin::pin!(pending.wait(PROMPT_TIMEOUT));
                loop {
                    tokio::select! {
                        answer = &mut prompt => break answer,
                        Some(message) = host.inbound.recv() => {
                            self.handle(&host.client, &opened.id, message, (&mut fold, &mut live, &mut reads));
                        }
                        () = host.client.writer_failed() => break Err(RpcError::Closed),
                    }
                }
            }
            Ok(None) => return (TurnOutcome::ended(TurnEndStatus::Cancelled, None), None),
            Err(error) => Err(error),
        };
        // Updates that raced the answer still belong to this turn.
        while let Ok(message) = host.inbound.try_recv() {
            self.handle(
                &host.client,
                &opened.id,
                message,
                (&mut fold, &mut live, &mut reads),
            );
        }
        if let Some(bridge) = &self.bridge {
            bridge.flush_details(&self.thread_id, &self.run_id);
        }
        let entries = fold.entries();
        if !entries.is_empty() {
            journal::append(&transcript, &fold::stamped(&self.run_id, entries)).await;
        }
        self.skills.record(reads).await;
        let telemetry = fold.telemetry(self.config.agent.id, answer.as_ref().ok());
        (
            self.config.outcome(&fold, self.stopped(), &answer),
            telemetry,
        )
    }

    fn stopped(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    /// Queue the prompt; `None` when a Stop came first. Checked and queued
    /// under the lock Stop takes for its cancel, so no prompt follows one.
    async fn send(
        &self,
        client: &RpcClient,
        opened: &Opened,
    ) -> Result<Option<rpc::PendingReply>, RpcError> {
        // A native command must lead the prompt.
        let text = if self.text.trim_start().starts_with('/') {
            self.text.clone()
        } else {
            let context = crate::join_notes([opened.recap.clone(), self.context.clone()]);
            crate::with_context(&self.text, context.as_deref())
        };
        let mut prompt = vec![json!({"type": "text", "text": text})];
        prompt.extend(
            media::blocks(
                self.config.attachments_root.as_deref(),
                opened.media,
                &self.text,
            )
            .await,
        );
        let Ok(_open) = self.session.lock() else {
            return Ok(None); // silent-ok: a poisoned lock only follows a panic elsewhere; the turn ends
        };
        if self.stopped() {
            return Ok(None);
        }
        let params = json!({"sessionId": opened.id, "prompt": prompt});
        let pending = client.start_request("session/prompt", params)?;
        self.delivery.delivered();
        Ok(Some(pending))
    }

    /// `initialize`, then resume or create the session and set how it asks,
    /// its model and its thinking level.
    async fn open(&self, client: &RpcClient) -> Result<Opened, TurnOutcome> {
        let failed = |error: RpcError| self.config.failed(&error);
        let init = client
            .request(
                "initialize",
                store::initialize_params(),
                store::INIT_TIMEOUT,
            )
            .await
            .map_err(failed)?;
        let caps = &init["agentCapabilities"];
        let servers: Vec<Value> = self
            .mcp
            .iter()
            .filter(|_| caps["mcpCapabilities"]["http"].as_bool() == Some(true))
            .map(McpToken::server)
            .collect();
        self.delivery.set_mcp_tools(!servers.is_empty());
        let base = json!({"cwd": self.work_dir, "mcpServers": servers});
        let file = self.config.session_file(&self.key);
        let resume = if caps["sessionCapabilities"]["resume"].is_object() {
            Some("session/resume")
        } else if caps["loadSession"].as_bool() == Some(true) {
            Some("session/load")
        } else {
            None
        };
        let mut found = None;
        if let (Some(method), Some(id)) = (resume, store::read_session_id(&file).await) {
            let mut params = base.clone();
            params["sessionId"] = json!(id);
            match client.request(method, params, store::SESSION_TIMEOUT).await {
                Ok(session) => found = Some((id, session)),
                // Start over with a recap rather than leave the thread stuck.
                Err(error) => tracing::debug!(error = %error.label(), "acp: resume failed"),
            }
        }
        let mut recap = None;
        let (id, mut session) = match found {
            Some(found) => found,
            None => {
                let session = client
                    .request("session/new", base, store::SESSION_TIMEOUT)
                    .await
                    .map_err(failed)?;
                let id = session["sessionId"].as_str().map(str::to_string);
                let id = id.ok_or_else(|| {
                    self.config
                        .ended(format!("{} opened no session", self.config.agent.name))
                })?;
                store::save_session_id(&file, &id).await;
                let history = journal::read(&self.config.transcript(&self.key), RECAP_MESSAGES)
                    .await
                    .unwrap_or_default(); // silent-ok: a missing recap only costs the agent context
                recap = (!history.is_empty()).then(|| recap_text(&history));
                (id, session)
            }
        };
        if let Ok(mut open) = self.session.lock() {
            *open = Some((client.clone(), id.clone()));
        }
        if let Some(ask) = self.config.agent.ask {
            let change = wire::change_to_ask(&session, ask).map_err(|()| {
                self.config.ended(format!(
                    "{} cannot be set to ask before it acts, so ZLO did not run it; update the CLI",
                    self.config.agent.name
                ))
            })?;
            self.apply(client, &id, change, &mut session).await?;
        }
        if let Some(model) = self.model.as_deref().filter(|m| *m != "default")
            && let Some(change) = wire::change_model(&session, model)
        {
            if !wire::models(&session).iter().any(|m| m == model) {
                return Err(self.config.ended(format!(
                    "{}: model {model} is not available for this account",
                    self.config.agent.name
                )));
            }
            self.apply(client, &id, change, &mut session).await?;
            // The older list is not reported back.
            if session["configOptions"].is_null() {
                session["models"]["currentModelId"] = json!(model);
            }
        }
        if let Some(effort) = self.effort.as_deref()
            && let Some(change) = wire::change_effort(&session, effort)
        {
            self.apply(client, &id, change, &mut session).await?;
        }
        Ok(Opened {
            media: media::PromptMedia::of(&init),
            model: wire::current_model(&session).or_else(|| self.model.clone()),
            id,
            recap,
        })
    }

    async fn apply(
        &self,
        client: &RpcClient,
        id: &str,
        mut change: Change,
        session: &mut Value,
    ) -> Result<(), TurnOutcome> {
        change.params["sessionId"] = json!(id);
        let answer = client
            .request(change.method, change.params, CONFIG_TIMEOUT)
            .await
            .map_err(|e| self.config.failed(&e))?;
        if answer["configOptions"].is_array() {
            session["configOptions"] = answer["configOptions"].clone();
        }
        Ok(())
    }

    fn handle(
        &self,
        client: &RpcClient,
        session_id: &str,
        message: Inbound,
        (fold, live, reads): (
            &mut PromptFold,
            &mut LiveFold,
            &mut crate::skill_listing::SkillReadWatch,
        ),
    ) {
        match message {
            Inbound::Notification { method, params } => {
                if method != "session/update" || params["sessionId"].as_str() != Some(session_id) {
                    return;
                }
                let update = &params["update"];
                reads.push_acp(update);
                fold.push_update(update, Instant::now());
                live::apply(
                    self.bridge.as_deref(),
                    &self.thread_id,
                    &self.run_id,
                    live.push(update),
                );
                if let (Some(bridge), Some(plan)) =
                    (self.bridge.as_deref(), interaction::acp_plan(update))
                {
                    bridge.plan_updated(&self.thread_id, &self.run_id, plan);
                }
            }
            Inbound::Request { id, method, params } => {
                if method == "session/request_permission" {
                    self.answer_permission(client, id, params);
                } else if let Err(error) =
                    client.respond_error(&id, -32601, "method not supported by this client")
                {
                    tracing::debug!(error = %error.label(), "acp: reply not sent");
                }
            }
        }
    }

    /// Answer in the background: it waits for a person while updates flow.
    fn answer_permission(&self, client: &RpcClient, id: Value, params: Value) {
        let client = client.clone();
        let own_server = self.mcp.as_ref().map(|m| m.name().to_string());
        let params = route_call(params, own_server.as_deref());
        let scope = PermissionScope {
            bridge: self.bridge.clone(),
            thread: self.thread_id.clone(),
            run: self.run_id.clone(),
            runtime: self.config.agent.id.to_string(),
            own_server,
        };
        let call_id = params["toolCall"]["toolCallId"]
            .as_str()
            .map(str::to_string);
        // Claimed before any await: the reason is what the model said up to
        // this call.
        let claim = permissions::claim(scope.bridge.as_deref(), &scope.thread, &scope.run)
            .with_call_id(call_id);
        tokio::spawn(async move {
            let (answer, feedback, mut receipt) =
                approve::permission_answer(&scope, &params, claim).await;
            receipt.claim();
            match client.respond_acked(&id, answer) {
                Ok(mut written) => {
                    written.outcome().await;
                }
                Err(error) => tracing::debug!(error = %error.label(), "acp: reply not sent"),
            }
            receipt.delivered(false);
            // ACP's reject carries no words: they start the next turn.
            if let (Some(feedback), Some(bridge)) = (feedback, &scope.bridge)
                && !bridge
                    .queue_undelivered_feedback(&scope.thread, &feedback)
                    .await
            {
                tracing::debug!("acp: rejection feedback could not be queued");
            }
        });
    }
}

/// `params` as [`approve`] reads a call of ZLO's own MCP server. Agents name
/// such a call `<server>_<tool>` or `mcp__<server>__<tool>`; only the call's
/// `name` counts, which the agent sets, never a title or an input the model
/// wrote. Every other call loses its input, so none can pass for one.
fn route_call(mut params: Value, own_server: Option<&str>) -> Value {
    let call = &mut params["toolCall"];
    if !call.is_object() {
        return params;
    }
    let tool = own_server.and_then(|server| {
        let name = call["name"].as_str()?;
        let name = name.strip_prefix("mcp__").unwrap_or(name);
        let tool = name.strip_prefix(server)?.trim_start_matches('_');
        (!tool.is_empty()).then(|| (server.to_string(), tool.to_string()))
    });
    match tool {
        Some((server, tool)) => {
            call["title"] = json!(format!("MCP Tool {tool}"));
            call["rawInput"] = json!({"ServerName": server, "ToolName": tool});
        }
        None => {
            // The card shows the title: a command it leaves out goes in it.
            let title = call["title"].as_str().unwrap_or_default().to_string(); // silent-ok: an Option, not a Result
            if let Some(command) = call["rawInput"]["command"].as_str()
                && !title.contains(command)
            {
                call["title"] = json!(format!("{title}: {command}"));
            }
            call["rawInput"] = Value::Null;
        }
    }
    params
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
                self.session_notes(profile)
                    .then(crate::turn_notes(goal, None)),
                mcp,
            )
        })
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
        // Once per thread in this process; the agent's session keeps them.
        let session_notes = self
            .primed
            .first(&thread.thread_id)
            .then(|| self.session_notes(listed.profile.as_ref()));
        let turn_notes = Notes::default()
            .instructions(listed.requested)
            .then(crate::input_notes(&input));
        let context = crate::prompt_context(session_notes.as_ref(), &turn_notes, &input);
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
        let mut host = Host::start(&self.config, &work_dir)?;
        let session = SharedSession::default();
        let (done_tx, done) = watch::channel(false);
        let cancelled = claim.cancel_flag();
        if !claim.fill(ActiveTurn {
            pgid: host.pgid,
            session: Arc::clone(&session),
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
            context,
            delivery: self.sent.pending(
                &thread_id,
                session_notes.as_ref(),
                &turn_notes,
                mcp.is_some(),
            ),
            work_dir,
            mcp,
            cancelled,
            session,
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
        let work_dir = self
            .work_dirs
            .lock()
            .ok() // silent-ok: a poisoned map only follows a panic elsewhere; the shared folder is used
            .and_then(|dirs| dirs.get(&thread.thread_id).cloned());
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
            model_efforts: Default::default(),
            brand: None,
            launch: None,
        }])
    }
}

// The agent here is a shell script, which Windows starts as no program.
#[cfg(all(test, unix))]
mod tests;
