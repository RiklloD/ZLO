//! Work leaving the garden: into its planet, with one way back, by hand, by
//! the clock, or all at once; and what is kept.

use std::time::{Duration, Instant};

use super::super::live::Request;
use super::super::{fixtures, settle, toggle_keep, undo_settle};
use super::*;

/// The thesis read and entered, its project under the cursor.
fn read(s: &mut State) {
    calm(s);
    super::super::focus_profile(s, "thesis");
    super::super::mark_read(s, "thesis-ch3");
    s.mission.cursor = Some(project("thesis-ch3"));
}

/// Which way each settle went, in order.
fn settles(rt: &Runtime<State>) -> Vec<bool> {
    let way = |r: &Request| match r {
        Request::Settle(r) => Some(r.settle),
        _ => None,
    };
    sent(rt).iter().filter_map(way).collect()
}

/// Let the settle's own flight end: its deadline is the wall clock's.
fn arrive(rt: &mut Runtime<State>) {
    rt.update(|s, _| {
        if let Some((_, at)) = s.mission.settling.as_mut() {
            *at = Instant::now();
        }
    });
    rt.frame(TICK);
}

#[test]
fn e_settles_read_work_and_undo_puts_it_back() {
    let mut rt = runtime(read);
    typed(&mut rt, "e");
    assert!(shown(&rt, "mc-p-thesis-ch3"), "it flies home first");
    arrive(&mut rt);
    assert!(rt.state.mission.store.project("thesis-ch3").is_none());
    assert!(!shown(&rt, "mc-p-thesis-ch3"));
    let toast = rt.state.mission.toast.as_ref().expect("a word about it");
    assert!(toast.undo && toast.text.contains("Chapter 3 draft"));
    assert_eq!(settles(&rt), [true]);
    rt.click("mc-toast-undo");
    rt.frame(TICK);
    assert!(shown(&rt, "mc-p-thesis-ch3"));
    assert!(rt.state.mission.toast.is_none());
    assert_eq!(settles(&rt), [true, false], "the gateway is told both ways");

    // What is not read or not finished stays where it is.
    let mut rt = runtime(fixtures::focused);
    rt.update(|s, _| s.mission.cursor = Some(project("zlo-start")));
    typed(&mut rt, "e");
    assert!(rt.state.mission.settling.is_none() && settles(&rt).is_empty());
}

#[test]
fn undo_while_the_work_is_still_on_its_way_home_calls_it_back() {
    let mut rt = runtime(read);
    typed(&mut rt, "e");
    assert!(rt.state.mission.settling.is_some());
    command(&mut rt, 'z');
    arrive(&mut rt);
    land(&mut rt);
    assert!(rt.state.mission.store.project("thesis-ch3").is_some());
    assert!(settles(&rt).is_empty(), "nobody was told of a settle");
    assert!(shown(&rt, "mc-p-thesis-ch3"));
}

#[test]
fn read_work_settles_by_itself_when_its_hours_are_up_and_kept_work_never() {
    let mut rt = runtime(read);
    let hours = rt.state.prefs.mission_settle_hours;
    let due = |s: &State| s.mission.store.next_auto_settle(hours);
    let (id, at) = due(&rt.state).expect("read work is due later");
    assert_eq!(id, "thesis-ch3");
    assert_eq!(at, fixtures::NOW + i64::from(hours) * 3_600_000);
    rt.update(|s, _| toggle_keep(s, "thesis-ch3"));
    assert!(due(&rt.state).is_none());
    rt.update(|s, _| toggle_keep(s, "thesis-ch3"));
    rt.update(move |s, _| {
        s.fixture = false;
        s.mission.clock_ms = Some(at + 1);
    });
    rt.frame(TICK);
    assert!(rt.state.mission.store.project("thesis-ch3").is_none());
    assert!(rt.state.mission.toast.as_ref().is_some_and(|t| t.undo));
}

#[test]
fn keep_is_pinned_on_the_gateway_and_let_go_again() {
    let mut rt = runtime(calm);
    for keep in [true, false] {
        rt.update(|s, _| toggle_keep(s, "thesis-ch3"));
        let store = &rt.state.mission.store;
        assert_eq!(store.project("thesis-ch3").map(|p| p.keep), Some(keep));
        let asked = Request::Keep {
            thread_id: "thesis-ch3".into(),
            keep,
        };
        assert_eq!(sent(&rt).last(), Some(&asked));
    }
    rt.update(|s, _| toggle_keep(s, "no-such-project"));
    assert_eq!(sent(&rt).len(), 2, "nothing there, nothing asked");
}

#[test]
fn settling_all_that_is_read_says_how_many_and_leaves_the_rest() {
    let mut rt = runtime(|s| {
        let mut map = fixtures::day();
        map.attention.clear();
        let state = zlo_client::mission::MapProjectState::CompleteRead;
        for id in ["done-1", "done-2"] {
            let done = fixtures::project(id, id, state, vec![]);
            map.profiles[0].projects.push(done);
        }
        fixtures::scene(s, map);
        super::super::focus_profile(s, "zlo");
    });
    let before = rt.state.mission.store.map.profiles[0].projects.len();
    rt.update(|s, tx| super::super::settle_all_read(s, "zlo", tx));
    let m = &rt.state.mission;
    assert_eq!(m.store.map.profiles[0].projects.len(), before - 2);
    assert!(m.toast.as_ref().is_some_and(|t| t.text.contains('2')));
    rt.update(|s, tx| {
        undo_settle(s, tx);
    });
    let left = rt.state.mission.store.map.profiles[0].projects.len();
    assert_eq!(left, before, "what settled in one go comes back in one go");
    assert_eq!(settles(&rt), [true, true, false, false]);
}

#[test]
fn a_settled_projects_sheet_closes_with_it() {
    let mut rt = runtime(read);
    rt.update(|s, tx| super::super::open_project(s, "thesis-ch3", tx));
    land(&mut rt);
    rt.update(|s, tx| settle(s, "thesis-ch3", tx));
    arrive(&mut rt);
    let m = &rt.state.mission;
    assert!(m.sheet.is_none() && m.selected.is_none());
    assert_eq!(focus(&rt), Some("thesis"));
}

#[test]
fn a_word_about_what_settled_leaves_by_itself() {
    let mut rt = runtime(read);
    rt.update(|s, _| {
        s.mission.toast = Some(super::super::Toast {
            retry: None,
            text: "Settled".into(),
            undo: true,
            until: Some(Instant::now() + Duration::from_secs(60)),
        });
    });
    rt.frame(TICK);
    assert!(shown(&rt, "mc-toast-undo"));
    // Its time is up.
    if let Some(toast) = rt.state.mission.toast.as_mut() {
        toast.until = Some(Instant::now());
    }
    rt.frame(TICK);
    assert!(rt.state.mission.toast.is_none());
}
