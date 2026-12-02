//! Read vs act, the per-thread read-only mode, Stop wording, warm start,
//! folded nested rows and the generic engine's cursor, through the lane's
//! own callers (the port and `ComputerUse::call`) against fake engines.

use super::*;

const ACTING: &str = "click";
/// Open Computer Use's catalog marks `query` read-only (`list_apps` too, but
/// Stop's hold has always let that one through for Open Computer Use).
const READING: &str = "query";

async fn run(cu: &ComputerUse, key: &ComputerUseSession, tool: &str) -> ComputerUseOutcome {
    cu.call(key, tool, json!({"app": "Calculator"}), 64 * 1024)
        .await
}

fn completed(outcome: &ComputerUseOutcome) -> bool {
    matches!(outcome, ComputerUseOutcome::Completed { .. })
}

async fn control(
    cu: &ComputerUse,
    key: &ComputerUseSession,
    action: ComputerUseControlAction,
) -> serde_json::Value {
    ComputerUseSessions::control(cu, key, action, None).await
}

/// A thread can be set read-only before its first computer-use call: no
/// session, no engine process, yet the control answers with the backend's
/// state, the session view and the viewer state (which lists the user's
/// read-only threads whether or not they have a session) show it, and the
/// first acting call is refused.
#[tokio::test]
async fn a_thread_is_read_only_before_its_first_call() {
    let fake = fake(|_| {});
    let cu = &fake.computer_use;
    let (alice, bob) = (key("alice"), key("bob"));
    let desk = crate::live::desk(&alice);
    let view = cu.viewer_state(&desk, None);
    assert_eq!(view["read_only_threads"], json!([]), "{view}");
    assert_eq!(view["attached"], true, "{view}");

    let answer = control(cu, &alice, ComputerUseControlAction::ReadOnlyOn).await;
    assert_eq!(answer["ok"], true, "{answer}");
    assert_eq!(answer["session"]["readOnly"], true, "{answer}");
    assert_eq!(answer["session"]["state"], "none", "no session was started");
    assert_eq!(starts(&fake.log), 0, "no engine process for a setting");
    assert_eq!(
        ComputerUseSessions::session_view(cu.as_ref(), &alice, None)["session"]["readOnly"],
        true
    );
    let view = cu.viewer_state(&desk, None);
    assert_eq!(view["sessions"], json!([]), "{view}");
    assert_eq!(
        view["read_only_threads"],
        json!([alice.thread_id.as_str()]),
        "{view}"
    );
    let bobs = cu.viewer_state(&crate::live::desk(&bob), None);
    assert_eq!(
        bobs["read_only_threads"],
        json!([]),
        "another user's: {bobs}"
    );
    assert_eq!(
        run(cu, &alice, ACTING).await,
        ComputerUseOutcome::Refused(RefusalCode::ReadOnly)
    );

    let off = control(cu, &alice, ComputerUseControlAction::ReadOnlyOff).await;
    assert_eq!(off["session"]["readOnly"], false, "{off}");
    let view = cu.viewer_state(&desk, None);
    assert_eq!(view["read_only_threads"], json!([]), "{view}");
}

