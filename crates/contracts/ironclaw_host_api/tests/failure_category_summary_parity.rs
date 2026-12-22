//! Drift guard: every failure category `ironclaw_host_api::failure::categories` declares mints must have a dedicated
//! user-facing summary in `ironclaw_host_api::failure::summary`.
//!
//! Moved here from `ironclaw_assistant`'s failure-explanation tests, which
//! scanned this crate's source through a cross-crate `include_str!` (§11.2.7,
//! `reborn_cross_crate_include_scan.rs`). The scan reads the owning crate's own
//! source now, so the include no longer escapes a crate root.

#![deny(clippy::let_underscore_must_use)]
use ironclaw_host_api::failure::categories::{
    BUDGET_ACCOUNTING_FAILED_CATEGORY, CHECKPOINT_REJECTED_CATEGORY,
    HOST_STAGE_UNAVAILABLE_CAPABILITY_CATEGORY, HOST_STAGE_UNAVAILABLE_CHECKPOINT_CATEGORY,
    HOST_STAGE_UNAVAILABLE_INPUT_CATEGORY, HOST_STAGE_UNAVAILABLE_MODEL_CATEGORY,
    HOST_STAGE_UNAVAILABLE_PROMPT_CATEGORY, HOST_STAGE_UNAVAILABLE_TRANSCRIPT_CATEGORY,
    HOST_STAGE_UNAVAILABLE_UNKNOWN_CATEGORY, MODEL_CREDENTIALS_UNAVAILABLE_CATEGORY,
    MODEL_CREDITS_EXHAUSTED_CATEGORY, MODEL_NOT_CONFIGURED_CATEGORY,
    MODEL_SPEND_BUDGET_EXHAUSTED_CATEGORY, MODEL_STAGE_POLICY_DENIED_CATEGORY,
    MODEL_STAGE_REQUEST_INVALID_CATEGORY, MODEL_STAGE_SCOPE_MISMATCH_CATEGORY,
    TRANSCRIPT_WRITE_FAILED_CATEGORY,
};

#[test]
fn failure_summary_covers_reborn_failure_category_constants() {
    let expected = [
        (
            MODEL_CREDITS_EXHAUSTED_CATEGORY,
            "The model's account is out of credit. Add some, or choose another model, and try again.",
        ),
        (
            MODEL_CREDENTIALS_UNAVAILABLE_CATEGORY,
            "The model's provider refused the sign-in. Check its key and address under Providers in Settings, then try again.",
        ),
        (
            MODEL_NOT_CONFIGURED_CATEGORY,
            "This thread has no model yet. Pick one, or set one for the profile, and try again. If there is none to pick, add a provider in Settings.",
        ),
        (
            MODEL_SPEND_BUDGET_EXHAUSTED_CATEGORY,
            "It has spent the money it may spend. Raise its budget, or start again.",
        ),
        (
            BUDGET_ACCOUNTING_FAILED_CATEGORY,
            "ZLO could not keep count of what it was using. Try again. If it keeps happening, restart ZLO.",
        ),
        (
            TRANSCRIPT_WRITE_FAILED_CATEGORY,
            "Its words could not be saved. Is the disk full? Try again. If it keeps happening, restart ZLO.",
        ),
        (
            CHECKPOINT_REJECTED_CATEGORY,
            "It could not go on from the point it had reached, and nothing ran after that. Start it again. If it keeps happening, restart ZLO.",
        ),
        (
            HOST_STAGE_UNAVAILABLE_PROMPT_CATEGORY,
            "Something in ZLO broke while it was getting ready to think. Try again. If it keeps happening, restart ZLO.",
        ),
        (
            HOST_STAGE_UNAVAILABLE_MODEL_CATEGORY,
            "Something broke between ZLO and the model. Check its provider in Settings and try again.",
        ),
        (
            HOST_STAGE_UNAVAILABLE_CAPABILITY_CATEGORY,
            "Something in ZLO broke while it was using a tool. Try again. If it keeps happening, restart ZLO.",
        ),
        (
            HOST_STAGE_UNAVAILABLE_TRANSCRIPT_CATEGORY,
            "Something in ZLO broke while its words were being saved. Try again. If it keeps happening, restart ZLO.",
        ),
        (
            HOST_STAGE_UNAVAILABLE_CHECKPOINT_CATEGORY,
            "Something in ZLO broke while its progress was being saved. Try again. If it keeps happening, restart ZLO.",
        ),
        (
            HOST_STAGE_UNAVAILABLE_INPUT_CATEGORY,
            "Something in ZLO broke while it was reading your message. Send it again.",
        ),
        (
            HOST_STAGE_UNAVAILABLE_UNKNOWN_CATEGORY,
            "Something in ZLO broke. Try again. If it keeps happening, restart ZLO.",
        ),
        // Permanent model-stage failures. Each says retrying will not help,
        // because these previously inherited the generic "Retry the run"
        // summary — advice that can never work for a refused or malformed
        // request.
        (
            MODEL_STAGE_REQUEST_INVALID_CATEGORY,
            "The model refused the request as invalid. The same request will be refused again, so change it first.",
        ),
        (
            MODEL_STAGE_POLICY_DENIED_CATEGORY,
            "A rule does not allow this model request. Trying again will not help until the rule or the profile's model changes.",
        ),
        (
            MODEL_STAGE_SCOPE_MISMATCH_CATEGORY,
            "This model request is outside what the thread may do. Trying again will not help until its settings change.",
        ),
    ];
    let source_values = reborn_failure_category_constant_values_from_source();
    let expected_values = expected
        .iter()
        .map(|(category, _)| *category)
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(
        source_values, expected_values,
        "host_api::failure::categories gained or lost a public category constant; update the Tier-2 summary table"
    );

    for (category, expected_summary) in expected {
        assert_eq!(
            ironclaw_host_api::failure::summary::reborn_failure_summary_for_category(Some(
                category
            )),
            expected_summary,
            "category {category}"
        );
    }
}

fn reborn_failure_category_constant_values_from_source() -> std::collections::BTreeSet<&'static str>
{
    const SOURCE: &str = include_str!("../src/failure/categories.rs");
    SOURCE
        .lines()
        .filter_map(|line| {
            let trimmed = line.trim();
            if !trimmed.starts_with("pub const ") || !trimmed.contains("_CATEGORY") {
                return None;
            }
            quoted_value(trimmed)
        })
        .collect()
}

fn quoted_value(line: &'static str) -> Option<&'static str> {
    let start = line.find('"')? + 1;
    let end = line[start..].find('"')? + start;
    Some(&line[start..end])
}
