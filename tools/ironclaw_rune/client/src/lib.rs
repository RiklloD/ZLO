//! UI-free client for the IronClaw WebChat v2 gateway.
//!
//! The desktop app talks to `zlo serve` exactly like the browser does:
//! bearer-authenticated HTTP for reads and mutations, SSE for live thread
//! events. Nothing here knows about the UI toolkit, so it can be tested and
//! reused on its own, and a Rune upgrade never touches it.

mod api;
pub mod attachments;
pub mod auth_calls;
mod backend;
pub mod cli_update_calls;
pub mod commands;
pub mod computer_use;
pub mod config_sync;
mod connection;
pub mod environment_calls;
pub mod environments;
mod error;
mod history_calls;
mod inbox_calls;
mod inbox_stream;
mod key_calls;
pub mod keychain;
mod memory_calls;
pub mod mentions;
mod mission_calls;
mod mission_stream;
pub mod operator;
pub mod orchestration;
pub mod os_words;
mod pages;
pub mod pairing;
pub mod peer_link_pair;
pub mod plugin_ui;
pub mod plugins;
mod profile_calls;
pub mod repo_calls;
pub mod review;
pub mod schedules;
mod settings;
mod skill_listing_calls;
pub mod ssh;
mod stream;
pub mod tailnet;
#[cfg(test)]
mod test_http;
pub mod transcript;
pub mod triage_calls;
pub mod update_calls;
pub mod usage;
pub mod visual;
pub mod wire;

pub use api::{Client, GateDecision, client_action_id};
pub use backend::{Backend, spawn_blocking};
pub use connection::{Connection, Token, prepare_reborn_home, reborn_home};
pub use error::{ApiErrorBody, ClientError, unanswered_by};
pub use inbox_stream::{InboxEventStream, InboxStreamMessage};
pub use mission_stream::{MissionEventStream, MissionStreamMessage};
pub use pages::{AutomationAction, FilePreview, PREVIEW_LIMIT_BYTES};
pub use stream::{EventStream, StreamLane, StreamMessage, StreamStatus};

pub use ironclaw_extension_contracts::hosted_mcp;
pub use ironclaw_extension_contracts::state as extension_state;
/// Runtime-native thread actions (Codex review, revert, compact).
pub use ironclaw_product_contracts::orchestration::{
    ReviewTarget, ThreadAction, ThreadActionOutcome, ThreadActionRefusal,
};
/// Contract types the app renders directly.
pub use ironclaw_product_contracts::outbound as contract;
pub use ironclaw_product_contracts::{
    approval_prompt, cli_updates, environment_access, history, hooks_catalog, inbound_requests,
    inbox, memory_page, mission, notification_inbox, operator_llm, package_lifecycle, peer,
    product_wire, profiles, self_update, service_keys, session_import, skill_listing, task_models,
    workspace_views,
};