/// A read-only thread refuses every acting tool (`read_only`, a message
/// saying what to do instead) and still runs reading ones; the setting is
/// the caller's own session only, shows in the session view and the viewer
/// state, and survives a new `ComputerUse` on the same ZLO home.
#[tokio::test]
async fn a_read_only_thread_refuses_acting_tools_and_keeps_it_across_a_restart() {
    let fake = fake(|_| {});
    let cu = &fake.computer_use;
    let (alice, bob) = (key("alice"), key("bob"));
    assert!(completed(&run(cu, &alice, ACTING).await));

    let answer = control(cu, &alice, ComputerUseControlAction::ReadOnlyOn).await;
    assert_eq!(answer["ok"], true, "{answer}");
    assert_eq!(answer["session"]["readOnly"], true, "{answer}");

    let refused = run(cu, &alice, ACTING).await;
    assert_eq!(refused, ComputerUseOutcome::Refused(RefusalCode::ReadOnly));
    let document = refused.to_json();
    assert_eq!(document["code"], "read_only");
    let message = document["error"].as_str().unwrap();
    assert!(message.contains("read-only"), "{message}");
    assert!(
        message.contains("which action you would have taken"),
        "{message}"
    );
    assert!(
        completed(&run(cu, &alice, READING).await),
        "reads still run"
    );
    // Asked ahead of an approval: the same refusal, so nobody is asked.
    let early = ComputerUseSessions::refusal_before_approval(cu.as_ref(), &alice, ACTING);
    assert_eq!(early, Some(document.clone()));
    assert_eq!(
        ComputerUseSessions::refusal_before_approval(cu.as_ref(), &alice, READING),
        None
    );
    assert_eq!(
        ComputerUseSessions::refusal_before_approval(cu.as_ref(), &bob, ACTING),
        None,
        "another user's session of the thread id"
    );

    // Bob's session of the same thread id is his own: not read-only, and
    // his control never touches Alice's.
    assert!(completed(&run(cu, &bob, ACTING).await));
    control(cu, &bob, ComputerUseControlAction::ReadOnlyOff).await;
    assert!(cu.read_only(&alice));

    assert_eq!(
        ComputerUseSessions::session_view(cu.as_ref(), &alice, None)["session"]["readOnly"],
        true
    );
    let view = cu.viewer_state(&crate::live::desk(&alice), None);
    assert_eq!(view["sessions"][0]["read_only"], true, "{view}");
    assert_eq!(
        view["read_only_threads"],
        json!([alice.thread_id.as_str()]),
        "{view}"
    );
    assert_eq!(view["read_only_everywhere"], false, "{view}");

    // A backend restart on the same home keeps it.
    let home = cu.config().zlo_home.clone().unwrap();
    let again = ComputerUse::from_engine(
        cu.config().clone(),
        fake_engine(&home, "fake-again", "open_computer_use", &fake.log),
    );
    assert!(again.read_only(&alice));
    assert!(!again.read_only(&bob));
    assert_eq!(
        run(&again, &alice, ACTING).await,
        ComputerUseOutcome::Refused(RefusalCode::ReadOnly)
    );
    let off = control(&again, &alice, ComputerUseControlAction::ReadOnlyOff).await;
    assert_eq!(off["session"]["readOnly"], false, "{off}");
    assert!(completed(&run(&again, &alice, ACTING).await));

    // Both still running on one home (two backends): each follows the
    // other's toggles without a restart, within the re-look interval.
    tokio::time::sleep(crate::read_only::RESTAT_EVERY).await;
    assert!(!cu.read_only(&alice), "turned off by the other backend");
    assert!(completed(&run(cu, &alice, ACTING).await));
    control(cu, &bob, ComputerUseControlAction::ReadOnlyOn).await;
    tokio::time::sleep(crate::read_only::RESTAT_EVERY).await;
    assert_eq!(
        run(&again, &bob, ACTING).await,
        ComputerUseOutcome::Refused(RefusalCode::ReadOnly),
        "turned on by the other backend"
    );
    again.shutdown().await;
}

/// Reading tools are refused by Stop and take over exactly like acting
/// ones; a read-only call never carries a file for the engine to write.
#[tokio::test]
async fn reading_tools_are_still_held_by_stop_and_take_over_and_write_no_file() {
    let fake = fake(|config| config.stop_hold = Duration::from_secs(60));
    let cu = &fake.computer_use;
    let alice = key("alice");
    cu.call(
        &alice,
        READING,
        json!({"screenshot_out_file": "evil.png", "out_file": "x", "keep": 1}),
        4096,
    )
    .await;
    let log = std::fs::read_to_string(&fake.log).unwrap();
    assert!(!log.contains("out_file"), "{log}");
    assert!(log.contains("\"keep\":1"), "{log}");

    cu.take_over(&alice);
    assert_eq!(
        run(cu, &alice, READING).await,
        ComputerUseOutcome::Refused(RefusalCode::HumanHasControl)
    );
    cu.hand_back(&alice);
    cu.stop(&alice).await;
    assert_eq!(
        run(cu, &alice, READING).await,
        ComputerUseOutcome::Refused(RefusalCode::Cancelled {
            by: StopSource::Viewer,
            hold_secs: 60
        })
    );
}

