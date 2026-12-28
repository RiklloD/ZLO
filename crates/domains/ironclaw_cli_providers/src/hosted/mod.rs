//! Subscription CLIs whose cloud paths require a terminal. One autonomous
//! submission per thread. A provider receipt is never a completed turn.
pub(crate) mod config;
pub(crate) mod driver;
pub(crate) mod reader;
mod terminal;
#[cfg(test)]
mod tests;
pub(crate) mod trust;

use async_trait::async_trait;
use ironclaw_host_api::ids::ThreadId;
use ironclaw_orchestrator::engine::Engine;
use ironclaw_orchestrator::model::{RuntimeId, ThreadRecord, now_ms};
use ironclaw_orchestrator::placement::{CloudModel, GardenPolicy};
use ironclaw_orchestrator::runtime::*;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};
use std::time::Duration;
use tokio::sync::watch;
use uuid::Uuid;

use crate::bridge::CliBridge;
use crate::codex_cloud::config::Live;
use crate::journal;
use crate::session_import::files::private_dir;
use crate::slot::{ReportGuard, Slots};
use config::Settings;
use driver::Job;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Provider {
    Claude,
    Antigravity,
}
impl Provider {
    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::Claude => "claude-cloud",
            Self::Antigravity => "antigravity-cloud",
        }
    }
    fn worker_name(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Antigravity => "antigravity",
        }
    }
}

pub(super) fn register(
    engine: &Arc<Engine>,
    home: &Path,
    provider: Provider,
    bridge: Option<Arc<CliBridge>>,
) {
    let state = home.join(".ironclaw").join(provider.id());
    let worker = match std::env::current_exe() {
        Ok(path) => path,
        Err(error) => {
            tracing::warn!(%error,"hosted worker not found");
            return;
        }
    };
    let sink = Arc::downgrade(engine) as Weak<dyn TurnEventSink>;
    match Hosted::new(provider, state, worker, sink, bridge) {
        Ok(runtime) => {
            engine.register_runtime_if_absent(Arc::new(runtime));
        }
        Err(error) => tracing::warn!(provider=provider.id(),%error,"hosted runtime disabled"),
    }
}

struct Active {
    stop: watch::Sender<bool>,
    done: watch::Receiver<bool>,
}

struct Hosted {
    id: RuntimeId,
    provider: Provider,
    state: PathBuf,
    worker: PathBuf,
    /// Nothing runs until the person allows it, and then at once.
    settings: Live<Settings>,
    sink: Weak<dyn TurnEventSink>,
    // arch-exempt: optional_arc, headless engines have no gateway, plan #25
    bridge: Option<Arc<CliBridge>>,
    active: Slots<Active>,
}

fn reject(reason: &str) -> RuntimeError {
    RuntimeError::Rejected(reason.into())
}
fn unavailable(e: std::io::Error) -> RuntimeError {
    RuntimeError::Unavailable(format!("hosted worker: {}", e.kind()))
}
fn session(thread: &ThreadRecord) -> Result<Uuid, RuntimeError> {
    thread
        .native_session_id
        .as_deref()
        .and_then(|s| Uuid::parse_str(s).ok())
        .ok_or_else(|| reject("missing hosted session"))
}

impl Hosted {
    fn new(
        provider: Provider,
        state: PathBuf,
        worker: PathBuf,
        sink: Weak<dyn TurnEventSink>,
        bridge: Option<Arc<CliBridge>>,
    ) -> Result<Self, ironclaw_orchestrator::error::OrchestratorError> {
        let at = state.clone();
        Ok(Self {
            id: RuntimeId::new(provider.id())?,
            provider,
            settings: Live::new(state.join("config.json"), move || {
                Settings::read(provider, &at)
            }),
            state,
            worker,
            sink,
            bridge,
            active: Slots::default(),
        })
    }

    fn transcript(&self, key: Uuid) -> PathBuf {
        self.state.join("transcripts").join(format!("{key}.jsonl"))
    }

