//! Consolidated crate integration-test binary.
//!
//! Mounting each `tests/<name>.rs` file as a module here compiles and links
//! one test binary instead of dozens, while keeping every test file at its
//! original path.

#![deny(clippy::let_underscore_must_use)]
#![allow(unreachable_pub)]

#[allow(dead_code)]
mod support;

#[path = "support/first_party.rs"]
mod first_party_support;

#[allow(dead_code)]
#[path = "support/postgres.rs"]
mod postgres_support;

#[cfg(feature = "test-support")]
mod admin_api_e2e;
mod auth_callbacks;
mod auth_lifecycle;
mod budget_approval_e2e;
mod first_party_manifest_v3_parity;
mod gsuite;
mod libsql_substrate;
mod manual_tokens;
mod memory_mem0_bundle;
#[cfg(feature = "memory-mem0")]
mod memory_mem0_swap;
mod operator_llm_key_store_wiring;
mod plugin_package_surfaces;
mod postgres_substrate;
mod product_auth_refresh_composition;
mod product_live_adapters;
mod production_runtime_automations;
mod production_runtime_identity;
mod production_runtime_project_service;
mod production_runtime_skills;
mod production_runtime_trigger_poller;
mod profile_acceptance;
mod provider_admin;
mod provider_admin_probe;
mod refreshing_capability_port_test_support;
mod resource_governor_libsql_contract;
mod service_factory;
mod subagent_runtime_wiring;
mod third_party_hook_projection;
#[cfg(feature = "test-support")]
mod trigger_poller_e2e;
#[cfg(feature = "test-support")]
mod trigger_webui_timeline_e2e;
#[cfg(feature = "test-support")]
mod webui_v2_e2e;
mod webui_v2_product_auth;
mod webui_v2_product_auth_4201;
mod webui_v2_serve;
