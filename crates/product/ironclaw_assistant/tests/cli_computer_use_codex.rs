//! Computer use over Codex's ask and ZLO's route, against the real
//! computer-use bridge provider (`register_computer_use_bridge_tools`): a
//! fake `codex app-server` (a POSIX shell script) lists the route's tools,
//! asks before a computer-use call (an `mcp_tool_call` elicitation), and once
//! accepted waits for the test to change the person's state before it makes
//! the call over the route. A refusal answered at the ask binds the call:
//! the engine is never reached and Codex reads the original refusal.
#![deny(clippy::let_underscore_must_use)]

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use async_trait::async_trait;
use ironclaw_approvals::{
    ApprovalSettingsProvider, FullAccessSource, ToolOverrideLookup, ToolPermissionOverride,
};
use ironclaw_assistant::computer_use::cli_bridge::register_computer_use_bridge_tools;
use ironclaw_cli_providers::bridge::{CliBridge, DEFAULT_APPROVAL_TIMEOUT, GateAnswer, LiveEvent};
use ironclaw_cli_providers::codex::{CodexConfig, CodexRuntime};
use ironclaw_host_api::ids::{CapabilityId, InvocationId, TenantId, ThreadId, UserId};
use ironclaw_host_api::resource::ResourceScope;
use ironclaw_host_api::scope::Principal;
use ironclaw_host_api::turn::DenialFeedback;
use ironclaw_orchestrator::engine::Engine;
use ironclaw_orchestrator::model::{Millis, RuntimeId, ThreadRecord, ThreadScope};
use ironclaw_orchestrator::runtime::{
    CreateThread, TurnEventSink, TurnInput, TurnOrigin, TurnOutcome, TurnRuntime,
};
use ironclaw_product_contracts::computer_use::{
    ComputerUseControlAction, ComputerUseEngineBinding, ComputerUseFrameRequest,
    ComputerUseSession, ComputerUseSessions, ComputerUseToolEffect, ComputerUseToolSpec,
};
use serde_json::{Value, json};

/// The engine side: one reading and one acting tool, every call recorded
/// (none may arrive here), and the threads set to read-only.
#[derive(Default)]
struct Sessions {
    calls: Mutex<Vec<String>>,
    read_only: Mutex<Vec<ComputerUseSession>>,
}

fn spec(name: &str, effect: ComputerUseToolEffect) -> ComputerUseToolSpec {
    ComputerUseToolSpec {
        name: name.into(),
        description: format!("{name} desc"),
        input_schema: json!({"type": "object", "properties": {"app": {"type": "string"}}}),
        engine: Some("eng-a".into()),
        generation: Some("g1".into()),
        effect,
    }
}

#[async_trait]
impl ComputerUseSessions for Sessions {
    fn tools(&self) -> Arc<[ComputerUseToolSpec]> {
        vec![
            spec("get_app_state", ComputerUseToolEffect::Read),
            spec("click", ComputerUseToolEffect::Act),
        ]
        .into()
    }
    fn pointer(&self) -> Option<String> {
        None
    }
    async fn call_tool(
        &self,
        _: ResourceScope,
        _: Option<&ComputerUseEngineBinding>,
        tool: &str,
        _: Value,
    ) -> Value {
        self.calls.lock().unwrap().push(tool.to_string());
        json!({"ok": true, "result": "Finder window tree"})
    }
    fn session_view(&self, _: &ComputerUseSession, _: Option<u64>) -> Value {
        Value::Null
    }
    fn viewer_state(&self, _: &TenantId, _: &UserId, _: Option<&str>) -> Value {
        Value::Null
    }
    async fn window_frame(&self, _: &ComputerUseSession, _: &ComputerUseFrameRequest) -> Value {
        Value::Null
    }
    async fn control(
        &self,
        _: &ComputerUseSession,
        _: ComputerUseControlAction,
        _: Option<&str>,
    ) -> Value {
        Value::Null
    }
    fn refusal_before_approval(&self, session: &ComputerUseSession, tool: &str) -> Option<Value> {
        (tool != "get_app_state" && self.read_only.lock().unwrap().contains(session)).then(
            || json!({"ok": false, "code": "read_only", "error": "This thread is read-only."}),
        )
    }
    async fn thread_stopped(&self, _: &TenantId, _: &ThreadId) {}
    async fn turn_ended(&self, _: &TenantId, _: &ThreadId) {}
}

