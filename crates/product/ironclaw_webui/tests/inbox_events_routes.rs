//! Route, authentication, device-scope, and SSE delivery contract for
//! `GET /api/webchat/v2/inbox/events` through the composed `webui_v2_app`.

#![deny(clippy::let_underscore_must_use)]
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{HeaderValue, Method, Request, StatusCode, header};
use http_body_util::BodyExt;
use ironclaw_host_api::ids::{AgentId, ProjectId, TenantId, UserId};
use ironclaw_product_contracts::environment_access::{DeviceGrant, DeviceId, DeviceScope};
use ironclaw_product_contracts::inbox::{
    INBOX_CHANGED_EVENT_KIND, INBOX_EVENTS_STREAM_ID, INBOX_MUTATE_COMMAND_ID, INBOX_VIEW,
    InboxChangedEvent,
};
use ironclaw_product_contracts::mission::{
    MISSION_EVENTS_STREAM_ID, MISSION_MAP_VIEW, MissionHintEvent, MissionHintKind,
};
use ironclaw_product_contracts::surface::{
    ProductSurface, ProductSurfaceCaller, ProductSurfaceError, ProductSurfaceEventSubscription,
    ProductSurfaceInvokeRequest, ProductSurfaceInvokeResponse, ProductSurfaceQueryPage,
    ProductSurfaceQueryRequest, ProductSurfaceStreamRequest, ProductSurfaceStreamResponse,
};
use ironclaw_webui::{WebuiAuthentication, WebuiAuthenticator, WebuiServeConfig, webui_v2_app};
use tokio::sync::mpsc;
use tower::ServiceExt;

const OPERATOR_TOKEN: &str = "operator-token-0123456789";
const READ_DEVICE_TOKEN: &str = "device-read-token-0123456";
const FS_ONLY_DEVICE_TOKEN: &str = "device-fs-only-token-0123";

struct ScopedAuth;

fn grant(id: &str, scope: DeviceScope) -> DeviceGrant {
    DeviceGrant {
        device_id: DeviceId::new(id).expect("device id"),
        label: id.to_string(),
        scopes: vec![scope],
        peer_link: None,
        expires_at: None,
    }
}

#[async_trait]
impl WebuiAuthenticator for ScopedAuth {
    async fn authenticate(&self, token: &str) -> Option<WebuiAuthentication> {
        let user = UserId::new("alice").expect("user");
        match token {
            OPERATOR_TOKEN => Some(WebuiAuthentication::operator(user)),
            READ_DEVICE_TOKEN => {
                Some(WebuiAuthentication::operator(user).with_device_grant(grant(
                    "0123456789abcdef0123456789abcde1",
                    DeviceScope::OrchestrationRead,
                )))
            }
            FS_ONLY_DEVICE_TOKEN => {
                Some(WebuiAuthentication::operator(user).with_device_grant(grant(
                    "0123456789abcdef0123456789abcde2",
                    DeviceScope::FilesystemRead,
                )))
            }
            _ => None,
        }
    }

    fn mounts_operator_webui_config_routes(&self) -> bool {
        true
    }
}

type Hint = Result<ProductSurfaceStreamResponse, ProductSurfaceError>;

struct WiredSurface {
    rx: tokio::sync::Mutex<Option<mpsc::Receiver<Hint>>>,
}

fn inbox_list() -> serde_json::Value {
    let rows: Vec<serde_json::Value> = (0..400)
        .map(|i| {
            serde_json::json!({
                "thread_id": format!("thread-{i:04}"),
                "state": "settled",
                "profile_id": "default",
                "last_activity_at": 1_797_517_927_796_i64 + i,
            })
        })
        .collect();
    serde_json::json!({ "rows": rows, "profiles": [] })
}

#[async_trait]
impl ProductSurface for WiredSurface {
    async fn invoke(
        &self,
        _caller: ProductSurfaceCaller,
        request: ProductSurfaceInvokeRequest,
    ) -> Result<ProductSurfaceInvokeResponse, ProductSurfaceError> {
        if request.operation_id.as_str() != INBOX_MUTATE_COMMAND_ID {
            return Err(ProductSurfaceError::not_found());
        }
        Ok(ProductSurfaceInvokeResponse {
            output: inbox_list(),
        })
    }

    async fn query(
        &self,
        _caller: ProductSurfaceCaller,
        request: ProductSurfaceQueryRequest,
    ) -> Result<ProductSurfaceQueryPage, ProductSurfaceError> {
        let item = if request.view_id == INBOX_VIEW.descriptor().id {
            inbox_list()
        } else if request.view_id == MISSION_MAP_VIEW.descriptor().id {
            // Large and alike, as a real map is.
            serde_json::json!({ "revision": 7, "profiles": inbox_list()["rows"] })
        } else {
            return Err(ProductSurfaceError::not_found());
        };
        Ok(ProductSurfaceQueryPage {
            items: vec![item],
            next_cursor: None,
        })
    }

