//! System-prompt content owned by the loop tier.
//!
//! These five assets are the *content* half of the default system prompt. They
//! live here — beside the other `prompts/*.md` assets this crate ships and
//! beside [`identity_context`](crate::identity_context), whose
//! `HostIdentityContextSource` is what puts them in front of a model — rather
//! than in the composition root, which owns *assembly*, not prompt text
//! (PROPOSAL §6.10.1 "system-prompt content → prompt assets in the loop/product
//! owner"; house rule "prompt templates live in files, not Rust code, inside
//! the crate that owns the behavior").
//!
//! Placement only. The seeding/validation of the user-editable `SYSTEM.md`
//! under the standalone storage root stays in the composition root: it is
//! boot-time `std::fs` work on a real host path, and this crate performs no
//! filesystem I/O of that kind.

/// The seed contents of the user-editable `SYSTEM.md` identity file.
///
/// Written once, on first boot, into the standalone storage root; from then on
/// the file is the user's. Everything below is appended *in memory* at resolve
/// time instead, so existing installs get it too.
pub const DEFAULT_SYSTEM_PROMPT: &str = include_str!("../prompts/default_system.md");

/// How the seed opened before the app was called ZLO.
const FORMER_OPENING: &str = "You are IronClaw Agent, a secure autonomous assistant.";

/// A `SYSTEM.md` seeded under the app's former name, under its present one.
/// Only the seeded opening is replaced: what a person wrote is theirs.
pub fn with_present_name(content: String) -> String {
    match (
        content.strip_prefix(FORMER_OPENING),
        DEFAULT_SYSTEM_PROMPT.split_once('\n'),
    ) {
        (Some(rest), Some((opening, _))) => format!("{opening}{rest}"),
        _ => content,
    }
}

/// Progressive tool-disclosure protocol, appended to the system prompt only
/// when disclosure is active (bridged mode).
///
/// A weak model will not adopt the search/describe/call protocol from the
/// `tool_search` tool description alone — it needs an explicit, imperative
/// system-prompt instruction telling it that its visible tools are a subset and
/// to search before concluding a capability is missing. This text references
/// the bridge tools, so it must NOT appear when disclosure is off (no bridges
/// exist on that surface).
pub const TOOL_DISCLOSURE_PROTOCOL_PROMPT: &str =
    include_str!("../prompts/tool_disclosure_protocol.md");

/// Docs-grounding self-knowledge protocol, appended to the system prompt
/// unconditionally.
///
/// This is ground knowledge about the running system, not a user preference:
/// without it the model answers questions about IronClaw's own capabilities
/// from training data instead of the published docs. Seeding it into the
/// user-editable file would only reach fresh installs, so it is appended in
/// memory on every resolve — the same mechanism the tool-disclosure protocol
/// uses.
pub const SELF_KNOWLEDGE_PROTOCOL_PROMPT: &str = include_str!("../prompts/self_knowledge.md");

/// Appended to every resolved prompt, after self-knowledge.
///
/// Asks for a one-line preamble before tool calls, so a live client shows
/// what the agent is about to do instead of a silent run of tools. Appended
/// in memory for the same reason as self-knowledge: existing installs get it.
pub const PROGRESS_UPDATES_PROTOCOL_PROMPT: &str = include_str!("../prompts/progress_updates.md");

/// Appended only when benchmarking mode is active.
///
/// Tells the model there is no human to ask, overriding the "ask the user...a
/// product decision" escape valve in the base prompt's Tool Continuation
/// section — that escape valve is correct for real product usage but causes an
/// agent running unattended dataset evaluation to stall a turn on a clarifying
/// question no one will ever answer.
pub const BENCHMARKING_MODE_PROTOCOL_PROMPT: &str = include_str!("../prompts/benchmarking_mode.md");

/// Appended only to runs with trusted scheduled-trigger origin.
///
/// Scheduled runs have no human available to answer the base prompt's
/// clarifying questions. This protocol tells the model to execute the stored
/// request with bounded assumptions while preserving host approval,
/// authentication, authorization, and policy gates.
pub const SCHEDULED_TRIGGER_MODE_PROTOCOL_PROMPT: &str =
    include_str!("../prompts/scheduled_trigger_mode.md");

#[cfg(test)]
mod tests {
    use super::*;

    /// An install from before the rename still said "You are IronClaw Agent".
    #[test]
    fn a_seeded_prompt_takes_the_present_name_and_an_own_one_stays() {
        let former = with_present_name(DEFAULT_SYSTEM_PROMPT.to_string());
        assert_eq!(former, DEFAULT_SYSTEM_PROMPT);
        let (_, rest) = DEFAULT_SYSTEM_PROMPT.split_once('\n').unwrap();
        let old = format!("{FORMER_OPENING}\n{rest}");
        assert_eq!(with_present_name(old), DEFAULT_SYSTEM_PROMPT);
        let own = "You are my IronClaw Agent.\n".to_string();
        assert_eq!(with_present_name(own.clone()), own);
    }

