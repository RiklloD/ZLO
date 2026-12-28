//! Codex Cloud (`codex exec --cloud`, on the user's own ChatGPT plan) as
//! an orchestrator runtime: the hosted lane the orchestrator may choose for
//! new work of a garden profile. Idle unless the host's own config maps
//! repositories to saved Cloud environments (`config.rs`); hidden from every
//! picker (no catalog).
//!
//! What leaves this computer is the prompt, and only that: no files,
//! folders, memory, goal, rules, SOUL, transcript or ZLO tool route. The
//! agent works on the environment's own checkout under Cloud's permissions,
//! so ZLO's approvals do not reach it, its changes are not in any local
//! folder, and an agent that asks something ends its turn failed.
//!
//! A run is sent at most once. The session's record (`record.rs`) says
//! "sent" before the CLI starts and is settled only by proof (`verdict.rs`):
//! a run whose end nobody saw, a backend restart included, stays open, and
//! only the person's own next message goes on, in the same Cloud thread.
//!
//! Limits: a Stop is confirmed by Codex or reported as not confirmed; there
//! is no steering; a restart loses sight of the run without ending it.

pub(crate) mod account;
pub(crate) mod config;
mod record;
mod run;
mod verdict;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};
use std::time::Duration;

use async_trait::async_trait;
use ironclaw_host_api::ids::ThreadId;
use ironclaw_orchestrator::model::{RuntimeId, ThreadRecord, now_ms};
use ironclaw_orchestrator::placement::GardenPolicy;
use ironclaw_orchestrator::runtime::*;
use tokio::sync::watch;

pub use config::{CloudConfigError, CodexCloudSettings, load_settings};

use crate::bridge::CliBridge;
use crate::journal;
use crate::rpc;
use crate::session_import::files::private_dir;
use crate::slot::{GroupGuard, ReportGuard};
use record::SessionRecord;
use run::{Run, rejected};

pub const RUNTIME_ID: &str = "codex-cloud";
/// The local runtime that takes the same work when it stays here.
const LOCAL_RUNTIME: &str = "codex";
/// Codex's own bound on one turn's input is of this order.
const MAX_PROMPT_BYTES: usize = 1024 * 1024;
/// What `--effort` takes with `--cloud`.
const EFFORTS: [&str; 3] = ["low", "medium", "high"];
/// How long Codex may take to confirm an interrupt.
const STOP_GRACE: Duration = Duration::from_secs(20);

#[derive(Debug, Clone)]
pub struct CodexCloudConfig {
    pub binary: PathBuf,
    /// Session records and transcripts.
    pub state_dir: PathBuf,
    /// The Codex CLI's folder, whose sign-in is checked and used.
    pub codex_home: PathBuf,
    /// How long a Stop waits for Codex to confirm it.
    pub stop_grace: Duration,
}

impl CodexCloudConfig {
    fn login_file(&self) -> PathBuf {
        self.codex_home.join("auth.json")
    }

    fn record_file(&self, session: &uuid::Uuid) -> PathBuf {
        self.state_dir
            .join("sessions")
            .join(format!("{session}.json"))
    }

    fn transcript(&self, session: &uuid::Uuid) -> PathBuf {
        self.state_dir
            .join("transcripts")
            .join(format!("{session}.jsonl"))
    }
}

/// The driver's state folder, beside the local driver's.
pub fn state_dir(home: &Path) -> PathBuf {
    home.join(".ironclaw").join("codex-cloud")
}

/// The host-owned file that turns the lane on.
pub fn config_file(home: &Path) -> PathBuf {
    state_dir(home).join("config.json")
}

pub fn default_config(home: &Path, binary: &Path) -> CodexCloudConfig {
    CodexCloudConfig {
        binary: binary.to_path_buf(),
        state_dir: state_dir(home),
        codex_home: crate::codex::codex_home(home),
        stop_grace: STOP_GRACE,
    }
}