/// The thread owner's per-tool setting, as the in-app gate's settings
/// provider answers it.
#[derive(Default)]
struct Settings(Mutex<Option<ToolOverrideLookup>>);

#[async_trait]
impl ApprovalSettingsProvider for Settings {
    async fn global_auto_approve(&self, _: &ResourceScope) -> bool {
        false
    }
    async fn tool_always_allow(&self, _: &ResourceScope, _: &CapabilityId, _: &Principal) -> bool {
        false
    }
    async fn tool_override_lookup(
        &self,
        _: &ResourceScope,
        _: &CapabilityId,
    ) -> ToolOverrideLookup {
        self.0.lock().unwrap().unwrap_or(ToolOverrideLookup::Unset)
    }
    async fn full_access_source(&self, _: &ResourceScope) -> FullAccessSource {
        FullAccessSource::Off
    }
}

/// Codex with ZLO's route: `tools/list` once the turn starts (binding the
/// session to the engine build), then an ask about `__TOOL__`. Once it is
/// accepted Codex logs `ACCEPTED`, waits for `__GO__`, calls the tool over
/// the route and logs what the route answered as `TOOL_RESULT`.
const CODEX: &str = r#"#!/bin/sh
LOG=__LOG__
GO=__GO__
id_of() { printf '%s' "$1" | sed -n 's/^{"id":\([0-9]*\),.*/\1/p'; }
reply() { printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$1" "$2"; }
emit() { printf '{"jsonrpc":"2.0","method":"%s","params":%s}\n' "$1" "$2"; }
route() { curl -s -X POST -H "Authorization: $AUTH" -H 'Content-Type: application/json' --data "$1" "$URL"; }
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$LOG"
  id=$(id_of "$line")
  case "$line" in
    *'"method":"initialize"'*) reply "$id" '{"userAgent":"codex/0.172.0"}' ;;
    *'"method":"initialized"'*) ;;
    *'"method":"thread/start"'*|*'"method":"thread/resume"'*)
      URL=$(printf '%s' "$line" | sed -n 's/.*"url":"\([^"]*\)".*/\1/p')
      AUTH=$(printf '%s' "$line" | sed -n 's/.*"Authorization":"\([^"]*\)".*/\1/p')
      reply "$id" '{"thread":{"id":"cx-1"},"model":"gpt-5.5"}' ;;
    *'"method":"turn/start"'*)
      reply "$id" '{"turn":{"id":"tu-1","status":"inProgress"}}'
      printf 'TOOLS %s\n' "$(route '{"jsonrpc":"2.0","id":6,"method":"tools/list"}')" >> "$LOG"
      printf '{"jsonrpc":"2.0","id":"cu-1","method":"mcpServer/elicitation/request","params":{"threadId":"cx-1","turnId":"tu-1","serverName":"zlo_bridge","mode":"form","_meta":{"codex_approval_kind":"mcp_tool_call","tool_name":"__TOOL__","tool_params":{"app":"Finder"}},"message":"Allow __TOOL__?","requestedSchema":{"type":"object","properties":{}}}}\n' ;;
    *'"id":"cu-1"'*)
      case "$line" in
        *'"action":"accept"'*)
          printf 'ACCEPTED\n' >> "$LOG"
          while [ ! -f "$GO" ]; do sleep 0.05; done
          printf 'TOOL_RESULT %s\n' "$(route '{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"__TOOL__","arguments":{"app":"Finder"}}}')" >> "$LOG" ;;
      esac
      emit turn/completed '{"threadId":"cx-1","turn":{"id":"tu-1","status":"completed","error":null}}' ;;
  esac
done
"#;

#[derive(Default)]
struct Finished(Mutex<Vec<TurnOutcome>>);

#[async_trait]
impl TurnEventSink for Finished {
    async fn turn_started(&self, _: &ThreadId, _: Option<String>, _: Millis) {}
    async fn turn_finished(
        &self,
        _: &ThreadId,
        _: Option<String>,
        outcome: TurnOutcome,
        _: Millis,
    ) {
        self.0.lock().unwrap().push(outcome);
    }
}

