//! Many results of one profile are told as one on the way of catching up:
//! a week away is a few presses, and each of them is still there to open.

use rune::Key;
use zlo_client::mission::{MapProfile, MapProjectState, ProfileStanding};

use super::super::{fixtures, round};
use super::*;

const NEW: MapProjectState = MapProjectState::CompleteUnread;
const READ: MapProjectState = MapProjectState::CompleteRead;
const MANY: [&str; 7] = ["m0", "m1", "m2", "m3", "m4", "m5", "m6"];

fn result(id: &str, ago: i64) -> zlo_client::mission::MapProject {
    let mut p = fixtures::project(id, &format!("Piece {id}"), NEW, vec![]);
    p.outcome = Some(format!("Came out as {id}. There is more to it."));
    p.last_activity_at = fixtures::NOW - ago * 60_000;
    p
}

fn profile<'a>(map: &'a mut MissionMap, id: &str) -> &'a mut MapProfile {
    let mut all = map.profiles.iter_mut();
    all.find(|p| p.profile_id == id).expect("on the map")
}

/// A week away: seven results in ZLO, one in Tech Club, and nothing asked.
fn week(s: &mut State) {
    let mut map = fixtures::day();
    map.attention.clear();
    for p in &mut map.profiles {
        p.projects.clear();
    }
    let zlo = profile(&mut map, "zlo");
    let each = MANY.iter().enumerate();
    zlo.projects = each.map(|(i, id)| result(id, 10 + i as i64)).collect();
    profile(&mut map, "club").projects.push(result("room", 5));
    fixtures::scene(s, map);
}

/// Go on until ZLO's many are being told.
fn until_together(rt: &mut Runtime<State>) {
    for _ in 0..3 {
        if shown(rt, "mc-together") {
            return;
        }
        typed(rt, " ");
        land(rt);
    }
    panic!("told together");
}

fn state_of(rt: &Runtime<State>, id: &str) -> MapProjectState {
    let store = &rt.state.mission.store;
    store.project(id).expect("on the map").state
}

fn all_are(rt: &Runtime<State>, state: MapProjectState) -> bool {
    MANY.iter().all(|id| state_of(rt, id) == state)
}

#[test]
fn a_week_of_results_is_read_an_area_at_a_time() {
    let mut rt = runtime(week);
    assert_eq!(round::waiting(&rt.state), 8, "things, not presses");
    typed(&mut rt, " ");
    land(&mut rt);
    assert_eq!(round::place(&rt.state), Some((0, 2)));
    until_together(&mut rt);
    assert_eq!(focus(&rt), Some("zlo"));
    // One over the six lines gets a line too, not "and one more".
    assert!(shown(&rt, "mc-together-m0") && shown(&rt, "mc-together-m6"));
    assert!(!shown(&rt, "mc-together-more"));
    assert!(all_are(&rt, NEW), "not before the person moves on");
    typed(&mut rt, " ");
    land(&mut rt);
    assert!(all_are(&rt, READ));

    while !shown(&rt, "mc-round-end") {
        typed(&mut rt, " ");
        land(&mut rt);
    }
    // At the end they all go away together.
    typed(&mut rt, "e");
    let left = |rt: &Runtime<State>| {
        let store = &rt.state.mission.store;
        MANY.iter().filter(|id| store.project(id).is_some()).count()
    };
    assert_eq!(left(&rt), 0);
    rt.click("mc-toast-undo");
    assert_eq!(left(&rt), 7);
}

#[test]
fn where_the_area_stands_is_said_only_when_it_knows_of_them() {
    let said = |written: i64| {
        let mut rt = runtime(move |s| {
            week(s);
            let mut map = s.mission.store.map.clone();
            profile(&mut map, "zlo").standing = Some(ProfileStanding {
                text: "The map is done; the Mac build is next.".into(),
                next: Vec::new(),
                written_at: fixtures::NOW - written * 60_000,
            });
            super::super::set_map(s, map);
        });
        typed(&mut rt, " ");
        until_together(&mut rt);
        round::lead(&rt.state).expect("said")
    };
    assert_eq!(said(2), "The map is done; the Mac build is next.");
    assert_eq!(said(60 * 24), "Seven things are done.");
}

