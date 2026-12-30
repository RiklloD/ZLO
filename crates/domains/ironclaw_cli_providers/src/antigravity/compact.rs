//! Compacting an idle Antigravity session now (`ThreadAction::Compact`): a
//! host of its own (no browser, no MCP server) resumes the thread's ACP
//! session and sends agy's `/compact` as a prompt, then waits for its
//! answer. The host holds the thread's turn slot while it runs, so a turn
//! started meanwhile is `Busy`, a steer is queued for the next turn, and
//! Stop ends it like a turn (`session/cancel`, then the process group).

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ironclaw_orchestrator::model::{ThreadRecord, now_ms};
use ironclaw_orchestrator::runtime::RuntimeError;
use ironclaw_product_contracts::orchestration::ThreadActionOutcome;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::{mpsc, watch};

use super::fold::PromptFold;
use super::store::{INIT_TIMEOUT, SESSION_TIMEOUT};
use super::{ActiveTurn, AntigravityRuntime, Telemetry, launch, send_prompt, store};
use crate::rpc::{self, Inbound, RpcClient, RpcError};
use crate::slot::GroupGuard;

/// agy's own compaction command, sent as a prompt.
pub(super) const COMPACT_PROMPT: &str = "/compact";

/// How long a compaction may take before its host is given up on.
const COMPACT_TIMEOUT: Duration = Duration::from_secs(300);

/// What the person is told when the thread has no agent session yet.
const NOTHING_YET: &str = "Nothing to compact yet.";

/// How a compaction ended.
#[derive(Debug)]
enum Compacted {
    /// agy answered `/compact`; the context it reported, when it did.
    Done(Telemetry),
    /// Stop ended it.
    Cancelled,
    Failed(String),
}

