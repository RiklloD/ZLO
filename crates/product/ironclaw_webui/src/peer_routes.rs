//! Routes for several machines working together
//! (`ironclaw_product_contracts::peer`).
//!
//! Receiving side (a linked environment calls in with its peer-link token):
//! - `POST /api/peer/v1/tools/{tool}` — run one orchestrator tool here. The
//!   caller must hold a peer-link grant; its access is narrowed by the
//!   calling agent's own mode (`mode_limit`), never widened.
//! - `GET /api/peer/v1/resources` — CPU/memory headroom, for load balancing.
//! - `DELETE /api/peer/v1/link` — the linking environment forgot its link:
//!   its own grant here is revoked.
//!
//! Peer-route answers carry the calling link's renewed expiry
//! (`PEER_LINK_EXPIRES_HEADER`; the grant slides on each use) so the linking
//! side keeps its record in step.
//!
//! Linking side (this machine's own clients, `access:manage`):
//! - `GET|POST /api/peer-links`, `DELETE /api/peer-links/{environment_id}`,
//!   `POST /api/peer-links/{environment_id}/preference`,
//!   `GET|POST /api/peer-links/{environment_id}/tasks` (what runs there for
//!   this machine, and ending one).
//!
//! Every client of this machine (any device it paired):
//! - `GET /api/agent-requests`, `POST /api/agent-requests/{request_id}` —
//!   secret and link requests agents raised, answerable from any device.
//!   Answering a link request also needs `access:manage`.

use std::sync::Arc;

