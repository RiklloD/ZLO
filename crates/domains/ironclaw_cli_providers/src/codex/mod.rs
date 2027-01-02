// arch-exempt: large_file, +1 Stop line shared by every driver (bridge::stop_requested); the turn driver still awaits decomposition, plan #25
//! OpenAI's Codex CLI (`codex app-server`, JSON-RPC over stdio) as an
//! orchestrator runtime, on the user's own `codex login` (their ChatGPT
//! plan): `thread/start` on the first turn and `thread/resume` after,
//! `turn/start`, `turn/steer`, `turn/interrupt`.
//!
//! One app-server process per turn. Codex persists the thread itself; its
//! id is kept at `<state_dir>/threads/<session>.id`, which also marks the
//! session as started. Transcripts for `history` are IronClaw's journal.
//!
//! Tools fail closed. With a bridge, threads run in the `workspace-write`
//! sandbox with the `untrusted` approval policy: anything outside Codex's
//! known-safe read-only commands asks first, and every request becomes an
//! IronClaw approval through [`crate::permissions::decide_receipted`] (allow once or
//! decline; never "for session"). A thread whose profile is on "Full
//! access" runs with no sandbox and nothing asked instead (read at each
//! turn's start). Without a bridge the sandbox is
//! read-only and nothing is asked. With a bridge, each turn also gets the
//! bridge's loopback MCP route (orchestrator, history, memory and computer
//! use tools) through a per-turn `config` override and token; Codex's ask
//! before each of those calls is answered yes. Codex's own subagents (`multi_agent`)
//! are disabled: subagents are orchestrator threads (`t3_delegate`).
//! A thread with only ZLO's own tools (`ThreadRecord::host_tools_only`) runs
//! without any of Codex's ([`closed`]).
//!
//! While a turn runs, reply and reasoning-summary deltas, tool rows with
//! their streaming output and the turn's diff go to the bridge's live
//! state (`live.rs`). Review and compaction are `thread_action`s
//! (`actions.rs`); idle threads compact like Claude CLI threads do
//! (`compact.rs`).

mod actions;
mod asks;
mod closed;
mod command;
mod compact;
mod defaults;
mod failure;
mod fold;
pub(crate) mod import;
pub(crate) mod live;
mod notices;
mod plan;
mod server;
mod session;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use ironclaw_host_api::ids::ThreadId;
use ironclaw_orchestrator::model::{RuntimeId, ThreadRecord, ThreadScope, now_ms};
use ironclaw_orchestrator::runtime::*;
use serde_json::{Value, json};
use tokio::process::Child;
use tokio::sync::{mpsc, watch};

use crate::bridge::CliBridge;
use crate::bridge_tools::{CODEX_ROUTE_NAME, TurnMcpToken};
use crate::journal;
use crate::permissions::{self, PermissionRequest};
use crate::rpc::{self, Inbound, RpcClient, RpcError};
use crate::slot::{GroupGuard, ReportGuard};
use crate::steer_door::{Knock, Settled, SteerDoor, SteerPipe, SteerRequest, report_settlement};
use asks::Reply;
use fold::TurnFold;
use ironclaw_product_contracts::orchestration::{ThreadAction, ThreadActionOutcome};
use server::{close_server, connect, connect_bounded, handshake, spawn_app_server};

/// The Codex release the wire handling was checked against.
pub const EXPECTED_CLI_VERSION: &str = "0.180.0";

const COMMAND_TIMEOUT: Duration = Duration::from_secs(60);
/// How long a turn may wait on facts it can do without (the person's Codex
/// settings, when a limit resets).
const ASIDE_TIMEOUT: Duration = Duration::from_secs(5);
/// How often a turn the model had no capacity for is carried on by itself.
const CAPACITY_RETRIES: u32 = 5;
/// How many already-received messages a steer folds before its cut, at
/// most, before Stop is looked at again.
const DRAIN_BATCH: usize = 64;
/// How long a `turn/steer` may take before it is judged without its
/// answer (see `steer_door`): short, since the person's send waits on it.
const STEER_TIMEOUT: Duration = Duration::from_secs(15);
/// How long a `model/list` answer is reused.
const CATALOG_TTL: Duration = Duration::from_secs(600);
/// How often throttled live detail (output tails, the diff) is flushed.
const LIVE_FLUSH_EVERY: Duration = Duration::from_millis(400);

/// What a turn sends Codex: a prompt (`turn/start`) or a review
/// (`review/start`, findings as the answer).
#[derive(Debug)]
enum TurnKind {
    /// What the prompt carries for the context meter, recorded once Codex
    /// admitted the turn (`None`: the turn sends no notes).
    Prompt(Option<crate::context_meter::Delivery>),
    Review(ironclaw_product_contracts::orchestration::ReviewTarget),
}

#[derive(Debug, Clone)]
pub struct CodexConfig {
    /// Runtime and provider id (`codex`).
    pub runtime_id: String,
    pub display_name: String,
    pub binary: PathBuf,
    /// Working directory of every thread.
    pub work_dir: PathBuf,
    /// Thread-id files and transcripts.
    pub state_dir: PathBuf,
    /// Present once `codex login` ran.
    pub login_file: PathBuf,
    /// Reasoning effort sent with every turn; `None` keeps the model default.
    pub reasoning_effort: Option<String>,
}

impl CodexConfig {
    fn transcript(&self, session: &str) -> PathBuf {
        transcript_in(&self.state_dir, session)
    }

    fn thread_file(&self, session: &str) -> PathBuf {
        thread_file_in(&self.state_dir, session)
    }
}

/// IronClaw's transcript of a session (`HistoryMessage` per line).
pub(crate) fn transcript_in(state_dir: &Path, session: &str) -> PathBuf {
    state_dir
        .join("transcripts")
        .join(format!("{session}.jsonl"))
}

/// The Codex thread id a session resumes (`thread/resume`).
pub(crate) fn thread_file_in(state_dir: &Path, session: &str) -> PathBuf {
    state_dir.join("threads").join(format!("{session}.id"))
}

/// Where a session runs when it is not the shared work dir: an imported
/// terminal session's folder and its identity (`crate::workspace`).
pub(crate) fn cwd_file_in(state_dir: &Path, session: &str) -> PathBuf {
    state_dir.join("threads").join(format!("{session}.cwd"))
}

/// The driver's state folder (`~/.ironclaw/codex`).
pub fn state_dir(home: &Path) -> PathBuf {
    home.join(".ironclaw").join("codex")
}

/// What a steer or Stop needs from the running turn.
#[derive(Clone)]
struct LiveTurn {
    client: RpcClient,
    codex_thread: String,
    turn_id: String,
    /// IronClaw's run id, which gates are matched under.
    run_id: String,
}

type Door = Arc<SteerDoor<LiveTurn>>;

/// How long a turn bears with a provider in trouble (T3 Code's bounds).
#[derive(Debug, Clone, Copy)]
pub struct Patience {
    /// Codex says it tries again, and the model says nothing for this long:
    /// the turn ends failed instead of working forever.
    pub retrying: Duration,
    /// The first pause before a turn the model had no capacity for is
    /// carried on; each later one is twice as long, up to 30 s.
    pub pause: Duration,
}

impl Default for Patience {
    fn default() -> Self {
        Self {
            retrying: Duration::from_secs(600),
            pause: Duration::from_secs(2),
        }
    }
}

struct ActiveTurn {
    pgid: i32,
    door: Door,
    done: watch::Receiver<bool>,
}

/// What holds a thread's session (`slot.rs`): a turn (prompt or review),
/// published once its app-server runs, or a compaction (asked for now, or
/// idle), which a new turn or action stops instead of waiting for.
enum Holder {
    Turn(ActiveTurn),
    Compaction,
}

type Slots = crate::slot::Slots<Holder>;
type Claim = crate::slot::Claim<Holder>;

#[derive(Clone, Default)]
struct Catalog {
    at: Option<Instant>,
    models: Vec<String>,
    model_efforts: std::collections::BTreeMap<String, Vec<String>>,
}

#[derive(Clone, Default)]
struct ThreadFolder {
    work_dir: Option<PathBuf>,
    profile_dir: Option<PathBuf>,
}

