//! Shared test-support helpers for the WebChat v2 OAuth route tests.
//!
//! These live in `tests/support/` (a non-test-binary subdirectory) so
//! every `tests/*_oauth_routes.rs` integration file can `mod support;`
//! and reuse the mock-server scaffolding instead of copying it. The
//! inline `#[cfg(test)]` unit modules under `src/` cannot share this —
//! they are a different compilation unit — so they keep their own
//! private copies by necessity.

pub mod shared;
use std::net::SocketAddr;

use serde::Serialize;

/// A verified/unverified email entry returned by a mock `/user/emails`
/// endpoint.
#[derive(Serialize, Clone)]
pub struct MockEmail {
    pub email: &'static str,
    pub verified: bool,
    pub primary: bool,
}

/// Aborts the spawned mock-server task when the test's binding goes out
/// of scope, so neither the task nor its `TcpListener` outlives the
/// test that created it.
pub struct AbortOnDrop(pub tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Bind an ephemeral loopback port, serve `router` on it, and return
/// the bound address plus a drop guard that aborts the server.
pub async fn spawn_router(router: axum::Router) -> (SocketAddr, AbortOnDrop) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("local_addr");
    let handle = tokio::spawn(async move {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "test mock server; a serve failure surfaces as the client's connection error"
        )]
        let _ = axum::serve(listener, router).await;
    });
    (addr, AbortOnDrop(handle))
}

/// `GET uri` against a clone of `router`.
pub async fn send_get(router: &axum::Router, uri: impl AsRef<str>) -> axum::response::Response {
    send_empty(router, axum::http::Method::GET, uri).await
}

/// A request without a body, against a clone of `router`.
pub async fn send_empty(
    router: &axum::Router,
    method: axum::http::Method,
    uri: impl AsRef<str>,
) -> axum::response::Response {
    let request = axum::http::Request::builder()
        .method(method)
        .uri(uri.as_ref());
    let request = request.body(axum::body::Body::empty()).expect("request");
    tower::ServiceExt::oneshot(router.clone(), request)
        .await
        .expect("response")
}

/// A JSON request against a clone of `router`.
pub async fn send_json(
    router: &axum::Router,
    method: axum::http::Method,
    uri: impl AsRef<str>,
    body: impl Into<axum::body::Body>,
) -> axum::response::Response {
    let request = axum::http::Request::builder()
        .method(method)
        .uri(uri.as_ref())
        .header("content-type", "application/json")
        .body(body.into())
        .expect("request");
    tower::ServiceExt::oneshot(router.clone(), request)
        .await
        .expect("response")
}
