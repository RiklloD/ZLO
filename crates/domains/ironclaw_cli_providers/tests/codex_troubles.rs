//! What the Codex driver makes of trouble, against a fake `codex app-server`
//! that replays the shapes of codex-cli 0.180.0: no capacity, a provider that
//! never comes back, a limit without a reset, a thread Codex lost, a server
//! that dies, and the asks and notices a person has to understand.
// The fake is an `sh` script, which Windows cannot start as a program.
#![cfg(unix)]
#![deny(clippy::let_underscore_must_use)]

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use async_trait::async_trait;
use ironclaw_cli_providers::bridge::{CliBridge, GateAnswer, LiveEvent, ToolState};
use ironclaw_cli_providers::codex::{CodexConfig, CodexRuntime, Patience};
use ironclaw_host_api::ids::{TenantId, ThreadId, UserId};
use ironclaw_orchestrator::model::{Millis, RuntimeId, ThreadRecord, ThreadScope, now_ms};
use ironclaw_orchestrator::runtime::*;

#[derive(Default)]
struct Recorder(Mutex<Vec<TurnOutcome>>);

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
        self.0.lock().unwrap().push(outcome);
    }
}

/// `__TURN__` is what the scene does at `turn/start`, with `$n` its count.
const CODEX: &str = r#"#!/bin/sh
LOG=__DIR__/codex.log
n=0
reply() { printf '{"id":%s,"result":%s}\n' "$1" "$2"; }
emit() { printf '{"method":"%s","params":%s}\n' "$1" "$2"; }
ends() { emit turn/completed '{"threadId":"cx","turn":{"id":"tu-'$n'","status":"'"$1"'","error":'"$2"'}}'; }
says() { emit item/completed '{"threadId":"cx","turnId":"tu-'$n'","item":{"type":"agentMessage","id":"m'$n'","text":"'"$1"'"}}'; }
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$LOG"
  id=$(printf '%s' "$line" | sed -n 's/^{"id":\([0-9]*\),.*/\1/p')
  case "$line" in
    *'"method":"initialize"'*) reply "$id" '{"userAgent":"codex/0.180.0"}' ;;
    *'"method":"config/read"'*) reply "$id" '{"config":{"model_reasoning_summary":null,"service_tier":"fast"}}' ;;
    *'"method":"account/rateLimits/read"'*) reply "$id" '{"rateLimits":{"primary":{"usedPercent":100,"resetsAt":4102444800},"secondary":{"usedPercent":4,"resetsAt":4102999999}}}' ;;
    *'"method":"thread/resume"'*) printf '{"id":%s,"error":{"code":-32600,"message":"no rollout found for thread id lost"}}\n' "$id" ;;
    *'"method":"thread/start"'*) reply "$id" '{"thread":{"id":"cx"},"model":"gpt"}' ;;
    *'"method":"turn/interrupt"'*) reply "$id" '{}' ;;
    *'"method":"turn/start"'*)
      n=$((n + 1))
      reply "$id" '{"turn":{"id":"tu-'$n'","status":"inProgress"}}'
__TURN__
      ;;
  esac
done
"#;

struct Scene {
    dir: tempfile::TempDir,
    rt: CodexRuntime,
    recorder: Arc<Recorder>,
    bridge: Arc<CliBridge>,
    thread: ThreadRecord,
}

impl Scene {
    async fn new(turn: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let at = dir.path();
        let binary = at.join("codex");
        let body = CODEX
            .replace("__DIR__", &at.display().to_string())
            .replace("__TURN__", turn);
        std::fs::write(&binary, body).unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
        let recorder = Arc::new(Recorder::default());
        let sink: Weak<dyn TurnEventSink> = Arc::downgrade(&recorder) as Weak<dyn TurnEventSink>;
        let bridge = CliBridge::new(Duration::from_secs(20));
        let config = CodexConfig {
            runtime_id: "codex".into(),
            display_name: "Codex CLI".into(),
            binary,
            work_dir: at.join("work"),
            state_dir: at.join("state"),
            login_file: at.join("auth.json"),
            reasoning_effort: None,
        };
        let rt = CodexRuntime::new(config, sink, Some(Arc::clone(&bridge)))
            .unwrap()
            .with_patience(Patience {
                retrying: Duration::from_millis(600),
                pause: Duration::from_millis(50),
            });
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
        let mut thread =
            ThreadRecord::new(created.thread_id, scope, RuntimeId::new("codex").unwrap());
        thread.native_session_id = created.native_session_id;
        Self {
            dir,
            rt,
            recorder,
            bridge,
            thread,
        }
    }

