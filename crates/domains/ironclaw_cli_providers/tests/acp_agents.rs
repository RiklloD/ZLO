//! The shared ACP driver against fake agents: what a turn shows and asks,
//! and what becomes of it when the agent refuses, goes silent or goes away.
//! The wire shapes are OpenCode 2.6.7's, read off a live run. No real model
//! is called.
// The agents here are stand-ins written in `sh`, which Windows cannot start
// as programs.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use async_trait::async_trait;
use ironclaw_cli_providers::acp::agents::{AGENTS, AcpAgent};
use ironclaw_cli_providers::acp::{AcpConfig, AcpRuntime};
use ironclaw_cli_providers::bridge::{
    CliBridge, DEFAULT_APPROVAL_TIMEOUT, GateAnswer, GateView, LiveEvent, QuestionView,
    SessionGrant, ToolState,
};
use ironclaw_cli_providers::bridge_tools::{BridgeCallApproval, BridgeToolProvider};
use ironclaw_host_api::agent_plan::{QuestionAnswer, QuestionValue};
use ironclaw_host_api::ids::{TenantId, ThreadId, UserId};
use ironclaw_orchestrator::model::{Millis, ThreadRecord, ThreadScope};
use ironclaw_orchestrator::runtime::*;
use ironclaw_orchestrator::telemetry::TurnTelemetry;
use ironclaw_product_contracts::orchestration::{ThreadAction, ThreadActionOutcome};
use serde_json::{Value, json};

/// Logs every line it reads. `on_<method>` hooks replace an answer; a prompt
/// plays the file `prompt`: `WAIT` reads one line, anything else is said.
const AGENT: &str = r#"#!/bin/sh
D='__DIR__'
echo start >> "$D/log"
say() { printf '%s\n' "$1"; }
ok() { say "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":$1}"; }
no() { say "{\"jsonrpc\":\"2.0\",\"id\":$id,\"error\":$1}"; }
MODELS='"configOptions":[{"id":"model","category":"model","currentValue":"m1","options":[{"value":"m1"},{"value":"m2"}]}]'
CAPS='{"loadSession":true,"mcpCapabilities":{"http":true}}'
COMMANDS='{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s1","update":{"sessionUpdate":"available_commands_update","availableCommands":[{"name":"compact"}]}}}'
initialize() { ok "{\"agentCapabilities\":$CAPS,\"authMethods\":[{\"id\":\"cursor_login\"}]}"; }
session_new() { ok "{\"sessionId\":\"s1\",$MODELS}"; say "$COMMANDS"; }
session_load() { ok "{$MODELS}"; say "$COMMANDS"; }
set_option() { ok "{$MODELS}"; }
authenticate() { ok '{}'; }
prompt() {
  p=$id
  while IFS= read -r step <&3; do
    case "$step" in
      WAIT) IFS= read -r line; printf '%s\n' "$line" >> "$D/log" ;;
      *) say "$step" ;;
    esac
  done 3< "$D/prompt"
  id=$p; ok "$(cat "$D/answer")"
}
__HOOKS__
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$D/log"
  id=$(printf '%s' "$line" | sed -n 's/^{"id":\([0-9]*\),.*/\1/p')
  case "$line" in
    *'"method":"initialize"'*) initialize ;;
    *'"method":"authenticate"'*) authenticate ;;
    *'"method":"session/new"'*) session_new ;;
    *'"method":"session/load"'*) session_load ;;
    *'"method":"session/set_config_option"'*) set_option ;;
    *'"method":"session/prompt"'*) prompt ;;
  esac
done
"#;

#[derive(Default)]
struct Recorder {
    finished: Mutex<Vec<TurnOutcome>>,
    telemetry: Mutex<Vec<TurnTelemetry>>,
}

#[async_trait]
impl TurnEventSink for Recorder {
    async fn turn_started(&self, _: &ThreadId, _: Option<String>, _: Millis) {}
    async fn turn_finished(
        &self,
        _: &ThreadId,
        _: Option<String>,
        outcome: TurnOutcome,
        _: Millis,
    ) {
        self.finished.lock().unwrap().push(outcome);
    }
    async fn turn_telemetry(&self, _: &ThreadId, telemetry: TurnTelemetry, _: Millis) {
        self.telemetry.lock().unwrap().push(telemetry);
    }
}

struct Rig {
    dir: tempfile::TempDir,
    rt: AcpRuntime,
    recorder: Arc<Recorder>,
    bridge: Arc<CliBridge>,
    thread: ThreadRecord,
}