    async fn stream_events(
        &self,
        _caller: ProductSurfaceCaller,
        request: ProductSurfaceStreamRequest,
    ) -> Result<ProductSurfaceStreamResponse, ProductSurfaceError> {
        assert!(
            matches!(
                request.stream_id.as_deref(),
                Some(INBOX_EVENTS_STREAM_ID | MISSION_EVENTS_STREAM_ID)
            ),
            "unexpected stream_id: {:?}",
            request.stream_id
        );
        let rx = self
            .rx
            .lock()
            .await
            .take()
            .expect("single stream open per test");
        Ok(ProductSurfaceStreamResponse {
            events: Vec::new(),
            next_cursor: None,
            subscription: Some(ProductSurfaceEventSubscription::new(rx)),
        })
    }
}

fn app_with_stream() -> (Router, mpsc::Sender<Hint>) {
    let (tx, rx) = mpsc::channel(4);
    let surface = Arc::new(WiredSurface {
        rx: tokio::sync::Mutex::new(Some(rx)),
    });
    let config = WebuiServeConfig::new(
        TenantId::new("tenant-test").expect("tenant"),
        Arc::new(ScopedAuth),
        vec![HeaderValue::from_static("http://localhost:1234")],
    )
    .with_default_agent_id(AgentId::new("agent-test").expect("agent"))
    .with_default_project_id(ProjectId::new("project-test").expect("project"));
    let router = webui_v2_app(surface, config).expect("app composes");
    (router, tx)
}

fn req(uri: &str, token: Option<&str>) -> Request<Body> {
    let mut builder = Request::builder().method(Method::GET).uri(uri);
    if let Some(token) = token {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    let mut request = builder.body(Body::empty()).expect("request");
    request
        .extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 40_001))));
    request
}

#[tokio::test]
async fn unauthenticated_request_is_rejected_with_401() {
    let (router, _tx) = app_with_stream();
    let response = router
        .oneshot(req("/api/webchat/v2/inbox/events", None))
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn device_token_without_orchestration_read_is_rejected_with_403() {
    let (router, _tx) = app_with_stream();
    let response = router
        .oneshot(req(
            "/api/webchat/v2/inbox/events",
            Some(FS_ONLY_DEVICE_TOKEN),
        ))
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let body = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    let json: serde_json::Value = serde_json::from_slice(&body).expect("json");
    assert_eq!(json["error"], "scope_required");
    assert_eq!(json["scope"], "orchestration:read");
}

#[tokio::test]
async fn authorized_device_token_receives_inbox_changed_sse_event() {
    let (router, tx) = app_with_stream();
    let response = router
        .oneshot(req("/api/webchat/v2/inbox/events", Some(READ_DEVICE_TOKEN)))
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::OK);
    let content_type = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        content_type.starts_with("text/event-stream"),
        "expected text/event-stream, got {content_type}"
    );

    let event = InboxChangedEvent::new(vec!["thread-42".into()]);
    tx.send(Ok(ProductSurfaceStreamResponse {
        events: vec![serde_json::to_value(&event).expect("json")],
        next_cursor: None,
        subscription: None,
    }))
    .await
    .expect("send hint");

    let mut body = response.into_body();
    let mut collected = String::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(500), body.frame()).await {
            Ok(Some(Ok(frame))) => {
                if let Some(data) = frame.data_ref() {
                    collected.push_str(&String::from_utf8_lossy(data));
                    if collected.contains(INBOX_CHANGED_EVENT_KIND) {
                        break;
                    }
                }
            }
            _ => break,
        }
    }
    assert!(
        collected.contains("event: inbox_changed"),
        "expected SSE event name in: {collected}"
    );
    assert!(
        collected.contains(r#""kind":"inbox_changed""#),
        "expected inbox_changed payload in: {collected}"
    );
    assert!(
        collected.contains("thread-42"),
        "expected thread_id in: {collected}"
    );
}

#[tokio::test]
async fn query_token_shim_authenticates_inbox_events_stream() {
    let (router, _tx) = app_with_stream();
    let uri = format!("/api/webchat/v2/inbox/events?token={OPERATOR_TOKEN}");
    let response = router.oneshot(req(&uri, None)).await.expect("response");
    assert_eq!(response.status(), StatusCode::OK);
}

/// Phones and windows re-read the whole inbox and the whole map on every hint:
/// they must travel gzipped, and an unchanged one must cost a bodyless 304.
#[tokio::test]
async fn whole_reads_are_gzipped_and_answer_unchanged_with_304() {
    for (uri, list) in [
        ("/api/webchat/v2/inbox", "rows"),
        ("/api/webchat/v2/mission/map", "profiles"),
    ] {
        gzipped_then_unchanged(uri, list).await;
    }
}

