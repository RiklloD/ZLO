//! What the garden costs: nothing at rest, no view built in flight, and with
//! reduced motion no flight at all.

use std::time::Duration;

use rune::Key;

use super::super::{dense, fixtures};
use super::*;

/// Runs of the view since the test's thread began.
fn views() -> u64 {
    rune::commit_generation()
}

/// No frame drawn, nothing animating, and no wake asked for soon.
fn assert_rests(rt: &mut Runtime<State>, why: &str) {
    land(rt);
    let views_before = views();
    for _ in 0..30 {
        assert!(!rt.frame(TICK), "{why}: a resting garden drew a frame");
    }
    assert_eq!(views(), views_before, "{why}: the view was built");
    assert!(!rt.animating(), "{why}: something still animates");
    let soon = Duration::from_secs(1);
    assert!(
        rt.next_wake().is_none_or(|w| w > soon),
        "{why}: something keeps waking the page: {:?}",
        rt.next_wake()
    );
}

#[test]
fn a_resting_garden_asks_for_no_frames() {
    for (name, fill) in [
        ("overview", fixtures::overview as fn(&mut State)),
        ("planet", fixtures::focused),
        ("many", fixtures::crowded),
        ("ceilings", fixtures::ceilings),
        ("dense", dense::focused),
        ("first run", fixtures::first_run),
        ("decision", fixtures::sheet_decision),
        ("result", fixtures::sheet_result),
        ("nova", fixtures::nova),
        ("ledger", fixtures::ledger),
        // Work goes round its planet only while the window is in front.
        ("live", fixtures::live),
    ] {
        let mut rt = runtime(fill);
        rt.update(|s, tx| crate::window_focus(s, false, tx));
        assert_rests(&mut rt, name);
    }
}

#[test]
fn every_journey_and_every_event_comes_to_rest() {
    let mut rt = runtime(|s| {
        calm(s);
        // Moving as the real page does, with nothing at work in it.
        for profile in &mut s.mission.store.map.profiles {
            profile.projects.retain(|p| p.project_id == "thesis-ch3");
        }
        let map = s.mission.store.map.clone();
        fixtures::scene(s, map);
        s.mission.demo_motion = true;
    });
    rt.update(|s, tx| crate::window_focus(s, true, tx));
    rt.click("mc-core-thesis");
    assert_rests(&mut rt, "entered");
    rt.update(|s, tx| super::super::open_project(s, "thesis-ch3", tx));
    assert_rests(&mut rt, "a project open");
    key(&mut rt, Key::Escape);
    key(&mut rt, Key::Escape);
    assert_rests(&mut rt, "back out");
    // A report is a light to Nova, whose lantern answers and then rests.
    rt.update(|s, tx| {
        s.mission.rig.report("thesis");
        tx.wake_after(Duration::ZERO);
    });
    assert_rests(&mut rt, "a report");
}

#[test]
fn the_lantern_answers_a_report_without_anything_else_waking_the_page() {
    // The light lands on the last frame that moves: the flare it starts must
    // ask for its own frames.
    let mut rt = runtime(calm);
    rt.update(|s, tx| {
        s.mission.rig.report("thesis");
        tx.wake_after(Duration::ZERO);
    });
    let (mut awake, mut stopped) = (0, false);
    for _ in 0..240 {
        rt.frame(TICK);
        let wanted = rt
            .next_wake()
            .is_some_and(|w| w < Duration::from_millis(50));
        stopped |= awake > 0 && !wanted;
        assert!(!(stopped && wanted), "it stopped and began again");
        awake += usize::from(wanted);
    }
    // 1.3 s of light and then the flare, at sixty frames a second.
    assert!(awake > 90, "it stopped after {awake} frames");
    assert!(stopped, "it never rests");
}