pub struct CodexRuntime {
    id: RuntimeId,
    config: Arc<CodexConfig>,
    sink: Weak<dyn TurnEventSink>,
    // arch-exempt: optional_arc, a host without the gateway keeps the sandbox read-only, plan #25
    bridge: Option<Arc<CliBridge>>,
    /// One holder per session at a time: a turn, a thread action or an
    /// idle compaction, from its admission until its app-server has exited.
    active: Slots,
    catalog: Arc<tokio::sync::Mutex<Catalog>>,
    primed: crate::Primed,
    /// What each thread's agent was sent, for the context meter.
    sent: Arc<crate::context_meter::SentContexts>,
    /// How long a `turn/steer` waits for its answer ([`STEER_TIMEOUT`]).
    steer_timeout: Duration,
    /// How long one frame may take to go onto the server's stdin.
    write_timeout: Duration,
    /// Idle compaction timers, one per thread (see `compact.rs`).
    compactor: Arc<compact::IdleCompactor>,
    /// How the profile's skills are listed and their reads counted.
    skills: Arc<crate::skill_listing::CliSkills>,
    /// Per-thread working folder (bound worktree and/or profile folder), kept
    /// so steers and review actions stay in the same folder.
    work_dirs: Mutex<HashMap<ThreadId, ThreadFolder>>,
    efforts: crate::last_effort::LastEfforts,
    patience: Patience,
    /// MCP servers of the person's whose failed start was told.
    told_servers: Arc<notices::ToldServers>,
}

impl CodexRuntime {
    pub fn new(
        config: CodexConfig,
        sink: Weak<dyn TurnEventSink>,
        bridge: Option<Arc<CliBridge>>,
    ) -> Result<Self, ironclaw_orchestrator::error::OrchestratorError> {
        let config_runtime_id = config.runtime_id.clone();
        Ok(Self {
            id: RuntimeId::new(config.runtime_id.clone())?,
            config: Arc::new(config),
            sink,
            bridge,
            active: Slots::default(),
            catalog: Arc::new(tokio::sync::Mutex::new(Catalog::default())),
            primed: crate::Primed::default(),
            sent: Arc::default(),
            steer_timeout: STEER_TIMEOUT,
            write_timeout: rpc::WRITE_TIMEOUT,
            compactor: Arc::default(),
            skills: Arc::new(crate::skill_listing::CliSkills::new(
                crate::skill_listing::CliSkillUsage::default(),
                &config_runtime_id,
            )),
            work_dirs: Mutex::new(HashMap::new()),
            efforts: Default::default(),
            patience: Patience::default(),
            told_servers: Arc::default(),
        })
    }

    /// List the profile's skills from the shared skill usage ledger (the
    /// default lists every skill in full).
    pub fn with_skill_usage(mut self, usage: crate::skill_listing::CliSkillUsage) -> Self {
        self.skills = Arc::new(crate::skill_listing::CliSkills::new(
            usage,
            &self.config.runtime_id,
        ));
        self
    }

    /// Bound one write to the server's stdin (default 30 s); a write past it
    /// closes the server's input and ends the turn. Tests shorten it.
    pub fn with_write_timeout(mut self, timeout: Duration) -> Self {
        self.write_timeout = timeout;
        self
    }

    /// Bound how long a steer waits for `turn/steer`'s answer (default
    /// [`STEER_TIMEOUT`]); tests shorten it.
    pub fn with_steer_timeout(mut self, timeout: Duration) -> Self {
        self.steer_timeout = timeout;
        self
    }

    /// Bear with a provider in trouble for this long (tests shorten it).
    pub fn with_patience(mut self, patience: Patience) -> Self {
        self.patience = patience;
        self
    }

    /// Reserve `thread`'s session: a running compaction is stopped first
    /// (and waited for), then the slot is claimed, as a compaction when
    /// `compaction`, else unpublished for the turn `spawn_turn` fills in.
    /// `None` while a turn or a review holds it.
    async fn admit(&self, thread: &ThreadId, compaction: bool) -> Option<Claim> {
        // Only a compaction yields; a turn or a review keeps the session.
        let compacting = self
            .active
            .with_turn(thread, |h| matches!(h, Holder::Compaction));
        if self.active.held(thread) && compacting != Some(true) {
            return None;
        }
        self.compactor.preempt(thread).await;
        if compaction {
            self.active.claim_as(thread, Holder::Compaction)
        } else {
            self.active.claim(thread)
        }
    }

    /// End a turn a Stop cancelled before its app-server did anything.
    fn report_cancelled(&self, claim: Claim, thread: &ThreadRecord, run_id: &str) {
        let (sink, thread) = (self.sink.clone(), thread.thread_id.clone());
        crate::slot::report_cancelled(claim, sink, thread, run_id.to_string());
    }

    fn spawn_server(&self, cwd: &Path) -> Result<(Child, i32), RuntimeError> {
        spawn_app_server(&self.config, cwd)
    }

    async fn spawn_turn(
        &self,
        thread: &ThreadRecord,
        text: &str,
        context: TurnContext,
        effort: Option<&str>,
        kind: TurnKind,
        claim: Claim,
    ) -> Result<String, RuntimeError> {
        let session = thread
            .native_session_id
            .clone()
            .ok_or_else(|| RuntimeError::Rejected("thread has no codex session".into()))?;
        tokio::fs::create_dir_all(&self.config.work_dir)
            .await
            .map_err(|e| RuntimeError::Unavailable(format!("work dir: {}", e.kind())))?;
        // A bound worktree wins; else an imported session resumes in its own
        // folder (or not at all); else the profile's folder; else the default.
        let folder = self
            .work_dirs
            .lock()
            .ok()
            .and_then(|m| m.get(&thread.thread_id).cloned())
            .unwrap_or_default();
        let cwd = match folder.work_dir {
            Some(dir) => dir,
            None => match crate::workspace::resolve(&cwd_file_in(&self.config.state_dir, &session))
                .await?
            {
                Some(dir) => dir,
                None => folder
                    .profile_dir
                    .unwrap_or_else(|| self.config.work_dir.clone()),
            },
        };
        #[cfg(test)]
        crate::slot::PrepGate::pass().await;
        let run_id = uuid::Uuid::new_v4().to_string();
        // A Stop while the turn prepared: the app-server is never launched.
        if claim.is_cancelled() {
            self.report_cancelled(claim, thread, &run_id);
            return Ok(run_id);
        }
        let (mut child, pgid) = self.spawn_server(&cwd)?;
        // Ends the server's whole group on every exit that skips the turn's
        // own teardown: an early return, a panic or a dropped task.
        let mut group = GroupGuard::new(pgid, "codex: dropped server group");
        let (client, inbound, stderr) = connect_bounded(&mut child, pgid, self.write_timeout)?;

        let cancelled = claim.cancel_flag();
        let (door, steer_rx) = SteerDoor::new();
        let door: Door = Arc::new(door);
        let (done_tx, done_rx) = watch::channel(false);
        let published = claim.fill(Holder::Turn(ActiveTurn {
            pgid,
            door: Arc::clone(&door),
            done: done_rx,
        }));
        if !published {
            // Stopped while the server spawned: end it before it does anything.
            drop((client, inbound));
            close_server(&mut child, pgid).await;
            group.disarm();
            self.report_cancelled(claim, thread, &run_id);
            return Ok(run_id);
        }
        let turn = Turn {
            config: Arc::clone(&self.config),
            session,
            cwd,
            model: thread.model.clone(),
            closed: thread.host_tools_only(),
            text: text.to_string(),
            context,
            effort: effort.map(str::to_string),
            cancelled,
            door,
            steer_rx: Some(steer_rx),
            steer_timeout: self.steer_timeout,
            bridge: self.bridge.clone(),
            sink: self.sink.clone(),
            thread_id: thread.thread_id.clone(),
            run_id: run_id.clone(),
            kind,
            skills: Arc::clone(&self.skills),
            skill_reads: std::sync::Mutex::new(self.skills.watch(&thread.thread_id)),
            route_granted: AtomicBool::new(false),
            patience: self.patience,
            told_servers: Arc::clone(&self.told_servers),
            file_changes: Mutex::default(),
        };
        let idle = compact::IdleArm::new(self, thread);
        let bridge = self.bridge.clone();
        let sink = self.sink.clone();
        let thread_id = thread.thread_id.clone();
        let run = run_id.clone();
        let folder = turn.cwd.clone();
        // With `claim` and `group`, the turn's teardown however its task
        // ends: a panic or a dropped task still frees the session, ends the
        // server, closes the live turn and reports the turn failed; `stop`'s
        // waiters wake as `done_tx` drops.
        let mut report = ReportGuard::new(
            sink.clone(),
            bridge.clone(),
            thread_id.clone(),
            run.clone(),
            "codex",
        );
        tokio::spawn(async move {
            if let Some(sink) = sink.upgrade() {
                sink.turn_started(&thread_id, Some(run.clone()), now_ms())
                    .await;
            }
            if let Some(bridge) = &bridge {
                bridge.turn_started(&thread_id, &run);
                bridge.turn_works_in(&thread_id, &run, &folder);
            }
            let (outcome, telemetry, steers) = turn.run(client, inbound).await;
            let exit = close_server(&mut child, pgid).await;
            let outcome = server::explain_exit(outcome, exit, &stderr);
            group.disarm();
            // Steers held for a start that never came go back to the engine
            // before the turn is reported (and before the session frees).
            let outcome = report_settlement(
                &sink,
                &thread_id,
                &run,
                steers.unread,
                steers.unconfirmed,
                outcome,
            )
            .await;
            // The server is gone: close the live turn and free the session
            // before the engine hears, as it may start the next turn at once.
            if let Some(bridge) = &bridge {
                bridge.turn_ended(
                    &thread_id,
                    &run,
                    outcome.status.as_str(),
                    outcome.error.as_deref(),
                );
            }
            drop(claim);
            let context_used = telemetry.as_ref().and_then(|t| t.context_used);
            let status = outcome.status;
            let sink = sink.upgrade();
            if let (Some(sink), Some(telemetry)) = (&sink, telemetry) {
                sink.turn_telemetry(&thread_id, telemetry, now_ms()).await;
            }
            // The normal report follows: the guard stands down only now.
            report.disarm();
            if let Some(sink) = sink {
                sink.turn_finished(&thread_id, Some(run), outcome, now_ms())
                    .await;
            }
            // Wakes `stop`'s waiters, if any.
            done_tx.send_replace(true);
            idle.arm(status, context_used);
        });
        Ok(run_id)
    }

