//! Driven against a fake MCP server (a POSIX shell script), never the real
//! binary: nothing here touches the screen.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ironclaw_host_api::ids::{CapabilityId, ExtensionId, InvocationId, TenantId, ThreadId, UserId};
use ironclaw_host_api::resource::ResourceScope;
use ironclaw_mcp::{McpClient, McpClientRequest};
use serde_json::json;

use ironclaw_product_contracts::computer_use::{
    ComputerUseControlAction, ComputerUseEngineBinding, ComputerUseSession, ComputerUseSessions,
};

use crate::engine::{Engine, EnginePlatform};
use crate::test_package::{GUIDE, write_package};
use crate::{
    ComputerUse, ComputerUseConfig, ComputerUseOutcome, RefusalCode, SessionState, StopSource,
};

/// Logs every line it reads to `$1`, and its environment to `$1.env`. `press_key` never answers, `set_value`
/// answers with a JSON-RPC error, every other call with a tree header and a
/// screenshot (after a stray non-JSON line and a notification).
const FAKE_SERVER: &str = r#"log="$1"
env > "$log.env"
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$log"
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"initialize"'*) printf '{"jsonrpc":"2.0","id":%s,"result":{"capabilities":{},"instructions":"fake"}}\n' "$id" ;;
    *'"name":"press_key"'*) sleep 5 ;;
    *'"name":"set_value"'*) printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32602,"message":"no such element"}}\n' "$id" ;;
    *'"method":"tools/call"'*) printf 'not json\n{"jsonrpc":"2.0","method":"notifications/progress"}\n{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"App=com.apple.calculator (pid 42)\\nWindow: \\"Calculator\\", App: Calculator.\\n0 standard window"},{"type":"image","mimeType":"image/png","data":"iVBORw0KGgo="}]}}\n' "$id" ;;
  esac
done
"#;

struct Fake {
    _dir: tempfile::TempDir,
    log: PathBuf,
    computer_use: Arc<ComputerUse>,
}

/// A package of the fake engine (`dialect` as its manifest says) in `dir`.
fn fake_engine(dir: &Path, engine: &str, dialect: &str, log: &Path) -> Engine {
    let root = dir.join(engine);
    write_package(
        &root,
        engine,
        dialect,
        FAKE_SERVER,
        &[&log.display().to_string()],
    );
    Engine::load(&root, None, EnginePlatform::current().unwrap()).unwrap()
}

fn fake(tune: impl FnOnce(&mut ComputerUseConfig)) -> Fake {
    fake_speaking("open_computer_use", tune)
}

fn fake_speaking(dialect: &str, tune: impl FnOnce(&mut ComputerUseConfig)) -> Fake {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("calls.log");
    let engine = fake_engine(dir.path(), "fake", dialect, &log);
    let mut config = ComputerUseConfig {
        stop_hold: Duration::from_millis(300),
        call_timeout: Duration::from_secs(5),
        zlo_home: Some(dir.path().to_path_buf()),
        trace_path: Some(dir.path().join("trace.jsonl")),
        ..ComputerUseConfig::default()
    };
    tune(&mut config);
    Fake {
        _dir: dir,
        log,
        computer_use: Arc::new(ComputerUse::from_engine(config, engine)),
    }
}

/// A call bound to `engine`, whatever build of it.
fn bound(engine: &str) -> ComputerUseEngineBinding {
    ComputerUseEngineBinding {
        engine: engine.to_string(),
        generation: None,
    }
}

fn starts(log: &Path) -> usize {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .matches("\"method\":\"initialize\"")
        .count()
}

fn key(user: &str) -> ComputerUseSession {
    ComputerUseSession {
        tenant_id: TenantId::new("tenant-cu").unwrap(),
        user_id: UserId::new(user).unwrap(),
        thread_id: ThreadId::new("thread-cu").unwrap(),
    }
}

async fn click(computer_use: &ComputerUse, key: &ComputerUseSession) -> ComputerUseOutcome {
    computer_use
        .call(
            key,
            "click",
            json!({"app": "Calculator", "element_index": "0"}),
            64 * 1024,
        )
        .await
}

/// Regression: a model re-read the same Outlook tree 8 times without acting.
/// A repeat read now says nothing changed; an action makes the next read fresh.
#[tokio::test]
async fn an_unchanged_state_read_says_so_instead_of_repeating_the_tree() {
    let fake = fake(|_| {});
    let cu = &fake.computer_use;
    let alice = key("alice");
    let read = || {
        cu.call(
            &alice,
            "get_app_state",
            json!({"app": "Calculator"}),
            64 * 1024,
        )
    };
    let text = |outcome: ComputerUseOutcome| match outcome {
        ComputerUseOutcome::Completed { text, .. } => text,
        _ => panic!("call did not complete"),
    };

    assert!(text(read().await).contains("0 standard window"));
    assert!(text(read().await).starts_with("(no accessibility tree changes"));
    click(cu, &alice).await;
    assert!(text(read().await).contains("0 standard window"));
}