use axum::extract::rejection::JsonRejection;
use axum::extract::{Extension, Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use ironclaw_host_api::action::NetworkMethod;
use ironclaw_host_api::ingress::BodyLimitPolicy;
use ironclaw_host_ingress::SplitRouteMount;
use ironclaw_product_contracts::environment_access::{
    DeviceGrant, DeviceScope, EnvironmentAccessService,
};
use ironclaw_product_contracts::peer::{
    AGENT_REQUEST_PATH, AGENT_REQUESTS_PATH, AgentRequestAnswer, AgentRequestError,
    AgentRequestService, LinkEnvironmentRequest, PEER_LINK_EXPIRES_HEADER, PEER_LINK_LIMITS_PATH,
    PEER_LINK_PATH, PEER_LINK_PREFERENCE_PATH, PEER_LINK_TASKS_PATH, PEER_LINKS_PATH,
    PEER_RESOURCES_PATH, PEER_SELF_PATH, PEER_TOOL_PATH, PeerCaller, PeerLinkError, PeerLinkList,
    PeerLinkPreferenceRequest, PeerLinkService, PeerLinkTaskEnd, PeerLinkTaskList, PeerToolHandler,
    PeerToolRequest,
};
use ironclaw_product_contracts::surface::ProductSurface;
use serde::Serialize;

use crate::device_scopes::{CallerGrant, scope_forbidden};
use crate::environment_access::{descriptor, operator_policy};

/// A `t3_files send` carries up to 8 MiB as base64 (about 10.7 MiB).
const TOOL_BODY_LIMIT: std::num::NonZeroU64 =
    std::num::NonZeroU64::new(12 * 1024 * 1024).expect("12 MiB != 0"); // safety: const-evaluated, literal non-zero
const SMALL_BODY_LIMIT: std::num::NonZeroU64 =
    std::num::NonZeroU64::new(80 * 1024).expect("80 KiB != 0"); // safety: const-evaluated, literal non-zero
const PEER_MAX_REQUESTS: std::num::NonZeroU32 = std::num::NonZeroU32::new(600).expect("600 != 0"); // safety: const-evaluated, literal non-zero
const READ_MAX_REQUESTS: std::num::NonZeroU32 = std::num::NonZeroU32::new(240).expect("240 != 0"); // safety: const-evaluated, literal non-zero
const MUTATION_MAX_REQUESTS: std::num::NonZeroU32 = std::num::NonZeroU32::new(60).expect("60 != 0"); // safety: const-evaluated, literal non-zero

/// What the multi-machine routes call. A `None` part answers `404`.
#[derive(Clone, Default)]
pub struct PeerRouteConfig {
    pub tools: Option<Arc<dyn PeerToolHandler>>,
    pub links: Option<Arc<dyn PeerLinkService>>,
    pub requests: Option<Arc<dyn AgentRequestService>>,
    /// This machine's device grants: a linked environment that forgot its
    /// link revokes its own grant here.
    pub access: Option<Arc<dyn EnvironmentAccessService>>,
    /// Local product surface for peer config-sync and peer thread-arrival routes.
    pub surface: Option<Arc<dyn ProductSurface>>,
}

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

fn request_error(e: AgentRequestError) -> Response {
    let (status, code) = match &e {
        AgentRequestError::NotFound => (StatusCode::NOT_FOUND, "not_found"),
        AgentRequestError::Closed => (StatusCode::CONFLICT, "request_closed"),
        AgentRequestError::Invalid(_) => (StatusCode::UNPROCESSABLE_ENTITY, "invalid_answer"),
        AgentRequestError::Unavailable => (StatusCode::SERVICE_UNAVAILABLE, "unavailable"),
    };
    error(status, code, e.to_string())
}

fn grant_of(grant: Option<Extension<CallerGrant>>) -> CallerGrant {
    grant.map(|Extension(g)| g).unwrap_or(CallerGrant(None))
}

/// Build the mount (every route bearer-authenticated).
pub fn peer_route_mount(config: PeerRouteConfig) -> SplitRouteMount {
    let state = Arc::new(config);
    let (sync_router, sync_descriptors) = crate::peer_sync_routes::routes();
    let (move_router, move_descriptors) = crate::peer_move_routes::routes();
    let protected = Router::new()
        .route(PEER_TOOL_PATH, post(peer_tool))
        .route(PEER_RESOURCES_PATH, get(peer_resources))
        .route(PEER_SELF_PATH, delete(peer_forgot_link))
        .route(PEER_LINKS_PATH, get(list_links).post(link))
        .route(PEER_LINK_PATH, delete(forget_link))
        .route(PEER_LINK_PREFERENCE_PATH, post(set_preference))
        .route(
            PEER_LINK_TASKS_PATH,
            get(list_link_tasks).post(end_link_task),
        )
        .route(
            PEER_LINK_LIMITS_PATH,
            get(read_link_limits).post(set_link_limits),
        )
        .route(AGENT_REQUESTS_PATH, get(list_requests))
        .route(AGENT_REQUEST_PATH, post(answer_request))
        .merge(sync_router)
        .merge(move_router)
        .with_state(state);
    let mut descriptors = route_descriptors();
    descriptors.extend(sync_descriptors);
    descriptors.extend(move_descriptors);
    SplitRouteMount::new(protected, Router::new(), descriptors)
}

async fn peer_tool(
    State(state): State<Arc<PeerRouteConfig>>,
    grant: Option<Extension<CallerGrant>>,
    Path(tool): Path<String>,
    body: Result<Json<PeerToolRequest>, JsonRejection>,
) -> Response {
    let Some(tools) = state.tools.as_ref() else {
        return not_found();
    };
    let Some(device) = grant_of(grant).0 else {
        return error(
            StatusCode::FORBIDDEN,
            "peer_link_required",
            "Only a linked environment calls this route.",
        );
    };
    let Some(link_access) = device.peer_link else {
        return error(
            StatusCode::FORBIDDEN,
            "peer_link_required",
            "This device is not a peer link. Link the environment instead.",
        );
    };
    let Ok(Json(request)) = body else {
        return bad_body();
    };
    if !tool.starts_with("t3_") || tool.len() > 64 {
        return not_found();
    }
    // Whose request it is decides whether it is answered: a link speaks for
    // the computer it was paired from, not for another one.
    if let Some(sender) = &request.devices {
        match crate::peer_move_routes::paired_environment(&state, &device).await {
            Err(response) => return response,
            Ok(Some(paired)) if paired != sender.here.as_str() => {
                return error(
                    StatusCode::FORBIDDEN,
                    "peer_refused",
                    "The request names a different computer than this link.",
                );
            }
            Ok(_) => {}
        }
    }
    let caller = PeerCaller {
        device_id: device.device_id.clone(),
        label: device.label.clone(),
        // The agent's own mode only ever narrows the link's access.
        access: link_access.min(request.mode_limit),
        caller_key: request.caller_key.chars().take(64).collect(),
        // What the call starts here runs unattended when the calling run
        // did, or when the sender did not say (a peer that predates the
        // mark): fail closed.
        unattended: request.reads_unattended(),
        devices: request.devices,
    };
    let answer = Json(tools.call_peer_tool(caller, &tool, request.input).await).into_response();
    with_expiry(answer, &device)
}

/// A peer link's answer says when its grant expires after this use.
fn with_expiry(mut response: Response, grant: &DeviceGrant) -> Response {
    if grant.peer_link.is_none() {
        return response;
    }
    if let Some(at) = grant.expires_at
        && let Ok(value) = axum::http::HeaderValue::from_str(&at.to_rfc3339())
    {
        response
            .headers_mut()
            .insert(PEER_LINK_EXPIRES_HEADER, value);
    }
    response
}

/// The linking environment forgot this link: revoke its own grant.
async fn peer_forgot_link(
    State(state): State<Arc<PeerRouteConfig>>,
    grant: Option<Extension<CallerGrant>>,
) -> Response {
    let Some(access) = state.access.as_ref() else {
        return not_found();
    };
    let Some(device) = grant_of(grant).0.filter(|g| g.peer_link.is_some()) else {
        return error(
            StatusCode::FORBIDDEN,
            "peer_link_required",
            "Only a linked environment ends its own link.",
        );
    };
    match access.revoke_device(&device.device_id).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => {
            tracing::debug!(error = %e, "peer link self-revoke failed");
            error(
                StatusCode::SERVICE_UNAVAILABLE,
                "unavailable",
                "The link could not be ended here right now.",
            )
        }
    }
}