#[test]
fn a_flight_builds_the_view_when_it_starts_and_never_again() {
    let mut rt = runtime(fixtures::crowded);
    rt.update(|s, tx| crate::window_focus(s, true, tx));
    land(&mut rt);
    // Circling the whole crowded garden: names cross over and under.
    rt.update(|s, tx| {
        s.mission.rig.face(2.8);
        tx.live_only();
        tx.wake_after(Duration::ZERO);
    });
    let from = middle(&rt, "mc-core-c00");
    // The change itself may build it; the journey may not.
    rt.frame(TICK);
    let before = views();
    land(&mut rt);
    assert_ne!(middle(&rt, "mc-core-c00"), from, "it circled");
    assert_eq!(views(), before, "circling built the view");

    // A pull: the view hears of it once, when it arrives.
    let at = middle(&rt, "mc-viewport");
    for i in 0..10 {
        let mut e = rune::WheelEvent::new(0., 22.).at(at.0, at.1);
        e.precise = true;
        rt.wheel_event(e);
        rt.frame(TICK);
        if i == 0 {
            // The planet it goes for has its moons made ready.
            rt.update(|_, tx| tx.live_only());
        }
    }
    let pulled = views();
    assert!(pulled - before <= 2, "{} views in a pull", pulled - before);
}

#[test]
fn a_planet_pointed_at_rises_and_falls_back() {
    let mut rt = runtime(calm);
    let point = |rt: &mut Runtime<State>, at: Option<&'static str>| {
        rt.update(move |s, tx| {
            s.mission.hover = at.map(|id| NodeId::Profile(id.into()));
            tx.wake_after(Duration::ZERO);
        });
        land(rt);
        middle(rt, "mc-core-club").1
    };
    let rest = point(&mut rt, None);
    let up = point(&mut rt, Some("club"));
    assert!(up < rest - 2., "it rose from {rest} to {up}");
    let down = point(&mut rt, None);
    assert!((down - rest).abs() < 0.5, "{rest}, then {down}");
    assert_rests(&mut rt, "pointed at and left");
}

#[test]
fn with_reduced_motion_the_camera_is_there_at_once() {
    let mut rt = runtime(|s| {
        calm(s);
        s.prefs.reduce_motion = "on".into();
    });
    let steps = |rt: &mut Runtime<State>| {
        rt.frame(TICK);
        rt.frame(TICK);
        let at = rect(rt, "mc-core-thesis");
        land(rt);
        let end = rect(rt, "mc-core-thesis");
        let near = at.iter().zip(end).all(|(a, b)| (a - b).abs() < 1.);
        assert!(near, "it travelled: {at:?} then {end:?}");
    };
    typed(&mut rt, "5");
    assert_eq!(focus(&rt), Some("thesis"));
    steps(&mut rt);
    rt.update(|s, tx| super::super::open_project(s, "thesis-ch3", tx));
    steps(&mut rt);
    key(&mut rt, Key::Escape);
    key(&mut rt, Key::Escape);
    steps(&mut rt);
    // Settling is at once too: no flight home to wait for.
    rt.update(|s, tx| super::super::settle(s, "thesis-ch3", tx));
    assert!(rt.state.mission.store.project("thesis-ch3").is_none());
}

#[test]
fn flying_past_a_resting_pointer_does_not_build_the_view_body_by_body() {
    let mut rt = runtime(fixtures::ceilings);
    // The pointer rests in the garden: the bodies pass under it.
    let at = middle(&rt, "mc-viewport");
    rt.pointer_move(at.0, at.1);
    land(&mut rt);
    let mut built = Vec::new();
    let mut fly = |rt: &mut Runtime<State>, what, go: fn(&mut State, &mut rune::Tx)| {
        rt.update(go);
        // The change itself builds it; how often does the journey?
        rt.frame(TICK);
        let before = views();
        land(rt);
        built.push((what, views() - before));
    };
    fly(&mut rt, "in", |s, _| super::super::focus_profile(s, "p02"));
    fly(&mut rt, "on to a project", |s, tx| {
        super::super::open_project(s, "p02-j3", tx);
    });
    fly(&mut rt, "back out of it", |s, _| {
        super::super::back(s, &mut rune::Tx::default());
    });
    fly(&mut rt, "across", |s, _| {
        super::super::focus_profile(s, "p05");
    });
    fly(&mut rt, "home", |s, _| super::super::overview(s));
    // Once when it is there; a sheet that opens has a few of its own, and
    // the turn that brings its planet out behind the moon swaps a name's side.
    // One more: a job that was put off (the pointer has rested long enough)
    // runs by the clock on the wall and may fall into any of them.
    for (what, n) in &built {
        let most = if *what == "on to a project" { 6 } else { 3 };
        assert!(*n <= most, "{what}: {built:?}");
    }
}
