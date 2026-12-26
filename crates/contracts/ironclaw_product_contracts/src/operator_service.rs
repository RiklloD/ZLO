//! The deployment-operator control plane's product-side ports (PROPOSAL
//! §6.1.3, §6.9.2).
//!
//! Four ports and their wire vocabulary: operator readiness status, the
//! operator log ring, the operator metrics exposition, and OS-service
//! lifecycle control. None of them is implemented by `ironclaw_assistant` —
//! the log ring, the metrics, and the service lifecycle live in
//! `ironclaw_operator`, the readiness status in
//! `ironclaw_composition` — which is exactly why declaring them here
//! rather than in `ironclaw_assistant` un-inverts the ownership: the operator
//! crate compiles against the product boundary instead of against the crate it
//! sits beside.
//!
//! Product keeps what it owns: the fail-closed `Unsupported*` defaults, the
//! `Static*` doubles, the frozen `logs`/`operator_logs` view descriptors, and
//! the operator *command-plane* response envelope that wraps these DTOs.
//!
//! The wire vocabulary these ports speak is declared once, in
//! [`crate::product_wire`], and imported here — this module holds the ports
//! themselves plus the context-value normalizer both sides of the log ring
//! must agree on.

use async_trait::async_trait;

use crate::product_wire::{
    RebornLogQueryRequest, RebornLogQueryResponse, RebornOperatorStatusResponse,
    RebornServiceLifecycleRequest, RebornServiceLifecycleResponse,
};
use crate::surface::{ProductSurfaceCaller, ProductSurfaceError};

/// Longest operator-log context value that crosses the wire. Values are
/// normalized to this bound by their producer (the log ring), so a caller
/// filtering on a context field never has to reason about an unbounded string.
const OPERATOR_LOGS_CONTEXT_MAX_BYTES: usize = 256;
const OPERATOR_LOG_CONTEXT_TRUNCATED_SUFFIX: &str = " ... [truncated]";

/// Bound an operator-log context value (thread/run/turn/tool id, tool name,
/// source) to the wire limit, marking the cut so a truncated value is not
/// mistaken for a short one.
///
/// This lives with the DTO rather than with either side because both sides
/// need the same answer: the log ring normalizes on write, and product's
/// operator-logs query bounds the caller's filter the same way. Two copies
/// would let a filter stop matching the entries it was meant to select.
pub fn normalize_operator_log_context_value(value: &str) -> String {
    truncate_utf8_with_suffix(value, OPERATOR_LOGS_CONTEXT_MAX_BYTES)
}

fn truncate_utf8_with_suffix(value: &str, max_bytes: usize) -> String {
    if value.len() <= max_bytes {
        return value.to_string();
    }

    if max_bytes <= OPERATOR_LOG_CONTEXT_TRUNCATED_SUFFIX.len() {
        return OPERATOR_LOG_CONTEXT_TRUNCATED_SUFFIX[..max_bytes].to_string();
    }

    let mut end = max_bytes - OPERATOR_LOG_CONTEXT_TRUNCATED_SUFFIX.len();
    while end > 0 && !value.is_char_boundary(end) {
        end -= 1;
    }

    let mut truncated = String::with_capacity(max_bytes);
    truncated.push_str(&value[..end]);
    truncated.push_str(OPERATOR_LOG_CONTEXT_TRUNCATED_SUFFIX);
    truncated
}
/// Deployment readiness for the operator surface.
///
/// Implemented by `ironclaw_composition` (it is the only layer that can
/// see every subsystem a readiness check reports on); product supplies the
/// `Static`/`Unsupported` doubles.
#[async_trait]
pub trait OperatorStatusService: Send + Sync {
    async fn status(
        &self,
        caller: ProductSurfaceCaller,
    ) -> Result<RebornOperatorStatusResponse, ProductSurfaceError>;
}

/// The operator log ring's query side. Implemented by
/// `ironclaw_operator::operator_logs::OperatorLogBuffer`.
#[async_trait]
pub trait OperatorLogsService: Send + Sync {
    async fn query_logs(
        &self,
        caller: ProductSurfaceCaller,
        request: RebornLogQueryRequest,
    ) -> Result<RebornLogQueryResponse, ProductSurfaceError>;
}

/// The process's operator metrics as Prometheus text exposition (format
/// 0.0.4). Implemented by `ironclaw_operator::metrics::OperatorMetrics`;
/// served by the WebUI transport on an operator-only scrape route.
///
/// Synchronous on purpose: the exposition is a render of an in-process
/// registry, never a backend read. The rendered text carries no tenant, user,
/// thread, or run identifiers — label cardinality is bounded by the
/// implementor.
pub trait OperatorMetricsService: Send + Sync {
    fn render_prometheus(&self) -> String;
}