/// What Stop needs from a running turn.
struct ActiveRun {
    stop: watch::Sender<bool>,
    done: watch::Receiver<bool>,
}

type Slots = crate::slot::Slots<ActiveRun>;
type Claim = crate::slot::Claim<ActiveRun>;

/// A turn that passed every check, with nothing sent yet.
struct Prepared {
    session: uuid::Uuid,
    before: SessionRecord,
    effort: Option<String>,
}

pub struct CodexCloudRuntime {
    id: RuntimeId,
    config: Arc<CodexCloudConfig>,
    settings: config::Live<CodexCloudSettings>,
    sink: Weak<dyn TurnEventSink>,
    // arch-exempt: optional_arc, a host without the gateway has no live view, plan #25
    bridge: Option<Arc<CliBridge>>,
    active: Slots,
}

fn session_of(thread: &ThreadRecord) -> Option<uuid::Uuid> {
    thread
        .native_session_id
        .as_deref()
        .and_then(|id| uuid::Uuid::parse_str(id).ok()) // silent-ok: a session this runtime did not mint is refused
}

/// A model name goes onto a command line: one plain word.
fn model_ok(model: &str) -> bool {
    model.len() <= 128
        && model.starts_with(|c: char| c.is_ascii_alphanumeric())
        && model
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':' | '/'))
}

impl CodexCloudRuntime {
    /// `bridge` only draws the live view: Cloud gets no tool route, token
    /// or approval from it.
    pub fn new(
        config: CodexCloudConfig,
        sink: Weak<dyn TurnEventSink>,
        bridge: Option<Arc<CliBridge>>,
    ) -> Result<Self, ironclaw_orchestrator::error::OrchestratorError> {
        let file = config.state_dir.join("config.json");
        let settings = config::Live::new(file.clone(), move || load_settings(&file));
        Ok(Self {
            id: RuntimeId::new(RUNTIME_ID)?,
            config: Arc::new(config),
            settings,
            sink,
            bridge,
            active: Slots::default(),
        })
    }

    /// Every check of a turn, before anything is written or sent.
    async fn prepare(
        &self,
        thread: &ThreadRecord,
        input: &TurnInput,
    ) -> Result<Prepared, RuntimeError> {
        // Another conversation, or another agent's result: not this
        // person's brief for Cloud.
        if matches!(
            input.origin,
            TurnOrigin::ContextHandoff | TurnOrigin::ResultDelivery
        ) || ironclaw_orchestrator::handoff::strip_context(&input.text).is_some()
        {
            return Err(rejected(
                "Codex Cloud takes no context from another conversation; start a new thread with a brief of its own",
            ));
        }
        if input.text.trim().is_empty() || input.text.len() > MAX_PROMPT_BYTES {
            return Err(rejected("the prompt is empty or too long for Codex Cloud"));
        }
        if input.work_dir.is_some() {
            return Err(rejected(
                "Codex Cloud works in its own checkout, not in a local worktree",
            ));
        }
        if !input.files.is_empty() {
            return Err(rejected(
                "Codex Cloud gets no files of this computer; put what it needs into the brief",
            ));
        }
        let folder = input.profile.as_ref().and_then(|p| p.folder.as_deref());
        let settings = self
            .settings
            .get()
            .ok_or_else(|| rejected("Codex Cloud is not allowed on this computer"))?;
        let policy = settings.policy();
        let allowed = match (&thread.profile_id, folder) {
            (Some(profile), Some(folder)) => {
                policy.owns(&thread.scope) && policy.allows(profile.as_str(), folder)
            }
            _ => false,
        };
        let mapped = folder
            .filter(|_| allowed)
            .and_then(|folder| settings.environment_for(folder));
        let Some((root, environment)) = mapped else {
            return Err(rejected(
                "this profile and folder are not set up for Codex Cloud on this computer",
            ));
        };
        if input
            .effort
            .as_deref()
            .is_some_and(|e| !EFFORTS.contains(&e))
        {
            return Err(rejected(
                "Codex Cloud takes the reasoning efforts low, medium and high",
            ));
        }
        let model = input.model.clone().or_else(|| thread.model.clone());
        if model.as_deref().is_some_and(|m| !model_ok(m)) {
            return Err(rejected("the model name is not valid"));
        }
        let session =
            session_of(thread).ok_or_else(|| rejected("this thread has no Codex Cloud session"))?;
        let account = account::signed_in(&self.config.login_file()).await?;
        let fresh = SessionRecord::new(thread, account, environment, root, model);
        let before = match record::load(&self.config.record_file(&session)).await? {
            None => fresh,
            Some(saved) => resumable(saved, fresh, thread, input.origin)?,
        };
        Ok(Prepared {
            session,
            before,
            effort: input.effort.clone(),
        })
    }

