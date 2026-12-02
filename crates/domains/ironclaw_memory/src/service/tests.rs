use super::*;
use ironclaw_host_api::resource::ResourceScope;

const QUERY: &str = "needle";
const MIB: usize = 1 << 20;
const HEAD_MATCH: &str = "needle-alpha-record";
const MATCH_AFTER_CAP: &str = "needle-beta-record";
const MATCH_MIDDLE: &str = "needle-gamma-record";
const MATCH_TAIL: &str = "needle-delta-record";

/// A 1 MiB ASCII body with `QUERY` starting at `query_at` (or absent).
fn mib_body(query_at: Option<usize>) -> String {
    let mut body = vec![b'a'; MIB];
    if let Some(at) = query_at {
        body[at..at + QUERY.len()].copy_from_slice(QUERY.as_bytes());
    }
    String::from_utf8(body).expect("ASCII body is valid UTF-8")
}

/// A 1 MiB ASCII body with each `(position, text)` overlay written over
/// the `a` padding.
fn mib_body_with(overlays: &[(usize, &str)]) -> String {
    let mut body = vec![b'a'; MIB];
    for &(at, text) in overlays {
        body[at..at + text.len()].copy_from_slice(text.as_bytes());
    }
    String::from_utf8(body).expect("ASCII body is valid UTF-8")
}

/// A provider that overrides NOTHING — every `MemoryService` method (including
/// `record_interaction`) is inherited from the trait default.
struct NonRecordingProvider;
impl MemoryService for NonRecordingProvider {}

/// The two retrieval lanes fail closed by default: a provider that does
/// not implement a lane reports `unavailable` (and, once bound, the host
/// only calls lanes the provider's manifest declares).
#[tokio::test]
async fn lane_defaults_fail_closed_as_unavailable() {
    let provider = NonRecordingProvider;
    let request = || MemoryServiceContextRequest {
        query: "anything".to_string(),
        max_snippets: 5,
        context_profile_id: MemoryContextProfileId::new("default").expect("profile id"),
    };
    let invocation = || MemoryInvocation {
        scope: ResourceScope::system(),
        correlation_id: CorrelationId::new(),
    };

    let long = provider
        .read_long_term(invocation(), request())
        .await
        .expect_err("default read_long_term must fail closed");
    assert_eq!(long.kind(), MemoryServiceErrorKind::Unavailable);

    let short = provider
        .read_short_term(invocation(), request())
        .await
        .expect_err("default read_short_term must fail closed");
    assert_eq!(short.kind(), MemoryServiceErrorKind::Unavailable);
}

/// The default `record_interaction` is a host-driven no-op: it must NOT error
/// (unlike the other default methods, which fail closed as `unavailable`) and
/// must report `recorded: false` so a provider that does not opt in still lets
/// the host's after-turn recording seam complete cleanly.
#[tokio::test]
async fn record_interaction_default_is_noop_returning_not_recorded() {
    let provider = NonRecordingProvider;
    let invocation = MemoryInvocation {
        scope: ResourceScope::system(),
        correlation_id: CorrelationId::new(),
    };
    let request = MemoryServiceRecordRequest {
        messages: vec![
            MemoryInteractionMessage {
                role: MemoryInteractionRole::User,
                content: "hello".to_string(),
                name: Some("user-1".to_string()),
            },
            MemoryInteractionMessage {
                role: MemoryInteractionRole::Assistant,
                content: "hi there".to_string(),
                name: Some("agent-1".to_string()),
            },
        ],
        turn_run_id: Some("run-1".to_string()),
        metadata: json!({}),
    };

    let response = provider
        .record_interaction(invocation, request)
        .await
        .expect("default record_interaction must be an infallible no-op");

    assert!(
        !response.recorded,
        "a provider that does not override record_interaction must report recorded=false"
    );
}

#[test]
fn write_request_rejects_out_of_scope_targets() {
    // A traversal-shaped target must be rejected at the contract layer, ahead
    // of provider dispatch — the model-facing schema is not host-enforced, and
    // a swapped provider (e.g. mem0) would otherwise use the target verbatim.
    for target in [
        "",
        "   ",
        "/abs",
        "../escape",
        "notes/../secrets",
        "notes\\evil",
    ] {
        let input = json!({ "target": target, "content": "x" });
        let result = MemoryServiceWriteRequest::from_tool_input(&input);
        assert!(
            result.is_err_and(|error| error.kind() == MemoryServiceErrorKind::Input),
            "target {target:?} must be rejected as out-of-scope"
        );
    }
}

