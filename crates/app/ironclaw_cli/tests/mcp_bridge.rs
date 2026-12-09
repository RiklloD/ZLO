//! `zlo mcp` driven as a real binary against an in-process mock of
//! `POST /api/mcp`: the stdio bridge, its error answers, and `mcp status`.
//! (Mock listeners live here, not under `src/`: the CLI's sources may not
//! bind listeners — `reborn_product_api_crates_do_not_bind_http_ingress`.)

use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use serde_json::{Value, json};

const TOKEN_VAR: &str = "ZLO_MCP_TEST_TOKEN";

/// (method, authorization, session header) per call.
type Seen = Arc<Mutex<Vec<(String, Option<String>, Option<String>)>>>;

async fn mock_mcp(State(seen): State<Seen>, headers: HeaderMap, body: String) -> Response {
    let message: Value = serde_json::from_str(&body).expect("json body");
    let method = message["method"].as_str().unwrap_or("").to_owned();
    let header = |name: &str| {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned)
    };
    seen.lock().expect("lock").push((
        method.clone(),
        header("authorization"),
        header("mcp-session-id"),
    ));
    if header("authorization").as_deref() != Some("Bearer device-token") {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let Some(id) = message.get("id").cloned() else {
        return StatusCode::ACCEPTED.into_response();
    };
    let result = match method.as_str() {
        "initialize" => {
            let body = json!({"jsonrpc": "2.0", "id": id, "result": {
                "protocolVersion": "2025-06-18",
                "serverInfo": {"name": "zlo", "version": "test"},
                "capabilities": {"tools": {}}
            }});
            return ([("mcp-session-id", "sess-1")], axum::Json(body)).into_response();
        }
        "tools/list" => json!({"tools": [{"name": "t3_thread_list"}, {"name": "t3_delegate"}]}),
        "tools/call" => json!({"content": [{"type": "text",
            "text": format!("ran {}", message["params"]["name"])}]}),
        _ => json!({}),
    };
    // Pretty-printed on purpose: the bridge must re-emit one line.
    let text = serde_json::to_string_pretty(&json!({"jsonrpc": "2.0", "id": id, "result": result}))
        .expect("render");
    ([("content-type", "application/json")], text).into_response()
}

/// Start the mock on its own runtime thread; its origin and call log.
fn spawn_mock() -> (String, Seen) {
    let seen: Seen = Arc::default();
    let app = axum::Router::new()
        .route("/api/mcp", post(mock_mcp))
        .with_state(Arc::clone(&seen));
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    listener.set_nonblocking(true).expect("nonblocking");
    let origin = format!("http://{}", listener.local_addr().expect("addr"));
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        runtime.block_on(async move {
            let listener = tokio::net::TcpListener::from_std(listener).expect("listener");
            axum::serve(listener, app).await.expect("serve");
        });
    });
    (origin, seen)
}

fn dead_origin() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let origin = format!("http://{}", listener.local_addr().expect("addr"));
    drop(listener);
    origin
}

fn zlo(home: &std::path::Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_zlo"));
    command
        .env_clear()
        .env("IRONCLAW_DISABLE_OS_KEYCHAIN", "1")
        .env("HOME", home)
        .env("ZLO_HOME", home.join("zlo-home"))
        .env(TOKEN_VAR, "device-token");
    command
}

/// Feed `input` to `zlo mcp <args>`; its stdout lines as JSON, and stderr.
fn bridge(origin: &str, extra: &[&str], input: &str) -> (Vec<Value>, String) {
    let home = tempfile::tempdir().expect("home");
    let mut child = zlo(home.path())
        .args(["mcp", "--url", origin])
        .args(extra)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn zlo mcp");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(input.as_bytes())
        .expect("write stdin");
    let output = child.wait_with_output().expect("zlo mcp exits at EOF");
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(output.status.success(), "stderr: {stderr}");
    let mut values: Vec<Value> = String::from_utf8(output.stdout)
        .expect("utf8")
        .lines()
        .map(|line| serde_json::from_str(line).expect("each stdout line is one JSON message"))
        .collect();
    values.sort_by_key(|value| value["id"].as_i64().unwrap_or(i64::MAX));
    (values, stderr)
}