    async fn prepare(
        &self,
        thread: &ThreadRecord,
        input: &TurnInput,
        key: Uuid,
    ) -> Result<Job, RuntimeError> {
        if !matches!(
            input.origin,
            TurnOrigin::UserPrompt
                | TurnOrigin::DelegatedBrief
                | TurnOrigin::AgentSend
                | TurnOrigin::QueueDrain
        ) || input.work_dir.is_some()
            || !input.files.is_empty()
            || input.text.trim().is_empty()
            || input.text.len() > 32 * 1024
            || input
                .text
                .chars()
                .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
            || ironclaw_orchestrator::handoff::strip_context(&input.text).is_some()
        {
            return Err(reject(
                "hosted work takes a self-contained text brief without attachments, handoffs or worktrees",
            ));
        }
        if input.model.is_some() || input.effort.is_some() || thread.model.is_some() {
            return Err(reject("this cloud provider selects the model and effort"));
        }
        let settings = self
            .settings
            .get()
            .ok_or_else(|| reject("cloud runs are not allowed on this computer"))?;
        let policy = &settings.garden;
        let root = input
            .profile
            .as_ref()
            .and_then(|p| p.folder.as_deref())
            .filter(|p| {
                policy.owns(&thread.scope)
                    && thread
                        .profile_id
                        .as_ref()
                        .is_some_and(|id| policy.allows(id.as_str(), p))
            })
            .ok_or_else(|| {
                reject("this owner, profile and folder are not configured for cloud execution")
            })?;
        let target = settings
            .target(self.provider, &self.state, root)
            .ok_or_else(|| reject("cloud destination unavailable"))?;
        let dir = self.state.join("sessions");
        private_dir(&dir).await.map_err(unavailable)?;
        private_dir(&self.state.join("transcripts"))
            .await
            .map_err(unavailable)?;
        let ticket = dir.join(key.to_string());
        if tokio::fs::try_exists(&ticket).await.map_err(unavailable)? {
            return Err(reject(
                "This cloud session was already submitted. Continue with the provider or start a new project.",
            ));
        }
        let remote_plans =
            driver::check(&self.worker, self.provider, root, &settings.account).await?;
        Ok(Job {
            worker: self.worker.clone(),
            provider: self.provider,
            root: root.into(),
            account: settings.account.clone(),
            remote_plans,
            target,
            ticket,
            brief: input.text.clone(),
        })
    }
}

