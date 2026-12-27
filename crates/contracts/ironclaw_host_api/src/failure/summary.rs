//! Category→summary data tables — the user-facing sentence for a failed run.
//!
//! Moved here from `ironclaw_turn_runner::failure_summary` by PROPOSAL §6.1.1
//! ("failure-summary *data* … joins the existing `failure` module so product
//! stops depending on runner"). Everything in this module is a **pure lookup**:
//! `&str` in, `&'static str` out, no host state and no internal dependency.
//!
//! What deliberately stayed with the producer (`ironclaw_turn_runner`), because
//! it is typed on loop vocabulary this crate must never depend on:
//!
//! - `checkpoint_rejection_host_explanation`, the *writer* half of the
//!   checkpoint-rejection envelope (it takes an `agent_loop` `CheckpointKind`
//!   and a `loop_contracts` `LoopSafeSummary`), and its `checkpoint_stage_name`
//!   stage renderer;
//! - every classifier that decides *which* category applies.
//!
//! The envelope constants below are therefore the single shared definition the
//! split writer and reader both key off. The writer's round-trip test
//! (`checkpoint_rejection_explanation_round_trips_every_stage`) exercises this
//! module across the crate boundary for all four checkpoint stages, so the two
//! halves cannot drift apart silently.

use crate::safe_summary::SafeSummary;
use crate::turn::ModelInvalidOutputDetailReason;

use super::categories::{
    BUDGET_ACCOUNTING_FAILED_CATEGORY, CHECKPOINT_REJECTED_CATEGORY,
    MODEL_CREDENTIALS_UNAVAILABLE_CATEGORY, MODEL_CREDITS_EXHAUSTED_CATEGORY,
    MODEL_NOT_CONFIGURED_CATEGORY, MODEL_SPEND_BUDGET_EXHAUSTED_CATEGORY,
    TRANSCRIPT_WRITE_FAILED_CATEGORY,
};

/// Opening literal of the host-authored checkpoint-rejection envelope. Shared
/// with the writer in `ironclaw_turn_runner::failure_summary`.
pub const CHECKPOINT_REJECTION_PREFIX: &str = "The host rejected the ";
/// Separator between the checkpoint stage name and the bounded cause.
pub const CHECKPOINT_REJECTION_CAUSE_SEPARATOR: &str = " checkpoint because ";
/// Closing remediation clause of the envelope.
pub const CHECKPOINT_REJECTION_REMEDIATION: &str =
    ". Nothing ran after that. Start it again. If it keeps happening, restart ZLO.";
/// Pinned static explanation used when no valid envelope is available.
pub const CHECKPOINT_REJECTION_FALLBACK: &str = "It could not go on from the point it had reached, and nothing ran after that. Start it again. If it keeps happening, restart ZLO.";

/// The closed checkpoint-stage vocabulary the envelope admits. The writer's
/// `checkpoint_stage_name` renders exactly these, one per `CheckpointKind`.
const CHECKPOINT_STAGE_NAMES: [&str; 4] = ["pre-model", "pre-side-effect", "pre-block", "final"];

/// Revalidate a durable checkpoint-rejection explanation before projecting it.
///
/// Persisted failure detail is intentionally generic for compatibility. This
/// parser accepts only the exact host-authored envelope produced by
/// `ironclaw_turn_runner::failure_summary::checkpoint_rejection_host_explanation`,
/// with a closed checkpoint stage and a revalidated [`SafeSummary`] cause.
/// Legacy or malformed detail falls back to the pinned static explanation and
/// never reaches the failure-explainer model.
///
/// The cause is revalidated against [`SafeSummary`], the *canonical* redaction
/// rule. The writer builds the cause from a `LoopSafeSummary`, whose validator
/// delegates to this same rule and adds exactly one bypass — the fixed
/// `INPUT_ENCODE_HUMAN_SUMMARY` literal, which independently satisfies
/// `SafeSummary` (pinned by `loop_input_encode_sentinel_needs_no_bypass_here`).
/// The two validators therefore accept the same set of causes, and moving the
/// reader onto the canonical rule is behavior-preserving rather than a
/// tightening.
pub fn checkpoint_rejection_host_explanation_from_detail(detail: Option<&str>) -> Option<String> {
    let detail = detail?;
    let body = detail
        .strip_prefix(CHECKPOINT_REJECTION_PREFIX)?
        .strip_suffix(CHECKPOINT_REJECTION_REMEDIATION)?;
    let (stage, cause) = body.split_once(CHECKPOINT_REJECTION_CAUSE_SEPARATOR)?;
    if !CHECKPOINT_STAGE_NAMES.contains(&stage) {
        return None;
    }
    if let Err(validation_error) = SafeSummary::new(cause.to_string()) {
        tracing::debug!(
            validation_error = %validation_error,
            "persisted checkpoint rejection cause failed validation; using pinned fallback"
        );
        return None;
    }
    Some(detail.to_string())
}