#[tokio::test]
async fn a_call_returns_the_tree_keeps_the_frame_and_reuses_the_process() {
    let fake = fake(|_| {});
    let cu = &fake.computer_use;
    let alice = key("alice");

    let ComputerUseOutcome::Completed {
        text,
        is_error,
        frame_seq,
    } = click(cu, &alice).await
    else {
        panic!("click did not complete");
    };
    assert!(!is_error);
    assert!(text.contains("0 standard window"));
    // Screenshot numbers rise across the process (never reused by another
    // session), so only their order matters here.
    let first = frame_seq.expect("a frame");

    let status = cu.status(&alice);
    assert_eq!(status.state, SessionState::Idle);
    assert!(status.process_running);
    assert_eq!(status.app.as_deref(), Some("com.apple.calculator"));
    assert_eq!(status.window.as_deref(), Some("Calculator"));
    let frame = cu.latest_frame(&alice, None).expect("frame kept");
    assert_eq!((frame.seq, frame.data.as_str()), (first, "iVBORw0KGgo="));
    assert!(
        cu.latest_frame(&alice, Some(first)).is_none(),
        "nothing newer"
    );

    // The model gets each result's own screenshot, the newest MODEL_FRAMES.
    cu.bind_result_frame(&alice, first, "result:1");
    assert_eq!(
        cu.result_frame(&alice, "result:1").map(|f| f.seq),
        Some(first)
    );
    for n in 2..=crate::session::MODEL_FRAMES as u64 + 1 {
        let ComputerUseOutcome::Completed { frame_seq, .. } = click(cu, &alice).await else {
            panic!("click did not complete");
        };
        let seq = frame_seq.expect("a frame per click");
        cu.bind_result_frame(&alice, seq, &format!("result:{n}"));
    }
    assert!(
        cu.result_frame(&alice, "result:1").is_none(),
        "oldest dropped"
    );
    assert!(cu.result_frame(&alice, "result:2").is_some());

    // A server-side error leaves the process (and its element indices) alive.
    let rejected = cu
        .call(&alice, "set_value", json!({"app": "Calculator"}), 1024)
        .await;
    assert_eq!(
        rejected.to_json(),
        json!({"ok": false, "code": "action_failed", "error": "no such element"})
    );
    assert!(matches!(
        click(cu, &alice).await,
        ComputerUseOutcome::Completed {
            frame_seq: Some(seq),
            ..
        } if seq > first
    ));
    assert_eq!(starts(&fake.log), 1, "one process for the whole session");

    // Another user on the same thread id has a separate, empty session.
    assert_eq!(cu.status(&key("bob")).state, SessionState::None);
    assert!(cu.latest_frame(&key("bob"), None).is_none());

    cu.turn_ended(&alice.tenant_id, &alice.thread_id).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let log = std::fs::read_to_string(&fake.log).unwrap();
    assert!(log.contains("notifications/turn-ended"));
    assert_eq!(
        cu.call(&alice, "no_such_tool", json!({}), 1024).await,
        ComputerUseOutcome::Refused(RefusalCode::UnknownTool)
    );
}

