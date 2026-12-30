//! Mission Control routes (`GET /api/webchat/v2/mission/*` and `POST /api/webchat/v2/mission/*`).
//!
//! Each handler forwards to one `ironclaw_product_contracts::mission`
//! descriptor for the authenticated caller; the SSE stream shares the
//! per-caller SSE capacity pool with `inbox/events`.

use std::convert::Infallible;
use std::time::Duration;

use axum::Json;
use axum::extract::{Extension, Query, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use futures::Stream;
use ironclaw_product_contracts::app_settings::{APP_SETTINGS_ANSWER_COMMAND, AppSettingsAnswer};
use ironclaw_product_contracts::mission::*;
use ironclaw_product_contracts::nova_model::{
    NOVA_MODEL_SET_COMMAND, NOVA_MODEL_VIEW, NovaModelChoice, NovaModelView,
};
use ironclaw_product_contracts::surface::{
    BoundProductSurface, ProductSurfaceCaller, ProductSurfaceStreamRequest,
    ProductSurfaceStreamResponse,
};
use serde_json::Value;

use super::inbox::json_with_etag;
use super::{
    StreamEventsQuery, invoke_product_command, query_product_view, sse_capacity_rejected,
    sse_error_event, stream_connection_id,
};
use crate::device_scopes::{CallerGrant, device_of};
use crate::webui_v2::error::WebUiV2HttpError;
use crate::webui_v2::router::WebUiV2State;
use crate::webui_v2::sse_capacity::{SSE_MAX_LIFETIME, SseAcquireResult, SseSlot};

const MISSION_SSE_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(25);
const MISSION_HINT_EVENT_NAME: &str = "mission_hint";

/// `GET /api/webchat/v2/mission/map` — full Mission Control tree in one response.
///
/// It holds every project the caller has and is re-read on almost every hint,
/// so like the inbox it carries an `ETag` and answers `If-None-Match` with a
/// bodyless `304`.
pub async fn mission_map(
    State(state): State<WebUiV2State>,
    Extension(caller): Extension<ProductSurfaceCaller>,
    headers: HeaderMap,
) -> Result<Response, WebUiV2HttpError> {
    let value: Value = query_product_view(
        state.services(),
        caller,
        MISSION_MAP_VIEW.descriptor(),
        serde_json::json!({}),
        None,
    )
    .await?;
    json_with_etag(&value, headers.get(header::IF_NONE_MATCH))
}

/// `GET /api/webchat/v2/mission/attention` — backend-joined "needs you" queue.
pub async fn mission_attention(
    State(state): State<WebUiV2State>,
    Extension(caller): Extension<ProductSurfaceCaller>,
) -> Result<Json<Value>, WebUiV2HttpError> {
    Ok(Json(
        query_product_view(
            state.services(),
            caller,
            MISSION_ATTENTION_VIEW.descriptor(),
            serde_json::json!({}),
            None,
        )
        .await?,
    ))
}

/// `GET /api/webchat/v2/mission/ledger` — paginated searchable settled history.
pub async fn mission_ledger(
    State(state): State<WebUiV2State>,
    Extension(caller): Extension<ProductSurfaceCaller>,
    Query(query): Query<MissionLedgerRequest>,
) -> Result<Json<Value>, WebUiV2HttpError> {
    let input = serde_json::to_value(query).map_err(|error| {
        tracing::warn!(%error, "failed to encode mission ledger query");
        WebUiV2HttpError::from(ironclaw_product_contracts::surface::ProductSurfaceError::internal())
    })?;
    Ok(Json(
        query_product_view(
            state.services(),
            caller,
            MISSION_LEDGER_VIEW.descriptor(),
            input,
            None,
        )
        .await?,
    ))
}

/// `GET /api/webchat/v2/mission/events` — caller-scoped SSE stream of typed
/// Mission Control hints (`structure`, `attention`, `outcome`, `activity`, `present`).
pub async fn mission_events(
    State(state): State<WebUiV2State>,
    Extension(caller): Extension<ProductSurfaceCaller>,
    grant: Option<Extension<CallerGrant>>,
    Query(query): Query<StreamEventsQuery>,
) -> Result<Response, WebUiV2HttpError> {
    let connection_id = stream_connection_id(query.connection_id.as_deref());
    let slot = match state.inbox_sse_capacity().try_acquire_ordered(
        &caller.tenant_id,
        &caller.user_id,
        device_of(&grant),
        connection_id,
        connection_id.and(query.connection_generation),
    ) {
        SseAcquireResult::Acquired(slot) => slot,
        SseAcquireResult::AtCapacity { refundable } => {
            return Ok(sse_capacity_rejected(refundable));
        }
        SseAcquireResult::StaleGeneration => {
            return Ok(StatusCode::NO_CONTENT.into_response());
        }
    };
    let surface = BoundProductSurface::new(state.services().clone(), caller);
    let opened = surface
        .stream_events(ProductSurfaceStreamRequest {
            stream_id: Some(MISSION_EVENTS_STREAM_ID.to_string()),
            after_cursor: None,
        })
        .await
        .map_err(WebUiV2HttpError::from)?;
    let stream = build_mission_sse_stream(opened, slot);
    let mut response = Sse::new(stream)
        .keep_alive(KeepAlive::new().interval(MISSION_SSE_KEEPALIVE_INTERVAL))
        .into_response();
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-cache, no-transform"),
    );
    response.headers_mut().insert(
        HeaderName::from_static("x-accel-buffering"),
        HeaderValue::from_static("no"),
    );
    Ok(response)
}

