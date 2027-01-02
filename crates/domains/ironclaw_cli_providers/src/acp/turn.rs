//! One turn's protocol work, owned by its task: the session opened, the
//! prompt sent, and what the agent says, does and asks until it is done.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use ironclaw_host_api::ids::ThreadId;
use ironclaw_orchestrator::runtime::*;
use ironclaw_orchestrator::telemetry::TurnTelemetry;
use serde_json::{Value, json};
use tokio::sync::watch;
use tokio::time::Instant;

use super::agents::Reach;
use super::failure::{self, Stage};
use super::host::{Host, LAST_WORDS};
use super::kimi::TurnLog;
use super::open::{Blocked, Opened};
use super::updates::{self, Updates};
use super::wire::{self, Session};
use super::{AcpConfig, PROMPT_TIMEOUT, SharedSession, closed, forms};
use crate::antigravity::approve::{self, PermissionScope};
use crate::antigravity::context::McpToken;
use crate::antigravity::fold::{self, PromptFold};
use crate::antigravity::live::{self, LiveFold};
use crate::antigravity::{media, store};
use crate::bridge::CliBridge;
use crate::context_meter::{Notes, SentContexts};
use crate::rpc::{self, Inbound, RpcClient, RpcError};
use crate::skill_listing::{CliSkills, SkillReadWatch};
use crate::{interaction, journal, permissions};

const TOOLS_PROMPT: &str = include_str!("../../prompts/acp_tools.md");
const NO_TOOLS_PROMPT: &str = include_str!("../../prompts/acp_no_tools.md");

/// What a session is told once: the profile and ZLO's notes, with the tools
/// it has (`server`: ZLO's MCP server took part).
pub(super) fn session_notes(profile: Option<&TurnProfile>, server: Option<&str>) -> Notes {
    let tools = match server {
        Some(server) => TOOLS_PROMPT.trim().replace("{server}", server),
        None => NO_TOOLS_PROMPT.trim().to_string(),
    };
    crate::session_context(profile).instructions(Some(tools))
}

/// The agent session of each thread that holds the session notes. They go
/// out again after a restart: ZLO's MCP server has a new name then.
pub(super) type Noted = Arc<Mutex<HashMap<ThreadId, String>>>;
/// Each model's own thinking levels, learned as sessions run on it.
pub(super) type Levels = Arc<Mutex<BTreeMap<String, Vec<String>>>>;

/// What goes ahead of the person's words.
pub(super) struct Briefing {
    pub(super) profile: Option<TurnProfile>,
    pub(super) turn: Notes,
    pub(super) recalled: Option<String>,
}

pub(super) struct Turn {
    pub(super) config: Arc<AcpConfig>,
    pub(super) key: String,
    pub(super) model: Option<String>,
    pub(super) effort: Option<String>,
    pub(super) text: String,
    pub(super) briefing: Briefing,
    pub(super) work_dir: PathBuf,
    pub(super) reach: Reach,
    pub(super) mcp: Option<McpToken>,
    pub(super) sent: Arc<SentContexts>,
    pub(super) noted: Noted,
    pub(super) levels: Levels,
    pub(super) cancelled: Arc<AtomicBool>,
    /// Turns true once Stop told the agent to cancel.
    pub(super) stopping: watch::Receiver<bool>,
    pub(super) session: SharedSession,
    pub(super) pgid: Arc<AtomicI32>,
    // arch-exempt: optional_arc, a host without the gateway denies every permission, plan #25
    pub(super) bridge: Option<Arc<CliBridge>>,
    pub(super) thread_id: ThreadId,
    pub(super) run_id: String,
    pub(super) skills: Arc<CliSkills>,
}

/// What the turn's updates become.
struct Folds {
    updates: Updates,
    fold: PromptFold,
    live: LiveFold,
    reads: SkillReadWatch,
    waiting: Arc<Waiting>,
}

/// What waits for the person, and when the turn last moved: an agent is
/// silent for a reason while somebody decides.
struct Waiting {
    asks: AtomicUsize,
    moved: Mutex<Instant>,
}