#[tokio::test]
async fn stop_aborts_the_call_in_flight_kills_the_process_and_holds() {
    let fake = fake(|_| {});
    let cu = Arc::clone(&fake.computer_use);
    let alice = key("alice");
    let running = {
        let cu = Arc::clone(&cu);
        let alice = alice.clone();
        tokio::spawn(async move {
            cu.call(
                &alice,
                "press_key",
                json!({"app": "Calculator", "key": "Return"}),
                1024,
            )
            .await
        })
    };
    for _ in 0..100 {
        if cu.status(&alice).state == SessionState::Running && starts(&fake.log) == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(cu.status(&alice).state, SessionState::Running);

    let stopped = cu.stop(&alice).await;
    assert_eq!(stopped.state, SessionState::Stopped);
    let outcome = tokio::time::timeout(Duration::from_secs(2), running)
        .await
        .expect("Stop ends the call promptly")
        .unwrap();
    assert_eq!(
        outcome,
        ComputerUseOutcome::Refused(RefusalCode::CancelledInFlight)
    );
    assert_eq!(outcome.to_json()["code"], "cancelled");
    assert!(
        outcome.to_json()["error"]
            .as_str()
            .unwrap()
            .contains("Whether it took effect is unknown")
    );
    assert!(!cu.status(&alice).process_running, "process killed");
    assert_eq!(
        click(&cu, &alice).await,
        ComputerUseOutcome::Refused(RefusalCode::Cancelled {
            by: StopSource::Viewer,
            hold_secs: 1
        }),
        "new actions are refused during the hold"
    );

    tokio::time::sleep(Duration::from_millis(350)).await;
    assert!(matches!(
        click(&cu, &alice).await,
        ComputerUseOutcome::Completed { .. }
    ));
    assert_eq!(starts(&fake.log), 2, "a fresh process after Stop");

    // The thread's own Stop ends an idle session too.
    cu.stop_thread(&alice.tenant_id, &alice.thread_id).await;
    assert!(!cu.status(&alice).process_running);
}

#[tokio::test]
async fn take_over_refuses_actions_until_hand_back() {
    let fake = fake(|_| {});
    let cu = &fake.computer_use;
    let alice = key("alice");
    assert_eq!(cu.take_over(&alice).unwrap().state, SessionState::TakenOver);
    let refused = click(cu, &alice).await;
    assert_eq!(
        refused,
        ComputerUseOutcome::Refused(RefusalCode::HumanHasControl)
    );
    assert_eq!(refused.to_json()["code"], "human_has_control");
    assert_eq!(
        starts(&fake.log),
        0,
        "nothing started while the user holds the desktop"
    );

    assert_eq!(cu.hand_back(&alice).state, SessionState::Idle);
    assert!(matches!(
        click(cu, &alice).await,
        ComputerUseOutcome::Completed { .. }
    ));
}

#[tokio::test]
async fn a_timeout_kills_the_process_and_sessions_are_bounded() {
    let fake = fake(|config| {
        config.call_timeout = Duration::from_millis(300);
        config.max_sessions = 1;
    });
    let cu = &fake.computer_use;
    let alice = key("alice");
    assert_eq!(
        cu.call(
            &alice,
            "press_key",
            json!({"app": "Calculator", "key": "a"}),
            1024
        )
        .await,
        ComputerUseOutcome::Refused(RefusalCode::Timeout)
    );
    assert!(matches!(
        click(cu, &alice).await,
        ComputerUseOutcome::Completed { .. }
    ));
    assert_eq!(starts(&fake.log), 2, "the wedged process was replaced");
    assert_eq!(
        click(cu, &key("bob")).await,
        ComputerUseOutcome::Refused(RefusalCode::Busy)
    );
    cu.shutdown().await;
    assert_eq!(cu.status(&alice).state, SessionState::None);
}

#[tokio::test]
async fn the_mcp_client_seam_needs_a_thread_and_a_known_capability() {
    let fake = fake(|_| {});
    let mut scope =
        ResourceScope::local_default(UserId::new("alice").unwrap(), InvocationId::new()).unwrap();
    let request = |scope: ResourceScope, capability: &str| McpClientRequest {
        provider: ExtensionId::new("computer_use").unwrap(),
        capability_id: CapabilityId::new(capability).unwrap(),
        tool_name: None,
        scope,
        transport: crate::COMPUTER_USE_TRANSPORT.to_string(),
        command: Some("/bin/false".to_string()),
        args: Vec::new(),
        url: None,
        input: json!({"app": "Calculator"}),
        max_output_bytes: 64 * 1024,
    };
    let client: &dyn McpClient = fake.computer_use.as_ref();
    let no_thread = client
        .call_tool(request(scope.clone(), "computer_use.click"))
        .await
        .unwrap_err();
    assert_eq!(no_thread.stable_reason(), "computer_use_requires_thread");

    scope.thread_id = Some(ThreadId::new("thread-cu").unwrap());
    let unknown = client
        .call_tool(request(scope.clone(), "computer_use.format_disk"))
        .await
        .unwrap_err();
    assert_eq!(unknown.stable_reason(), "computer_use_unknown_tool");

    // A capability id naming another engine (approved for it) is refused
    // model-visibly; one naming this engine runs.
    let elsewhere = client
        .call_tool(request(scope.clone(), "computer_use.cua-driver.click"))
        .await
        .unwrap();
    assert_eq!(elsewhere.output["code"], "engine_changed");
    let named = client
        .call_tool(request(scope.clone(), "computer_use.fake.click"))
        .await
        .unwrap();
    assert_eq!(named.output["ok"], true);

    // The request's command is ignored: the host-configured binary runs.
    let output = client
        .call_tool(request(scope, "computer_use.click"))
        .await
        .unwrap();
    assert_eq!(output.output["ok"], true);
    assert!(
        output.output["result"]
            .as_str()
            .unwrap()
            .contains("0 standard window")
    );
    assert!(
        output.output.get("screenshot_frame").is_none(),
        "screenshots stay host-side"
    );
}

#[test]
fn the_engine_source_follows_the_bundle_the_override_and_fails_closed() {
    use crate::config::{EngineSource, engine_source};
    let env = |pairs: Vec<(&'static str, String)>| {
        move |name: &str| {
            pairs
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| value.clone())
        }
    };
    let platform = EnginePlatform::current();
    let dir = tempfile::tempdir().unwrap();
    let package = dir.path().join("pkg");
    write_package(&package, "fake", "generic", "exit 0", &[]);
    let source =
        |pairs, bundled: Option<PathBuf>| engine_source(env(pairs), bundled, None, platform);

    assert!(matches!(
        source(vec![], None).unwrap(),
        EngineSource::Plugin
    ));
    assert!(matches!(
        source(vec![], Some(package.clone())).unwrap(),
        EngineSource::BuiltIn(_)
    ));
    assert!(matches!(
        source(
            vec![("COMPUTER_USE_ENABLED", "false".into())],
            Some(package.clone())
        )
        .unwrap(),
        EngineSource::TurnedOff
    ));
    // `true` without an engine waits for the plugin.
    assert!(matches!(
        source(vec![("COMPUTER_USE_ENABLED", "true".into())], None).unwrap(),
        EngineSource::Plugin
    ));
    assert!(source(vec![("COMPUTER_USE_ENABLED", "maybe".into())], None).is_err());
    // The old binary override is ignored: an upgraded install that still
    // sets it starts, and takes its engine from the plugin.
    assert!(matches!(
        source(vec![("COMPUTER_USE_BINARY", "/bin/sh".into())], None).unwrap(),
        EngineSource::Plugin
    ));
    let named = source(
        vec![("COMPUTER_USE_ENGINE_DIR", package.display().to_string())],
        None,
    )
    .unwrap();
    assert!(matches!(named, EngineSource::BuiltIn(engine) if engine.id().as_str() == "fake"));
    for bad in ["relative/pkg".to_string(), dir.path().display().to_string()] {
        assert!(
            source(vec![("COMPUTER_USE_ENGINE_DIR", bad.clone())], None).is_err(),
            "{bad}"
        );
    }
    // A broken bundle is logged and left: the plugin still works.
    assert!(matches!(
        source(vec![], Some(dir.path().to_path_buf())).unwrap(),
        EngineSource::Plugin
    ));

    let on =
        ComputerUseConfig::from_lookup(env(vec![("COMPUTER_USE_CALL_TIMEOUT_SECS", "30".into())]))
            .unwrap();
    assert_eq!(on.call_timeout, Duration::from_secs(30));
    assert!(
        ComputerUseConfig::from_lookup(env(vec![("COMPUTER_USE_LIVE_PREVIEW", "x".into())]))
            .is_err()
    );
}

