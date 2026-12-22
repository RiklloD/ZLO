//! Going places: a press, a number, `Space`, a project from anywhere, and
//! back to where the person was.

use rune::Key;
use zlo_client::mission::{MapProjectState, MapTaskState};

use super::super::live::Request;
use super::super::{bar, fixtures, open_project};
use super::*;
use crate::state::Page;

#[test]
fn a_press_on_a_planet_enters_it_and_its_projects_come_within_reach() {
    let mut rt = runtime(fixtures::overview_plain);
    assert!(shown(&rt, "mc-core-zlo") && shown(&rt, "mc-nova"));
    let small = rect(&rt, "mc-core-zlo")[2];
    rt.click("mc-core-zlo");
    land(&mut rt);
    assert_eq!(focus(&rt), Some("zlo"));
    assert!(rect(&rt, "mc-core-zlo")[2] > small * 1.5, "it came nearer");
    for key in ["mc-p-zlo-start", "mc-t-zlo-build", "mc-p-zlo-old-1"] {
        assert!(shown(&rt, key), "{key} is missing up close");
    }
    assert!(!shown(&rt, "mc-p-club-page"), "another planet's moon");
    assert_eq!(bar::address(&rt.state).label(), "@ZLO");
    // Its own disc, pressed again, is its history.
    rt.click("mc-core-zlo");
    assert!(rt.state.mission.ledger.is_some());
}

/// The lamp that glowed because an agent waited could not be pressed from the
/// whole garden, and nothing there said what it was.
#[test]
fn a_moon_seen_from_the_whole_garden_says_what_it_is_and_opens() {
    let moons = |rt: &Runtime<State>| -> Vec<(String, String, (f32, f32))> {
        let sky = &rt.state.mission.sky;
        let all = sky.planets.iter().flat_map(|p| {
            let of = |m: &super::super::sky::Moon| (p.profile_id.clone(), m.project_id.clone());
            p.moons.iter().map(of)
        });
        all.map(|(p, id)| {
            let at = middle(rt, &format!("mc-p-{id}"));
            (p, id, at)
        })
        .collect()
    };
    let rt = runtime(calm);
    let (mut named, mut opened, mut hidden) = (0, 0, 0);
    for (planet, id, at) in moons(&rt) {
        // Behind its planet it is not there to be pressed.
        if at.0 < 0. {
            hidden += 1;
            continue;
        }
        let mut rt = runtime(calm);
        rt.pointer_move(at.0, at.1);
        land(&mut rt);
        // Two may stand so close that the nearer one takes the pointer.
        if rt.state.mission.hover != Some(project(&id)) {
            continue;
        }
        let name = format!("mc-name-mc-p-{id}");
        assert!(shown(&rt, &name), "{id} says nothing");
        let ink = rt
            .state
            .mission
            .rig
            .tag(&project(&id))
            .expect("its tag")
            .ink
            .get();
        assert!(ink > 0.9, "{id} is named at {ink}");
        named += 1;
        let at = middle(&rt, &format!("mc-p-{id}"));
        rt.pointer_down(at.0, at.1);
        rt.pointer_up(at.0, at.1);
        land(&mut rt);
        assert_eq!(focus(&rt), Some(planet.as_str()));
        assert_eq!(rt.state.mission.selected, Some(project(&id)));
        assert!(rt.state.mission.sheet.is_some());
        opened += 1;
    }
    assert!(
        named > 5 && opened == named,
        "{named} named, {opened} opened, {hidden} hidden"
    );
}

/// Left alone again, the garden shows its planets' names and no moon's.
#[test]
fn a_moon_that_was_pointed_at_falls_silent() {
    let mut rt = runtime(calm);
    let key = "mc-p-thesis-ch3";
    let at = middle(&rt, key);
    rt.pointer_move(at.0, at.1);
    land(&mut rt);
    let ink = |rt: &Runtime<State>| {
        let tag = rt.state.mission.rig.tag(&project("thesis-ch3"));
        tag.expect("its tag").ink.get()
    };
    assert!(ink(&rt) > 0.9);
    rt.pointer_move(40., 120.);
    land(&mut rt);
    assert!(ink(&rt) < 0.02, "still named at {}", ink(&rt));
    assert!(shown(&rt, key), "and can be pressed as before");
}