impl AntigravityRuntime {
    pub(super) async fn compact(
        &self,
        thread: &ThreadRecord,
    ) -> Result<ThreadActionOutcome, RuntimeError> {
        // Claimed before any await: a turn or another compaction admitted
        // meanwhile gets `Busy`, and a dropped future frees the slot.
        let Some(claim) = self.active.claim(&thread.thread_id) else {
            return Ok(ThreadActionOutcome::Busy);
        };
        let key = thread
            .native_session_id
            .as_deref()
            .ok_or_else(|| RuntimeError::Rejected("thread has no antigravity session".into()))?;
        let Some(session_id) = store::read_session_id(&self.config.session_file(key)).await else {
            return Ok(ThreadActionOutcome::Done {
                note: NOTHING_YET.into(),
            });
        };
        launch::prepare_dirs(&self.config)
            .await
            .map_err(|e| RuntimeError::Unavailable(format!("antigravity dirs: {}", e.kind())))?;
        // A Stop while this prepared: no host is launched.
        if claim.is_cancelled() {
            return Ok(ThreadActionOutcome::Busy);
        }
        let work_dir = self.work_dir(&thread.thread_id);
        // Nobody is at a browser for this: a sign-in that needs one fails.
        let stubs = launch::browser_stubs(&self.config)
            .await
            .map_err(|e| RuntimeError::Unavailable(format!("browser stubs: {}", e.kind())))?;
        let mut command = launch::agent_command(&self.config, &work_dir);
        launch::without_browser(&mut command, &stubs).map_err(RuntimeError::Unavailable)?;
        let mut child = command
            .spawn()
            .map_err(|e| RuntimeError::Unavailable(format!("spawn antigravity: {}", e.kind())))?;
        let pgid = rpc::group_of(&child)
            .ok_or_else(|| RuntimeError::Unavailable("antigravity exited at spawn".into()))?;
        let mut group = GroupGuard::new(pgid, "antigravity: dropped compaction host");
        let (Some(stdin), Some(stdout), Some(stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            rpc::kill_group(pgid, "antigravity: half-spawned compaction host");
            return Err(RuntimeError::Unavailable(
                "antigravity stdio unavailable".into(),
            ));
        };
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                tracing::debug!(target: "antigravity", "compact stderr: {line}");
            }
        });
        let (client, inbound) =
            RpcClient::start_bounded(stdin, stdout, "antigravity", self.write_timeout);
        let cancelled = claim.cancel_flag();
        let session = Arc::new(Mutex::new(None));
        // Compaction takes no steers: with the receiver gone each one is
        // refused and the engine queues it for the next turn.
        let (steer, _) = mpsc::unbounded_channel();
        let (done_tx, done_rx) = watch::channel(false);
        let published = claim.fill(ActiveTurn {
            pgid,
            session: Arc::clone(&session),
            steer,
            admission: Arc::default(),
            run_id: format!("compact-{}", uuid::Uuid::new_v4()),
            done: done_rx,
        });
        if !published {
            drop((client, inbound));
            store::close_host(&mut child, pgid).await;
            group.disarm();
            return Ok(ThreadActionOutcome::Busy);
        }
        let opened = Opened {
            client: &client,
            session: &session,
            cancelled: &cancelled,
        };
        let result = tokio::time::timeout(
            COMPACT_TIMEOUT,
            self.run_compact(opened, inbound, &session_id, &work_dir),
        )
        .await
        .unwrap_or_else(|_| Compacted::Failed("timed out".into()));
        if let Ok(mut slot) = session.lock() {
            *slot = None;
        }
        drop(client);
        store::close_host(&mut child, pgid).await;
        group.disarm();
        drop(claim);
        #[expect(clippy::let_underscore_must_use, reason = "nobody waits on this slot")]
        let _ = done_tx.send(true);
        if cancelled.load(Ordering::SeqCst) {
            return Ok(ThreadActionOutcome::Busy);
        }
        match result {
            Compacted::Done(telemetry) => {
                if let (Some(telemetry), Some(sink)) = (telemetry, self.sink.upgrade()) {
                    sink.turn_telemetry(&thread.thread_id, telemetry, now_ms())
                        .await;
                }
                Ok(ThreadActionOutcome::Done {
                    note: "Compacted the thread's context.".into(),
                })
            }
            Compacted::Cancelled => Ok(ThreadActionOutcome::Busy),
            Compacted::Failed(reason) => Err(RuntimeError::Unavailable(format!(
                "antigravity compaction failed ({reason})"
            ))),
        }
    }

    /// `initialize`, `authenticate`, `session/resume`, then `/compact` and
    /// its answer. The client offers no file system or terminal, and any
    /// permission the agent asks for meanwhile is cancelled.
    async fn run_compact(
        &self,
        opened: Opened<'_>,
        mut inbound: mpsc::UnboundedReceiver<Inbound>,
        session_id: &str,
        work_dir: &Path,
    ) -> Compacted {
        let client = opened.client;
        let ready = async {
            let init = client
                .request("initialize", store::initialize_params(), INIT_TIMEOUT)
                .await?;
            client
                .request(
                    "authenticate",
                    json!({"methodId": launch::auth_method(&init, &self.config.auth_method)}),
                    self.config.auth_timeout,
                )
                .await?;
            client
                .request(
                    "session/resume",
                    json!({"sessionId": session_id, "cwd": work_dir.display().to_string(), "mcpServers": []}),
                    SESSION_TIMEOUT,
                )
                .await
        }
        .await;
        if let Err(error) = ready {
            return Compacted::Failed(error.label());
        }
        // Queued under the session lock Stop takes for its cancel: a Stop
        // that already landed wins, and none is missed after this.
        let sent = match opened.session.lock() {
            Ok(_) if opened.cancelled.load(Ordering::SeqCst) => return Compacted::Cancelled,
            Ok(mut slot) => {
                *slot = Some((client.clone(), session_id.to_string()));
                send_prompt(client, session_id, COMPACT_PROMPT, &[])
            }
            Err(_) => return Compacted::Failed("session lock poisoned".into()),
        };
        let mut pending = match sent {
            Ok((pending, _written)) => pending,
            Err(error) => return Compacted::Failed(error.label()),
        };
        let mut fold = PromptFold::default();
        let answer: Result<Value, RpcError> = loop {
            tokio::select! {
                answer = &mut pending => break answer,
                next = inbound.recv() => match next {
                    Some(message) => answer_inbound(client, session_id, message, &mut fold),
                    None => break Err(RpcError::Closed),
                },
            }
        };
        // Updates sent just before the answer.
        while let Ok(message) = inbound.try_recv() {
            answer_inbound(client, session_id, message, &mut fold);
        }
        match answer {
            Ok(result) if result["stopReason"].as_str() == Some("cancelled") => {
                Compacted::Cancelled
            }
            Ok(result) => Compacted::Done(fold.telemetry(&self.config.runtime_id, Some(&result))),
            Err(_) if opened.cancelled.load(Ordering::SeqCst) => Compacted::Cancelled,
            Err(error) => Compacted::Failed(error.label()),
        }
    }
}

/// The compaction host's connection and the slot Stop reaches it through.
struct Opened<'a> {
    client: &'a RpcClient,
    session: &'a Arc<Mutex<Option<(RpcClient, String)>>>,
    cancelled: &'a Arc<AtomicBool>,
}

/// Fold this session's updates (its context use); cancel any permission
/// the agent asks for, refuse every other request.
fn answer_inbound(client: &RpcClient, session_id: &str, message: Inbound, fold: &mut PromptFold) {
    match message {
        Inbound::Notification { method, params } => {
            if method == "session/update"
                && params.get("sessionId").and_then(Value::as_str) == Some(session_id)
            {
                fold.push_update(&params["update"], Instant::now());
            }
        }
        Inbound::Request { id, method, .. } => {
            let sent = if method == "session/request_permission" {
                client.respond(&id, json!({"outcome": {"outcome": "cancelled"}}))
            } else {
                client.respond_error(&id, -32601, "method not supported by this client")
            };
            if let Err(error) = sent {
                tracing::debug!(error = %error.label(), "antigravity: compaction reply not sent");
            }
        }
    }
}
