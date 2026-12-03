//! Generic Agent Client Protocol (ACP v1) CLI runtime.
//!
//! Speaks standard newline-delimited JSON-RPC 2.0 ACP over stdio
//! (`initialize` -> `session/new` -> `session/prompt` / `session/cancel`),
//! reusing [`crate::rpc::RpcClient`], [`crate::journal`], and
//! [`crate::permissions::decide`].
//!
//! Any ACP-compliant coding-agent CLI (OpenCode, Cursor Agent, Factory Droid,
//! Kiro, or a custom user-configured binary) can be registered with a single
//! [`AcpAgentSpec`] descriptor. All permission prompts fail closed through the
//! host bridge (and are denied when no bridge is attached).

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use async_trait::async_trait;
use ironclaw_host_api::ids::ThreadId;
use ironclaw_orchestrator::model::{RuntimeId, ThreadRecord, ThreadScope, now_ms};
use ironclaw_orchestrator::runtime::*;
use serde_json::{Value, json};
use tokio::process::Command;
use tokio::sync::oneshot;

use crate::bridge::CliBridge;
use crate::journal;
use crate::permissions::{self, PermissionDecision, PermissionRequest};
use crate::rpc::{self, Inbound, RpcClient};

const RPC_TIMEOUT: Duration = Duration::from_secs(60);
const TURN_TIMEOUT: Duration = Duration::from_secs(3600);

/// Declarative descriptor for an ACP-compliant CLI agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpAgentSpec {
    /// Orchestrator runtime id (e.g. `"opencode"`, `"cursor-agent"`).
    pub runtime_id: String,
    /// Provider id shown in the model catalog.
    pub provider_id: String,
    /// Human-readable display name.
    pub display_name: String,
    /// Executable name or absolute path.
    pub binary: String,
    /// CLI arguments that start the stdio ACP server (e.g. `["acp"]`).
    pub args: Vec<String>,
    /// Default model identifier advertised when the agent does not return a catalog.
    pub default_model: String,
}

/// Built-in ACP-compliant coding-agent CLIs discovered automatically when installed.
pub fn builtin_acp_specs() -> Vec<AcpAgentSpec> {
    vec![
        AcpAgentSpec {
            runtime_id: "opencode".into(),
            provider_id: "opencode".into(),
            display_name: "OpenCode".into(),
            binary: "opencode".into(),
            args: vec!["acp".into()],
            default_model: "default".into(),
        },
        AcpAgentSpec {
            runtime_id: "cursor-agent".into(),
            provider_id: "cursor".into(),
            display_name: "Cursor Agent".into(),
            binary: "cursor-agent".into(),
            args: vec!["acp".into()],
            default_model: "default".into(),
        },
        AcpAgentSpec {
            runtime_id: "droid".into(),
            provider_id: "factory".into(),
            display_name: "Factory Droid".into(),
            binary: "droid".into(),
            args: vec!["acp".into()],
            default_model: "default".into(),
        },
        AcpAgentSpec {
            runtime_id: "kiro".into(),
            provider_id: "kiro".into(),
            display_name: "Kiro".into(),
            binary: "kiro-cli".into(),
            args: vec!["acp".into()],
            default_model: "default".into(),
        },
    ]
}

#[derive(Debug, Clone)]
pub struct GenericAcpConfig {
    pub spec: AcpAgentSpec,
    pub binary_path: PathBuf,
    pub default_work_dir: PathBuf,
    pub state_dir: PathBuf,
    pub bridge: Option<Arc<CliBridge>>,
}

struct RunningTurn {
    cancel_tx: Option<oneshot::Sender<()>>,
}

/// Orchestrator [`TurnRuntime`] backed by any stdio ACP v1 CLI.
pub struct GenericAcpRuntime {
    config: GenericAcpConfig,
    runtime_id: RuntimeId,
    sink: Weak<dyn TurnEventSink>,
    running: Arc<Mutex<HashMap<ThreadId, RunningTurn>>>,
    sessions: Arc<Mutex<HashMap<ThreadId, String>>>,
}