    /// What `read` needs from the thread's running turn, if one runs.
    fn turn<R>(&self, thread: &ThreadId, read: impl FnOnce(&ActiveTurn) -> R) -> Option<R> {
        let read = |holder: &Holder| match holder {
            Holder::Turn(turn) => Some(read(turn)),
            Holder::Compaction => None,
        };
        self.active.with_turn(thread, read).flatten()
    }

    fn door(&self, thread: &ThreadId) -> Option<Door> {
        self.turn(thread, |turn| Arc::clone(&turn.door))
    }

    /// `turn/interrupt`, then the process group if the turn does not settle
    /// within the grace period. Waits until the turn is reported.
    async fn stop(&self, thread: &ThreadId) {
        // Sets the turn's cancelled flag; a turn still preparing never runs.
        // A compaction holding the session is the caller's to preempt.
        if !self.active.stop_admitted(thread).await {
            return;
        }
        let Some((pgid, mut done)) = self.turn(thread, |t| (t.pgid, t.done.clone())) else {
            return;
        };
        // Queued under the door's lock: no steer is queued after it.
        let interrupt = self.door(thread).and_then(|door| {
            door.interrupt(|live| {
                let params = json!({"threadId": live.codex_thread, "turnId": live.turn_id});
                live.client.start_request("turn/interrupt", params)
            })
        });
        match interrupt {
            Some(Ok(reply)) => {
                if let Err(error) = reply.wait(rpc::KILL_GRACE).await {
                    tracing::debug!(error = %error.label(), "codex: interrupt not admitted");
                }
            }
            Some(Err(error)) => {
                tracing::debug!(error = %error.label(), "codex: interrupt not sent");
            }
            None => {}
        }
        if tokio::time::timeout(rpc::KILL_GRACE, done.wait_for(|d| *d))
            .await
            .is_ok()
        {
            return;
        }
        if let Err(error) = ironclaw_host_os::process::terminate_group(pgid) {
            tracing::debug!(%error, "codex: SIGTERM failed");
        }
        if tokio::time::timeout(rpc::KILL_GRACE, done.wait_for(|d| *d))
            .await
            .is_err()
        {
            if let Err(error) = ironclaw_host_os::process::kill_group(pgid) {
                tracing::debug!(%error, "codex: SIGKILL failed");
            }
            #[expect(
                clippy::let_underscore_must_use,
                reason = "sender dropped means the turn task ended"
            )]
            let _ = done.wait_for(|d| *d).await;
        }
    }

    /// `model/list` from a short-lived app-server, cached for [`CATALOG_TTL`].
    async fn models(&self) -> Catalog {
        let mut cached = self.catalog.lock().await;
        if cached.at.is_some_and(|at| at.elapsed() < CATALOG_TTL) && !cached.models.is_empty() {
            return cached.clone();
        }
        match self.probe().await {
            Ok((models, model_efforts)) if !models.is_empty() => {
                *cached = Catalog {
                    at: Some(Instant::now()),
                    models,
                    model_efforts,
                };
            }
            Ok(_) => tracing::debug!("codex: model list returned empty"),
            Err(error) => tracing::debug!(%error, "codex: model list unavailable"),
        }
        cached.clone()
    }

    async fn probe(
        &self,
    ) -> Result<(Vec<String>, std::collections::BTreeMap<String, Vec<String>>), String> {
        tokio::fs::create_dir_all(&self.config.work_dir)
            .await
            .map_err(|e| format!("work dir: {}", e.kind()))?;
        let (mut child, pgid) = self
            .spawn_server(&self.config.work_dir)
            .map_err(|e| e.to_string())?;
        let rows = async {
            const MAX_MODEL_PAGES: usize = 20;
            let (client, _inbound) = connect(&mut child, pgid).map_err(|e| e.to_string())?;
            handshake(&client).await.map_err(|e| e.label())?;
            let mut pages = Vec::new();
            let mut cursor: Option<String> = None;
            for _ in 0..MAX_MODEL_PAGES {
                let params = match &cursor {
                    Some(c) => json!({ "cursor": c }),
                    None => json!({}),
                };
                let list = client
                    .request("model/list", params, Duration::from_secs(15))
                    .await
                    .map_err(|e| e.label())?;
                let next = list
                    .get("nextCursor")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                pages.push(list);
                match next {
                    Some(next_cursor) if cursor.as_deref() != Some(next_cursor.as_str()) => {
                        cursor = Some(next_cursor);
                    }
                    _ => break,
                }
            }
            Ok::<_, String>((
                fold::model_rows_pages(&pages).0,
                fold::model_efforts(&pages),
            ))
        }
        .await;
        rpc::end_group(&mut child, pgid, rpc::KILL_GRACE).await;
        rows
    }
}

/// What goes ahead of a turn's prompt, never journaled.
#[derive(Default)]
struct TurnContext {
    /// Session notes (a thread's first turn here), this turn's notes, memory.
    notes: Option<String>,
    /// The session notes alone, when `notes` lacks them: a Codex thread that
    /// had to start over needs them again.
    if_fresh: Option<String>,
    /// Another agent handed this turn over; nobody asked for Fast.
    delegated: bool,
}

struct Turn {
    config: Arc<CodexConfig>,
    /// IronClaw's session key (`native_session_id`).
    session: String,
    /// The thread's working directory: the shared work dir, or an imported
    /// session's own folder (checked before the turn started).
    cwd: PathBuf,
    model: Option<String>,
    /// The agent has only ZLO's own tools.
    closed: bool,
    text: String,
    context: TurnContext,
    /// The thread's effort pick; over the configured default.
    effort: Option<String>,
    cancelled: Arc<AtomicBool>,
    door: Door,
    /// Where the door's steers arrive; taken by `run`.
    steer_rx: Option<mpsc::UnboundedReceiver<SteerRequest>>,
    steer_timeout: Duration,
    // arch-exempt: optional_arc, a host without the gateway asks nothing, plan #25
    bridge: Option<Arc<CliBridge>>,
    sink: Weak<dyn TurnEventSink>,
    thread_id: ThreadId,
    run_id: String,
    kind: TurnKind,
    skills: Arc<crate::skill_listing::CliSkills>,
    /// Which shown skills' SKILL.md this turn read.
    skill_reads: std::sync::Mutex<crate::skill_listing::SkillReadWatch>,
    /// This turn registered ZLO's route with Codex (a token was minted and
    /// sent): only then is a tool-call ask from `ironclaw` ZLO's own.
    route_granted: AtomicBool,
    patience: Patience,
    told_servers: Arc<notices::ToldServers>,
    /// The changes of each patch being applied, by item: Codex's ask names
    /// only the item.
    file_changes: Mutex<HashMap<String, Value>>,
}

/// What a turn folds Codex's messages into.
struct Folds {
    turn: TurnFold,
    live: live::LiveFold,
    notices: notices::Notices,
}