async fn peer_resources(
    State(state): State<Arc<PeerRouteConfig>>,
    grant: Option<Extension<CallerGrant>>,
) -> Response {
    let Some(tools) = state.tools.as_ref() else {
        return not_found();
    };
    let grant = grant_of(grant);
    let peer = grant.0.as_ref().is_some_and(|g| g.peer_link.is_some());
    if !peer && !grant.allows(DeviceScope::OrchestrationRead) {
        return scope_forbidden(DeviceScope::OrchestrationRead);
    }
    let answer = Json(tools.resources().await).into_response();
    match grant.0.as_ref() {
        Some(device) => with_expiry(answer, device),
        None => answer,
    }
}

async fn list_links(State(state): State<Arc<PeerRouteConfig>>) -> Response {
    let Some(links) = state.links.as_ref() else {
        return not_found();
    };
    match links.links().await {
        Ok(links) => Json(PeerLinkList { links }).into_response(),
        Err(e) => link_error(e),
    }
}

async fn link(
    State(state): State<Arc<PeerRouteConfig>>,
    grant: Option<Extension<CallerGrant>>,
    body: Result<Json<LinkEnvironmentRequest>, JsonRejection>,
) -> Response {
    let Some(links) = state.links.as_ref() else {
        return not_found();
    };
    if grant_of(grant).0.is_some_and(|g| g.peer_link.is_some()) {
        return error(
            StatusCode::FORBIDDEN,
            "peer_link_refused",
            "A linked environment cannot use this machine's own links.",
        );
    }
    let Ok(Json(request)) = body else {
        return bad_body();
    };
    match links.link(request).await {
        Ok(link) => Json(link).into_response(),
        Err(e) => link_error(e),
    }
}

async fn forget_link(
    State(state): State<Arc<PeerRouteConfig>>,
    Path(environment_id): Path<String>,
) -> Response {
    let Some(links) = state.links.as_ref() else {
        return not_found();
    };
    match links.forget(&environment_id).await {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => not_found(),
        Err(e) => link_error(e),
    }
}

async fn set_preference(
    State(state): State<Arc<PeerRouteConfig>>,
    Path(environment_id): Path<String>,
    body: Result<Json<PeerLinkPreferenceRequest>, JsonRejection>,
) -> Response {
    let Some(links) = state.links.as_ref() else {
        return not_found();
    };
    let Ok(Json(request)) = body else {
        return bad_body();
    };
    match links
        .set_preference(&environment_id, request.preference)
        .await
    {
        Ok(link) => Json(link).into_response(),
        Err(e) => link_error(e),
    }
}