    async fn start(&self, text: &str, origin: TurnOrigin) {
        let input = TurnInput {
            text: text.into(),
            memory: None,
            origin,
            model: None,
            goal: None,
            effort: None,
            profile: None,
            files: Vec::new(),
            work_dir: None,
            linked_machines: None,
            holds: None,
            briefing: None,
        };
        let started = self.rt.start_turn(&self.thread, input).await.unwrap();
        assert!(matches!(started, TurnAdmission::Started { .. }));
    }

    async fn outcome(&self) -> TurnOutcome {
        for _ in 0..500 {
            if let Some(outcome) = self.recorder.0.lock().unwrap().pop() {
                return outcome;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("the turn never ended; codex saw:\n{}", self.log());
    }

    async fn turn(&self, text: &str) -> TurnOutcome {
        self.start(text, TurnOrigin::UserPrompt).await;
        self.outcome().await
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("codex.log")).unwrap_or_default()
    }

    /// The `turn/start` frames Codex got.
    fn starts(&self) -> Vec<serde_json::Value> {
        self.log()
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .filter(|frame| frame["method"] == "turn/start")
            .map(|frame| frame["params"].clone())
            .collect()
    }

    fn state(&self) -> std::path::PathBuf {
        self.dir.path().join("state")
    }
}

const OVERLOADED: &str =
    r#"{"message":"Selected model is at capacity.","codexErrorInfo":"serverOverloaded"}"#;

/// The model has no capacity: the turn goes on by itself from Codex's own
/// history, the prompt sent once.
#[tokio::test]
async fn a_turn_without_capacity_goes_on_by_itself() {
    let scene = Scene::new(&format!(
        "if [ $n = 1 ]; then says Looking; ends failed '{OVERLOADED}'; else says Done.; ends completed null; fi"
    ))
    .await;
    let outcome = scene.turn("fix it").await;
    assert_eq!(outcome.status, TurnEndStatus::Completed, "{outcome:?}");
    assert_eq!(outcome.final_text.as_deref(), Some("Done."));
    let starts = scene.starts();
    assert_eq!(starts.len(), 2);
    assert_eq!(starts[1]["input"], serde_json::json!([]));
    let history = scene.rt.history(&scene.thread, 10).await.unwrap();
    let texts: Vec<&str> = history.iter().map(|m| m.text.as_str()).collect();
    assert_eq!(texts, ["fix it", "Looking", "Done."]);

    // It gives up after five more tries, and says what to do.
    let full = Scene::new(&format!("ends failed '{OVERLOADED}'")).await;
    let outcome = full.turn("fix it").await;
    assert_eq!(full.starts().len(), 6);
    let error = outcome.error.unwrap();
    assert!(error.contains("at capacity"), "{error}");
}

/// Stop while the turn waits for capacity: it ends stopped, not failed, and
/// is not tried again.
#[tokio::test]
async fn stop_ends_the_wait_for_capacity() {
    let mut scene = Scene::new(&format!("ends failed '{OVERLOADED}'")).await;
    scene.rt = scene.rt.with_patience(Patience {
        retrying: Duration::from_secs(60),
        pause: Duration::from_secs(20),
    });
    scene.start("fix it", TurnOrigin::UserPrompt).await;
    for _ in 0..200 {
        if !scene.starts().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    scene.rt.cancel(&scene.thread, "stop").await.unwrap();
    assert_eq!(scene.outcome().await.status, TurnEndStatus::Cancelled);
    assert_eq!(scene.starts().len(), 1);
}

/// Codex says it reconnects and never does: the turn ends failed with the
/// reason, and Codex's own turn is interrupted.
#[tokio::test]
async fn a_retry_that_never_comes_back_ends_the_turn() {
    let scene = Scene::new(
        r#"emit error '{"threadId":"cx","turnId":"tu-1","willRetry":true,"error":{"message":"Reconnecting... 1/5","codexErrorInfo":{"responseStreamDisconnected":{"httpStatusCode":null}}}}'"#,
    )
    .await;
    let outcome = scene.turn("fix it").await;
    assert_eq!(outcome.status, TurnEndStatus::Failed);
    assert_eq!(
        outcome.error.as_deref(),
        Some("codex: the connection to the provider was lost; send a message to retry")
    );
    assert!(scene.log().contains("turn/interrupt"));
}

/// A first request refused over the plan's limit, before Codex told any
/// reading: the driver asks when it resets, so the thread can resume.
#[tokio::test]
async fn a_limit_without_a_reading_still_gets_its_reset() {
    let scene = Scene::new(
        r#"ends failed '{"message":"You have hit your usage limit.","codexErrorInfo":"usageLimitExceeded"}'"#,
    )
    .await;
    let outcome = scene.turn("fix it").await;
    assert_eq!(outcome.usage_limit_resets_at, Some(4_102_444_800_000));
    assert!(outcome.error.unwrap().starts_with("usage_limit:"));
}

/// The saved Codex thread is gone, or its history is refused by the model:
/// the thread starts over with what was said, and keeps the old pointer.
#[tokio::test]
async fn a_lost_or_rejected_thread_starts_over_with_a_recap() {
    let scene = Scene::new("says Sure.; ends completed null").await;
    scene.turn("my name is Ada").await;
    // The fake refuses every resume with "no rollout found".
    let outcome = scene.turn("what is my name?").await;
    assert_eq!(outcome.status, TurnEndStatus::Completed, "{outcome:?}");
    let prompt = scene.starts()[1]["input"][0]["text"].to_string();
    assert!(
        prompt.contains("<prior_conversation>") && prompt.contains("my name is Ada"),
        "{prompt}"
    );
    let kept = |at: &Path| {
        std::fs::read_dir(at.join("threads"))
            .unwrap()
            .filter(|f| {
                let name = f.as_ref().unwrap().file_name();
                name.to_string_lossy().contains(".retired-")
            })
            .count()
    };
    assert_eq!(kept(&scene.state()), 1);

    let rejected = Scene::new(
        r#"ends failed '{"message":"{\"error\":{\"code\":\"invalid_encrypted_content\"}}","codexErrorInfo":"badRequest"}'"#,
    )
    .await;
    let outcome = rejected.turn("go on").await;
    assert!(outcome.error.unwrap().contains("starts a fresh session"));
    assert_eq!(kept(&rejected.state()), 1);
}

/// The app-server dies: the turn says how and why, without paths.
#[tokio::test]
async fn a_server_that_dies_says_why() {
    let scene = Scene::new(
        "      echo 'Error: invalid value in /home/me/.codex/config.toml' >&2; echo 'note: see the docs' >&2; exit 3",
    )
    .await;
    let error = scene.turn("fix it").await.error.unwrap();
    assert!(
        error.starts_with("codex app-server exited before the turn completed (exit status: 3): "),
        "{error}"
    );
    assert!(error.contains("invalid value in"), "{error}");
    assert!(!error.contains("/home/me") && !error.contains("see the docs"));
}

/// What a person has to allow names the file and its change, or the access
/// Codex wants; a yes to more access lasts for this turn only.
#[tokio::test]
async fn an_ask_shows_the_files_and_the_access_it_is_about() {
    let scene = Scene::new(
        r#"
      emit item/started '{"threadId":"cx","turnId":"tu-1","item":{"type":"fileChange","id":"p1","status":"inProgress","changes":[{"path":"__WORK__/hello.txt","kind":{"type":"add"},"diff":"hi\n"}]}}'
      printf '{"id":70,"method":"item/fileChange/requestApproval","params":{"threadId":"cx","turnId":"tu-1","itemId":"p1","reason":null,"grantRoot":null}}\n'
      IFS= read -r line; printf '%s\n' "$line" >> "$LOG"
      printf '{"id":71,"method":"item/permissions/requestApproval","params":{"threadId":"cx","turnId":"tu-1","itemId":"a1","cwd":"/w","reason":"Fetch the docs","permissions":{"network":{"enabled":true},"fileSystem":null}}}\n'
      IFS= read -r line; printf '%s\n' "$line" >> "$LOG"
      says Done.; ends completed null"#,
    )
    .await;
    // The path Codex names is absolute; the person reads it from the folder.
    let work = scene.dir.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    let binary = scene.dir.path().join("codex");
    let script = std::fs::read_to_string(&binary).unwrap();
    std::fs::write(
        &binary,
        script.replace("__WORK__", &work.display().to_string()),
    )
    .unwrap();

    let mut rx = scene.bridge.subscribe();
    scene.start("add a file", TurnOrigin::UserPrompt).await;
    let mut bodies = Vec::new();
    while bodies.len() < 2 {
        let event = tokio::time::timeout(Duration::from_secs(10), rx.recv())
            .await
            .expect("an ask in time")
            .unwrap();
        if let LiveEvent::GateOpened { gate, .. } = event {
            bodies.push((gate.headline.clone(), gate.body.clone().unwrap_or_default()));
            assert!(scene.bridge.resolve_gate(
                &scene.thread.thread_id,
                &gate.gate_ref,
                GateAnswer::Approve
            ));
        }
    }
    assert_eq!(scene.outcome().await.status, TurnEndStatus::Completed);
    assert_eq!(
        bodies[0],
        (
            "Change this file?".to_string(),
            "hello.txt\n\n+ hi".to_string()
        )
    );
    assert_eq!(bodies[1].1, "use the network");
    let log = scene.log();
    assert!(log.contains(r#""decision":"accept""#), "{log}");
    assert!(
        log.contains(r#""permissions":{"network":{"enabled":true}}"#)
            && log.contains(r#""scope":"turn""#),
        "{log}"
    );
}

/// The person sees Codex think, what it searched for, the picture it made,
/// and what it warned about; a helper's turn is not run on Fast unasked.
#[tokio::test]
async fn a_turn_shows_what_codex_would_keep_to_itself() {
    let scene = Scene::new(
        r#"
      emit mcpServer/startupStatus/updated '{"threadId":"cx","name":"linear","status":"failed","error":"connection refused"}'
      emit item/started '{"threadId":"cx","turnId":"tu-1","item":{"type":"webSearch","id":"w1","query":"","action":null}}'
      emit item/completed '{"threadId":"cx","turnId":"tu-1","item":{"type":"webSearch","id":"w1","query":"rust 1.90","action":{"type":"search","query":"rust 1.90"}}}'
      emit item/completed '{"threadId":"cx","turnId":"tu-1","item":{"type":"imageGeneration","id":"i1","status":"completed","revisedPrompt":"A red kite","savedPath":"/pics/red kite.png"}}'
      says Here.; ends completed null"#,
    )
    .await;
    let mut rx = scene.bridge.subscribe();
    scene.start("draw", TurnOrigin::DelegatedBrief).await;
    let outcome = scene.outcome().await;
    assert_eq!(
        outcome.final_text.as_deref(),
        Some("Here.\n\n[Generated image](/pics/red%20kite.png)")
    );
    let mut search = None;
    while let Ok(event) = rx.try_recv() {
        if let LiveEvent::Tool { tool, .. } = event
            && tool.tool_name == "web_search"
        {
            search = Some((tool.subject.clone(), tool.state));
        }
    }
    let (subject, state) = search.unwrap();
    assert_eq!(subject.as_deref(), Some("rust 1.90"));
    assert_ne!(state, ToolState::Running);
    let start = &scene.starts()[0];
    assert_eq!(start["summary"], "auto");
    assert_eq!(start["serviceTierForTurn"], "default");
    let history = scene.rt.history(&scene.thread, 10).await.unwrap();
    assert!(
        history.iter().any(|m| m.role == HistoryRole::System
            && m.text == "Codex could not start the MCP server linear: connection refused"),
        "{history:?}"
    );

    // Without this Codex has no plan tool, and the plan stays empty.
    assert!(
        scene.log().contains(r#""tools.update_plan.enabled":true"#),
        "{}",
        scene.log()
    );

    // The person's own turn keeps the speed they set.
    scene.start("again", TurnOrigin::UserPrompt).await;
    scene.outcome().await;
    assert!(scene.starts()[1].get("serviceTierForTurn").is_none());
    assert!(history.iter().all(|m| m.at.is_none_or(|at| at <= now_ms())));
}