impl Waiting {
    fn new() -> Self {
        Self {
            asks: AtomicUsize::new(0),
            moved: Mutex::new(Instant::now()),
        }
    }

    fn touch(&self) {
        if let Ok(mut moved) = self.moved.lock() {
            *moved = Instant::now();
        }
    }

    fn moved(&self) -> Instant {
        self.moved.lock().map_or_else(|_| Instant::now(), |at| *at)
    }

    fn ask(self: &Arc<Self>) -> Ask {
        self.asks.fetch_add(1, Ordering::SeqCst);
        Ask(Arc::clone(self))
    }
}

struct Ask(Arc<Waiting>);

impl Drop for Ask {
    fn drop(&mut self) {
        self.0.touch();
        self.0.asks.fetch_sub(1, Ordering::SeqCst);
    }
}

/// What the prompt carried, for when the agent took it.
struct Prompt {
    reply: rpc::PendingReply,
    /// The session's id may be kept: it holds the recap, if there was one.
    keep: bool,
    noted: bool,
}

impl Turn {
    pub(super) async fn run(&self, host: &mut Host) -> (TurnOutcome, Option<TurnTelemetry>) {
        let mut opened = match self.reach(host).await {
            Ok(opened) => opened,
            Err(outcome) if !self.stopped() => return (outcome, None),
            Err(_) => return (TurnOutcome::ended(TurnEndStatus::Cancelled, None), None),
        };
        let transcript = self.config.transcript(&self.key);
        let said = journal::message(HistoryRole::User, self.text.clone(), Vec::new());
        journal::append(&transcript, &fold::stamped(&self.run_id, [said])).await;

        let mut folds = Folds {
            updates: Updates::new(self.mcp.as_ref().map(McpToken::name)),
            fold: PromptFold::default(),
            live: LiveFold::default(),
            reads: self.skills.watch(&self.thread_id),
            waiting: Arc::new(Waiting::new()),
        };
        folds.fold.model = opened.model.clone();
        let log = match self.config.agent.id {
            "kimi-cli" => TurnLog::mark(&self.config.home, &opened.id).await,
            _ => None,
        };
        let mut answer = match self.send(&host.client, &opened).await {
            Ok(Some(prompt)) => self.work(host, &mut opened, &mut folds, prompt).await,
            Ok(None) => return (TurnOutcome::ended(TurnEndStatus::Cancelled, None), None),
            Err(error) => Err(error),
        };
        // Updates that raced the answer still belong to this turn.
        while let Ok(message) = host.inbound.try_recv() {
            self.handle(&host.client, &mut opened, message, &mut folds);
        }
        let held = folds.updates.release();
        self.feed(&mut folds, held);
        if let Some(bridge) = &self.bridge {
            bridge.flush_details(&self.thread_id, &self.run_id);
        }
        let entries = folds.fold.entries();
        if !entries.is_empty() {
            journal::append(&transcript, &fold::stamped(&self.run_id, entries)).await;
        }
        self.skills.record(folds.reads).await;
        if let Ok(answer) = &mut answer {
            wire::whole_usage(answer);
        }
        let agent = &self.config.agent;
        let telemetry = folds.fold.telemetry(agent.id, answer.as_ref().ok());
        let outcome = match &answer {
            _ if self.stopped() => TurnOutcome::ended(TurnEndStatus::Cancelled, None),
            _ if self.closed() && folds.updates.strayed() => failure::ended(format!(
                "{} could not be held to ZLO's own tools, so this was stopped. Update it, or \
                 choose another model.",
                agent.name
            )),
            Err(error) => self.failed(host, Stage::Working, error).await,
            Ok(result) => {
                let hidden = match log.filter(|_| result["stopReason"] == "end_turn") {
                    Some(log) => log.failure().await,
                    None => None,
                };
                self.ended(&folds.fold, result, hidden)
            }
        };
        (outcome, telemetry)
    }

