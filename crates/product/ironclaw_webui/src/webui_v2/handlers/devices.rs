//! Which linked computer does what (`ironclaw_product_contracts::device_roles`):
//! the record this computer holds, and the person's choice of another.

use axum::Json;
use axum::extract::{Extension, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use ironclaw_product_contracts::device_roles::{
    DEVICE_ROLES_OFFER_COMMAND, DEVICE_ROLES_VIEW, DeviceRoles, MapDevices,
};
use ironclaw_product_contracts::surface::ProductSurfaceCaller;

use super::{invoke_product_command, query_product_view, require_operator_webui_config};
use crate::webui_v2::error::WebUiV2HttpError;
use crate::webui_v2::router::{WebUiV2Capabilities, WebUiV2State};

/// `GET /api/webchat/v2/operator/devices/roles`
pub async fn device_roles(
    State(state): State<WebUiV2State>,
    Extension(caller): Extension<ProductSurfaceCaller>,
    Extension(capabilities): Extension<WebUiV2Capabilities>,
) -> Result<Json<MapDevices>, WebUiV2HttpError> {
    require_operator_webui_config(capabilities)?;
    let view = DEVICE_ROLES_VIEW.descriptor();
    let devices =
        query_product_view(state.services(), caller, view, serde_json::json!({}), None).await?;
    Ok(Json(devices))
}

/// `POST /api/webchat/v2/operator/devices/roles`: the record held after,
/// with `409` when that is another than the offered one, which a newer
/// choice went before.
pub async fn offer_device_roles(
    State(state): State<WebUiV2State>,
    Extension(caller): Extension<ProductSurfaceCaller>,
    Extension(capabilities): Extension<WebUiV2Capabilities>,
    Json(offered): Json<DeviceRoles>,
) -> Result<Response, WebUiV2HttpError> {
    require_operator_webui_config(capabilities)?;
    let kept = invoke_product_command(
        state.services(),
        caller,
        DEVICE_ROLES_OFFER_COMMAND,
        offered,
    )
    .await?;
    let status = if kept.taken {
        StatusCode::OK
    } else {
        StatusCode::CONFLICT
    };
    Ok((status, Json(kept.devices)).into_response())
}