/// The Stop refusal says who stopped and for how long, keeping the stable
/// code `cancelled`.
#[tokio::test]
async fn the_stop_refusal_names_its_stop_and_the_hold() {
    let fake = fake(|config| config.stop_hold = Duration::from_secs(15));
    let cu = &fake.computer_use;
    let (alice, bob) = (key("alice"), key("bob"));
    cu.stop(&alice).await;
    let viewer = run(cu, &alice, ACTING).await.to_json();
    assert_eq!(viewer["code"], "cancelled");
    let text = viewer["error"].as_str().unwrap();
    assert!(text.contains("Stop in the computer-use viewer"), "{text}");
    assert!(text.contains("about 15 s"), "{text}");
    assert!(!text.contains("you pressed"), "{text}");

    ComputerUseSessions::thread_stopped(cu.as_ref(), &bob.tenant_id, &bob.thread_id).await;
    let thread = run(cu, &bob, ACTING).await.to_json();
    assert_eq!(thread["code"], "cancelled");
    let text = thread["error"].as_str().unwrap();
    assert!(text.contains("stopped this thread's run"), "{text}");
    assert!(text.contains("about 15 s"), "{text}");
    assert!(text.contains("Retry after that"), "{text}");
}

/// Wait until `log` shows `count` engine starts (the warm start runs in the
/// background).
async fn until_started(log: &Path, count: usize) {
    for _ in 0..100 {
        if starts(log) >= count {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// A warm start then the call: the engine starts once, ahead of the call,
/// and the call uses that process.
#[tokio::test]
async fn a_warm_start_then_a_call_starts_the_engine_exactly_once() {
    let fake = fake(|_| {});
    let cu = &fake.computer_use;
    let alice = key("alice");
    ComputerUseSessions::prewarm(cu.as_ref(), &alice, Some(ACTING));
    until_started(&fake.log, 1).await;
    assert_eq!(starts(&fake.log), 1, "started ahead of the call");
    assert!(cu.status(&alice).process_running);
    assert!(completed(&run(cu, &alice, ACTING).await));
    // A second warm start while it runs changes nothing.
    cu.prewarm(&alice, None);
    assert!(completed(&run(cu, &alice, READING).await));
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(starts(&fake.log), 1);

    // Racing: the call arrives while the warm start is still starting.
    let bob = key("bob");
    cu.prewarm(&bob, None);
    assert!(completed(&run(cu, &bob, ACTING).await));
    assert_eq!(starts(&fake.log), 2, "one process for Bob's session too");
}

/// A session warmed but never called gives its process and its session
/// slot back after the short warm limit; one that made a call keeps them
/// for the full idle timeout.
#[tokio::test]
async fn a_warmed_session_never_called_is_reaped_after_the_short_limit() {
    let fake = fake(|config| {
        config.max_sessions = 1;
        config.idle_reap = Duration::from_secs(60);
        config.warm_idle_reap = Duration::from_millis(200);
    });
    let cu = &fake.computer_use;
    let (alice, bob) = (key("alice"), key("bob"));
    cu.prewarm(&alice, Some(ACTING));
    until_started(&fake.log, 1).await;
    assert_eq!(
        run(cu, &bob, ACTING).await,
        ComputerUseOutcome::Refused(RefusalCode::Busy),
        "the warm session holds the only slot meanwhile"
    );
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(
        !cu.status(&alice).process_running,
        "its process ended on its own, before any other session opened"
    );
    assert!(
        completed(&run(cu, &bob, ACTING).await),
        "the unused warm session was reaped"
    );

    // Bob's session made a call: the full idle timeout holds.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        run(cu, &alice, ACTING).await,
        ComputerUseOutcome::Refused(RefusalCode::Busy)
    );
}

/// Warmed again before its limit ran out: the unused process is kept for a
/// full limit from that second warm start, and no longer (the wait after it
/// is the rest of the limit, not a whole new one).
///
/// Real time with wide margins (processes run, so the clock cannot be
/// paused): limit 3 s, warmed again at 1.5 s. Right, it ends at ~4.5 s; a
/// whole new limit after the first look would end it at ~6 s. It must still
/// run at 3.6 s (0.6 s past the first limit) and be gone by 5.4 s.
#[tokio::test]
async fn a_rewarmed_session_is_reaped_one_limit_after_its_last_warm_start() {
    const LIMIT: Duration = Duration::from_secs(3);
    let fake = fake(|config| {
        config.idle_reap = Duration::from_secs(60);
        config.warm_idle_reap = LIMIT;
    });
    let cu = &fake.computer_use;
    let alice = key("alice");
    let first = std::time::Instant::now();
    cu.prewarm(&alice, Some(ACTING));
    until_started(&fake.log, 1).await;
    tokio::time::sleep_until((first + Duration::from_millis(1500)).into()).await;
    cu.prewarm(&alice, Some(ACTING));
    tokio::time::sleep_until((first + Duration::from_millis(3600)).into()).await;
    assert!(
        cu.status(&alice).process_running,
        "the second warm start keeps it past the first limit"
    );
    let gone_by = first + Duration::from_millis(5400);
    while cu.status(&alice).process_running {
        assert!(
            std::time::Instant::now() < gone_by,
            "reaped one limit after the second warm start (~4.5 s), well before \
             a whole new limit after the first look (~6 s)"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// No warm start for a call that would be refused: none attached, Stop,
/// take over, an acting tool on a read-only thread, an unknown tool.
#[tokio::test]
async fn a_warm_start_never_runs_for_a_refused_call_or_without_an_engine() {
    let fake = fake(|config| config.stop_hold = Duration::from_secs(60));
    let cu = &fake.computer_use;
    let (alice, bob, carol, dave) = (key("alice"), key("bob"), key("carol"), key("dave"));
    cu.set_read_only(&alice, true).await.unwrap();
    cu.prewarm(&alice, Some(ACTING));
    cu.prewarm(&alice, Some("format_disk"));
    cu.stop(&bob).await;
    cu.prewarm(&bob, None);
    cu.take_over(&carol);
    cu.prewarm(&carol, None);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(starts(&fake.log), 0);
    // A reading tool on a read-only thread would run: that one warms.
    cu.prewarm(&alice, Some(READING));
    until_started(&fake.log, 1).await;
    assert_eq!(starts(&fake.log), 1);

    let (_home, host) = super::plugin_host();
    host.prewarm(&dave, None);
    assert!(!host.status(&dave).process_running);
    assert_eq!(host.status(&dave).state, SessionState::None);
}

/// A generic engine: `get_window_state` answers Outlook's 25 nested search
/// rows, `click` acts, and `get_agent_cursor_state` (read-only) answers a
/// position per engine session, as Cua Driver 0.70.6 does: the implicit
/// session's at (10, 20), session `calc`'s at (30, 40), any other labelled
/// session's as `null` (it never acted). Logs every line to `$1`.
const GENERIC_SERVER: &str = r#"log="$1"
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$log"
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"initialize"'*) printf '{"jsonrpc":"2.0","id":%s,"result":{"capabilities":{}}}\n' "$id" ;;
    *'"name":"get_window_state"'*)
      tree='- [0] AXWindow'
      i=1; pad=''
      while [ $i -le 25 ]; do pad="$pad  "; tree="$tree\\n$pad- [$i] AXTextField = \\\"Search\\\" (Search) [id=Search Bar actions=[confirm]]"; i=$((i+1)); done
      printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"%s"},{"type":"image","mimeType":"image/png","data":"iVBORw0KGgo="}]}}\n' "$id" "$tree" ;;
    *'"name":"get_agent_cursor_state"'*)
      case "$line" in
        *'"session":"calc"'*) printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"Agent cursor state for session '"'"'calc'"'"'."}],"structuredContent":{"badge":{"show_session_label":true},"enabled":true,"position":{"x":30.0,"y":40.0},"session":"calc","visual_state":{"frame":23,"modifiers":[],"phase":"loop","requested_action":"click","resolved_action":"click"}}}}\n' "$id" ;;
        *'"session":'*) printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"cursor"}],"structuredContent":{"enabled":true,"position":null,"session":"other"}}}\n' "$id" ;;
        *) printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"cursor"}],"structuredContent":{"enabled":true,"position":{"x":10,"y":20},"session":"mcp-1-2"}}}\n' "$id" ;;
      esac ;;
    *'"name":"get_desktop_state"'*) printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"desktop"},{"type":"image","mimeType":"image/png","data":"iVBORw0KGgo="}]}}\n' "$id" ;;
    *'"method":"tools/call"'*) printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"done"}]}}\n' "$id" ;;
  esac