#[test]
fn write_request_accepts_reserved_names_and_relative_paths() {
    // Reserved names and ordinary relative document paths are unaffected.
    for target in [
        "daily_log",
        "memory",
        "heartbeat",
        "bootstrap",
        "notes/sub.md",
    ] {
        let input = json!({ "target": target, "content": "x" });
        assert!(
            MemoryServiceWriteRequest::from_tool_input(&input).is_ok(),
            "target {target:?} must be accepted"
        );
    }
}

#[test]
fn write_request_default_daily_log_target_is_accepted() {
    // The defaulted target (no `target` field) must also pass the guard.
    let input = json!({ "content": "x" });
    let request =
        MemoryServiceWriteRequest::from_tool_input(&input).expect("default target is in-scope");
    assert_eq!(request.target, "daily_log");
}

#[test]
fn write_request_parses_expected_content_hash() {
    let request = MemoryServiceWriteRequest::from_tool_input(&json!({
        "target": "memory",
        "content": "curated",
        "append": false,
        "expected_content_hash": "abc123"
    }))
    .expect("conditional write input parses");

    assert_eq!(request.expected_content_hash.as_deref(), Some("abc123"));
}

#[test]
fn write_request_rejects_malformed_expected_content_hash() {
    let error = MemoryServiceWriteRequest::from_tool_input(&json!({
        "target": "memory",
        "content": "curated",
        "append": false,
        "expected_content_hash": 1
    }))
    .expect_err("a malformed expectation must not become an unconditional write");

    assert_eq!(error.kind(), MemoryServiceErrorKind::Input);
}

#[test]
fn write_request_allows_null_or_omitted_expected_content_hash() {
    for input in [
        json!({"target": "memory", "content": "x"}),
        json!({
            "target": "memory",
            "content": "x",
            "expected_content_hash": null
        }),
    ] {
        let request = MemoryServiceWriteRequest::from_tool_input(&input)
            .expect("null or omitted expectation remains optional");
        assert_eq!(request.expected_content_hash, None);
    }
}

#[test]
fn a_degraded_write_or_search_stays_a_success_with_a_model_visible_reason() {
    let write = write_response_output(MemoryServiceWriteResponse {
        status: MemoryWriteStatus::Written,
        path: "notes.md".to_string(),
        append: false,
        content_length: 12,
        replacements: None,
        message: None,
        degraded: Some(MemoryDegradation::EmbeddingBudgetExhausted),
    });
    assert_eq!(write["status"], "written");
    assert_eq!(write["degraded"]["reason"], "embedding_budget_exhausted");
    assert!(
        write["degraded"]["note"]
            .as_str()
            .unwrap()
            .contains("Saved in full")
    );

    let search = search_response_output(MemoryServiceSearchResponse {
        query: "car".to_string(),
        results: Vec::new(),
        degraded: Some(MemoryDegradation::EmbeddingBudgetExhausted),
    });
    assert_eq!(search["degraded"]["reason"], "embedding_budget_exhausted");
    assert!(
        search["degraded"]["note"]
            .as_str()
            .unwrap()
            .contains("full-text")
    );

    let plain = search_response_output(MemoryServiceSearchResponse {
        query: "car".to_string(),
        results: Vec::new(),
        degraded: None,
    });
    assert!(
        plain.get("degraded").is_none(),
        "no field when not degraded"
    );
}

#[test]
fn conflict_write_output_is_model_visible() {
    let output = write_response_output(MemoryServiceWriteResponse {
        status: MemoryWriteStatus::Conflict,
        path: "MEMORY.md".to_string(),
        append: false,
        content_length: 0,
        replacements: None,
        message: Some("Document changed since it was read.".to_string()),
        degraded: None,
    });

    assert_eq!(output["status"], "conflict");
    assert!(
        output["message"]
            .as_str()
            .is_some_and(|message| message.contains("changed"))
    );
}