async fn gzipped_then_unchanged(uri: &str, list: &str) {
    let (router, _tx) = app_with_stream();
    let mut first = req(uri, Some(READ_DEVICE_TOKEN));
    first
        .headers_mut()
        .insert(header::ACCEPT_ENCODING, HeaderValue::from_static("gzip"));
    let response = router.clone().oneshot(first).await.expect("response");
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers().get(header::CONTENT_ENCODING),
        Some(&HeaderValue::from_static("gzip"))
    );
    let etag = response
        .headers()
        .get(header::ETAG)
        .cloned()
        .unwrap_or_else(|| panic!("{uri} carries an etag"));
    assert!(etag.to_str().expect("ascii").starts_with("\"sha256-"));
    let compressed = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    let mut decoder = flate2::read::GzDecoder::new(&compressed[..]);
    let mut plain = Vec::new();
    std::io::Read::read_to_end(&mut decoder, &mut plain).expect("gunzip");
    let json: serde_json::Value = serde_json::from_slice(&plain).expect("json");
    assert_eq!(json[list].as_array().map(Vec::len), Some(400));
    assert!(
        compressed.len() * 4 < plain.len(),
        "gzip should shrink the list: {} -> {}",
        plain.len(),
        compressed.len()
    );

    let mut again = req(uri, Some(READ_DEVICE_TOKEN));
    again
        .headers_mut()
        .insert(header::IF_NONE_MATCH, etag.clone());
    let response = router.clone().oneshot(again).await.expect("response");
    assert_eq!(response.status(), StatusCode::NOT_MODIFIED);
    assert_eq!(response.headers().get(header::ETAG), Some(&etag));
    let body = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    assert!(body.is_empty());

    let mut stale = req(uri, Some(READ_DEVICE_TOKEN));
    stale.headers_mut().insert(
        header::IF_NONE_MATCH,
        HeaderValue::from_static("\"sha256-outdated\""),
    );
    let response = router.oneshot(stale).await.expect("response");
    assert_eq!(response.status(), StatusCode::OK);
}

/// A mark answers with the list re-read, under the tag the list itself has: the
/// read its own hint asks for right after then costs a bodyless 304.
#[tokio::test]
async fn a_mark_answers_with_the_tag_of_the_list_it_brings() {
    let (router, _tx) = app_with_stream();
    let mut mark = req("/api/webchat/v2/inbox/thread-0001", Some(OPERATOR_TOKEN));
    *mark.method_mut() = Method::POST;
    *mark.body_mut() = Body::from(r#"{"action":"visit"}"#);
    mark.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    // A tag sent with a mark never turns its answer into a 304: a mark is not a read.
    let read = router
        .clone()
        .oneshot(req("/api/webchat/v2/inbox", Some(OPERATOR_TOKEN)))
        .await
        .expect("response");
    let listed = read.headers().get(header::ETAG).cloned().expect("etag");
    mark.headers_mut()
        .insert(header::IF_NONE_MATCH, listed.clone());
    let response = router.oneshot(mark).await.expect("response");
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers().get(header::ETAG), Some(&listed));
}

/// The router-wide gzip layer must never buffer a live SSE stream.
#[tokio::test]
async fn inbox_events_stream_is_never_compressed() {
    let (router, _tx) = app_with_stream();
    let mut request = req("/api/webchat/v2/inbox/events", Some(READ_DEVICE_TOKEN));
    request
        .headers_mut()
        .insert(header::ACCEPT_ENCODING, HeaderValue::from_static("gzip"));
    let response = router.oneshot(request).await.expect("response");
    assert_eq!(response.status(), StatusCode::OK);
    assert!(response.headers().get(header::CONTENT_ENCODING).is_none());
}

#[tokio::test]
async fn mission_events_stream_delivers_typed_mission_hint_and_checks_auth() {
    let (router, _tx) = app_with_stream();
    let unauth = router
        .oneshot(req("/api/webchat/v2/mission/events", None))
        .await
        .expect("unauth");
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

    let (router, tx) = app_with_stream();
    let uri = format!("/api/webchat/v2/mission/events?token={OPERATOR_TOKEN}");
    let response = router.oneshot(req(&uri, None)).await.expect("response");
    assert_eq!(response.status(), StatusCode::OK);

    let event = MissionHintEvent {
        revision: 9,
        from: None,
        kind: MissionHintKind::Attention,
        thread_ids: vec!["proj-9".into()],
        live_verb: None,
        also: Vec::new(),
        present: None,
        app_settings: None,
    };
    tx.send(Ok(ProductSurfaceStreamResponse {
        events: vec![serde_json::to_value(&event).expect("json")],
        next_cursor: None,
        subscription: None,
    }))
    .await
    .expect("send mission hint");

    let mut body = response.into_body();
    let mut collected = String::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(500), body.frame()).await {
            Ok(Some(Ok(frame))) => {
                if let Some(data) = frame.data_ref() {
                    collected.push_str(&String::from_utf8_lossy(data));
                    if collected.contains("mission_hint") {
                        break;
                    }
                }
            }
            _ => break,
        }
    }
    assert!(
        collected.contains("event: mission_hint"),
        "expected mission_hint SSE event in: {collected}"
    );
    assert!(
        collected.contains("proj-9"),
        "expected thread_id in: {collected}"
    );
}