    /// No asset may be empty — an empty `include_str!` target is how a
    /// mis-pointed path shows up, and it would silently drop a whole section
    /// of the system prompt rather than fail.
    #[test]
    fn every_system_prompt_asset_is_non_empty() {
        for (name, content) in [
            ("default_system.md", DEFAULT_SYSTEM_PROMPT),
            (
                "tool_disclosure_protocol.md",
                TOOL_DISCLOSURE_PROTOCOL_PROMPT,
            ),
            ("self_knowledge.md", SELF_KNOWLEDGE_PROTOCOL_PROMPT),
            ("progress_updates.md", PROGRESS_UPDATES_PROTOCOL_PROMPT),
            ("benchmarking_mode.md", BENCHMARKING_MODE_PROTOCOL_PROMPT),
            (
                "scheduled_trigger_mode.md",
                SCHEDULED_TRIGGER_MODE_PROTOCOL_PROMPT,
            ),
        ] {
            assert!(!content.trim().is_empty(), "{name} must not be empty");
        }
    }

    /// The four *appended* protocols are concatenated after the user's file,
    /// separated by a blank line; each must open with a markdown heading so it
    /// reads as its own section rather than running into the previous
    /// paragraph. The base prompt is a whole document and is exempt.
    #[test]
    fn appended_protocol_assets_open_their_own_section() {
        for (name, content) in [
            (
                "tool_disclosure_protocol.md",
                TOOL_DISCLOSURE_PROTOCOL_PROMPT,
            ),
            ("self_knowledge.md", SELF_KNOWLEDGE_PROTOCOL_PROMPT),
            ("progress_updates.md", PROGRESS_UPDATES_PROTOCOL_PROMPT),
            ("benchmarking_mode.md", BENCHMARKING_MODE_PROTOCOL_PROMPT),
            (
                "scheduled_trigger_mode.md",
                SCHEDULED_TRIGGER_MODE_PROTOCOL_PROMPT,
            ),
        ] {
            assert!(
                content.starts_with('#'),
                "{name} is appended to the system prompt and must open with a \
                 markdown heading; starts with {:?}",
                content.chars().take(16).collect::<String>()
            );
        }
    }

    /// The four appended protocols are distinct sections — a copy/paste that
    /// duplicated one would silently double a section in the resolved prompt.
    #[test]
    fn appended_protocol_assets_are_distinct() {
        let appended = [
            TOOL_DISCLOSURE_PROTOCOL_PROMPT,
            SELF_KNOWLEDGE_PROTOCOL_PROMPT,
            PROGRESS_UPDATES_PROTOCOL_PROMPT,
            BENCHMARKING_MODE_PROTOCOL_PROMPT,
            SCHEDULED_TRIGGER_MODE_PROTOCOL_PROMPT,
        ];
        for (i, left) in appended.iter().enumerate() {
            for right in appended.iter().skip(i + 1) {
                assert_ne!(left, right, "appended protocol assets must be distinct");
            }
        }
    }

    /// Native runs show a Tasks row only when the model calls `plan_update`;
    /// the tool description alone did not get it called on multi-step work.
    #[test]
    fn progress_updates_protocol_asks_for_a_plan_on_multi_step_work() {
        assert!(PROGRESS_UPDATES_PROTOCOL_PROMPT.contains("`plan_update`"));
        assert!(PROGRESS_UPDATES_PROTOCOL_PROMPT.contains("three or more distinct steps"));
        assert!(PROGRESS_UPDATES_PROTOCOL_PROMPT.contains("exactly one step `in_progress`"));
    }

    #[test]
    fn tool_disclosure_protocol_makes_describe_conditional() {
        assert!(TOOL_DISCLOSURE_PROTOCOL_PROMPT.contains("schema_complete=true"));
        assert!(TOOL_DISCLOSURE_PROTOCOL_PROMPT.contains("schema_complete=false"));
        assert!(TOOL_DISCLOSURE_PROTOCOL_PROMPT.contains("marker is absent"));
        assert!(
            TOOL_DISCLOSURE_PROTOCOL_PROMPT.contains("invoke it directly"),
            "a complete search signature must remove the describe round trip"
        );
    }

    #[test]
    fn scheduled_trigger_protocol_bounds_investigation_without_weakening_explicit_completeness() {
        assert!(
            SCHEDULED_TRIGGER_MODE_PROTOCOL_PROMPT
                .contains("Unless the stored request explicitly requires exhaustive coverage")
        );
        assert!(
            SCHEDULED_TRIGGER_MODE_PROTOCOL_PROMPT
                .contains("do not enumerate an entire large collection")
        );
        assert!(
            SCHEDULED_TRIGGER_MODE_PROTOCOL_PROMPT
                .contains("perform the requested action before further investigation")
        );
        assert!(
            SCHEDULED_TRIGGER_MODE_PROTOCOL_PROMPT.contains("never claim the side effect happened")
        );
    }
}