#[test]
fn a_press_while_the_camera_flies_elsewhere_goes_to_what_was_pressed() {
    let mut rt = runtime(calm);
    rt.click("mc-core-club");
    frames(&mut rt, 8);
    let depth = rect(&rt, "mc-core-club")[2];
    // Half-way to Tech Club, Homelab is still on the page: pressed, it wins.
    let at = middle(&rt, "mc-core-homelab");
    rt.pointer_move(at.0, at.1);
    rt.pointer_down(at.0, at.1);
    rt.pointer_up(at.0, at.1);
    rt.frame(TICK);
    assert_eq!(focus(&rt), Some("homelab"));
    land(&mut rt);
    assert!(rect(&rt, "mc-core-homelab")[2] > depth, "and it is entered");
    assert_eq!(rt.state.mission.rig.entered(), Some("homelab"));
}

#[test]
fn opening_a_project_flies_there_opens_its_sheet_and_closing_comes_back() {
    let mut rt = runtime(|s| fixtures::focused_on(s, "thesis"));
    let before = rect(&rt, "mc-core-thesis");
    rt.update(|s, tx| open_project(s, "thesis-ch3", tx));
    land(&mut rt);
    let m = &rt.state.mission;
    assert_eq!(m.selected, Some(project("thesis-ch3")));
    assert_eq!(focus(&rt), Some("thesis"));
    let sheet = m.sheet.as_ref().expect("its sheet");
    assert_eq!(sheet.thread.as_deref(), Some("thesis-ch3"));
    assert!(!sheet.work, "the brief first, not the transcript");
    assert!(shown(&rt, "mc-sheet") && shown(&rt, "mc-sheet-full"));
    assert_eq!(rt.state.page, Page::Mission);
    // The moon stands in what the sheet leaves of the garden.
    assert!(middle(&rt, "mc-p-thesis-ch3").0 < rect(&rt, "mc-sheet")[0]);
    assert_eq!(bar::address(&rt.state).label(), "Chapter 3 draft");

    // Reading is per project: this one is read, and nothing else is.
    let store = &m.store;
    let state = store.project("thesis-ch3").map(|p| p.state);
    assert_eq!(state, Some(MapProjectState::CompleteRead));
    let other = store.task("mob-pair").map(|t| t.state);
    assert_eq!(other, Some(MapTaskState::NewResult));
    let reads = |r: &&Request| matches!(r, Request::MarkRead(_));
    assert_eq!(sent(&rt).iter().filter(reads).count(), 1);

    key(&mut rt, Key::Escape);
    land(&mut rt);
    assert_eq!(focus(&rt), Some("thesis"));
    assert!(rt.state.mission.sheet.is_none() && rt.state.mission.selected.is_none());
    let after = rect(&rt, "mc-core-thesis");
    assert!(
        before.iter().zip(after).all(|(a, b)| (a - b).abs() < 1.),
        "the camera is back where it was: {before:?} {after:?}"
    );
}

#[test]
fn backing_out_of_a_planet_returns_to_the_bearing_the_person_left() {
    let mut rt = runtime(calm);
    rt.update(|s, tx| {
        s.mission.rig.face(2.1);
        tx.wake_after(std::time::Duration::ZERO);
    });
    land(&mut rt);
    let ids = ["zlo", "club", "homelab", "thesis"].map(|id| format!("mc-core-{id}"));
    let left = ids.clone().map(|id| middle(&rt, &id));
    // By way of one planet and on to another.
    for id in ["homelab", "zlo"] {
        rt.update(|s, _| super::super::focus_profile(s, id));
        land(&mut rt);
    }
    key(&mut rt, Key::Escape);
    land(&mut rt);
    for (id, was) in ids.iter().zip(left) {
        let is = middle(&rt, id);
        let off = (is.0 - was.0).hypot(is.1 - was.1);
        assert!(off < 1.5, "{id} was at {was:?} and is at {is:?}");
    }
}

#[test]
fn numbers_fly_to_planets_and_zero_backs_out() {
    let mut rt = runtime(calm);
    typed(&mut rt, "3");
    assert_eq!(focus(&rt), Some("club"));
    typed(&mut rt, "1");
    assert_eq!(focus(&rt), Some("zlo"), "from one planet to the next");
    typed(&mut rt, "0");
    assert_eq!(focus(&rt), None);
    typed(&mut rt, "9");
    assert_eq!(focus(&rt), None, "there is no ninth planet");
    assert_eq!(rt.state.page, Page::Mission);
}

