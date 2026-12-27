//! Computer use for IronClaw: a computer-use *engine* (a program that speaks
//! MCP over stdio and drives the desktop, packaged as described in
//! `ENGINE_PACKAGE.md`) run as one process per thread, plus the layer the
//! Hermes `computer-use-plus` plugin put on top of it, ported to Rust:
//! sessions, Stop, take over / hand back, and the live view (activity,
//! cursor, window pictures) for a route to read. No UI lives here. ZLO offers
//! several engines as Computer Use plugins (`engines/`); the person installs
//! one and can switch while the backend runs.
//!
//! This crate runs already-approved calls. Approval is the caller's job:
//! `ironclaw_assistant::computer_use` offers each tool as a capability that
//! raises an approval request, and reaches this crate only through the
//! `ironclaw_product_contracts::computer_use::ComputerUseSessions` port.
//!
//! | Module | Owns |
//! |---|---|
//! | `config` | Env flags, timeouts, bounds, where the engine comes from |
//! | `engine` | One engine package: its manifest, tools (each read or act), guidance, how to start it |
//! | `descriptor` | The engines on offer (`engines/*.json`): release and pinned package per platform |
//! | `plugin` | Install, switch, update and remove an engine under `ZLO_HOME` (download injected), attached at once |
//! | `updates` | An engine's newer release, read from its own repository's latest release descriptor and checked against the shipped one |
//! | `stdio` | One engine process: spawn, MCP handshake, bounded JSON-RPC lines, kill on drop |
//! | `session` | Sessions keyed by `ComputerUseSession` (tenant, user, thread), the attached engine, Stop, take over, idle reap, outcomes, the guide on a session's first result; `session::warm` (warm start), `session::control` (Stop, take over, status), `session::agent_cursor` (a generic engine's cursor) |
//! | `read_only` | Threads set to read-only, kept under `ZLO_HOME` |
//! | `fold` | Repeated nested rows of a generic engine's tree, folded |
//! | `effect` | Structured action-effect verdicts (`structuredContent.effect`, `escalation`, `next_call`), next-step guidance and repeatable-navigation check |
//! | `frame` | Result parsing: text and the screenshot frame |
//! | `target` | What a session learnt about its window (Open Computer Use results): app, pid, window id, element labels, screenshot size |
//! | `windows` | CoreGraphics window list (macOS): an app's CGWindowID and bounds |
//! | `live` | The live view: activity, windows used, pointer, typing, the desktop take-over lease |
//! | `capture` | Window pictures for the viewer: `screencapture -l` on macOS, the agent's screenshot as fallback, shared producers |
//! | `cursor` | The viewer's cursor: coordinate targets and the engine's cursor observation file |
//! | `private_dir` | Private capture and cursor directories under `ZLO_HOME`: ancestry validation, a held descriptor, fd-relative read/stat/delete |
//! | `leftovers` | Screenshot and cursor files: bounded delete retries, then a sweep on the next capture/session and at startup |
//! | `readiness` | Engine present, on macOS Accessibility / Screen Recording preflight for this host (never prompts), on Linux the desktop session and Wayland helper |
//! | `desktop` | The Linux desktop session (Wayland/X11, GNOME), the Wayland switch added to Cua Driver's launch, and the GNOME Shell helper an engine ships, installed with it |
//! | `screen` | A private virtual screen per session on a Linux machine with no desktop: X server, window manager, session bus, accessibility service |
//! | `trace` | One JSON line per call (tool, ok, code, seconds) |
//! | `args` | Arguments repaired against the tool's schema (numeric and boolean strings, "null" optionals) |
//! | `client` | The `ironclaw_mcp::McpClient` and `ComputerUseSessions` port implementations |

#![deny(clippy::let_underscore_must_use)]
mod args;
mod capture;
mod client;
mod config;
mod cursor;
mod descriptor;
mod desktop;
mod effect;
mod engine;
mod error;
mod fold;
mod frame;
mod leftovers;
mod live;
mod outcome;
mod plugin;
mod private_dir;
mod read_only;
mod readiness;
mod screen;
mod session;
mod stdio;
mod stops;
mod target;
mod trace;
mod updates;
mod windows;

#[cfg(all(test, target_os = "linux"))]
mod screen_tests;
#[cfg(test)]
mod test_package;
#[cfg(test)]
mod tests;

pub use client::COMPUTER_USE_TRANSPORT;
pub use config::ComputerUseConfig;
pub use engine::{Engine, EngineError, EngineId, EnginePlatform};
pub use error::ComputerUseError;
pub use frame::Frame;
pub use outcome::{ComputerUseOutcome, RefusalCode, StopSource};
pub use plugin::{EngineDownloader, HostComputerUsePlugin, MAX_ENGINE_DOWNLOAD_BYTES};
pub use readiness::{
    HostComputerUseReadiness, HostPermissionPreflight, LinuxDesktopSource, PermissionPreflight,
};
pub use session::{ComputerUse, SessionState, SessionStatus};
