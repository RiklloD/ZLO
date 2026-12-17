//! Peer-authenticated config-sync routes (`/api/peer/v1/config-sync/*`).
//!
//! The receiving end of backend-to-backend config sync
//! ([`crate::peer_sync`]): the same manifest / export / apply the operator
//! routes (`/api/webchat/v2/operator/config-sync/*`) forward through
//! `ProductSurface`, open only to a linked environment holding a `Full`
//! peer link. Never exposed as a `t3_*` agent tool.

use std::sync::Arc;

use axum::extract::rejection::JsonRejection;
use axum::extract::{DefaultBodyLimit, Extension, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use ironclaw_host_api::action::NetworkMethod;
use ironclaw_host_api::ingress::{BodyLimitPolicy, IngressRouteDescriptor};
use ironclaw_product_contracts::config_sync::CONFIG_SYNC_MAX_SNAPSHOT_BYTES;
use ironclaw_product_contracts::environment_access::PeerLinkAccess;
use ironclaw_product_contracts::peer::{
    PEER_CONFIG_SYNC_APPLY_PATH, PEER_CONFIG_SYNC_EXPORT_PATH, PEER_CONFIG_SYNC_MANIFEST_PATH,
};
use ironclaw_product_contracts::surface::{ProductSurfaceCaller, ProductSurfaceError};
use serde::Deserialize;
use serde_json::Value;
use tower_http::compression::CompressionLayer;

use crate::device_scopes::CallerGrant;
use crate::environment_access::{descriptor, operator_policy};
use crate::peer_routes::PeerRouteConfig;
use crate::peer_sync::LocalEnd;
use crate::webui_v2::WebUiV2HttpError;

/// An export page request names what the other side holds (key to hash):
/// the operator route's 1 MiB.
const EXPORT_BODY_BYTES: usize = 1024 * 1024;
/// A snapshot subset is the whole apply body (`CONFIG_SYNC_MAX_SNAPSHOT_BYTES`).
const APPLY_BODY_BYTES: usize = CONFIG_SYNC_MAX_SNAPSHOT_BYTES;
/// A sync pass is a handful of calls; a few passes a minute at most.
const SYNC_MAX_REQUESTS: std::num::NonZeroU32 = std::num::NonZeroU32::new(240).expect("240 != 0"); // safety: const-evaluated, literal non-zero

pub(crate) fn routes() -> (Router<Arc<PeerRouteConfig>>, Vec<IngressRouteDescriptor>) {
    let router = Router::new()
        .route(
            PEER_CONFIG_SYNC_MANIFEST_PATH,
            get(manifest).layer(CompressionLayer::new().gzip(true)),
        )
        .route(
            PEER_CONFIG_SYNC_EXPORT_PATH,
            post(export).layer(
                tower::ServiceBuilder::new()
                    .layer(CompressionLayer::new().gzip(true))
                    .layer(DefaultBodyLimit::max(EXPORT_BODY_BYTES)),
            ),
        )
        .route(
            PEER_CONFIG_SYNC_APPLY_PATH,
            post(apply).layer(DefaultBodyLimit::max(APPLY_BODY_BYTES)),
        );
    (router, descriptors())
}

fn descriptors() -> Vec<IngressRouteDescriptor> {
    let limited = |bytes: usize| BodyLimitPolicy::Limited {
        max_bytes: std::num::NonZeroU64::new(bytes as u64).unwrap_or(std::num::NonZeroU64::MIN),
    };
    vec![
        descriptor(
            "webui.peer.config_sync_manifest",
            NetworkMethod::Get,
            PEER_CONFIG_SYNC_MANIFEST_PATH,
            operator_policy(BodyLimitPolicy::NoBody, SYNC_MAX_REQUESTS),
        ),
        descriptor(
            "webui.peer.config_sync_export",
            NetworkMethod::Post,
            PEER_CONFIG_SYNC_EXPORT_PATH,
            operator_policy(limited(EXPORT_BODY_BYTES), SYNC_MAX_REQUESTS),
        ),
        descriptor(
            "webui.peer.config_sync_apply",
            NetworkMethod::Post,
            PEER_CONFIG_SYNC_APPLY_PATH,
            operator_policy(limited(APPLY_BODY_BYTES), SYNC_MAX_REQUESTS),
        ),
    ]
}

fn refuse(code: &'static str, message: &str) -> Response {
    (
        StatusCode::FORBIDDEN,
        Json(serde_json::json!({ "error": code, "message": message })),
    )
        .into_response()
}

/// The local end for a caller holding a `Full` peer link, or the answer.
fn full_link_end(
    state: &PeerRouteConfig,
    grant: Option<Extension<CallerGrant>>,
    caller: Option<Extension<ProductSurfaceCaller>>,
) -> Result<LocalEnd, Response> {
    let access = grant.and_then(|Extension(CallerGrant(g))| g.and_then(|g| g.peer_link));
    match access {
        None => {
            return Err(refuse(
                "peer_link_required",
                "Only a linked environment calls this route.",
            ));
        }
        Some(PeerLinkAccess::Full) => {}
        Some(_) => {
            return Err(refuse(
                "peer_refused",
                "config sync requires full peer link access",
            ));
        }
    }
    let Some(surface) = state.surface.as_ref() else {
        return Err(StatusCode::SERVICE_UNAVAILABLE.into_response());
    };
    let Some(Extension(caller)) = caller else {
        return Err(WebUiV2HttpError::from(ProductSurfaceError::internal()).into_response());
    };
    Ok(LocalEnd::new(Arc::clone(surface), caller))
}

fn answer(result: Result<Value, ProductSurfaceError>) -> Response {
    match result {
        Ok(value) => Json(value).into_response(),
        Err(error) => WebUiV2HttpError::from(error).into_response(),
    }
}

fn bad_body() -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(serde_json::json!({
            "error": "invalid_request",
            "message": "The request body is not valid.",
        })),
    )
        .into_response()
}

