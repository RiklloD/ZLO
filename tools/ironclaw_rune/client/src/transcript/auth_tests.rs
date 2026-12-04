//! Sign-in gates and fix-it lines, from the frames and timeline rows the
//! gateway sends to the rows the chat draws.

use super::*;
use crate::wire::StreamFrame;

const RUN: &str = "6f1c1c0e-0000-4000-8000-0000000000a1";
const INV: &str = "6f1c1c0e-0000-4000-8000-0000000000c1";

fn frame(json: serde_json::Value) -> StreamEvent {
    serde_json::from_value::<StreamFrame>(json)
        .expect("frame decodes")
        .event
}

fn items(items: serde_json::Value) -> StreamEvent {
    frame(serde_json::json!({
        "cursor": "c", "type": "projection_update",
        "state": { "thread_id": "t1", "items": items }
    }))
}

fn auth_gate(auth_context: serde_json::Value) -> StreamEvent {
    items(serde_json::json!([{ "gate": {
        "run_id": RUN, "gate_kind": "auth", "gate_ref": "gate:auth:1",
        "headline": "Connect Gmail", "body": "Sign in to continue.",
        "auth_context": auth_context,
    } }]))
}

fn the_gate(t: &Transcript) -> Row {
    t.rows()
        .into_iter()
        .find(|r| matches!(r, Row::Gate { .. }))
        .expect("a gate row")
}

fn card(row: &Row) -> AuthCard {
    match row {
        Row::Gate { auth: Some(a), .. } => (**a).clone(),
        other => panic!("no sign-in challenge on {other:?}"),
    }
}

/// The `auth_required` frame is the only one carrying the sign-in link; it
/// used to be dropped, leaving a card that could only say "use the browser".
#[test]
fn the_auth_required_frame_opens_a_sign_in_card_with_its_link() {
    let mut t = Transcript::default();
    let applied = t.apply(frame(serde_json::json!({
        "cursor": "c1", "type": "auth_required",
        "prompt": {
            "turn_run_id": RUN, "auth_request_ref": "gate:auth:1",
            "headline": "Connect Gmail", "body": "Sign in to continue.",
            "challenge_kind": "oauth_url", "provider": "google",
            "authorization_url": "https://accounts.example/o/oauth2/auth?state=s1",
        }
    })));
    assert!(applied.changed);
    let row = the_gate(&t);
    assert!(matches!(
        &row,
        Row::Gate { kind: ProductGateKind::Auth, gate_ref, run_id, state: GateState::Open, .. }
            if gate_ref == "gate:auth:1" && run_id == RUN
    ));
    let card = card(&row);
    assert_eq!(card.provider.as_deref(), Some("google"));
    assert_eq!(
        card.challenge,
        AuthChallenge::OAuth {
            url: Some("https://accounts.example/o/oauth2/auth?state=s1".into())
        }
    );
}

/// The live `gate` frame names no kind. It used to stamp every gate an
/// approval, turning a sign-in into Approve/Decline buttons.
#[test]
fn a_live_gate_frame_keeps_the_sign_in_kind_and_its_challenge() {
    let mut t = Transcript::default();
    t.apply(auth_gate(serde_json::json!({
        "challenge_kind": "oauth_url", "provider": "google",
        "authorization_url": "https://accounts.example/auth",
    })));
    t.apply(frame(serde_json::json!({
        "cursor": "c2", "type": "gate",
        "prompt": { "turn_run_id": RUN, "gate_ref": "gate:auth:1",
                    "headline": "Connect Gmail", "body": "Sign in to continue." }
    })));
    let row = the_gate(&t);
    assert!(matches!(
        row,
        Row::Gate {
            kind: ProductGateKind::Auth,
            ..
        }
    ));
    assert!(matches!(
        card(&row).challenge,
        AuthChallenge::OAuth { url: Some(_) }
    ));

    // A gate the projection never described is still an approval.
    t.apply(frame(serde_json::json!({
        "cursor": "c3", "type": "gate",
        "prompt": { "turn_run_id": RUN, "gate_ref": "g-approve",
                    "headline": "Run shell?", "body": "" }
    })));
    assert!(t.rows().iter().any(|r| matches!(r,
        Row::Gate { gate_ref, kind: ProductGateKind::Approval, auth: None, .. } if gate_ref == "g-approve")));
}

