//! The Codex driver's use of the app-server protocol beyond a bare turn,
//! against a fake `codex app-server` that replays recorded JSON-RPC (shapes
//! from `codex app-server generate-ts`, codex-cli 0.166.0):
//!
//! - live turn detail on the bridge: reasoning summaries as thinking, reply
//!   text, the command row with its streaming output tail, the turn diff;
//! - `review/start` as a turn whose findings are the answer;
//! - review in the session's own workspace only (another repo is refused
//!   before Codex is asked);
//! - one holder per session: a prompt or action during a review is `Busy`,
//!   while a compaction yields to a new turn;
//! - `thread/compact/start`.
// The agent CLIs here are stand-ins written in `sh`, which Windows cannot
// start as programs.
#![cfg(unix)]
#![deny(clippy::let_underscore_must_use)]

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use async_trait::async_trait;
use ironclaw_cli_providers::bridge::{CliBridge, DEFAULT_APPROVAL_TIMEOUT, LiveEvent, ToolState};
use ironclaw_cli_providers::codex::{CodexConfig, CodexRuntime};
use ironclaw_host_api::ids::{TenantId, ThreadId, UserId};
use ironclaw_orchestrator::model::{Millis, RuntimeId, ThreadRecord, ThreadScope};
use ironclaw_orchestrator::runtime::*;
use ironclaw_product_contracts::orchestration::{
    ReviewTarget, ThreadAction, ThreadActionOutcome, ThreadActionRefusal,
};
use tokio::sync::broadcast;

#[derive(Default)]
struct Recorder {
    finished: Mutex<Vec<TurnOutcome>>,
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
}

/// Recorded app-server traffic. A turn streams a reasoning summary, runs
/// `cargo test` (two output chunks, exit 101), edits a file (turn diff) and
/// answers; a review answers with findings; compaction replies as 0.166.0
/// does. With `GATE`, a review's turn and a compaction finish only once
/// that file exists.
const CODEX: &str = r#"#!/bin/sh
LOG=__LOG__
id_of() { printf '%s' "$1" | sed -n 's/^{"id":\([0-9]*\),.*/\1/p'; }
reply() { printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$1" "$2"; }
emit() { printf '{"jsonrpc":"2.0","method":"%s","params":%s}\n' "$1" "$2"; }
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$LOG"
  id=$(id_of "$line")
  case "$line" in
    *'"method":"initialize"'*) reply "$id" '{"userAgent":"codex/0.166.0"}' ;;
    *'"method":"initialized"'*) ;;
    *'"method":"config/read"'*) reply "$id" '{"config":{}}' ;;
    *'"method":"thread/start"'*|*'"method":"thread/resume"'*) reply "$id" '{"thread":{"id":"cx-1"},"model":"gpt-5.5"}' ;;
    *'"method":"turn/start"'*)
      reply "$id" '{"turn":{"id":"tu-1","status":"inProgress"}}'
      emit item/reasoning/summaryTextDelta '{"threadId":"cx-1","turnId":"tu-1","itemId":"r1","summaryIndex":0,"delta":"**Running the tests**"}'
      emit item/started '{"threadId":"cx-1","turnId":"tu-1","item":{"type":"commandExecution","id":"c1","command":"cargo test","cwd":"/w","status":"inProgress","commandActions":[],"aggregatedOutput":null,"exitCode":null,"durationMs":null,"processId":null,"source":"agent","pluginId":null,"scriptPath":null}}'
      emit item/commandExecution/outputDelta '{"threadId":"cx-1","turnId":"tu-1","itemId":"c1","delta":"running 3 tests\n"}'
      sleep 0.6
      emit item/commandExecution/outputDelta '{"threadId":"cx-1","turnId":"tu-1","itemId":"c1","delta":"test a ... FAILED\n"}'
      emit item/completed '{"threadId":"cx-1","turnId":"tu-1","item":{"type":"commandExecution","id":"c1","command":"cargo test","cwd":"/w","status":"completed","commandActions":[],"aggregatedOutput":"running 3 tests\ntest a ... FAILED\n","exitCode":101,"durationMs":900,"processId":null,"source":"agent","pluginId":null,"scriptPath":null}}'
      emit turn/diff/updated '{"threadId":"cx-1","turnId":"tu-1","diff":"diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1 +1 @@\n-a\n+b\n"}'
      emit item/agentMessage/delta '{"threadId":"cx-1","turnId":"tu-1","itemId":"m1","delta":"Fixed it."}'
      emit item/completed '{"threadId":"cx-1","turnId":"tu-1","item":{"type":"agentMessage","id":"m1","text":"Fixed it.","phase":null,"memoryCitation":null,"delivery":null,"questions":null}}'
      emit turn/completed '{"threadId":"cx-1","turn":{"id":"tu-1","status":"completed","error":null}}' ;;
    *'"instructions":"refuse"'*) printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32600,"message":"no"}}\n' "$id" ;;
    *'"method":"review/start"'*)
      reply "$id" '{"turn":{"id":"tu-r","status":"inProgress"},"reviewThreadId":"cx-1"}'
      emit item/completed '{"threadId":"cx-1","turnId":"tu-r","item":{"type":"enteredReviewMode","id":"e1","review":"current changes"}}'
      emit item/completed '{"threadId":"cx-1","turnId":"tu-r","item":{"type":"exitedReviewMode","id":"x1","review":"One issue.\n\nReview comment:\n\n- [P1] Off by one — /w/src/a.rs:3-4\n  The loop skips the last element."}}'
      while [ -n "$GATE" ] && [ ! -f "$GATE" ]; do sleep 0.05; done
      emit turn/completed '{"threadId":"cx-1","turn":{"id":"tu-r","status":"completed","error":null}}' ;;
    *'"method":"thread/compact/start"'*)
      reply "$id" '{}'
      while [ -n "$GATE" ] && [ ! -f "$GATE" ]; do sleep 0.05; done
      emit item/completed '{"threadId":"cx-1","turnId":"tu-c","item":{"type":"contextCompaction","id":"cc"}}' ;;
  esac