fn agent(id: &str) -> AcpAgent {
    *AGENTS.iter().find(|a| a.id == id).unwrap()
}

impl Rig {
    async fn new(agent: AcpAgent, hooks: &str) -> Self {
        Self::with(agent, hooks, |_| {}).await
    }

    async fn with(agent: AcpAgent, hooks: &str, set: impl Fn(&mut AcpConfig)) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let binary = dir.path().join("agent");
        let body = AGENT
            .replace("__DIR__", &dir.path().display().to_string())
            .replace("__HOOKS__", hooks);
        std::fs::write(&binary, body).unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
        let recorder = Arc::new(Recorder::default());
        let sink = Arc::downgrade(&recorder) as Weak<dyn TurnEventSink>;
        let bridge = CliBridge::new(DEFAULT_APPROVAL_TIMEOUT);
        bridge.set_mcp_url("http://127.0.0.1:1/mcp".into());
        let mut config = AcpConfig::new(dir.path(), agent, binary);
        set(&mut config);
        let shared = Some(Arc::clone(&bridge));
        let rt = AcpRuntime::new(config, sink, shared, &Default::default()).unwrap();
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
                model: None,
                idempotency_key: "k".into(),
            })
            .await
            .unwrap();
        let mut thread = ThreadRecord::new(created.thread_id, scope, rt.id());
        thread.native_session_id = created.native_session_id;
        let rig = Self {
            dir,
            rt,
            recorder,
            bridge,
            thread,
        };
        rig.play(&[say("m1", "Hello")], json!({"stopReason": "end_turn"}));
        rig
    }

    /// What the agent does with the next prompts, and how it answers them.
    fn play(&self, steps: &[Value], answer: Value) {
        let steps: Vec<String> = steps
            .iter()
            .map(|step| step.as_str().map_or(step.to_string(), str::to_string) + "\n")
            .collect();
        std::fs::write(self.dir.path().join("prompt"), steps.concat()).unwrap();
        std::fs::write(self.dir.path().join("answer"), answer.to_string()).unwrap();
    }

    async fn admit(&self, text: &str, model: Option<&str>) -> Result<TurnAdmission, RuntimeError> {
        let input = TurnInput {
            text: text.into(),
            memory: None,
            origin: TurnOrigin::UserPrompt,
            model: model.map(str::to_string),
            goal: None,
            effort: None,
            profile: None,
            files: Vec::new(),
            work_dir: None,
            linked_machines: None,
            holds: None,
            briefing: None,
        };
        self.rt.start_turn(&self.thread, input).await
    }

    async fn start(&self, text: &str, model: Option<&str>) {
        let started = self.admit(text, model).await.unwrap();
        assert!(matches!(started, TurnAdmission::Started { .. }));
    }

    async fn end(&self, nth: usize) -> TurnOutcome {
        for _ in 0..800 {
            if let Some(outcome) = self.recorder.finished.lock().unwrap().get(nth - 1) {
                return outcome.clone();
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("turn {nth} did not end; {}", self.log());
    }

    async fn turn(&self, nth: usize, text: &str) -> TurnOutcome {
        self.start(text, None).await;
        self.end(nth).await
    }

    async fn seen<T>(&self, pick: impl Fn() -> Option<T>) -> T {
        for _ in 0..800 {
            if let Some(found) = pick() {
                return found;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("not seen; {}", self.log());
    }

    async fn gate(&self) -> GateView {
        let live = || self.bridge.snapshot(&self.thread.thread_id);
        self.seen(|| live()?.gates.first().cloned()).await
    }

    async fn question(&self) -> QuestionView {
        let live = || self.bridge.snapshot(&self.thread.thread_id);
        self.seen(|| live()?.questions.first().cloned()).await
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("log")).unwrap_or_default()
    }

    /// The requests of `method` the agent got.
    fn sent(&self, method: &str) -> Vec<Value> {
        self.log()
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter(|frame| frame["method"] == method)
            .collect()
    }

    fn prompt(&self, nth: usize) -> String {
        let prompts = self.sent("session/prompt");
        prompts[nth - 1]["params"]["prompt"][0]["text"]
            .as_str()
            .unwrap()
            .to_string()
    }
}

fn update(update: Value) -> Value {
    json!({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": "s1", "update": update}})
}

fn say(message: &str, text: &str) -> Value {
    update(
        json!({"sessionUpdate": "agent_message_chunk", "messageId": message,
                  "content": {"type": "text", "text": text}}),
    )
}

/// The agent's permission request about its call `c1`, naming only the id.
fn ask_about_c1() -> Value {
    json!({"jsonrpc": "2.0", "id": "p", "method": "session/request_permission", "params": {
        "sessionId": "s1", "toolCall": {"toolCallId": "c1"},
        "options": [{"optionId": "once", "kind": "allow_once"}, {"optionId": "always", "kind": "allow_always"},
                    {"optionId": "reject", "kind": "reject_once"}]}})
}

fn pending_shell() -> Value {
    update(
        json!({"sessionUpdate": "tool_call", "toolCallId": "c1", "name": "shell", "title": "shell",
        "kind": "execute", "status": "pending", "locations": [{"path": "/w"}], "rawInput": {"cwd": "/w"}}),
    )
}

/// The row, the card and the history say what the command was, an exit code
/// fails it, two replies stay two, and the tokens add up.
#[tokio::test]
async fn a_command_is_shown_asked_and_kept_by_what_it_runs() {
    let rig = Rig::new(agent("opencode-cli"), "").await;
    rig.play(
        &[
            pending_shell(),
            update(json!({"sessionUpdate": "tool_call_update", "toolCallId": "c1", "status": "in_progress",
                "kind": "execute", "title": "ls /nope", "rawInput": {"command": "ls /nope", "cwd": "/w"}})),
            ask_about_c1(),
            json!("WAIT"),
            update(json!({"sessionUpdate": "tool_call_update", "toolCallId": "c1", "status": "completed",
                "content": [{"type": "content", "content": {"type": "text", "text": "no such file"}}],
                "rawOutput": {"metadata": {"exit": 2}}})),
            say("m1", "Not there."),
            say("m2", "Anything else?"),
            update(json!({"sessionUpdate": "usage_update", "used": 13491, "size": 200000})),
            update(json!({"sessionUpdate": "usage_update", "used": 0, "size": 200000})),
        ],
        json!({"stopReason": "end_turn", "usage": {"inputTokens": 12589, "outputTokens": 43,
            "totalTokens": 40379, "thoughtTokens": 99, "cachedReadTokens": 27648}}),
    );
    let mut events = rig.bridge.subscribe();
    rig.start("look", None).await;
    let gate = rig.gate().await;
    assert_eq!(gate.body.as_deref(), Some("ls /nope"));
    let thread = &rig.thread.thread_id;
    assert!(
        rig.bridge
            .resolve_gate(thread, &gate.gate_ref, GateAnswer::Approve)
    );
    let outcome = rig.end(1).await;
    assert_eq!(
        outcome.final_text.as_deref(),
        Some("Not there.\n\nAnything else?")
    );
    let usage = outcome.usage.unwrap();
    assert_eq!(
        (usage.input_tokens, usage.cache_read_tokens),
        (12589, 27648)
    );
    assert_eq!(usage.output_tokens, 142);
    assert!(rig.log().contains(r#""optionId":"once""#));

    let mut rows = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let LiveEvent::Tool { tool, .. } = event {
            rows.push((tool.subject.unwrap_or_default(), tool.state));
        }
    }
    assert_eq!(rows.first().unwrap().0, "ls /nope");
    assert_eq!(rows.last().unwrap().1, ToolState::Failed);
    let telemetry = rig.recorder.telemetry.lock().unwrap()[0].clone();
    assert_eq!(telemetry.context_used, Some(13491));
    let history = rig.rt.history(&rig.thread, 10).await.unwrap();
    assert_eq!(history[1].tool_calls, ["shell(ls /nope)"]);
}

/// OpenCode's question tool: one question, and an answer of the person's own
/// goes to the field beside the choice.
#[tokio::test]
async fn the_agents_question_is_a_form_and_takes_a_typed_answer() {
    let rig = Rig::new(agent("opencode-cli"), "").await;
    let question = json!({"jsonrpc": "2.0", "id": 0, "method": "elicitation/create", "params": {
        "mode": "form", "sessionId": "s1", "message": "Questions", "requestedSchema": {
        "type": "object", "required": [], "properties": {
            "q0": {"type": "string", "title": "Color", "description": "Red or blue?",
                   "oneOf": [{"const": "Red", "title": "Red"}, {"const": "Blue", "title": "Blue"}]},
            "q0_custom": {"type": "string", "title": "Color (other)"}}}}});
    rig.play(
        &[question, json!("WAIT"), say("m1", "Green it is.")],
        json!({"stopReason": "end_turn"}),
    );
    rig.start("ask me", None).await;
    let asked = rig.question().await;
    assert_eq!(asked.form.fields.len(), 1);
    assert_eq!(asked.form.fields[0].label, "Red or blue?");
    let picked = QuestionValue::Choices(vec!["green".into()]);
    let answer = QuestionAnswer {
        values: [("q0".to_string(), picked)].into_iter().collect(),
    };
    let thread = &rig.thread.thread_id;
    let taken = rig
        .bridge
        .answer_question(thread, &asked.gate_ref, Some(answer));
    assert_eq!(taken, Ok(true));
    let outcome = rig.end(1).await;
    assert_eq!(outcome.final_text.as_deref(), Some("Green it is."));
    let log = rig.log();
    assert!(log.contains(r#""elicitation":{"form":{}}"#), "{log}");
    assert!(
        log.contains(r#"{"action":"accept","content":{"q0_custom":"green"}}"#),
        "{log}"
    );
}

/// An agent that stops says why, before its prompt and after, even with a
/// command it left behind holding its output open.
#[tokio::test]
async fn an_agent_that_goes_away_says_why() {
    for (hooks, words) in [
        (
            "initialize() { echo \"error: unknown option '--acp' /Users/x\" >&2; exit 2; }",
            "update the CLI",
        ),
        (
            "initialize() { exit 3; }",
            "before it was ready (exit code 3)",
        ),
        (
            "prompt() { sleep 20 & exit 4; }",
            "stopped unexpectedly (exit code 4)",
        ),
    ] {
        let rig = Rig::new(agent("copilot-cli"), hooks).await;
        let error = rig.turn(1, "hi").await.error.unwrap();
        assert!(
            error.contains(words) && !error.contains("/Users"),
            "{error}"
        );
    }
}

/// A stored session the agent dies over is replaced by a new one, in a new
/// process, that hears what was said before and ZLO's notes again.
#[tokio::test]
async fn a_lost_session_starts_over_with_the_context() {
    let hooks = "session_load() { exit 1; }\nsession_new() { n=$(grep -c session/new \"$D/log\"); ok \"{\\\"sessionId\\\":\\\"s1\\\",\\\"n\\\":$n}\"; }";
    let rig = Rig::new(agent("opencode-cli"), hooks).await;
    rig.turn(1, "remember the pear").await;
    assert!(rig.prompt(1).contains("t3_delegate"));
    let outcome = rig.turn(2, "what fruit?").await;
    assert_eq!(outcome.status, TurnEndStatus::Completed, "{outcome:?}");
    let second = rig.prompt(2);
    assert!(second.contains("remember the pear"), "{second}");
    assert!(second.contains("t3_delegate"), "{second}");
    assert_eq!(rig.log().matches("start\n").count(), 3);
}

/// A refused model fails the turn and keeps the session, and a new session
/// that never got its prompt is not taken for the thread's.
#[tokio::test]
async fn a_refused_model_keeps_the_session() {
    let hooks = r#"set_option() { no '{"code":-32602,"message":"Invalid params: no /Users/x"}'; }"#;
    let rig = Rig::new(agent("opencode-cli"), hooks).await;
    rig.start("hi", Some("m2")).await;
    let error = rig.end(1).await.error.unwrap();
    assert_eq!(
        error,
        "OpenCode: model m2 is not available for this account"
    );
    rig.turn(2, "hi").await;
    assert_eq!(
        rig.sent("session/load").len(),
        0,
        "never prompted, not resumed"
    );
    rig.start("again", Some("m2")).await;
    assert!(rig.end(3).await.error.is_some());
    rig.turn(4, "and again").await;
    assert_eq!(rig.sent("session/new").len(), 2, "{}", rig.log());
    // The session has the notes: they are not sent twice.
    assert_eq!(rig.prompt(2), "and again");
}

/// An agent that refuses ZLO's MCP server still works, and is told that it
/// has none of its tools.
#[tokio::test]
async fn an_agent_without_mcp_servers_runs_without_the_tools() {
    let hooks = r#"session_new() { case "$line" in
        *'"mcpServers":[]'*) ok '{"sessionId":"s1"}' ;;
        *) no '{"code":-32603,"message":"Internal error","data":{"details":"mcpServers are not supported"}}' ;;
    esac; }"#;
    let rig = Rig::new(agent("grok-cli"), hooks).await;
    let outcome = rig.turn(1, "/etc/hosts is wrong").await;
    assert_eq!(outcome.status, TurnEndStatus::Completed, "{outcome:?}");
    // A path is no command: the notes go along.
    let prompt = rig.prompt(1);
    assert!(prompt.contains("No T3 tools here"), "{prompt}");
    assert!(prompt.ends_with("/etc/hosts is wrong"), "{prompt}");
}

/// Nova's thread on OpenCode: only ZLO's server is let through, a request
/// for anything else is refused unasked, and she reads none of the rules
/// for tools she does not have.
#[tokio::test]
async fn a_closed_opencode_has_only_zlos_server() {
    let hooks = r#"printf '%s\n' "$OPENCODE_CONFIG_CONTENT" > "$DIR/config""#;
    let hooks = hooks.replace("$DIR", "__DIR__");
    let mut rig = Rig::new(agent("opencode-cli"), "").await;
    let binary = rig.dir.path().join("agent");
    let body = std::fs::read_to_string(&binary).unwrap();
    let hooks = hooks.replace("__DIR__", &rig.dir.path().display().to_string());
    std::fs::write(&binary, body.replacen('\n', &format!("\n{hooks}\n"), 1)).unwrap();
    rig.thread.profile_id = Some(
        ironclaw_orchestrator::model::ProfileId::new(
            ironclaw_product_contracts::profiles::NOVA_PROFILE_ID,
        )
        .unwrap(),
    );
    assert!(rig.rt.runs_host_tools_only());
    rig.play(
        &[pending_shell(), ask_about_c1(), say("m1", "Hello")],
        json!({"stopReason": "end_turn"}),
    );
    let outcome = rig.turn(1, "what waits?").await;
    assert_eq!(outcome.status, TurnEndStatus::Completed, "{outcome:?}");
    let server = rig.sent("session/new")[0]["params"]["mcpServers"][0]["name"].clone();
    let server = server.as_str().unwrap();
    let config = std::fs::read_to_string(rig.dir.path().join("config")).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&config).unwrap(),
        json!({"permission": {"*": "deny", format!("{server}_*"): "allow"}})
    );
    let prompt = rig.prompt(1);
    assert!(
        prompt.contains(server) && !prompt.contains("t3_delegate"),
        "{prompt}"
    );
    let live = rig.bridge.snapshot(&rig.thread.thread_id);
    assert!(live.is_none_or(|live| live.gates.is_empty()));
}

/// The one tool ZLO has in these tests.
struct Garden;

#[async_trait]
impl BridgeToolProvider for Garden {
    fn tools(&self) -> Vec<Value> {
        vec![json!({"name": "garden_look", "description": "d", "inputSchema": {}})]
    }
    fn handles(&self, name: &str) -> bool {
        name == "garden_look"
    }
    async fn call_approval(&self, _: &SessionGrant, _: &str) -> BridgeCallApproval {
        BridgeCallApproval::Allow
    }
    async fn call(&self, _: &ThreadRecord, _: &str, _: &Value) -> Value {
        Value::Null
    }
}

/// Makes `rig` Nova's, its agent one that answers `version`, and writes what
/// it was started with to `args` and `env`. `SERVER` in what it plays is the
/// name ZLO's server has.
fn close(rig: &mut Rig, version: &str) {
    rig.bridge.add_tool_provider(Arc::new(Garden));
    rig.thread.profile_id = Some(
        ironclaw_orchestrator::model::ProfileId::new(
            ironclaw_product_contracts::profiles::NOVA_PROFILE_ID,
        )
        .unwrap(),
    );
    let hooks = r#"
printf '%s\n' "$@" > "$D/args"; env > "$D/env"
say() { S=$(grep -o 'ironclaw_[0-9a-f]*' "$D/log" | tail -n 1); printf '%s\n' "$1" | sed "s/SERVER/$S/g"; }
initialize() { ok "{\"agentInfo\":{\"version\":\"VERSION\"},\"agentCapabilities\":$CAPS}"; }
while IFS= read -r line; do"#;
    let binary = rig.dir.path().join("agent");
    let body = std::fs::read_to_string(&binary).unwrap();
    let hooks = hooks.replace("VERSION", version);
    // The last loop of the script is the one that reads requests.
    let at = body.rfind("\nwhile IFS= read -r line; do").unwrap();
    let rest = &body[at + "\nwhile IFS= read -r line; do".len()..];
    std::fs::write(&binary, format!("{}{hooks}{rest}", &body[..at])).unwrap();
}

/// A permission request for the call `c1`.
fn asks_for(call: Value) -> Value {
    let mut ask = ask_about_c1();
    ask["params"]["toolCall"] = call;
    ask
}

/// Kimi Code and Gemini CLI hold Nova to ZLO's server: what each is started
/// with, its requests for ZLO's tools let through and no other.
#[tokio::test]
async fn closed_kimi_and_gemini_have_only_zlos_server() {
    let modes = r#"MODES='"configOptions":[{"id":"mode","category":"mode","currentValue":"default","options":[{"value":"default"}]}]'
session_new() { ok "{\"sessionId\":\"s1\",$MODES}"; }
session_load() { ok "{$MODES}"; }"#;
    let meta =
        json!({"gemini-cli": {"mcp": {"server_name": "SERVER", "tool_name": "garden_look"}}});
    for (id, version, ours) in [
        (
            "kimi-cli",
            "2.12.0",
            json!({"toolCallId": "c1", "title": "mcp__SERVER__garden_look", "kind": "other"}),
        ),
        (
            "gemini-cli",
            "0.74.1",
            json!({"toolCallId": "c1", "title": "look", "kind": "other", "_meta": meta}),
        ),
    ] {
        let mut rig = Rig::with(agent(id), modes, |config| {
            config.system_settings = config.state_dir.join("none.json");
        })
        .await;
        close(&mut rig, version);
        let shell = json!({"toolCallId": "c1", "title": "Shell", "kind": "execute"});
        for (call, option) in [(ours, "once"), (shell, "reject")] {
            rig.play(
                &[asks_for(call), json!("WAIT"), say("m1", "Hello")],
                json!({"stopReason": "end_turn"}),
            );
            let nth = rig.sent("session/prompt").len() + 1;
            let outcome = rig.turn(nth, "what waits?").await;
            assert_eq!(
                outcome.status,
                TurnEndStatus::Completed,
                "{id}: {outcome:?}"
            );
            let log = rig.log();
            let answer = log.lines().rfind(|line| line.contains("optionId")).unwrap();
            assert!(answer.contains(&format!("\"{option}\"")), "{id}: {answer}");
        }
        let server = rig.sent("session/new")[0]["params"]["mcpServers"][0]["name"].clone();
        let server = server.as_str().unwrap();
        let read = |name: &str| std::fs::read_to_string(rig.dir.path().join(name)).unwrap();
        let state = format!(".ironclaw/acp/{id}");
        let args: Vec<String> = read("args").lines().map(str::to_string).collect();
        if id == "kimi-cli" {
            let file = rig.dir.path().join(&state).join("zlo-closed.md");
            assert_eq!(args, ["--agent-file", file.to_str().unwrap(), "acp"]);
            let agent = read(&format!("{state}/zlo-closed.md"));
            assert!(
                agent.contains(&format!(
                    "tools:\n  - \"mcp__{server}__*\"\nsubagents: []\n"
                )),
                "{agent}"
            );
        } else {
            assert_eq!(
                args,
                [
                    "--extensions",
                    "none",
                    "--allowed-mcp-server-names",
                    server,
                    "--acp"
                ]
            );
            let file = rig.dir.path().join(&state).join("zlo-closed.json");
            let env = read("env");
            assert!(env.contains(&format!(
                "GEMINI_CLI_SYSTEM_SETTINGS_PATH={}\n",
                file.display()
            )));
            assert!(env.contains("GEMINI_CLI_TRUST_WORKSPACE=true\n"));
            let settings: Value =
                serde_json::from_str(&read(&format!("{state}/zlo-closed.json"))).unwrap();
            assert_eq!(
                (&settings["tools"]["core"], &settings["skills"]["enabled"]),
                (&json!([]), &json!(false))
            );
        }
        let live = rig.bridge.snapshot(&rig.thread.thread_id);
        assert!(live.is_none_or(|live| live.gates.is_empty()));
    }
}

/// A Kimi from before its switch says nothing of ignoring it, and a session
/// keeps the tools it was opened with: neither runs Nova.
#[tokio::test]
async fn a_closed_kimi_is_new_enough_and_its_session_this_zlos() {
    let mut rig = Rig::new(agent("kimi-cli"), "").await;
    close(&mut rig, "2.11.4");
    let error = rig.turn(1, "hi").await.error.unwrap();
    assert!(error.contains("update it"), "{error}");
    assert!(rig.sent("session/new").is_empty());

    let mut rig = Rig::new(agent("kimi-cli"), "").await;
    close(&mut rig, "2.12.0");
    let key = rig.thread.native_session_id.clone().unwrap();
    let sessions = rig.dir.path().join(".ironclaw/acp/kimi-cli/sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    std::fs::write(sessions.join(key), "from-before").unwrap();
    for nth in [1, 2] {
        assert_eq!(rig.turn(nth, "hi").await.status, TurnEndStatus::Completed);
    }
    assert_eq!(rig.sent("session/new").len(), 1);
    let loaded = rig.sent("session/load");
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0]["params"]["sessionId"], "s1");
}

/// Gemini CLI reads one settings file of the highest rank: an
/// administrator's stays in force.
#[tokio::test]
async fn a_closed_gemini_leaves_an_administrators_settings_alone() {
    let mut rig = Rig::with(agent("gemini-cli"), "", |config| {
        config.system_settings = config.binary.clone();
    })
    .await;
    close(&mut rig, "0.74.1");
    let refused = rig.admit("hi", None).await.unwrap_err().to_string();
    assert!(refused.contains("administrator"), "{refused}");
    assert!(rig.log().is_empty());
}

/// A closed agent that read a file all the same is stopped, one whose own
/// call was refused goes on.
#[tokio::test]
async fn a_closed_agent_that_uses_its_own_tool_is_stopped() {
    for (ended, status) in [
        ("completed", TurnEndStatus::Failed),
        ("failed", TurnEndStatus::Completed),
    ] {
        let mut rig = Rig::new(agent("opencode-cli"), "").await;
        close(&mut rig, "2.6.7");
        let read = json!({"sessionUpdate": "tool_call", "toolCallId": "c1", "title": "notes.md", "kind": "read", "status": ended});
        rig.play(
            &[update(read), say("m1", "Hello")],
            json!({"stopReason": "end_turn"}),
        );
        let outcome = rig.turn(1, "what waits?").await;
        assert_eq!(outcome.status, status, "{outcome:?}");
    }
}

/// Cursor opens no session before its stored sign-in is picked up.
#[tokio::test]
async fn a_stored_sign_in_is_picked_up_once() {
    let hooks = r#"session_new() { if [ -e "$D/in" ]; then ok '{"sessionId":"s1"}'; else no '{"code":-32000,"message":"Authentication required"}'; fi; }
authenticate() { [ -e "$D/signed" ] && touch "$D/in"; ok '{}'; }"#;
    let rig = Rig::new(agent("cursor-cli"), hooks).await;
    let error = rig.turn(1, "hi").await.error.unwrap();
    assert!(error.contains("sign-in required"), "{error}");
    assert_eq!(rig.sent("authenticate").len(), 1);
    std::fs::write(rig.dir.path().join("signed"), "").unwrap();
    assert_eq!(rig.turn(2, "hi").await.status, TurnEndStatus::Completed);
}

/// Stop withdraws what the agent asked, so it can end the turn by itself.
#[tokio::test]
async fn stop_answers_an_open_permission_request_as_cancelled() {
    let rig = Rig::new(agent("opencode-cli"), "").await;
    let steps = [
        pending_shell(),
        ask_about_c1(),
        json!("WAIT"),
        json!("WAIT"),
    ];
    rig.play(&steps, json!({"stopReason": "cancelled"}));
    rig.start("look", None).await;
    rig.gate().await;
    rig.rt.cancel(&rig.thread, "test").await.unwrap();
    assert_eq!(rig.end(1).await.status, TurnEndStatus::Cancelled);
    let log = rig.log();
    let cancel = log.find("session/cancel").unwrap();
    let withdrawn = log.find(r#"{"outcome":{"outcome":"cancelled"}}"#).unwrap();
    assert!(cancel < withdrawn, "{log}");
}

/// Silence ends a turn, but not while a tool runs.
#[tokio::test]
async fn a_silent_agent_is_given_up_on_unless_a_tool_runs() {
    let quiet = |config: &mut AcpConfig| config.quiet_limit = Duration::from_millis(300);
    let rig = Rig::with(agent("opencode-cli"), "", quiet).await;
    rig.play(&[say("m1", "Hm"), json!("WAIT")], json!({}));
    let error = rig.turn(1, "hi").await.error.unwrap();
    assert!(error.contains("went silent"), "{error}");

    let slow =
        "prompt() { p=$id; cat \"$D/prompt\"; sleep 1; id=$p; ok \"$(cat \"$D/answer\")\"; }";
    let rig = Rig::with(agent("opencode-cli"), slow, quiet).await;
    rig.play(&[pending_shell()], json!({"stopReason": "end_turn"}));
    assert_eq!(rig.turn(1, "hi").await.status, TurnEndStatus::Completed);
}

/// A prompt that ends without being finished, or that Kimi only says is
/// done, is not a completed turn.
#[tokio::test]
async fn a_turn_the_agent_did_not_finish_is_not_completed() {
    let rig = Rig::new(agent("opencode-cli"), "").await;
    rig.play(&[say("m1", "I")], json!({"stopReason": "max_tokens"}));
    let error = rig.turn(1, "hi").await.error.unwrap();
    assert_eq!(
        error,
        "OpenCode stopped: its reply reached the length limit"
    );

    let hooks = r#"prompt() { L="$D/.kimi-code/sessions/w/s1/agents/main"; mkdir -p "$L"
        echo '{"type":"turn.ended","agentId":"main","reason":"failed","error":{"code":"provider.rate_limit","message":"x"}}' >> "$L/wire.jsonl"
        ok '{"stopReason":"end_turn"}'; }"#;
    let rig = Rig::new(agent("kimi-cli"), hooks).await;
    let error = rig.turn(1, "hi").await.error.unwrap();
    assert_eq!(error, "usage_limit: the Kimi Code limit is reached");
}

/// The agent's own command compacts an idle thread; one that does not list
/// it is not sent a prompt.
#[tokio::test]
async fn an_idle_thread_is_compacted_with_the_agents_command() {
    let rig = Rig::new(agent("opencode-cli"), "").await;
    let compact = async || {
        rig.rt
            .thread_action(&rig.thread, ThreadAction::Compact)
            .await
    };
    let note = |outcome| match outcome {
        Ok(ThreadActionOutcome::Done { note }) => note,
        other => panic!("{other:?}"),
    };
    assert_eq!(note(compact().await), "Nothing to compact yet.");
    rig.turn(1, "hi").await;
    assert_eq!(note(compact().await), "Compacted the thread's context.");
    assert_eq!(rig.prompt(2), "/compact");

    let rig = Rig::new(agent("opencode-cli"), "COMMANDS=").await;
    rig.turn(1, "hi").await;
    let refused = rig
        .rt
        .thread_action(&rig.thread, ThreadAction::Compact)
        .await;
    assert!(refused.is_err());
    assert_eq!(rig.sent("session/prompt").len(), 1);
}

/// The real OpenCode on a free model: a command is asked about and shown, the
/// next turn resumes the session, and its own command compacts it. ZLO's MCP
/// route is dead here, which must not keep a turn from running.
/// `OPENCODE_BIN=~/.opencode/bin/opencode XDG_DATA_HOME=... cargo test ... -- --ignored`
#[tokio::test]
#[ignore = "calls the real OpenCode"]
async fn opencode_live() {
    let binary = std::env::var_os("OPENCODE_BIN").expect("OPENCODE_BIN");
    let real = |config: &mut AcpConfig| config.binary = binary.clone().into();
    let rig = Rig::with(agent("opencode-cli"), "", real).await;
    let mut events = rig.bridge.subscribe();
    let ask = "Run the shell command `ls /nope-7315` once, then answer with one word.";
    rig.start(ask, Some("opencode/big-pickle")).await;
    let gate = rig.gate().await;
    println!("{gate:?}");
    assert!(gate.body.as_deref().unwrap().contains("ls /nope-7315"));
    let thread = &rig.thread.thread_id;
    assert!(
        rig.bridge
            .resolve_gate(thread, &gate.gate_ref, GateAnswer::Approve)
    );
    let outcome = rig.end(1).await;
    assert_eq!(outcome.status, TurnEndStatus::Completed, "{outcome:?}");
    let mut rows = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let LiveEvent::Tool { tool, .. } = event {
            rows.push(tool);
        }
    }
    println!("{outcome:?}\n{rows:?}");
    assert_eq!(rows.last().unwrap().state, ToolState::Failed);
    assert!(rows[0].subject.as_deref().unwrap().contains("/nope-7315"));

    let again = "Which path did you list? Answer with the path only.";
    rig.start(again, Some("opencode/big-pickle")).await;
    let outcome = rig.end(2).await;
    println!("{outcome:?}");
    assert!(outcome.final_text.unwrap().contains("nope-7315"));
    let compacted = rig
        .rt
        .thread_action(&rig.thread, ThreadAction::Compact)
        .await;
    println!("{compacted:?}");
    assert!(compacted.is_ok());
}