done
"#;

fn generic_engine(dir: &Path, log: &Path) -> Engine {
    let root = dir.join("generic");
    write_package(
        &root,
        "generic",
        "generic",
        GENERIC_SERVER,
        &[&log.display().to_string()],
    );
    let schema = json!({"type": "object"});
    let read = json!({"readOnlyHint": true});
    let catalog = json!({"tools": [
        {"name": "get_window_state", "description": "d", "inputSchema": schema, "annotations": read},
        {"name": "get_desktop_state", "description": "d", "inputSchema": schema, "annotations": read},
        {"name": "get_agent_cursor_state", "description": "d", "inputSchema": schema, "annotations": read},
        {"name": "click", "description": "d", "inputSchema": schema, "annotations": {"destructiveHint": true}},
        {"name": "run_steps", "description": "d", "inputSchema": schema, "annotations": {"destructiveHint": true}},
    ]});
    std::fs::write(root.join("catalog.json"), catalog.to_string()).unwrap();
    Engine::load(&root, None, EnginePlatform::current().unwrap()).unwrap()
}

/// A generic engine's tree comes back with its nested identical rows
/// folded (the innermost keeps its index); after an acting call the engine
/// is asked once where its cursor is, and the viewer gets that pointer on
/// the session's picture (when the display's bounds are known here).
#[tokio::test]
async fn a_generic_engine_folds_nested_rows_and_reports_its_cursor_after_acting() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("generic.log");
    let config = ComputerUseConfig {
        call_timeout: Duration::from_secs(5),
        zlo_home: Some(dir.path().to_path_buf()),
        ..ComputerUseConfig::default()
    };
    let cu = ComputerUse::from_engine(config, generic_engine(dir.path(), &log));
    let alice = key("alice");
    let tree = match cu
        .call(&alice, "get_window_state", json!({}), 64 * 1024)
        .await
    {
        ComputerUseOutcome::Completed { text, .. } => text,
        other => panic!("{other:?}"),
    };
    assert!(
        tree.contains("… 23 identical nested rows folded …"),
        "{tree}"
    );
    assert!(tree.contains("[25] AXTextField"), "{tree}");
    assert!(!tree.contains("[12] AXTextField"), "{tree}");
    let cursor_queries = || {
        std::fs::read_to_string(&log)
            .unwrap()
            .matches("\"name\":\"get_agent_cursor_state\"")
            .count()
    };
    assert_eq!(cursor_queries(), 0, "a read asks nothing more");

    // The desktop picture sets the region the cursor is drawn on.
    cu.call(&alice, "get_desktop_state", json!({}), 4096).await;
    assert!(completed(
        &cu.call(&alice, "click", json!({"x": 10, "y": 20}), 4096)
            .await
    ));
    assert_eq!(cursor_queries(), 1, "asked once after acting");
    let pointer_at = |(x, y): (f64, f64), kind: &str, seq: u64| {
        let view = cu.viewer_state(&crate::live::desk(&alice), None);
        let pointer = view["sessions"][0]["pointer"].clone();
        if let Some((x0, y0, width, height)) = crate::windows::main_display_bounds() {
            assert_eq!(pointer["kind"], kind, "{view}");
            assert_eq!(pointer["seq"], seq, "{view}");
            let expect_x = ((x - x0) / width * 10_000.0).round() / 10_000.0;
            let expect_y = ((y - y0) / height * 10_000.0).round() / 10_000.0;
            assert_eq!(pointer["x"].as_f64(), Some(expect_x.clamp(0.0, 1.0)));
            assert_eq!(pointer["y"].as_f64(), Some(expect_y.clamp(0.0, 1.0)));
            let window = pointer["window_id"].as_u64().unwrap();
            assert!(
                window >= u64::from(crate::live::AGENT_VIEW_BASE),
                "drawn on the session's picture: {view}"
            );
        } else {
            assert!(pointer.is_null(), "no region known, no pointer: {view}");
        }
    };
    pointer_at((10.0, 20.0), "click", 1);

    // A call that names its engine session (the engine's guide asks for a
    // label on every call) gets that session's cursor, not the implicit
    // session's; a batch draws as its last step.
    let steps = json!({"session": "calc", "steps": [
        {"tool": "type_text", "args": {"text": "1"}},
        {"tool": "double_click", "args": {"x": 1, "y": 2}},
    ]});
    assert!(completed(&cu.call(&alice, "run_steps", steps, 4096).await));
    assert_eq!(cursor_queries(), 2);
    let log_text = std::fs::read_to_string(&log).unwrap();
    let query = log_text
        .lines()
        .rfind(|line| line.contains("\"name\":\"get_agent_cursor_state\""))
        .unwrap();
    assert!(
        query.contains(r#""arguments":{"session":"calc"}"#),
        "the cursor query names the call's session: {query}"
    );
    pointer_at((30.0, 40.0), "double_click", 2);
    cu.shutdown().await;
}