#[test]
fn search_output_bounds_oversized_content_around_exact_query() {
    const QUERY: &str = "needle";
    const RESULT_BOUND: usize = 8 * 1024;
    let position = RESULT_BOUND + 512;
    let mut oversized = "a".repeat(position + QUERY.len() + RESULT_BOUND);
    oversized.replace_range(position..position + QUERY.len(), QUERY);

    let output = search_response_output(MemoryServiceSearchResponse {
        query: QUERY.to_string(),
        results: vec![MemoryServiceSearchResult {
            content: oversized,
            score: 1.0,
            path: "oversized.md".to_string(),
            is_hybrid_match: false,
        }],
        degraded: None,
    });
    let content = output["results"][0]["content"]
        .as_str()
        .expect("search result content is a string");

    assert!(content.len() <= RESULT_BOUND);
    assert!(content.contains(QUERY));
}

#[test]
fn small_snippet_is_returned_unchanged() {
    let snippet = "a tiny memory note".to_string();
    assert_eq!(bound_search_result_content(snippet.clone(), QUERY), snippet);
}

#[test]
fn empty_snippet_is_returned_unchanged() {
    assert_eq!(
        bound_search_result_content(String::new(), QUERY),
        String::new()
    );
}

#[test]
fn snippet_exactly_at_bound_is_returned_unchanged() {
    let snippet = "a".repeat(MAX_SEARCH_RESULT_CONTENT_BYTES);
    let bounded = bound_search_result_content(snippet.clone(), QUERY);
    assert_eq!(bounded, snippet);
}

#[test]
fn snippet_one_byte_over_bound_is_cut_to_exact_cap() {
    // No exact literal query occurrence, so the fallback head lands
    // exactly on the cap: an ASCII body one byte over the bound
    // truncates to precisely MAX_SEARCH_RESULT_CONTENT_BYTES bytes.
    let body = "a".repeat(MAX_SEARCH_RESULT_CONTENT_BYTES + 1);
    let bounded = bound_search_result_content(body, QUERY);
    assert_eq!(bounded, "a".repeat(MAX_SEARCH_RESULT_CONTENT_BYTES));
    assert_eq!(bounded.len(), MAX_SEARCH_RESULT_CONTENT_BYTES);
}

#[test]
fn oversized_body_with_exact_literal_query_retains_head_match() {
    // The query occurs literally near the start, so the excerpt window
    // starts at the snippet's head and the match survives verbatim.
    let body = mib_body(Some(10));
    let bounded = bound_search_result_content(body.clone(), QUERY);
    assert!(bounded.len() <= MAX_SEARCH_RESULT_CONTENT_BYTES);
    assert!(bounded.starts_with(&format!("{}{}", "a".repeat(10), QUERY)));
    assert!(bounded.contains(QUERY));
    assert_eq!(bound_search_result_content(body.clone(), QUERY), bounded);
}

#[test]
fn no_exact_occurrence_falls_back_to_bounded_head() {
    // The backend may stem or otherwise normalize a match this provider
    // cannot reproduce literally. The preview is then an honest bounded
    // head — never positioned excerpts — and a query occurrence beyond
    // the cap stays invisible instead of being falsely claimed as a match.
    let body = mib_body(Some(MIB / 2));
    let bounded = bound_search_result_content(body, "nonexistent");
    assert_eq!(bounded.len(), MAX_SEARCH_RESULT_CONTENT_BYTES);
    assert!(!bounded.contains(QUERY));
}

#[test]
fn exact_literal_occurrence_beyond_head_is_retained() {
    // With an exact literal query match the preview positions a window
    // around it, so an occurrence in the body's middle — beyond a plain
    // head cut — is retained.
    let body = mib_body(Some(MIB / 2));
    let bounded = bound_search_result_content(body.clone(), QUERY);
    assert!(bounded.len() <= MAX_SEARCH_RESULT_CONTENT_BYTES);
    assert!(bounded.contains(QUERY));
    assert_eq!(bound_search_result_content(body, QUERY), bounded);
}

#[test]
fn exact_query_near_cap_keeps_the_full_match_beyond_head() {
    let query = format!("q{}z", "x".repeat(MAX_SEARCH_RESULT_CONTENT_BYTES - 66));
    let position = MAX_SEARCH_RESULT_CONTENT_BYTES + 128;
    let mut body = "a".repeat(position + query.len() + 512);
    body.replace_range(position..position + query.len(), &query);

    let bounded = bound_search_result_content(body, &query);

    assert!(bounded.len() <= MAX_SEARCH_RESULT_CONTENT_BYTES);
    assert!(bounded.contains(&query));
}