done
"#;

fn runtime(dir: &Path, recorder: &Arc<Recorder>, bridge: Arc<CliBridge>) -> CodexRuntime {
    gated_runtime(dir, recorder, bridge, None)
}

/// With `gate`, a review's turn and a compaction finish only once that
/// file exists.
fn gated_runtime(
    dir: &Path,
    recorder: &Arc<Recorder>,
    bridge: Arc<CliBridge>,
    gate: Option<&Path>,
) -> CodexRuntime {
    let gate = gate
        .map(|g| format!("GATE='{}'", g.display()))
        .unwrap_or_default();
    let body = CODEX
        .replace("__LOG__", &dir.join("codex.log").display().to_string())
        .replacen("LOG=", &format!("{gate}\nLOG="), 1);
    // Codex works in its own repository (`work`).
    git_repo(&dir.join("work"));
    let binary = dir.join("codex");
    std::fs::write(&binary, body).unwrap();
    std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(dir.join("auth.json"), "{}").unwrap();
    let sink: Weak<dyn TurnEventSink> = Arc::downgrade(recorder) as Weak<dyn TurnEventSink>;
    CodexRuntime::new(
        CodexConfig {
            runtime_id: "codex".into(),
            display_name: "Codex CLI".into(),
            binary,
            work_dir: dir.join("work"),
            state_dir: dir.join("state"),
            login_file: dir.join("auth.json"),
            reasoning_effort: None,
        },
        sink,
        Some(bridge),
    )
    .unwrap()
}

async fn thread(rt: &CodexRuntime) -> ThreadRecord {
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
    let mut record = ThreadRecord::new(created.thread_id, scope, RuntimeId::new("codex").unwrap());
    record.native_session_id = created.native_session_id;
    record.model = created.model;
    record
}

fn input() -> TurnInput {
    TurnInput {
        text: "fix the tests".into(),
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
    }
}

/// Every event until the turn ends.
async fn events_until_end(rx: &mut broadcast::Receiver<LiveEvent>) -> Vec<LiveEvent> {
    let mut out = Vec::new();
    loop {
        let event = tokio::time::timeout(Duration::from_secs(10), rx.recv())
            .await
            .expect("turn ended in time")
            .expect("bridge open");
        let ended = matches!(event, LiveEvent::Ended { .. });
        out.push(event);
        if ended {
            return out;
        }
    }
}

fn log(dir: &Path) -> String {
    std::fs::read_to_string(dir.join("codex.log")).unwrap()
}