pub fn reborn_failure_summary_for_category(category: Option<&str>) -> &'static str {
    let Some(category) = category else {
        return unknown_failure_summary();
    };

    if let Some(summary) = pinned_failure_summary_for_category(category) {
        return summary;
    }

    match category {
        // Permanent model-stage failures. Each states plainly that retrying
        // will not help, because these previously routed through the generic
        // host-outage summary that told the user to "retry the run" — advice
        // that could never work for a refused or malformed request.
        "model_stage_request_invalid" => {
            "The model refused the request as invalid. The same request will be refused again, so change it first."
        }
        "model_stage_policy_denied" => {
            "A rule does not allow this model request. Trying again will not help until the rule or the profile's model changes."
        }
        "model_stage_scope_mismatch" => {
            "This model request is outside what the thread may do. Trying again will not help until its settings change."
        }
        "driver_not_found" => "It could not start: the agent it is set to run on is not here.",
        "driver_unavailable" => "It could not start its agent.",
        "driver_failed" => "The agent broke down before it could answer.",
        "driver_invalid_request" => "The agent refused the request before it could answer.",
        "scheduler_executor_panic" => "The agent stopped without a word.",
        "crash_retry_exhausted" => {
            "It broke off several times and could not be picked up again. Try again. If it keeps happening, restart ZLO."
        }
        "host_creation_failed" => {
            "ZLO could not get it started. Try again. If it keeps happening, restart ZLO."
        }
        "route_snapshot_persistence_failed" => "The chosen model could not be saved. Try again.",
        "scheduler_heartbeat_failed" => "ZLO lost track of it while it worked. Try again.",
        "exit_application_failed" => {
            "It finished, but its result could not be saved. Try again. If it keeps happening, restart ZLO."
        }
        "lease_expired" => "ZLO lost track of it while it worked. Try again.",
        "model_error" => {
            "The model could not be reached. Check its provider in Settings and try again."
        }
        "model_transient" => "The model had a passing problem. Try again.",
        "model_context_overflow" => {
            "The conversation has grown too long for the model. Ask for less at once, or go on in a new thread."
        }
        "model_content_filtered" => {
            "The model's provider blocked the answer. Put the request another way and try again."
        }
        "model_unavailable" => {
            "The model did not answer. Try again in a moment, or choose another model."
        }
        "model_internal" => {
            "The model's provider had a problem of its own. Try again, or choose another model."
        }
        "model_invalid_output" => {
            "The model answered with something ZLO could not use. Try again, or choose another model."
        }
        "model_output_truncated" => {
            "The answer kept getting longer than the model may write. Ask for a shorter one."
        }
        "model_stale_request" => "Its tools changed while it was thinking. Try again.",
        "context_build_failed" => {
            "ZLO could not put together what the model needs to know. Try again. If it keeps happening, restart ZLO."
        }
        "capability_protocol_error" => {
            "A tool answered in a way ZLO could not read. Try again. If it keeps happening, restart ZLO."
        }
        "capability_transient" => "A tool had a passing problem. Try again.",
        "capability_permanent" => {
            "A tool cannot do what was asked. Change the request, or the tool's settings, and try again."
        }
        "capability_input_invalid" => {
            "A tool could not make sense of what it was given. Say more exactly what you want and try again."
        }
        "capability_operation_failed" => {
            "A tool did not finish its work. Try again, and check the tool in Settings if it keeps happening."
        }
        "capability_policy_denied" => {
            "A tool was not allowed to do this. Change the request, or allow it under Permissions, and try again."
        }
        "capability_unavailable" => {
            "A tool it needs did not answer. Try again, and check the tool in Settings if it keeps happening."
        }
        "capability_internal" => {
            "A tool broke down. Try again, and check the tool in Settings if it keeps happening."
        }
        "iteration_limit" => {
            "It took all the steps it may take and had no answer yet. Ask for less at once, or tell it to go on."
        }
        "invalid_model_output" => {
            "The model answered with something ZLO could not use. Try again, or choose another model."
        }
        CHECKPOINT_REJECTED_CATEGORY => CHECKPOINT_REJECTION_FALLBACK,
        "checkpoint_unavailable" => {
            "The point it had reached could not be read back. Try again. If it keeps happening, restart ZLO."
        }
        "driver_bug" => "The agent broke down. Try again. If it keeps happening, restart ZLO.",
        "interrupted_unexpectedly" => "It was cut off before it could finish. Try again.",
        "no_progress_detected" => {
            "It went round in circles and stopped. Say more exactly what you want and try again."
        }
        "policy_denied" => {
            "It was not allowed to do this. Change the request, or allow it under Permissions, and try again."
        }
        "compaction_unavailable" => {
            "The conversation is too long, and ZLO could not shorten it. Go on in a new thread."
        }
        "gate_not_supported" => {
            "It needed your permission or a sign-in, and nobody was there to give it. Start it yourself, or allow it beforehand."
        }
        "wall_clock_limit" => {
            "It ran out of the time it may take. Ask for less at once, or tell it to go on."
        }
        "model_call_limit" => {
            "It asked the model as often as it may. Ask for less at once, or tell it to go on."
        }
        "capability_invocation_limit" => {
            "It used its tools as often as it may. Ask for less at once, or tell it to go on."
        }
        "driver_protocol_violation" => {
            "It ended without an answer ZLO could use. Try again. If it keeps happening, restart ZLO."
        }
        "compaction_invalid_cut_point" => {
            "ZLO could not shorten the long conversation. Try again. If it keeps happening, restart ZLO."
        }
        "compaction_unsupported_mode" => {
            "The conversation is too long, and it cannot be shortened that way. Go on in a new thread."
        }
        "compaction_input_too_large" => {
            "The conversation has grown too long even to shorten. Go on in a new thread."
        }
        "compaction_security_rejected" => {
            "A safety check stopped ZLO from shortening the conversation. Put the request another way and try again."
        }
        "compaction_inference_failed" => {
            "ZLO could not finish shortening the long conversation. Try again, or go on in a new thread."
        }
        "compaction_cancelled" => {
            "It was stopped while the conversation was being shortened. Try again if you still want an answer."
        }
        "compaction_persistence_failed" => {
            "The shortened conversation could not be saved. Try again. If it keeps happening, restart ZLO."
        }
        "host_stage_unavailable_prompt" => {
            "Something in ZLO broke while it was getting ready to think. Try again. If it keeps happening, restart ZLO."
        }
        "host_stage_unavailable_model" => {
            "Something broke between ZLO and the model. Check its provider in Settings and try again."
        }
        "host_stage_unavailable_capability" => {
            "Something in ZLO broke while it was using a tool. Try again. If it keeps happening, restart ZLO."
        }
        "host_stage_unavailable_transcript" => {
            "Something in ZLO broke while its words were being saved. Try again. If it keeps happening, restart ZLO."
        }
        "host_stage_unavailable_checkpoint" => {
            "Something in ZLO broke while its progress was being saved. Try again. If it keeps happening, restart ZLO."
        }
        "host_stage_unavailable_input" => {
            "Something in ZLO broke while it was reading your message. Send it again."
        }
        "host_stage_unavailable_unknown" => {
            "Something in ZLO broke. Try again. If it keeps happening, restart ZLO."
        }
        "unknown_failure" => unknown_failure_summary(),
        _ => unknown_failure_summary(),
    }
}