    /// The engine's own "continue" after a restart. Cloud may well have
    /// finished the work: nothing is sent, and the turn ends failed saying
    /// so, which also settles the task waiting on it.
    async fn decline_continuation(&self, claim: Claim, thread: &ThreadRecord) -> String {
        let run_id = uuid::Uuid::new_v4().to_string();
        let saved = match session_of(thread) {
            Some(session) => record::load(&self.config.record_file(&session))
                .await
                .unwrap_or_else(|error| {
                    tracing::debug!(%error, "codex cloud: continuation without its record");
                    None
                }),
            None => None,
        };
        let cloud = saved
            .filter(|record| record.belongs_to(thread))
            .and_then(|record| record.cloud_thread);
        let error = format!(
            "ZLO stopped watching this Codex Cloud run, so its result is not verified. {}",
            verdict::unsettled(cloud.as_deref())
        );
        let (sink, thread, run) = (self.sink.clone(), thread.thread_id.clone(), run_id.clone());
        tokio::spawn(async move {
            let sink = sink.upgrade();
            if let Some(sink) = &sink {
                sink.turn_started(&thread, Some(run.clone()), now_ms())
                    .await;
            }
            let released = claim.release();
            if let Some(sink) = &sink {
                let outcome = TurnOutcome::ended(TurnEndStatus::Failed, Some(error));
                sink.turn_finished(&thread, Some(run), outcome, now_ms())
                    .await;
            }
            drop(released);
        });
        run_id
    }