/// The Codex thread a turn runs in.
struct OpenThread {
    id: String,
    /// What goes ahead of the prompt.
    context: Option<String>,
    defaults: defaults::Defaults,
}

type Telemetry = Option<ironclaw_orchestrator::telemetry::TurnTelemetry>;

impl Turn {
    /// Drive the turn, then close its door (dropping every handle, so the
    /// server sees stdin close). Also returns the steers it never
    /// delivered: held for a start that never came, or refused.
    async fn run(
        mut self,
        client: RpcClient,
        inbound: mpsc::UnboundedReceiver<Inbound>,
    ) -> (TurnOutcome, Telemetry, Settled) {
        let mut steers = self
            .steer_rx
            .take()
            .unwrap_or_else(|| mpsc::unbounded_channel().1);
        let mut unread = Settled::default();
        let (outcome, telemetry) = self.drive(client, inbound, &mut steers, &mut unread).await;
        // A turn that never reached its loop: what it held goes back.
        let mut pipe = SteerPipe::new(&self.run_id, self.steer_timeout, Box::new(|_| true));
        if self.cancelled.load(Ordering::SeqCst) || self.door.stopping() {
            pipe.stop();
        }
        let mut settled = pipe.finish(&self.door, &mut steers, true).await;
        settled.entries.clear();
        unread.extend(settled);
        let reads = self
            .skill_reads
            .lock()
            .map(|mut w| std::mem::take(&mut *w))
            .unwrap_or_default(); // silent-ok: a poisoned watch only follows a panic elsewhere
        self.skills.record(reads).await;
        (outcome, telemetry, unread)
    }

    /// Settled steers: their entries into the transcript, in order; read
    /// acknowledgements to the engine; the held ones that never reached Codex
    /// back to the engine.
    async fn record(&self, transcript: &Path, mut settled: Settled, steers: &mut Settled) {
        if !settled.entries.is_empty() {
            journal::append(transcript, &settled.entries).await;
        }
        if !settled.read.is_empty()
            && let Some(sink) = self.sink.upgrade()
        {
            for id in settled.read.drain(..) {
                if let Ok(steer_id) = ironclaw_orchestrator::runtime::SteerId::new(id) {
                    sink.steer_updated(
                        &self.thread_id,
                        &self.run_id,
                        &steer_id,
                        ironclaw_orchestrator::runtime::SteerReadState::Read,
                        now_ms(),
                    )
                    .await;
                }
            }
        }
        settled.entries.clear();
        steers.extend(settled);
    }

    /// Read at each turn's open: a switch to or from "Full access" reaches
    /// the sandbox on the thread's next turn.
    async fn policy(&self) -> (&'static str, &'static str) {
        let full_access = match &self.bridge {
            Some(bridge) => bridge.profile_full_access(&self.thread_id).await,
            None => false,
        };
        session_policy(self.bridge.is_some(), full_access)
    }

    /// One message from Codex, folded and shown. `true` once the turn has
    /// completed.
    async fn on_inbound(
        &self,
        client: &RpcClient,
        codex_thread: &str,
        root: &str,
        folds: &mut Folds,
        message: Inbound,
    ) -> bool {
        let Folds {
            turn: fold,
            live,
            notices,
        } = folds;
        match message {
            Inbound::Notification { method, params } => {
                if params
                    .get("threadId")
                    .and_then(Value::as_str)
                    .is_some_and(|t| t != codex_thread)
                {
                    return false;
                }
                self.keep_file_change(&method, &params);
                notices.push(&self.told_servers, &self.thread_id, &method, &params);
                let steps = live.push(&method, &params);
                live::apply(
                    self.bridge.as_deref(),
                    &self.thread_id,
                    &self.run_id,
                    root,
                    steps,
                );
                plan::on_notification(
                    self.bridge.as_deref(),
                    &self.thread_id,
                    &self.run_id,
                    fold.turn_id.as_deref(),
                    &method,
                    &params,
                );
                if let Ok(mut reads) = self.skill_reads.lock() {
                    reads.push_codex(&method, &params);
                }
                fold.push(&method, &params)
            }
            Inbound::Request { id, method, params } => {
                self.answer_request(client, id, &method, &params);
                false
            }
        }
    }