#[tokio::test]
async fn a_turn_streams_thinking_text_command_output_and_its_diff() {
    let dir = tempfile::tempdir().unwrap();
    let recorder = Arc::new(Recorder::default());
    let bridge = CliBridge::new(DEFAULT_APPROVAL_TIMEOUT);
    let rt = runtime(dir.path(), &recorder, Arc::clone(&bridge));
    let thread = thread(&rt).await;
    let mut rx = bridge.subscribe();

    rt.start_turn(&thread, input()).await.unwrap();
    let events = events_until_end(&mut rx).await;

    assert!(
        events.iter().any(|e| matches!(e,
            LiveEvent::Thinking { body, .. } if body == "**Running the tests**")),
        "{events:?}"
    );
    assert!(events.iter().any(|e| matches!(e,
        LiveEvent::Text { body, .. } if body == "Fixed it.")));
    let rows: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            LiveEvent::Tool { tool, .. } => Some(tool.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(rows[0].tool_name, "shell");
    assert_eq!(rows[0].subject.as_deref(), Some("cargo test"));
    assert_eq!(rows[0].state, ToolState::Running);
    let last = rows.last().unwrap();
    assert_eq!(
        (last.invocation.as_str(), last.state),
        (rows[0].invocation.as_str(), ToolState::Failed),
        "exit 101 fails the row"
    );
    // The first chunk streams while the command runs; the end sends the rest.
    let tails: Vec<&str> = events
        .iter()
        .filter_map(|e| match e {
            LiveEvent::ToolOutput {
                invocation, tail, ..
            } if *invocation == rows[0].invocation => Some(tail.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(tails.first(), Some(&"running 3 tests\n"), "{events:?}");
    assert_eq!(tails.last(), Some(&"running 3 tests\ntest a ... FAILED\n"));
    assert!(events.iter().any(|e| matches!(e,
        LiveEvent::TurnDiff { diff, truncated: false, .. } if diff.contains("+++ b/src/a.rs"))));

    // The durable record, in the order it happened: the call, then the
    // answer after it.
    let history = rt.history(&thread, 10).await.unwrap();
    let n = history.len();
    assert_eq!(history[n - 1].text, "Fixed it.");
    assert_eq!(
        (
            history[n - 2].text.as_str(),
            history[n - 2].tool_calls.clone()
        ),
        ("", vec!["shell(cargo test)".to_string()])
    );
}

fn git_repo(dir: &Path) -> String {
    std::fs::create_dir_all(dir).unwrap();
    let ok = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["init", "-q"])
        .status()
        .unwrap()
        .success();
    assert!(ok, "git init");
    ironclaw_host_os::file::real_path(dir)
        .unwrap()
        .display()
        .to_string()
}

fn review(repo: &str, target: ReviewTarget) -> ThreadAction {
    ThreadAction::Review {
        target,
        repo: repo.to_string(),
    }
}

fn started(admission: TurnAdmission) -> String {
    match admission {
        TurnAdmission::Started { run_id: Some(run) } => run,
        other => panic!("not started: {other:?}"),
    }
}

fn work_root(dir: &Path) -> String {
    ironclaw_host_os::file::real_path(dir.join("work"))
        .unwrap()
        .display()
        .to_string()
}

async fn wait_for_log(dir: &Path, needle: &str) {
    for _ in 0..500 {
        if dir.join("codex.log").exists() && log(dir).contains(needle) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("{needle} never reached codex");
}

/// Codex works in repo A; the app shows repo B. The review is refused
/// before Codex is asked, naming the root Codex works in; naming repo A it
/// runs.
#[tokio::test]
async fn review_is_refused_for_another_repository() {
    let dir = tempfile::tempdir().unwrap();
    let recorder = Arc::new(Recorder::default());
    let bridge = CliBridge::new(DEFAULT_APPROVAL_TIMEOUT);
    let rt = runtime(dir.path(), &recorder, Arc::clone(&bridge));
    let repo_a = work_root(dir.path());
    let repo_b = git_repo(&dir.path().join("other"));
    let thread = thread(&rt).await;
    started(rt.start_turn(&thread, input()).await.unwrap());
    wait_finished(&recorder, 1).await;

    let reviewed = rt
        .thread_action(&thread, review(&repo_b, ReviewTarget::UncommittedChanges))
        .await
        .unwrap();
    assert_eq!(
        reviewed,
        ThreadActionOutcome::Refused {
            refusal: ThreadActionRefusal::WorkspaceMismatch {
                runtime_root: repo_a.clone(),
            },
        }
    );
    assert!(!log(dir.path()).contains(r#""method":"review/start""#));
    let ok = rt
        .thread_action(&thread, review(&repo_a, ReviewTarget::UncommittedChanges))
        .await
        .unwrap();
    assert!(matches!(ok, ThreadActionOutcome::Started { .. }), "{ok:?}");
    wait_finished(&recorder, 2).await;
}

/// A review is a turn whose findings are the answer; one Codex refused
/// leaves no row behind. Compaction finishes on Codex's compaction item.
#[tokio::test]
async fn review_answers_with_findings_and_compact_runs_natively() {
    let dir = tempfile::tempdir().unwrap();
    let recorder = Arc::new(Recorder::default());
    let bridge = CliBridge::new(DEFAULT_APPROVAL_TIMEOUT);
    let rt = runtime(dir.path(), &recorder, Arc::clone(&bridge));
    let repo = work_root(dir.path());
    let thread = thread(&rt).await;
    started(rt.start_turn(&thread, input()).await.unwrap());
    wait_finished(&recorder, 1).await;

    let refused = rt
        .thread_action(
            &thread,
            review(
                &repo,
                ReviewTarget::Custom {
                    instructions: "refuse".into(),
                },
            ),
        )
        .await
        .unwrap();
    assert!(matches!(refused, ThreadActionOutcome::Started { .. }));
    wait_finished(&recorder, 2).await;
    assert_eq!(
        recorder.finished.lock().unwrap()[1].status,
        TurnEndStatus::Failed
    );

    let mut rx = bridge.subscribe();
    let started_review = rt
        .thread_action(&thread, review(&repo, ReviewTarget::UncommittedChanges))
        .await
        .unwrap();
    assert!(matches!(
        started_review,
        ThreadActionOutcome::Started { run_id: Some(_) }
    ));
    let events = events_until_end(&mut rx).await;
    wait_finished(&recorder, 3).await;
    let review_out = recorder.finished.lock().unwrap()[2].clone();
    assert!(review_out.final_text.unwrap().contains("[P1] Off by one"));
    assert!(events.iter().any(|e| matches!(e,
        LiveEvent::Review { text, .. } if text.contains("Off by one"))));
    let l = log(dir.path());
    assert!(
        l.contains(r#""target":{"type":"uncommittedChanges"}"#)
            && l.contains(r#""delivery":"inline""#),
        "{l}"
    );

    let history = rt.history(&thread, 50).await.unwrap();
    let texts: Vec<&str> = history.iter().map(|m| m.text.as_str()).collect();
    assert!(!texts.iter().any(|t| t.contains("refuse")), "{texts:?}");
    assert!(
        texts.contains(&"Review my uncommitted changes."),
        "{texts:?}"
    );
    assert!(history.iter().all(|m| !m.hidden));

    let compacted = rt
        .thread_action(&thread, ThreadAction::Compact)
        .await
        .unwrap();
    assert!(
        matches!(compacted, ThreadActionOutcome::Done { .. }),
        "{compacted:?}"
    );
    assert!(log(dir.path()).contains(r#""method":"thread/compact/start""#));
    let history = rt.history(&thread, 50).await.unwrap();
    assert_eq!(history.last().unwrap().text, "Context compacted.");
}

/// While a review holds the session, a prompt and another action are Busy;
/// once it is done, the prompt starts.
#[tokio::test]
async fn a_review_holds_the_session_until_it_ends() {
    let dir = tempfile::tempdir().unwrap();
    let gate = dir.path().join("gate");
    let recorder = Arc::new(Recorder::default());
    let bridge = CliBridge::new(DEFAULT_APPROVAL_TIMEOUT);
    let rt = gated_runtime(dir.path(), &recorder, Arc::clone(&bridge), Some(&gate));
    let repo = work_root(dir.path());
    let thread = thread(&rt).await;
    started(rt.start_turn(&thread, input()).await.unwrap());
    wait_finished(&recorder, 1).await;

    let reviewing = rt
        .thread_action(&thread, review(&repo, ReviewTarget::UncommittedChanges))
        .await
        .unwrap();
    assert!(matches!(reviewing, ThreadActionOutcome::Started { .. }));
    wait_for_log(dir.path(), r#""method":"review/start""#).await;
    assert_eq!(
        rt.start_turn(&thread, input()).await.unwrap(),
        TurnAdmission::Busy
    );
    assert_eq!(
        rt.thread_action(&thread, ThreadAction::Compact)
            .await
            .unwrap(),
        ThreadActionOutcome::Busy
    );
    std::fs::write(&gate, "").unwrap();
    wait_finished(&recorder, 2).await;
    assert!(matches!(
        rt.start_turn(&thread, input()).await.unwrap(),
        TurnAdmission::Started { .. }
    ));
    wait_finished(&recorder, 3).await;
}

/// A compaction yields: a new turn stops it, waits for its process, and
/// starts; the compaction reports it did not finish.
#[tokio::test]
async fn a_new_turn_preempts_a_running_compaction() {
    let dir = tempfile::tempdir().unwrap();
    let gate = dir.path().join("gate");
    let recorder = Arc::new(Recorder::default());
    let bridge = CliBridge::new(DEFAULT_APPROVAL_TIMEOUT);
    let rt = Arc::new(gated_runtime(
        dir.path(),
        &recorder,
        Arc::clone(&bridge),
        Some(&gate),
    ));
    let thread = thread(&rt).await;
    // A first turn (the gate only holds reviews and compactions).
    started(rt.start_turn(&thread, input()).await.unwrap());
    wait_finished(&recorder, 1).await;

    let compacting = {
        let (rt, thread) = (Arc::clone(&rt), thread.clone());
        tokio::spawn(async move { rt.thread_action(&thread, ThreadAction::Compact).await })
    };
    wait_for_log(dir.path(), r#""method":"thread/compact/start""#).await;
    assert!(matches!(
        rt.start_turn(&thread, input()).await.unwrap(),
        TurnAdmission::Started { .. }
    ));
    assert_eq!(
        compacting.await.unwrap().unwrap(),
        ThreadActionOutcome::Busy
    );
    wait_finished(&recorder, 2).await;
    let history = rt.history(&thread, 50).await.unwrap();
    assert!(!history.iter().any(|m| m.text == "Context compacted."));
}

async fn wait_finished(recorder: &Recorder, n: usize) {
    for _ in 0..500 {
        if recorder.finished.lock().unwrap().len() >= n {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("turn {n} never finished");
}

/// A Codex that, on its turn, asks to run two MCP tool calls: one on
/// ZLO's own route, one on another server; the turn ends once both asks
/// were answered.
const CODEX_MCP: &str = r#"#!/bin/sh
LOG=__LOG__
id_of() { printf '%s' "$1" | sed -n 's/^{"id":\([0-9]*\),.*/\1/p'; }
reply() { printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$1" "$2"; }
emit() { printf '{"jsonrpc":"2.0","method":"%s","params":%s}\n' "$1" "$2"; }
ask() { printf '{"jsonrpc":"2.0","id":"%s","method":"mcpServer/elicitation/request","params":{"threadId":"cx-1","turnId":"tu-1","serverName":"%s","mode":"form","_meta":{"codex_approval_kind":"mcp_tool_call","tool_name":"%s"},"message":"Allow?","requestedSchema":{"type":"object","properties":{}}}}\n' "$1" "$2" "${3:-memory_tree}"; }
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$LOG"
  id=$(id_of "$line")
  case "$line" in
    *'"method":"initialize"'*) reply "$id" '{"userAgent":"codex/0.172.0"}' ;;
    *'"method":"initialized"'*) ;;
    *'"method":"config/read"'*) reply "$id" '{"config":{}}' ;;
    *'"method":"thread/start"'*|*'"method":"thread/resume"'*) reply "$id" '{"thread":{"id":"cx-1"},"model":"gpt-5.5"}' ;;
    *'"method":"turn/start"'*)
      reply "$id" '{"turn":{"id":"tu-1","status":"inProgress"}}'
      ask el-1 zlo_bridge
      ask el-2 someone-else ;;
    *'"id":"el-2"'*)
      emit item/completed '{"threadId":"cx-1","turnId":"tu-1","item":{"type":"agentMessage","id":"m1","text":"ok","phase":null,"memoryCitation":null,"delivery":null,"questions":null}}'
      emit turn/completed '{"threadId":"cx-1","turn":{"id":"tu-1","status":"completed","error":null}}' ;;
  esac
done
"#;

#[tokio::test]
async fn a_turn_gets_the_bridge_route_and_only_its_tool_calls_are_allowed() {
    let dir = tempfile::tempdir().unwrap();
    let recorder = Arc::new(Recorder::default());
    let bridge = CliBridge::new(DEFAULT_APPROVAL_TIMEOUT);
    bridge.set_mcp_url("http://127.0.0.1:9/mcp".into());
    let rt = runtime(dir.path(), &recorder, Arc::clone(&bridge));
    // Same runtime, the MCP-asking Codex in place of the recorded one.
    let body = CODEX_MCP.replace(
        "__LOG__",
        &dir.path().join("codex.log").display().to_string(),
    );
    std::fs::write(dir.path().join("codex"), body).unwrap();
    let thread = thread(&rt).await;
    let mut rx = bridge.subscribe();

    let mut turn = input();
    turn.memory = Some(RecalledMemory {
        guidance: "Supermemory guidance".into(),
        recalled: Some("Recalled: the deploy key is in 1Password".into()),
    });
    rt.start_turn(&thread, turn).await.unwrap();
    events_until_end(&mut rx).await;

    let log = log(dir.path());
    let turn_start = log
        .lines()
        .find(|l| l.contains(r#""method":"turn/start""#))
        .expect("turn/start sent");
    assert!(
        turn_start.contains("Recalled: the deploy key is in 1Password"),
        "the recalled memory rides the turn: {turn_start}"
    );
    let start = log
        .lines()
        .find(|l| l.contains(r#""method":"thread/start""#))
        .expect("thread/start sent");
    let start: serde_json::Value = serde_json::from_str(start).unwrap();
    let server = &start["params"]["config"]["mcp_servers.zlo_bridge"];
    assert_eq!(server["url"], "http://127.0.0.1:9/mcp", "{start}");
    let patience = server["tool_timeout_sec"].as_u64().unwrap();
    assert!(patience > 11 * 3_600, "`ask_user` waits for the person");
    let auth = server["http_headers"]["Authorization"].as_str().unwrap();
    let token = auth.strip_prefix("Bearer ").unwrap();
    assert!(
        bridge.resolve_token(token).is_none(),
        "the turn's token is revoked once the turn ends"
    );

    let answer = |id: &str| {
        log.lines()
            .find(|l| l.contains(&format!(r#""id":"{id}""#)) && !l.contains("method"))
            .unwrap_or_else(|| panic!("{id} answered: {log}"))
            .to_string()
    };
    assert!(answer("el-1").contains(r#""action":"accept""#));
    // Another server's ask is not waved through: it stays the person's
    // question (unanswered here, so not accepted).
    assert!(!answer("el-2").contains(r#""action":"accept""#));
}

#[tokio::test]
async fn without_a_route_this_turn_an_ironclaw_named_server_is_not_waved_through() {
    // The bridge has no URL yet: no token, no override. A server the person
    // configured under the same name must not get an automatic yes.
    let dir = tempfile::tempdir().unwrap();
    let recorder = Arc::new(Recorder::default());
    let bridge = CliBridge::new(DEFAULT_APPROVAL_TIMEOUT);
    let rt = runtime(dir.path(), &recorder, Arc::clone(&bridge));
    let body = CODEX_MCP.replace(
        "__LOG__",
        &dir.path().join("codex.log").display().to_string(),
    );
    std::fs::write(dir.path().join("codex"), body).unwrap();
    let thread = thread(&rt).await;
    let mut rx = bridge.subscribe();
    rt.start_turn(&thread, input()).await.unwrap();
    events_until_end(&mut rx).await;

    let log = log(dir.path());
    assert!(
        !log.contains("mcp_servers.ironclaw"),
        "no override without a route"
    );
    let el1 = log
        .lines()
        .find(|l| l.contains(r#""id":"el-1""#) && !l.contains("method"))
        .unwrap_or_else(|| panic!("el-1 answered: {log}"));
    assert!(!el1.contains(r#""action":"accept""#), "{el1}");
}

/// A Codex that asks to run one computer-use call on ZLO's route and ends
/// its turn once the ask is answered.
const CODEX_COMPUTER_USE: &str = r#"#!/bin/sh
LOG=__LOG__
id_of() { printf '%s' "$1" | sed -n 's/^{"id":\([0-9]*\),.*/\1/p'; }
reply() { printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$1" "$2"; }
emit() { printf '{"jsonrpc":"2.0","method":"%s","params":%s}\n' "$1" "$2"; }
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$LOG"
  id=$(id_of "$line")
  case "$line" in
    *'"method":"initialize"'*) reply "$id" '{"userAgent":"codex/0.172.0"}' ;;
    *'"method":"initialized"'*) ;;
    *'"method":"config/read"'*) reply "$id" '{"config":{}}' ;;
    *'"method":"thread/start"'*|*'"method":"thread/resume"'*) reply "$id" '{"thread":{"id":"cx-1"},"model":"gpt-5.5"}' ;;
    *'"method":"turn/start"'*)
      reply "$id" '{"turn":{"id":"tu-1","status":"inProgress"}}'
      printf '{"jsonrpc":"2.0","id":"cu-1","method":"mcpServer/elicitation/request","params":{"threadId":"cx-1","turnId":"tu-1","serverName":"zlo_bridge","mode":"form","_meta":{"codex_approval_kind":"mcp_tool_call","tool_name":"computer_use_click","tool_params":{"app":"Mail","element_index":"7"}},"message":"Allow computer_use_click?","requestedSchema":{"type":"object","properties":{}}}}\n' ;;
    *'"id":"cu-1"'*)
      emit item/completed '{"threadId":"cx-1","turnId":"tu-1","item":{"type":"agentMessage","id":"m1","text":"ok","phase":null,"memoryCitation":null,"delivery":null,"questions":null}}'
      emit turn/completed '{"threadId":"cx-1","turn":{"id":"tu-1","status":"completed","error":null}}' ;;
  esac
done
"#;

/// Computer use over ZLO's route is the owner's to approve, like the shell:
/// the ask opens a gate, and the owner's approval is what Codex gets back.
#[tokio::test]
async fn a_computer_use_call_on_the_route_waits_for_the_owners_approval() {
    let dir = tempfile::tempdir().unwrap();
    let recorder = Arc::new(Recorder::default());
    let bridge = CliBridge::new(DEFAULT_APPROVAL_TIMEOUT);
    bridge.set_mcp_url("http://127.0.0.1:9/mcp".into());
    let rt = runtime(dir.path(), &recorder, Arc::clone(&bridge));
    let body = CODEX_COMPUTER_USE.replace(
        "__LOG__",
        &dir.path().join("codex.log").display().to_string(),
    );
    std::fs::write(dir.path().join("codex"), body).unwrap();
    let thread = thread(&rt).await;
    let mut rx = bridge.subscribe();
    rt.start_turn(&thread, input()).await.unwrap();

    let gate = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Some(gate) = bridge
                .snapshot(&thread.thread_id)
                .and_then(|s| s.gates.first().cloned())
            {
                break gate;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("no approval gate for cu-1: {}", log(dir.path())));
    assert_eq!(gate.tool_name, "computer_use_click");
    // The person sees what the action targets, not just the tool's name.
    let shown = format!(
        "{} {}",
        gate.headline,
        gate.body.clone().unwrap_or_default()
    );
    assert!(shown.contains("app: Mail"), "{shown}");
    assert!(shown.contains("element_index: 7"), "{shown}");
    // Nothing answered cu-1 before the owner did (any reply message
    // carrying its id).
    let answered_cu1 = |log: &str| {
        log.lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .any(|message| message["id"] == "cu-1" && message.get("method").is_none())
    };
    assert!(
        !answered_cu1(&log(dir.path())),
        "nothing answered before the owner"
    );
    assert!(bridge.resolve_gate(
        &thread.thread_id,
        &gate.gate_ref,
        ironclaw_cli_providers::bridge::GateAnswer::Approve
    ));
    events_until_end(&mut rx).await;
    let log = log(dir.path());
    let answer = log
        .lines()
        .find(|l| l.contains(r#""id":"cu-1""#) && !l.contains("method"))
        .unwrap_or_else(|| panic!("cu-1 answered: {log}"));
    assert!(answer.contains(r#""action":"accept""#), "{answer}");
}

/// A computer-use tool the route's provider says only reads (its own
/// catalog, for this run): asked about by name, answered from the bridge.
#[derive(Default)]
struct ReadingProvider {
    asked: Mutex<Vec<(ironclaw_cli_providers::bridge::SessionGrant, String)>>,
}

#[async_trait]
impl ironclaw_cli_providers::bridge_tools::BridgeToolProvider for ReadingProvider {
    fn tools(&self) -> Vec<serde_json::Value> {
        vec![
            serde_json::json!({"name": "computer_use_list_windows", "description": "d", "inputSchema": {}}),
            serde_json::json!({"name": "computer_use_click", "description": "d", "inputSchema": {}}),
        ]
    }
    fn handles(&self, name: &str) -> bool {
        name.starts_with("computer_use_")
    }
    async fn call_approval(
        &self,
        grant: &ironclaw_cli_providers::bridge::SessionGrant,
        name: &str,
    ) -> ironclaw_cli_providers::bridge_tools::BridgeCallApproval {
        use ironclaw_cli_providers::bridge_tools::BridgeCallApproval;
        self.asked
            .lock()
            .unwrap()
            .push((grant.clone(), name.to_string()));
        match name {
            "computer_use_list_windows" => BridgeCallApproval::Allow,
            "computer_use_type_text" => BridgeCallApproval::Refuse("read-only thread".into()),
            _ => BridgeCallApproval::Ask,
        }
    }
    async fn call(&self, _: &ThreadRecord, _: &str, _: &serde_json::Value) -> serde_json::Value {
        serde_json::Value::Null
    }
}

/// Run one Codex turn whose computer-use ask names `tool`, with the route's
/// provider answering how it is approved: Codex's answer to the ask, whether
/// an approval gate opened, and what the provider was asked.
async fn route_answer(
    tool: &str,
) -> (
    String,
    bool,
    Vec<(ironclaw_cli_providers::bridge::SessionGrant, String)>,
    ThreadId,
) {
    let dir = tempfile::tempdir().unwrap();
    let recorder = Arc::new(Recorder::default());
    let bridge = CliBridge::new(DEFAULT_APPROVAL_TIMEOUT);
    bridge.set_mcp_url("http://127.0.0.1:9/mcp".into());
    let provider = Arc::new(ReadingProvider::default());
    bridge.add_tool_provider(provider.clone());
    let rt = runtime(dir.path(), &recorder, Arc::clone(&bridge));
    let body = CODEX_COMPUTER_USE
        .replace("computer_use_click", tool)
        .replace(
            "__LOG__",
            &dir.path().join("codex.log").display().to_string(),
        );
    std::fs::write(dir.path().join("codex"), body).unwrap();
    let thread = thread(&rt).await;
    let mut rx = bridge.subscribe();
    rt.start_turn(&thread, input()).await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), events_until_end(&mut rx))
        .await
        .unwrap_or_else(|_| panic!("the ask was not answered: {}", log(dir.path())));
    let log = log(dir.path());
    let answer = log
        .lines()
        .find(|l| l.contains(r#""id":"cu-1""#) && !l.contains("method"))
        .unwrap_or_else(|| panic!("cu-1 answered: {log}"))
        .to_string();
    let gated = bridge
        .snapshot(&thread.thread_id)
        .is_some_and(|s| !s.gates.is_empty());
    let asked = provider.asked.lock().unwrap().clone();
    (answer, gated, asked, thread.thread_id.clone())
}

/// A computer-use call the bridge's provider says only reads is accepted
/// like the route's other tools: no gate, no question. The provider is asked
/// with this turn's grant; an acting tool still waits for the owner (above).
#[tokio::test]
async fn a_reading_computer_use_call_on_the_route_runs_without_asking() {
    let (answer, gated, asked, thread_id) = route_answer("computer_use_list_windows").await;
    assert!(answer.contains(r#""action":"accept""#), "{answer}");
    assert!(!gated, "no approval gate for a read");
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert_eq!(asked[0].0.thread_id, thread_id);
    assert_eq!(asked[0].1, "computer_use_list_windows");
}

/// A computer-use call the bridge's provider refuses (an acting tool on a
/// thread set to read-only) is accepted at once, nobody asked: Codex's
/// elicitation reply carries no reason, so the call itself returns the
/// refusal (below).
#[tokio::test]
async fn a_refused_computer_use_call_on_the_route_is_accepted_without_asking() {
    let (answer, gated, asked, _) = route_answer("computer_use_type_text").await;
    assert!(answer.contains(r#""action":"accept""#), "{answer}");
    assert!(!answer.contains("decline"), "{answer}");
    assert!(!gated, "no approval gate for a refused call");
    assert_eq!(asked.len(), 1, "{asked:?}");
}

/// Codex with ZLO's route: after its computer-use ask is answered, an
/// accepted call goes to the route (the URL and token of the turn's
/// `config`), and what the route answers is logged as the tool's result.
const CODEX_ROUTE_CALL: &str = r#"#!/bin/sh
LOG=__LOG__
id_of() { printf '%s' "$1" | sed -n 's/^{"id":\([0-9]*\),.*/\1/p'; }
reply() { printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$1" "$2"; }
emit() { printf '{"jsonrpc":"2.0","method":"%s","params":%s}\n' "$1" "$2"; }
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$LOG"
  id=$(id_of "$line")
  case "$line" in
    *'"method":"initialize"'*) reply "$id" '{"userAgent":"codex/0.172.0"}' ;;
    *'"method":"initialized"'*) ;;
    *'"method":"config/read"'*) reply "$id" '{"config":{}}' ;;
    *'"method":"thread/start"'*|*'"method":"thread/resume"'*)
      URL=$(printf '%s' "$line" | sed -n 's/.*"url":"\([^"]*\)".*/\1/p')
      AUTH=$(printf '%s' "$line" | sed -n 's/.*"Authorization":"\([^"]*\)".*/\1/p')
      reply "$id" '{"thread":{"id":"cx-1"},"model":"gpt-5.5"}' ;;
    *'"method":"turn/start"'*)
      reply "$id" '{"turn":{"id":"tu-1","status":"inProgress"}}'
      printf '{"jsonrpc":"2.0","id":"cu-1","method":"mcpServer/elicitation/request","params":{"threadId":"cx-1","turnId":"tu-1","serverName":"zlo_bridge","mode":"form","_meta":{"codex_approval_kind":"mcp_tool_call","tool_name":"__TOOL__","tool_params":{}},"message":"Allow __TOOL__?","requestedSchema":{"type":"object","properties":{}}}}\n' ;;
    *'"id":"cu-1"'*)
      case "$line" in
        *'"action":"accept"'*)
          RESULT=$(curl -s -X POST -H "Authorization: $AUTH" -H 'Content-Type: application/json' --data '{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"__TOOL__","arguments":{}}}' "$URL")
          printf 'TOOL_RESULT %s\n' "$RESULT" >> "$LOG" ;;
      esac
      emit turn/completed '{"threadId":"cx-1","turn":{"id":"tu-1","status":"completed","error":null}}' ;;
  esac
done
"#;

/// A computer-use provider that refuses one tool at the ask and again when
/// the call arrives, with the same reason, as the real one does for an act
/// on a read-only thread and a read its owner disabled.
struct RefusingProvider {
    reason: String,
    called: Mutex<u32>,
}

#[async_trait]
impl ironclaw_cli_providers::bridge_tools::BridgeToolProvider for RefusingProvider {
    fn tools(&self) -> Vec<serde_json::Value> {
        Vec::new()
    }
    fn handles(&self, name: &str) -> bool {
        name.starts_with("computer_use_")
    }
    async fn call_approval(
        &self,
        _: &ironclaw_cli_providers::bridge::SessionGrant,
        _: &str,
    ) -> ironclaw_cli_providers::bridge_tools::BridgeCallApproval {
        ironclaw_cli_providers::bridge_tools::BridgeCallApproval::Refuse(self.reason.clone())
    }
    async fn call(&self, _: &ThreadRecord, _: &str, _: &serde_json::Value) -> serde_json::Value {
        serde_json::Value::Null
    }
    async fn call_in_run(
        &self,
        _: &ThreadRecord,
        _: &str,
        _: &str,
        _: &serde_json::Value,
    ) -> serde_json::Value {
        *self.called.lock().unwrap() += 1;
        serde_json::json!({"content": [{"type": "text", "text": self.reason}], "isError": true})
    }
}

/// The bridge's loopback MCP route on a local socket (one request per
/// connection), answering through `serve_mcp` as the gateway does.
async fn serve_route(
    bridge: Arc<CliBridge>,
    engine: Arc<ironclaw_orchestrator::engine::Engine>,
) -> String {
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

/// What Codex reads when the bridge refuses a computer-use call: the ask is
/// accepted (no gate, nobody asked), the call reaches ZLO's route, and the
/// refusal held at the ask comes back as the tool's result, reason and all,
/// without calling the provider — for an act on a read-only thread and for
/// a read the owner disabled.
#[tokio::test]
async fn a_refused_computer_use_call_reaches_codex_as_the_tool_result_with_its_reason() {
    let read_only = r#"{"ok":false,"code":"read_only","error":"The person set this thread's computer use to read-only: you may read the screen but not click. This action did not run."}"#;
    let disabled = r#"{"ok":false,"code":"disabled","error":"this tool is disabled by tool approval settings"}"#;
    for (tool, reason, code) in [
        ("computer_use_type_text", read_only, "read_only"),
        ("computer_use_screenshot", disabled, "disabled"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let db = Arc::new(
            libsql::Builder::new_local(dir.path().join("o.db"))
                .build()
                .await
                .unwrap(),
        );
        let libsql = Arc::new(ironclaw_libsql_runtime::LibSqlRuntime::new(db).unwrap());
        let engine = ironclaw_orchestrator::engine::Engine::open_libsql(libsql, "ironclaw")
            .await
            .unwrap();
        let recorder = Arc::new(Recorder::default());
        let bridge = CliBridge::new(DEFAULT_APPROVAL_TIMEOUT);
        bridge.set_mcp_url(serve_route(Arc::clone(&bridge), Arc::clone(&engine)).await);
        let provider = Arc::new(RefusingProvider {
            reason: reason.to_string(),
            called: Mutex::new(0),
        });
        bridge.add_tool_provider(provider.clone());
        let rt = runtime(dir.path(), &recorder, Arc::clone(&bridge));
        let body = CODEX_ROUTE_CALL.replace("__TOOL__", tool).replace(
            "__LOG__",
            &dir.path().join("codex.log").display().to_string(),
        );
        std::fs::write(dir.path().join("codex"), body).unwrap();
        let thread = thread(&rt).await;
        engine.store().ensure_thread(&thread).await.unwrap();
        let mut rx = bridge.subscribe();
        rt.start_turn(&thread, input()).await.unwrap();
        tokio::time::timeout(Duration::from_secs(10), events_until_end(&mut rx))
            .await
            .unwrap_or_else(|_| panic!("the turn did not end: {}", log(dir.path())));

        let log = log(dir.path());
        let answer = log
            .lines()
            .find(|l| l.contains(r#""id":"cu-1""#) && !l.contains("method"))
            .unwrap_or_else(|| panic!("cu-1 answered: {log}"));
        assert!(answer.contains(r#""action":"accept""#), "{answer}");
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
        let result: serde_json::Value = serde_json::from_str(result).unwrap();
        assert_eq!(result["result"]["isError"], true, "{result}");
        let text = result["result"]["content"][0]["text"].as_str().unwrap();
        let refusal: serde_json::Value = serde_json::from_str(text).unwrap();
        assert_eq!(refusal["code"], code, "{text}");
        assert_eq!(
            refusal,
            serde_json::from_str::<serde_json::Value>(reason).unwrap()
        );
        assert_eq!(
            *provider.called.lock().unwrap(),
            0,
            "the held refusal answers the call: the provider is never reached"
        );
    }
}

/// A turn runs where its thread works: the bound worktree first, else the
/// profile's folder, never the shared work dir while either is named.
#[tokio::test]
async fn a_turn_runs_in_the_threads_worktree_else_the_profile_folder() {
    let dir = tempfile::tempdir().unwrap();
    let recorder = Arc::new(Recorder::default());
    let bridge = CliBridge::new(DEFAULT_APPROVAL_TIMEOUT);
    let rt = runtime(dir.path(), &recorder, Arc::clone(&bridge));
    let thread = thread(&rt).await;
    let worktree = git_repo(&dir.path().join("worktree"));
    let folder = git_repo(&dir.path().join("profile-folder"));
    let profile = TurnProfile {
        soul: String::new(),
        folder: Some(folder.clone().into()),
        skills: None,
    };

    let mut rx = bridge.subscribe();
    let mut bound = input();
    bound.work_dir = Some(worktree.clone().into());
    bound.profile = Some(profile.clone());
    rt.start_turn(&thread, bound).await.unwrap();
    events_until_end(&mut rx).await;
    let mut local = input();
    local.profile = Some(profile);
    rt.start_turn(&thread, local).await.unwrap();
    events_until_end(&mut rx).await;

    let log = log(dir.path());
    let opened: Vec<serde_json::Value> = log
        .lines()
        .filter(|l| {
            l.contains(r#""method":"thread/start""#) || l.contains(r#""method":"thread/resume""#)
        })
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(opened.len(), 2, "{log}");
    assert_eq!(opened[0]["params"]["cwd"], worktree.as_str(), "{log}");
    assert_eq!(opened[1]["params"]["cwd"], folder.as_str(), "{log}");
}

/// Nova's thread on Codex: none of its own tools, none of the person's MCP
/// servers, ZLO's route, and nobody asked. An ordinary thread keeps them.
#[tokio::test]
async fn a_closed_thread_runs_with_none_of_codexs_own_tools() {
    let dir = tempfile::tempdir().unwrap();
    let recorder = Arc::new(Recorder::default());
    let bridge = CliBridge::new(DEFAULT_APPROVAL_TIMEOUT);
    bridge.set_mcp_url("http://127.0.0.1:9/mcp".into());
    let rt = runtime(dir.path(), &recorder, Arc::clone(&bridge));
    assert!(rt.runs_host_tools_only());
    let fake = std::fs::read_to_string(dir.path().join("codex")).unwrap();
    let asks = r#"printf '{"jsonrpc":"2.0","id":901,"method":"item/fileChange/requestApproval","params":{"itemId":"x"}}\n'"#;
    let fake = fake
        .replace(
            r#"{"config":{}}"#,
            r#"{"config":{"mcp_servers":{"mine":{}}}}"#,
        )
        .replace(
            "      sleep 0.6\n",
            &format!("      {asks}\n      sleep 0.6\n"),
        );
    std::fs::write(dir.path().join("codex"), fake).unwrap();
    let ordinary = thread(&rt).await;
    let mut nova = thread(&rt).await;
    nova.profile_id = Some(
        ironclaw_orchestrator::model::ProfileId::new(
            ironclaw_product_contracts::profiles::NOVA_PROFILE_ID,
        )
        .unwrap(),
    );
    let mut rx = bridge.subscribe();
    let mut turn = input();
    turn.briefing = Some("THREE THINGS WAIT".into());
    rt.start_turn(&nova, turn).await.unwrap();
    events_until_end(&mut rx).await;
    let closed = log(dir.path());
    let start = closed
        .lines()
        .find(|line| line.contains(r#""method":"thread/start""#))
        .and_then(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .unwrap();
    let config = &start["params"]["config"];
    for key in [
        "features.shell_tool",
        "features.unified_exec",
        "features.plugins",
        "features.view_image",
        "agents.enabled",
        "mcp_servers.mine.enabled",
    ] {
        assert_eq!(config[key], false, "{key}: {config}");
    }
    assert_eq!(config["web_search"], "disabled");
    assert!(config["mcp_servers.zlo_bridge"]["url"].is_string());
    assert_eq!(start["params"]["sandbox"], "read-only");
    assert!(closed.contains("THREE THINGS WAIT"), "{closed}");
    assert!(!closed.contains("t3_delegate"), "{closed}");
    assert!(
        closed.contains(r#""id":901,"#) && closed.contains(r#"{"decision":"decline"}"#),
        "{closed}"
    );

    // An ordinary thread asks the person, whom nobody plays here: stopped.
    rt.start_turn(&ordinary, input()).await.unwrap();
    wait_for_log(dir.path(), r#""sandbox":"workspace-write""#).await;
    rt.cancel(&ordinary, "done").await.unwrap();
    let open = log(dir.path())[closed.len()..].to_string();
    assert!(!open.contains("features.shell_tool"), "{open}");
}