/// Fake generic engine that emits structured `effect` verdicts (`confirmed`,
/// `unverifiable`, `suspected_noop`) and echoes `get_window_state` args so
/// effect guidance, the unverified-retry guard, trace logging and
/// `include_screenshot` suppression are exercised through `ComputerUse::call`.
fn effect_engine(root: &std::path::Path, log: &std::path::Path) -> Engine {
    let dir = root.join("effect-engine");
    std::fs::create_dir_all(&dir).unwrap();
    let script = dir.join("server.sh");
    let body = format!(
        r#"#!/bin/sh
LOG={log:?}
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"initialize"'*)
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"protocolVersion":"2025-03-26","capabilities":{{"tools":{{}}}},"serverInfo":{{"name":"effect-test","version":"1"}}}}}}\n' "$id"
      ;;
    *'"method":"notifications/'*) ;;
    *'"method":"tools/call"'*)
      printf '%s\n' "$line" >> "$LOG"
      case "$line" in
        *'"name":"get_window_state"'*)
          printf '{{"jsonrpc":"2.0","id":%s,"result":{{"content":[{{"type":"text","text":"state ok"}}]}}}}\n' "$id"
          ;;
        *'"name":"scroll"'*)
          printf '{{"jsonrpc":"2.0","id":%s,"result":{{"content":[{{"type":"text","text":"Scrolled"}}],"structuredContent":{{"effect":"unverifiable","route":"synthetic_events","delivery":{{"mode":"background"}}}}}}}}\n' "$id"
          ;;
        *'"element_token":"s1:noop"'*)
          printf '{{"jsonrpc":"2.0","id":%s,"result":{{"content":[{{"type":"text","text":"Sent click"}}],"structuredContent":{{"effect":"suspected_noop","route":"accessibility","delivery":{{"mode":"background"}},"escalation":{{"target":"pixel","reason":"suspected_noop"}},"next_call":{{"tool":"click","arguments":{{"x":120,"y":80}}}}}}}}}}\n' "$id"
          ;;
        *'"element_token":"s1:unver"'*)
          printf '{{"jsonrpc":"2.0","id":%s,"result":{{"content":[{{"type":"text","text":"Sent, effect not verified"}}],"structuredContent":{{"effect":"unverifiable","route":"accessibility","delivery":{{"mode":"background"}},"escalation":{{"target":"pixel","reason":"effect_unconfirmed"}}}}}}}}\n' "$id"
          ;;
        *)
          printf '{{"jsonrpc":"2.0","id":%s,"result":{{"content":[{{"type":"text","text":"Clicked"}}],"structuredContent":{{"effect":"confirmed","route":"accessibility","delivery":{{"mode":"background"}}}}}}}}\n' "$id"
          ;;
      esac
      ;;
  esac
