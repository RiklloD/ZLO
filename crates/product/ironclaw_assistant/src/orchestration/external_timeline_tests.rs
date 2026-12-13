//! How a CLI thread's journaled history reads as timeline rows.

use super::*;

/// CLI timeline rows carry the time the runtime recorded, so a client can
/// order steers and time the work after each one.
#[test]
fn cli_timeline_rows_carry_their_time() {
    let row = |text: &str, at: Option<i64>| HistoryMessage {
        role: HistoryRole::User,
        text: text.to_string(),
        tool_calls: Vec::new(),
        run_id: Some("r1".into()),
        hidden: false,
        at,
        steer_id: None,
    };
    let thread = ThreadId::new("cli-times").unwrap();
    let rows = super::super::external::timeline_values(
        &thread,
        &[row("start", Some(1_763_600_000_000)), row("no time", None)],
    );
    assert_eq!(rows[0]["created_at"], "2025-11-20T00:53:20+00:00");
    assert!(rows[1]["created_at"].is_null());
}

/// Regression (ZLO "seven preambles"): a CLI run's assistant text that a
/// tool call or a later assistant row follows is commentary, flagged on the
/// wire so clients subdue and fold it; only the run's last row (the answer)
/// and a still-open last row go unflagged.
#[test]
fn cli_timeline_marks_pre_tool_assistant_rows_as_commentary() {
    let msg = |role: HistoryRole, text: &str, calls: &[&str], run: &str| HistoryMessage {
        role,
        text: text.to_string(),
        tool_calls: calls.iter().map(|c| c.to_string()).collect(),
        run_id: Some(run.into()),
        hidden: false,
        at: None,
        steer_id: None,
    };
    let thread = ThreadId::new("cli-commentary").unwrap();
    let rows = super::super::external::timeline_values(
        &thread,
        &[
            msg(HistoryRole::User, "spin up 2", &[], "r1"),
            msg(
                HistoryRole::Assistant,
                "I'll launch two subagents.",
                &["t3_delegate(a)"],
                "r1",
            ),
            msg(HistoryRole::Tool, "ok", &[], "r1"),
            msg(
                HistoryRole::Assistant,
                "I'll launch two fresh subagents.",
                &[],
                "r1",
            ),
            msg(HistoryRole::Assistant, "", &["t3_delegate(b)"], "r1"),
            msg(HistoryRole::Tool, "ok", &[], "r1"),
            msg(HistoryRole::Assistant, "Both are running.", &[], "r1"),
            msg(HistoryRole::User, "thanks", &[], "r2"),
            msg(HistoryRole::Assistant, "Still working on it", &[], "r2"),
        ],
    );
    // The calls are rows of their own (tool previews), never commentary.
    let flags: Vec<(String, bool)> = rows
        .iter()
        .filter(|r| r["kind"] != "capability_display_preview")
        .map(|r| {
            (
                r["content"].as_str().unwrap().to_string(),
                r["commentary"].as_bool().unwrap_or(false),
            )
        })
        .collect();
    assert_eq!(
        flags,
        vec![
            ("spin up 2".into(), false),
            ("I'll launch two subagents.".into(), true),
            ("I'll launch two fresh subagents.".into(), true),
            ("Both are running.".into(), false),
            ("thanks".into(), false),
            ("Still working on it".into(), false),
        ]
    );
    assert!(
        rows[0].get("commentary").is_none(),
        "the flag is omitted when false"
    );
}