impl GenericAcpRuntime {
    pub fn new(
        config: GenericAcpConfig,
        sink: Weak<dyn TurnEventSink>,
    ) -> Result<Self, RuntimeError> {
        let runtime_id = RuntimeId::new(config.spec.runtime_id.clone())
            .map_err(|e| RuntimeError::Rejected(format!("invalid ACP runtime id: {e}")))?;
        Ok(Self {
            config,
            runtime_id,
            sink,
            running: Arc::new(Mutex::new(HashMap::new())),
            sessions: Arc::new(Mutex::new(HashMap::new())),
        })
    }

    fn transcript_path(&self, thread_id: &ThreadId) -> PathBuf {
        let safe: String = thread_id
            .to_string()
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        self.config
            .state_dir
            .join("transcripts")
            .join(format!("{safe}.jsonl"))
    }
}

#[async_trait]
impl TurnRuntime for GenericAcpRuntime {
    fn id(&self) -> RuntimeId {
        self.runtime_id.clone()
    }

    fn capabilities(&self) -> RuntimeCapabilities {
        RuntimeCapabilities::default()
    }

    async fn create_thread(&self, request: CreateThread) -> Result<CreatedThread, RuntimeError> {
        let thread_id = ThreadId::new(format!("thread:{}", uuid::Uuid::new_v4()))
            .map_err(|e| RuntimeError::Unavailable(e.to_string()))?;
        Ok(CreatedThread {
            thread_id,
            native_session_id: None,
            provider: Some(self.config.spec.provider_id.clone()),
            model: request
                .model
                .or_else(|| Some(self.config.spec.default_model.clone())),
        })
    }

    async fn start_turn(
        &self,
        thread: &ThreadRecord,
        input: TurnInput,
    ) -> Result<TurnAdmission, RuntimeError> {
        let (cancel_tx, cancel_rx) = oneshot::channel();
        {
            let mut guard = self
                .running
                .lock()
                .map_err(|_| RuntimeError::Unavailable("acp runtime state poisoned".into()))?;
            if guard.contains_key(&thread.thread_id) {
                return Err(RuntimeError::Rejected(
                    "thread already has a running ACP turn".into(),
                ));
            }
            guard.insert(
                thread.thread_id.clone(),
                RunningTurn {
                    cancel_tx: Some(cancel_tx),
                },
            );
        }

        let run_id = format!("acp-{}", uuid::Uuid::new_v4());
        let work_dir = input
            .work_dir
            .clone()
            .or_else(|| input.profile.as_ref().and_then(|p| p.folder.clone()))
            .unwrap_or_else(|| self.config.default_work_dir.clone());
        let transcript = self.transcript_path(&thread.thread_id);
        let prompt_text = input.text.clone();
        let config = self.config.clone();
        let sink = Weak::clone(&self.sink);
        let running = Arc::clone(&self.running);
        let sessions = Arc::clone(&self.sessions);
        let thread_record = thread.clone();
        let run_id_clone = run_id.clone();

        tokio::spawn(async move {
            let outcome = run_acp_turn(
                AcpTurnContext {
                    config: &config,
                    thread: &thread_record,
                    run_id: &run_id_clone,
                    work_dir: &work_dir,
                    prompt_text: &prompt_text,
                    transcript: &transcript,
                    sessions: &sessions,
                },
                cancel_rx,
            )
            .await;

            if let Ok(mut guard) = running.lock() {
                guard.remove(&thread_record.thread_id);
            }
            if let Some(sink) = sink.upgrade() {
                sink.turn_finished(
                    &thread_record.thread_id,
                    Some(run_id_clone),
                    outcome,
                    now_ms(),
                )
                .await;
            }
        });

        Ok(TurnAdmission::Started {
            run_id: Some(run_id),
        })
    }

