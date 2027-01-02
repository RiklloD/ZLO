//! Compacting an idle thread now (`ThreadAction::Compact`) with the agent's
//! own command, sent as a prompt by a process of its own. It holds the
//! thread's turn slot meanwhile, so a turn is `Busy` and Stop ends it.

use std::sync::Arc;
use std::sync::atomic::{AtomicI32, Ordering};
use std::time::{Duration, Instant};

use ironclaw_orchestrator::model::{ThreadRecord, now_ms};
use ironclaw_orchestrator::runtime::RuntimeError;
use ironclaw_orchestrator::telemetry::TurnTelemetry;
use ironclaw_product_contracts::orchestration::ThreadActionOutcome;
use serde_json::{Value, json};
use tokio::sync::watch;

use super::agents::Reach;
use super::failure::{self, Stage};
use super::host::Host;
use super::open::{LATE_LIST, enter, initialize_params, resume_method};
use super::wire::{self, Session};
use super::{AcpRuntime, ActiveTurn, SharedSession};
use crate::antigravity::fold::PromptFold;
use crate::antigravity::store;
use crate::rpc::{Inbound, RpcError};

const COMPACT_TIMEOUT: Duration = Duration::from_secs(300);
const NOTHING_YET: &str = "Nothing to compact yet.";

impl AcpRuntime {
    pub(super) async fn compact(
        &self,
        thread: &ThreadRecord,
    ) -> Result<ThreadActionOutcome, RuntimeError> {
        let Some(command) = self.config.agent.compact else {
            return Err(RuntimeError::Unsupported("compaction"));
        };
        // Claimed before any await: a turn admitted meanwhile gets `Busy`.
        let Some(claim) = self.active.claim(&thread.thread_id) else {
            return Ok(ThreadActionOutcome::Busy);
        };
        let stored = match thread.native_session_id.as_deref() {
            Some(key) => store::read_session_id(&self.config.session_file(key)).await,
            None => None,
        };
        let Some(id) = stored else {
            return Ok(ThreadActionOutcome::Done {
                note: NOTHING_YET.into(),
            });
        };
        if claim.is_cancelled() {
            return Ok(ThreadActionOutcome::Busy);
        }
        let work_dir = self.work_dir(&thread.thread_id);
        let mut host = Host::start(&self.config, &work_dir, &Reach::Folder)?;
        let session = SharedSession::default();
        let (done_tx, done) = watch::channel(false);
        let (stop, _) = watch::channel(false);
        let cancelled = claim.cancel_flag();
        let published = claim.fill(ActiveTurn {
            pgid: Arc::new(AtomicI32::new(host.pgid)),
            session: Arc::clone(&session),
            stop,
            done,
        });
        if !published {
            host.close().await;
            return Ok(ThreadActionOutcome::Busy);
        }
        let run = self.run_compact(&mut host, &session, (&id, command), &work_dir);
        let result = tokio::time::timeout(COMPACT_TIMEOUT, run)
            .await
            .unwrap_or(Err(RpcError::Timeout)); // silent-ok: the timeout is the error
        let failed = match &result {
            Err(error) => {
                let exit = host.exit().await;
                failure::outcome(&self.config.agent, Stage::Working, error, &exit).error
            }
            Ok(_) => None,
        };
        if let Ok(mut open) = session.lock() {
            *open = None;
        }
        host.close().await;
        drop(claim);
        done_tx.send_replace(true);
        if cancelled.load(Ordering::SeqCst) {
            return Ok(ThreadActionOutcome::Busy);
        }
        match result {
            Ok(Some(telemetry)) => {
                if let Some(sink) = self.sink.upgrade() {
                    sink.turn_telemetry(&thread.thread_id, telemetry, now_ms())
                        .await;
                }
            }
            Ok(None) => {}
            Err(_) => return Err(RuntimeError::Unavailable(failed.unwrap_or_default())), // silent-ok: an Option, set for every error above
        }
        Ok(ThreadActionOutcome::Done {
            note: "Compacted the thread's context.".into(),
        })
    }

    /// Resume the session, wait for it to list its command, and send that.
    /// Nothing the agent asks for meanwhile is allowed.
    async fn run_compact(
        &self,
        host: &mut Host,
        shared: &SharedSession,
        (id, command): (&str, &str),
        work_dir: &std::path::Path,
    ) -> Result<Option<TurnTelemetry>, RpcError> {
        let missing = |message: &str| RpcError::Remote {
            code: -32601,
            message: message.into(),
        };
        let mut session = Session::default();
        let params = initialize_params(false);
        let init = host
            .ask(&mut session, "initialize", params, store::INIT_TIMEOUT)
            .await?;
        let method = resume_method(&init).ok_or_else(|| missing("no resume"))?;
        let base = json!({"cwd": work_dir, "sessionId": id});
        let agent = (&self.config.agent, &init);
        enter(host, &mut session, agent, (method, &base), &mut Vec::new()).await?;
        host.hear(&mut session, LATE_LIST, |s| s.has_command(command))
            .await;
        if !session.has_command(command) {
            return Err(missing("no such command"));
        }
        let prompt = json!({"sessionId": id, "prompt": [{"type": "text", "text": command}]});
        let reply = {
            let Ok(mut open) = shared.lock() else {
                return Err(RpcError::Closed);
            };
            *open = Some((host.client.clone(), id.to_string()));
            host.client.start_request("session/prompt", prompt)?
        };
        let mut reply = std::pin::pin!(reply.wait(COMPACT_TIMEOUT));
        let mut fold = PromptFold::default();
        let mut read = |message: Inbound| match message {
            Inbound::Notification { method, params } => {
                if method == "session/update" && params["sessionId"].as_str() == Some(id) {
                    fold.push_update(&params["update"], Instant::now());
                }
            }
            Inbound::Request { id, method, .. } => wire::refuse(&host.client, &id, &method),
        };
        let mut answer: Value = loop {
            tokio::select! {
                answer = &mut reply => break answer?,
                Some(message) = host.inbound.recv() => read(message),
            }
        };
        while let Ok(message) = host.inbound.try_recv() {
            read(message);
        }
        wire::whole_usage(&mut answer);
        Ok(fold.telemetry(self.config.agent.id, Some(&answer)))
    }
}