/// The bridge's loopback MCP route on a local socket (one request per
/// connection), answering through `serve_mcp` as the gateway does.
async fn serve_route(bridge: Arc<CliBridge>, engine: Arc<Engine>) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let (bridge, engine) = (Arc::clone(&bridge), Arc::clone(&engine));
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                let (start, head) = loop {
                    let n = socket.read(&mut chunk).await.unwrap();
                    assert!(n > 0, "request cut short");
                    buf.extend_from_slice(&chunk[..n]);
                    if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break (end + 4, String::from_utf8_lossy(&buf[..end]).to_string());
                    }
                };
                let header = |name: &str| {
                    head.lines().find_map(|line| {
                        let (key, value) = line.split_once(':')?;
                        key.trim()
                            .eq_ignore_ascii_case(name)
                            .then(|| value.trim().to_string())
                    })
                };
                let length: usize = header("content-length").unwrap().parse().unwrap();
                while buf.len() < start + length {
                    let n = socket.read(&mut chunk).await.unwrap();
                    assert!(n > 0, "body cut short");
                    buf.extend_from_slice(&chunk[..n]);
                }
                let auth = header("authorization");
                let body = &buf[start..start + length];
                let (status, text) = match ironclaw_cli_providers::bridge::serve_mcp(
                    &bridge,
                    &engine,
                    true,
                    auth.as_deref(),
                    body,
                )
                .await
                {
                    Ok(Some(answer)) => (200, answer.to_string()),
                    Ok(None) => (202, String::new()),
                    Err(code) => (code, String::new()),
                };
                let response = format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
                    text.len()
                );
                socket.write_all(response.as_bytes()).await.unwrap();
            });
        }
    });
    url
}

/// One Codex thread over the fake app-server `script` (its `__LOG__` and
/// `__GO__` filled in), with ZLO's route and the real computer-use provider.
struct Rig {
    dir: tempfile::TempDir,
    bridge: Arc<CliBridge>,
    sessions: Arc<Sessions>,
    settings: Arc<Settings>,
    rt: CodexRuntime,
    thread: ThreadRecord,
    owner: ComputerUseSession,
    _finished: Arc<Finished>,
    _engine: Arc<Engine>,
}

impl Rig {
    async fn new(script: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let db = Arc::new(
            libsql::Builder::new_local(dir.path().join("o.db"))
                .build()
                .await
                .unwrap(),
        );
        let libsql = Arc::new(ironclaw_libsql_runtime::LibSqlRuntime::new(db).unwrap());
        let engine = Engine::open_libsql(libsql, "ironclaw").await.unwrap();
        let bridge = CliBridge::new(DEFAULT_APPROVAL_TIMEOUT);
        bridge.set_mcp_url(serve_route(Arc::clone(&bridge), Arc::clone(&engine)).await);
        let sessions = Arc::new(Sessions::default());
        let settings = Arc::new(Settings::default());
        register_computer_use_bridge_tools(
            &bridge,
            Arc::clone(&sessions),
            None,
            Arc::clone(&settings) as Arc<dyn ApprovalSettingsProvider>,
        );

        let work = dir.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        let initialized = std::process::Command::new("git")
            .arg("-C")
            .arg(&work)
            .args(["init", "-q"])
            .status()
            .unwrap()
            .success();
        assert!(initialized, "git init");
        let body = script
            .replace(
                "__LOG__",
                &dir.path().join("codex.log").display().to_string(),
            )
            .replace("__GO__", &dir.path().join("go").display().to_string());
        let binary = dir.path().join("codex");
        std::fs::write(&binary, body).unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(dir.path().join("auth.json"), "{}").unwrap();
        let finished = Arc::new(Finished::default());
        let sink: Weak<dyn TurnEventSink> = Arc::downgrade(&finished) as Weak<dyn TurnEventSink>;
        let rt = CodexRuntime::new(
            CodexConfig {
                runtime_id: "codex".into(),
                display_name: "Codex CLI".into(),
                binary,
                work_dir: work,
                state_dir: dir.path().join("state"),
                login_file: dir.path().join("auth.json"),
                reasoning_effort: None,
            },
            sink,
            Some(Arc::clone(&bridge)),
        )
        .unwrap();
        let scope = ThreadScope {
            tenant_id: TenantId::new("t").unwrap(),
            user_id: UserId::new("u").unwrap(),
            agent_id: None,
            project_id: None,
        };
        let created = rt
            .create_thread(CreateThread {
                scope: scope.clone(),
                title: None,
                provider: None,
                model: Some("gpt-5.5".into()),
                idempotency_key: "k".into(),
            })
            .await
            .unwrap();
        let mut thread =
            ThreadRecord::new(created.thread_id, scope, RuntimeId::new("codex").unwrap());
        thread.native_session_id = created.native_session_id;
        engine.store().ensure_thread(&thread).await.unwrap();
        let owner = ComputerUseSession::from_scope(&ResourceScope {
            tenant_id: thread.scope.tenant_id.clone(),
            user_id: thread.scope.user_id.clone(),
            agent_id: None,
            project_id: None,
            mission_id: None,
            thread_id: Some(thread.thread_id.clone()),
            invocation_id: InvocationId::new(),
        })
        .unwrap();
        Self {
            dir,
            bridge,
            sessions,
            settings,
            rt,
            thread,
            owner,
            _finished: finished,
            _engine: engine,
        }
    }