    async fn steer(
        &self,
        _thread: &ThreadRecord,
        _text: &str,
        _how: SteerHow,
    ) -> Result<SteerOutcome, RuntimeError> {
        Err(RuntimeError::Unsupported("steer"))
    }

    async fn cancel(&self, thread: &ThreadRecord, _reason: &str) -> Result<(), RuntimeError> {
        let tx = self.running.lock().ok().and_then(|mut guard| {
            guard
                .get_mut(&thread.thread_id)
                .and_then(|r| r.cancel_tx.take())
        });
        if let Some(tx) = tx
            && tx.send(()).is_err()
        {
            tracing::debug!("ACP turn already finished before cancel signal");
        }
        Ok(())
    }

    async fn history(
        &self,
        thread: &ThreadRecord,
        limit: usize,
    ) -> Result<Vec<HistoryMessage>, RuntimeError> {
        let path = self.transcript_path(&thread.thread_id);
        journal::read(&path, limit).await
    }

    fn supports_work_dir(&self) -> bool {
        true
    }

    fn default_work_dir(&self) -> Option<PathBuf> {
        Some(self.config.default_work_dir.clone())
    }

    async fn catalog(&self, _scope: &ThreadScope) -> Result<Vec<CatalogProvider>, RuntimeError> {
        Ok(vec![CatalogProvider {
            provider: self.config.spec.provider_id.clone(),
            name: self.config.spec.display_name.clone(),
            authenticated: true,
            current: false,
            models: vec![self.config.spec.default_model.clone()],
            efforts: Vec::new(),
            model_efforts: BTreeMap::new(),
            brand: None,
            launch: None,
        }])
    }
}

async fn finish_child(child: &mut tokio::process::Child) {
    if let Some(pgid) = rpc::group_of(child) {
        rpc::end_group(child, pgid, Duration::from_secs(2)).await;
    } else if let Err(e) = child.kill().await {
        tracing::debug!(error = %e, "ACP child already exited before kill");
    }
}

struct AcpTurnContext<'a> {
    config: &'a GenericAcpConfig,
    thread: &'a ThreadRecord,
    run_id: &'a str,
    work_dir: &'a Path,
    prompt_text: &'a str,
    transcript: &'a Path,
    sessions: &'a Arc<Mutex<HashMap<ThreadId, String>>>,
}