/// Regression (review of the commentary flag): the run's last assistant
/// row is never commentary, whatever calls ride on it. Codex and Muse
/// journal the final answer with the turn's aggregate tool calls; a run
/// can end on a tool call; a steer can be followed by work and no reply.
#[test]
fn cli_timeline_never_marks_a_runs_last_assistant_row_as_commentary() {
    let msg = |role: HistoryRole, text: &str, calls: &[&str], run: &str| HistoryMessage {
        role,
        text: text.to_string(),
        tool_calls: calls.iter().map(|c| c.to_string()).collect(),
        run_id: Some(run.into()),
        hidden: false,
        at: None,
        steer_id: None,
    };
    let flags = |history: &[HistoryMessage]| -> Vec<(String, bool)> {
        let thread = ThreadId::new("cli-last-row").unwrap();
        super::super::external::timeline_values(&thread, history)
            .iter()
            .filter(|r| r["kind"] == "assistant")
            .map(|r| {
                (
                    r["content"].as_str().unwrap().to_string(),
                    r["commentary"].as_bool().unwrap_or(false),
                )
            })
            .collect()
    };
    // Codex/Muse: one final entry carrying every call of the turn.
    assert_eq!(
        flags(&[
            msg(HistoryRole::User, "fix it", &[], "codex"),
            msg(
                HistoryRole::Assistant,
                "Fixed: the test passes.",
                &["shell()", "apply_patch()"],
                "codex"
            ),
        ]),
        vec![("Fixed: the test passes.".into(), false)]
    );
    // Codex after a steer cut: the segment before is commentary.
    assert_eq!(
        flags(&[
            msg(HistoryRole::User, "fix it", &[], "cut"),
            msg(HistoryRole::Assistant, "Looking at it", &["shell()"], "cut"),
            msg(HistoryRole::User, "also the docs", &[], "cut"),
            msg(
                HistoryRole::Assistant,
                "Both done.",
                &["apply_patch()"],
                "cut"
            ),
        ]),
        vec![("Looking at it".into(), true), ("Both done.".into(), false)]
    );
    // A run that ends on a tool call (stopped, or a steer then work).
    assert_eq!(
        flags(&[
            msg(HistoryRole::User, "go", &[], "stop"),
            msg(
                HistoryRole::Assistant,
                "Running the suite.",
                &["bash(cargo test)"],
                "stop"
            ),
            msg(HistoryRole::Tool, "ok", &[], "stop"),
            msg(HistoryRole::User, "and clippy", &[], "stop"),
            msg(HistoryRole::Assistant, "", &["bash(cargo clippy)"], "stop"),
            msg(HistoryRole::Tool, "ok", &[], "stop"),
        ]),
        vec![("Running the suite.".into(), false)]
    );
}

/// Codex, Muse and Antigravity journal a turn in the order it happened
/// (each message, then the calls it led to as a text-less entry), so the
/// reloaded timeline is the live one: commentary rows, each followed by its
/// calls, the steer in place, the answer last and never glued to the
/// commentary before it.
#[test]
fn cli_timeline_of_an_ordered_journal_reads_like_the_live_turn() {
    let msg = |role: HistoryRole, text: &str, calls: &[&str]| HistoryMessage {
        role,
        text: text.to_string(),
        tool_calls: calls.iter().map(|c| c.to_string()).collect(),
        run_id: Some("r1".into()),
        hidden: false,
        at: Some(1_763_600_000_000),
        steer_id: None,
    };
    let (user, assistant) = (HistoryRole::User, HistoryRole::Assistant);
    let thread = ThreadId::new("cli-ordered").unwrap();
    let rows = super::super::external::timeline_values(
        &thread,
        &[
            msg(user, "fix it", &[]),
            msg(assistant, "Checking the config.", &[]),
            msg(assistant, "", &["shell(cat a.toml)"]),
            msg(assistant, "Running the tests.", &[]),
            msg(assistant, "", &["shell(cargo test)"]),
            msg(user, "also the docs", &[]),
            msg(assistant, "Updating docs.", &[]),
            msg(assistant, "", &["apply_patch()"]),
            msg(assistant, "Both done.", &[]),
        ],
    );
    let shape: Vec<(String, bool)> = rows
        .iter()
        .map(|r| {
            let text = if r["kind"] == "capability_display_preview" {
                let content: serde_json::Value =
                    serde_json::from_str(r["content"].as_str().unwrap()).unwrap();
                content["title"].as_str().unwrap().to_string()
            } else {
                r["content"].as_str().unwrap().to_string()
            };
            (text, r["commentary"].as_bool().unwrap_or(false))
        })
        .collect();
    let row = |text: &str, commentary: bool| (text.to_string(), commentary);
    assert_eq!(
        shape,
        vec![
            row("fix it", false),
            row("Checking the config.", true),
            row("cli.shell", false),
            row("Running the tests.", true),
            row("cli.shell", false),
            row("also the docs", false),
            row("Updating docs.", true),
            row("cli.apply_patch", false),
            row("Both done.", false),
        ]
    );
}