    /// How a prompt the agent answered ends the turn. `hidden`: the failure
    /// it kept to itself.
    fn ended(&self, fold: &PromptFold, result: &Value, hidden: Option<String>) -> TurnOutcome {
        let agent = &self.config.agent;
        // The fold reads usage beside a clean stop; an unfinished turn used
        // tokens all the same.
        let mut clean = result.clone();
        clean["stopReason"] = json!("end_turn");
        let done = fold.outcome(false, &Ok(clean));
        if let Some(text) = hidden {
            let error = RpcError::Remote {
                code: 0,
                message: text.replace('_', " "),
            };
            let failed = match failure::kind(&error) {
                Some(failure::Kind::Limit) => failure::limited(agent, &text),
                Some(kind) => failure::ended(failure::words(agent, kind)),
                None => failure::ended(format!("{} stopped on an error", agent.name)),
            };
            return TurnOutcome {
                usage: done.usage,
                ..failed
            };
        }
        match result["stopReason"].as_str().unwrap_or("unknown") {
            "end_turn" => done,
            "cancelled" => TurnOutcome::ended(TurnEndStatus::Cancelled, None),
            stop => TurnOutcome {
                usage: done.usage,
                ..failure::ended(failure::unfinished(agent, stop))
            },
        }
    }

    /// The thread's session, in a new process when the agent went away over
    /// the stored one.
    async fn reach(&self, host: &mut Host) -> Result<Opened, TurnOutcome> {
        match self.open(host, false).await {
            Ok(opened) => return Ok(opened),
            Err(Blocked::Failed(outcome)) => return Err(outcome),
            Err(Blocked::Lost) => {}
        }
        tracing::debug!(
            agent = self.config.agent.id,
            "acp: starting over without the session"
        );
        let again = Host::start(&self.config, &self.work_dir, &self.reach)
            .map_err(|error| failure::ended(error.to_string()))?;
        self.pgid.store(again.pgid, Ordering::SeqCst);
        std::mem::replace(host, again).close().await;
        if self.stopped() {
            return Err(TurnOutcome::ended(TurnEndStatus::Cancelled, None));
        }
        match self.open(host, true).await {
            Ok(opened) => Ok(opened),
            Err(Blocked::Failed(outcome)) => Err(outcome),
            Err(Blocked::Lost) => Err(self.failed(host, Stage::Opening, &RpcError::Closed).await),
        }
    }

    /// The agent has only ZLO's own tools.
    pub(super) fn closed(&self) -> bool {
        matches!(self.reach, Reach::Only(_))
    }

    /// This ZLO already opened or briefed the session `id` for the thread.
    pub(super) fn knows(&self, id: &str) -> bool {
        self.noted
            .lock()
            .is_ok_and(|noted| noted.get(&self.thread_id).is_some_and(|known| known == id))
    }

