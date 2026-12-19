#![deny(clippy::let_underscore_must_use)]
include!("event_stream_manager_contract/support/imports.rs");
include!("event_stream_manager_contract/support/fakes.rs");
include!("event_stream_manager_contract/support/builders.rs");

#[path = "event_stream_manager_contract/admission.rs"]
mod admission;
#[path = "event_stream_manager_contract/core.rs"]
mod core;
#[path = "event_stream_manager_contract/misc.rs"]
mod misc;
#[path = "event_stream_manager_contract/redaction_live.rs"]
mod redaction_live;
#[path = "event_stream_manager_contract/replay_completeness.rs"]
mod replay_completeness;
#[path = "event_stream_manager_contract/subscription.rs"]
mod subscription;