pub fn reborn_failure_summary_for_category_and_detail(
    category: Option<&str>,
    detail: Option<ModelInvalidOutputDetailReason>,
) -> &'static str {
    let Some(category) = category else {
        return unknown_failure_summary();
    };

    if let Some(summary) = pinned_failure_summary_for_category(category) {
        return summary;
    }

    if matches!(category, "model_invalid_output" | "invalid_model_output")
        && let Some(detail) = detail
    {
        return detail.failure_summary();
    }

    reborn_failure_summary_for_category(Some(category))
}

trait ModelInvalidOutputFailureSummary {
    fn failure_summary(self) -> &'static str;
}

impl ModelInvalidOutputFailureSummary for ModelInvalidOutputDetailReason {
    fn failure_summary(self) -> &'static str {
        match self {
            Self::EmptyAssistantResponse => {
                "The model answered with nothing. Try again, or choose another model."
            }
            Self::UnattendedQuestionEndingResponse => {
                "It ended with a question while nobody was there to answer. Put everything it needs into the automation's instructions."
            }
            Self::TextualToolCallSyntax => {
                "The model wrote down a tool instead of using it. Try again, or choose a model that is good with tools."
            }
            Self::OutsideCapabilitySurface => {
                "The model reached for a tool it does not have here. Say more exactly what you want, or choose another model."
            }
            Self::ToolUseFinishWithoutToolCalls => {
                "The model wanted to use a tool and did not say which. Try again, or choose another model."
            }
            Self::UnsupportedToolCallsForTextOnlyLoop => {
                "The model reached for a tool where only words were asked for. Try again, or choose another model."
            }
            Self::InvalidReturnedToolName => {
                "The model called a tool by a name that does not exist. Try again, or choose another model."
            }
            Self::InvalidToolCallArguments => {
                "The model could not fill in a tool properly. Say more exactly what you want, or choose another model."
            }
            Self::MalformedToolCallArguments => {
                "The model kept filling in a tool in a way that cannot be read. Try again, or choose another model."
            }
        }
    }
}