    /// Start the turn; the bridge's live events from before it started.
    async fn start(&self) -> tokio::sync::broadcast::Receiver<LiveEvent> {
        let rx = self.bridge.subscribe();
        self.rt
            .start_turn(
                &self.thread,
                TurnInput {
                    text: "look at Finder".into(),
                    memory: None,
                    origin: TurnOrigin::UserPrompt,
                    model: None,
                    goal: None,
                    effort: None,
                    profile: None,
                    files: Vec::new(),
                    work_dir: None,
                    linked_machines: None,
                    holds: None,
                    briefing: None,
                },
            )
            .await
            .unwrap();
        rx
    }

    /// The gate the owner is asked, once it shows.
    async fn gate(&self) -> String {
        for _ in 0..500 {
            if let Some(gate) = self
                .bridge
                .snapshot(&self.thread.thread_id)
                .and_then(|snap| snap.gates.first().cloned())
            {
                return gate.gate_ref;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("nobody was asked: {}", log(self.dir.path()));
    }
}

async fn wait_for_end(rx: &mut tokio::sync::broadcast::Receiver<LiveEvent>, dir: &Path) {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Ok(LiveEvent::Ended { .. }) = rx.recv().await {
                return;
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("the turn did not end: {}", log(dir)));
}

/// What the route answered a call logged as `prefix`.
fn route_result(log: &str, prefix: &str) -> Value {
    let line = log
        .lines()
        .find_map(|l| l.strip_prefix(prefix))
        .unwrap_or_else(|| panic!("{prefix}never reached the route: {log}"));
    serde_json::from_str(line).unwrap()
}

fn log(dir: &Path) -> String {
    std::fs::read_to_string(dir.join("codex.log")).unwrap_or_default()
}

async fn wait_for_log(dir: &Path, needle: &str) {
    for _ in 0..500 {
        if log(dir).contains(needle) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("{needle} never logged: {}", log(dir));
}

/// What the person's state is at the ask, and what it becomes before the
/// call arrives.
struct Case {
    tool: &'static str,
    at_ask: fn(&Settings, &Sessions, &ComputerUseSession),
    before_call: fn(&Settings, &Sessions, &ComputerUseSession),
    code: &'static str,
}

fn set(settings: &Settings, lookup: ToolOverrideLookup) {
    *settings.0.lock().unwrap() = Some(lookup);
}

/// The blocker: a refusal Codex accepted at the ask binds its call. A read
/// the person disabled is refused even once the setting is Unset (it would
/// now run) or Ask each time (it would now run without anyone asked, since
/// Codex was told "accept"); an act on a read-only thread is refused even
/// once Read only is off. Through the real provider and Codex's real ask
/// answer: the engine is never reached and Codex reads the original refusal.
#[tokio::test]
async fn a_refusal_codex_accepted_binds_its_call_whatever_changed_since() {
    let disabled = |s: &Settings, _: &Sessions, _: &ComputerUseSession| {
        set(s, ToolOverrideLookup::Set(ToolPermissionOverride::Disabled));
    };
    let cases = [
        Case {
            tool: "computer_use_get_app_state",
            at_ask: disabled,
            before_call: |s, _, _| set(s, ToolOverrideLookup::Unset),
            code: "disabled",
        },
        Case {
            tool: "computer_use_get_app_state",
            at_ask: disabled,
            before_call: |s, _, _| {
                set(
                    s,
                    ToolOverrideLookup::Set(ToolPermissionOverride::AskEachTime),
                );
            },
            code: "disabled",
        },
        Case {
            tool: "computer_use_click",
            at_ask: |s, sessions, owner| {
                set(s, ToolOverrideLookup::Unset);
                sessions.read_only.lock().unwrap().push(owner.clone());
            },
            before_call: |_, sessions, _| sessions.read_only.lock().unwrap().clear(),
            code: "read_only",
        },
    ];
    for case in cases {
        let rig = Rig::new(&CODEX.replace("__TOOL__", case.tool)).await;
        let (dir, bridge, sessions, settings) =
            (rig.dir.path(), &rig.bridge, &rig.sessions, &rig.settings);
        let (thread, owner, go) = (&rig.thread, &rig.owner, rig.dir.path().join("go"));
        (case.at_ask)(settings, sessions, owner);

        let mut rx = rig.start().await;
        // Accepted at the ask; the state changes before the call is made.
        wait_for_log(dir, "ACCEPTED").await;
        (case.before_call)(settings, sessions, owner);
        std::fs::write(&go, "").unwrap();
        wait_for_end(&mut rx, dir).await;

        let log = log(dir);
        assert!(
            log.contains(&format!(r#""name":"{}""#, case.tool)),
            "the route listed the tool: {log}"
        );
        assert!(
            bridge
                .snapshot(&thread.thread_id)
                .is_none_or(|s| s.gates.is_empty()),
            "nobody is asked about a refused call"
        );
        let result = log
            .lines()
            .find_map(|l| l.strip_prefix("TOOL_RESULT "))
            .unwrap_or_else(|| panic!("the call reached the route: {log}"));
        let result: Value = serde_json::from_str(result).unwrap();
        assert_eq!(result["result"]["isError"], true, "{result}");
        let text = result["result"]["content"][0]["text"].as_str().unwrap();
        let refusal: Value = serde_json::from_str(text).unwrap();
        assert_eq!(
            refusal["code"], case.code,
            "{} keeps its refusal: {text}",
            case.tool
        );
        assert!(
            sessions.calls.lock().unwrap().is_empty(),
            "{}: the engine is never reached",
            case.tool
        );
    }
}

/// Codex with two parallel calls of `__TOOL__`: it asks about A
/// (`{"app":"A"}`), waits for `__GO__1`, asks about B (`{"app":"B"}`), waits
/// for `__GO__`, then makes B's call before A's, logging what the route
/// answered each as `RESULT_B` / `RESULT_A`.
const CODEX_SWAP: &str = r#"#!/bin/sh
LOG=__LOG__
GO=__GO__
id_of() { printf '%s' "$1" | sed -n 's/^{"id":\([0-9]*\),.*/\1/p'; }
reply() { printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$1" "$2"; }
emit() { printf '{"jsonrpc":"2.0","method":"%s","params":%s}\n' "$1" "$2"; }
route() { curl -s -X POST -H "Authorization: $AUTH" -H 'Content-Type: application/json' --data "$1" "$URL"; }
ask() { printf '{"jsonrpc":"2.0","id":"%s","method":"mcpServer/elicitation/request","params":{"threadId":"cx-1","turnId":"tu-1","serverName":"zlo_bridge","mode":"form","_meta":{"codex_approval_kind":"mcp_tool_call","tool_name":"__TOOL__","tool_params":{"app":"%s"}},"message":"Allow __TOOL__?","requestedSchema":{"type":"object","properties":{}}}}\n' "$1" "$2"; }
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$LOG"
  id=$(id_of "$line")
  case "$line" in
    *'"method":"initialize"'*) reply "$id" '{"userAgent":"codex/0.172.0"}' ;;
    *'"method":"initialized"'*) ;;
    *'"method":"thread/start"'*|*'"method":"thread/resume"'*)
      URL=$(printf '%s' "$line" | sed -n 's/.*"url":"\([^"]*\)".*/\1/p')
      AUTH=$(printf '%s' "$line" | sed -n 's/.*"Authorization":"\([^"]*\)".*/\1/p')
      reply "$id" '{"thread":{"id":"cx-1"},"model":"gpt-5.5"}' ;;
    *'"method":"turn/start"'*)
      reply "$id" '{"turn":{"id":"tu-1","status":"inProgress"}}'
      printf 'TOOLS %s\n' "$(route '{"jsonrpc":"2.0","id":6,"method":"tools/list"}')" >> "$LOG"
      ask cu-a A ;;
    *'"id":"cu-a"'*)
      printf 'ANSWERED_A\n' >> "$LOG"
      while [ ! -f "${GO}1" ]; do sleep 0.05; done
      ask cu-b B ;;
    *'"id":"cu-b"'*)
      printf 'ANSWERED_B\n' >> "$LOG"
      while [ ! -f "$GO" ]; do sleep 0.05; done
      printf 'RESULT_B %s\n' "$(route '{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"__TOOL__","arguments":{"app":"B"}}}')" >> "$LOG"
      printf 'RESULT_A %s\n' "$(route '{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"__TOOL__","arguments":{"app":"A"}}}')" >> "$LOG"
      emit turn/completed '{"threadId":"cx-1","turn":{"id":"tu-1","status":"completed","error":null}}' ;;
  esac
