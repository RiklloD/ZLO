//! Peer config-sync routes through the public mount: a caller without a
//! peer-link grant never reaches `ProductSurface`.
//!
//! The `ReadOnly` / `Operate` / `Full` matrix and the sync pass itself
//! (two-way convergence, the no-op second pass, `SyncMemo` stability, the
//! 6 h pause for an older peer) need the crate-private grant type and
//! carrier: they live beside the code in `src/peer_sync_routes.rs` and
//! `src/peer_sync.rs`.

#![deny(clippy::let_underscore_must_use)]
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::body::{Body, to_bytes};
use axum::http::{Request, header};
use ironclaw_host_api::ids::{TenantId, UserId};
use ironclaw_product_contracts::peer::{
    PEER_CONFIG_SYNC_APPLY_PATH, PEER_CONFIG_SYNC_EXPORT_PATH, PEER_CONFIG_SYNC_MANIFEST_PATH,
};
use ironclaw_product_contracts::surface::{
    ProductSurface, ProductSurfaceCaller, ProductSurfaceError, ProductSurfaceInvokeRequest,
    ProductSurfaceInvokeResponse, ProductSurfaceQueryPage, ProductSurfaceQueryRequest,
    ProductSurfaceStreamRequest, ProductSurfaceStreamResponse,
};
use ironclaw_webui::{PeerRouteConfig, peer_route_mount};
use serde_json::{Value, json};
use tower::ServiceExt;

#[derive(Default)]
struct Recording {
    calls: Mutex<usize>,
}

#[async_trait]
impl ProductSurface for Recording {
    async fn invoke(
        &self,
        _: ProductSurfaceCaller,
        _: ProductSurfaceInvokeRequest,
    ) -> Result<ProductSurfaceInvokeResponse, ProductSurfaceError> {
        *self.calls.lock().unwrap() += 1;
        Ok(ProductSurfaceInvokeResponse { output: json!({}) })
    }
    async fn query(
        &self,
        _: ProductSurfaceCaller,
        _: ProductSurfaceQueryRequest,
    ) -> Result<ProductSurfaceQueryPage, ProductSurfaceError> {
        *self.calls.lock().unwrap() += 1;
        Ok(ProductSurfaceQueryPage {
            items: vec![json!({})],
            next_cursor: None,
        })
    }
    async fn stream_events(
        &self,
        _: ProductSurfaceCaller,
        _: ProductSurfaceStreamRequest,
    ) -> Result<ProductSurfaceStreamResponse, ProductSurfaceError> {
        Err(ProductSurfaceError::not_found())
    }
}

#[tokio::test]
async fn a_caller_without_a_peer_link_is_refused_before_the_surface() {
    let surface = Arc::new(Recording::default());
    let caller = ProductSurfaceCaller::new(
        TenantId::new("t").unwrap(),
        UserId::new("u").unwrap(),
        None,
        None,
    )
    .with_operator_config(true);
    let mount = peer_route_mount(PeerRouteConfig {
        surface: Some(Arc::clone(&surface) as Arc<dyn ProductSurface>),
        ..PeerRouteConfig::default()
    });
    // Each route is declared to the gateway (auth, body limit, rate limit).
    for path in [
        PEER_CONFIG_SYNC_MANIFEST_PATH,
        PEER_CONFIG_SYNC_EXPORT_PATH,
        PEER_CONFIG_SYNC_APPLY_PATH,
    ] {
        assert!(
            mount
                .descriptors
                .iter()
                .any(|d| d.route_pattern().as_str() == path),
            "{path} has no ingress descriptor"
        );
    }
    let router = mount.protected.layer(axum::Extension(caller));
    for (method, path) in [
        (
            "GET",
            format!("{PEER_CONFIG_SYNC_MANIFEST_PATH}?fresh=true"),
        ),
        ("POST", PEER_CONFIG_SYNC_EXPORT_PATH.to_string()),
        ("POST", PEER_CONFIG_SYNC_APPLY_PATH.to_string()),
    ] {
        let request = Request::builder()
            .method(method)
            .uri(&path)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from("{}"))
            .unwrap();
        let response = router.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status().as_u16(), 403, "{path}");
        let body: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 1 << 16).await.unwrap())
                .unwrap();
        assert_eq!(body["error"], "peer_link_required", "{path}");
    }
    assert_eq!(*surface.calls.lock().unwrap(), 0);
}