#[test]
fn overlapping_excerpt_windows_preserve_contiguous_source() {
    let first = 4_000;
    let second = 4_100;
    let mut body = "a".repeat(MAX_SEARCH_RESULT_CONTENT_BYTES + 1_000);
    body.replace_range(first..first + QUERY.len(), QUERY);
    body.replace_range(second..second + QUERY.len(), QUERY);
    let expected = body
        [first - SEARCH_EXCERPT_PRE_BYTES..second + QUERY.len() + SEARCH_EXCERPT_POST_BYTES]
        .to_string();

    let bounded = bound_search_result_content(body, QUERY);

    assert_eq!(bounded, expected);
    assert!(!bounded.contains(SEARCH_EXCERPT_DELIMITER));
}

#[test]
fn matching_is_exact_literal_not_case_folded() {
    // An uppercase variant is NOT an exact literal match of the lowercase
    // query: no case folding, so the preview falls back to the head and
    // does not position windows it cannot substantiate.
    let body = mib_body(Some(MIB / 2)).replace(QUERY, "NEEDLE");
    let bounded = bound_search_result_content(body, QUERY);
    assert_eq!(bounded.len(), MAX_SEARCH_RESULT_CONTENT_BYTES);
    assert!(!bounded.contains(QUERY));
}

#[test]
fn oversized_1mib_multiple_matches_retain_each_query_context() {
    // Matches near the head, just beyond the result cap, in the middle,
    // and near the tail must all remain visible when their combined
    // excerpts fit. Returning only the head would hide three valid
    // matches from the caller.
    let body = mib_body_with(&[
        (100, HEAD_MATCH),
        (MAX_SEARCH_RESULT_CONTENT_BYTES + 64, MATCH_AFTER_CAP),
        (MIB / 2, MATCH_MIDDLE),
        (MIB - 256, MATCH_TAIL),
    ]);
    let bounded = bound_search_result_content(body.clone(), QUERY);
    assert!(bounded.len() <= MAX_SEARCH_RESULT_CONTENT_BYTES);
    assert!(
        std::str::from_utf8(bounded.as_bytes()).is_ok(),
        "excerpts must stay valid UTF-8"
    );
    for token in [HEAD_MATCH, MATCH_AFTER_CAP, MATCH_MIDDLE, MATCH_TAIL] {
        assert!(bounded.contains(token), "missing {token} in {bounded:?}");
    }
    assert_eq!(
        bound_search_result_content(body, QUERY),
        bounded,
        "excerpting must be deterministic"
    );
}

#[test]
fn many_occurrences_stop_at_cap_with_complete_prefix() {
    // ~200 occurrences in 1 MiB: far more than the cap can hold, so the
    // excerpt list stops at the cap with the leading excerpts intact —
    // never a full dump, never a dangling delimiter.
    let mut overlays = Vec::new();
    for i in 0..200 {
        overlays.push((i * (MIB / 200), QUERY));
    }
    let body = mib_body_with(&overlays);
    let bounded = bound_search_result_content(body.clone(), QUERY);
    assert!(bounded.len() <= MAX_SEARCH_RESULT_CONTENT_BYTES);
    assert!(bounded.contains(QUERY));
    assert!(
        bounded.matches(SEARCH_EXCERPT_DELIMITER).count() >= 2,
        "several excerpts must have been joined before the cap"
    );
    assert!(
        !bounded.ends_with(SEARCH_EXCERPT_DELIMITER),
        "no trailing delimiter"
    );
    assert_eq!(bound_search_result_content(body, QUERY), bounded);
}

#[test]
fn multibyte_excerpt_windows_never_split_chars() {
    // Three-byte chars around the occurrence: the pre-window start
    // (position - 128, and 128 % 3 == 2) and the post-window end both
    // round to whole characters, so the excerpt stays valid UTF-8 and
    // the matching record survives.
    let mut body = String::new();
    body.push_str(&"€".repeat(4000));
    body.push_str(HEAD_MATCH);
    body.push_str(&"€".repeat(4000));
    let bounded = bound_search_result_content(body, QUERY);
    assert!(bounded.len() <= MAX_SEARCH_RESULT_CONTENT_BYTES);
    assert!(std::str::from_utf8(bounded.as_bytes()).is_ok());
    assert!(bounded.contains(HEAD_MATCH));
}