    async fn drive(
        &self,
        client: RpcClient,
        mut inbound: mpsc::UnboundedReceiver<Inbound>,
        steers: &mut mpsc::UnboundedReceiver<SteerRequest>,
        unread: &mut Settled,
    ) -> (TurnOutcome, Telemetry) {
        let mut folds = Folds {
            turn: TurnFold::default(),
            live: live::LiveFold::default(),
            notices: notices::Notices::default(),
        };
        // The bridge's tools (orchestrator, history, memory, computer use)
        // for this turn only: revoked when `drive` returns.
        let mcp = TurnMcpToken::mint(self.bridge.as_ref(), &self.thread_id, &self.run_id);
        self.route_granted.store(mcp.is_some(), Ordering::SeqCst);
        // Codex asks before each call of the route: a computer-use call no
        // ask decided is refused there (`decision_ledger`).
        if let (Some(bridge), Some(_)) = (self.bridge.as_deref(), mcp.as_ref()) {
            bridge.asks_each_call(&crate::bridge::SessionGrant {
                thread_id: self.thread_id.clone(),
                run_id: self.run_id.clone(),
            });
        }
        let opened = match self.open(&client, &mut folds.turn, mcp.as_ref()).await {
            Ok(opened) => opened,
            Err(error) => return (open_failed(&error), None),
        };
        let codex_thread = opened.id.clone();
        if self.cancelled.load(Ordering::SeqCst) {
            return (TurnOutcome::ended(TurnEndStatus::Cancelled, None), None);
        }
        let transcript = self.config.transcript(&self.session);
        let root = session::workspace_root(&self.cwd).await;
        let user_row = HistoryMessage {
            run_id: Some(self.run_id.clone()),
            ..journal::message(HistoryRole::User, self.text.clone(), Vec::new())
        };
        // What the person typed is kept even when Codex refuses it; a
        // review's request only once Codex admitted it.
        if matches!(self.kind, TurnKind::Prompt(_)) {
            journal::append(&transcript, std::slice::from_ref(&user_row)).await;
        }

        let mut turn_id = match self.start(&client, &opened).await {
            Some(Ok(id)) => id,
            Some(Err(error)) => {
                return (TurnOutcome::ended(TurnEndStatus::Failed, Some(error)), None);
            }
            // Stop reached the turn first: its prompt is never sent.
            None => return (TurnOutcome::ended(TurnEndStatus::Cancelled, None), None),
        };
        folds.turn.turn_id = Some(turn_id.clone());
        // Codex took the prompt: what it carried is what the meter reports.
        if let TurnKind::Prompt(Some(delivery)) = &self.kind {
            delivery.delivered();
        }
        // Which native turn this run is, and where it works: Review's
        // workspace check reads the root back.
        self.record_turn(&turn_id, &root).await;
        if !matches!(self.kind, TurnKind::Prompt(_)) {
            journal::append(&transcript, std::slice::from_ref(&user_row)).await;
        }
        // Stop can interrupt the turn from here on, and steers (held ones
        // first, in order) go to it from the loop below.
        let live_turn = LiveTurn {
            client: client.clone(),
            codex_thread: codex_thread.clone(),
            turn_id: turn_id.clone(),
            run_id: self.run_id.clone(),
        };
        if !self.door.open(live_turn) {
            // Stop came while `turn/start` was in flight and found no turn
            // to interrupt: interrupt it now that it has an id.
            self.interrupt(&client, &codex_thread, &turn_id).await;
        }
        // Codex answers `turn/steer` with the turn it joined; any answer
        // to an `expectedTurnId` request is for this turn.
        let mut pipe = SteerPipe::new(&self.run_id, self.steer_timeout, Box::new(|_| true));

        folds.live = live::LiveFold::for_turn(Some(turn_id.clone()));
        let mut flush = tokio::time::interval(LIVE_FLUSH_EVERY);
        let mut done = false;
        let mut lost_input = false;
        let mut gave_up = false;
        let mut retries = 0;
        // A steer that came while the turn waited for capacity.
        let mut early: Option<SteerRequest> = None;
        loop {
            if done {
                // The model had no capacity: Codex's history holds the prompt
                // and the work so far, so the turn goes on from there.
                if folds.turn.failure() != Some(failure::Class::Overloaded)
                    || lost_input
                    || gave_up
                    || retries >= CAPACITY_RETRIES
                {
                    break;
                }
                retries += 1;
                if !self.wait_for_capacity(retries, steers, &mut early).await {
                    break;
                }
                let Some(Ok(next)) = self.continue_turn(&client, &opened).await else {
                    break;
                };
                turn_id = next;
                folds.turn.carry_on(turn_id.clone());
                folds.live = live::LiveFold::for_turn(Some(turn_id.clone()));
                self.door.update(|live| live.turn_id = turn_id.clone());
                self.record_turn(&turn_id, &root).await;
                if self.door.stopping() {
                    // Stop interrupted the turn before this one.
                    self.interrupt(&client, &codex_thread, &turn_id).await;
                }
                done = false;
            }
            tokio::select! {
                message = inbound.recv() => match message {
                    Some(message) => {
                        done = self.on_inbound(&client, &codex_thread, &root, &mut folds, message).await;
                    }
                    None => done = true,
                },
                // The next steer. Stop's flag is looked at again where the
                // frame is queued (under the door's lock).
                Some(request) = next_steer(&mut early, steers), if !self.cancelled.load(Ordering::SeqCst) => {
                    let input = codex_input(&request.steer.text, &request.steer.text).await;
                    // Fold what Codex already sent, so the cut is where its
                    // reply really stands (a bounded batch: Stop is looked
                    // at again right after).
                    for _ in 0..DRAIN_BATCH {
                        if done {
                            break;
                        }
                        match inbound.try_recv() {
                            Ok(message) => {
                                done = self.on_inbound(&client, &codex_thread, &root, &mut folds, message).await;
                            }
                            Err(_) => break,
                        }
                    }
                    if self.door.stopping() {
                        pipe.stop();
                    }
                    if done || self.door.stopping() {
                        let settled = pipe.refuse(request);
                        self.record(&transcript, settled, unread).await;
                        continue;
                    }
                    let segment = folds.turn.take_segment();
                    let params = json!({
                        "threadId": codex_thread,
                        "expectedTurnId": turn_id,
                        "input": input,
                    });
                    let started = self
                        .door
                        .submit(|live| live.client.start_request_acked("turn/steer", params));
                    let settled = pipe.sent(request, segment, started);
                    self.record(&transcript, settled, unread).await;
                }
                event = pipe.event(), if pipe.busy() => {
                    // Past Stop, nothing not delivered is queued again.
                    if self.door.stopping() {
                        pipe.stop();
                    }
                    let settled = pipe.on_event(event);
                    self.record(&transcript, settled, unread).await;
                }
                _ = flush.tick() => {
                    if let Some(bridge) = &self.bridge {
                        bridge.flush_details(&self.thread_id, &self.run_id);
                    }
                    if folds.turn.give_up_retrying(self.patience.retrying) {
                        self.interrupt(&client, &codex_thread, &turn_id).await;
                        gave_up = true;
                        done = true;
                    }
                }
                // Codex can no longer be reached: end the turn now.
                () = client.writer_failed() => {
                    lost_input = true;
                    done = true;
                }
            }
        }
        if lost_input {
            tracing::debug!("codex: input to the server failed; turn ended");
        }

        // The turn is over: the door closes, steers still in flight settle
        // (their rows before the final reply), unsent ones are refused.
        let stopped = self.cancelled.load(Ordering::SeqCst) || self.door.stopping();
        if stopped {
            pipe.stop();
        }
        if let Some(request) = early.take() {
            let settled = pipe.refuse(request);
            self.record(&transcript, settled, unread).await;
        }
        let settled = pipe.finish(&self.door, steers, stopped).await;
        self.record(&transcript, settled, unread).await;
        let Folds {
            turn: mut fold,
            mut notices,
            ..
        } = folds;
        if fold.wants_limit_reading() && !lost_input {
            fold.limit_reading = defaults::limit_reading(&client)
                .await
                .or(fold.limit_reading);
        }
        let rejected = fold.failure() == Some(failure::Class::HistoryRejected);
        let mut outcome = fold.outcome(self.cancelled.load(Ordering::SeqCst));
        if stopped && fold.failure() == Some(failure::Class::Overloaded) {
            // Stopped while it waited for capacity.
            outcome = TurnOutcome::ended(TurnEndStatus::Cancelled, None);
        }
        if let Some(why) = notices.stopped_by.take()
            && !stopped
            && outcome.status == TurnEndStatus::Cancelled
        {
            outcome = TurnOutcome::ended(TurnEndStatus::Interrupted, Some(why));
        }
        if lost_input && outcome.status == TurnEndStatus::Completed {
            outcome = TurnOutcome::ended(
                TurnEndStatus::Failed,
                Some("codex: the server stopped taking input".into()),
            );
        }
        let told = notices
            .take()
            .into_iter()
            .map(|notice| journal::message(HistoryRole::System, notice, Vec::new()));
        let entries: Vec<HistoryMessage> = told
            .chain(fold.final_entries())
            .map(|entry| HistoryMessage {
                run_id: Some(self.run_id.clone()),
                ..entry
            })
            .collect();
        if !entries.is_empty() {
            journal::append(&transcript, &entries).await;
        }
        if rejected {
            // Every later turn would send the same history and fail again.
            retire_thread(&self.config, &self.session).await;
        }
        (outcome, fold.telemetry(&self.config.runtime_id))
    }

    async fn record_turn(&self, turn_id: &str, root: &str) {
        let record = session::turn_record(&self.run_id, turn_id, root);
        if let Err(error) = session::append(&self.config.state_dir, &self.session, &record).await {
            tracing::debug!(%error, "codex: turn not recorded");
        }
    }

    async fn interrupt(&self, client: &RpcClient, codex_thread: &str, turn_id: &str) {
        let params = json!({"threadId": codex_thread, "turnId": turn_id});
        if let Err(error) = client
            .request("turn/interrupt", params, rpc::KILL_GRACE)
            .await
        {
            tracing::debug!(error = %error.label(), "codex: late interrupt not admitted");
        }
    }

    /// Wait before the `attempt`th try for capacity. A message of the
    /// person's ends the wait (it joins the turn as it goes on, `early`).
    /// `false` once Stop has reached the turn.
    async fn wait_for_capacity(
        &self,
        attempt: u32,
        steers: &mut mpsc::UnboundedReceiver<SteerRequest>,
        early: &mut Option<SteerRequest>,
    ) -> bool {
        let pause = self.patience.pause * 2u32.saturating_pow(attempt.saturating_sub(1));
        let over = tokio::time::sleep(pause.min(Duration::from_secs(30)));
        tokio::pin!(over);
        let mut look = tokio::time::interval(Duration::from_millis(100));
        loop {
            if self.cancelled.load(Ordering::SeqCst) || self.door.stopping() {
                return false;
            }
            tokio::select! {
                () = &mut over => return true,
                Some(request) = next_steer(early, steers) => {
                    *early = Some(request);
                    return true;
                }
                _ = look.tick() => {}
            }
        }
    }

    /// Remember what a patch would change while Codex asks about it.
    fn keep_file_change(&self, method: &str, params: &Value) {
        let item = &params["item"];
        let (Some("fileChange"), Some(id)) = (item["type"].as_str(), item["id"].as_str()) else {
            return;
        };
        let Ok(mut changes) = self.file_changes.lock() else {
            return;
        };
        match method {
            "item/started" => {
                changes.insert(id.to_string(), item["changes"].clone());
            }
            "item/completed" => {
                changes.remove(id);
            }
            _ => {}
        }
    }

    /// `turn/start` with the prompt, or `review/start` for a review: the
    /// turn's id, or why Codex refused it.
    /// `None` when Stop reached the turn first: the frame is queued under the
    /// door's lock, so it goes out before Stop or never.
    async fn start(
        &self,
        client: &RpcClient,
        opened: &OpenThread,
    ) -> Option<Result<String, String>> {
        let (method, params) = match &self.kind {
            TurnKind::Review(target) => {
                ("review/start", actions::review_params(&opened.id, target))
            }
            _ => {
                let text = crate::with_context(&self.text, opened.context.as_deref());
                let input = codex_input(&text, &self.text).await;
                ("turn/start", self.start_params(opened, input))
            }
        };
        self.request_turn(client, method, params).await
    }

    /// Carry the failed turn on from Codex's own history: no input, so the
    /// prompt is not sent twice.
    async fn continue_turn(
        &self,
        client: &RpcClient,
        opened: &OpenThread,
    ) -> Option<Result<String, String>> {
        let params = self.start_params(opened, json!([]));
        self.request_turn(client, "turn/start", params).await
    }