#[test]
fn each_challenge_kind_reaches_the_card() {
    let mut t = Transcript::default();
    t.apply(auth_gate(serde_json::json!({
        "challenge_kind": "manual_token", "provider": "github", "account_label": "GitHub PAT",
        "connection": { "channel": "github", "input_placeholder": "ghp_…",
                        "submit_label": "Save token" },
    })));
    let c = card(&the_gate(&t));
    assert_eq!(c.provider.as_deref(), Some("github"));
    assert_eq!(c.account_label.as_deref(), Some("GitHub PAT"));
    assert_eq!(c.extension_id.as_deref(), Some("github"));
    assert_eq!(
        c.challenge,
        AuthChallenge::ManualToken {
            placeholder: Some("ghp_…".into()),
            submit_label: Some("Save token".into()),
        }
    );

    let mut t = Transcript::default();
    t.apply(auth_gate(serde_json::json!({
        "challenge_kind": "pairing",
        "pairing": { "channel": "telegram", "display_name": "Telegram",
                     "instructions": "Send /start 7KQ2 to the bot.", "code": "7KQ2",
                     "deep_link": "https://t.me/zlo_bot?start=7KQ2",
                     "expires_at": "2026-12-04T12:00:00Z" },
    })));
    let c = card(&the_gate(&t));
    assert_eq!(c.extension_id.as_deref(), Some("telegram"));
    assert_eq!(
        c.challenge,
        AuthChallenge::Pairing {
            code: "7KQ2".into(),
            instructions: "Send /start 7KQ2 to the bot.".into(),
            deep_link: Some("https://t.me/zlo_bot?start=7KQ2".into()),
        }
    );

    // A device link's scannable payload is the vendor's login token: the
    // row keeps the code and the words, never the payload.
    let mut t = Transcript::default();
    t.apply(auth_gate(serde_json::json!({
        "challenge_kind": "device_link",
        "device_link": { "provider": "signal", "display_name": "Signal",
                         "step": "display", "instructions": "Scan this from your phone.",
                         "qr_payload": "sgnl://linkdevice?uuid=SECRET", "code": "ABCD-1234",
                         "expires_at": "2026-12-04T12:00:00Z", "revision": 1,
                         "poll_interval_ms": 2000, "extension_id": "signal" },
    })));
    let row = the_gate(&t);
    let c = card(&row);
    assert_eq!(c.extension_id.as_deref(), Some("signal"));
    assert_eq!(
        c.challenge,
        AuthChallenge::DeviceLink {
            instructions: "Scan this from your phone.".into(),
            code: Some("ABCD-1234".into()),
            in_browser: false,
        }
    );
    assert!(!format!("{row:?}").contains("SECRET"), "{row:?}");

    // What production sends for a scan step: the payload and no code. The
    // card cannot show the code to scan, so it hands off to the browser
    // (which draws it); the payload still never reaches the row.
    let mut t = Transcript::default();
    t.apply(auth_gate(serde_json::json!({
        "challenge_kind": "device_link",
        "device_link": { "provider": "signal", "display_name": "Signal",
                         "step": "display", "display_kind": "qr_code",
                         "instructions": "Open Signal on your device and scan or open this to link it.",
                         "qr_payload": "sgnl://linkdevice?uuid=SECRET",
                         "expires_at": "2026-12-04T12:00:00Z", "revision": 1,
                         "poll_interval_ms": 2000, "extension_id": "signal" },
    })));
    let row = the_gate(&t);
    assert!(matches!(
        card(&row).challenge,
        AuthChallenge::DeviceLink {
            code: None,
            in_browser: true,
            ..
        }
    ));
    assert!(!format!("{row:?}").contains("SECRET"), "{row:?}");

    // A link the browser should not open is dropped, not offered.
    let mut t = Transcript::default();
    t.apply(auth_gate(serde_json::json!({
        "challenge_kind": "oauth_url", "authorization_url": "file:///etc/passwd",
    })));
    assert_eq!(
        card(&the_gate(&t)).challenge,
        AuthChallenge::OAuth { url: None }
    );
}