#[derive(Debug, Deserialize)]
struct ManifestQuery {
    #[serde(default)]
    fresh: Option<bool>,
}

async fn manifest(
    State(state): State<Arc<PeerRouteConfig>>,
    grant: Option<Extension<CallerGrant>>,
    caller: Option<Extension<ProductSurfaceCaller>>,
    Query(query): Query<ManifestQuery>,
) -> Response {
    match full_link_end(&state, grant, caller) {
        Ok(end) => answer(end.read_manifest(query.fresh.unwrap_or(false)).await),
        Err(response) => response,
    }
}

/// The body stays raw JSON so an unknown domain is answered with a reason.
async fn export(
    State(state): State<Arc<PeerRouteConfig>>,
    grant: Option<Extension<CallerGrant>>,
    caller: Option<Extension<ProductSurfaceCaller>>,
    body: Result<Json<Value>, JsonRejection>,
) -> Response {
    let end = match full_link_end(&state, grant, caller) {
        Ok(end) => end,
        Err(response) => return response,
    };
    let Ok(Json(body)) = body else {
        return bad_body();
    };
    answer(end.read_export(body).await)
}

async fn apply(
    State(state): State<Arc<PeerRouteConfig>>,
    grant: Option<Extension<CallerGrant>>,
    caller: Option<Extension<ProductSurfaceCaller>>,
    body: Result<Json<Value>, JsonRejection>,
) -> Response {
    let end = match full_link_end(&state, grant, caller) {
        Ok(end) => end,
        Err(response) => return response,
    };
    let Ok(Json(body)) = body else {
        return bad_body();
    };
    answer(end.run_apply(body).await)
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use async_trait::async_trait;
    use axum::body::{Body, to_bytes};
    use axum::http::{Request, header};
    use chrono::Utc;
    use ironclaw_host_api::ids::{TenantId, UserId};
    use ironclaw_product_contracts::config_sync::{
        CONFIG_SYNC_APPLY_COMMAND_ID, CONFIG_SYNC_EXPORT_VIEW_ID, CONFIG_SYNC_MANIFEST_VIEW_ID,
    };
    use ironclaw_product_contracts::environment_access::{DeviceGrant, DeviceId};
    use ironclaw_product_contracts::surface::{
        ProductSurface, ProductSurfaceInvokeRequest, ProductSurfaceInvokeResponse,
        ProductSurfaceQueryPage, ProductSurfaceQueryRequest, ProductSurfaceStreamRequest,
        ProductSurfaceStreamResponse,
    };
    use serde_json::json;
    use tower::ServiceExt;

    use super::*;
    use crate::peer_routes::peer_route_mount;

    #[derive(Default)]
    struct Recording {
        calls: Mutex<Vec<(String, Value)>>,
    }

    #[async_trait]
    impl ProductSurface for Recording {
        async fn invoke(
            &self,
            _: ProductSurfaceCaller,
            request: ProductSurfaceInvokeRequest,
        ) -> Result<ProductSurfaceInvokeResponse, ProductSurfaceError> {
            self.calls
                .lock()
                .unwrap()
                .push((request.operation_id.as_str().to_string(), request.input));
            Ok(ProductSurfaceInvokeResponse {
                output: json!({"outcome": "completed", "domains": {}}),
            })
        }
        async fn query(
            &self,
            _: ProductSurfaceCaller,
            request: ProductSurfaceQueryRequest,
        ) -> Result<ProductSurfaceQueryPage, ProductSurfaceError> {
            self.calls
                .lock()
                .unwrap()
                .push((request.view_id.clone(), request.input));
            Ok(ProductSurfaceQueryPage {
                items: vec![json!({"environment_id": "here", "domains": {}})],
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

    fn router(surface: Arc<Recording>, access: Option<Option<PeerLinkAccess>>) -> Router {
        let caller = ProductSurfaceCaller::new(
            TenantId::new("t").unwrap(),
            UserId::new("u").unwrap(),
            None,
            None,
        );
        let grant = access.map(|peer_link| DeviceGrant {
            device_id: DeviceId::new("00112233445566778899aabbccddeeff").unwrap(),
            label: "laptop".into(),
            scopes: Vec::new(),
            peer_link,
            expires_at: Some(Utc::now() + chrono::Duration::days(30)),
        });
        peer_route_mount(PeerRouteConfig {
            surface: Some(surface),
            ..PeerRouteConfig::default()
        })
        .protected
        .layer(Extension(caller))
        .layer(Extension(CallerGrant(grant)))
    }

    async fn call(router: &Router, method: &str, uri: &str, body: Option<Value>) -> (u16, Value) {
        let request = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::CONTENT_TYPE, "application/json")
            .body(body.map_or(Body::empty(), |b| Body::from(b.to_string())))
            .unwrap();
        let response = router.clone().oneshot(request).await.unwrap();
        let status = response.status().as_u16();
        let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    #[tokio::test]
    async fn only_a_full_peer_link_reaches_config_sync() {
        let manifest_uri = format!("{PEER_CONFIG_SYNC_MANIFEST_PATH}?fresh=true");
        for (access, code) in [
            (None, "peer_link_required"),
            (Some(None), "peer_link_required"),
            (Some(Some(PeerLinkAccess::ReadOnly)), "peer_refused"),
            (Some(Some(PeerLinkAccess::Operate)), "peer_refused"),
        ] {
            let surface = Arc::new(Recording::default());
            let router = router(Arc::clone(&surface), access);
            for (method, uri) in [
                ("GET", manifest_uri.as_str()),
                ("POST", PEER_CONFIG_SYNC_EXPORT_PATH),
                ("POST", PEER_CONFIG_SYNC_APPLY_PATH),
            ] {
                let body = (method == "POST").then(|| json!({}));
                let (status, body) = call(&router, method, uri, body).await;
                assert_eq!(status, 403, "{access:?} {uri}");
                assert_eq!(body["error"], code, "{access:?} {uri}");
            }
            assert!(surface.calls.lock().unwrap().is_empty(), "{access:?}");
        }

        let surface = Arc::new(Recording::default());
        let router = router(Arc::clone(&surface), Some(Some(PeerLinkAccess::Full)));
        let (status, body) = call(&router, "GET", &manifest_uri, None).await;
        assert_eq!(status, 200);
        assert_eq!(body["environment_id"], "here");
        let export = json!({"domains": ["config"]});
        let (status, _) = call(
            &router,
            "POST",
            PEER_CONFIG_SYNC_EXPORT_PATH,
            Some(export.clone()),
        )
        .await;
        assert_eq!(status, 200);
        let apply = json!({"snapshot": {}, "domains": ["config"]});
        let (status, body) = call(
            &router,
            "POST",
            PEER_CONFIG_SYNC_APPLY_PATH,
            Some(apply.clone()),
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(body["outcome"], "completed");
        let calls = surface.calls.lock().unwrap().clone();
        assert_eq!(
            calls,
            vec![
                (
                    CONFIG_SYNC_MANIFEST_VIEW_ID.to_string(),
                    json!({"fresh": true})
                ),
                (CONFIG_SYNC_EXPORT_VIEW_ID.to_string(), export),
                (CONFIG_SYNC_APPLY_COMMAND_ID.to_string(), apply),
            ]
        );
    }

    #[tokio::test]
    async fn without_a_surface_the_routes_are_unavailable() {
        let router = peer_route_mount(PeerRouteConfig::default())
            .protected
            .layer(Extension(CallerGrant(Some(DeviceGrant {
                device_id: DeviceId::new("00112233445566778899aabbccddeeff").unwrap(),
                label: "laptop".into(),
                scopes: Vec::new(),
                peer_link: Some(PeerLinkAccess::Full),
                expires_at: None,
            }))));
        let (status, _) = call(&router, "GET", PEER_CONFIG_SYNC_MANIFEST_PATH, None).await;
        assert_eq!(status, 503);
    }
}