    pub(super) fn stopped(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    /// Queue the prompt; `None` when a Stop came first. Checked and queued
    /// under the lock Stop takes for its cancel, so no prompt follows one.
    async fn send(&self, client: &RpcClient, opened: &Opened) -> Result<Option<Prompt>, RpcError> {
        // A native command must lead the prompt: it carries nothing else.
        let command = opened.session.is_command(&self.text);
        let known = !opened.fresh && self.knows(&opened.id);
        let noted = !command && !known;
        let server = self.mcp.as_ref().filter(|_| opened.tools);
        let notes = noted.then(|| match &self.reach {
            Reach::Only(server) => crate::closed_session(self.briefing.profile.as_ref(), server),
            _ => session_notes(self.briefing.profile.as_ref(), server.map(McpToken::name)),
        });
        let none = Notes::default();
        let turn = if command { &none } else { &self.briefing.turn };
        let text = if command {
            self.text.clone()
        } else {
            let context = crate::join_notes([
                opened.recap.clone(),
                notes.clone().unwrap_or_default().then(turn.clone()).text(),
                self.briefing.recalled.clone(),
            ]);
            crate::with_context(&self.text, context.as_deref())
        };
        let mut prompt = vec![json!({"type": "text", "text": text})];
        let root = self.config.attachments_root.as_deref();
        prompt.extend(media::blocks(root, opened.media, &self.text).await);
        let delivery = self
            .sent
            .pending(&self.thread_id, notes.as_ref(), turn, opened.tools);
        let Ok(_open) = self.session.lock() else {
            return Ok(None); // silent-ok: a poisoned lock only follows a panic elsewhere; the turn ends
        };
        if self.stopped() {
            return Ok(None);
        }
        let params = json!({"sessionId": opened.id, "prompt": prompt});
        let reply = client.start_request("session/prompt", params)?;
        delivery.delivered();
        Ok(Some(Prompt {
            reply,
            keep: opened.fresh && !(command && opened.recap.is_some()),
            noted,
        }))
    }

    /// The agent has the prompt: its session is the thread's from now on. A
    /// session that failed before that would be resumed without the recap
    /// and the notes this prompt carried.
    async fn took(&self, id: &str, keep: bool, noted: bool) {
        if keep {
            store::save_session_id(&self.config.session_file(&self.key), id).await;
        }
        if noted && let Ok(mut all) = self.noted.lock() {
            all.insert(self.thread_id.clone(), id.to_string());
        }
    }

    async fn work(
        &self,
        host: &mut Host,
        opened: &mut Opened,
        folds: &mut Folds,
        prompt: Prompt,
    ) -> Result<Value, RpcError> {
        let Prompt { reply, keep, noted } = prompt;
        let mut reply = std::pin::pin!(reply.wait(PROMPT_TIMEOUT));
        let mut taken = false;
        let mut exited: Option<Instant> = None;
        let answer = loop {
            let quiet = folds.waiting.moved() + self.config.quiet_limit;
            tokio::select! {
                answer = &mut reply => break answer,
                Some(message) = host.inbound.recv() => {
                    folds.waiting.touch();
                    self.handle(&host.client, opened, message, folds);
                    if folds.updates.began() && !taken {
                        taken = true;
                        self.took(&opened.id, keep, noted).await;
                    }
                    if self.closed() && folds.updates.strayed() {
                        break Err(RpcError::Closed);
                    }
                }
                () = host.client.writer_failed(), if exited.is_none() => break Err(RpcError::Closed),
                // A command the agent left behind can hold its output open.
                _ = host.child.wait(), if exited.is_none() => exited = Some(Instant::now() + LAST_WORDS),
                () = tokio::time::sleep_until(exited.unwrap_or(quiet)) => {
                    if exited.is_some() {
                        break Err(RpcError::Closed);
                    }
                    let busy = folds.updates.tool_open()
                        || folds.waiting.asks.load(Ordering::SeqCst) > 0;
                    if busy {
                        folds.waiting.touch();
                    } else if folds.waiting.moved() + self.config.quiet_limit <= Instant::now() {
                        break Err(RpcError::Timeout);
                    }
                }
            }
        };
        if answer.is_ok() && !taken {
            self.took(&opened.id, keep, noted).await;
        }
        answer
    }

    fn handle(&self, client: &RpcClient, opened: &mut Opened, message: Inbound, folds: &mut Folds) {
        match message {
            Inbound::Notification { method, params } => {
                if method != "session/update" || params["sessionId"].as_str() != Some(&opened.id) {
                    return;
                }
                let update = &params["update"];
                self.note_model(&mut opened.session, update, folds);
                let updates = folds.updates.push(update);
                self.feed(folds, updates);
            }
            Inbound::Request {
                id,
                method,
                mut params,
            } if method == "session/request_permission" => {
                if self.closed() {
                    closed::name_call(self.config.agent.closing, &mut params);
                }
                let own = self.mcp.as_ref().map(McpToken::name);
                let params = if params["sessionId"].as_str() == Some(&opened.id) {
                    let (rows, params) = folds.updates.asked(params);
                    self.feed(folds, rows);
                    params
                } else {
                    updates::card(params, own)
                };
                self.answer_permission(client, id, params, folds.waiting.ask());
            }
            Inbound::Request { id, method, params } if forms::is_question(&method) => {
                self.answer_question(client, id, method, &params, folds.waiting.ask());
            }
            Inbound::Request { id, method, .. } => wire::refuse(client, &id, &method),
        }
    }

    /// The agent changed its own settings: the turn is told by the model
    /// that really runs.
    fn note_model(&self, session: &mut Session, update: &Value, folds: &mut Folds) {
        if update["sessionUpdate"] != "config_option_update" {
            return;
        }
        session.update(update);
        if let Some(model) = wire::current_model(&session.setup) {
            folds.fold.model = Some(model);
        }
    }

    fn feed(&self, folds: &mut Folds, updates: Vec<Value>) {
        let bridge = self.bridge.as_deref();
        for update in &updates {
            folds.reads.push_acp(update);
            folds.fold.push_update(update, std::time::Instant::now());
            let steps = folds.live.push(update);
            live::apply(bridge, &self.thread_id, &self.run_id, steps);
            if let (Some(bridge), Some(plan)) = (bridge, interaction::acp_plan(update)) {
                bridge.plan_updated(&self.thread_id, &self.run_id, plan);
            }
        }
    }

    /// Answer in the background: it waits for a person while updates flow.
    /// A Stop withdraws the question, as ACP asks of a client that cancels.
    fn answer_permission(&self, client: &RpcClient, id: Value, params: Value, ask: Ask) {
        let client = client.clone();
        let scope = PermissionScope {
            bridge: self.bridge.clone(),
            thread: self.thread_id.clone(),
            run: self.run_id.clone(),
            runtime: self.config.agent.id.to_string(),
            own_server: self.mcp.as_ref().map(|m| m.name().to_string()),
            closed: self.closed(),
        };
        let call_id = params["toolCall"]["toolCallId"]
            .as_str()
            .map(str::to_string);
        // Claimed before any await: the reason is what the model said up to
        // this call.
        let claim = permissions::claim(scope.bridge.as_deref(), &scope.thread, &scope.run)
            .with_call_id(call_id);
        let mut stopping = self.stopping.clone();
        tokio::spawn(async move {
            let _ask = ask;
            let decided = tokio::select! {
                decided = approve::permission_answer(&scope, &params, claim) => decided,
                () = stopped(&mut stopping) => {
                    return wire::refuse(&client, &id, "session/request_permission");
                }
            };
            let (answer, feedback, mut receipt) = decided;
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

    /// The agent's own question, as a form in the thread. One that cannot be
    /// shown whole, or that nobody can answer, is declined.
    fn answer_question(
        &self,
        client: &RpcClient,
        id: Value,
        method: String,
        params: &Value,
        ask: Ask,
    ) {
        let asked = forms::read(self.config.agent.name, params);
        let bridge = self.bridge.clone().filter(|_| !self.closed());
        let (Some(bridge), Some(asked)) = (bridge, asked) else {
            return respond(client, &id, &method, json!({"action": "decline"}));
        };
        let client = client.clone();
        let (thread, run) = (self.thread_id.clone(), self.run_id.clone());
        let claim = permissions::claim(Some(&bridge), &thread, &run);
        let mut stopping = self.stopping.clone();
        tokio::spawn(async move {
            let _ask = ask;
            let form = asked.form.clone();
            let answer = tokio::select! {
                (outcome, _receipt) = bridge.ask_receipted(&thread, &run, "acp_question", form, claim) => {
                    asked.answer(outcome.answer())
                }
                () = stopped(&mut stopping) => json!({"action": "cancel"}),
            };
            respond(&client, &id, &method, answer);
        });
    }
}

fn respond(client: &RpcClient, id: &Value, method: &str, answer: Value) {
    if let Err(error) = client.respond(id, forms::reply(method, answer)) {
        tracing::debug!(error = %error.label(), "acp: reply not sent");
    }
}

/// Resolves once the turn is being stopped; never when it just ends.
async fn stopped(stopping: &mut watch::Receiver<bool>) {
    if stopping.wait_for(|stop| *stop).await.is_err() {
        std::future::pending::<()>().await;
    }
}
