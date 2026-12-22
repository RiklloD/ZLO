//! Drift guard: every failure category `LoopFailureKind::as_str` mints must have a dedicated
//! user-facing summary in `ironclaw_host_api::failure::summary`.
//!
//! Moved here from `ironclaw_assistant`'s failure-explanation tests, which
//! scanned this crate's source through a cross-crate `include_str!` (§11.2.7,
//! `reborn_cross_crate_include_scan.rs`). The scan reads the owning crate's own
//! source now, so the include no longer escapes a crate root.
#![deny(clippy::let_underscore_must_use)]

use ironclaw_loop_contracts::LoopFailureKind;

const GENERIC_FAILURE_SUMMARY: &str = "It broke off before it could answer. Try again. If it keeps happening, restart ZLO.";

#[test]
fn failure_summary_covers_every_loop_failure_kind_category() {
    let expected = [
        (
            LoopFailureKind::ModelError.as_str(),
            "The model could not be reached. Check its provider in Settings and try again.",
        ),
        (
            LoopFailureKind::ContextBuildFailed.as_str(),
            "ZLO could not put together what the model needs to know. Try again. If it keeps happening, restart ZLO.",
        ),
        (
            LoopFailureKind::CapabilityProtocolError.as_str(),
            "A tool answered in a way ZLO could not read. Try again. If it keeps happening, restart ZLO.",
        ),
        (
            LoopFailureKind::IterationLimit.as_str(),
            "It took all the steps it may take and had no answer yet. Ask for less at once, or tell it to go on.",
        ),
        (
            LoopFailureKind::InvalidModelOutput.as_str(),
            "The model answered with something ZLO could not use. Try again, or choose another model.",
        ),
        (
            LoopFailureKind::CheckpointRejected.as_str(),
            "It could not go on from the point it had reached, and nothing ran after that. Start it again. If it keeps happening, restart ZLO.",
        ),
        (
            LoopFailureKind::CheckpointUnavailable.as_str(),
            "The point it had reached could not be read back. Try again. If it keeps happening, restart ZLO.",
        ),
        (
            LoopFailureKind::TranscriptWriteFailed.as_str(),
            "Its words could not be saved. Is the disk full? Try again. If it keeps happening, restart ZLO.",
        ),
        (
            LoopFailureKind::DriverBug.as_str(),
            "The agent broke down. Try again. If it keeps happening, restart ZLO.",
        ),
        (
            LoopFailureKind::InterruptedUnexpectedly.as_str(),
            "It was cut off before it could finish. Try again.",
        ),
        (
            LoopFailureKind::NoProgressDetected.as_str(),
            "It went round in circles and stopped. Say more exactly what you want and try again.",
        ),
        (
            LoopFailureKind::PolicyDenied.as_str(),
            "It was not allowed to do this. Change the request, or allow it under Permissions, and try again.",
        ),
        (
            LoopFailureKind::CompactionUnavailable.as_str(),
            "The conversation is too long, and ZLO could not shorten it. Go on in a new thread.",
        ),
        (
            LoopFailureKind::GateNotSupported.as_str(),
            "It needed your permission or a sign-in, and nobody was there to give it. Start it yourself, or allow it beforehand.",
        ),
        (
            LoopFailureKind::WallClockLimit.as_str(),
            "It ran out of the time it may take. Ask for less at once, or tell it to go on.",
        ),
        (
            LoopFailureKind::ModelCallLimit.as_str(),
            "It asked the model as often as it may. Ask for less at once, or tell it to go on.",
        ),
        (
            LoopFailureKind::CapabilityInvocationLimit.as_str(),
            "It used its tools as often as it may. Ask for less at once, or tell it to go on.",
        ),
    ];

    let source_values = loop_failure_kind_as_str_values_from_source();
    let expected_values = expected
        .iter()
        .map(|(category, _)| *category)
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(
        source_values, expected_values,
        "LoopFailureKind::as_str gained or lost a category; update the Tier-2 summary table"
    );

    for (category, expected_summary) in expected {
        let summary = ironclaw_host_api::failure::summary::reborn_failure_summary_for_category(
            Some(category),
        );
        assert_eq!(summary, expected_summary, "category {category}");
        assert_ne!(summary, GENERIC_FAILURE_SUMMARY, "category {category}");
        assert!(
            !summary.trim().eq(category),
            "summary must not be a raw failure category"
        );
    }
}

fn loop_failure_kind_as_str_values_from_source() -> std::collections::BTreeSet<&'static str> {
    const SOURCE: &str = include_str!("../src/loop_exit.rs");
    source_match_string_values(SOURCE, "impl LoopFailureKind")
}

fn source_match_string_values(
    source: &'static str,
    impl_header: &str,
) -> std::collections::BTreeSet<&'static str> {
    let mut in_impl = false;
    let mut values = std::collections::BTreeSet::new();
    for line in source.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with(impl_header) {
            in_impl = true;
            continue;
        }
        if in_impl && trimmed.starts_with("fn to_sanitized_failure") {
            break;
        }
        if in_impl
            && trimmed.starts_with("Self::")
            && trimmed.contains("=>")
            && let Some(value) = quoted_value(trimmed)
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