#[test]
fn multibyte_excerpt_desired_end_rounds_down_to_a_char_boundary() {
    let body = format!("{}{}{}", "a".repeat(8_500), QUERY, "€".repeat(300));

    let bounded = bound_search_result_content(body, QUERY);

    assert!(bounded.len() <= MAX_SEARCH_RESULT_CONTENT_BYTES);
    assert!(bounded.contains(QUERY));
    assert!(std::str::from_utf8(bounded.as_bytes()).is_ok());
    assert!(bounded.ends_with('€'));
}

#[test]
fn match_already_covered_by_the_previous_tail_excerpt_is_not_duplicated() {
    let first = 8_900;
    let second = 8_950;
    let mut body = "a".repeat(9_000);
    body.replace_range(first..first + QUERY.len(), QUERY);
    body.replace_range(second..second + QUERY.len(), QUERY);
    let expected = body[first - SEARCH_EXCERPT_PRE_BYTES..].to_string();

    let bounded = bound_search_result_content(body, QUERY);

    assert_eq!(bounded, expected);
    assert_eq!(bounded.matches(QUERY).count(), 2);
    assert!(!bounded.contains(SEARCH_EXCERPT_DELIMITER));
}

#[test]
fn contiguous_long_match_that_cannot_fit_stops_at_the_complete_prefix() {
    let query = "q".repeat(4_100);
    let body = query.repeat(2);

    let bounded = bound_search_result_content(body, &query);

    assert_eq!(bounded.len(), query.len() + SEARCH_EXCERPT_POST_BYTES);
    assert!(bounded.starts_with(&query));
    assert!(bounded.len() <= MAX_SEARCH_RESULT_CONTENT_BYTES);
}

#[test]
fn cap_clipped_multibyte_excerpt_rounds_start_and_end_to_char_boundaries() {
    let query = "q".repeat(3_903);
    let mut body = query.clone();
    body.push_str(&"a".repeat(1_000));
    body.push_str(&"€".repeat(400));
    body.push_str(&query);
    body.push_str(&"€".repeat(400));

    let bounded = bound_search_result_content(body, &query);

    assert!(bounded.len() <= MAX_SEARCH_RESULT_CONTENT_BYTES);
    assert_eq!(bounded.matches(&query).count(), 2);
    assert!(bounded.contains(SEARCH_EXCERPT_DELIMITER));
    assert!(std::str::from_utf8(bounded.as_bytes()).is_ok());
    assert!(bounded.ends_with('q'));
}

#[test]
fn empty_query_keeps_bounded_head() {
    // The empty query matches everywhere; excerpting would degenerate to
    // the whole snippet, so the preview stays a plain head — the query
    // near the start survives only because it is inside the head.
    let body = mib_body(Some(10));
    let bounded = bound_search_result_content(body.clone(), "");
    assert_eq!(bounded.len(), MAX_SEARCH_RESULT_CONTENT_BYTES);
    assert_eq!(bounded, &body[..MAX_SEARCH_RESULT_CONTENT_BYTES]);
}

#[test]
fn query_longer_than_cap_falls_back_to_head() {
    // A single excerpt cannot fit the query plus its context, so the
    // excerpt builder yields nothing and the preview stays an honest
    // head rather than a truncated query fragment.
    let body = mib_body(Some(0));
    let query = "a".repeat(MAX_SEARCH_RESULT_CONTENT_BYTES + 1);
    let bounded = bound_search_result_content(body.clone(), &query);
    assert_eq!(bounded.len(), MAX_SEARCH_RESULT_CONTENT_BYTES);
    assert_eq!(bounded, &body[..MAX_SEARCH_RESULT_CONTENT_BYTES]);
}

#[test]
fn multibyte_head_cut_never_splits_chars() {
    // Three-byte chars: the 8192-byte cut lands mid-character (8192 % 3
    // == 2) and must round down to a whole number of chars. No exact
    // literal occurrence, so this exercises the head fallback.
    let body = "€".repeat(2731);
    assert!(body.len() > MAX_SEARCH_RESULT_CONTENT_BYTES);
    let bounded = bound_search_result_content(body.clone(), QUERY);
    assert!(bounded.len() <= MAX_SEARCH_RESULT_CONTENT_BYTES);
    assert_eq!(bounded, "€".repeat(MAX_SEARCH_RESULT_CONTENT_BYTES / 3));
}

#[test]
fn truncated_preview_is_deterministic() {
    let body = mib_body(Some(10));
    assert_eq!(
        bound_search_result_content(body.clone(), QUERY),
        bound_search_result_content(body, QUERY)
    );
}