    async fn launch(
        &self,
        thread: &ThreadRecord,
        text: String,
        prepared: Prepared,
        claim: Claim,
    ) -> Result<String, RuntimeError> {
        let run_id = uuid::Uuid::new_v4().to_string();
        let Prepared {
            session: key,
            before,
            effort,
        } = prepared;
        let record_file = self.config.record_file(&key);
        // An empty private folder: no repository, project config or
        // instructions of this computer is in reach of the CLI.
        let cwd = self.config.state_dir.join("empty");
        for dir in [&self.config.state_dir, &cwd] {
            private_dir(dir)
                .await
                .map_err(|e| RuntimeError::Unavailable(format!("codex cloud: {}", e.kind())))?;
        }
        if claim.is_cancelled() {
            crate::slot::report_cancelled(
                claim,
                self.sink.clone(),
                thread.thread_id.clone(),
                run_id.clone(),
            );
            return Ok(run_id);
        }
        let mut session = before.clone();
        session.open_run = Some(run_id.clone());
        // "Sent" is on disk before anything can be.
        record::save(&record_file, &session).await?;
        let mut command = run::command(&self.config, &cwd, &session, effort.as_deref());
        let spawned = rpc::start(&mut command)
            .map_err(|e| RuntimeError::Unavailable(format!("spawn codex: {}", e.kind())));
        let mut child = match spawned {
            Ok(child) => child,
            Err(error) => {
                record::save(&record_file, &before).await?;
                return Err(error);
            }
        };
        let Some(pgid) = rpc::group_of(&child) else {
            // Without its prompt (stdin was never written) it sent nothing.
            record::save(&record_file, &before).await?;
            return Err(RuntimeError::Unavailable("codex exited at spawn".into()));
        };
        let mut group = GroupGuard::new(pgid, "codex cloud: dropped run");
        let (stop_tx, stop_rx) = watch::channel(false);
        let (done_tx, done_rx) = watch::channel(false);
        let published = claim.fill(ActiveRun {
            stop: stop_tx,
            done: done_rx,
        });
        if !published {
            // Stopped while it spawned, before it was given the prompt.
            rpc::end_group(&mut child, pgid, Duration::ZERO).await;
            group.disarm();
            if let Err(error) = record::save(&record_file, &before).await {
                tracing::debug!(%error, "codex cloud: session record not settled");
            }
            crate::slot::report_cancelled(
                claim,
                self.sink.clone(),
                thread.thread_id.clone(),
                run_id.clone(),
            );
            return Ok(run_id);
        }
        let run = Run {
            config: Arc::clone(&self.config),
            bridge: self.bridge.clone(),
            thread: thread.thread_id.clone(),
            run_id: run_id.clone(),
            prompt: text,
            session,
            before,
            record_file,
            transcript: self.config.transcript(&key),
            stop: stop_rx,
        };
        let (sink, bridge) = (self.sink.clone(), self.bridge.clone());
        let (thread_id, run_key) = (thread.thread_id.clone(), run_id.clone());
        let mut report = ReportGuard::new(
            sink.clone(),
            bridge.clone(),
            thread_id.clone(),
            run_id.clone(),
            "codex cloud",
        );
        tokio::spawn(async move {
            let sink = sink.upgrade();
            if let Some(sink) = &sink {
                sink.turn_started(&thread_id, Some(run_key.clone()), now_ms())
                    .await;
            }
            if let Some(bridge) = &bridge {
                bridge.turn_started(&thread_id, &run_key);
            }
            let asked = HistoryMessage {
                run_id: Some(run_key.clone()),
                ..journal::message(HistoryRole::User, run.prompt.clone(), Vec::new())
            };
            journal::append(&run.transcript, std::slice::from_ref(&asked)).await;
            let outcome = run.drive(&mut child, pgid).await;
            group.disarm();
            if let Some(bridge) = &bridge {
                bridge.turn_ended(
                    &thread_id,
                    &run_key,
                    outcome.status.as_str(),
                    outcome.error.as_deref(),
                );
            }
            // Free before the engine hears: it may start the next turn at once.
            drop(claim);
            report.disarm();
            if let Some(sink) = sink {
                sink.turn_finished(&thread_id, Some(run_key), outcome, now_ms())
                    .await;
            }
            done_tx.send_replace(true);
        });
        Ok(run_id)
    }

    /// Ask Codex to interrupt the run, and wait until the turn is reported.
    async fn stop(&self, thread: &ThreadId) {
        if !self.active.stop_admitted(thread).await {
            return;
        }
        let done = self.active.with_turn(thread, |run| {
            run.stop.send_replace(true);
            run.done.clone()
        });
        if let Some(mut done) = done
            && done.wait_for(|done| *done).await.is_err()
        {
            tracing::debug!("codex cloud: the run's task ended without its report");
        }
    }
}

/// Whether a turn may go on in the `saved` session: its own thread, account,
/// repository, environment and model, and no earlier run left unsettled.
fn resumable(
    saved: SessionRecord,
    fresh: SessionRecord,
    thread: &ThreadRecord,
    origin: TurnOrigin,
) -> Result<SessionRecord, RuntimeError> {
    if !saved.belongs_to(thread) {
        return Err(rejected(
            "this Codex Cloud session belongs to another thread",
        ));
    }
    if saved.unused() {
        return Ok(fresh);
    }
    if saved.account != fresh.account {
        return Err(rejected(
            "this thread's Codex Cloud session belongs to another ChatGPT account; sign in to that one, or start a new thread",
        ));
    }
    if saved.environment != fresh.environment || saved.root != fresh.root {
        return Err(rejected(
            "this thread's Codex Cloud session is on another repository or environment; start a new thread",
        ));
    }
    if fresh.model.is_some() && fresh.model != saved.model {
        return Err(rejected(
            "Codex Cloud keeps the model a thread started with; start a new thread for another one",
        ));
    }
    // The person read what happened and writes on: the same Cloud thread
    // takes it, and Codex refuses while that thread is still working.
    let person = origin == TurnOrigin::UserPrompt && saved.cloud_thread.is_some();
    if saved.open_run.is_some() && !person {
        return Err(rejected(verdict::unsettled(saved.cloud_thread.as_deref())));
    }
    Ok(saved)
}