    async fn request_turn(
        &self,
        client: &RpcClient,
        method: &str,
        params: Value,
    ) -> Option<Result<String, String>> {
        let queued = self.door.start(|| client.start_request(method, params))?;
        let admitted = match queued {
            Ok(reply) => reply.wait(COMMAND_TIMEOUT).await,
            Err(error) => Err(error),
        };
        Some(match admitted {
            Ok(reply) => reply["turn"]["id"]
                .as_str()
                .map(str::to_string)
                .ok_or_else(|| "codex refused the turn (no turn id)".into()),
            Err(RpcError::Closed) => Err(server::EXITED.into()),
            Err(error) => Err(refused("codex refused the turn", &error)),
        })
    }

    fn start_params(&self, opened: &OpenThread, input: Value) -> Value {
        let mut params = json!({"threadId": opened.id, "input": input});
        if let Some(model) = &self.model {
            params["model"] = json!(model);
        }
        if let Some(effort) = self
            .effort
            .as_ref()
            .or(self.config.reasoning_effort.as_ref())
        {
            params["effort"] = json!(effort);
        }
        params["summary"] = json!(opened.defaults.summary);
        if self.context.delegated && opened.defaults.fast {
            params["serviceTierForTurn"] = json!("default");
        }
        params
    }

    /// `initialize`, then resume the saved Codex thread or start one, in
    /// the sandbox and approval policy above.
    async fn open(
        &self,
        client: &RpcClient,
        fold: &mut TurnFold,
        mcp: Option<&TurnMcpToken>,
    ) -> Result<OpenThread, RpcError> {
        let opened = open_session(
            client,
            &self.config,
            &OpenAs {
                session: &self.session,
                cwd: &self.cwd,
                model: self.model.as_deref(),
                policy: match self.closed {
                    true => closed::POLICY,
                    false => self.policy().await,
                },
                closed: self.closed,
                mcp,
                start_over: true,
            },
        )
        .await?;
        fold.model = opened.model;
        // A thread that had one before and starts over: Codex lost it, or
        // could no longer send it to the model.
        let recap = if opened.fresh {
            self.recap().await
        } else {
            None
        };
        let context = match recap {
            Some(recap) => crate::join_notes([
                self.context.if_fresh.clone(),
                Some(recap),
                self.context.notes.clone(),
            ]),
            None => self.context.notes.clone(),
        };
        Ok(OpenThread {
            id: opened.id,
            context,
            defaults: defaults::Defaults::read(client, &self.cwd).await,
        })
    }

    /// The conversation so far, for a Codex thread that knows none of it.
    async fn recap(&self) -> Option<String> {
        let transcript = self.config.transcript(&self.session);
        // Nothing said yet, or no plain file (a stuck one never answers).
        let said = tokio::fs::metadata(&transcript).await;
        if !said.is_ok_and(|file| file.is_file() && file.len() > 0) {
            return None;
        }
        let mut history = journal::read(&transcript, crate::antigravity::RECAP_MESSAGES)
            .await
            .unwrap_or_default(); // silent-ok: a missing recap only costs the agent context
        history.retain(|m| !m.hidden && !m.text.trim().is_empty());
        (!history.is_empty()).then(|| crate::antigravity::recap_text(&history))
    }

    /// Server requests: approvals go through the shared seam; everything a
    /// person would have to answer mid-turn is declined.
    fn answer_request(&self, client: &RpcClient, id: Value, method: &str, params: &Value) {
        if asks::spawn_route_ask(self, client, &id, method, params) {
            return;
        }
        if self.closed {
            closed::refuse(client, &id, method);
            return;
        }
        if plan::answer_question(
                self.bridge.as_ref(),
                client,
                &self.thread_id,
                &self.run_id,
                &id,
                method,
                params,
            )
        {
            return;
        }
        let approval = match method {
            "item/commandExecution/requestApproval" => Some((
                "shell".to_string(),
                params
                    .get("command")
                    .and_then(Value::as_str)
                    .map(command::without_shell),
                Reply::V2,
            )),
            "item/permissions/requestApproval" => Some((
                "more access".to_string(),
                asks::access_subject(&params["permissions"]),
                Reply::Permissions,
            )),
            "item/fileChange/requestApproval" => Some((
                "apply_patch".to_string(),
                params
                    .get("grantRoot")
                    .or_else(|| params.get("reason"))
                    .and_then(Value::as_str)
                    .map(str::to_string),
                Reply::V2,
            )),
            "execCommandApproval" | "applyPatchApproval" => Some((
                if method == "execCommandApproval" {
                    "shell".to_string()
                } else {
                    "apply_patch".to_string()
                },
                params
                    .get("command")
                    .and_then(Value::as_array)
                    .map(|parts| {
                        parts
                            .iter()
                            .filter_map(Value::as_str)
                            .collect::<Vec<_>>()
                            .join(" ")
                    }),
                Reply::V1,
            )),
            _ => None,
        };
        let Some((tool, subject, reply)) = approval else {
            let sent = client.respond_error(&id, -32601, "not supported by this client");
            if let Err(error) = sent {
                tracing::debug!(error = %error.label(), "codex: reply not sent");
            }
            return;
        };
        // A shell command running a computer use engine around ZLO's
        // route is declined without asking.
        if tool == "shell"
            && subject
                .as_deref()
                .is_some_and(crate::desktop_cli::shell_runs_engine)
        {
            asks::decline(client, &id, reply);
            return;
        }
        let request = PermissionRequest {
            runtime: self.config.runtime_id.clone(),
            tool,
            subject,
            // Codex approval requests carry an optional model-written `reason`.
            reason: crate::approval_reason::explicit(params, &["reason"]),
        };
        // Claimed here, in stream order; the decision waits for a person
        // while the turn's events keep flowing.
        // Codex drew the call's row at `item/started`; the claim names that
        // item (v1: `callId`) so an approved call stays one row.
        let call_id = params
            .get("itemId")
            .or_else(|| params.get("callId"))
            .and_then(Value::as_str)
            .map(str::to_string);
        // Codex's ask names only the item: the files and what changes in
        // them came with its start (T3 Code #18248).
        let input = call_id
            .as_ref()
            .filter(|_| request.tool == "apply_patch")
            .and_then(|id| self.file_changes.lock().ok()?.get(id).cloned())
            .and_then(|changes| live::change_input(&changes));
        let access = params.get("permissions").cloned();
        let claim = permissions::claim(self.bridge.as_deref(), &self.thread_id, &self.run_id)
            .with_call_id(call_id);
        tokio::spawn(asks::decide_and_reply(asks::Approval {
            client: client.clone(),
            id,
            request,
            reply,
            input,
            access,
            route_call: None,
            claim,
            bridge: self.bridge.clone(),
            door: Arc::clone(&self.door),
            thread: self.thread_id.clone(),
            run: self.run_id.clone(),
        }));
    }
}

/// How a session's Codex thread is opened.
struct OpenAs<'a> {
    session: &'a str,
    cwd: &'a Path,
    model: Option<&'a str>,
    /// `(approval policy, sandbox)`.
    policy: (&'static str, &'static str),
    mcp: Option<&'a TurnMcpToken>,
    /// Only ZLO's own tools.
    closed: bool,
    /// Start a new thread when Codex no longer has the saved one.
    start_over: bool,
}

/// The settings of a thread over the person's own (T3 Code's), and the
/// bridge's route.
fn thread_config(mcp: Option<&TurnMcpToken>) -> Value {
    let mut config = mcp.map_or_else(|| json!({}), TurnMcpToken::codex_config);
    // Off by default since Codex 0.18x: without it there is no plan to show.
    config["tools.update_plan.enabled"] = json!(true);
    // A server of the person's that hangs holds the first prompt this long.
    config["mcp_optional_startup_grace_ms"] = json!(10_000);
    // Tool calls do not wait until a summary of the thinking is written.
    config["features.concurrent_reasoning_summaries"] = json!(true);
    config
}

struct Opened {
    id: String,
    /// The model Codex picked.
    model: Option<String>,
    /// A thread that knows nothing yet.
    fresh: bool,
}

