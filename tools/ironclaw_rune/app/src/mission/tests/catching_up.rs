//! Catching up: `Space` goes through everything that happened, one press at
//! a time, and nothing is read, answered or put away that the person did not
//! see.

use rune::Key;
use zlo_client::mission::{MapEnvironment, MapProjectState, MapTaskState};

use super::super::{fixtures, round};
use super::*;

/// The day with one question and three finished projects on two planets.
fn day(s: &mut State) {
    let mut map = fixtures::day();
    map.attention.retain(|a| a.source_ref == "ask-event");
    for item in &mut map.attention {
        item.run_id = Some("run-1".into());
        item.question_field_id = Some("answer".into());
    }
    for profile in &mut map.profiles {
        for project in &mut profile.projects {
            if project.state == MapProjectState::CompleteUnread {
                project.state = MapProjectState::CompleteRead;
            }
            for task in &mut project.tasks {
                if task.state == MapTaskState::NewResult {
                    task.state = MapTaskState::Done;
                }
            }
        }
    }
    let new = |id: &str, outcome: Option<&str>| {
        let unread = MapProjectState::CompleteUnread;
        let mut p = fixtures::project(id, id, unread, vec![]);
        p.outcome = outcome.map(Into::into);
        p
    };
    map.profiles[0]
        .projects
        .push(new("one", Some("It works. All 14 checks pass.")));
    map.profiles[0].projects.push(new("two", None));
    let club = map.profiles.iter_mut().find(|p| p.profile_id == "club");
    let club = club.expect("club");
    club.projects
        .push(new("three", Some("Room 2.14 is booked.")));
    fixtures::scene(s, map);
}

fn state_of(rt: &Runtime<State>, id: &str) -> MapProjectState {
    let store = &rt.state.mission.store;
    store.project(id).expect("on the map").state
}

fn at(rt: &Runtime<State>) -> Option<String> {
    match rt.state.mission.selected.as_ref()? {
        NodeId::Project(id) | NodeId::Task(id) => Some(id.clone()),
        _ => None,
    }
}

const UNREAD: MapProjectState = MapProjectState::CompleteUnread;
const READ: MapProjectState = MapProjectState::CompleteRead;

#[test]
fn space_goes_through_it_all_and_a_result_is_read_by_moving_on() {
    let mut rt = runtime(day);
    typed(&mut rt, " ");
    land(&mut rt);
    // What waits on the person comes first, asked where it stands.
    assert_eq!(at(&rt).as_deref(), Some("club-event"));
    assert!(shown(&rt, "mc-ask-on") && !shown(&rt, "mc-pane"));
    assert_eq!(round::place(&rt.state), Some((0, 4)));
    assert_eq!(rt.state.mission.store.unseen().count(), 0, "it was seen");

    let mut seen = Vec::new();
    for _ in 0..3 {
        typed(&mut rt, " ");
        land(&mut rt);
        let id = at(&rt).expect("a stop");
        assert!(shown(&rt, "mc-round-next"));
        assert_eq!(state_of(&rt, &id), UNREAD, "not before the person moves on");
        seen.push(id);
    }
    // Planet by planet: the camera is not sent back and forth.
    seen.sort();
    assert_eq!(seen, ["one", "three", "two"]);
    typed(&mut rt, " ");
    land(&mut rt);
    assert_eq!((focus(&rt), at(&rt)), (None, None), "out in the garden");
    assert!(shown(&rt, "mc-round-end"));
    for id in ["one", "two", "three"] {
        assert_eq!(state_of(&rt, id), READ);
    }

    // One press puts them away, and one brings them all back.
    typed(&mut rt, "e");
    let left = |rt: &Runtime<State>| {
        let store = &rt.state.mission.store;
        let ids = ["one", "two", "three"].into_iter();
        ids.filter(|id| store.project(id).is_some()).count()
    };
    assert_eq!(left(&rt), 0);
    assert!(!round::going(&rt.state));
    rt.click("mc-toast-undo");
    assert_eq!(left(&rt), 3);
}

#[test]
fn an_answer_goes_on_by_itself_and_escape_reads_nothing() {
    let mut rt = runtime(day);
    typed(&mut rt, " ");
    land(&mut rt);
    typed(&mut rt, "1");
    assert!(rt.state.mission.queue.held.is_some(), "it stands a moment");
    land(&mut rt);
    let next = at(&rt).expect("the first result");
    assert_ne!(next, "club-event");
    assert!(shown(&rt, "mc-round-next"));
    // Back, to nothing: what was answered is gone.
    key(&mut rt, Key::Left);
    assert_eq!(at(&rt).as_deref(), Some(next.as_str()));

    key(&mut rt, Key::Escape);
    land(&mut rt);
    assert!(!round::going(&rt.state));
    assert_eq!((focus(&rt), at(&rt)), (None, None));
    assert_eq!(state_of(&rt, &next), UNREAD, "leaving is not reading");
}