#[async_trait]
impl TurnRuntime for CodexCloudRuntime {
    fn id(&self) -> RuntimeId {
        self.id.clone()
    }

    fn capabilities(&self) -> RuntimeCapabilities {
        RuntimeCapabilities {
            native_fork: false,
            steer_in_turn: false,
            // The engine idles a cut turn itself; its "continue" is declined
            // (`decline_continuation`).
            reports_restart_cuts: false,
            host_files: false,
        }
    }

    fn is_hosted(&self) -> bool {
        true
    }

    fn garden_policy(&self) -> Option<Arc<GardenPolicy>> {
        Some(Arc::clone(self.settings.get()?.policy()))
    }

    fn garden_local_provider(&self) -> Option<&str> {
        Some(LOCAL_RUNTIME)
    }

    /// The sign-in is a ChatGPT subscription, so the garden's work, here or
    /// on Cloud, is never billed as API use.
    async fn garden_subscription(&self) -> Result<bool, RuntimeError> {
        account::signed_in(&self.config.login_file())
            .await
            .map(|_| true)
    }

    async fn create_thread(&self, request: CreateThread) -> Result<CreatedThread, RuntimeError> {
        let thread_id = ThreadId::new(uuid::Uuid::new_v4().to_string())
            .map_err(|e| RuntimeError::Rejected(e.to_string()))?;
        Ok(CreatedThread {
            thread_id,
            native_session_id: Some(uuid::Uuid::now_v7().to_string()),
            provider: Some(RUNTIME_ID.into()),
            model: request.model,
        })
    }

    /// A thread that ran elsewhere would bring its conversation along.
    async fn adopt_thread(&self, _thread: &ThreadRecord) -> Result<(), RuntimeError> {
        Err(RuntimeError::Unsupported(
            "taking over a thread that ran elsewhere",
        ))
    }

    async fn start_turn(
        &self,
        thread: &ThreadRecord,
        input: TurnInput,
    ) -> Result<TurnAdmission, RuntimeError> {
        if thread.host_tools_only() {
            return Err(RuntimeError::Unsupported("agents with only ZLO's tools"));
        }
        let Some(claim) = self.active.claim(&thread.thread_id) else {
            return Ok(TurnAdmission::Busy);
        };
        let run_id = if input.origin == TurnOrigin::AutoContinue {
            self.decline_continuation(claim, thread).await
        } else {
            let prepared = self.prepare(thread, &input).await?;
            self.launch(thread, input.text, prepared, claim).await?
        };
        Ok(TurnAdmission::Started {
            run_id: Some(run_id),
        })
    }

    /// Codex takes no words into a running Cloud turn, and stopping it for
    /// them could leave two runs: the engine keeps the text for the next turn.
    async fn steer(
        &self,
        thread: &ThreadRecord,
        _text: &str,
        _how: SteerHow,
    ) -> Result<SteerOutcome, RuntimeError> {
        Ok(if self.active.held(&thread.thread_id) {
            SteerOutcome::Rejected
        } else {
            SteerOutcome::TurnEnded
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
        match session_of(thread) {
            Some(session) => journal::read(&self.config.transcript(&session), limit).await,
            None => Ok(Vec::new()),
        }
    }
}
