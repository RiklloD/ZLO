//! This machine's coding-agent CLIs on the orchestration surface: the
//! `cli_updates.status` view and the check / start / cancel commands, over
//! the engine's `CliMaintenance` port. Host-wide, not per thread: the WebUI
//! routes admit operators only.

use std::sync::Arc;

use ironclaw_orchestrator::engine::Engine;
use ironclaw_orchestrator::error::OrchestratorError;
use ironclaw_product_contracts::cli_updates::{
    CLI_UPDATE_CANCEL_COMMAND_ID, CLI_UPDATE_START_COMMAND_ID, CLI_UPDATES_CHECK_COMMAND_ID,
    CLI_UPDATES_VIEW, CliUpdateRequest, CliUpdatesView,
};
use ironclaw_product_contracts::surface::ProductSurfaceError;
use serde_json::Value;

use super::surface::{answer, decode};

fn to_json(view: CliUpdatesView) -> Result<Value, OrchestratorError> {
    Ok(serde_json::to_value(view)?)
}

pub(super) fn is_view(id: &str) -> bool {
    id == CLI_UPDATES_VIEW.id
}

/// What is installed and how new it is (never waits on the network).
pub(super) async fn view(engine: &Arc<Engine>) -> Result<Value, ProductSurfaceError> {
    answer(async { to_json(engine.cli_maintenance()?.status(engine).await?) }.await)
}

pub(super) fn is_command(id: &str) -> bool {
    [
        CLI_UPDATES_CHECK_COMMAND_ID,
        CLI_UPDATE_START_COMMAND_ID,
        CLI_UPDATE_CANCEL_COMMAND_ID,
    ]
    .contains(&id)
}

/// Check the newest releases again, or start / call off one CLI's update.
pub(super) async fn command(
    engine: &Arc<Engine>,
    id: &str,
    input: Value,
) -> Result<Value, ProductSurfaceError> {
    if id == CLI_UPDATES_CHECK_COMMAND_ID {
        return answer(async { to_json(engine.cli_maintenance()?.check(engine).await?) }.await);
    }
    let req: CliUpdateRequest = decode(input)?;
    answer(
        async {
            let maintenance = engine.cli_maintenance()?;
            to_json(if id == CLI_UPDATE_START_COMMAND_ID {
                maintenance.start(engine, &req.agent).await?
            } else {
                maintenance.cancel(engine, &req.agent).await?
            })
        }
        .await,
    )
}