async fn run_acp_turn(
    ctx: AcpTurnContext<'_>,
    mut cancel_rx: oneshot::Receiver<()>,
) -> TurnOutcome {
    let AcpTurnContext {
        config,
        thread,
        run_id,
        work_dir,
        prompt_text,
        transcript,
        sessions,
    } = ctx;
    journal::append(
        transcript,
        &[journal::message(
            HistoryRole::User,
            prompt_text.to_string(),
            Vec::new(),
        )],
    )
    .await;

    let mut cmd = Command::new(&config.binary_path);
    cmd.args(&config.spec.args)
        .current_dir(work_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());

    #[cfg(unix)]
    unsafe {
        cmd.pre_exec(|| {
            if let Err(e) = nix::unistd::setsid() {
                return Err(std::io::Error::from_raw_os_error(e as i32));
            }
            Ok(())
        });
    }

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return TurnOutcome::ended(
                TurnEndStatus::Failed,
                Some(format!("failed to start {}: {e}", config.spec.display_name)),
            );
        }
    };

    let Some(stdin) = child.stdin.take() else {
        finish_child(&mut child).await;
        return TurnOutcome::ended(
            TurnEndStatus::Failed,
            Some("ACP child stdin unavailable".into()),
        );
    };
    let Some(stdout) = child.stdout.take() else {
        finish_child(&mut child).await;
        return TurnOutcome::ended(
            TurnEndStatus::Failed,
            Some("ACP child stdout unavailable".into()),
        );
    };

    let (client, mut inbound) = RpcClient::start(stdin, stdout, "acp");

    // 1. ACP initialize handshake.
    if let Err(e) = client
        .request(
            "initialize",
            json!({
                "protocolVersion": 1,
                "clientCapabilities": {},
                "clientInfo": {
                    "name": "zlo",
                    "version": env!("CARGO_PKG_VERSION"),
                }
            }),
            RPC_TIMEOUT,
        )
        .await
    {
        finish_child(&mut child).await;
        return TurnOutcome::ended(
            TurnEndStatus::Failed,
            Some(format!("ACP initialize failed: {}", e.label())),
        );
    }

    // 2. Reuse or create ACP session.
    let existing_session = sessions
        .lock()
        .ok()
        .and_then(|g| g.get(&thread.thread_id).cloned());
    let session_id = match existing_session {
        Some(id) => id,
        None => {
            let created = match client
                .request(
                    "session/new",
                    json!({
                        "cwd": work_dir.to_string_lossy(),
                        "mcpServers": [],
                    }),
                    RPC_TIMEOUT,
                )
                .await
            {
                Ok(v) => v,
                Err(e) => {
                    finish_child(&mut child).await;
                    return TurnOutcome::ended(
                        TurnEndStatus::Failed,
                        Some(format!("ACP session/new failed: {}", e.label())),
                    );
                }
            };
            let Some(id) = created
                .get("sessionId")
                .and_then(Value::as_str)
                .map(str::to_string)
            else {
                finish_child(&mut child).await;
                return TurnOutcome::ended(
                    TurnEndStatus::Failed,
                    Some("ACP session/new did not return sessionId".into()),
                );
            };
            if let Ok(mut g) = sessions.lock() {
                g.insert(thread.thread_id.clone(), id.clone());
            }
            id
        }
    };

    // 3. Drive session/prompt while processing inbound updates & permission gates.
    let prompt_fut = client.request(
        "session/prompt",
        json!({
            "sessionId": session_id,
            "prompt": [{
                "type": "text",
                "text": prompt_text,
            }],
        }),
        TURN_TIMEOUT,
    );
    tokio::pin!(prompt_fut);

    let mut reply_buf = String::new();
    let mut tool_calls: Vec<String> = Vec::new();
    let outcome = loop {
        tokio::select! {
            _ = &mut cancel_rx => {
                if let Err(e) = client.notify("session/cancel", Some(json!({ "sessionId": session_id }))) {
                    tracing::debug!(error = %e.label(), "ACP session/cancel notify failed");
                }
                break TurnOutcome::ended(TurnEndStatus::Cancelled, None);
            }
            res = &mut prompt_fut => {
                // Drain any already-buffered `session/update` notifications
                // emitted right before the `session/prompt` response frame.
                while let Ok(msg) = inbound.try_recv() {
                    if let Inbound::Notification { method, params } = msg
                        && method == "session/update"
                    {
                        fold_session_update(&params, &mut reply_buf, &mut tool_calls);
                    }
                }
                match res {
                    Ok(val) => {
                        let stop_reason = val
                            .get("stopReason")
                            .and_then(Value::as_str)
                            .unwrap_or("end_turn");
                        if stop_reason == "cancelled" {
                            break TurnOutcome::ended(TurnEndStatus::Cancelled, None);
                        }
                        break TurnOutcome::completed(
                            (!reply_buf.is_empty()).then_some(reply_buf.clone()),
                        );
                    }
                    Err(e) => {
                        break TurnOutcome::ended(
                            TurnEndStatus::Failed,
                            Some(format!("ACP prompt failed: {}", e.label())),
                        );
                    }
                }
            }
            msg = inbound.recv() => {
                let Some(msg) = msg else { continue };
                match msg {
                    Inbound::Notification { method, params } if method == "session/update" => {
                        fold_session_update(&params, &mut reply_buf, &mut tool_calls);
                    }
                    Inbound::Request { id, method, params } if method == "session/request_permission" => {
                        handle_permission_request(
                            &client,
                            &id,
                            &params,
                            config,
                            thread,
                            run_id,
                            &session_id,
                        ).await;
                    }
                    Inbound::Request { id, method, .. } => {
                        if let Err(e) = client.respond_error(
                            &id,
                            -32601,
                            &format!("unsupported ACP client method `{method}`"),
                        ) {
                            tracing::debug!(error = %e.label(), "ACP error reply failed");
                        }
                    }
                    Inbound::Notification { .. } => {}
                }
            }
        }
    };

    finish_child(&mut child).await;

    if outcome.status == TurnEndStatus::Completed
        && let Some(ref text) = outcome.final_text
    {
        journal::append(
            transcript,
            &[journal::message(
                HistoryRole::Assistant,
                text.clone(),
                tool_calls,
            )],
        )
        .await;
    }

    outcome
}