done
"#,
        log = log.display()
    );
    std::fs::write(&script, body).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let catalog = serde_json::json!({
        "tools": [
            {
                "name": "get_window_state",
                "description": "Read window state",
                "annotations": { "readOnlyHint": true },
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "include_screenshot": { "type": "boolean" }
                    }
                }
            },
            {
                "name": "click",
                "description": "Click a target",
                "annotations": { "readOnlyHint": false },
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "element_token": { "type": "string" },
                        "x": { "type": "integer" },
                        "y": { "type": "integer" }
                    }
                }
            },
            {
                "name": "scroll",
                "description": "Scroll a window",
                "annotations": { "readOnlyHint": false },
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "direction": { "type": "string" }
                    }
                }
            }
        ]
    });
    std::fs::write(dir.join("catalog.json"), catalog.to_string()).unwrap();
    std::fs::write(dir.join("guidance.md"), "Effect test guide.").unwrap();
    let manifest = serde_json::json!({
        "schema": "zlo.computer_use_engine.v1",
        "engine": "cua-driver",
        "name": "Effect Test",
        "version": "1.0.0",
        "platform": EnginePlatform::current().unwrap(),
        "launch": { "executable": "server.sh", "args": [], "env": {} },
        "catalog": "catalog.json",
        "guidance": "guidance.md",
        "pointer": "Use computer_use.",
        "result_dialect": "generic"
    });
    std::fs::write(dir.join("zlo-engine.json"), manifest.to_string()).unwrap();
    Engine::load(&dir, None, EnginePlatform::current().unwrap()).unwrap()
}

