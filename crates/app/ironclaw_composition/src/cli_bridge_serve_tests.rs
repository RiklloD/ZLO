//! The loopback MCP route over its real router.

use super::*;
use axum::body::Body;
use ironclaw_cli_providers::bridge::{GateAnswer, LiveEvent, SESSION_TOKEN_TTL, SessionGrant};
use ironclaw_host_api::ids::{TenantId, ThreadId, UserId};
use ironclaw_orchestrator::model::{RuntimeId, ThreadRecord, ThreadScope};
use ironclaw_orchestrator::runtime::{
    CreateThread, CreatedThread, HistoryMessage, RuntimeCapabilities, RuntimeError, SteerHow,
    SteerOutcome, TurnAdmission, TurnInput, TurnRuntime,
};
use tower::ServiceExt;

async fn fixture(dir: &std::path::Path) -> (Arc<CliBridge>, Router, ThreadId) {
    let (bridge, router, thread, _) = parts(dir).await;
    (bridge, router, thread)
}

async fn parts(dir: &std::path::Path) -> (Arc<CliBridge>, Router, ThreadId, Arc<Engine>) {
    let db = Arc::new(
        libsql::Builder::new_local(dir.join("o.db"))
            .build()
            .await
            .unwrap(),
    );
    let runtime = Arc::new(ironclaw_libsql_runtime::LibSqlRuntime::new(db).unwrap());
    let engine = Engine::open_libsql(runtime, "ironclaw").await.unwrap();
    let thread = ThreadId::new("cli-thread").unwrap();
    let scope = ThreadScope {
        tenant_id: TenantId::new("t").unwrap(),
        user_id: UserId::new("u").unwrap(),
        agent_id: None,
        project_id: None,
    };
    engine.ensure_thread(&thread, &scope, None).await.unwrap();
    let bridge = CliBridge::new(std::time::Duration::from_secs(5));
    let mount = cli_bridge_route_mount(
        CliBridgeRouteState::new(Arc::clone(&bridge), Arc::clone(&engine)),
        SocketAddr::from(([127, 0, 0, 1], 4100)),
    )
    .unwrap();
    (bridge, mount.router, thread, engine)
}

async fn post(
    router: &Router,
    peer: [u8; 4],
    token: &str,
    body: serde_json::Value,
) -> (StatusCode, serde_json::Value) {
    let mut request = Request::post(CLI_BRIDGE_MCP_PATH)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    request
        .extensions_mut()
        .insert(ConnectInfo(SocketAddr::from((peer, 50000))));
    let response = router.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), MAX_BODY_BYTES)
        .await
        .unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or_default())
}

#[tokio::test]
async fn mcp_route_serves_tools_to_a_live_token_on_loopback_only() {
    let dir = tempfile::tempdir().unwrap();
    let (bridge, router, thread) = fixture(dir.path()).await;
    assert_eq!(
        bridge.mcp_url(),
        Some("http://127.0.0.1:4100/api/cli-bridge/mcp")
    );
    let token = bridge.mint_token(
        SessionGrant {
            thread_id: thread,
            run_id: "r".into(),
        },
        SESSION_TOKEN_TTL,
    );
    let list = serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"});

    let (status, body) = post(&router, [127, 0, 0, 1], &token, list.clone()).await;
    assert_eq!(status, StatusCode::OK);
    let tools = body["result"]["tools"].as_array().unwrap();
    let names: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
    assert_eq!(
        names,
        [
            "t3_capabilities",
            "t3_delegate",
            "t3_task",
            "t3_thread",
            "t3_queue",
            "t3_schedule",
            "t3_files",
            "t3_request_secret",
            "t3_environment_link",
            "zlo_script",
            "zlo_game",
        ],
        "an ordinary thread gets these, and none of Nova's mission_* tools"
    );
    // A call runs as the token's thread.
    let call = serde_json::json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
        "params": {"name": "t3_capabilities", "arguments": {}}});
    let (status, body) = post(&router, [127, 0, 0, 1], &token, call).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["result"]["isError"], false, "{body}");

    let (id, _) = token.split_once('.').unwrap();
    for bad in ["", "nope", &format!("{id}.wrong")] {
        let (status, _) = post(&router, [127, 0, 0, 1], bad, list.clone()).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "token {bad:?}");
    }
    let (status, _) = post(&router, [192, 168, 1, 7], &token, list.clone()).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    bridge.revoke_token(&token);
    let (status, _) = post(&router, [127, 0, 0, 1], &token, list).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

/// A runtime whose agents work in this folder, and never take a turn here.
struct Desk(std::path::PathBuf);

