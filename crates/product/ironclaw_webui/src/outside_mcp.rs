//! `POST /api/mcp` — this environment for outside agents (Claude Code or
//! Codex in a terminal, any MCP client) over MCP's streamable-HTTP
//! transport, answered as plain JSON.
//!
//! The agent authenticates with a paired device token (`zlo pair --scope
//! orchestration:read --scope orchestration:operate`) or the operator's own
//! token; its scopes set what it may do, exactly as a peer link's access
//! does: read-only devices list and read, operating devices also start and
//! message threads — fenced to threads they started — and a device with
//! every scope acts like this machine's own agents (every orchestrator tool,
//! `environment` included, and the host's bridge tools). What the tools are
//! and how each call is approved is [`OutsideAgentTools`]'s, never this
//! transport's.
//!
//! `initialize` mints an MCP session (`Mcp-Session-Id`); a client that
//! sends it back gets a thread of its own for the session, one that does
//! not shares the device's. An id this route could not have minted answers
//! 404, which tells the client to initialize again.

use std::sync::Arc;

use axum::extract::{Extension, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use ironclaw_host_api::action::NetworkMethod;
use ironclaw_host_api::ingress::BodyLimitPolicy;
use ironclaw_host_ingress::SplitRouteMount;
use ironclaw_product_contracts::environment_access::{DeviceId, DeviceScope, PeerLinkAccess};
use ironclaw_product_contracts::peer::{
    OUTSIDE_MCP_PATH, OUTSIDE_MCP_SESSION_HEADER, OutsideAgentCaller, OutsideAgentTools,
    OutsideSessionId,
};
use serde_json::{Value, json};

use crate::device_scopes::CallerGrant;
use crate::environment_access::{descriptor, operator_policy};

const MCP_BODY_LIMIT: std::num::NonZeroU64 =
    std::num::NonZeroU64::new(512 * 1024).expect("512 KiB != 0"); // safety: const-evaluated, literal non-zero
const MCP_MAX_REQUESTS: std::num::NonZeroU32 = std::num::NonZeroU32::new(600).expect("600 != 0"); // safety: const-evaluated, literal non-zero
const PROTOCOL_VERSION: &str = "2025-06-18";
/// The parent-thread key a non-device bearer (the master token) acts as.
const OPERATOR_DEVICE: &str = "00000000000000000000000000000000";

/// Mount `POST /api/mcp` over `tools`.
pub fn outside_mcp_route_mount(tools: Arc<dyn OutsideAgentTools>) -> SplitRouteMount {
    let protected = Router::new()
        .route(OUTSIDE_MCP_PATH, post(mcp))
        .with_state(tools);
    SplitRouteMount::new(
        protected,
        Router::new(),
        vec![descriptor(
            "webui.outside_mcp",
            NetworkMethod::Post,
            OUTSIDE_MCP_PATH,
            operator_policy(
                BodyLimitPolicy::Limited {
                    max_bytes: MCP_BODY_LIMIT,
                },
                MCP_MAX_REQUESTS,
            ),
        )],
    )
}

/// What an outside agent may do, from its device scopes.
fn access_of(grant: &CallerGrant) -> Option<(PeerLinkAccess, DeviceId, String)> {
    let Some(device) = grant.0.as_ref() else {
        let id = DeviceId::new(OPERATOR_DEVICE).ok()?;
        return Some((PeerLinkAccess::Full, id, "this machine's operator".into()));
    };
    // Peer links use their own route.
    if device.peer_link.is_some() {
        return None;
    }
    let access = if DeviceScope::ALL.iter().all(|s| device.allows(*s)) {
        PeerLinkAccess::Full
    } else if device.allows(DeviceScope::OrchestrationOperate) {
        PeerLinkAccess::Operate
    } else if device.allows(DeviceScope::OrchestrationRead) {
        PeerLinkAccess::ReadOnly
    } else {
        return None;
    };
    Some((access, device.device_id.clone(), device.label.clone()))
}

fn rpc_result(id: Value, result: Value) -> Response {
    Json(json!({"jsonrpc": "2.0", "id": id, "result": result})).into_response()
}

fn rpc_error(id: Value, code: i64, message: &str) -> Response {
    Json(json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}}))
        .into_response()
}

