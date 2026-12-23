//! The days ahead: what is listed, where a press leads, and taking one off.

use zlo_client::mission::MissionDateRequest;

use super::super::desk::Place;
use super::super::desk::scenes;
use super::super::live::Request;
use super::super::{ahead, rest};
use super::*;

fn day() -> Runtime<State> {
    sized((1280., 1400.), |s| {
        scenes::day(s, Place::Activity);
        scenes::ahead(s);
    })
}

fn asked(rt: &Runtime<State>) -> Vec<MissionDateRequest> {
    let sent = rt.state.mission.live.sent.iter();
    sent.filter_map(|r| match r {
        Request::Date { change, .. } => Some(change.clone()),
        _ => None,
    })
    .collect()
}

#[test]
fn the_next_days_of_every_profile_are_listed_soonest_first() {
    let rt = day();
    let said: Vec<String> = ahead::all(&rt.state)
        .iter()
        .map(|x| format!("{} | {} | {}", x.when(), x.what, x.told()))
        .collect();
    assert_eq!(
        said,
        [
            "Tomorrow | Sponsors' evening, 18:30 | tomorrow",
            "Monday | Chapter 3 to the supervisor | on Monday",
            "15 Jan | Tax return due | on 15 January",
            "3 Mar | Talk at the grid workshop | on 3 March",
        ]
    );
}

/// The keys of the rows in view, top to bottom.
fn rows(rt: &Runtime<State>) -> Vec<String> {
    let all = rt.elements();
    let all = all.iter().filter_map(|e| e.path.split('/').next_back());
    let of = all.filter_map(|k| k.strip_prefix("mc-ahead-d-"));
    let mut of: Vec<String> = of
        .filter(|k| !k.ends_with("-off"))
        .map(str::to_string)
        .collect();
    of.dedup();
    of
}

#[test]
fn a_busy_day_names_what_is_near_and_the_calendar_holds_them_all() {
    let mut rt = day();
    assert_eq!(rows(&rt), ["party"]);
    rt.click("mc-ahead-all");
    land(&mut rt);
    assert_eq!(Place::of(&rt.state), Place::Routines);
    assert_eq!(rows(&rt), ["party", "ch", "tax", "talk"]);
    // Nothing goes on: the month to come, not the talk in March.
    let mut quiet = runtime(|s| {
        scenes::morning(s);
        scenes::ahead(s);
    });
    land(&mut quiet);
    assert_eq!(rows(&quiet), ["party", "ch", "tax"]);
}

#[test]
fn a_date_that_is_none_is_taken_off_and_can_come_back() {
    let mut rt = day();
    rt.click("mc-ahead-all");
    land(&mut rt);
    rt.click("mc-ahead-d-tax-off");
    land(&mut rt);
    let drop = MissionDateRequest::Drop {
        date_id: "d-tax".into(),
    };
    assert_eq!(asked(&rt), [drop]);
    assert!(
        ahead::all(&rt.state)
            .iter()
            .all(|x| x.what != "Tax return due")
    );
    let toast = rt.state.mission.toast.as_ref().map(|t| t.undo);
    assert_eq!(toast, Some(true));
    rt.update(|s, tx| assert!(super::super::undo(s, tx)));
    let back = MissionDateRequest::Keep {
        profile_id: "finance".into(),
        day: "2026-01-15".into(),
        what: "Tax return due".into(),
        thread_id: None,
        moves: None,
    };
    assert_eq!(asked(&rt).last(), Some(&back));
    // It is gone once.
    rt.update(|s, tx| assert!(!ahead::undo(s, tx)));
}

#[test]
fn a_press_leads_to_the_work_it_came_up_in_else_to_its_planet() {
    let mut rt = day();
    rt.click("mc-ahead-all");
    land(&mut rt);
    rt.click("mc-ahead-d-tax");
    land(&mut rt);
    assert_eq!(rt.state.mission.focus.as_deref(), Some("finance"));
    rt.click("mc-ahead-d-ch");
    land(&mut rt);
    let sheet = rt.state.mission.sheet.as_ref();
    assert_eq!(sheet.and_then(|x| x.thread.as_deref()), Some("thesis-ch3"));
}

#[test]
fn a_quiet_garden_names_the_day_that_is_near() {
    let rt = runtime(|s| {
        scenes::morning(s);
        scenes::ahead(s);
    });
    let said = rest::words(&rt.state);
    assert!(
        said.contains("Sponsors' evening, 18:30 is tomorrow."),
        "{said}"
    );
}