#[async_trait::async_trait]
impl TurnRuntime for Desk {
    fn id(&self) -> RuntimeId {
        RuntimeId::new("ironclaw").unwrap()
    }
    fn capabilities(&self) -> RuntimeCapabilities {
        RuntimeCapabilities::default()
    }
    fn default_work_dir(&self) -> Option<std::path::PathBuf> {
        Some(self.0.clone())
    }
    async fn create_thread(&self, _: CreateThread) -> Result<CreatedThread, RuntimeError> {
        unreachable!("nothing is delegated")
    }
    async fn start_turn(
        &self,
        _: &ThreadRecord,
        _: TurnInput,
    ) -> Result<TurnAdmission, RuntimeError> {
        unreachable!("no turn is started")
    }
    async fn steer(
        &self,
        _: &ThreadRecord,
        _: &str,
        _: SteerHow,
    ) -> Result<SteerOutcome, RuntimeError> {
        unreachable!("no turn is steered")
    }
    async fn cancel(&self, _: &ThreadRecord, _: &str) -> Result<(), RuntimeError> {
        Ok(())
    }
    async fn history(
        &self,
        _: &ThreadRecord,
        _: usize,
    ) -> Result<Vec<HistoryMessage>, RuntimeError> {
        Ok(Vec::new())
    }
}

/// A game's folder says what runs, and a CLI may let ZLO's own route through
/// without asking (Codex does): so the route asks. The person sees the command
/// whole, and what they decline never reaches the game.
#[tokio::test]
async fn acting_on_a_game_is_asked_about_on_the_route_with_the_command_it_runs() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("rats");
    std::fs::create_dir_all(folder.join("zlo")).unwrap();
    let manifest = serde_json::json!({"engine": "web", "launch":
        [{"name": "dev", "command": "touch ran; exit 3", "url": "http://127.0.0.1:{port}/"}]});
    std::fs::write(folder.join("zlo/game.json"), manifest.to_string()).unwrap();
    let (bridge, router, thread, engine) = parts(dir.path()).await;
    engine.register_runtime(Arc::new(Desk(folder.clone())));
    let games = Arc::new(ironclaw_game::Games::new(dir.path()));
    ironclaw_product_contracts::games::GameBridge::reachable_at(
        games.as_ref(),
        "http://127.0.0.1:4100".into(),
    );
    engine.set_game_bridge(games);
    bridge.turn_started(&thread, "r");
    let grant = SessionGrant {
        thread_id: thread.clone(),
        run_id: "r".into(),
    };
    let token = bridge.mint_token(grant, SESSION_TOKEN_TTL);
    let mut events = bridge.subscribe();
    let call = |arguments: serde_json::Value| {
        let (router, token) = (router.clone(), token.clone());
        let body = serde_json::json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
            "params": {"name": "zlo_game", "arguments": arguments}});
        tokio::spawn(async move {
            let (_, body) = post(&router, [127, 0, 0, 1], &token, body).await;
            let text = body["result"]["content"][0]["text"].as_str().unwrap();
            serde_json::from_str::<serde_json::Value>(text).unwrap()
        })
    };

    // Looking asks nobody.
    let list = call(serde_json::json!({"action": "list"})).await.unwrap();
    assert_eq!(list["games"], serde_json::json!([]), "{list}");
    assert!(events.try_recv().is_err(), "a look was asked about");

    let mut asked = async |arguments: serde_json::Value, allow: bool| {
        let answer = call(arguments);
        let (gate, body) = loop {
            if let LiveEvent::GateOpened { gate, .. } = events.recv().await.unwrap() {
                break (gate.gate_ref, gate.body.unwrap_or_default());
            }
        };
        let decision = if allow {
            GateAnswer::Approve
        } else {
            GateAnswer::Decline { feedback: None }
        };
        assert!(bridge.resolve_gate(&thread, &gate, decision));
        (answer.await.unwrap(), body)
    };
    let dir_name = folder.to_string_lossy().into_owned();
    let add = serde_json::json!({"action": "add", "dir": dir_name});
    let (added, _) = asked(add, true).await;
    assert_eq!(added["ok"], true, "{added}");
    // What runs is not known to whoever approves this, so nothing does.
    let (unnamed, _) = asked(serde_json::json!({"action": "play"}), true).await;
    assert_eq!(unnamed["error"], "confirm_launch", "{unnamed}");
    let named = serde_json::json!({"action": "play", "command": "touch ran; exit 3"});
    let (declined, body) = asked(named.clone(), false).await;
    assert_eq!(declined["error"], "not_approved", "{declined}");
    assert!(body.starts_with("touch ran; exit 3"), "{body}");
    assert!(!folder.join("ran").exists());
    let (ran, _) = asked(named, true).await;
    assert_eq!(ran["error"], "not_serving", "{ran}");
    assert!(folder.join("ran").exists());
}

