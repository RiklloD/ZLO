//! IronClaw orchestrator: the engine that owns every orchestrated thread.
//!
//! Rust port of the t3code Hermes plugin's orchestrator v2 (T3 Code's
//! orchestration model):
//!
//! - **Delegation tree** — `t3_delegate` creates a visible child thread with a
//!   prompt-only brief; results come back to the parent as a new turn when
//!   it is idle. Depth limit 3, at most 8 live children per parent.
//! - **Durable queue and admission** — per-thread follow-ups that survive
//!   restarts and drain in order when the thread is idle and not held.
//! - **Stop** — a user Stop holds the thread and cancels every descendant
//!   task, grandchildren of finished children included.
//! - **Fork and merge-back** — native forks where the runtime has them,
//!   otherwise a bounded portable context handoff; merge-back sends the
//!   fork's delta after the fork point.
//! - **Recovery** — restart continuation for turns a backend restart cut,
//!   and automatic resume after a provider usage limit resets.
//!
//! Turns run on [`runtime::TurnRuntime`] implementations; IronClaw's agent
//! loop is the first one (wired in the product tier), CLI drivers follow.
//! State lives in `orch_*` tables of the deployment's libSQL file
//! ([`store::Store`]).

#![deny(clippy::let_underscore_must_use)]
mod admission;
#[cfg(test)]
mod admission_tests;
pub mod agent_requests;
pub mod attention_marks;
pub mod care;
mod child_settle;
pub mod cli_approvals;
mod code_changes;
mod code_undo;
mod console;
pub mod context_report;
pub mod dates;
pub mod decisions;
pub mod delegation;
pub mod device_roles;
pub mod efforts;
pub mod engine;
pub mod error;
mod games;
pub mod goal_checks;
pub mod goals;
pub mod handoff;
pub mod history_sources;
pub mod inbox;
mod linked_machines;
mod migrate;
pub mod mission_desk;
pub mod mission_reads;
pub mod model;
pub mod nova_model;
pub mod operator_vault;
pub mod outcomes;
pub mod peer;
mod peer_arrive;
mod peer_files;
mod peer_label;
mod peer_land;
pub mod peer_offload;
mod peer_receiver;
mod peer_remote;
#[cfg(test)]
mod peer_tests;
#[cfg(test)]
mod peer_tools_tests;
pub(crate) mod peer_workspace;
pub mod placement;
pub mod profile_reach;
pub mod profile_runtime;
pub mod profiles;
pub mod promises;
mod recovery;
mod repo;
#[cfg(test)]
mod repo_tests;
pub mod resources;
pub mod restart;
pub mod rules;
pub mod runtime;
mod schedule_kinds;
pub mod schedule_reads;
pub mod schedule_sync;
pub mod schedule_webhooks;
pub mod schedules;
mod scripts;
pub mod segments;
pub mod session_imports;
mod side_chats;
mod standin_route;
pub mod standing;
#[cfg(test)]
mod steer_tests;
pub mod steers;
pub mod store;
mod store_recoveries;
mod store_schema;
#[cfg(test)]
mod store_tests;
pub mod telemetry;
mod temperature;
mod thread_carry;
pub mod thread_moves;
mod thread_ops;
pub mod thread_plugins;
mod thread_reads;
pub(crate) mod tick_pacing;
pub mod tools;
pub mod transfers;
pub mod turn_memory;
pub mod unattended;
mod wake_backoff;
mod wakes;
pub mod worktree;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod wakes_tests;
