//! The hand on the camera: a scroll or a pinch pulls through depth and
//! always comes to rest on a whole level, a drag circles, and a press is
//! never undone by a pull that was still in the hand.

use rune::{GesturePhase, MagnifyEvent, WheelEvent};

use super::super::fixtures;
use super::super::orrery::Rig;
use super::*;

/// Bare floor: a corner of the garden with nothing on it.
const FLOOR: (f32, f32) = (40., 120.);

fn scroll(rt: &mut Runtime<State>, at: (f32, f32), dy: f32, phase: GesturePhase) {
    let mut e = WheelEvent::new(0., dy).at(at.0, at.1).phase(phase);
    e.precise = true;
    rt.wheel_event(e);
    rt.frame(TICK);
}

/// One two-finger scroll: down on the pad, `n` moves of `dy`, and let go.
fn swipe(rt: &mut Runtime<State>, at: (f32, f32), dy: f32, n: usize) {
    scroll(rt, at, 0., GesturePhase::Began);
    for _ in 0..n {
        scroll(rt, at, dy, GesturePhase::Moved);
    }
    scroll(rt, at, 0., GesturePhase::Ended);
}

fn pinch(rt: &mut Runtime<State>, by: f32, n: usize) {
    let at = middle(rt, "mc-viewport");
    let mut send = |delta: f32, phase| {
        rt.magnify_event(MagnifyEvent::new(delta).at(at.0, at.1).phase(phase));
        rt.frame(TICK);
    };
    send(0., GesturePhase::Began);
    for _ in 0..n {
        send(by, GesturePhase::Moved);
    }
    send(0., GesturePhase::Ended);
}

#[test]
fn a_scroll_in_enters_the_planet_in_front_and_a_scroll_out_leaves_it() {
    let mut rt = runtime(calm);
    let front = rt
        .state
        .mission
        .rig
        .front()
        .expect("one in front")
        .to_string();
    swipe(&mut rt, FLOOR, 20., 8);
    assert_eq!(focus(&rt), Some(front.as_str()));
    land(&mut rt);
    assert_eq!(focus(&rt), Some(front.as_str()));
    swipe(&mut rt, FLOOR, -20., 8);
    assert_eq!(focus(&rt), None);

    // The planet under the pointer goes before the one in front.
    land(&mut rt);
    let other = ["club", "zlo"].into_iter().find(|id| *id != front);
    let key = format!("mc-core-{}", other.expect("another"));
    let at = middle(&rt, &key);
    rt.pointer_move(at.0, at.1);
    rt.frame(TICK);
    swipe(&mut rt, at, 20., 8);
    assert_eq!(focus(&rt), other);
}

#[test]
fn one_pull_is_one_level_however_long_it_is() {
    for by in [60., 400.] {
        let mut rt = runtime(calm);
        // From the garden: a planet, and never on into one of its moons.
        swipe(&mut rt, FLOOR, by, 30);
        land(&mut rt);
        assert!(focus(&rt).is_some());
        assert_eq!(rt.state.mission.selected, None);
        // From an open project: its planet, and never out to the garden.
        rt.update(|s, tx| super::super::open_project(s, "zlo-map", tx));
        land(&mut rt);
        swipe(&mut rt, FLOOR, -by, 30);
        land(&mut rt);
        assert_eq!(focus(&rt), Some("zlo"), "it stopped at the planet");
        assert!(rt.state.mission.sheet.is_none());
        swipe(&mut rt, FLOOR, -by, 30);
        land(&mut rt);
        assert_eq!(focus(&rt), None);
    }
    let mut rt = runtime(calm);
    pinch(&mut rt, 0.08, 30);
    land(&mut rt);
    assert!(focus(&rt).is_some() && rt.state.mission.selected.is_none());
    pinch(&mut rt, -0.08, 30);
    land(&mut rt);
    assert_eq!(focus(&rt), None);
}

#[test]
fn a_pull_too_small_to_mean_it_goes_back_and_closes_nothing() {
    let mut rt = runtime(calm);
    let at = rect(&rt, "mc-core-zlo");
    swipe(&mut rt, FLOOR, 4., 3);
    land(&mut rt);
    assert_eq!(focus(&rt), None);
    let after = rect(&rt, "mc-core-zlo");
    assert!((at[0] - after[0]).abs() < 1. && (at[2] - after[2]).abs() < 1.);

    // At a planet with its history open, the same small pull leaves it open.
    let mut rt = runtime(fixtures::focused);
    typed(&mut rt, "l");
    land(&mut rt);
    swipe(&mut rt, FLOOR, 4., 3);
    land(&mut rt);
    assert!(
        rt.state.mission.ledger.is_some(),
        "a nudge closed the ledger"
    );
    assert_eq!(focus(&rt), Some("zlo"));
}