/// `response` carrying `session`'s header, when there is one.
fn with_session(mut response: Response, session: Option<&OutsideSessionId>) -> Response {
    if let Some(value) = session.and_then(|s| HeaderValue::from_str(s.as_str()).ok()) {
        response
            .headers_mut()
            .insert(OUTSIDE_MCP_SESSION_HEADER, value);
    }
    response
}

async fn mcp(
    State(tools): State<Arc<dyn OutsideAgentTools>>,
    grant: Option<Extension<CallerGrant>>,
    headers: HeaderMap,
    Json(request): Json<Value>,
) -> Response {
    let grant = grant.map(|Extension(g)| g).unwrap_or(CallerGrant(None));
    let Some((access, device_id, label)) = access_of(&grant) else {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({"error": "scope_required", "scope": "orchestration:read",
                "message": "Pair this agent with at least orchestration:read (`zlo pair --scope orchestration:read`)."})),
        )
            .into_response();
    };
    let method = request["method"].as_str().unwrap_or_default();
    let session = if method == "initialize" {
        Some(OutsideSessionId::mint())
    } else {
        match headers.get(OUTSIDE_MCP_SESSION_HEADER) {
            None => None,
            Some(raw) => match raw.to_str().ok().and_then(OutsideSessionId::parse) {
                Some(session) => Some(session),
                None => {
                    return (
                        StatusCode::NOT_FOUND,
                        Json(json!({"error": "unknown_session",
                            "message": "This MCP session is not one this environment started; initialize again."})),
                    )
                        .into_response();
                }
            },
        }
    };
    // Notifications get no answer body.
    let Some(id) = request.get("id").cloned() else {
        return with_session(StatusCode::ACCEPTED.into_response(), session.as_ref());
    };
    let caller = OutsideAgentCaller {
        device_id,
        label,
        access,
        session,
    };
    let response = match method {
        "initialize" => rpc_result(
            id,
            json!({
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": {"tools": {"listChanged": false}},
                "serverInfo": {"name": "zlo", "version": env!("CARGO_PKG_VERSION")},
                "instructions": tools.instructions(&caller).await,
            }),
        ),
        "ping" => rpc_result(id, json!({})),
        "tools/list" => rpc_result(id, json!({"tools": tools.tools(&caller).await})),
        "tools/call" => {
            let name = request["params"]["name"].as_str().unwrap_or_default();
            let arguments = match request["params"].get("arguments") {
                Some(Value::Null) | None => json!({}),
                Some(arguments) => arguments.clone(),
            };
            match tools.call(&caller, name, arguments).await {
                Some(result) => rpc_result(id, result),
                None => rpc_error(id, -32602, "unknown tool"),
            }
        }
        _ => rpc_error(id, -32601, "method not found"),
    };
    with_session(response, caller.session.as_ref())
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use async_trait::async_trait;
    use axum::body::Body;
    use axum::http::{Request, header};
    use ironclaw_product_contracts::environment_access::DeviceGrant;
    use ironclaw_product_contracts::peer::PeerToolSpec;
    use tower::ServiceExt;

    use super::*;

    /// Records the caller each request reached the tools as.
    #[derive(Default)]
    struct Recorder(Mutex<Vec<OutsideAgentCaller>>);

    #[async_trait]
    impl OutsideAgentTools for Recorder {
        async fn instructions(&self, caller: &OutsideAgentCaller) -> String {
            self.0.lock().unwrap().push(caller.clone());
            format!("access {}", caller.access)
        }
        async fn tools(&self, caller: &OutsideAgentCaller) -> Vec<PeerToolSpec> {
            self.0.lock().unwrap().push(caller.clone());
            vec![PeerToolSpec {
                name: "memory_read".into(),
                description: "d".into(),
                input_schema: json!({}),
            }]
        }
        async fn call(
            &self,
            caller: &OutsideAgentCaller,
            name: &str,
            arguments: Value,
        ) -> Option<Value> {
            self.0.lock().unwrap().push(caller.clone());
            (name == "memory_read")
                .then(|| json!({"content": [], "isError": false, "echo": arguments}))
        }
    }

    async fn post(
        router: &Router,
        session: Option<&str>,
        body: Value,
    ) -> (StatusCode, Option<String>, Value) {
        let mut request =
            Request::post(OUTSIDE_MCP_PATH).header(header::CONTENT_TYPE, "application/json");
        if let Some(session) = session {
            request = request.header("Mcp-Session-Id", session);
        }
        let response = router
            .clone()
            .oneshot(request.body(Body::from(body.to_string())).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let echoed = response
            .headers()
            .get("Mcp-Session-Id")
            .map(|v| v.to_str().unwrap().to_string());
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, echoed, body)
    }

    #[tokio::test]
    async fn a_session_is_minted_on_initialize_and_carried_to_every_call() {
        let recorder = Arc::new(Recorder::default());
        let router = outside_mcp_route_mount(recorder.clone())
            .protected
            .layer(Extension(device(vec![DeviceScope::OrchestrationRead])));
        let (status, session, init) = post(
            &router,
            None,
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let session = session.expect("initialize answers Mcp-Session-Id");
        assert!(OutsideSessionId::parse(&session).is_some());
        assert_eq!(init["result"]["protocolVersion"], PROTOCOL_VERSION);
        assert_eq!(init["result"]["instructions"], "access read_only");

        let (_, echoed, list) = post(
            &router,
            Some(&session),
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
        )
        .await;
        assert_eq!(echoed.as_deref(), Some(session.as_str()));
        assert_eq!(list["result"]["tools"][0]["name"], "memory_read");
        assert_eq!(list["result"]["tools"][0]["inputSchema"], json!({}));

        let (_, _, called) = post(
            &router,
            Some(&session),
            json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": {"name": "memory_read", "arguments": {"path": "a"}}}),
        )
        .await;
        assert_eq!(called["result"]["echo"], json!({"path": "a"}));
        let (_, _, unknown) = post(
            &router,
            Some(&session),
            json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": "nope"}}),
        )
        .await;
        assert_eq!(unknown["error"]["code"], -32602);

        // Without the header the device's calls share one thread.
        post(
            &router,
            None,
            json!({"jsonrpc": "2.0", "id": 5, "method": "tools/list"}),
        )
        .await;
        let seen = recorder.0.lock().unwrap().clone();
        assert_eq!(seen.len(), 5);
        assert!(seen.iter().all(|c| c.access == PeerLinkAccess::ReadOnly));
        assert!(seen[..4].iter().all(|c| c.session.as_ref().map(OutsideSessionId::as_str) == Some(session.as_str())));
        assert_eq!(seen[4].session, None);
    }

    #[tokio::test]
    async fn a_session_this_route_could_not_mint_answers_404() {
        let recorder = Arc::new(Recorder::default());
        let router = outside_mcp_route_mount(recorder.clone())
            .protected
            .layer(Extension(CallerGrant(None)));
        let (status, _, _) = post(
            &router,
            Some("../other-device"),
            json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert!(recorder.0.lock().unwrap().is_empty());
        // A device without orchestration scopes is refused before anything.
        let router = outside_mcp_route_mount(recorder.clone())
            .protected
            .layer(Extension(device(vec![DeviceScope::FilesystemRead])));
        let (status, _, _) = post(
            &router,
            None,
            json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert!(recorder.0.lock().unwrap().is_empty());
    }

    fn device(scopes: Vec<DeviceScope>) -> CallerGrant {
        CallerGrant(Some(DeviceGrant {
            device_id: DeviceId::new("0123456789abcdef0123456789abcdef").unwrap(),
            label: "terminal".into(),
            scopes,
            peer_link: None,
            expires_at: None,
        }))
    }

    #[test]
    fn scopes_decide_what_an_outside_agent_may_do() {
        assert_eq!(
            access_of(&device(DeviceScope::all())).unwrap().0,
            PeerLinkAccess::Full
        );
        assert_eq!(
            access_of(&device(vec![
                DeviceScope::OrchestrationRead,
                DeviceScope::OrchestrationOperate
            ]))
            .unwrap()
            .0,
            PeerLinkAccess::Operate
        );
        assert_eq!(
            access_of(&device(vec![DeviceScope::OrchestrationRead]))
                .unwrap()
                .0,
            PeerLinkAccess::ReadOnly
        );
        assert!(access_of(&device(vec![DeviceScope::FilesystemRead])).is_none());
        assert_eq!(
            access_of(&CallerGrant(None)).unwrap().0,
            PeerLinkAccess::Full
        );
    }
}