/// A later projection frame without the challenge (an older gateway's
/// snapshot) keeps the one the live frame gave.
#[test]
fn a_snapshot_without_the_challenge_keeps_the_live_one() {
    let mut t = Transcript::default();
    t.apply(frame(serde_json::json!({
        "cursor": "c1", "type": "auth_required",
        "prompt": { "turn_run_id": RUN, "auth_request_ref": "gate:auth:1",
                    "headline": "Connect", "body": "", "challenge_kind": "manual_token",
                    "provider": "github" }
    })));
    t.apply(items(serde_json::json!([{ "gate": {
        "run_id": RUN, "gate_kind": "auth", "gate_ref": "gate:auth:1", "headline": "Connect",
    } }])));
    assert!(matches!(
        card(&the_gate(&t)).challenge,
        AuthChallenge::ManualToken { .. }
    ));
}

fn failed_call_then_remedy(trust: &str) -> TimelinePage {
    let preview = serde_json::json!({
        "invocation_id": INV, "capability_id": "gmail.send", "status": "failed",
        "title": "gmail.send", "output_summary": "Gmail isn't connected",
    });
    let reference = serde_json::json!({
        "version": 1, "result_ref": "result:r1", "safe_summary": "failed",
        "model_observation": {
            "schema_version": 1, "status": "error", "summary": "The call failed.",
            "detail": { "kind": "generic_failure", "failure_kind": "operation_failed",
                        "detail": "Connect Gmail in Settings, then try again." },
            "trust": trust,
        }
    });
    serde_json::from_value(serde_json::json!({
        "thread": { "thread_id": "t1" },
        "messages": [
            { "message_id": "m1", "sequence": 1, "kind": "user", "status": "accepted",
              "turn_run_id": RUN, "content": "mail Bo" },
            { "message_id": "m2", "sequence": 2, "kind": "capability_display_preview",
              "status": "finalized", "turn_run_id": RUN, "content": preview.to_string() },
            { "message_id": "m3", "sequence": 3, "kind": "tool_result_reference",
              "status": "finalized", "turn_run_id": RUN, "content": reference.to_string() },
            { "message_id": "m4", "sequence": 4, "kind": "assistant", "status": "finalized",
              "turn_run_id": RUN, "content": "Gmail needs connecting first." },
        ]
    }))
    .expect("timeline decodes")
}

/// A failed call's host-authored remedy shows as a fix-it line right after
/// the call, pointing at the extension the call went to.
#[test]
fn a_host_authored_remedy_becomes_a_fix_it_line_after_its_call() {
    let mut t = Transcript::default();
    t.apply(items(serde_json::json!([{ "capability_activity": {
        "invocation_id": INV, "turn_run_id": RUN, "thread_id": "t1",
        "capability_id": "gmail.send", "status": "failed", "provider": "gmail",
        "updated_at": "2026-12-04T10:00:00Z" } }])));
    t.set_timeline(failed_call_then_remedy("host_authored"));
    let rows = t.rows();
    let tool = rows
        .iter()
        .position(|r| matches!(r, Row::Tool { key, .. } if key == &format!("tool:{INV}")))
        .expect("the failed call");
    let fix = rows
        .iter()
        .position(|r| matches!(r, Row::FixIt { .. }))
        .expect("the fix-it line");
    assert!(fix > tool, "after the call: {rows:?}");
    assert!(matches!(
        &rows[fix],
        Row::FixIt { key, run_id, text, extension }
            if key == "fix:m3" && run_id == RUN
                && text == "Connect Gmail in Settings, then try again."
                && extension.as_deref() == Some("gmail")
    ));

    // Reloading the timeline keeps one line, not two.
    t.set_timeline(failed_call_then_remedy("host_authored"));
    assert_eq!(
        t.rows()
            .iter()
            .filter(|r| matches!(r, Row::FixIt { .. }))
            .count(),
        1
    );
}