#[test]
fn a_pull_nobody_ends_lets_go_by_itself_and_the_next_one_works() {
    // Smooth-scroll mouse drivers send exact points with no beginning and
    // no end: each run of them is a pull of its own.
    let mut rt = runtime(calm);
    for round in 0..3 {
        for _ in 0..8 {
            scroll(&mut rt, FLOOR, 25., GesturePhase::Moved);
        }
        land(&mut rt);
        assert!(focus(&rt).is_some(), "round {round}: in");
        for _ in 0..8 {
            scroll(&mut rt, FLOOR, -25., GesturePhase::Moved);
        }
        land(&mut rt);
        assert_eq!(focus(&rt), None, "round {round}: and out");
    }
}

#[test]
fn what_a_flick_still_brings_after_the_hand_left_is_spent() {
    let mut rt = runtime(calm);
    swipe(&mut rt, FLOOR, 25., 8);
    assert!(focus(&rt).is_some());
    let coast = |rt: &mut Runtime<State>, dy: f32| {
        let mut e = WheelEvent::new(0., dy).at(FLOOR.0, FLOOR.1);
        e.precise = true;
        e.momentum = true;
        rt.wheel_event(e);
        rt.frame(TICK);
    };
    for _ in 0..60 {
        coast(&mut rt, -20.);
    }
    land(&mut rt);
    assert!(focus(&rt).is_some(), "momentum took the person back out");
}

#[test]
fn a_notch_of_a_mouse_wheel_is_one_level() {
    let mut rt = runtime(calm);
    let notch = |rt: &mut Runtime<State>, dy: f32| {
        let mut e = WheelEvent::new(0., dy).at(FLOOR.0, FLOOR.1);
        e.precise = false;
        e.notch = true;
        rt.wheel_event(e);
        rt.frame(TICK);
    };
    // A fast spin brings several at once: still one level.
    for _ in 0..4 {
        notch(&mut rt, 40.);
    }
    assert!(focus(&rt).is_some());
    land(&mut rt);
    notch(&mut rt, -40.);
    assert_eq!(focus(&rt), None);
}

#[test]
fn a_press_or_a_key_wins_over_a_pull_still_in_the_hand() {
    let mut rt = runtime(calm);
    // A light touch on the pad, then a press before it has let go.
    scroll(&mut rt, FLOOR, 0., GesturePhase::Began);
    scroll(&mut rt, FLOOR, 4., GesturePhase::Moved);
    rt.click("mc-core-club");
    land(&mut rt);
    assert_eq!(focus(&rt), Some("club"), "the pull undid the press");

    scroll(&mut rt, FLOOR, 0., GesturePhase::Began);
    scroll(&mut rt, FLOOR, -4., GesturePhase::Moved);
    typed(&mut rt, "0");
    land(&mut rt);
    assert_eq!(focus(&rt), None, "the pull undid the key");
}

#[test]
fn a_drag_circles_the_garden_wherever_it_starts_and_presses_nothing() {
    for start in [None, Some("mc-core-zlo"), Some("mc-nova")] {
        let mut rt = runtime(calm);
        let from = start.map_or(FLOOR, |key| middle(&rt, key));
        let before = middle(&rt, "mc-core-club");
        rt.pointer_move(from.0, from.1);
        rt.pointer_down(from.0, from.1);
        rt.frame(TICK);
        for step in 1..=8 {
            rt.pointer_move(from.0 + 20. * step as f32, from.1);
            rt.frame(TICK);
        }
        let held = middle(&rt, "mc-core-club");
        assert!(
            (held.0 - before.0).hypot(held.1 - before.1) > 30.,
            "from {start:?} the garden did not turn"
        );
        assert!(rt.state.mission.hand.dragging);
        rt.pointer_up(from.0 + 160., from.1);
        rt.frame(TICK);
        assert!(!rt.state.mission.hand.dragging, "the hand opens again");
        assert_eq!(focus(&rt), None);
        assert!(rt.state.mission.sheet.is_none(), "from {start:?}");
    }
}

#[test]
fn a_scroll_still_works_after_the_planet_under_the_pointer_left() {
    let mut rt = runtime(calm);
    let at = middle(&rt, "mc-core-club");
    rt.pointer_move(at.0, at.1);
    rt.frame(TICK);
    assert_eq!(rt.state.mission.hover, Some(NodeId::Profile("club".into())));
    remap(&mut rt, |map| {
        map.profiles.retain(|p| p.profile_id != "club")
    });
    swipe(&mut rt, FLOOR, 25., 8);
    assert!(
        focus(&rt).is_some(),
        "the pull went for a planet that is gone"
    );
}

/// The levels a pull may come to rest on, whatever is done to it: whole, one
/// from where it began, and never past the ends.
#[test]
fn a_pull_comes_to_rest_one_level_from_where_it_began_at_most() {
    for steps in [1, 3, 9, 40] {
        for by in [-0.6, -0.11, -0.03, 0.03, 0.11, 0.6] {
            let mut rig = Rig::default();
            for i in 0..steps {
                rig.pull(by, Some("zlo"), f64::from(i) * 0.01);
            }
            let level = rig.released(10., true).expect("a pull to let go of");
            assert!(level <= 1, "{steps} of {by} went to {level}");
            assert_eq!(rig.released(11., true), None, "let go once");
        }
    }
}