/// `initialize`, then resume the session's saved Codex thread or start one.
async fn open_session(
    client: &RpcClient,
    config: &CodexConfig,
    open: &OpenAs<'_>,
) -> Result<Opened, RpcError> {
    handshake(client).await?;
    let (approval, sandbox) = open.policy;
    let mut params = json!({
        "cwd": session::canonical(open.cwd),
        "approvalPolicy": approval,
        "sandbox": sandbox,
    });
    if let Some(model) = open.model {
        params["model"] = json!(model);
    }
    params["config"] = thread_config(open.mcp);
    if open.closed {
        closed::shut(client, open.cwd, &mut params["config"]).await?;
    }
    let mut resumed = None;
    if let Some(id) = saved_thread(config, open.session).await {
        let mut params = params.clone();
        params["threadId"] = json!(id);
        params["excludeTurns"] = json!(true);
        match client
            .request("thread/resume", params, COMMAND_TIMEOUT)
            .await
        {
            Ok(result) => resumed = Some(result),
            Err(error) if open.start_over && error.message().contains("no rollout found") => {
                tracing::debug!("codex: the saved thread is gone; starting over");
                retire_thread(config, open.session).await;
            }
            Err(error) => return Err(error),
        }
    }
    let fresh = resumed.is_none();
    let result = match resumed {
        Some(result) => result,
        None => {
            params["serviceName"] = json!("ironclaw");
            client
                .request("thread/start", params, COMMAND_TIMEOUT)
                .await?
        }
    };
    let id = result["thread"]
        .get("id")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| RpcError::Remote {
            code: 0,
            message: "codex returned no thread id".into(),
        })?;
    if saved_thread(config, open.session).await.as_deref() != Some(id.as_str()) {
        save_thread(config, open.session, &id).await;
    }
    let model = result
        .get("model")
        .and_then(Value::as_str)
        .map(str::to_string);
    Ok(Opened { id, model, fresh })
}

async fn save_thread(config: &CodexConfig, session: &str, id: &str) {
    let file = config.thread_file(session);
    if let Some(dir) = file.parent()
        && let Err(error) = tokio::fs::create_dir_all(dir).await
    {
        tracing::debug!(error = %error.kind(), "codex: thread dir not created");
    }
    if let Err(error) = tokio::fs::write(&file, id).await {
        tracing::debug!(error = %error.kind(), "codex: thread id not saved");
    }
}

/// Stop resuming a Codex thread that is gone or that the model no longer
/// takes. The pointer is kept beside (`<session>.retired-<ms>`), never
/// deleted; the next turn starts a new thread with a recap.
async fn retire_thread(config: &CodexConfig, session: &str) {
    let file = config.thread_file(session);
    let retired = file.with_extension(format!("retired-{}", now_ms()));
    if let Err(error) = tokio::fs::rename(&file, &retired).await {
        tracing::debug!(error = %error.kind(), "codex: saved thread not retired");
    }
}

/// The next steer: one that came early, else the next at the door.
async fn next_steer(
    early: &mut Option<SteerRequest>,
    steers: &mut mpsc::UnboundedReceiver<SteerRequest>,
) -> Option<SteerRequest> {
    match early.take() {
        Some(request) => Some(request),
        None => steers.recv().await,
    }
}

/// `what`, with Codex's own words when it gave any.
fn refused(what: &str, error: &RpcError) -> String {
    match crate::approval_reason::bounded(error.message()) {
        Some(said) => format!("{what}: {said}"),
        None => format!("{what} ({})", error.label()),
    }
}

