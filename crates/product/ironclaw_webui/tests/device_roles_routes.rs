//! `/operator/devices/roles`: the record this computer holds, and `409` with
//! the held one for a choice that a newer one went before.

#![deny(clippy::let_underscore_must_use)]
use std::sync::Arc;

use async_trait::async_trait;
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, header};
use ironclaw_host_api::ids::{TenantId, UserId};
use ironclaw_product_contracts::device_roles::{
    DEVICE_ROLES_OFFER_COMMAND_ID, DEVICE_ROLES_VIEW_ID,
};
use ironclaw_product_contracts::surface::{
    ProductSurfaceCaller, ProductSurfaceError, ProductSurfaceInvokeRequest,
    ProductSurfaceInvokeResponse, ProductSurfaceQueryPage, ProductSurfaceQueryRequest,
};
use ironclaw_webui::webui_v2::{
    DEFAULT_SSE_MAX_CONCURRENT_PER_CALLER, WebUiV2Capabilities, WebUiV2State, webui_v2_router,
};
use serde_json::{Value, json};
use tower::ServiceExt;

const MAC: &str = "0b7c1f6e-1a2b-4c3d-8e9f-001122334455";
const PATH: &str = "/api/webchat/v2/operator/devices/roles";

/// Holds term 3.
struct Holding;

fn held(term: u64) -> Value {
    json!({"here": MAC, "coo": MAC, "term": term, "set_at": 7, "portable": true})
}

#[async_trait]
impl ironclaw_product_contracts::surface::ProductSurfaceDouble for Holding {
    async fn invoke(
        &self,
        _: ProductSurfaceCaller,
        request: ProductSurfaceInvokeRequest,
    ) -> Result<ProductSurfaceInvokeResponse, ProductSurfaceError> {
        assert_eq!(request.operation_id.as_str(), DEVICE_ROLES_OFFER_COMMAND_ID);
        let term = request.input["term"].as_u64().unwrap();
        let output = json!({"taken": term > 3, "devices": held(term.max(3))});
        Ok(ProductSurfaceInvokeResponse { output })
    }

    async fn query(
        &self,
        _: ProductSurfaceCaller,
        request: ProductSurfaceQueryRequest,
    ) -> Result<ProductSurfaceQueryPage, ProductSurfaceError> {
        assert_eq!(request.view_id, DEVICE_ROLES_VIEW_ID);
        Ok(ProductSurfaceQueryPage {
            items: vec![held(3)],
            next_cursor: None,
        })
    }
}

fn router(operator: bool) -> Router {
    let caller = ProductSurfaceCaller::new(
        TenantId::new("t").unwrap(),
        UserId::new("u").unwrap(),
        None,
        None,
    );
    let state = WebUiV2State::new(Arc::new(Holding), DEFAULT_SSE_MAX_CONCURRENT_PER_CALLER);
    webui_v2_router(state)
        .layer(axum::Extension(caller))
        .layer(axum::Extension(WebUiV2Capabilities {
            operator_webui_config: operator,
        }))
}

async fn call(operator: bool, offered: Option<Value>) -> (u16, Value) {
    let method = match &offered {
        Some(_) => Method::POST,
        None => Method::GET,
    };
    let request = Request::builder()
        .method(method)
        .uri(PATH)
        .header(header::CONTENT_TYPE, "application/json")
        .body(offered.map_or(Body::empty(), |o| Body::from(o.to_string())))
        .unwrap();
    let response = router(operator).oneshot(request).await.unwrap();
    let status = response.status().as_u16();
    let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn the_operator_reads_and_replaces_the_roles_of_the_computers() {
    assert_eq!(call(true, None).await, (200, held(3)));
    let newer = json!({"coo": MAC, "term": 4, "set_at": 7});
    assert_eq!(call(true, Some(newer.clone())).await, (200, held(4)));
    let older = json!({"shell": MAC, "term": 2, "set_at": 9});
    assert_eq!(call(true, Some(older)).await, (409, held(3)));
    assert_eq!(call(false, None).await.0, 403);
    assert_eq!(call(false, Some(newer)).await.0, 403);
}