/// Without the live activity the extension is unknown: the line still
/// shows, with nothing to deep-link to. Untrusted error text never does.
#[test]
fn a_remedy_without_a_known_extension_or_trust() {
    let mut t = Transcript::default();
    t.set_timeline(failed_call_then_remedy("host_authored"));
    assert!(t.rows().iter().any(|r| matches!(r,
        Row::FixIt { extension: None, text, .. } if text.starts_with("Connect Gmail"))));

    let mut t = Transcript::default();
    t.set_timeline(failed_call_then_remedy("untrusted_tool_output"));
    assert!(!t.rows().iter().any(|r| matches!(r, Row::FixIt { .. })));
}

fn status(run: &str, status: &str) -> StreamEvent {
    items(serde_json::json!([{ "run_status": { "run_id": run, "status": status } }]))
}

const RUN2: &str = "6f1c1c0e-0000-4000-8000-0000000000a9";

/// One park as the gateway sends it: the run's blocked status and its gate
/// in one projection frame.
fn park(run: &str, gate_ref: &str) -> StreamEvent {
    items(serde_json::json!([
        { "run_status": { "run_id": run, "status": "blocked_auth" } },
        { "gate": { "run_id": run, "gate_kind": "auth", "gate_ref": gate_ref,
                    "headline": "Connect",
                    "auth_context": { "challenge_kind": "manual_token", "provider": "github" } } },
    ]))
}

/// A late copy of a gate item alone (a replayed frame), with no park.
fn late_copy(run: &str, gate_ref: &str) -> StreamEvent {
    items(serde_json::json!([{ "gate": {
        "run_id": run, "gate_kind": "auth", "gate_ref": gate_ref, "headline": "Connect",
    } }]))
}

/// Every gate row with `gate_ref`, as (run, state).
fn gates_named(t: &Transcript, gate: &str) -> Vec<(String, GateState)> {
    t.rows()
        .into_iter()
        .filter_map(|r| match r {
            Row::Gate {
                gate_ref,
                run_id,
                state,
                ..
            } if gate_ref == gate => Some((run_id, state)),
            _ => None,
        })
        .collect()
}

/// A run that resumes from sign-in A and parks on sign-in B: A's card
/// stays closed (it used to reopen on B's `blocked` status, and a token
/// pasted into it stored a credential while B stayed parked), and a late
/// copy of A's item does not reopen it either.
#[test]
fn a_resolved_sign_in_stays_closed_when_the_run_parks_on_the_next() {
    let (a, b) = ("gate:auth:a", "gate:auth:b");
    let mut t = Transcript::default();
    t.apply(park(RUN, a));
    assert_eq!(gates_named(&t, a), vec![(RUN.into(), GateState::Open)]);
    assert!(t.gate_open(RUN, a));

    t.apply(status(RUN, "running"));
    t.apply(park(RUN, b));
    assert_eq!(
        gates_named(&t, a),
        vec![(RUN.into(), GateState::Closed(None))]
    );
    assert_eq!(gates_named(&t, b), vec![(RUN.into(), GateState::Open)]);
    assert!(!t.gate_open(RUN, a), "a stale card takes no token");
    assert!(t.gate_open(RUN, b));
    assert!(!t.gate_open(RUN, "gate:auth:unknown"));
    assert!(!t.gate_open(RUN2, b), "another run's gate is not this one");

    t.apply(late_copy(RUN, a));
    assert_eq!(
        gates_named(&t, a),
        vec![(RUN.into(), GateState::Closed(None))]
    );
}