/// The Codex thread id saved for `session`; `None` before its first turn.
async fn saved_thread(config: &CodexConfig, session: &str) -> Option<String> {
    tokio::fs::read_to_string(config.thread_file(session))
        .await
        .ok() // silent-ok: no file means the session has not started yet
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// `(approval policy, sandbox)`: with a bridge to ask, the workspace
/// sandbox and `untrusted`; on a "Full access" profile, no sandbox (on
/// Linux Codex's sandbox is bubblewrap/Landlock, which a fresh box may not
/// run, so even approved commands failed) but still `untrusted`, so every
/// call reaches the bridge, which allows it without a card, keeps the bridge
/// MCP tools and computer use's gate, and follows a mid-turn switch to Ask
/// first; without a bridge, read-only and nothing asked.
fn session_policy(bridged: bool, full_access: bool) -> (&'static str, &'static str) {
    match (bridged, full_access) {
        (true, true) => ("untrusted", "danger-full-access"),
        (true, false) => ("untrusted", "workspace-write"),
        (false, _) => ("never", "read-only"),
    }
}

/// Codex's approval reply has no message field, so a rejection's feedback
/// ("no, do X instead") follows the decline as a steer into the same turn,
/// through the turn's door like any steer: in order, after Stop never, and
/// judged on evidence. `true` once it is in the turn (delivered, or written
/// with no word either way: queueing it then could deliver it twice);
/// `false` when it definitely is not, and the caller queues it.
async fn steer_rejection_feedback(
    door: &SteerDoor<LiveTurn>,
    feedback: &ironclaw_host_api::turn::DenialFeedback,
) -> bool {
    match door.knock_feedback(&crate::bridge::rejection_message(feedback)) {
        Knock::Sent(verdict) => verdict.await == Ok(SteerOutcome::Steered),
        Knock::Held => true,
        Knock::Closed => false,
    }
}

/// Feedback the turn could not take waits for the next turn instead of
/// vanishing (see `CliBridge::queue_undelivered_feedback`).
async fn deliver_later(
    bridge: Option<&CliBridge>,
    thread: &ThreadId,
    feedback: &ironclaw_host_api::turn::DenialFeedback,
) {
    let queued = match bridge {
        Some(bridge) => bridge.queue_undelivered_feedback(thread, feedback).await,
        None => false,
    };
    if !queued {
        tracing::debug!("codex: rejection feedback could not be delivered or queued");
    }
}

fn open_failed(error: &RpcError) -> TurnOutcome {
    let lower = error.message().to_ascii_lowercase();
    let message = if *error == RpcError::Closed {
        server::EXITED.to_string()
    } else if lower.contains("auth") || lower.contains("login") {
        failure::SIGN_IN_REQUIRED.to_string()
    } else {
        refused("codex thread could not open", error)
    };
    TurnOutcome::ended(TurnEndStatus::Failed, Some(message))
}

/// A turn's `input`: the text, then each attached picture as a data URL
/// (T3 Code's Codex shape). The text keeps the file paths either way.
/// The prompt as Codex reads it, with the pictures `typed` (the person's
/// own text, never the context or recalled memory ahead of it) attaches.
async fn codex_input(text: &str, typed: &str) -> Value {
    let mut input = vec![json!({"type": "text", "text": text, "text_elements": []})];
    for image in crate::attachments::inline_images(typed).await {
        input.push(json!({"type": "image", "url": image.data_url()}));
    }
    Value::Array(input)
}

#[async_trait]
impl TurnRuntime for CodexRuntime {
    fn id(&self) -> RuntimeId {
        self.id.clone()
    }

    fn injected_context(
        &self,
        thread: &ThreadId,
        profile: Option<&TurnProfile>,
        goal: Option<&str>,
    ) -> ironclaw_orchestrator::context_report::ContextSample {
        self.sent.sample(thread, || {
            let notes = crate::session_context(profile).then(crate::goal_notes(goal));
            (notes, false)
        })
    }

    fn capabilities(&self) -> RuntimeCapabilities {
        RuntimeCapabilities {
            native_fork: false,
            // `turn/steer` injects into the running turn.
            steer_in_turn: true,
            reports_restart_cuts: false,
            host_files: true,
        }
    }

    fn supports_work_dir(&self) -> bool {
        true
    }

    /// See [`closed`].
    fn runs_host_tools_only(&self) -> bool {
        true
    }

    fn default_work_dir(&self) -> Option<PathBuf> {
        Some(self.config.work_dir.clone())
    }

    /// Codex reports `SteerReadState::Read` once `turn/steer` is acknowledged
    /// (so held or in-flight steers show "waiting to be read" until accepted).
    fn reports_steer_reads(&self) -> bool {
        true
    }

    /// `turn/steer` joins the running turn without cancelling its tool
    /// calls (t3code: no `activeSteeringInterruptsTools`).
    fn steer_interrupts_tools(&self) -> bool {
        false
    }

    async fn create_thread(&self, request: CreateThread) -> Result<CreatedThread, RuntimeError> {
        let thread_id = ThreadId::new(uuid::Uuid::new_v4().to_string())
            .map_err(|e| RuntimeError::Rejected(e.to_string()))?;
        Ok(CreatedThread {
            thread_id,
            native_session_id: Some(uuid::Uuid::now_v7().to_string()),
            provider: Some(self.config.runtime_id.clone()),
            model: request.model,
        })
    }

    async fn start_turn(
        &self,
        thread: &ThreadRecord,
        input: TurnInput,
    ) -> Result<TurnAdmission, RuntimeError> {
        // A new turn ends the idle period: a compaction is stopped first.
        let Some(claim) = self.admit(&thread.thread_id, false).await else {
            return Ok(TurnAdmission::Busy);
        };
        let mut thread = thread.clone();
        if input.model.is_some() {
            thread.model = input.model.clone();
        }
        let listed = self
            .skills
            .listed_profile(&thread.thread_id, input.profile.as_ref(), &input.text)
            .await;
        // The preamble goes once per session (this process); the skills this
        // message asks for and the goal go with every turn that has them.
        let closed = thread.host_tools_only().then(|| {
            crate::closed_session(
                listed.profile.as_ref(),
                CODEX_ROUTE_NAME,
            )
        });
        let session = match &closed {
            Some(notes) => self
                .primed
                .first(&thread.thread_id)
                .then(|| notes.clone()),
            None => self
                .primed
                .take(&thread.thread_id, listed.profile.as_ref()),
        };
        let turn = crate::context_meter::Notes::default()
            .instructions(listed.requested)
            .then(crate::thread_notes(&thread, &input));
        let context = TurnContext {
            notes: crate::prompt_context(session.as_ref(), &turn, &input),
            if_fresh: match session {
                Some(_) => None,
                None => closed
                    .unwrap_or_else(|| crate::session_context(listed.profile.as_ref()))
                    .text(),
            },
            delegated: matches!(
                input.origin,
                TurnOrigin::DelegatedBrief | TurnOrigin::AgentSend
            ),
        };
        // Recorded once Codex took the prompt: a failed launch keeps the
        // thread's earlier record.
        let delivery = self
            .sent
            .pending(&thread.thread_id, session.as_ref(), &turn, false);
        let profile_dir = input.profile.as_ref().and_then(|p| p.folder.clone());
        self.efforts
            .keep(&thread.thread_id, input.effort.as_deref());
        if let Ok(mut dirs) = self.work_dirs.lock() {
            dirs.insert(
                thread.thread_id.clone(),
                ThreadFolder {
                    work_dir: input.work_dir.clone(),
                    profile_dir,
                },
            );
        }
        let run_id = self
            .spawn_turn(
                &thread,
                &input.text,
                context,
                input.effort.as_deref(),
                TurnKind::Prompt(Some(delivery)),
                claim,
            )
            .await?;
        Ok(TurnAdmission::Started {
            run_id: Some(run_id),
        })
    }

    /// A steer joins the running turn (T3 Code's Codex steer), through the
    /// turn's door (see `steer_door`):
    /// - pending approvals are declined first and the steer waits until
    ///   those replies are on Codex's stdin (its decline carries no
    ///   message); a pending question is answered with the text, which
    ///   Codex's reply cannot carry, so the text still goes as the steer;
    /// - while the turn starts the steer is held and sent once it has an
    ///   id; a turn that never starts reports it unread;
    /// - otherwise this waits for the loop's verdict on its `turn/steer`.
    async fn steer(
        &self,
        thread: &ThreadRecord,
        text: &str,
        how: SteerHow,
    ) -> Result<SteerOutcome, RuntimeError> {
        let request = ironclaw_orchestrator::runtime::SteerRequest {
            id: ironclaw_orchestrator::runtime::SteerId::generate(),
            text: text.to_string(),
            how,
        };
        self.steer_message(thread, &request).await
    }

    /// The engine's steer, under its id (the transcript row and every report
    /// about it carry it). `TurnEnded` once the turn is gone or past its
    /// end: the engine then starts the next turn with the text at once.
    async fn steer_message(
        &self,
        thread: &ThreadRecord,
        request: &ironclaw_orchestrator::runtime::SteerRequest,
    ) -> Result<SteerOutcome, RuntimeError> {
        let (text, how, id) = (request.text.as_str(), request.how, request.id.as_str());
        if how == SteerHow::Steer {
            let Some(door) = self.door(&thread.thread_id) else {
                return Ok(SteerOutcome::TurnEnded);
            };
            // One steer at a time from its declines to its knock: a second
            // one cannot overtake this one's declines.
            let admitted = door.admit().await;
            if let (Some(bridge), Some(live)) = (&self.bridge, door.live()) {
                let gates = bridge.steer_at_gates(&thread.thread_id, &live.run_id, text, false);
                if !gates.is_empty() && gates.settle().await {
                    if let Some(sink) = self.sink.upgrade() {
                        sink.steer_updated(
                            &thread.thread_id,
                            &live.run_id,
                            &request.id,
                            ironclaw_orchestrator::runtime::SteerReadState::Read,
                            now_ms(),
                        )
                        .await;
                    }
                    return Ok(SteerOutcome::Steered);
                }
            }
            let knock = door.knock(id, text);
            drop(admitted);
            return Ok(match knock {
                Knock::Held => SteerOutcome::Steered,
                Knock::Closed => SteerOutcome::TurnEnded,
                // Dropped unanswered only with the turn's task.
                Knock::Sent(verdict) => verdict.await.unwrap_or(SteerOutcome::Rejected), // silent-ok: a lost verdict means the turn ended before sending it
            });
        }
        self.stop(&thread.thread_id).await;
        let Some(claim) = self.admit(&thread.thread_id, false).await else {
            return Ok(SteerOutcome::Rejected);
        };
        let effort = self.efforts.of(&thread.thread_id);
        let (effort, kind) = (effort.as_deref(), TurnKind::Prompt(None));
        self.spawn_turn(thread, text, TurnContext::default(), effort, kind, claim)
            .await?;
        Ok(SteerOutcome::Restarted)
    }

    async fn cancel(&self, thread: &ThreadRecord, _reason: &str) -> Result<(), RuntimeError> {
        self.stop(&thread.thread_id).await;
        self.compactor.preempt(&thread.thread_id).await;
        Ok(())
    }

    async fn history(
        &self,
        thread: &ThreadRecord,
        limit: usize,
    ) -> Result<Vec<HistoryMessage>, RuntimeError> {
        let Some(session) = thread.native_session_id.as_deref() else {
            return Ok(Vec::new());
        };
        journal::read(&self.config.transcript(session), limit).await
    }

    async fn catalog(&self, _scope: &ThreadScope) -> Result<Vec<CatalogProvider>, RuntimeError> {
        let signed_in = self.config.login_file.is_file();
        let listed = if signed_in {
            self.models().await
        } else {
            Catalog::default()
        };
        Ok(vec![CatalogProvider {
            provider: self.config.runtime_id.clone(),
            name: self.config.display_name.clone(),
            authenticated: signed_in,
            current: false,
            models: listed.models,
            efforts: ["low", "medium", "high", "xhigh"]
                .map(str::to_string)
                .to_vec(),
            model_efforts: listed.model_efforts,
            brand: None,
            launch: None,
        }])
    }

    async fn thread_action(
        &self,
        thread: &ThreadRecord,
        action: ThreadAction,
    ) -> Result<ThreadActionOutcome, RuntimeError> {
        let compaction = matches!(action, ThreadAction::Compact);
        let Some(claim) = self.admit(&thread.thread_id, compaction).await else {
            return Ok(ThreadActionOutcome::Busy);
        };
        match action {
            ThreadAction::Review { target, repo } => {
                if let Some(refused) = self.workspace_refusal(thread, &repo).await? {
                    return Ok(refused);
                }
                let label = actions::review_label(&target);
                let run_id = self
                    .spawn_turn(
                        thread,
                        &label,
                        TurnContext::default(),
                        None,
                        TurnKind::Review(target),
                        claim,
                    )
                    .await?;
                Ok(ThreadActionOutcome::Started {
                    run_id: Some(run_id),
                })
            }
            ThreadAction::Compact => self.compact_now(thread, claim).await,
        }
    }
}

/// The `codex` binary.
pub fn find_binary(home: &Path) -> Option<PathBuf> {
    crate::binaries::find(home, "codex")
}

/// The Codex CLI's own folder (`CODEX_HOME`, else `~/.codex`), which holds
/// its sign-in (`auth.json`).
pub fn codex_home(home: &Path) -> PathBuf {
    std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".codex"))
}

pub fn default_config(home: &Path, binary: &Path) -> CodexConfig {
    let state = state_dir(home);
    let codex_home = codex_home(home);
    CodexConfig {
        runtime_id: "codex".into(),
        display_name: "Codex CLI".into(),
        binary: binary.to_path_buf(),
        work_dir: state.join("work"),
        state_dir: state,
        login_file: codex_home.join("auth.json"),
        reasoning_effort: None,
    }
}