/// Regression (D1 of the 2026-12-13 review): Codex, Muse and Antigravity
/// journal each step with the time it happened, a call between two
/// messages as its own text-less entry. Such a row keeps its time (no bump
/// past the next words said in the same millisecond), so a reload shows
/// every call between the words around it, and a steer that declined a
/// call lands after that call.
#[test]
fn cli_timeline_calls_keep_their_step_time_and_a_declining_steer_follows_its_call() {
    use ironclaw_orchestrator::model::{Author, SteerState};
    use ironclaw_orchestrator::runtime::SteerId;
    use ironclaw_orchestrator::steers::SteerRecord;

    let t0: i64 = 1_763_600_000_000;
    let msg = |role: HistoryRole, text: &str, calls: &[&str], at: i64| HistoryMessage {
        role,
        text: text.to_string(),
        tool_calls: calls.iter().map(|c| c.to_string()).collect(),
        run_id: Some("r1".into()),
        hidden: false,
        at: Some(at),
        steer_id: None,
    };
    let (user, assistant) = (HistoryRole::User, HistoryRole::Assistant);
    let thread = ThreadId::new("cli-step-times").unwrap();
    let mut rows = super::super::external::timeline_values(
        &thread,
        &[
            msg(user, "fix it", &[], t0),
            msg(assistant, "Checking the config.", &[], t0 + 10),
            msg(assistant, "", &["shell(cat a.toml)"], t0 + 20),
            // Said the millisecond the call before it finished.
            msg(assistant, "Running the tests.", &[], t0 + 20),
            msg(assistant, "", &["shell(cargo test)"], t0 + 30),
            msg(assistant, "Skipped the tests.", &[], t0 + 50),
        ],
    );
    // The person declined `cargo test` by steering while it waited.
    let steer = SteerRecord {
        id: SteerId::new("s1").unwrap(),
        thread_id: thread.clone(),
        run_id: Some("r1".into()),
        text: "no, skip the tests".into(),
        created_by: Author::User,
        state: SteerState::Read,
        queue_id: None,
        sent_at: t0 + 40,
        updated_at: t0 + 40,
        unattended: false,
        declared_reads: Vec::new(),
    };
    super::super::external::annotate_steers(&mut rows, &[steer]);
    // Clients order a CLI timeline by `created_at` (a stable sort).
    let at = |r: &serde_json::Value| {
        chrono::DateTime::parse_from_rfc3339(r["created_at"].as_str().unwrap())
            .unwrap()
            .timestamp_millis()
    };
    rows.sort_by_key(at);
    let labels: Vec<String> = rows
        .iter()
        .map(|r| {
            if r["kind"] == "capability_display_preview" {
                let content: serde_json::Value =
                    serde_json::from_str(r["content"].as_str().unwrap()).unwrap();
                content["title"].as_str().unwrap().to_string()
            } else {
                r["content"].as_str().unwrap().to_string()
            }
        })
        .collect();
    assert_eq!(
        labels,
        [
            "fix it",
            "Checking the config.",
            "cli.shell",
            "Running the tests.",
            "cli.shell",
            "no, skip the tests",
            "Skipped the tests.",
        ]
    );
}