/// The gateway reuses a gate ref for the same capability and credential,
/// even when the same run resumes and parks again. Each park is a fresh
/// card: the first attempt's answer does not stick to it, and it takes a
/// token. A late copy of the old park (no new blocked status) stays shut.
#[test]
fn the_same_run_parking_again_on_the_same_ref_opens_a_fresh_card() {
    let a = "gate:auth:a";
    let mut t = Transcript::default();
    t.apply(park(RUN, a));
    t.mark_gate_resolving(a, GateDecision::Approve { always: false });
    t.apply(status(RUN, "running"));
    assert_eq!(
        gates_named(&t, a),
        vec![(
            RUN.into(),
            GateState::Closed(Some(GateDecision::Approve { always: false }))
        )]
    );
    t.apply(late_copy(RUN, a));
    assert!(!t.gate_open(RUN, a), "a replayed copy is not a park");

    t.apply(park(RUN, a));
    assert_eq!(gates_named(&t, a), vec![(RUN.into(), GateState::Open)]);
    assert!(t.gate_open(RUN, a), "the new park takes a token");

    t.apply(status(RUN, "running"));
    t.apply(late_copy(RUN, a));
    assert_eq!(
        gates_named(&t, a),
        vec![(RUN.into(), GateState::Closed(None))]
    );
}

/// A later run parked on the same ref gets its own open card; the earlier
/// run's stays closed where it was, and a late copy of the old run's park
/// does not take the new card over.
#[test]
fn a_later_run_on_the_same_ref_opens_its_own_card() {
    let a = "gate:auth:a";
    let mut t = Transcript::default();
    t.apply(park(RUN, a));
    t.mark_gate_resolving(a, GateDecision::Decline);
    t.apply(status(RUN, "running"));
    t.apply(status(RUN, "completed"));
    t.apply(park(RUN2, a));
    let rows = gates_named(&t, a);
    assert!(rows.contains(&(RUN2.into(), GateState::Open)), "{rows:?}");
    assert!(
        rows.iter()
            .any(|(run, st)| run == RUN && matches!(st, GateState::Closed(_))),
        "{rows:?}"
    );
    assert!(t.gate_open(RUN2, a));
    assert!(!t.gate_open(RUN, a));

    t.apply(late_copy(RUN, a));
    assert!(
        t.gate_open(RUN2, a),
        "the old run's copy leaves the new card alone"
    );
    assert!(!t.gate_open(RUN, a));
}

/// A coding-agent CLI run never reports a blocked status: every snapshot is
/// `running` followed by the gates still open. Those stay open.
#[test]
fn a_cli_snapshot_keeps_its_open_gates_open() {
    let snapshot = || {
        items(serde_json::json!([
            { "run_status": { "run_id": RUN, "status": "running" } },
            { "gate": { "run_id": RUN, "gate_kind": "approval", "gate_ref": "gate:cli-1",
                        "headline": "Run zsh?" } },
        ]))
    };
    let mut t = Transcript::default();
    t.apply(snapshot());
    t.apply(snapshot());
    assert_eq!(
        gates_named(&t, "gate:cli-1"),
        vec![(RUN.into(), GateState::Open)]
    );
    assert!(t.gate_open(RUN, "gate:cli-1"));
    // Answered here: the bridge's `running` after it closes it.
    t.mark_gate_resolving("gate:cli-1", GateDecision::Approve { always: false });
    t.apply(status(RUN, "running"));
    assert_eq!(
        gates_named(&t, "gate:cli-1"),
        vec![(
            RUN.into(),
            GateState::Closed(Some(GateDecision::Approve { always: false }))
        )]
    );
}

