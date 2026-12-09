//! Image generation for CLI runs (Claude Code, Codex, Antigravity, Muse):
//! the `generate_image` tool on the bridge's loopback MCP route, made by the
//! user's signed-in Antigravity CLI (`agy`) and its built-in image generator
//! (`ironclaw_cli_providers::antigravity::image_gen`), so no extra key.
//!
//! Each call is an approval through the calling CLI's own gate (the
//! provider's default [`BridgeCallApproval::Ask`]), like any other tool
//! that reaches the network. The one-shot `agy` session runs fail-closed
//! (no MCP servers, ask-first mode, every tool besides the image generator
//! refused) and every output is checked before it lands under
//! `~/.ironclaw/attachments/<thread>/generated/`, the folder files sent to
//! CLI threads land in.
//!
//! Mediation exception (`.claude/rules/tools.md`, "Direct access
//! exceptions"): like `computer_use_*` and `history_search` on this route,
//! the call does not pass through `CapabilityHost`. It is gated by the CLI
//! driver's approval for this exact call (the bridge's decision ledger
//! refuses a call no ask decided), acts only with the user's own `agy`
//! sign-in (host-side, never handed to the agent), and writes only new
//! files into the calling thread's own attachments folder, so no
//! authorization, approval, resource or secret obligation is skipped.
//!
//! [`BridgeCallApproval::Ask`]: ironclaw_cli_providers::bridge_tools::BridgeCallApproval::Ask

pub mod cli_bridge;