/// Structured verdicts append concrete next-step guidance for non-confirmed
/// calls, stay quiet for confirmed ones, log `effect` in the trace, arm the
/// unverified-retry guard against blind retries without an intervening read,
/// exempt repeatable navigation (`scroll`), and suppress screenshots for
/// non-vision reads on generic engines.
#[tokio::test]
async fn structured_effect_guidance_unverified_retry_guard_and_non_vision_reads() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("effect.log");
    let trace = dir.path().join("trace.jsonl");
    let config = ComputerUseConfig {
        call_timeout: Duration::from_secs(5),
        live_preview: false,
        trace_path: Some(trace.clone()),
        zlo_home: Some(dir.path().to_path_buf()),
        ..ComputerUseConfig::default()
    };
    let cu = ComputerUse::from_engine(config, effect_engine(dir.path(), &log));
    let alice = key("alice");

    // Non-vision read on a generic engine gets `include_screenshot: false`.
    assert!(completed(
        &cu.call(&alice, "get_window_state", json!({}), 4096).await
    ));
    let logged = std::fs::read_to_string(&log).unwrap();
    assert!(
        logged.contains(r#""include_screenshot":false"#),
        "generic engine read should default include_screenshot:false for non-vision models: {logged}"
    );

    // 1. Confirmed click stays clean (no guidance suffix) and can be repeated.
    let confirmed_args = json!({"x": 10, "y": 20});
    let text = match cu.call(&alice, "click", confirmed_args.clone(), 4096).await {
        ComputerUseOutcome::Completed { text, .. } => text,
        other => panic!("{other:?}"),
    };
    assert_eq!(text, "Clicked");
    assert!(completed(
        &cu.call(&alice, "click", confirmed_args, 4096).await
    ));

    // 2. suspected_noop appends concrete next_call with computer_use_ prefix.
    let noop_text = match cu
        .call(&alice, "click", json!({"element_token": "s1:noop"}), 4096)
        .await
    {
        ComputerUseOutcome::Completed { text, .. } => text,
        other => panic!("{other:?}"),
    };
    assert!(
        noop_text.contains("[effect: suspected_noop; route=accessibility; mode=background]"),
        "{noop_text}"
    );
    assert!(
        noop_text.contains("computer_use_click("),
        "next_call should use ZLO prefix: {noop_text}"
    );

    // 3. unverifiable appends observe-first guidance AND blocks blind identical retry.
    let unver_args = json!({"element_token": "s1:unver"});
    let unver_text = match cu.call(&alice, "click", unver_args.clone(), 4096).await {
        ComputerUseOutcome::Completed { text, .. } => text,
        other => panic!("{other:?}"),
    };
    assert!(
        unver_text.contains("[effect: unverifiable; route=accessibility; mode=background]"),
        "{unver_text}"
    );
    assert!(unver_text.contains("observe first"), "{unver_text}");

    let calls_before_retry = std::fs::read_to_string(&log).unwrap().lines().count();
    let refused = cu.call(&alice, "click", unver_args.clone(), 4096).await;
    assert_eq!(
        refused,
        ComputerUseOutcome::Refused(RefusalCode::UnverifiedRetry)
    );
    assert_eq!(refused.to_json()["code"], "unverified_retry");
    assert_eq!(
        std::fs::read_to_string(&log).unwrap().lines().count(),
        calls_before_retry,
        "blind retry must not reach the engine"
    );

    // Reading state clears the guard so retrying afterwards succeeds.
    assert!(completed(
        &cu.call(&alice, "get_window_state", json!({}), 4096).await
    ));
    assert!(completed(
        &cu.call(&alice, "click", unver_args.clone(), 4096).await
    ));

    // Escalating with different args (pixel click) is allowed without reading.
    assert!(completed(
        &cu.call(&alice, "click", json!({"x": 120, "y": 80}), 4096)
            .await
    ));

    // Repeatable navigation (`scroll`) is never blocked on repeated unverifiable calls.
    assert!(completed(
        &cu.call(&alice, "scroll", json!({"direction": "down"}), 4096)
            .await
    ));
    assert!(completed(
        &cu.call(&alice, "scroll", json!({"direction": "down"}), 4096)
            .await
    ));

    // Trace JSONL records `effect` and `unverified_retry`.
    let trace_text = std::fs::read_to_string(&trace).unwrap();
    assert!(
        trace_text.contains(r#""effect":"confirmed""#),
        "{trace_text}"
    );
    assert!(
        trace_text.contains(r#""effect":"suspected_noop""#),
        "{trace_text}"
    );
    assert!(
        trace_text.contains(r#""effect":"unverifiable""#),
        "{trace_text}"
    );
    assert!(
        trace_text.contains(r#""code":"unverified_retry""#),
        "{trace_text}"
    );

    cu.shutdown().await;
}
