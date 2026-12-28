//! Peer-authenticated thread-arrival route (`/api/peer/v1/thread-arrivals`)
//! and one-shot WebUI/mobile move route (`POST /api/webchat/v2/threads/{thread_id}/move`).
//!
//! - `POST /api/peer/v1/thread-arrivals` — one part of a thread another of
//!   the owner's computers carries here over its peer link
//!   (`crate::peer_carry`). Only an `operate` or `full` link may send, and
//!   only as the computer it is: the request's `from_environment_id` must be
//!   the environment the link's grant was paired from.
//! - `POST /api/webchat/v2/threads/{thread_id}/move` — this machine's own
//!   client (`orchestration:operate`) asks its backend to carry a thread to
//!   a linked computer (`{"environment": "<id or label>"}`) in one call.

use std::num::NonZeroU32;
use std::sync::Arc;

use axum::extract::rejection::JsonRejection;
use axum::extract::{DefaultBodyLimit, Extension, Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use ironclaw_host_api::action::NetworkMethod;
use ironclaw_host_api::ingress::{BodyLimitPolicy, IngressRouteDescriptor};
use ironclaw_product_contracts::environment_access::{DeviceGrant, DeviceScope, PeerLinkAccess};
use ironclaw_product_contracts::peer::{
    PEER_LINK_EXPIRES_HEADER, PEER_THREAD_ARRIVALS_PATH, PeerLinkError,
    WEBUI_V2_THREAD_MOVE_TO_PEER_PATH,
};
use ironclaw_product_contracts::surface::ProductSurfaceCaller;
use ironclaw_product_contracts::thread_move::{
    THREAD_MOVE_IMPORT_COMMAND, ThreadMoveImportRequest,
};
use serde::{Deserialize, Serialize};

use crate::device_scopes::{CallerGrant, scope_forbidden};
use crate::environment_access::{descriptor, operator_policy};
use crate::peer_routes::PeerRouteConfig;
use crate::webui_v2::WebUiV2HttpError;

/// One part: rows bounded at the export's part size, or one carried file
/// (`THREAD_MOVE_MAX_FILE_BASE64`), as the WebUI arrival route allows.
const ARRIVAL_BODY_BYTES: u64 = 4 * 1024 * 1024;
const MOVE_BODY_BYTES: u64 = 16 * 1024;
/// A long thread is many parts, each its own request.
const ARRIVAL_MAX_REQUESTS: NonZeroU32 = NonZeroU32::new(600).expect("600 != 0"); // safety: const-evaluated, literal non-zero
const MOVE_MAX_REQUESTS: NonZeroU32 = NonZeroU32::new(30).expect("30 != 0"); // safety: const-evaluated, literal non-zero

#[derive(Serialize)]
struct ErrorBody {
    error: &'static str,
    message: String,
}

fn error(status: StatusCode, code: &'static str, message: impl Into<String>) -> Response {
    (
        status,
        Json(ErrorBody {
            error: code,
            message: message.into(),
        }),
    )
        .into_response()
}

fn not_found() -> Response {
    error(StatusCode::NOT_FOUND, "not_found", "Not found.")
}

fn bad_body() -> Response {
    error(
        StatusCode::BAD_REQUEST,
        "invalid_request",
        "The request body is not valid.",
    )
}

fn refused(message: impl Into<String>) -> Response {
    error(StatusCode::FORBIDDEN, "peer_refused", message)
}

fn link_error(e: PeerLinkError) -> Response {
    let status = match &e {
        PeerLinkError::NotLinked(_) => StatusCode::NOT_FOUND,
        PeerLinkError::Revoked(_) | PeerLinkError::Refused(_) => StatusCode::FORBIDDEN,
        PeerLinkError::Unreachable(_) => StatusCode::BAD_GATEWAY,
        PeerLinkError::Invalid(_) => StatusCode::BAD_REQUEST,
        PeerLinkError::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
    };
    error(status, e.code(), e.to_string())
}

/// The peer link's renewed expiry rides on its answer (as on every peer route).
fn with_expiry(mut response: Response, grant: &DeviceGrant) -> Response {
    if let Some(at) = grant.expires_at
        && let Ok(value) = axum::http::HeaderValue::from_str(&at.to_rfc3339())
    {
        response
            .headers_mut()
            .insert(PEER_LINK_EXPIRES_HEADER, value);
    }
    response
}

pub(crate) fn routes() -> (Router<Arc<PeerRouteConfig>>, Vec<IngressRouteDescriptor>) {
    let limited = |bytes| BodyLimitPolicy::Limited {
        max_bytes: std::num::NonZeroU64::new(bytes).unwrap_or(std::num::NonZeroU64::MIN),
    };
    let router = Router::new()
        .route(
            PEER_THREAD_ARRIVALS_PATH,
            post(thread_arrival).layer(DefaultBodyLimit::max(ARRIVAL_BODY_BYTES as usize)),
        )
        .route(
            WEBUI_V2_THREAD_MOVE_TO_PEER_PATH,
            post(move_to_peer).layer(DefaultBodyLimit::max(MOVE_BODY_BYTES as usize)),
        );
    let descriptors = vec![
        descriptor(
            "webui.peer.thread_arrival",
            NetworkMethod::Post,
            PEER_THREAD_ARRIVALS_PATH,
            operator_policy(limited(ARRIVAL_BODY_BYTES), ARRIVAL_MAX_REQUESTS),
        ),
        descriptor(
            "webui.v2.thread_move_to_peer",
            NetworkMethod::Post,
            WEBUI_V2_THREAD_MOVE_TO_PEER_PATH,
            operator_policy(limited(MOVE_BODY_BYTES), MOVE_MAX_REQUESTS),
        ),
    ];
    (router, descriptors)
}

/// The environment the device `grant` was paired from, as it said then.
pub(crate) async fn paired_environment(
    state: &PeerRouteConfig,
    grant: &DeviceGrant,
) -> Result<Option<String>, Response> {
    let Some(access) = state.access.as_ref() else {
        return Ok(None);
    };
    let devices = access.list_devices(None).await.map_err(|e| {
        tracing::debug!(error = %e, "peer route: device list unavailable");
        error(
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
            "This computer cannot check the link right now.",
        )
    })?;
    Ok(devices
        .devices
        .into_iter()
        .find(|d| d.device_id == grant.device_id.as_str() && d.revoked_at.is_none())
        .and_then(|d| d.environment_id))
}

async fn thread_arrival(
    State(state): State<Arc<PeerRouteConfig>>,
    grant: Option<Extension<CallerGrant>>,
    caller: Option<Extension<ProductSurfaceCaller>>,
    body: Result<Json<ThreadMoveImportRequest>, JsonRejection>,
) -> Response {
    let Some(surface) = state.surface.as_ref() else {
        return not_found();
    };
    let Some(device) = grant.and_then(|Extension(g)| g.0) else {
        return error(
            StatusCode::FORBIDDEN,
            "peer_link_required",
            "Only a linked environment calls this route.",
        );
    };
    match device.peer_link {
        None => {
            return error(
                StatusCode::FORBIDDEN,
                "peer_link_required",
                "This device is not a peer link. Link the environment instead.",
            );
        }
        Some(PeerLinkAccess::ReadOnly) => {
            return refused(format!(
                "The link from {} is read only, which does not allow moving threads here.",
                device.label
            ));
        }
        Some(PeerLinkAccess::Operate | PeerLinkAccess::Full) => {}
    }
    let Ok(Json(request)) = body else {
        return bad_body();
    };
    // A link sends only as the computer it was paired from: the arrival's
    // idempotency (and the "moved from" it shows) keys on this id. Fail
    // closed when the pairing named none.
    match paired_environment(&state, &device).await {
        Err(response) => return response,
        Ok(Some(paired)) if paired == request.from_environment_id => {}
        Ok(Some(_)) => {
            return refused("The thread names a different computer than this link.");
        }
        Ok(None) => {
            return refused("This link does not say which computer it is. Link it again.");
        }
    }
    let Some(Extension(caller)) = caller else {
        return error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            "The request has no caller.",
        );
    };
    let answer =
        crate::peer_carry::invoke_local(surface, &caller, THREAD_MOVE_IMPORT_COMMAND, request)
            .await;
    let response = match answer {
        Ok(value) => Json(value).into_response(),
        Err(e) => WebUiV2HttpError::from(e).into_response(),
    };
    with_expiry(response, &device)
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct MoveBody {
    environment: String,
}

async fn move_to_peer(
    State(state): State<Arc<PeerRouteConfig>>,
    grant: Option<Extension<CallerGrant>>,
    Path(thread_id): Path<String>,
    body: Result<Json<MoveBody>, JsonRejection>,
) -> Response {
    let Some(links) = state.links.as_ref() else {
        return not_found();
    };
    let grant = grant.map(|Extension(g)| g).unwrap_or(CallerGrant(None));
    if grant.0.as_ref().is_some_and(|g| g.peer_link.is_some()) {
        return refused("A linked environment cannot move this machine's threads.");
    }
    if !grant.allows(DeviceScope::OrchestrationOperate) {
        return scope_forbidden(DeviceScope::OrchestrationOperate);
    }
    let Ok(Json(body)) = body else {
        return bad_body();
    };
    match links.carry_thread(&thread_id, &body.environment).await {
        Ok(value) => Json(value).into_response(),
        Err(e) => link_error(e),
    }
}

#[cfg(test)]
#[path = "peer_move_tests.rs"]
mod tests;
