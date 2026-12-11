//! Consolidated crate integration-test binary.
//!
//! Mounting each `tests/<name>.rs` file as a module here compiles and links
//! one test binary instead of dozens, while keeping every test file at its
//! original path.

#![deny(clippy::let_underscore_must_use)]
#![allow(unreachable_pub)]

mod support;

mod first_party_builtin_tools_support;

#[path = "support/trace_commons_dispatch.rs"]
mod tc_support;

mod builtin_obligation_handler_contract;
mod extension_v2_lifecycle_e2e;
mod first_party_builtin_tools_coding;
mod first_party_builtin_tools_coding_batch;
mod first_party_builtin_tools_coding_edits;
mod first_party_builtin_tools_documents;
mod first_party_builtin_tools_http_request;
mod first_party_builtin_tools_http_response;
mod first_party_builtin_tools_memory;
mod first_party_builtin_tools_shell;
mod first_party_builtin_tools_skill_install;
mod first_party_builtin_tools_surface;
mod first_party_builtin_tools_trigger_create;
mod first_party_builtin_tools_trigger_management;
mod first_party_builtin_tools_utility;
mod first_party_coding_tools;
mod first_party_runtime_contract;
mod github_wasm_runtime_contract;
mod host_api_contract_composition;
mod host_runtime_contract;
mod host_runtime_credential_preflight_contract;
mod host_runtime_persistent_approvals_contract;
mod host_runtime_services_contract;
mod memory_native_schema_validation;
mod memory_prompt_context;
mod multi_tenant_skill_scripts_cannot_execute;
mod obligation_services_composition_contract;
mod production_trust_contract;
mod reborn_e2e_gate;
mod reborn_invoke_vertical_slice;
mod runtime_http_egress_contract;
mod runtime_policy_planner_contract;
mod tool_surface_contract;
mod trace_commons_dispatch_e2e;
mod trace_commons_instance_dispatch_e2e;
mod user_profile_roundtrip;
