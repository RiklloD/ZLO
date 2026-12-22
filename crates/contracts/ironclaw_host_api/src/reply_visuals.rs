//! How a reply carries visuals the desktop app draws natively: a fenced
//! `visual` block holding a JSON chart, table or stats spec, and the plain
//! Markdown the app also draws (Mermaid diagrams, LaTeX, callouts and the
//! `facts`, `steps` and `compare` blocks), and how it names a document it
//! made, so that ZLO can open it wherever the result is shown. The text
//! teaches agents the formats; both the agent loop and the CLI providers append it to their
//! system prompts. The app's parsers (`tools/ironclaw_rune/client/src/
//! visual.rs` for `visual`, `tools/ironclaw_rune/app/src/chat/notes.rs` and
//! rune-kit's Markdown for the rest) are the other half: change both
//! together.

pub const REPLY_VISUALS_PROMPT: &str = include_str!("../prompts/visuals.md");