#[tokio::test]
async fn the_product_port_drives_controls_and_the_session_view() {
    let fake = fake(|_| {});
    let port: &dyn ComputerUseSessions = fake.computer_use.as_ref();
    let alice = key("alice");
    let mut scope =
        ResourceScope::local_default(alice.user_id.clone(), InvocationId::new()).unwrap();
    scope.tenant_id = alice.tenant_id.clone();
    scope.thread_id = Some(alice.thread_id.clone());

    let taken = port
        .control(&alice, ComputerUseControlAction::TakeOver, Some("viewer-1"))
        .await;
    assert_eq!(taken["session"]["state"], "taken_over");
    let refused = port
        .call_tool(
            scope.clone(),
            Some(&bound("fake")),
            "click",
            json!({"app": "Calculator"}),
        )
        .await;
    assert_eq!(refused["code"], "human_has_control");
    port.control(&alice, ComputerUseControlAction::HandBack, None)
        .await;

    // Take over holds the desktop: another thread of the same user waits too.
    port.control(&alice, ComputerUseControlAction::TakeOver, Some("viewer-1"))
        .await;
    let mut other = scope.clone();
    other.thread_id = Some(ThreadId::new("thread-other").unwrap());
    let refused = port
        .call_tool(
            other,
            Some(&bound("fake")),
            "click",
            json!({"app": "Calculator"}),
        )
        .await;
    assert_eq!(refused["code"], "human_has_control");
    port.control(&alice, ComputerUseControlAction::HandBack, None)
        .await;

    // Approved for another engine: refused, never run on this one.
    let elsewhere = port
        .call_tool(
            scope.clone(),
            Some(&bound("cua-driver")),
            "click",
            json!({"app": "Calculator"}),
        )
        .await;
    assert_eq!(elsewhere["code"], "engine_changed");
    let done = port
        .call_tool(
            scope,
            Some(&bound("fake")),
            "click",
            json!({"app": "Calculator"}),
        )
        .await;
    assert_eq!(done["ok"], true);

    // The live view: the session, its label and the outcome, for this user only.
    let state = port.viewer_state(&alice.tenant_id, &alice.user_id, Some("viewer-1"));
    let session = state["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["thread_id"] == "thread-cu")
        .expect("the session is listed");
    assert_eq!(session["label"], "Clicking in Calculator");
    assert_eq!(session["status"], "ok");
    assert_eq!(session["inflight"], 0);
    assert_eq!(session["human_has_control"], false);
    let bob = key("bob");
    assert!(
        port.viewer_state(&bob.tenant_id, &bob.user_id, None)["sessions"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    // Trace: tool, ok and code, never arguments.
    let trace = std::fs::read_to_string(fake._dir.path().join("trace.jsonl")).unwrap();
    assert!(trace.contains("\"code\":\"human_has_control\""));
    assert!(trace.lines().last().unwrap().contains("\"ok\":true"));
    assert!(!trace.contains("Calculator"), "no arguments in the trace");

    let view = port.session_view(&alice, None);
    assert_eq!(view["session"]["state"], "idle");
    let seq = view["frame"]["seq"].as_u64().expect("a frame");
    assert_eq!(view["frame"]["mimeType"], "image/png");
    assert!(port.session_view(&alice, Some(seq))["frame"].is_null());

    port.thread_stopped(&alice.tenant_id, &alice.thread_id)
        .await;
    let stopped = port.session_view(&alice, Some(seq));
    assert_eq!(stopped["session"]["state"], "stopped");
    assert_eq!(stopped["session"]["processRunning"], false);
}

/// The engine's guide reaches the agent once per session, with its first
/// result: threads that never use computer use never pay for it.
#[tokio::test]
async fn the_guide_comes_once_with_a_sessions_first_result() {
    let fake = fake(|_| {});
    let cu = &fake.computer_use;
    let text = |outcome: ComputerUseOutcome| match outcome {
        ComputerUseOutcome::Completed { text, .. } => text,
        other => panic!("call did not complete: {other:?}"),
    };
    let first = text(click(cu, &key("alice")).await);
    assert!(first.contains(GUIDE), "{first}");
    assert!(first.contains("0 standard window"));
    let second = text(click(cu, &key("alice")).await);
    assert!(!second.contains(GUIDE));
    // Another session gets its own copy.
    assert!(text(click(cu, &key("bob")).await).contains(GUIDE));
    assert!(cu.pointer().unwrap().contains("get_app_state"));

    // The package's variables and this session's cursor file reach the
    // engine; nothing else from the host does.
    let env = std::fs::read_to_string(format!("{}.env", fake.log.display())).unwrap();
    assert!(env.contains("FIXED_SWITCH=1"));
    assert!(env.contains("TEST_CURSOR_FILE="));
    assert!(!env.contains("CARGO_PKG_NAME"));
}

#[tokio::test]
async fn without_an_engine_calls_say_how_to_install_one() {
    let cu = ComputerUse::new(ComputerUseConfig::default());
    assert!(cu.tools().is_empty());
    assert!(cu.pointer().is_none());
    let outcome = click(&cu, &key("alice")).await;
    assert_eq!(
        outcome,
        ComputerUseOutcome::Refused(RefusalCode::NotInstalled)
    );
    assert!(
        outcome.to_json()["error"]
            .as_str()
            .unwrap()
            .contains("Settings")
    );
    // Nothing to watch: the viewer is off whatever the preview setting,
    // and there is nothing to take over.
    assert!(ComputerUseConfig::default().live_preview);
    let view = cu.viewer_state(&crate::live::desk(&key("alice")), None);
    assert_eq!(view["enabled"], false, "{view}");
    assert_eq!(
        view["attached"], false,
        "no engine, no per-thread settings: {view}"
    );
    let port: &dyn ComputerUseSessions = &cu;
    let taken = port
        .control(&key("alice"), ComputerUseControlAction::TakeOver, Some("v"))
        .await;
    assert_eq!(taken["ok"], false, "{taken}");
    assert_eq!(taken["enabled"], false);
    assert!(
        !cu.live.lease(&crate::live::desk(&key("alice"))).0,
        "no lease taken"
    );
}

/// A generic engine gets none of Open Computer Use's result handling: its
/// text passes as it is, and it is never sent Open Computer Use's
/// turn-ended notification.
#[tokio::test]
async fn a_generic_engine_gets_its_results_as_they_are() {
    let fake = fake_speaking("generic", |_| {});
    let cu = &fake.computer_use;
    let alice = key("alice");
    let read = || {
        cu.call(
            &alice,
            "get_app_state",
            json!({"app": "Calculator"}),
            64 * 1024,
        )
    };
    let text = |outcome: ComputerUseOutcome| match outcome {
        ComputerUseOutcome::Completed {
            text, frame_seq, ..
        } => {
            assert!(frame_seq.is_some(), "screenshots still become frames");
            text
        }
        other => panic!("call did not complete: {other:?}"),
    };
    read().await;
    assert!(
        text(read().await).contains("0 standard window"),
        "no unchanged-tree rewrite"
    );
    assert!(
        cu.status(&alice).app.is_none(),
        "no Open Computer Use header parsing"
    );
    // Its screenshots are the session's one window in the viewer.
    let view = cu.viewer_state(&crate::live::desk(&alice), None);
    let apps = view["sessions"][0]["apps"].as_array().unwrap();
    assert_eq!(apps.len(), 1, "{view}");
    let window = u32::try_from(apps[0]["window_id"].as_u64().unwrap()).unwrap();
    assert!(window >= crate::live::AGENT_VIEW_BASE);
    assert_eq!(apps[0]["app"], "Test fake");
    assert!(cu.live.snapshot_picture(&alice, window).is_some());
    cu.turn_ended(&alice.tenant_id, &alice.thread_id).await;
    let log = std::fs::read_to_string(&fake.log).unwrap();
    assert!(!log.contains("turn-ended"));
}

/// A host following the plugin's `current` under a private ZLO home, and
/// the home (kept alive with it).
fn plugin_host() -> (tempfile::TempDir, ComputerUse) {
    let home = tempfile::tempdir().unwrap();
    let config = ComputerUseConfig {
        call_timeout: Duration::from_secs(5),
        ..ComputerUseConfig::default()
    }
    .with_zlo_home(home.path().to_path_buf());
    let host = ComputerUse::new(config);
    (home, host)
}

/// Switching engines (here, as another backend does it: `current` moves)
/// retires the sessions of the old one at once, refuses that thread's next
/// call once (whatever it planned belonged to the old engine), and then runs
/// on the new engine; the old one is never started again. Removal leaves
/// nothing running.
#[tokio::test]
async fn a_switched_engine_retires_old_sessions_and_refuses_once() {
    use crate::test_package::{clear_current, install_on_disk};
    let alice = key("alice");
    let (home, host) = plugin_host();
    let log_a = home.path().join("a.log");
    let log_b = home.path().join("b.log");
    install_on_disk(
        home.path(),
        "first-r1-a",
        "first",
        "open_computer_use",
        FAKE_SERVER,
        &[&log_a.display().to_string()],
    );
    click(&host, &alice).await;
    assert_eq!(starts(&log_a), 1);
    let before = host.attached().unwrap();

    install_on_disk(
        home.path(),
        "second-r1-b",
        "second",
        "open_computer_use",
        FAKE_SERVER,
        &[&log_b.display().to_string()],
    );
    assert!(
        host.tools().iter().any(|tool| tool.name == "click"),
        "the next listing follows"
    );
    assert_eq!(host.attached().unwrap().id().as_str(), "second");
    assert_eq!(
        host.status(&alice).state,
        SessionState::None,
        "old session retired"
    );
    assert_eq!(
        click(&host, &alice).await,
        ComputerUseOutcome::Refused(RefusalCode::EngineChanged),
        "a call planned against the old engine never runs on the new one"
    );
    let outcome = click(&host, &alice).await;
    assert!(matches!(&outcome, ComputerUseOutcome::Completed { text, .. } if text.contains(GUIDE)));
    assert_eq!(starts(&log_b), 1);
    assert_eq!(starts(&log_a), 1, "the old engine is not started again");
    // Stop belongs to the thread, not the engine's session: pressed now, it
    // holds across the next switch and refuses the next engine's actions.
    host.stop(&alice).await;
    install_on_disk(
        home.path(),
        "first-r2-c",
        "first",
        "open_computer_use",
        FAKE_SERVER,
        &[&log_a.display().to_string()],
    );
    host.tools();
    assert_eq!(
        click(&host, &alice).await,
        ComputerUseOutcome::Refused(RefusalCode::EngineChanged)
    );
    assert_eq!(
        click(&host, &alice).await,
        ComputerUseOutcome::Refused(RefusalCode::Cancelled {
            by: StopSource::Viewer,
            hold_secs: 15
        }),
        "the Stop hold survived the switch"
    );
    install_on_disk(
        home.path(),
        "second-r1-b",
        "second",
        "open_computer_use",
        FAKE_SERVER,
        &[&log_b.display().to_string()],
    );
    host.tools();
    // A thread that never used the old engine (and was not stopped) is not
    // refused.
    assert!(matches!(
        click(&host, &bob_key()).await,
        ComputerUseOutcome::Completed { .. }
    ));
    // Its tools name the installed build. Through the product port (as the
    // native handler and the CLI bridge call it), a call bound to that
    // build runs; one bound to another build of the same engine (a CLI
    // shown the tools before an update) is refused.
    let tools = host.tools();
    assert!(
        tools
            .iter()
            .all(|tool| tool.generation.as_deref() == Some("second-r1-b"))
    );
    let bob = bob_key();
    let scope = ResourceScope {
        tenant_id: bob.tenant_id.clone(),
        user_id: bob.user_id.clone(),
        agent_id: None,
        project_id: None,
        mission_id: None,
        thread_id: Some(bob.thread_id.clone()),
        invocation_id: ironclaw_host_api::ids::InvocationId::new(),
    };
    let current = tools[0].binding().unwrap();
    let stale = ComputerUseEngineBinding {
        generation: Some("second-r0-old".into()),
        ..current.clone()
    };
    let port: &dyn ComputerUseSessions = &host;
    let input = json!({"app": "Calculator", "element_index": "0"});
    let ran = port
        .call_tool(scope.clone(), Some(&current), "click", input.clone())
        .await;
    assert_eq!(ran["ok"], true, "{ran}");
    let refused = port.call_tool(scope, Some(&stale), "click", input).await;
    assert_eq!(refused["code"], "engine_changed", "{refused}");
    // An unchanged `current` keeps the very same engine (no needless retire).
    host.tools();
    assert!(Arc::ptr_eq(
        &host.attached().unwrap(),
        &host.attached().unwrap()
    ));
    let same = host.attached().unwrap();
    host.pointer();
    assert!(Arc::ptr_eq(&same, &host.attached().unwrap()));
    drop(before);

    clear_current(home.path());
    assert_eq!(
        click(&host, &alice).await,
        ComputerUseOutcome::Refused(RefusalCode::NotInstalled)
    );
    assert!(host.attached().is_none());
    assert_eq!(
        host.status(&bob_key()).state,
        SessionState::None,
        "removal retires everything"
    );
}

fn bob_key() -> ComputerUseSession {
    ComputerUseSession {
        thread_id: ThreadId::new("thread-bob").unwrap(),
        ..key("bob")
    }
}

/// A call waiting on (or running in) a session whose engine is replaced is
/// aborted and never reaches the old engine again.
#[tokio::test]
async fn a_call_in_flight_when_the_engine_is_replaced_is_aborted() {
    use crate::test_package::install_on_disk;
    let alice = key("alice");
    let (home, host) = plugin_host();
    let host = Arc::new(host);
    let log_a = home.path().join("a.log");
    let log_b = home.path().join("b.log");
    install_on_disk(
        home.path(),
        "first-r1-a",
        "first",
        "open_computer_use",
        FAKE_SERVER,
        &[&log_a.display().to_string()],
    );
    // press_key never answers: the call stays in flight.
    let busy = {
        let host = Arc::clone(&host);
        let alice = alice.clone();
        tokio::spawn(async move {
            host.call(
                &alice,
                "press_key",
                json!({"app": "Calculator", "key": "a"}),
                4096,
            )
            .await
        })
    };
    // In flight for real: the engine has the request.
    for _ in 0..500 {
        let logged = std::fs::read_to_string(&log_a).unwrap_or_default();
        if logged.contains("\"name\":\"press_key\"") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    install_on_disk(
        home.path(),
        "second-r1-b",
        "second",
        "open_computer_use",
        FAKE_SERVER,
        &[&log_b.display().to_string()],
    );
    host.tools();
    let outcome = tokio::time::timeout(Duration::from_secs(3), busy)
        .await
        .expect("the call in flight ends promptly")
        .unwrap();
    // It was already dispatched: its outcome is unknown, never "did not run".
    assert_eq!(
        outcome,
        ComputerUseOutcome::Refused(RefusalCode::EngineChangedInFlight)
    );
    assert!(
        outcome.to_json()["error"]
            .as_str()
            .unwrap()
            .contains("unknown")
    );
    assert_eq!(starts(&log_a), 1);
    // The aborted call leaves the retired session's live view ended.
    let state =
        ComputerUseSessions::viewer_state(host.as_ref(), &alice.tenant_id, &alice.user_id, None);
    let view = state["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|session| session["thread_id"] == "thread-cu")
        .cloned()
        .expect("the session is listed");
    assert_eq!(view["ended"], true, "{view}");
    assert_eq!(view["inflight"], 0, "{view}");
}

/// Another backend sharing the ZLO home removes the engine while this one
/// is inside an action: the call in flight ends on its own (nothing here
/// reads the catalog or the status), and the engine is not started again.
#[tokio::test]
async fn a_removal_by_another_backend_ends_a_call_in_flight() {
    use crate::test_package::{clear_current, install_on_disk};
    let alice = key("alice");
    let (home, host) = plugin_host();
    let host = Arc::new(host);
    let log = home.path().join("a.log");
    install_on_disk(
        home.path(),
        "first-r1-a",
        "first",
        "open_computer_use",
        FAKE_SERVER,
        &[&log.display().to_string()],
    );
    let busy = {
        let host = Arc::clone(&host);
        let alice = alice.clone();
        tokio::spawn(async move {
            host.call(
                &alice,
                "press_key",
                json!({"app": "Calculator", "key": "a"}),
                4096,
            )
            .await
        })
    };
    for _ in 0..500 {
        let logged = std::fs::read_to_string(&log).unwrap_or_default();
        if logged.contains("\"name\":\"press_key\"") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // The other backend's removal, as it reaches this one: on disk only.
    clear_current(home.path());
    let outcome = tokio::time::timeout(Duration::from_secs(3), busy)
        .await
        .expect("the call in flight ends without anything here asking")
        .unwrap();
    assert_eq!(
        outcome,
        ComputerUseOutcome::Refused(RefusalCode::EngineChangedInFlight)
    );
    assert_eq!(starts(&log), 1);
}

/// Stop's exception for reads is Open Computer Use's: a generic engine's
/// tool of the same name is refused during the hold like any other.
#[tokio::test]
async fn the_stop_hold_exception_is_open_computer_use_only() {
    let fake = fake_speaking("generic", |config| {
        config.stop_hold = Duration::from_secs(60);
    });
    let cu = &fake.computer_use;
    let alice = key("alice");
    click(cu, &alice).await;
    cu.stop(&alice).await;
    assert_eq!(
        cu.call(&alice, "list_apps", json!({}), 4096).await,
        ComputerUseOutcome::Refused(RefusalCode::Cancelled {
            by: StopSource::Viewer,
            hold_secs: 60
        })
    );
}

#[test]
fn a_tree_diff_keeps_unchanged_labels_and_a_full_tree_replaces_them() {
    let mut target = crate::target::TargetState::default();
    let full = "App=com.apple.mail (pid 7)\nWindow: \"Inbox\", App: Mail.\n\t1 button Send ID: send\n\t2 text field To Help: who ID: to, Secondary Actions: Raise\n\t3 button Description: Reply, ID: r";
    assert!(target.absorb(full, None));
    assert_eq!(
        (
            target.bundle.as_str(),
            target.app.as_str(),
            target.title.as_str()
        ),
        ("com.apple.mail", "Mail", "Inbox")
    );
    assert_eq!(target.pid, Some(7));
    assert_eq!(target.elements["1"], "button Send");
    assert_eq!(target.elements["2"], "text field To");
    assert_eq!(target.elements["3"], "button Reply");
    assert!(target.same_app(Some(&json!("mail"))));
    assert!(target.same_app(Some(&json!("com.apple.mail"))));
    let diff = "App=com.apple.mail (pid 7)\n(tree diff: 1 changed)\n+ 2 text field Cc";
    assert!(target.absorb(diff, None));
    assert_eq!(target.elements["1"], "button Send", "unchanged line kept");
    assert_eq!(target.elements["2"], "text field Cc");
    assert!(!target.absorb("no header here", None));
    let png = [
        &b"\x89PNG\r\n\x1a\n"[..],
        &[0, 0, 0, 13],
        b"IHDR",
        &640u32.to_be_bytes(),
        &400u32.to_be_bytes(),
    ]
    .concat();
    assert_eq!(crate::target::png_size(&png), Some((640, 400)));
}

#[test]
fn viewer_labels_read_like_the_hermes_viewer() {
    use crate::live::describe;
    assert_eq!(
        describe(
            "click",
            &json!({"app": "Mail", "element_index": "4"}),
            Some("button Send")
        ),
        "Clicking \u{201c}button Send\u{201d}"
    );
    assert_eq!(
        describe(
            "click",
            &json!({"app": "Mail", "click_count": 2, "x": 1, "y": 2}),
            None
        ),
        "Double-clicking in Mail"
    );
    assert_eq!(
        describe(
            "click",
            &json!({"app": "Mail", "mouse_button": "right", "element_index": 9}),
            None
        ),
        "Right-clicking #9"
    );
    assert_eq!(
        describe("type_text", &json!({"text": "a".repeat(45)}), None),
        format!("Typing \u{201c}{}\u{2026}\u{201d}", "a".repeat(40))
    );
    assert_eq!(
        describe("press_key", &json!({"key": "super+c"}), None),
        "Pressing super+c"
    );
    assert_eq!(
        describe("get_app_state", &json!({}), None),
        "Looking at the app"
    );
    assert_eq!(
        describe("scroll", &json!({"element_index": "3"}), None),
        "Scrolling down #3"
    );
    assert_eq!(describe("select_text", &json!({}), None), "Select text");
}

#[test]
fn weak_model_arguments_are_repaired_against_the_tool_schema() {
    let catalog: serde_json::Value =
        serde_json::from_str(crate::test_package::OCU_CATALOG).unwrap();
    let schema = &catalog["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "get_app_state")
        .unwrap()["inputSchema"];
    // What GLM sent on 26.10.2026: the server rejected text_limit "500".
    let mut args = json!({
        "app": "Calculator",
        "include_ax": "true",
        "max_tree_depth": "64",
        "text_limit": "500",
        "window_title": "null",
        "window_id": 0,
    });
    crate::args::coerce(schema, &mut args);
    assert_eq!(
        args,
        json!({
            "app": "Calculator",
            "include_ax": true,
            "max_tree_depth": 64,
            "text_limit": 500,
        })
    );
    // Values the schema accepts pass unchanged, enum strings included.
    let mut ok = json!({"app": "Mail", "text_limit": "max", "window_title": "Inbox"});
    crate::args::coerce(schema, &mut ok);
    assert_eq!(
        ok,
        json!({"app": "Mail", "text_limit": "max", "window_title": "Inbox"})
    );
}

#[test]
fn the_lane_never_derives_the_zlo_home_from_the_environment() {
    // The resolved home (with the legacy-folder migration applied) comes from
    // composition; the lane's own config leaves it unset, so capture, cursor
    // files and the plugin stay off until it is passed in.
    let lookup = |name: &str| match name {
        "ZLO_HOME" => Some("/zlo-from-env".to_string()),
        "IRONCLAW_REBORN_HOME" => Some("/legacy-from-env".to_string()),
        "HOME" => Some("/home-from-env".to_string()),
        _ => None,
    };
    let config = ComputerUseConfig::from_lookup(lookup).unwrap();
    assert_eq!(config.zlo_home, None);
    assert_eq!(ComputerUseConfig::default().zlo_home, None);

    let passed = ComputerUseConfig::default().with_zlo_home(PathBuf::from("/resolved/zlo"));
    assert_eq!(passed.zlo_home.as_deref(), Some(Path::new("/resolved/zlo")));
}

/// An engine whose launcher left a helper running (a daemon it started):
/// Stop ends the whole process group, so nothing outlives the engine.
#[cfg(unix)]
#[tokio::test]
async fn stop_ends_helpers_the_engine_started() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("calls.log");
    let root = dir.path().join("helper-engine");
    let script = format!("sleep 300 &\necho $! > \"$1.helper\"\n{FAKE_SERVER}");
    write_package(
        &root,
        "helper",
        "generic",
        &script,
        &[&log.display().to_string()],
    );
    let engine = Engine::load(&root, None, EnginePlatform::current().unwrap()).unwrap();
    let cu = ComputerUse::from_engine(ComputerUseConfig::default(), engine);
    let alice = key("alice");
    click(&cu, &alice).await;
    let helper = std::fs::read_to_string(format!("{}.helper", log.display())).unwrap();
    let helper = helper.trim().to_string();
    let alive = |pid: &str| {
        std::process::Command::new("kill")
            .args(["-0", pid])
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap()
            .success()
    };
    assert!(alive(&helper), "the helper runs while the engine does");
    cu.stop(&alice).await;
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while alive(&helper) && std::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(!alive(&helper), "the helper went with the engine");
}

/// The thread's Stop holds even when it finds no session (between two
/// engines' sessions, say): the next call is refused for the hold time.
#[tokio::test]
async fn a_thread_stop_with_no_session_still_holds() {
    let fake = fake(|_| {});
    let cu = &fake.computer_use;
    let alice = key("alice");
    ComputerUseSessions::thread_stopped(cu.as_ref(), &alice.tenant_id, &alice.thread_id).await;
    assert_eq!(
        click(cu, &alice).await,
        ComputerUseOutcome::Refused(RefusalCode::Cancelled {
            by: StopSource::Thread,
            hold_secs: 1
        })
    );
    assert_eq!(
        click(cu, &key("bob")).await,
        ComputerUseOutcome::Refused(RefusalCode::Cancelled {
            by: StopSource::Thread,
            hold_secs: 1
        }),
        "the thread's own Stop holds everyone on it"
    );
}

/// A person's Stop button holds their own session only: someone else on
/// the same thread id (who may not even see that person's thread) runs on.
#[tokio::test]
async fn a_persons_stop_holds_only_their_own_session() {
    let fake = fake(|_| {});
    let cu = &fake.computer_use;
    let (alice, bob) = (key("alice"), key("bob"));
    cu.stop(&alice).await;
    assert_eq!(
        click(cu, &alice).await,
        ComputerUseOutcome::Refused(RefusalCode::Cancelled {
            by: StopSource::Viewer,
            hold_secs: 1
        })
    );
    assert!(matches!(
        click(cu, &bob).await,
        ComputerUseOutcome::Completed { .. }
    ));
}

/// A session retired before (or while) it wrote to the viewer: its late
/// writes land nowhere, and a newer session of the thread starts afresh.
#[test]
fn a_retired_sessions_late_view_writes_land_nowhere() {
    use crate::live::{Live, WindowTarget, desk};
    let live = Live::new(true);
    let alice = key("alice");
    let target = |window_id| WindowTarget {
        pid: 7,
        window_id,
        app: "Calculator",
        title: "Calc",
        bounds: Some((0.0, 0.0, 100.0, 100.0)),
        size: None,
    };
    let apps = |live: &Live| {
        live.snapshot(&desk(&alice), None, |_| false, |_| false)["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|session| session["apps"].as_array().unwrap().len())
            .collect::<Vec<_>>()
    };
    // Ended before it wrote anything: nothing is shown, and its write
    // still in flight is dropped (window geometry included).
    live.ended(&alice, 5);
    live.set_target(&alice, 5, target(11));
    assert!(apps(&live).is_empty());
    assert!(live.window_bounds(7, 11).is_none());
    // A newer session writes as usual.
    live.set_target(&alice, 6, target(12));
    assert_eq!(apps(&live), [1]);
    // Once it ends, its own late write changes nothing either.
    live.ended(&alice, 6);
    live.set_target(&alice, 6, target(13));
    assert_eq!(apps(&live), [1]);
    assert!(live.window_bounds(7, 13).is_none());
}

/// A backend serving several people (a hosted profile) never attaches an
/// engine, even one installed on disk: it would drive the host's desktop
/// as the backend's OS user for all of them.
#[test]
fn a_backend_serving_many_people_never_attaches_an_engine() {
    use crate::test_package::install_on_disk;
    let home = tempfile::tempdir().unwrap();
    install_on_disk(
        home.path(),
        "first-r1-a",
        "first",
        "open_computer_use",
        FAKE_SERVER,
        &[&home.path().join("a.log").display().to_string()],
    );
    let served = ComputerUse::for_host(Some(home.path().to_path_buf()), false).unwrap();
    assert!(served.turned_off());
    assert!(served.tools().is_empty());
    assert!(served.attached().is_none());
    let desktop = ComputerUse::for_host(Some(home.path().to_path_buf()), true).unwrap();
    assert_eq!(desktop.attached().unwrap().id().as_str(), "first");
}

#[path = "read_act_tests.rs"]
mod read_act;
