//! Consolidated crate integration-test binary.
//!
//! Mounting each `tests/<name>.rs` file as a module here compiles and links
//! one test binary instead of dozens, while keeping every test file at its
//! original path.

#![deny(clippy::let_underscore_must_use)]
#![allow(unreachable_pub)]

#[allow(dead_code)]
mod support;

#[path = "durable_ledger_support/mod.rs"]
mod durable_ledger_support;

mod approval_interaction_contract;
mod auth_interaction_contract;
mod child_gate_notification_registry;
#[cfg(unix)]
mod cli_computer_use_codex;
mod config_sync_contract;
mod config_sync_merge_contract;
mod config_sync_parts_contract;
mod durable_ledger_contract;
mod durable_scoped_ledger_contract;
mod extension_account_setup_contract;
mod inbound_turn_contract;
mod outbound_delivery_contract;
mod planned_agent_loop_harness;
mod plugin_ui_surface_contract;
mod product_command_surface_contract;
mod product_commands_contract;
mod product_surface_contract;
mod product_surface_inbound_contract;
mod prompt_projection_contract;
mod reborn_services_module_charter;
mod run_delivery_contract;
