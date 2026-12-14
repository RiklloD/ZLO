use zlo_client::inbox::{InboxRow, InboxState, InboxStatus};

use super::*;
use crate::onboarding::gateway::Computer;
use crate::remote::config_sync::tests::{settle, two_computers};
use crate::test_gateway::Answer;

const PAGE: &str = r#"{"header":{"source_thread_id":"t1","runtime_id":"ironclaw",
    "handoff":"Context handoff (x).","rows":1},"first_row":0,
    "rows":[{"kind":"user","content":"plan the fence"}]}"#;

fn row(status: Option<InboxStatus>) -> InboxRow {
    serde_json::from_value(serde_json::json!({
        "thread_id": "t1", "profile_id": "default", "state": "inbox",
        "last_activity_at": 1, "status": status,
    }))
    .expect("row")
}

#[test]
fn a_thread_is_carried_to_the_other_computer_and_opened_there() {
    let (mut s, mut pump, gw_a, gw_b) = two_computers(Computer::ThisMac);
    gw_a.route("/move/export", Answer::ok(PAGE));
    gw_a.route("/move/done", Answer::ok(r#"{"ok":true}"#));
    gw_b.route("/thread-arrivals", Answer::ok(r#"{"thread_id":"t9"}"#));
    assert_eq!(
        targets(&s, "this-mac"),
        vec![Target {
            key: "env-b".into(),
            label: "Box B".into()
        }]
    );

    send(&mut s, "this-mac", "t1", "env-b");
    assert!(sending(&s, "this-mac", "t1"));
    settle(&mut s, &mut pump);

    // Read from this Mac, posted to the box, then this Mac is told.
    assert_eq!(gw_a.requests_to("/move/export"), 1);
    assert_eq!(gw_b.requests_to("/thread-arrivals"), 1);
    assert_eq!(gw_b.requests_to("/move/export"), 0);
    let done = gw_a.bodies_to("/move/done");
    assert_eq!(done.len(), 1);
    assert!(done[0].contains(r#""to_thread_id":"t9""#), "{}", done[0]);
    assert!(done[0].contains(r#""to_label":"Box B""#), "{}", done[0]);
    let posted = gw_b.bodies_to("/thread-arrivals");
    assert!(
        posted[0].contains(r#""from_label":"This Mac""#),
        "{}",
        posted[0]
    );
    // The thread opens on the box.
    assert!(!sending(&s, "this-mac", "t1"));
    assert_eq!(s.onboarding.computer.key(), "env-b");
    assert_eq!(crate::workspace::active_id(&s), Some("t9"));
    assert!(s.remote.thread_move.failed.is_none());
}

#[test]
fn a_refused_send_says_why_and_nothing_reaches_the_other_computer() {
    let (mut s, mut pump, gw_a, gw_b) = two_computers(Computer::ThisMac);
    gw_a.route(
        "/move/export",
        Answer::ok(
            r#"{"ok":false,"error":"thread_running","message":"This thread is still working. Send it once the turn ends."}"#,
        ),
    );
    send(&mut s, "this-mac", "t1", "env-b");
    settle(&mut s, &mut pump);
    assert_eq!(gw_b.requests_to("/thread-arrivals"), 0);
    assert_eq!(gw_a.requests_to("/move/done"), 0);
    assert_eq!(s.onboarding.computer.key(), "this-mac");
    let (_, thread, why) = s.remote.thread_move.failed.clone().expect("failure kept");
    assert_eq!(thread, "t1");
    assert!(why.starts_with("This thread is still working"), "{why}");
}

#[test]
fn a_working_thread_cannot_be_sent() {
    assert!(blocker(Some(&row(Some(InboxStatus::Working)))).is_some());
    assert!(blocker(Some(&row(Some(InboxStatus::Background)))).is_some());
    assert!(blocker(Some(&row(None))).is_none());
    assert_eq!(row(None).state, InboxState::Inbox);
}