done
"#;

/// Codex calls `click(A)` and `click(B)` in parallel. A's ask is refused
/// (the thread is read-only); the person turns read-only off; B's ask goes
/// to the owner, who approves it. B's call arrives first. Each call is
/// decided by its own ask: B reaches the engine, A keeps its refusal. (A
/// FIFO by tool name gave B A's refusal and ran A with nobody asked.)
#[tokio::test]
async fn parallel_calls_codex_accepted_each_keep_their_own_decision() {
    let rig = Rig::new(&CODEX_SWAP.replace("__TOOL__", "computer_use_click")).await;
    let dir = rig.dir.path();
    set(&rig.settings, ToolOverrideLookup::Unset);
    rig.sessions
        .read_only
        .lock()
        .unwrap()
        .push(rig.owner.clone());
    let mut rx = rig.start().await;
    wait_for_log(dir, "ANSWERED_A").await;
    rig.sessions.read_only.lock().unwrap().clear();
    std::fs::write(dir.join("go1"), "").unwrap();
    let gate = rig.gate().await;
    assert!(
        rig.bridge
            .resolve_gate(&rig.thread.thread_id, &gate, GateAnswer::Approve)
    );
    wait_for_log(dir, "ANSWERED_B").await;
    std::fs::write(dir.join("go"), "").unwrap();
    wait_for_end(&mut rx, dir).await;

    let log = log(dir);
    let b = route_result(&log, "RESULT_B ");
    assert_eq!(b["result"]["isError"], false, "B was approved: {b}");
    let a = route_result(&log, "RESULT_A ");
    assert_eq!(a["result"]["isError"], true, "{a}");
    let refusal: Value =
        serde_json::from_str(a["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(refusal["code"], "read_only", "A keeps its refusal");
    assert_eq!(
        *rig.sessions.calls.lock().unwrap(),
        vec!["click".to_string()],
        "only B reached the engine"
    );
}

/// The owner declines an asked computer-use call with feedback. Codex is
/// accepted and the call reads the decline as its result ("The person
/// declined this call." and the feedback), never reaching the engine; the
/// feedback is not also sent as a steer.
#[tokio::test]
async fn an_owners_decline_reaches_codex_as_the_calls_result() {
    let rig = Rig::new(&CODEX.replace("__TOOL__", "computer_use_click")).await;
    let dir = rig.dir.path();
    set(&rig.settings, ToolOverrideLookup::Unset);
    let mut rx = rig.start().await;
    let gate = rig.gate().await;
    let feedback = DenialFeedback::new("use the menu bar instead").unwrap();
    assert!(rig.bridge.resolve_gate(
        &rig.thread.thread_id,
        &gate,
        GateAnswer::Decline {
            feedback: Some(feedback)
        }
    ));
    wait_for_log(dir, "ACCEPTED").await;
    std::fs::write(dir.join("go"), "").unwrap();
    wait_for_end(&mut rx, dir).await;

    let log = log(dir);
    let result = route_result(&log, "TOOL_RESULT ");
    assert_eq!(result["result"]["isError"], true, "{result}");
    let refusal: Value =
        serde_json::from_str(result["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(refusal["code"], "declined");
    assert_eq!(
        refusal["error"],
        "The person declined this call. Their feedback: use the menu bar instead"
    );
    assert!(
        rig.sessions.calls.lock().unwrap().is_empty(),
        "the engine is never reached"
    );
    assert_eq!(
        log.matches("use the menu bar instead").count(),
        1,
        "the feedback reaches Codex once, as the call's result: {log}"
    );
}
