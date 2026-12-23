//! What the desk asks of a gateway, over a scripted one: what stopping an
//! agent comes to, and that a place reads what it shows when it is shown.

use std::time::Duration;

use rune::Tx;
use zlo_client::environments::THIS_MAC;

use super::crew::Agent;
use super::{Place, agents, poll, routines, show};
use crate::jobs::harness::Pump;
use crate::mission::sky::Sign;
use crate::state::{Conn, Page, State};
use crate::test_gateway::{Answer, Gateway};

const SOON: Duration = Duration::from_secs(5);

fn connected(gateway: &Gateway) -> State {
    let mut s = crate::chat::fixtures::test_state();
    s.fixture = false;
    s.conn = Conn::Ready;
    s.page = Page::Mission;
    s.rt.backend = Some(gateway.backend());
    s.workspace.sidebar.set_open(true);
    s
}

fn agent(id: &str, parent: Option<&str>) -> Agent {
    Agent {
        id: id.into(),
        title: "Check coverage".into(),
        profile_id: "research".into(),
        parent: parent.map(Into::into),
        depth: 0,
        engine: Vec::new(),
        doing: None,
        since: None,
        sign: Sign::Working,
    }
}

fn posted(gateway: &Gateway, suffix: &str) -> bool {
    gateway.requests_to(suffix) > 0
}

fn stopped(gateway: &Gateway, who: &Agent, until: &str) -> State {
    let mut s = connected(gateway);
    let mut pump = Pump::install(&mut s);
    let mut tx = Tx::default();
    agents::stop(&mut s, THIS_MAC, who, &mut tx);
    assert!(!posted(gateway, until), "one press asks nothing");
    agents::stop(&mut s, THIS_MAC, who, &mut tx);
    assert!(
        pump.until(&mut s, SOON, |_| posted(gateway, until)),
        "{until} was never asked: {:?}",
        gateway.paths()
    );
    s
}

#[test]
fn a_thread_at_work_is_stopped_by_its_running_turn() {
    let gateway = Gateway::start(vec![Answer::ok("{}")]);
    gateway.route(
        "/threads/t1/queue",
        Answer::ok(r#"{"running": true, "activeRunId": "run-7"}"#),
    );
    stopped(
        &gateway,
        &agent("t1", None),
        "/threads/t1/runs/run-7/cancel",
    );
}

#[test]
fn a_helper_is_stopped_as_the_task_it_is_with_all_it_sent() {
    let gateway = Gateway::start(vec![Answer::ok("{}")]);
    gateway.route(
        "/threads/lead/tasks",
        Answer::ok(
            r#"{"tasks": [
                {"taskId": "old", "status": "completed", "childThreadId": "kid"},
                {"taskId": "other", "status": "running", "childThreadId": "elsewhere"},
                {"taskId": "mine", "status": "running", "childThreadId": "kid"}
            ]}"#,
        ),
    );
    stopped(&gateway, &agent("kid", Some("lead")), "/tasks/mine/cancel");
    assert!(!posted(&gateway, "/tasks/other/cancel"));
    assert!(!posted(&gateway, "/tasks/old/cancel"));
}

