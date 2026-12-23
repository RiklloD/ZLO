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
        posted[0].contains(&format!(
            r#""from_label":"{}""#,
            crate::system::this_computer_label()
        )),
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
    let failure = s.remote.thread_move.failed.clone().expect("failure kept");
    assert_eq!(failure.thread, "t1");
    assert_eq!(failure.to_label, "Box B");
    assert!(
        failure.why.starts_with("This thread is still working"),
        "{failure:?}"
    );
}

/// A send that fails is shown wherever the person is looking: a toast,
/// whether or not the thread was open and on whichever computer it was
/// (here a thread of the other computer, sent from its row menu). Before,
/// the reason went only to an open chat on the focused computer.
#[test]
fn a_failed_send_of_an_unopened_thread_on_the_other_computer_shows_a_toast() {
    use rune::{App, AppSpec, Runtime};
    fn no_init() -> State {
        unreachable!("the state is built by the test")
    }
    let app = App::new(AppSpec::new(
        "ZLO test",
        (1280., 820.),
        no_init,
        crate::view,
    ));
    let mut s = State::new(crate::jobs::Rt::new(app.handle()));
    crate::workspace::shell::thread_move::fixture(&mut s);
    assert!(crate::chat::chat_ref(&s, "s-done").is_none(), "not open");
    let mut rt = Runtime::new(s, crate::view, (1280., 820.), rune::Env::new(true, 1.));
    rt.frame(0.);
    rt.frame(1. / 60.);
    let key = format!(
        "thread-move-failed-{}-s-done",
        crate::pages::computers::fixtures::STUDIO
    );
    assert!(rt.find(&key).is_some(), "the toast shows");
    crate::remote::thread_move::dismiss(&mut rt.state);
    rt.frame(2. / 60.);
    assert!(rt.state.remote.thread_move.failed.is_none());
}