/// The webhook route is mounted beside MCP: loopback only, and a key that
/// names no webhook schedule is a 404 (the engine decides the rest).
#[tokio::test]
async fn webhook_route_is_loopback_only_and_refuses_unknown_keys() {
    let dir = tempfile::tempdir().unwrap();
    let (_bridge, router, _thread) = fixture(dir.path()).await;
    for (peer, expected) in [
        ([192, 168, 1, 7], StatusCode::FORBIDDEN),
        ([127, 0, 0, 1], StatusCode::NOT_FOUND),
    ] {
        let mut request = Request::post(format!("{WEBHOOK_PATH_PREFIX}nope.token"))
            .body(Body::from("{}"))
            .unwrap();
        request
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::from((peer, 50000))));
        let response = router.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), expected, "peer {peer:?}");
    }
}

/// Asks the person, as `ask_user` does: it takes as long as they take.
struct Patient(Arc<tokio::sync::Notify>);

#[async_trait::async_trait]
impl ironclaw_cli_providers::bridge_tools::BridgeToolProvider for Patient {
    fn tools(&self) -> Vec<serde_json::Value> {
        vec![serde_json::json!({"name": "patient", "inputSchema": {"type": "object"}})]
    }
    fn handles(&self, name: &str) -> bool {
        name == "patient"
    }
    async fn call(
        &self,
        _thread: &ironclaw_orchestrator::model::ThreadRecord,
        _name: &str,
        _arguments: &serde_json::Value,
    ) -> serde_json::Value {
        self.0.notified().await;
        serde_json::json!({"content": [{"type": "text", "text": "The market"}], "isError": false})
    }
}

/// Claude Code drops a call that says nothing for a minute, and one on an open
/// stream that shows no progress for five: one that takes longer is answered
/// as a stream that says it is still at work.
#[tokio::test]
async fn an_answer_that_takes_long_is_streamed() {
    let dir = tempfile::tempdir().unwrap();
    let (bridge, _, thread, engine) = parts(dir.path()).await;
    let answered = Arc::new(tokio::sync::Notify::new());
    bridge.add_tool_provider(Arc::new(Patient(Arc::clone(&answered))));
    let mut state = CliBridgeRouteState::new(Arc::clone(&bridge), engine);
    state.plain_within = Duration::from_millis(30);
    let listener = SocketAddr::from(([127, 0, 0, 1], 4100));
    let router = cli_bridge_route_mount(state, listener).unwrap().router;
    let grant = SessionGrant {
        thread_id: thread,
        run_id: "r".into(),
    };
    let token = bridge.mint_token(grant, SESSION_TOKEN_TTL);
    let request = |accept: &str| {
        let call = serde_json::json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call",
            "params": {"name": "patient", "arguments": {}}});
        let mut request = Request::post(CLI_BRIDGE_MCP_PATH)
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::ACCEPT, accept)
            .body(Body::from(call.to_string()))
            .unwrap();
        let peer = SocketAddr::from(([127, 0, 0, 1], 50000));
        request.extensions_mut().insert(ConnectInfo(peer));
        request
    };
    let read = |response: Response| async move {
        let kind = response.headers()[header::CONTENT_TYPE].to_str().unwrap();
        let kind = kind.to_string();
        let body = axum::body::to_bytes(response.into_body(), MAX_BODY_BYTES);
        (
            kind,
            String::from_utf8(body.await.unwrap().to_vec()).unwrap(),
        )
    };

    let streams = request("application/json, text/event-stream");
    let response = router.clone().oneshot(streams).await.unwrap();
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "it began before the answer"
    );
    answered.notify_one();
    let (kind, body) = read(response).await;
    assert_eq!(kind, "text/event-stream");
    let data = body.lines().find_map(|l| l.strip_prefix("data: ")).unwrap();
    let reply: serde_json::Value = serde_json::from_str(data).unwrap();
    assert_eq!(reply["id"], 7);
    assert_eq!(reply["result"]["content"][0]["text"], "The market");

    let sign = |token: Option<&serde_json::Value>| {
        let event = sign_of_life(token, 3).unwrap();
        format!("{event:?}")
    };
    let named = serde_json::json!(2);
    let progress = sign(Some(&named));
    assert!(progress.contains("notifications/progress") && progress.contains("progressToken"));
    assert!(!sign(None).contains("notifications/progress"));

    // One that reads no streams waits for a plain answer.
    answered.notify_one();
    let plain = request("application/json");
    let (kind, body) = read(router.oneshot(plain).await.unwrap()).await;
    assert_eq!(kind, "application/json");
    assert!(body.contains("The market"), "{body}");
}