#[test]
fn what_is_opened_whole_closes_back_to_the_round() {
    let mut rt = runtime(day);
    typed(&mut rt, " ");
    key(&mut rt, Key::Right);
    land(&mut rt);
    let here = at(&rt).expect("a result");
    key(&mut rt, Key::Enter);
    land(&mut rt);
    let open = rt.state.mission.sheet.as_ref().expect("its sheet");
    assert_eq!(open.thread.as_deref(), Some(here.as_str()));
    key(&mut rt, Key::Escape);
    land(&mut rt);
    assert_eq!(at(&rt).as_deref(), Some(here.as_str()));
    assert!(shown(&rt, "mc-round-next"));

    // `/` opens it with the caret in its field.
    typed(&mut rt, "/");
    assert!(rt.state.mission.reply.focused);
    key(&mut rt, Key::Escape);
    key(&mut rt, Key::Escape);
    assert!(rt.state.mission.sheet.is_none() && round::going(&rt.state));

    // Put away on the spot, it goes on to the next.
    let Some(id) = at(&rt) else {
        panic!("still there")
    };
    typed(&mut rt, "e");
    assert_ne!(at(&rt), Some(id.clone()));
    rt.update(|s, _| {
        super::super::finish_settle(s);
    });
    assert!(rt.state.mission.store.project(&id).is_none());

    // Going somewhere by hand ends it.
    rt.update(|s, _| super::super::focus_profile(s, "thesis"));
    assert!(!round::going(&rt.state));
}

/// A result brings what the person would most likely say to it: a number
/// writes it on its line, `Enter` sends it, and they are at the next one.
#[test]
fn a_result_is_answered_with_a_number_and_the_way_goes_on() {
    let mut rt = runtime(|s| {
        day(s);
        let profiles = &mut s.mission.store.map.profiles;
        for project in profiles.iter_mut().flat_map(|p| &mut p.projects) {
            project.next = vec!["Write to them".into(), "Look for two more".into()];
        }
    });
    typed(&mut rt, " ");
    key(&mut rt, Key::Right);
    land(&mut rt);
    let here = at(&rt).expect("a result");
    assert!(shown(&rt, &format!("mc-move-p-{here}-1")) || shown(&rt, "mc-round-next"));

    typed(&mut rt, "2");
    land(&mut rt);
    let open = rt.state.mission.sheet.as_ref().expect("its sheet");
    assert_eq!(open.thread.as_deref(), Some(here.as_str()));
    assert_eq!(rt.state.mission.reply.text, "Look for two more");
    assert!(
        rt.state.mission.reply.focused,
        "it can be said better first"
    );
    let said = |rt: &Runtime<State>| {
        let mut all = sent(rt).iter();
        all.any(|r| matches!(r, Request::Message { text, .. } if text == "Look for two more"))
    };
    assert!(!said(&rt), "nothing is said by itself");

    key(&mut rt, Key::Enter);
    land(&mut rt);
    assert_eq!(rt.state.mission.reply.text, "");
    assert!(said(&rt));
    assert!(round::going(&rt.state) && rt.state.mission.sheet.is_none());
    assert_ne!(at(&rt), Some(here.clone()), "on to the next");
    assert_eq!(state_of(&rt, &here), MapProjectState::CompleteRead);
}

#[test]
fn what_comes_in_on_the_way_joins_it_and_what_is_gone_is_passed() {
    let mut rt = runtime(day);
    typed(&mut rt, " ");
    land(&mut rt);
    // The question is answered on the phone, and something else finishes.
    remap(&mut rt, |map| {
        map.attention.clear();
        let done = fixtures::project("late", "late", UNREAD, vec![]);
        map.profiles[0].projects.push(done);
    });
    land(&mut rt);
    let mut seen = Vec::new();
    while let Some(id) = at(&rt) {
        assert!(seen.len() < 6, "it ends: {seen:?}");
        seen.push(id);
        typed(&mut rt, " ");
        rt.frame(TICK);
    }
    seen.sort();
    assert_eq!(seen, ["late", "one", "three", "two"]);
    assert!(shown(&rt, "mc-round-end"));

    // With nothing left, it says so and goes nowhere.
    typed(&mut rt, " ");
    typed(&mut rt, " ");
    assert!(!round::going(&rt.state) && focus(&rt).is_none());
    let toast = rt.state.mission.toast.as_ref().expect("said");
    assert_eq!(toast.text, "You are up to date.");
}

#[test]
fn what_a_result_points_at_is_one_press_away() {
    let points = |text: &'static str, elsewhere: bool| {
        let mut rt = runtime(day);
        remap(&mut rt, move |map| {
            map.attention.clear();
            let one = map.profiles[0].projects.iter_mut();
            let one = one.rev().find(|p| p.project_id == "one").expect("one");
            one.outcome = Some(text.into());
            one.runs_on = elsewhere.then(|| MapEnvironment {
                environment_id: "box".into(),
                label: "box".into(),
                reachable: true,
            });
        });
        typed(&mut rt, " ");
        land(&mut rt);
        while at(&rt).as_deref() != Some("one") {
            typed(&mut rt, " ");
            land(&mut rt);
        }
        typed(&mut rt, "o");
        let opened = rt.state.mission.desk.asked.last().map(|(_, x)| x.clone());
        (shown(&rt, "mc-round-look"), opened)
    };
    let merged = "Merged as https://github.com/me/site/pull/41. All checks pass.";
    let open = |url: &str| (true, Some(format!("open {url}")));
    assert_eq!(
        points(merged, false),
        open("https://github.com/me/site/pull/41")
    );
    assert_eq!(
        points("Running at http://localhost:3000/map now.", false),
        open("http://localhost:3000/map")
    );
    // That is another computer's own address, not this one's.
    assert_eq!(
        points("Running at http://localhost:3000/map now.", true),
        (false, None)
    );
    assert_eq!(points("All 14 checks pass.", false), (false, None));
}