#[test]
fn one_of_many_opens_by_its_number_and_closes_back_to_them() {
    let mut rt = runtime(week);
    typed(&mut rt, " ");
    until_together(&mut rt);
    typed(&mut rt, "2");
    land(&mut rt);
    let sheet = |rt: &Runtime<State>| {
        let open = rt.state.mission.sheet.as_ref()?;
        open.thread.clone()
    };
    assert_eq!(sheet(&rt).as_deref(), Some("m1"));
    key(&mut rt, Key::Escape);
    land(&mut rt);
    assert!(sheet(&rt).is_none() && shown(&rt, "mc-together"));

    // On from one of them is back to the others, not past them.
    typed(&mut rt, "1");
    land(&mut rt);
    typed(&mut rt, " ");
    land(&mut rt);
    assert!(shown(&rt, "mc-together"));
    assert_eq!(state_of(&rt, "m0"), READ);
    assert_eq!(state_of(&rt, "m3"), NEW);
}

#[test]
fn they_can_be_gone_through_one_by_one() {
    let mut rt = runtime(week);
    typed(&mut rt, " ");
    until_together(&mut rt);
    let (at, of) = round::place(&rt.state).expect("on the way");
    key(&mut rt, Key::Enter);
    land(&mut rt);
    assert!(!shown(&rt, "mc-together") && shown(&rt, "mc-round-next"));
    assert_eq!(rt.state.mission.selected, Some(project("m0")));
    assert_eq!(round::place(&rt.state), Some((at, of + 6)));
    typed(&mut rt, " ");
    land(&mut rt);
    assert_eq!(rt.state.mission.selected, Some(project("m1")));
    assert_eq!(state_of(&rt, "m0"), READ);
    assert_eq!(state_of(&rt, "m1"), NEW);
    assert_eq!(round::place(&rt.state), Some((at + 1, of + 6)));
}

#[test]
fn a_low_window_shows_a_few_and_leads_to_the_rest() {
    let mut rt = sized((1200., 560.), week);
    typed(&mut rt, " ");
    until_together(&mut rt);
    assert!(shown(&rt, "mc-together-m2") && !shown(&rt, "mc-together-m3"));
    // A number without a line opens nothing, and goes nowhere else either.
    typed(&mut rt, "5");
    land(&mut rt);
    assert!(rt.state.mission.sheet.is_none() && shown(&rt, "mc-together"));
    rt.click("mc-together-more");
    land(&mut rt);
    assert_eq!(rt.state.mission.selected, Some(project("m0")));
}

#[test]
fn many_are_put_away_in_one_press_but_not_what_goes_on() {
    let mut rt = runtime(|s| {
        week(s);
        let mut map = s.mission.store.map.clone();
        profile(&mut map, "zlo").projects[3].keep = true;
        super::super::set_map(s, map);
    });
    typed(&mut rt, " ");
    until_together(&mut rt);
    typed(&mut rt, "e");
    land(&mut rt);
    let there = |rt: &Runtime<State>, id: &str| rt.state.mission.store.project(id).is_some();
    assert!(!there(&rt, "m0") && !there(&rt, "m6"));
    assert!(there(&rt, "m3"), "kept on the map");
    assert_eq!(state_of(&rt, "m3"), READ);
    assert!(!shown(&rt, "mc-together"));
    rt.click("mc-toast-undo");
    assert!(there(&rt, "m0") && there(&rt, "m6"));
}

#[test]
fn what_comes_in_joins_those_still_ahead() {
    let mut rt = runtime(week);
    typed(&mut rt, " ");
    land(&mut rt);
    // Begin at the single one, wherever the garden faces.
    if shown(&rt, "mc-together") {
        rt.update(|s, tx| {
            round::end(s, tx);
            super::super::focus_profile(s, "club");
        });
        typed(&mut rt, " ");
        land(&mut rt);
    }
    assert!(!shown(&rt, "mc-together"));
    remap(&mut rt, |map| {
        profile(map, "zlo").projects.push(result("late", 0));
    });
    assert_eq!(round::place(&rt.state), Some((0, 2)));
    until_together(&mut rt);
    assert!(shown(&rt, "mc-together-late"));
    typed(&mut rt, " ");
    land(&mut rt);
    assert_eq!(state_of(&rt, "late"), READ);
    assert!(shown(&rt, "mc-round-end"));
}