#[test]
fn bridge_round_trip_carries_session_and_skips_notifications() {
    let (origin, seen) = spawn_mock();
    let input = concat!(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        "\n\n",
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"t3_thread_list","arguments":{}}}"#,
        "\n",
    );
    let (values, _) = bridge(&origin, &["--token-env", TOKEN_VAR], input);
    assert_eq!(values.len(), 3, "notification adds no line: {values:?}");
    assert_eq!(values[0]["result"]["serverInfo"]["name"], "zlo");
    assert_eq!(values[1]["result"]["tools"][1]["name"], "t3_delegate");
    assert_eq!(
        values[2]["result"]["content"][0]["text"],
        "ran \"t3_thread_list\""
    );

    let seen = seen.lock().expect("lock");
    assert_eq!(seen.len(), 4, "{seen:?}");
    for (method, auth, session) in seen.iter() {
        assert_eq!(auth.as_deref(), Some("Bearer device-token"), "{method}");
        if method == "initialize" {
            assert_eq!(session, &None);
        } else {
            assert_eq!(session.as_deref(), Some("sess-1"), "{method}");
        }
    }
}

#[test]
fn unreachable_backend_answers_requests_with_jsonrpc_errors() {
    let input = concat!(
        r#"{"jsonrpc":"2.0","id":"a","method":"initialize","params":{}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        "\n",
        "not json\n",
    );
    let (values, stderr) = bridge(&dead_origin(), &["--token", "device-token"], input);
    assert_eq!(values.len(), 2, "{values:?}");
    let init = values.iter().find(|v| v["id"] == "a").expect("init error");
    assert_eq!(init["error"]["code"], -32000);
    let message = init["error"]["message"].as_str().expect("message");
    assert!(message.contains("zlo serve"), "{message}");
    let parse = values.iter().find(|v| v["id"].is_null()).expect("parse");
    assert_eq!(parse["error"]["code"], -32700);
    assert!(
        stderr.contains("zlo mcp:"),
        "diagnostics go to stderr: {stderr}"
    );
    assert!(!stderr.contains("device-token"), "token leaked: {stderr}");
}

#[test]
fn rejected_token_becomes_an_actionable_error_without_leaking_it() {
    let (origin, _) = spawn_mock();
    let input = format!("{}\n", r#"{"jsonrpc":"2.0","id":7,"method":"tools/list"}"#);
    let (values, stderr) = bridge(&origin, &["--token", "wrong-secret"], &input);
    assert_eq!(values.len(), 1);
    let message = values[0]["error"]["message"].as_str().expect("message");
    assert!(message.contains("rejected the token"), "{message}");
    assert!(!message.contains("wrong-secret") && !stderr.contains("wrong-secret"));
}

#[test]
fn non_loopback_url_without_a_token_is_refused_before_any_request() {
    let home = tempfile::tempdir().expect("home");
    let output = zlo(home.path())
        .args(["mcp", "--url", "https://box.example.ts.net"])
        .stdin(Stdio::null())
        .output()
        .expect("run");
    assert!(!output.status.success());
    assert!(output.stdout.is_empty(), "stdout stays protocol-only");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("--token-env"), "{stderr}");
}

#[test]
fn status_reports_tools_and_registrations() {
    let (origin, _) = spawn_mock();
    let home = tempfile::tempdir().expect("home");
    let claude = home.path().join("claude.json");
    let codex = home.path().join("codex.toml");
    std::fs::write(
        &claude,
        r#"{"mcpServers":{"zlo":{"type":"stdio","command":"/opt/zlo","args":["mcp"]}}}"#,
    )
    .expect("seed");
    let status = |origin: &str| {
        let output = zlo(home.path())
            .args([
                "mcp",
                "status",
                "--json",
                "--url",
                origin,
                "--token-env",
                TOKEN_VAR,
            ])
            .arg("--claude-config")
            .arg(&claude)
            .arg("--codex-config")
            .arg(&codex)
            .output()
            .expect("run");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice::<Value>(&output.stdout).expect("json report")
    };

    let report = status(&origin);
    assert_eq!(report["backend"]["reachable"], true);
    assert_eq!(report["backend"]["tool_count"], 2);
    assert_eq!(report["backend"]["tools"][1], "t3_delegate");
    assert_eq!(report["clients"][0]["client"], "claude");
    assert_eq!(report["clients"][0]["registered"], true);
    assert_eq!(report["clients"][0]["registration"]["command"], "/opt/zlo");
    assert_eq!(report["clients"][1]["registered"], false);

    let report = status(&dead_origin());
    assert_eq!(report["backend"]["reachable"], false);
    assert!(
        report["backend"]["error"]
            .as_str()
            .expect("error")
            .contains("zlo serve")
    );
}