#[async_trait]
impl TurnRuntime for Hosted {
    fn id(&self) -> RuntimeId {
        self.id.clone()
    }
    fn capabilities(&self) -> RuntimeCapabilities {
        RuntimeCapabilities {
            native_fork: false,
            steer_in_turn: false,
            reports_restart_cuts: false,
            host_files: false,
        }
    }
    fn is_hosted(&self) -> bool {
        true
    }
    fn garden_policy(&self) -> Option<Arc<GardenPolicy>> {
        Some(Arc::clone(&self.settings.get()?.garden))
    }
    fn garden_local_provider(&self) -> Option<&str> {
        Some(match self.provider {
            Provider::Claude => "claude-cli",
            Provider::Antigravity => "antigravity",
        })
    }
    fn garden_model(&self) -> CloudModel {
        CloudModel::Provider { configured: None }
    }
    async fn garden_subscription(&self) -> Result<bool, RuntimeError> {
        let Some(settings) = self.settings.get() else {
            return Ok(false);
        };
        let now = driver::signed_in(&self.worker, self.provider, &self.state)
            .await
            .map_err(RuntimeError::Rejected)?;
        Ok(now.account == settings.account)
    }
    async fn create_thread(&self, _: CreateThread) -> Result<CreatedThread, RuntimeError> {
        Ok(CreatedThread {
            thread_id: ThreadId::new(Uuid::new_v4().to_string())
                .map_err(|e| reject(&e.to_string()))?,
            native_session_id: Some(Uuid::now_v7().to_string()),
            provider: Some(self.provider.id().into()),
            model: None,
        })
    }
    async fn adopt_thread(&self, _: &ThreadRecord) -> Result<(), RuntimeError> {
        Err(RuntimeError::Unsupported("hosted thread adoption"))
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
        let key = session(thread)?;
        let job = if input.origin == TurnOrigin::AutoContinue {
            None
        } else {
            Some(self.prepare(thread, &input, key).await?)
        };
        let run = Uuid::new_v4().to_string();
        let admission = TurnAdmission::Started {
            run_id: Some(run.clone()),
        };
        let (tx, mut stop) = watch::channel(false);
        let (done, rx) = watch::channel(false);
        let id = thread.thread_id.clone();
        if !claim.fill(Active { stop: tx, done: rx }) {
            crate::slot::report_cancelled(claim, self.sink.clone(), id, run);
            return Ok(admission);
        }
        let ticket = self.state.join("sessions").join(key.to_string());
        let (sink, bridge, path) = (self.sink.clone(), self.bridge.clone(), self.transcript(key));
        let mut guard = ReportGuard::new(
            sink.clone(),
            bridge.clone(),
            id.clone(),
            run.clone(),
            self.provider.id(),
        );
        tokio::spawn(async move {
            let sink = sink.upgrade();
            if let Some(sink) = &sink {
                sink.turn_started(&id, Some(run.clone()), now_ms()).await;
            }
            if let Some(b) = &bridge {
                b.turn_started(&id, &run);
            }
            let message = |role, text| HistoryMessage {
                run_id: Some(run.clone()),
                ..journal::message(role, text, vec![])
            };
            let outcome = if let Some(job) = job {
                journal::append(&path, &[message(HistoryRole::User, job.brief.clone())]).await;
                let mut takeover = String::new();
                let notify = |link: &str| {
                    if let Some(b) = &bridge {
                        b.text_delta(&id, &run, link, true);
                    }
                };
                let result = tokio::select! {
                    biased;
                    _ = stop.changed() => Err((
                        TurnEndStatus::Interrupted,
                        "Stopped watching. The cloud task may still be running.".into(),
                    )),
                    result = tokio::time::timeout(
                        Duration::from_secs(3600),
                        job.drive(&mut takeover, notify),
                    ) => match result {
                        Ok(Ok(text)) => Ok(text),
                        Ok(Err(reason)) => Err((TurnEndStatus::Failed, reason)),
                        Err(_) => Err((
                            TurnEndStatus::Failed,
                            "Timed out watching the cloud task. It may still be running.".into(),
                        )),
                    }
                };
                match result {
                    Ok(answer) => TurnOutcome::completed(Some(format!("{answer}\n\n{takeover}"))),
                    Err((status, error)) => TurnOutcome::ended(
                        status,
                        Some(format!("{error} {takeover}").trim().into()),
                    ),
                }
            } else {
                let mut reason = String::from(
                    "Cloud result unverified after restart. Check the provider before resubmitting. Nothing was resent.",
                );
                match tokio::fs::read_to_string(ticket).await {
                    Ok(link) if !link.is_empty() => {
                        reason.push(' ');
                        reason.push_str(&link);
                    }
                    Err(error) => tracing::debug!(%error,"no hosted session receipt"),
                    _ => {}
                }
                TurnOutcome::ended(TurnEndStatus::Failed, Some(reason))
            };
            if let Some(text) = &outcome.final_text {
                journal::append(&path, &[message(HistoryRole::Assistant, text.clone())]).await;
                if let Some(b) = &bridge {
                    b.text_delta(&id, &run, text, true);
                }
            } else if let Some(error) = &outcome.error {
                journal::append(&path, &[message(HistoryRole::System, error.clone())]).await;
            }
            if let Some(b) = &bridge {
                b.turn_ended(&id, &run, outcome.status.as_str(), outcome.error.as_deref());
            }
            drop(claim);
            guard.disarm();
            if let Some(sink) = sink {
                sink.turn_finished(&id, Some(run), outcome, now_ms()).await;
            }
            done.send_replace(true);
        });
        Ok(admission)
    }
    async fn steer(
        &self,
        thread: &ThreadRecord,
        _: &str,
        _: SteerHow,
    ) -> Result<SteerOutcome, RuntimeError> {
        Ok(if self.active.held(&thread.thread_id) {
            SteerOutcome::Rejected
        } else {
            SteerOutcome::TurnEnded
        })
    }
    async fn cancel(&self, thread: &ThreadRecord, _: &str) -> Result<(), RuntimeError> {
        if self.active.stop_admitted(&thread.thread_id).await
            && let Some(mut done) = self.active.with_turn(&thread.thread_id, |a| {
                a.stop.send_replace(true);
                a.done.clone()
            })
            && done.wait_for(|d| *d).await.is_err()
        {
            tracing::debug!("hosted worker ended before reporting stop");
        }
        Ok(())
    }
    async fn history(
        &self,
        thread: &ThreadRecord,
        limit: usize,
    ) -> Result<Vec<HistoryMessage>, RuntimeError> {
        journal::read(&self.transcript(session(thread)?), limit).await
    }
}
