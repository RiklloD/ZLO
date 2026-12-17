//! Consolidated crate integration-test binary.
//!
//! Mounting each `tests/<name>.rs` file as a module here compiles and links
//! one test binary instead of dozens, while keeping every test file at its
//! original path.

#![deny(clippy::let_underscore_must_use)]
#![allow(unreachable_pub)]

#[allow(dead_code)]
mod support;

#[path = "support/harness.rs"]
mod harness;

#[path = "support/product_surface.rs"]
mod programmable_surface;

#[cfg(feature = "test-support")]
mod auth_route_contract;
mod cli_token_login_route;
mod empty_providers_mount;
#[cfg(feature = "test-support")]
mod github_oauth_routes;
#[cfg(feature = "test-support")]
mod google_oauth_routes;
mod handlers_module_charter;
#[cfg(feature = "test-support")]
mod headers_errors_contract;
mod i18n_consistency;
mod inbox_events_routes;
#[cfg(feature = "test-support")]
mod network_limits_contract;
mod oidc_e2e;
mod operator_observability_routes;
mod peer_config_sync;
mod schedule_routes;
mod self_update_routes;
mod serve_loop;
#[cfg(feature = "test-support")]
mod session_round_trip;
mod signed_session_multi_user;
mod thread_repo_routes;
mod triage_routes;
mod webui_v2_descriptors_contract;
mod webui_v2_handlers_contract;
mod webui_v2_inspector_contract;
mod webui_v2_memory_routes;
mod webui_v2_operator_config_key_contract;
mod webui_v2_operator_route_predicate_contract;
mod webui_v2_schema_contract;
