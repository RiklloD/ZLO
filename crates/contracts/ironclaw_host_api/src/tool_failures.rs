//! What an agent does when a tool call fails: relay the host's fix, stop
//! repeating calls that cannot succeed, take another route when one exists,
//! and never claim an unproven side effect. Both the agent loop and the CLI
//! providers append it to their system prompts, so a Claude CLI, Codex or
//! Antigravity turn handles a failed connector the same way a native turn
//! does. Appended in memory (never seeded into the user-editable `SYSTEM.md`),
//! so existing installs get it too.

pub const TOOL_FAILURE_PROMPT: &str = include_str!("../prompts/tool_failures.md");
