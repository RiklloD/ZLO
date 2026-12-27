//! The tools the host answers itself behind their own approval gate, as the
//! settings list and configuration sync see them. No package declares them,
//! so the extension registry does not know them: without this list an
//! "Always allow" given to one could be neither found, taken back, nor
//! carried to the person's other computer.

use std::sync::Arc;

use ironclaw_host_api::{
    capability::{EffectKind, PermissionMode},
    error::HostApiError,
    ids::CapabilityId,
};
use ironclaw_loop_host::SKILL_ACTIVATE_CAPABILITY_ID;
use ironclaw_product_contracts::operator_tools::RebornOperatorToolInfo;
use ironclaw_supermemory::SUPERMEMORY_WRITE_CAPABILITY_ID;

use crate::project_create_capability::PROJECT_CREATE_CAPABILITY_ID;
use crate::reborn_services::{
    notification_channels_set_operator_tool_info, outbound_delivery_synthetic_provider,
};

/// Each tool, and what it lets an agent do, for the person who decides.
const HOST_TOOLS: &[(&str, &str)] = &[
    (
        "builtin.t3_capabilities",
        "See which agents, models and computers can take over work.",
    ),
    (
        "builtin.t3_delegate",
        "Hand a task to a helper, here or on another computer.",
    ),
    (
        "builtin.t3_task",
        "Follow the tasks it handed over, stop them, and take in their changes.",
    ),
    (
        "builtin.t3_thread",
        "Read, message, fork, merge and move your other threads.",
    ),
    (
        "builtin.t3_queue",
        "Line up messages for a thread that is still working.",
    ),
    (
        "builtin.t3_schedule",
        "Make, change, run and delete schedules and webhooks, also ones that run a program.",
    ),
    (
        "builtin.zlo_script",
        "Run a short program that uses its tools and gives back only the answer.",
    ),
    (
        "builtin.zlo_game",
        "Start, play, measure and change a game you are making on this computer.",
    ),
    (
        "builtin.t3_files",
        "Copy files between this computer and your others.",
    ),
    (
        "builtin.t3_request_secret",
        "Ask you for a password or key in a private card.",
    ),
    (
        "builtin.t3_environment_link",
        "Ask you to link another computer.",
    ),
    (
        "builtin.zlo_settings_change",
        "Change ZLO's settings. What agents may do without asking is asked about every time, whatever is set here.",
    ),
    (PROJECT_CREATE_CAPABILITY_ID, "Start a new project."),
    (
        SKILL_ACTIVATE_CAPABILITY_ID,
        "Load a skill's instructions and tools into the thread.",
    ),
    (
        SUPERMEMORY_WRITE_CAPABILITY_ID,
        "Store a memory in your Supermemory account.",
    ),
];

/// The host's own tools for the settings list. `channels`: whether this
/// computer has anywhere to send notifications, so that tool exists.
pub fn host_operator_tools(channels: bool) -> Result<Vec<RebornOperatorToolInfo>, HostApiError> {
    // The one grantee every host-answered tool's approval is stored for.
    let provider = outbound_delivery_synthetic_provider()?;
    let mut tools = HOST_TOOLS
        .iter()
        .map(|(id, said)| {
            Ok(RebornOperatorToolInfo {
                capability_id: CapabilityId::new(*id)?,
                provider: provider.clone(),
                description: Arc::from(*said),
                default_permission: PermissionMode::Ask,
                effects: Arc::from([EffectKind::DispatchCapability]),
            })
        })
        .collect::<Result<Vec<_>, HostApiError>>()?;
    if channels {
        tools.push(notification_channels_set_operator_tool_info(provider)?);
    }
    Ok(tools)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_tool_the_orchestrator_offers_can_be_found_in_the_settings() {
        let tools = host_operator_tools(false).expect("valid ids");
        for tool in ironclaw_orchestrator::tools::TOOLS {
            let id = format!("builtin.{}", tool.name);
            assert!(
                tools.iter().any(|t| t.capability_id.as_str() == id),
                "{id} asks for approval, so its answer must be in the settings"
            );
        }
        let with_channels = host_operator_tools(true).expect("valid ids");
        assert_eq!(with_channels.len(), tools.len() + 1);
        let mut ids: Vec<_> = with_channels.iter().map(|t| &t.capability_id).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), with_channels.len(), "each stands once");
    }
}
