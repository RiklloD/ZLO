//! The app opens: Nova's lantern burns while the gateway starts, its light
//! goes out over the garden, and only then does she speak.

use std::time::Duration;

use super::super::{chrome_scenes, fixtures, live};
use super::*;
use crate::state::Conn;

fn names(rt: &Runtime<State>) -> usize {
    let there = |id: &str| rt.presented(&format!("mc-core-{id}")).is_some();
    let map = &rt.state.mission.store.map;
    let ids = map.profiles.iter().map(|p| p.profile_id.as_str());
    ids.filter(|id| there(id)).count()
}

#[test]
fn the_lantern_burns_alone_while_the_gateway_starts_and_costs_no_frames() {
    let mut rt = runtime(chrome_scenes::dawn_alone);
    assert!(shown(&rt, "mc-first-light") && shown(&rt, "mc-garden"));
    assert!(!shown(&rt, "loading"), "no other loading screen");
    // The late word has come in, and then nothing moves.
    frames(&mut rt, 300);
    for _ in 0..30 {
        assert!(!rt.frame(TICK), "it waits without drawing");
    }
    let soon = Duration::from_millis(500);
    assert!(rt.next_wake().is_none_or(|w| w > soon));

    // The gateway answers: the garden comes, in the same light.
    rt.update(|s, tx| {
        s.conn = Conn::Ready;
        live::take(s, None, "Mac", true, fixtures::day_busy());
        tx.animated();
    });
    frames(&mut rt, 2);
    assert!(!shown(&rt, "mc-first-light") && shown(&rt, "mission"));
    assert!(super::super::opening(&rt.state));
    land(&mut rt);
    land(&mut rt);
    assert!(!super::super::opening(&rt.state));
}

#[test]
fn nova_speaks_once_the_garden_stands() {
    let mut rt = runtime(chrome_scenes::dawn);
    // `runtime` has run it to its end: from the start again, by hand.
    rt.update(|s, _| s.mission.rig.first_light());
    frames(&mut rt, 20);
    assert!(!shown(&rt, "mc-caption"), "not a word in the dark");
    let mut spoke = None;
    for i in 0..400 {
        rt.frame(TICK);
        if spoke.is_none() && shown(&rt, "mc-caption") {
            spoke = Some(i);
        }
    }
    let spoke = spoke.expect("she speaks");
    assert!((60..150).contains(&spoke), "after {spoke} frames");
    assert_eq!(names(&rt), rt.state.mission.store.map.profiles.len());
    assert!(!super::super::opening(&rt.state));
}

#[test]
fn what_the_person_does_never_waits_for_the_opening() {
    let mut rt = runtime(chrome_scenes::dawn);
    rt.update(|s, _| s.mission.rig.first_light());
    frames(&mut rt, 10);
    typed(&mut rt, "h");
    frames(&mut rt, 2);
    assert!(shown(&rt, "mc-caption"), "the line is there to write on");
    assert_eq!(rt.state.mission.bar.input.text, "h");
}

/// A window's first frames come before it is in front, which is when the
/// battery saver holds everything else still.
#[test]
fn it_plays_in_a_window_that_is_not_in_front_yet() {
    let mut rt = runtime(chrome_scenes::dawn_alone);
    rt.update(|s, tx| crate::window_focus(s, false, tx));
    frames(&mut rt, 300);
    assert!(shown(&rt, "mc-first-light") && !shown(&rt, "loading"));
    rt.update(|s, _| {
        s.conn = Conn::Ready;
        live::take(s, None, "Mac", true, fixtures::day_busy());
    });
    frames(&mut rt, 30);
    assert!(!shown(&rt, "mc-caption"), "it is on its way");
    land(&mut rt);
    land(&mut rt);
    assert!(shown(&rt, "mc-caption"));
}

#[test]
fn with_reduced_motion_the_lantern_waits_lit_and_the_garden_is_there_at_once() {
    let mut rt = runtime(|s| {
        chrome_scenes::dawn_alone(s);
        s.prefs.reduce_motion = "on".into();
    });
    assert!(shown(&rt, "mc-first-light"), "not another loading screen");
    rt.update(|s, _| {
        s.conn = Conn::Ready;
        live::take(s, None, "Mac", true, fixtures::day_busy());
    });
    frames(&mut rt, 4);
    assert!(!super::super::opening(&rt.state));
    assert!(shown(&rt, "mc-caption"));
}