fn build_mission_sse_stream(
    mut opened: ProductSurfaceStreamResponse,
    slot: SseSlot,
) -> impl Stream<Item = Result<Event, Infallible>> {
    async_stream::stream! {
        let mut slot_guard = slot;
        let started_at = tokio::time::Instant::now();

        yield Ok(Event::default().comment("connected"));

        for raw in std::mem::take(&mut opened.events) {
            if let Ok(payload) = serde_json::to_string(&raw) {
                yield Ok(Event::default().event(MISSION_HINT_EVENT_NAME).data(payload));
            }
        }
        let Some(subscription) = opened.subscription.take() else {
            return;
        };

        loop {
            let remaining = SSE_MAX_LIFETIME.saturating_sub(started_at.elapsed());
            if remaining.is_zero() {
                return;
            }
            let next = tokio::select! {
                biased;
                _ = slot_guard.cancelled() => return,
                result = tokio::time::timeout(remaining, subscription.next()) => result,
            };
            let response = match next {
                Ok(Some(Ok(response))) => response,
                Ok(Some(Err(error))) => {
                    yield Ok(sse_error_event(error));
                    return;
                }
                Ok(None) | Err(_) => return,
            };
            for raw in response.events {
                if let Ok(payload) = serde_json::to_string(&raw) {
                    yield Ok(Event::default().event(MISSION_HINT_EVENT_NAME).data(payload));
                }
            }
        }
    }
}

/// `POST /api/webchat/v2/mission/attention/mark`
pub async fn mission_attention_mark(
    State(state): State<WebUiV2State>,
    Extension(caller): Extension<ProductSurfaceCaller>,
    Json(body): Json<MissionAttentionMarkRequest>,
) -> Result<Json<MissionAck>, WebUiV2HttpError> {
    Ok(Json(
        invoke_product_command(
            state.services(),
            caller,
            MISSION_MARK_ATTENTION_COMMAND,
            body,
        )
        .await?,
    ))
}

/// `POST /api/webchat/v2/mission/projects/read`
pub async fn mission_project_read(
    State(state): State<WebUiV2State>,
    Extension(caller): Extension<ProductSurfaceCaller>,
    Json(body): Json<MissionMarkReadRequest>,
) -> Result<Json<MissionAck>, WebUiV2HttpError> {
    Ok(Json(
        invoke_product_command(state.services(), caller, MISSION_MARK_READ_COMMAND, body).await?,
    ))
}