/// One `t3_task` call on a linked environment, made for the person at this
/// machine (not for an agent's thread).
async fn link_task_call(
    links: &Arc<dyn PeerLinkService>,
    environment_id: &str,
    input: serde_json::Value,
) -> Result<serde_json::Value, Response> {
    let origin_label = match links.local_environment().await {
        Ok((_, label)) => label,
        Err(_) => String::new(),
    };
    let request = PeerToolRequest {
        input,
        mode_limit: ironclaw_product_contracts::environment_access::PeerLinkAccess::Operate,
        caller_key: "operator".to_string(),
        origin_label,
        unattended: Some(false),
        devices: None,
    };
    let answer = links
        .call_tool(environment_id, "t3_task", request)
        .await
        .map_err(link_error)?;
    if answer["ok"] == serde_json::Value::Bool(false) {
        // The other environment's own sentence, or that it has no such list.
        let message = answer["message"]
            .as_str()
            .unwrap_or("That computer does not list its tasks.")
            .to_string();
        return Err(error(StatusCode::CONFLICT, "peer_refused", message));
    }
    Ok(answer)
}

async fn list_link_tasks(
    State(state): State<Arc<PeerRouteConfig>>,
    Path(environment_id): Path<String>,
) -> Response {
    let Some(links) = state.links.as_ref() else {
        return not_found();
    };
    match link_task_call(
        links,
        &environment_id,
        serde_json::json!({"action": "list"}),
    )
    .await
    {
        // An answer that does not read as a list shows as an empty one.
        Ok(answer) => Json(
            serde_json::from_value::<PeerLinkTaskList>(answer).unwrap_or_default(), // silent-ok: a peer's malformed list is shown as nothing running
        )
        .into_response(),
        Err(response) => response,
    }
}

async fn end_link_task(
    State(state): State<Arc<PeerRouteConfig>>,
    Path(environment_id): Path<String>,
    body: Result<Json<PeerLinkTaskEnd>, JsonRejection>,
) -> Response {
    let Some(links) = state.links.as_ref() else {
        return not_found();
    };
    let Ok(Json(request)) = body else {
        return bad_body();
    };
    let input = serde_json::json!({"action": "end", "task_id": request.task_id});
    match link_task_call(links, &environment_id, input).await {
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
        Err(response) => response,
    }
}

async fn read_link_limits(
    State(state): State<Arc<PeerRouteConfig>>,
    Path(environment_id): Path<String>,
) -> Response {
    link_limits(
        &state,
        &environment_id,
        serde_json::json!({"action": "limits"}),
    )
    .await
}

async fn set_link_limits(
    State(state): State<Arc<PeerRouteConfig>>,
    Path(environment_id): Path<String>,
    body: Result<Json<ironclaw_product_contracts::peer::PeerLinkLimitsChange>, JsonRejection>,
) -> Response {
    let Ok(Json(change)) = body else {
        return bad_body();
    };
    let mut input = serde_json::json!({"action": "limits"});
    if let Some(max) = change.max_machine {
        input["max_machine"] = if max == "any" {
            serde_json::Value::Null
        } else {
            serde_json::json!(max)
        };
    }
    if let Some(cap) = change.cap_usd {
        input["cap_usd"] = if cap <= 0.0 {
            serde_json::Value::Null
        } else {
            serde_json::json!(cap)
        };
    }
    link_limits(&state, &environment_id, input).await
}

/// `t3_task action="limits"` on the link, answered as [`PeerLinkLimits`].
async fn link_limits(
    state: &PeerRouteConfig,
    environment_id: &str,
    input: serde_json::Value,
) -> Response {
    let Some(links) = state.links.as_ref() else {
        return not_found();
    };
    match link_task_call(links, environment_id, input).await {
        Ok(answer) => Json(
            serde_json::from_value::<ironclaw_product_contracts::peer::PeerLinkLimits>(answer)
                .unwrap_or_default(), // silent-ok: a peer's malformed answer shows as no limits
        )
        .into_response(),
        Err(response) => response,
    }
}

async fn list_requests(State(state): State<Arc<PeerRouteConfig>>) -> Response {
    let Some(requests) = state.requests.as_ref() else {
        return not_found();
    };
    match requests.pending_requests().await {
        Ok(list) => Json(list).into_response(),
        Err(e) => request_error(e),
    }
}