/// One send at a time: a second thread picked meanwhile is refused with
/// a reason, never dropped without a word.
#[test]
fn a_second_send_while_one_is_on_its_way_says_why() {
    let (mut s, mut pump, gw_a, gw_b) = two_computers(Computer::ThisMac);
    gw_a.route("/move/export", Answer::ok(PAGE));
    gw_a.route("/move/done", Answer::ok(r#"{"ok":true}"#));
    gw_b.route("/thread-arrivals", Answer::ok(r#"{"thread_id":"t9"}"#));
    send(&mut s, "this-mac", "t1", "env-b");
    send(&mut s, "this-mac", "t2", "env-b");
    let failure = s.remote.thread_move.failed.clone().expect("said");
    assert_eq!(failure.thread, "t2");
    assert!(failure.why.contains("Another thread"), "{failure:?}");
    // The same thread picked again (both menus) is the one send.
    send(&mut s, "this-mac", "t1", "env-b");
    assert_eq!(
        s.remote
            .thread_move
            .failed
            .as_ref()
            .map(|f| f.thread.as_str()),
        Some("t2")
    );
    settle(&mut s, &mut pump);
    assert_eq!(gw_b.requests_to("/thread-arrivals"), 1);
}

/// A thread sent away keeps its rows here to read and takes no more
/// messages: the composer says where it continues.
#[test]
fn a_moved_thread_says_where_it_continues_instead_of_sending() {
    let mut s = crate::chat::fixtures::test_state();
    let mut moved = row(None);
    moved.moved_to = Some(zlo_client::inbox::InboxMovedTo {
        environment_id: "env-b".into(),
        label: "Box B".into(),
        thread_id: "t9".into(),
        moved_at: 1,
    });
    s.workspace.inbox.list.rows = vec![moved];
    let why = moved_away(&s, "t1").expect("refused");
    assert!(why.contains("continues on Box B"), "{why}");
    s.workspace.inbox.list.rows = vec![row(None)];
    assert!(moved_away(&s, "t1").is_none());
}

#[test]
fn a_working_thread_cannot_be_sent() {
    assert!(blocker(Some(&row(Some(InboxStatus::Working)))).is_some());
    assert!(blocker(Some(&row(Some(InboxStatus::Background)))).is_some());
    assert!(blocker(Some(&row(Some(InboxStatus::NeedsInput)))).is_some());
    assert!(blocker(Some(&row(None))).is_none());
    assert_eq!(row(None).state, InboxState::Inbox);
}

fn moved(row: &mut InboxRow, key: &str, label: &str, thread: &str) {
    row.moved_to = Some(zlo_client::inbox::InboxMovedTo {
        environment_id: key.into(),
        label: label.into(),
        thread_id: thread.into(),
        moved_at: 1,
    });
}

/// Sent there and back (this Mac → Studio → this Mac: tA1 → s-done → tA2),
/// "Open on" from the first copy ends on the live one, not on Studio's
/// dead copy. Links that loop or lead to a computer not connected stop at
/// the furthest copy found.
#[test]
fn open_on_follows_the_thread_to_its_live_copy() {
    use crate::pages::computers::fixtures::STUDIO;
    use crate::workspace::fixtures::row as inbox_row;
    let mut s = crate::chat::fixtures::test_state();
    crate::workspace::fixtures::fixture_inbox_two_computers(&mut s);
    let here = s.onboarding.computer.key();
    let mut first = inbox_row("tA1", "Fence", "default", InboxState::Settled, 9);
    moved(&mut first, STUDIO, "Studio", "s-done");
    let home = inbox_row("tA2", "Fence", "default", InboxState::Inbox, 1);
    s.workspace.inbox.list.rows = vec![first, home];
    let studio = |s: &mut State, to: (&str, &str, &str)| {
        use crate::remote::peers::{Peer, PeerConn};
        let mut done = inbox_row("s-done", "Fence", "default", InboxState::Settled, 5);
        moved(&mut done, to.0, to.1, to.2);
        let mut peer = Peer::fixture(Computer::remote(STUDIO, "Studio"), PeerConn::Ready);
        peer.inbox = Some(zlo_client::inbox::InboxListResponse {
            rows: vec![done],
            profiles: Vec::new(),
            last_used_profile_id: None,
        });
        s.remote.peers.insert_fixture(peer);
    };
    studio(&mut s, (&here, "This Mac", "tA2"));

    let live = live_copy(&s, &here, "tA1").expect("moved");
    assert_eq!(
        (live.key.as_str(), live.thread.as_str(), live.label.as_str()),
        (here.as_str(), "tA2", "This Mac")
    );
    assert!(
        live_copy(&s, &here, "tA2").is_none(),
        "the live copy did not move"
    );

    // A loop ends after the hop cap, on a copy of the thread.
    if let Some(r) = s
        .workspace
        .inbox
        .list
        .rows
        .iter_mut()
        .find(|r| r.thread_id == "tA2")
    {
        moved(r, STUDIO, "Studio", "s-done");
    }
    let looped = live_copy(&s, &here, "tA1").expect("moved");
    assert!(
        ["tA2", "s-done"].contains(&looped.thread.as_str()),
        "{looped:?}"
    );

    // A computer whose sidebar is not here: its copy is as far as it goes.
    studio(&mut s, ("env-gone", "Gone", "g1"));
    let far = live_copy(&s, &here, "tA1").expect("moved");
    assert_eq!((far.key.as_str(), far.thread.as_str()), ("env-gone", "g1"));
}

/// Scene `chat-moved`: the composer of a moved thread is closed (no
/// field to type in) and says where it continues, with "Open on".
#[test]
fn a_moved_threads_composer_is_closed() {
    use rune::{App, AppSpec, Env, Runtime};
    fn no_init() -> State {
        unreachable!("tests build the state themselves")
    }
    let app = App::new(AppSpec::new(
        "ZLO test",
        (1280., 820.),
        no_init,
        crate::view,
    ));
    let mut s = State::new(crate::jobs::Rt::new(app.handle()));
    crate::chat::side::fixtures::moved(&mut s, false);
    let mut rt = Runtime::new(s, crate::view, (1280., 820.), Env::new(true, 1.));
    for i in 0..30 {
        rt.frame(f64::from(i) / 60.);
    }
    assert!(rt.find("composer-input").is_none(), "no field to type in");
    assert!(rt.find("composer-moved-why").is_some());
    assert!(rt.find("composer-moved-open").is_some());
}