/// `POST /api/webchat/v2/mission/projects/settle`
pub async fn mission_project_settle(
    State(state): State<WebUiV2State>,
    Extension(caller): Extension<ProductSurfaceCaller>,
    Json(body): Json<MissionSettleRequest>,
) -> Result<Json<MissionAck>, WebUiV2HttpError> {
    Ok(Json(
        invoke_product_command(state.services(), caller, MISSION_SETTLE_COMMAND, body).await?,
    ))
}

/// `POST /api/webchat/v2/mission/keep`
pub async fn mission_keep(
    State(state): State<WebUiV2State>,
    Extension(caller): Extension<ProductSurfaceCaller>,
    Json(body): Json<MissionKeepRequest>,
) -> Result<Json<MissionAck>, WebUiV2HttpError> {
    Ok(Json(
        invoke_product_command(state.services(), caller, MISSION_KEEP_COMMAND, body).await?,
    ))
}

/// `POST /api/webchat/v2/mission/start`
pub async fn mission_start(
    State(state): State<WebUiV2State>,
    Extension(caller): Extension<ProductSurfaceCaller>,
    Json(body): Json<MissionStartRequest>,
) -> Result<Json<MissionStartResponse>, WebUiV2HttpError> {
    Ok(Json(
        invoke_product_command(state.services(), caller, MISSION_START_COMMAND, body).await?,
    ))
}

/// `GET /api/webchat/v2/mission/nova/model`: what Nova runs on, and could.
pub async fn mission_nova_model(
    State(state): State<WebUiV2State>,
    Extension(caller): Extension<ProductSurfaceCaller>,
) -> Result<Json<NovaModelView>, WebUiV2HttpError> {
    Ok(Json(
        query_product_view(
            state.services(),
            caller,
            NOVA_MODEL_VIEW.descriptor(),
            serde_json::json!({}),
            None,
        )
        .await?,
    ))
}

/// `POST /api/webchat/v2/mission/nova/model`: from her next message on.
pub async fn mission_nova_model_set(
    State(state): State<WebUiV2State>,
    Extension(caller): Extension<ProductSurfaceCaller>,
    Json(body): Json<NovaModelChoice>,
) -> Result<Json<NovaModelView>, WebUiV2HttpError> {
    Ok(Json(
        invoke_product_command(state.services(), caller, NOVA_MODEL_SET_COMMAND, body).await?,
    ))
}

/// `POST /api/webchat/v2/mission/nova/thread`
pub async fn mission_nova_thread(
    State(state): State<WebUiV2State>,
    Extension(caller): Extension<ProductSurfaceCaller>,
    body: Option<Json<MissionNovaThreadRequest>>,
) -> Result<Json<MissionNovaThreadResponse>, WebUiV2HttpError> {
    // An app that sends no body says nothing of where the person is.
    let body = body.map_or_else(MissionNovaThreadRequest::default, |Json(body)| body);
    Ok(Json(
        invoke_product_command(state.services(), caller, MISSION_NOVA_THREAD_COMMAND, body).await?,
    ))
}

/// `POST /api/webchat/v2/mission/present`
pub async fn mission_present(
    State(state): State<WebUiV2State>,
    Extension(caller): Extension<ProductSurfaceCaller>,
    Json(body): Json<MissionPresentDirective>,
) -> Result<Json<MissionAck>, WebUiV2HttpError> {
    Ok(Json(
        invoke_product_command(state.services(), caller, MISSION_PRESENT_COMMAND, body).await?,
    ))
}

/// `POST /api/webchat/v2/app/settings/answer`
pub async fn app_settings_answer(
    State(state): State<WebUiV2State>,
    Extension(caller): Extension<ProductSurfaceCaller>,
    Json(body): Json<AppSettingsAnswer>,
) -> Result<Json<MissionAck>, WebUiV2HttpError> {
    Ok(Json(
        invoke_product_command(state.services(), caller, APP_SETTINGS_ANSWER_COMMAND, body).await?,
    ))
}