/// OS-service (install/start/stop/status) control for the host process.
/// Implemented by `ironclaw_operator::operator_service_lifecycle`.
#[async_trait]
pub trait OperatorServiceLifecycleService: Send + Sync {
    async fn control_service(
        &self,
        caller: ProductSurfaceCaller,
        request: RebornServiceLifecycleRequest,
    ) -> Result<RebornServiceLifecycleResponse, ProductSurfaceError>;
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::product_wire::{
        RebornLogLevel, RebornOperatorStatusSeverity, RebornOperatorStatusState,
        RebornServiceLifecycleAction, RebornServiceLifecycleState,
    };

    /// A `RebornLogQueryRequest` built through the setters round-trips its
    /// filters. The setters are the only way a caller narrows a query, and a
    /// setter that dropped its value would silently widen every log read.
    #[test]
    fn log_query_setters_each_land_on_their_own_field() {
        let request = RebornLogQueryRequest::default()
            .set_limit(7)
            .set_cursor("cursor")
            .set_level(RebornLogLevel::Warn)
            .set_target("target")
            .set_thread_id("thread")
            .set_run_id("run")
            .set_turn_id("turn")
            .set_tool_call_id("tool-call")
            .set_tool_name("tool")
            .set_source("source")
            .set_tail(true)
            .set_follow(true);

        assert_eq!(request.limit, Some(7));
        assert_eq!(request.cursor.as_deref(), Some("cursor"));
        assert_eq!(request.level, Some(RebornLogLevel::Warn));
        assert_eq!(request.target.as_deref(), Some("target"));
        assert_eq!(request.thread_id.as_deref(), Some("thread"));
        assert_eq!(request.run_id.as_deref(), Some("run"));
        assert_eq!(request.turn_id.as_deref(), Some("turn"));
        assert_eq!(request.tool_call_id.as_deref(), Some("tool-call"));
        assert_eq!(request.tool_name.as_deref(), Some("tool"));
        assert_eq!(request.source.as_deref(), Some("source"));
        assert!(request.tail);
        assert!(request.follow);
    }

    /// The bound is enforced *and* marked. An over-long value must come back
    /// within the limit and must be distinguishable from a value that merely
    /// happened to be short, or a filter would silently stop matching the
    /// entries it was written to select.
    #[test]
    fn log_context_normalization_bounds_and_marks_the_cut() {
        let short = "thread-42";
        assert_eq!(normalize_operator_log_context_value(short), short);

        let long = "x".repeat(OPERATOR_LOGS_CONTEXT_MAX_BYTES * 2);
        let bounded = normalize_operator_log_context_value(&long);
        assert!(bounded.len() <= OPERATOR_LOGS_CONTEXT_MAX_BYTES);
        assert!(bounded.ends_with(OPERATOR_LOG_CONTEXT_TRUNCATED_SUFFIX));
        assert_ne!(bounded, long);

        // A multi-byte value is cut on a character boundary, not mid-codepoint
        // (the cut is byte-counted, so this is the failure mode to pin).
        //
        // Both widths, deliberately — but note what neither of them proves.
        // The cut offset is 256 - 16 = 240, and 2, 3, and 4 all divide 240, so
        // **any** homogeneous repeat lands exactly on a boundary and the
        // back-up loop never executes. A test built only from `glyph.repeat(n)`
        // looks like it covers the multi-byte case and does not; the shifted
        // input below is what actually drives the loop.
        for glyph in ["é", "€"] {
            let multibyte = glyph.repeat(OPERATOR_LOGS_CONTEXT_MAX_BYTES);
            let bounded = normalize_operator_log_context_value(&multibyte);
            assert!(bounded.len() <= OPERATOR_LOGS_CONTEXT_MAX_BYTES);
            assert!(bounded.ends_with(OPERATOR_LOG_CONTEXT_TRUNCATED_SUFFIX));
            // The prefix is whole characters: re-parsing is what proves the cut
            // did not land inside a codepoint. (`String` cannot hold invalid
            // UTF-8, so slicing mid-codepoint would have panicked above — this
            // asserts the *content*, that no replacement char crept in.)
            let kept = bounded
                .strip_suffix(OPERATOR_LOG_CONTEXT_TRUNCATED_SUFFIX)
                .expect("the cut is marked");
            assert!(!kept.is_empty());
            assert!(kept.chars().all(|ch| ch.to_string() == glyph));
        }

        // Force the back-up: one ASCII byte then 3-byte characters puts the
        // boundaries at 1, 4, 7 … (≡ 1 mod 3). The cut offset 240 ≡ 0, so the
        // loop must walk back to 238 before it can slice. Without this input
        // the loop body is never executed by any test in this file.
        let shifted = format!("x{}", "€".repeat(OPERATOR_LOGS_CONTEXT_MAX_BYTES));
        let bounded = normalize_operator_log_context_value(&shifted);
        assert!(bounded.len() <= OPERATOR_LOGS_CONTEXT_MAX_BYTES);
        assert!(bounded.ends_with(OPERATOR_LOG_CONTEXT_TRUNCATED_SUFFIX));
        let kept = bounded
            .strip_suffix(OPERATOR_LOG_CONTEXT_TRUNCATED_SUFFIX)
            .expect("the cut is marked");
        // Backed up strictly below the naive offset — the proof the loop ran.
        assert!(
            kept.len()
                < OPERATOR_LOGS_CONTEXT_MAX_BYTES - OPERATOR_LOG_CONTEXT_TRUNCATED_SUFFIX.len()
        );
        assert!(kept.starts_with('x'));
        assert!(kept.chars().skip(1).all(|ch| ch == '€'));
    }