#[test]
fn the_arrows_go_all_the_way_round_and_come_back() {
    let mut rt = runtime(calm);
    let mut met = Vec::new();
    for _ in 0..7 {
        key(&mut rt, Key::Right);
        met.push(rt.state.mission.cursor.clone().expect("a cursor").key());
    }
    let first = met[0].clone();
    met.sort();
    met.dedup();
    assert_eq!(met.len(), 7, "each planet once");
    key(&mut rt, Key::Right);
    let cursor = |rt: &Runtime<State>| rt.state.mission.cursor.as_ref().map(NodeId::key);
    assert_eq!(cursor(&rt), Some(first), "and round again");
    // The one it stands at is the one Enter goes into.
    land(&mut rt);
    let at = cursor(&rt);
    key(&mut rt, Key::Enter);
    assert_eq!(focus(&rt).map(|id| format!("mc-core-{id}")), at);
    // Up close they hop from planet to planet.
    key(&mut rt, Key::Left);
    assert_ne!(focus(&rt).map(|id| format!("mc-core-{id}")), at);
    assert!(focus(&rt).is_some());
}

#[test]
fn space_goes_to_what_needs_the_person_oldest_first_and_marks_it_seen() {
    let mut rt = runtime(fixtures::overview_plain);
    assert_eq!(rt.state.mission.store.unseen().count(), 2);
    typed(&mut rt, " ");
    land(&mut rt);
    let m = &rt.state.mission;
    assert_eq!(focus(&rt), Some("club"), "the oldest one first");
    assert_eq!(m.selected, Some(task("club-event")));
    assert_eq!(m.walked.as_deref(), Some("ask-event"));
    assert_eq!(m.store.unseen().count(), 1, "going to it is seeing it");
    assert!(
        sent(&rt).iter().any(|r| matches!(
            r,
            Request::MarkAttention(mark) if mark.source_ref == "ask-event"
        )),
        "the gateway is told it was seen"
    );
    typed(&mut rt, " ");
    assert_eq!(rt.state.mission.selected, Some(task("zlo-build")));
    assert_eq!(rt.state.mission.store.unseen().count(), 0);
}

#[test]
fn r_reads_the_next_result_until_none_is_left() {
    let mut rt = runtime(calm);
    let left = |rt: &Runtime<State>| {
        let sky = &rt.state.mission.sky;
        sky.planets.iter().map(|p| p.tally.news).sum::<u32>()
    };
    let (mut news, mut stops) = (left(&rt), 0);
    assert!(news > 1);
    while news > 0 {
        typed(&mut rt, "r");
        remap(&mut rt, |_| {});
        assert!(rt.state.mission.sheet.is_some(), "it opens in its sheet");
        assert!(left(&rt) < news, "opening it reads it");
        news = left(&rt);
        stops += 1;
        assert!(stops < 20);
    }
    let at = rt.state.mission.selected.clone();
    typed(&mut rt, "r");
    assert_eq!(rt.state.mission.selected, at, "nothing left to read");
}

#[test]
fn a_planet_removed_while_the_camera_is_in_it_lets_the_person_out() {
    let mut rt = runtime(fixtures::overview_plain);
    rt.update(|s, tx| super::super::open_node(s, &task("club-event"), tx));
    land(&mut rt);
    remap(&mut rt, |map| {
        map.profiles.retain(|p| p.profile_id != "club");
        map.attention.retain(|a| a.profile_id != "club");
    });
    land(&mut rt);
    let m = &rt.state.mission;
    assert!(m.focus.is_none() && m.selected.is_none());
    assert!(m.sheet.is_none(), "its sheet goes with it");
    assert!(!shown(&rt, "mc-core-club"));
    // The garden is whole and still answers to the hand.
    rt.click("mc-core-zlo");
    assert_eq!(focus(&rt), Some("zlo"));

    // The same for its history; Nova's own sheet has nothing to do with it.
    let mut rt = runtime(fixtures::focused);
    typed(&mut rt, "l");
    assert!(rt.state.mission.ledger.is_some());
    remap(&mut rt, |map| {
        map.profiles.retain(|p| p.profile_id != "zlo")
    });
    assert!(rt.state.mission.ledger.is_none());
    command(&mut rt, 'n');
    typed(&mut rt, "1");
    remap(&mut rt, |map| map.profiles.clear());
    assert_eq!(focus(&rt), None);
}

#[test]
fn an_opened_projects_planet_stands_clear_of_the_sheet_beside_the_sidebar() {
    for size in [(1352., 849.), (1120., 760.)] {
        let mut rt = sized(size, |s| {
            s.workspace.sidebar.set_open(true);
            fixtures::focused_on(s, "thesis");
        });
        rt.update(|s, tx| open_project(s, "thesis-ch3", tx));
        land(&mut rt);
        let [x, _, w, _] = rect(&rt, "mc-core-thesis");
        let [left, _, across, _] = rect(&rt, "mc-sheet");
        assert!(
            x + w <= left || x >= left + across,
            "{size:?}: the planet ends at {}, the sheet begins at {left}",
            x + w
        );
    }
}
