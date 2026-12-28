//! Which linked computer does what, for the app: the record this computer
//! holds, and the person's choice of another
//! (`ironclaw_product_contracts::device_roles`). What follows from it is the
//! engine's (`ironclaw_orchestrator::device_roles`).

use std::sync::Arc;

use ironclaw_orchestrator::device_roles::DevicePart;
use ironclaw_orchestrator::engine::Engine;
use ironclaw_orchestrator::error::OrchestratorError;
use ironclaw_product_contracts::device_roles::{
    DeviceRoles, DeviceRolesError, DeviceRolesService, MapDevices, RolesOffered,
};
use ironclaw_product_contracts::environment_access::EnvironmentId;
use ironclaw_product_contracts::mission::MissionHintKind;
use ironclaw_product_contracts::surface::{
    ProductSurfaceCaller, ProductSurfaceError, ProductSurfaceErrorCode,
    ProductSurfaceValidationCode,
};
use serde::{Deserialize, Serialize};

use crate::mission_hints::MissionHintBus;

fn register(engine: &Engine) -> Result<Arc<dyn DeviceRolesService>, ProductSurfaceError> {
    engine
        .device_roles()
        .ok_or_else(|| ProductSurfaceError::service_unavailable(false))
}

fn failed(error: DeviceRolesError) -> ProductSurfaceError {
    match error {
        DeviceRolesError::Invalid(reason) => {
            tracing::debug!(%reason, "roles of the computers refused");
            ProductSurfaceError::validation("roles", ProductSurfaceValidationCode::InvalidValue)
        }
        DeviceRolesError::Unavailable(_) => ProductSurfaceError::internal_from(error),
    }
}

fn operator_only(caller: &ProductSurfaceCaller) -> Result<(), ProductSurfaceError> {
    match caller.operator_config {
        true => Ok(()),
        false => Err(ProductSurfaceError::from_status(
            ProductSurfaceErrorCode::Forbidden,
            403,
            false,
        )),
    }
}

pub(super) async fn read(engine: &Engine) -> Result<MapDevices, ProductSurfaceError> {
    register(engine)?.devices().await.map_err(failed)
}

/// The person's choice, of the installation: the operator's to make.
pub(super) async fn offer(
    engine: &Engine,
    caller: &ProductSurfaceCaller,
    offered: &DeviceRoles,
) -> Result<RolesOffered, ProductSurfaceError> {
    operator_only(caller)?;
    register(engine)?.offer(offered).await.map_err(failed)
}

/// The parts by the computers' names, for an agent ([`Named`]). Only the
/// settings tool of this crate asks these two, on its own surface.
pub(super) const NAMED_VIEW_ID: &str = "operator.devices.named";
/// One part to one computer, by its name ([`Assign`]).
pub(super) const ASSIGN_COMMAND_ID: &str = "operator.devices.assign";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(super) struct Named {
    /// `None`: nobody chose, and each computer has a Nova of its own.
    pub coo: Option<String>,
    pub shell: Option<String>,
    pub computers: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Assign {
    pub part: DevicePart,
    /// `None`: no computer.
    pub computer: Option<String>,
}

pub(super) async fn named(engine: &Engine) -> Result<Named, OrchestratorError> {
    let roles = engine.devices().await?.map(|devices| devices.roles);
    let roles = roles.unwrap_or_default();
    // One that is linked no more has only its id left.
    let name = async |id: Option<EnvironmentId>| match id {
        Some(id) => Some(
            engine
                .computer_label(id.as_str())
                .await
                .unwrap_or_else(|| id.to_string()),
        ),
        None => None,
    };
    Ok(Named {
        coo: name(roles.coo).await,
        shell: name(roles.shell).await,
        computers: engine.computers().await?,
    })
}

pub(super) async fn assign(
    engine: &Engine,
    caller: &ProductSurfaceCaller,
    wanted: &Assign,
) -> Result<serde_json::Value, ProductSurfaceError> {
    operator_only(caller)?;
    let done = engine
        .assign_role(wanted.part, wanted.computer.as_deref())
        .await
        .and_then(|devices| Ok(serde_json::to_value(devices)?));
    super::surface::answer(done)
}

/// The apps draw who does what from the map: tell them when it changed,
/// whichever way this computer heard of it.
pub(super) fn tell_apps(engine: &Engine, hints: &Arc<MissionHintBus>) {
    let Some(roles) = engine.device_roles() else {
        return;
    };
    let (mut changes, hints) = (roles.changes(), Arc::clone(hints));
    tokio::spawn(async move {
        while changes.changed().await.is_ok() {
            hints.notify_everybody(MissionHintKind::Structure);
        }
    });
}

/// Whether `error` says that Nova runs on another computer.
pub(super) fn is_elsewhere(error: &OrchestratorError) -> bool {
    error.code() == ironclaw_product_contracts::device_roles::NOVA_ELSEWHERE
}