pub fn pinned_failure_summary_for_category(category: &str) -> Option<&'static str> {
    match category {
        MODEL_CREDITS_EXHAUSTED_CATEGORY => Some(
            "The model's account is out of credit. Add some, or choose another model, and try again.",
        ),
        MODEL_CREDENTIALS_UNAVAILABLE_CATEGORY => Some(
            "The model's provider refused the sign-in. Check its key and address under Providers in Settings, then try again.",
        ),
        MODEL_NOT_CONFIGURED_CATEGORY => Some(
            "This thread has no model yet. Pick one, or set one for the profile, and try again. If there is none to pick, add a provider in Settings.",
        ),
        MODEL_SPEND_BUDGET_EXHAUSTED_CATEGORY => {
            Some("It has spent the money it may spend. Raise its budget, or start again.")
        }
        BUDGET_ACCOUNTING_FAILED_CATEGORY => Some(
            "ZLO could not keep count of what it was using. Try again. If it keeps happening, restart ZLO.",
        ),
        TRANSCRIPT_WRITE_FAILED_CATEGORY => Some(
            "Its words could not be saved. Is the disk full? Try again. If it keeps happening, restart ZLO.",
        ),
        CHECKPOINT_REJECTED_CATEGORY => Some(CHECKPOINT_REJECTION_FALLBACK),
        _ => None,
    }
}