#[test]
fn one_that_only_waits_for_its_helpers_stops_them() {
    let gateway = Gateway::start(vec![Answer::ok("{}")]);
    gateway.route("/threads/t1/queue", Answer::ok(r#"{"running": false}"#));
    gateway.route(
        "/threads/t1/tasks",
        Answer::ok(
            r#"{"tasks": [{"taskId": "a", "status": "running"}, {"taskId": "b", "status": "failed"}]}"#,
        ),
    );
    stopped(&gateway, &agent("t1", None), "/tasks/a/cancel");
    assert!(!posted(&gateway, "/tasks/b/cancel"));
}

#[test]
fn a_stop_that_is_refused_is_said_and_can_be_tried_again() {
    let gateway = Gateway::start(vec![Answer::fail()]);
    let mut s = connected(&gateway);
    let mut pump = Pump::install(&mut s);
    let who = agent("t1", None);
    for _ in 0..2 {
        agents::stop(&mut s, THIS_MAC, &who, &mut Tx::default());
    }
    assert!(s.mission.desk.stops.told.contains("t1"));
    assert!(pump.until(&mut s, SOON, |s| s.mission.toast.is_some()));
    let said = s.mission.toast.as_ref().map(|t| t.text.clone());
    let said = said.expect("Nova says it");
    assert!(
        said.contains("Check coverage") && said.contains("goes on"),
        "{said}"
    );
    assert!(!s.mission.desk.stops.told.contains("t1"));
}

#[test]
fn routines_are_read_once_for_the_quiet_garden_and_anew_in_view() {
    let gateway = Gateway::start(vec![Answer::ok("{}")]);
    gateway.route(
        "/schedules",
        Answer::ok(
            r#"{"schedules": [{"id": "s1", "title": "Sum up my mail", "prompt": "",
                "schedule": {"type": "fixed_time", "timeOfDay": "08:00"},
                "enabled": true, "threadId": "t1", "nextRunAt": 4102444800000}]}"#,
        ),
    );
    gateway.route(
        "/automations",
        Answer::ok(r#"{"automations": [], "scheduler_enabled": true}"#),
    );
    let mut s = connected(&gateway);
    let mut pump = Pump::install(&mut s);
    poll(&mut s, &mut Tx::default());
    let read = |s: &State| !routines::items(s).is_empty();
    assert!(pump.until(&mut s, SOON, read), "{:?}", gateway.paths());
    let said = super::coming(&s);
    assert!(said.is_none(), "2100 is no news: {said:?}");
    assert_eq!(gateway.requests_to("/schedules"), 1);

    // The place is picked: it is read once more, not on every frame.
    s.prefs.mission_place = Place::Routines.id().into();
    for _ in 0..3 {
        poll(&mut s, &mut Tx::default());
    }
    assert!(pump.until(&mut s, SOON, read), "{:?}", gateway.paths());
    assert_eq!(routines::items(&s)[0].name, "Sum up my mail");
    assert!(pump.until(&mut s, SOON, |_| gateway.requests_to("/schedules") == 2));

    // Another page, and back: it is read anew.
    s.page = Page::Settings;
    poll(&mut s, &mut Tx::default());
    s.page = Page::Mission;
    show(&mut s, Place::Routines, &mut Tx::default());
    poll(&mut s, &mut Tx::default());
    assert!(pump.until(&mut s, SOON, |_| gateway.requests_to("/schedules") == 3));
}

/// What was put away lately is read when Activity comes into view, and
/// again once something more was put away.
#[test]
fn settled_work_is_read_with_activity_and_after_the_next_is_put_away() {
    let gateway = Gateway::start(vec![Answer::ok("{}")]);
    gateway.route(
        "/mission/ledger",
        Answer::ok(
            r#"{"rows": [{"thread_id": "t9", "profile_id": "default", "title": "Port the ledger",
                "outcome": "It reads and searches.", "settled_at": 5, "last_activity_at": 4}],
                "total_count": 1}"#,
        ),
    );
    let mut s = connected(&gateway);
    let mut pump = Pump::install(&mut s);
    for _ in 0..3 {
        poll(&mut s, &mut Tx::default());
    }
    let read = |s: &State| s.mission.desk.lately.settled.values().flatten().count() == 1;
    assert!(pump.until(&mut s, SOON, read), "{:?}", gateway.paths());
    assert_eq!(gateway.requests_to("/mission/ledger"), 1);

    let mut map = crate::mission::fixtures::day();
    map.profiles[0].settled_count += 1;
    crate::mission::set_map(&mut s, map);
    let again = |_: &State| gateway.requests_to("/mission/ledger") == 2;
    assert!(pump.until(&mut s, SOON, again));
}