    /// The degenerate bound: a limit shorter than the truncation marker itself.
    ///
    /// Unreachable through `normalize_operator_log_context_value`, whose bound
    /// is a 256-byte constant — so it is reached here directly, through the
    /// private helper. It is a fail-safe, not dead code: it is what stops the
    /// `max_bytes - SUFFIX.len()` subtraction below it from underflowing if the
    /// constant is ever lowered, and an untested fail-safe is how an arithmetic
    /// panic reaches a log-query path.
    #[test]
    fn log_context_bound_shorter_than_the_marker_does_not_underflow() {
        let marker = OPERATOR_LOG_CONTEXT_TRUNCATED_SUFFIX.len();

        for max_bytes in [0, 1, marker - 1, marker] {
            let bounded = truncate_utf8_with_suffix(&"x".repeat(marker * 4), max_bytes);
            assert_eq!(bounded.len(), max_bytes);
            assert_eq!(bounded, OPERATOR_LOG_CONTEXT_TRUNCATED_SUFFIX[..max_bytes]);
        }

        // One byte above the marker takes the normal path and still fits.
        let bounded = truncate_utf8_with_suffix(&"x".repeat(marker * 4), marker + 1);
        assert!(bounded.len() <= marker + 1);
        assert!(bounded.ends_with(OPERATOR_LOG_CONTEXT_TRUNCATED_SUFFIX));

        // The other half of the same fail-safe: the `end > 0` arm of the
        // back-up loop. Every case above is ASCII, so `is_char_boundary` is
        // true on the first look and the loop never runs — the guard is only
        // reached when the walk backs all the way to zero, which needs a
        // multi-byte character straddling the cut.
        //
        // `marker + 1` puts the cut at offset 1, inside the leading 3-byte
        // character, so `end` steps 1 -> 0 and the loop must stop on `end > 0`
        // rather than underflow. Nothing of the value survives, which is the
        // correct answer: there is no whole character that fits.
        let bounded = truncate_utf8_with_suffix(&"€".repeat(marker * 4), marker + 1);
        assert_eq!(
            bounded, OPERATOR_LOG_CONTEXT_TRUNCATED_SUFFIX,
            "when no whole character fits, the bound is the marker alone"
        );
    }

    /// The wire forms are snake_case and stable — the WebUI reads these strings
    /// directly, so a rename is a breaking wire change, not a refactor.
    #[test]
    fn operator_dtos_keep_their_snake_case_wire_forms() {
        assert_eq!(
            serde_json::to_string(&RebornOperatorStatusState::NotConfigured).expect("serializes"),
            "\"not_configured\""
        );
        assert_eq!(
            serde_json::to_string(&RebornOperatorStatusSeverity::Critical).expect("serializes"),
            "\"critical\""
        );
        assert_eq!(
            serde_json::to_string(&RebornServiceLifecycleAction::Install).expect("serializes"),
            "\"install\""
        );
        assert_eq!(
            serde_json::to_string(&RebornServiceLifecycleState::Unsupported).expect("serializes"),
            "\"unsupported\""
        );
        // Log levels are lowercase, not snake_case — a different `rename_all`
        // on a neighbouring enum, and the one most likely to be "tidied".
        assert_eq!(
            serde_json::to_string(&RebornLogLevel::Warn).expect("serializes"),
            "\"warn\""
        );
    }
}