fn unknown_failure_summary() -> &'static str {
    "It broke off before it could answer. Try again. If it keeps happening, restart ZLO."
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dispatch::INPUT_ENCODE_HUMAN_SUMMARY;

    #[test]
    fn reborn_failure_summary_describes_known_category() {
        assert_eq!(
            reborn_failure_summary_for_category(Some("driver_invalid_request")),
            "The agent refused the request before it could answer."
        );
    }

    #[test]
    fn reborn_failure_summary_describes_iteration_limit() {
        assert_eq!(
            reborn_failure_summary_for_category(Some("iteration_limit")),
            "It took all the steps it may take and had no answer yet. Ask for less at once, or tell it to go on."
        );
    }

    #[test]
    fn reborn_failure_summary_falls_back_for_unknown_category() {
        assert_eq!(
            reborn_failure_summary_for_category(Some("unexpected_category")),
            "It broke off before it could answer. Try again. If it keeps happening, restart ZLO."
        );
    }

    #[test]
    fn invalid_model_output_detail_summary_uses_shared_reason() {
        assert_eq!(
            reborn_failure_summary_for_category_and_detail(
                Some("model_invalid_output"),
                Some(ModelInvalidOutputDetailReason::EmptyAssistantResponse),
            ),
            "The model answered with nothing. Try again, or choose another model."
        );
    }

    #[test]
    fn unattended_question_detail_has_scheduled_run_guidance() {
        assert_eq!(
            reborn_failure_summary_for_category_and_detail(
                Some("invalid_model_output"),
                Some(ModelInvalidOutputDetailReason::UnattendedQuestionEndingResponse),
            ),
            "It ended with a question while nobody was there to answer. Put everything it needs into the automation's instructions."
        );
    }

    // The scheduler emits `scheduler_heartbeat_failed` / `scheduler_executor_panic`
    // (see `ironclaw_turn_runner::turn_scheduler`), not the previously-matched
    // `heartbeat_failed` / `driver_panic`. These two assertions pin the live
    // mapping to the real producer strings.
    #[test]
    fn reborn_failure_summary_describes_scheduler_heartbeat_failure() {
        assert_eq!(
            reborn_failure_summary_for_category(Some("scheduler_heartbeat_failed")),
            "ZLO lost track of it while it worked. Try again."
        );
    }

    #[test]
    fn reborn_failure_summary_describes_scheduler_executor_panic() {
        assert_eq!(
            reborn_failure_summary_for_category(Some("scheduler_executor_panic")),
            "The agent stopped without a word."
        );
    }

    #[test]
    fn reborn_failure_summary_omits_internal_system_tool_language() {
        for category in [
            "driver_not_found",
            "driver_unavailable",
            "driver_failed",
            "driver_invalid_request",
            "scheduler_executor_panic",
        ] {
            let summary = reborn_failure_summary_for_category(Some(category)).to_ascii_lowercase();

            assert!(
                !summary.contains("system tool"),
                "{category} leaked system tool wording"
            );
            assert!(
                !summary.contains("temporarily unavailable"),
                "{category} leaked transient host wording"
            );
            assert!(
                !summary.contains("execution driver"),
                "{category} leaked execution driver wording"
            );
        }
    }

    // Regression guard: categories emitted by `LoopFailureKind::as_str()`
    // through the normal loop-exit path must map to specific, honest summaries
    // instead of degrading to the generic fallback (which the LLM failure
    // explainer then paraphrased into a vague "driver protocol error" that
    // masked the real tool failure).
    #[test]
    fn reborn_failure_summary_describes_capability_protocol_error() {
        assert_eq!(
            reborn_failure_summary_for_category(Some("capability_protocol_error")),
            "A tool answered in a way ZLO could not read. Try again. If it keeps happening, restart ZLO."
        );
    }

    #[test]
    fn reborn_failure_summary_maps_every_failure_category_specifically() {
        let generic = reborn_failure_summary_for_category(None);
        for category in [
            "capability_protocol_error",
            "model_error",
            "context_build_failed",
            "invalid_model_output",
            "checkpoint_rejected",
            "checkpoint_unavailable",
            TRANSCRIPT_WRITE_FAILED_CATEGORY,
            "driver_bug",
            "policy_denied",
            "compaction_unavailable",
            "driver_protocol_violation",
            "gate_not_supported",
            "wall_clock_limit",
            "model_call_limit",
            "capability_invocation_limit",
            "iteration_limit",
            "interrupted_unexpectedly",
            "no_progress_detected",
            "driver_not_found",
            "driver_unavailable",
            "driver_failed",
            "driver_invalid_request",
            "scheduler_executor_panic",
            "scheduler_heartbeat_failed",
            "crash_retry_exhausted",
            "host_creation_failed",
            "route_snapshot_persistence_failed",
            "exit_application_failed",
            "lease_expired",
            "model_stage_request_invalid",
            "model_stage_policy_denied",
            "model_stage_scope_mismatch",
            "model_transient",
            "model_context_overflow",
            "model_content_filtered",
            "model_unavailable",
            "model_internal",
            "model_invalid_output",
            "model_output_truncated",
            "model_stale_request",
            "capability_transient",
            "capability_permanent",
            "capability_input_invalid",
            "capability_operation_failed",
            "capability_policy_denied",
            "capability_unavailable",
            "capability_internal",
            "compaction_invalid_cut_point",
            "compaction_unsupported_mode",
            "compaction_input_too_large",
            "compaction_security_rejected",
            "compaction_inference_failed",
            "compaction_cancelled",
            "compaction_persistence_failed",
            "host_stage_unavailable_prompt",
            "host_stage_unavailable_model",
            "host_stage_unavailable_capability",
            "host_stage_unavailable_transcript",
            "host_stage_unavailable_checkpoint",
            "host_stage_unavailable_input",
            "host_stage_unavailable_unknown",
        ] {
            let summary = reborn_failure_summary_for_category(Some(category));
            assert_ne!(
                summary, generic,
                "{category} still degrades to the generic failure summary"
            );
        }
    }

    // Regression guard: the old, never-produced category strings must no longer
    // be specially cased — they now fall through to the generic summary.
    #[test]
    fn reborn_failure_summary_treats_legacy_dead_categories_as_generic() {
        assert_eq!(
            reborn_failure_summary_for_category(Some("heartbeat_failed")),
            "It broke off before it could answer. Try again. If it keeps happening, restart ZLO."
        );
        assert_eq!(
            reborn_failure_summary_for_category(Some("driver_panic")),
            "It broke off before it could answer. Try again. If it keeps happening, restart ZLO."
        );
    }

    /// The reader moved here from `ironclaw_turn_runner` and swapped
    /// `LoopSafeSummary::new` for the canonical [`SafeSummary::new`] it
    /// delegates to. `validate_loop_safe_summary`'s *only* divergence is an
    /// early return for this fixed literal — so if the literal independently
    /// satisfies the canonical rule, the two validators accept exactly the same
    /// set of causes and the move changed no behavior. This pins that premise:
    /// should the sentinel ever gain a character the redaction rule rejects,
    /// this fails rather than silently narrowing what the projection accepts.
    #[test]
    fn loop_input_encode_sentinel_needs_no_bypass_here() {
        assert!(
            SafeSummary::new(INPUT_ENCODE_HUMAN_SUMMARY).is_ok(),
            "the loop validator's one bypass must be redundant under the canonical rule"
        );
    }

    #[test]
    fn checkpoint_rejection_reader_rejects_unknown_stage_and_malformed_envelope() {
        let well_formed = format!(
            "{CHECKPOINT_REJECTION_PREFIX}pre-model{CHECKPOINT_REJECTION_CAUSE_SEPARATOR}safe cause{CHECKPOINT_REJECTION_REMEDIATION}"
        );
        assert_eq!(
            checkpoint_rejection_host_explanation_from_detail(Some(&well_formed)),
            Some(well_formed.clone())
        );

        let unknown_stage = format!(
            "{CHECKPOINT_REJECTION_PREFIX}unknown{CHECKPOINT_REJECTION_CAUSE_SEPARATOR}safe cause{CHECKPOINT_REJECTION_REMEDIATION}"
        );
        assert_eq!(
            checkpoint_rejection_host_explanation_from_detail(Some(&unknown_stage)),
            None
        );

        // A cause that fails the redaction rule falls back rather than
        // projecting raw text at the user.
        let unsafe_cause = format!(
            "{CHECKPOINT_REJECTION_PREFIX}final{CHECKPOINT_REJECTION_CAUSE_SEPARATOR}path/to/secret{CHECKPOINT_REJECTION_REMEDIATION}"
        );
        assert_eq!(
            checkpoint_rejection_host_explanation_from_detail(Some(&unsafe_cause)),
            None
        );

        assert_eq!(
            checkpoint_rejection_host_explanation_from_detail(None),
            None
        );
        assert_eq!(
            checkpoint_rejection_host_explanation_from_detail(Some("not an envelope")),
            None
        );
    }
}
