//! Drift guard: every failure category the agent loop (safe-summary categories) mints must have a dedicated
//! user-facing summary in `ironclaw_host_api::failure::summary`.
//!
//! Moved here from `ironclaw_assistant`'s failure-explanation tests, which
//! scanned this crate's source through a cross-crate `include_str!` (§11.2.7,
//! `reborn_cross_crate_include_scan.rs`). The scan reads the owning crate's own
//! source now, so the include no longer escapes a crate root.
#![deny(clippy::let_underscore_must_use)]

use ironclaw_host_api::failure::categories::MODEL_CREDENTIALS_UNAVAILABLE_CATEGORY;

const GENERIC_FAILURE_SUMMARY: &str = "It broke off before it could answer. Try again. If it keeps happening, restart ZLO.";

#[test]
fn failure_summary_covers_agent_loop_safe_summary_categories() {
    let expected = [
        (
            "model_transient",
            "The model had a passing problem. Try again.",
        ),
        (
            "model_context_overflow",
            "The conversation has grown too long for the model. Ask for less at once, or go on in a new thread.",
        ),
        (
            "model_content_filtered",
            "The model's provider blocked the answer. Put the request another way and try again.",
        ),
        (
            "model_unavailable",
            "The model did not answer. Try again in a moment, or choose another model.",
        ),
        (
            "model_internal",
            "The model's provider had a problem of its own. Try again, or choose another model.",
        ),
        (
            "model_invalid_output",
            "The model answered with something ZLO could not use. Try again, or choose another model.",
        ),
        (
            "model_output_truncated",
            "The answer kept getting longer than the model may write. Ask for a shorter one.",
        ),
        (
            "model_stale_request",
            "Its tools changed while it was thinking. Try again.",
        ),
        (
            MODEL_CREDENTIALS_UNAVAILABLE_CATEGORY,
            "The model's provider refused the sign-in. Check its key and address under Providers in Settings, then try again.",
        ),
        (
            "checkpoint_rejected",
            "It could not go on from the point it had reached, and nothing ran after that. Start it again. If it keeps happening, restart ZLO.",
        ),
        (
            "transcript_write_failed",
            "Its words could not be saved. Is the disk full? Try again. If it keeps happening, restart ZLO.",
        ),
        (
            "capability_transient",
            "A tool had a passing problem. Try again.",
        ),
        (
            "capability_permanent",
            "A tool cannot do what was asked. Change the request, or the tool's settings, and try again.",
        ),
        (
            "capability_input_invalid",
            "A tool could not make sense of what it was given. Say more exactly what you want and try again.",
        ),
        (
            "capability_operation_failed",
            "A tool did not finish its work. Try again, and check the tool in Settings if it keeps happening.",
        ),
        (
            "capability_policy_denied",
            "A tool was not allowed to do this. Change the request, or allow it under Permissions, and try again.",
        ),
        (
            "capability_unavailable",
            "A tool it needs did not answer. Try again, and check the tool in Settings if it keeps happening.",
        ),
        (
            "capability_internal",
            "A tool broke down. Try again, and check the tool in Settings if it keeps happening.",
        ),
        // The granular `compaction_*` categories are deliberately absent: the
        // agent loop no longer mints them since non-cancellation compaction
        // failures became a deferred-continue path instead of a terminal exit
        // (#5838). `host_api::failure::summary` keeps display support so
        // historical records still render.
    ];

    // Parity guard: the hardcoded table above must stay exhaustive against the
    // agent-loop source that mints these safe-summary categories. Without this,
    // a newly added category would silently fall through to
    // GENERIC_FAILURE_SUMMARY and this test would still pass.
    let source_values = agent_loop_safe_summary_category_values_from_source();
    let expected_values = expected
        .iter()
        .map(|(category, _)| *category)
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(
        source_values, expected_values,
        "agent-loop gained or lost a safe-summary category; update the expected table and its user-facing summary"
    );

    for (category, expected_summary) in expected {
        let summary = ironclaw_host_api::failure::summary::reborn_failure_summary_for_category(
            Some(category),
        );
        assert_eq!(summary, expected_summary, "category {category}");
        assert_ne!(summary, GENERIC_FAILURE_SUMMARY, "category {category}");
    }
}

fn agent_loop_safe_summary_category_values_from_source() -> std::collections::BTreeSet<&'static str>
{
    const MAPPING: &str = include_str!("../src/executor/mapping.rs");
    const PROMPT: &str = include_str!("../src/executor/prompt.rs");
    let mut values = std::collections::BTreeSet::new();
    values.extend(fn_match_arm_string_values(
        MAPPING,
        "capability_error_failure_category",
    ));
    values.extend(fn_match_arm_string_values(
        MAPPING,
        "model_error_failure_category",
    ));
    values.extend(fn_match_arm_string_values(
        PROMPT,
        "compaction_failure_category",
    ));
    values
}

fn fn_match_arm_string_values(
    source: &'static str,
    fn_marker: &str,
) -> std::collections::BTreeSet<&'static str> {
    let mut values = std::collections::BTreeSet::new();
    let mut in_fn = false;
    for line in source.lines() {
        let trimmed = line.trim();
        let is_fn_header = trimmed.starts_with("fn ")
            || trimmed.starts_with("pub fn ")
            || trimmed.starts_with("pub(super) fn ")
            || trimmed.starts_with("pub(crate) fn ");
        if !in_fn {
            if is_fn_header && trimmed.contains(fn_marker) {
                in_fn = true;
            }
            continue;
        }
        if is_fn_header {
            break;
        }
        if trimmed.contains("=> \"")
            && let Some(value) = quoted_value(line)
        {
            values.insert(value);
        }
    }
    values
}

fn quoted_value(line: &'static str) -> Option<&'static str> {
    let start = line.find('"')? + 1;
    let end = line[start..].find('"')? + start;
    Some(&line[start..end])
}