fn fold_session_update(params: &Value, reply_buf: &mut String, tool_calls: &mut Vec<String>) {
    let update = params.get("update").unwrap_or(params);
    let kind = update
        .get("sessionUpdate")
        .and_then(Value::as_str)
        .unwrap_or_default();
    match kind {
        "agent_message_chunk" => {
            if let Some(text) = update
                .get("content")
                .and_then(|c| c.get("text"))
                .and_then(Value::as_str)
            {
                reply_buf.push_str(text);
            }
        }
        "tool_call" => {
            if let Some(title) = update.get("title").and_then(Value::as_str) {
                tool_calls.push(title.to_string());
            }
        }
        _ => {}
    }
}

async fn handle_permission_request(
    client: &RpcClient,
    id: &Value,
    params: &Value,
    config: &GenericAcpConfig,
    thread: &ThreadRecord,
    run_id: &str,
    session_id: &str,
) {
    let tool_name = params
        .get("toolCall")
        .and_then(|t| t.get("title").or_else(|| t.get("kind")))
        .and_then(Value::as_str)
        .unwrap_or("tool")
        .to_string();
    let allow_option = params
        .get("options")
        .and_then(Value::as_array)
        .and_then(|opts| {
            opts.iter()
                .find(|o| {
                    matches!(
                        o.get("kind").and_then(Value::as_str),
                        Some("allow_once" | "allow_always")
                    )
                })
                .and_then(|o| o.get("optionId"))
                .and_then(Value::as_str)
                .map(str::to_string)
        });

    let claim = permissions::claim(config.bridge.as_deref(), &thread.thread_id, run_id);
    let decision = permissions::decide(
        config.bridge.as_deref(),
        &thread.thread_id,
        run_id,
        &PermissionRequest {
            runtime: config.spec.runtime_id.clone(),
            session_id: session_id.to_string(),
            tool: tool_name,
            subject: None,
            reason: None,
        },
        claim,
    )
    .await;

    let outcome = match (decision, allow_option) {
        (PermissionDecision::AllowOnce, Some(option_id)) => json!({
            "outcome": { "outcome": "selected", "optionId": option_id }
        }),
        _ => json!({
            "outcome": { "outcome": "cancelled" }
        }),
    };
    if let Err(e) = client.respond(id, outcome) {
        tracing::debug!(error = %e.label(), "ACP permission reply failed");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex as StdMutex;

    struct RecordingSink {
        finished: StdMutex<Vec<(ThreadId, TurnOutcome)>>,
        notify: tokio::sync::Notify,
    }

    impl RecordingSink {
        fn new() -> Self {
            Self {
                finished: StdMutex::new(Vec::new()),
                notify: tokio::sync::Notify::new(),
            }
        }
    }

    #[async_trait]
    impl TurnEventSink for RecordingSink {
        async fn turn_started(
            &self,
            _thread_id: &ThreadId,
            _run_id: Option<String>,
            _at: ironclaw_orchestrator::model::Millis,
        ) {
        }

        async fn turn_finished(
            &self,
            thread_id: &ThreadId,
            _run_id: Option<String>,
            outcome: TurnOutcome,
            _at: ironclaw_orchestrator::model::Millis,
        ) {
            self.finished
                .lock()
                .expect("lock")
                .push((thread_id.clone(), outcome));
            self.notify.notify_waiters();
        }
    }

    #[tokio::test]
    async fn generic_acp_runtime_drives_handshake_streaming_and_fail_closed_permission() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let script_path = tmp.path().join("mock-acp.sh");
        std::fs::write(
            &script_path,
            r#"#!/bin/sh
while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*)
      printf '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentCapabilities":{}}}\n'
      ;;
    *'"method":"session/new"'*)
      printf '{"jsonrpc":"2.0","id":2,"result":{"sessionId":"sess-42"}}\n'
      ;;
    *'"method":"session/prompt"'*)
      printf '{"jsonrpc":"2.0","id":99,"method":"session/request_permission","params":{"toolCall":{"title":"shell"},"options":[{"optionId":"yes","kind":"allow_once"}]}}\n'
      IFS= read -r perm_reply
      case "$perm_reply" in
        *'"cancelled"'*)
          printf '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"sess-42","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"Hello "}}}}\n'
          printf '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"sess-42","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"from ACP!"}}}}\n'
          printf '{"jsonrpc":"2.0","id":3,"result":{"stopReason":"end_turn"}}\n'
          ;;
        *)
          printf '{"jsonrpc":"2.0","id":3,"error":{"code":-32000,"message":"expected fail-closed cancel"}}\n'
          ;;
      esac
      ;;
  esac