async fn answer_request(
    State(state): State<Arc<PeerRouteConfig>>,
    grant: Option<Extension<CallerGrant>>,
    Path(request_id): Path<String>,
    body: Result<Json<AgentRequestAnswer>, JsonRejection>,
) -> Response {
    let Some(requests) = state.requests.as_ref() else {
        return not_found();
    };
    let Ok(Json(answer)) = body else {
        return bad_body();
    };
    let grant = grant_of(grant);
    if grant.0.as_ref().is_some_and(|g| g.peer_link.is_some()) {
        return error(
            StatusCode::FORBIDDEN,
            "peer_link_refused",
            "Only this machine's own devices answer its requests.",
        );
    }
    if matches!(answer, AgentRequestAnswer::Link { .. }) && !grant.allows(DeviceScope::AccessManage)
    {
        return scope_forbidden(DeviceScope::AccessManage);
    }
    match requests.answer_request(&request_id, answer).await {
        Ok(view) => Json(view).into_response(),
        Err(e) => request_error(e),
    }
}

pub(crate) fn route_descriptors() -> Vec<ironclaw_host_api::ingress::IngressRouteDescriptor> {
    let limited = |max_bytes| BodyLimitPolicy::Limited { max_bytes };
    vec![
        descriptor(
            "webui.peer.tool",
            NetworkMethod::Post,
            PEER_TOOL_PATH,
            operator_policy(limited(TOOL_BODY_LIMIT), PEER_MAX_REQUESTS),
        ),
        descriptor(
            "webui.peer.resources",
            NetworkMethod::Get,
            PEER_RESOURCES_PATH,
            operator_policy(BodyLimitPolicy::NoBody, READ_MAX_REQUESTS),
        ),
        descriptor(
            "webui.peer.self_forget",
            NetworkMethod::Delete,
            PEER_SELF_PATH,
            operator_policy(BodyLimitPolicy::NoBody, MUTATION_MAX_REQUESTS),
        ),
        descriptor(
            "webui.peer.links_list",
            NetworkMethod::Get,
            PEER_LINKS_PATH,
            operator_policy(BodyLimitPolicy::NoBody, READ_MAX_REQUESTS),
        ),
        descriptor(
            "webui.peer.link",
            NetworkMethod::Post,
            PEER_LINKS_PATH,
            operator_policy(limited(SMALL_BODY_LIMIT), MUTATION_MAX_REQUESTS),
        ),
        descriptor(
            "webui.peer.link_forget",
            NetworkMethod::Delete,
            PEER_LINK_PATH,
            operator_policy(BodyLimitPolicy::NoBody, MUTATION_MAX_REQUESTS),
        ),
        descriptor(
            "webui.peer.link_preference",
            NetworkMethod::Post,
            PEER_LINK_PREFERENCE_PATH,
            operator_policy(limited(SMALL_BODY_LIMIT), MUTATION_MAX_REQUESTS),
        ),
        descriptor(
            "webui.peer.link_tasks",
            NetworkMethod::Get,
            PEER_LINK_TASKS_PATH,
            operator_policy(BodyLimitPolicy::NoBody, READ_MAX_REQUESTS),
        ),
        descriptor(
            "webui.peer.link_task_end",
            NetworkMethod::Post,
            PEER_LINK_TASKS_PATH,
            operator_policy(limited(SMALL_BODY_LIMIT), MUTATION_MAX_REQUESTS),
        ),
        descriptor(
            "webui.peer.link_limits",
            NetworkMethod::Get,
            PEER_LINK_LIMITS_PATH,
            operator_policy(BodyLimitPolicy::NoBody, READ_MAX_REQUESTS),
        ),
        descriptor(
            "webui.peer.link_limits_set",
            NetworkMethod::Post,
            PEER_LINK_LIMITS_PATH,
            operator_policy(limited(SMALL_BODY_LIMIT), MUTATION_MAX_REQUESTS),
        ),
        descriptor(
            "webui.agent_requests.list",
            NetworkMethod::Get,
            AGENT_REQUESTS_PATH,
            operator_policy(BodyLimitPolicy::NoBody, READ_MAX_REQUESTS),
        ),
        descriptor(
            "webui.agent_requests.answer",
            NetworkMethod::Post,
            AGENT_REQUEST_PATH,
            operator_policy(limited(SMALL_BODY_LIMIT), MUTATION_MAX_REQUESTS),
        ),
    ]
}