/// Two CLI approvals wait at once and the person answers one. The bridge
/// closes only that gate but then reports a run-wide `running`: the other
/// stays actionable (it used to close with it). It closes once a snapshot
/// (the set of gates still open) leaves it out, or the run ends.
#[test]
fn answering_one_cli_approval_leaves_the_others_open() {
    let gate = |r: &str| {
        serde_json::json!({ "gate": { "run_id": RUN, "gate_kind": "approval",
                                      "gate_ref": r, "headline": "Run zsh?" } })
    };
    let running = serde_json::json!({ "run_status": { "run_id": RUN, "status": "running" } });
    let mut t = Transcript::default();
    t.apply(items(serde_json::json!([
        running,
        gate("gate:cli-1"),
        gate("gate:cli-2")
    ])));
    t.mark_gate_resolving("gate:cli-1", GateDecision::Approve { always: false });
    t.apply(status(RUN, "running"));
    assert!(!t.gate_open(RUN, "gate:cli-1"), "the answered one settles");
    assert_eq!(
        gates_named(&t, "gate:cli-2"),
        vec![(RUN.into(), GateState::Open)]
    );
    assert!(
        t.gate_open(RUN, "gate:cli-2"),
        "the other is still actionable"
    );

    // Answered elsewhere: a lone run-wide status says nothing about which.
    t.apply(status(RUN, "running"));
    assert!(t.gate_open(RUN, "gate:cli-2"));
    // A snapshot that no longer lists it is the closure.
    t.apply(items(serde_json::json!([running, { "text": {
        "id": format!("text:{RUN}:0"), "run_id": RUN, "body": "Working.", "narration": false
    } }])));
    assert!(!t.gate_open(RUN, "gate:cli-2"), "the snapshot left it out");
    assert_eq!(
        gates_named(&t, "gate:cli-2"),
        vec![(RUN.into(), GateState::Closed(None))]
    );
}

/// The card's park identity: a fresh park of the same ref is a new one,
/// even when the resume and the new park land in one batch of frames with
/// nothing read in between (what a paste field is tied to).
#[test]
fn a_re_park_in_one_batch_is_a_new_park() {
    let a = "gate:auth:a";
    let mut t = Transcript::default();
    t.apply(park(RUN, a));
    let first = t.gate_park(RUN, a).expect("an open park");
    t.apply(status(RUN, "running"));
    t.apply(park(RUN, a));
    let second = t.gate_park(RUN, a).expect("open again");
    assert_ne!(first, second, "another park, another identity");
    assert!(t.gate_open(RUN, a));
    t.apply(late_copy(RUN, a));
    assert_eq!(t.gate_park(RUN, a), Some(second), "a copy is the same park");
    t.apply(status(RUN, "running"));
    assert_eq!(t.gate_park(RUN, a), None, "closed: no open park");
}

/// Two connectors fail in one run and only the first left a stored
/// preview: the stored result names no invocation, so no remedy can be
/// tied to one plugin for sure, and neither line offers a plugin button
/// (the second used to borrow the first's, opening the wrong plugin).
#[test]
fn a_remedy_never_points_at_a_plugin_it_cannot_be_sure_of() {
    const INV2: &str = "6f1c1c0e-0000-4000-8000-0000000000c9";
    let mut t = Transcript::default();
    for (inv, cap, ext) in [(INV, "gmail.send", "gmail"), (INV2, "slack.post", "slack")] {
        t.apply(items(serde_json::json!([{ "capability_activity": {
            "invocation_id": inv, "turn_run_id": RUN, "thread_id": "t1",
            "capability_id": cap, "status": "failed", "provider": ext,
            "updated_at": "2026-12-04T10:00:00Z" } }])));
    }
    let mut page = failed_call_then_remedy("host_authored");
    let mut second: TimelineMessage = page.messages[2].clone();
    second.message_id = "m5".into();
    second.sequence = 5;
    page.messages.push(second);
    t.set_timeline(page);
    let fixes: Vec<Option<String>> = t
        .rows()
        .into_iter()
        .filter_map(|r| match r {
            Row::FixIt { extension, .. } => Some(extension),
            _ => None,
        })
        .collect();
    assert_eq!(fixes, vec![None, None], "text, but no plugin button");
}
