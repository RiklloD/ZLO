//! Loopback stand-in for the release host, used by the unit tests of
//! `src/commands/update/release.rs`, which includes this file by `#[path]`.

use std::net::SocketAddr;

use tokio::task::JoinHandle;

/// Serve `body` at `route` on a free loopback port until the task is aborted.
/// Every other path answers 404.
pub(super) async fn serve(route: &str, body: Vec<u8>) -> (SocketAddr, JoinHandle<()>) {
    let app = axum::Router::new().route(
        route,
        axum::routing::get(move || {
            let body = body.clone();
            async move { body }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    let handle = tokio::spawn(async move {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "test server is aborted on teardown"
        )]
        let _ = axum::serve(listener, app).await;
    });
    (addr, handle)
}