done
"#,
        )
        .expect("write script");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755))
                .expect("chmod");
        }

        let sink: Arc<RecordingSink> = Arc::new(RecordingSink::new());
        let sink_trait: Arc<dyn TurnEventSink> = Arc::clone(&sink) as Arc<dyn TurnEventSink>;
        let runtime = GenericAcpRuntime::new(
            GenericAcpConfig {
                spec: AcpAgentSpec {
                    runtime_id: "mock-acp".into(),
                    provider_id: "mock".into(),
                    display_name: "Mock ACP".into(),
                    binary: "mock-acp".into(),
                    args: Vec::new(),
                    default_model: "default".into(),
                },
                binary_path: script_path,
                default_work_dir: tmp.path().to_path_buf(),
                state_dir: tmp.path().join("state"),
                bridge: None,
            },
            Arc::downgrade(&sink_trait),
        )
        .expect("runtime");

        let thread_id = ThreadId::new("thread:acp-test").expect("valid");
        let scope = ThreadScope {
            tenant_id: ironclaw_host_api::ids::TenantId::new("tenant:t").expect("t"),
            user_id: ironclaw_host_api::ids::UserId::new("user:u").expect("u"),
            agent_id: None,
            project_id: None,
        };
        let thread = ThreadRecord::new(thread_id.clone(), scope, runtime.id());

        let admission = runtime
            .start_turn(
                &thread,
                TurnInput {
                    text: "say hi".into(),
                    memory: None,
                    origin: TurnOrigin::UserPrompt,
                    model: None,
                    goal: None,
                    effort: None,
                    profile: None,
                    files: Vec::new(),
                    work_dir: Some(tmp.path().to_path_buf()),
                },
            )
            .await
            .expect("start_turn");
        assert!(matches!(admission, TurnAdmission::Started { .. }));

        tokio::time::timeout(Duration::from_secs(10), sink.notify.notified())
            .await
            .expect("turn finished in time");

        {
            let finished = sink.finished.lock().expect("lock");
            assert_eq!(finished.len(), 1);
            assert_eq!(finished[0].1.status, TurnEndStatus::Completed);
            assert_eq!(finished[0].1.final_text.as_deref(), Some("Hello from ACP!"));
        }

        let history = runtime.history(&thread, 10).await.expect("history");
        assert_eq!(history.len(), 2);
        assert_eq!(history[0].role, HistoryRole::User);
        assert_eq!(history[1].role, HistoryRole::Assistant);
        assert_eq!(history[1].text, "Hello from ACP!");
    }
}
