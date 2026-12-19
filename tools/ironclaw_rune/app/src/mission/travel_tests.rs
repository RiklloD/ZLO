//! The map's journeys and events through the app's own headless runtime
//! (which lands commits no input caused, as the window does): a flight
//! into a profile and back, a hover, a send, a settle. Each must end where
//! it started or where it was going, and then ask for no frames at all.

use std::time::Duration;

use rune::{App, AppSpec, Env, Key, KeyEvent, Mods, Runtime};

use super::camera::Level;
use super::fixtures;
use super::model::NodeId;
use crate::state::State;

fn no_init() -> State {
    unreachable!("tests build the state themselves")
}

/// The app's runtime over a fixture, its window in front.
fn runtime(fill: fn(&mut State)) -> Runtime<State> {
    let app = App::new(AppSpec::new(
        "ZLO test",
        (1280., 820.),
        no_init,
        crate::view,
    ));
    let mut s = State::new(crate::jobs::Rt::new(app.handle()));
    fill(&mut s);
    // A fixture that moves, as the walkthrough scene does.
    s.mission.demo_motion = true;
    let mut rt = app
        .init(move || s)
        .headless_runtime((1280., 820.), Env::new(true, 1.));
    rt.poll = Some(crate::poll);
    rt.on_key = Some(crate::on_key);
    rt.frame(0.);
    rt.update(|s, tx| crate::window_focus(s, true, tx));
    settle(&mut rt);
    rt
}

/// Run four seconds of frames, at the wall clock's pace, so the deadlines
/// the map keeps on it (a journey's end, a spent flare) come on the way.
fn settle(rt: &mut Runtime<State>) {
    for i in 0..240 {
        if i % 30 == 0 {
            std::thread::sleep(Duration::from_millis(500));
        }
        rt.frame(1. / 60.);
    }
}

/// Run frames past every wall-clock deadline: spent flares go.
fn settle_long(rt: &mut Runtime<State>) {
    std::thread::sleep(Duration::from_millis(6200));
    settle(rt);
}

fn key(rt: &mut Runtime<State>, key: Key) {
    rt.key(KeyEvent {
        key,
        mods: Mods::default(),
    });
    rt.frame(1. / 60.);
}

/// Nothing drawn, nothing animating, nothing woken soon: the map rests.
fn assert_rests(rt: &mut Runtime<State>, why: &str) {
    settle(rt);
    for _ in 0..30 {
        assert!(!rt.frame(1. / 60.), "{why}: a resting map drew a frame");
    }
    assert!(!rt.animating(), "{why}: something is still animating");
    let soon = Duration::from_secs(2);
    assert!(
        rt.next_wake().is_none_or(|w| w > soon),
        "{why}: something keeps waking the map"
    );
}

/// Where every element of the map is drawn, by key.
fn rects(rt: &Runtime<State>, keep: impl Fn(&str) -> bool) -> Vec<(String, [f32; 4])> {
    let mut out: Vec<(String, [f32; 4])> = rt
        .elements()
        .iter()
        .filter(|e| !e.exiting)
        .filter_map(|e| Some((e.key.clone()?, e.rect)))
        .filter(|(k, _)| keep(k))
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// A node of the map: a ring, a painted profile, a core, a project or a
/// task (not a label, a card or Nova's deck).
fn node_key(k: &str) -> bool {
    [
        "mc-ring-", "mc-far-", "mc-core-", "mc-p-", "mc-t-", "mc-attn-",
    ]
    .iter()
    .any(|p| k.starts_with(p))
}

fn same(a: &[(String, [f32; 4])], b: &[(String, [f32; 4])]) -> Result<(), String> {
    if a.len() != b.len() {
        return Err(format!("{} elements, then {}", a.len(), b.len()));
    }
    for ((ka, ra), (kb, rb)) in a.iter().zip(b) {
        if ka != kb {
            return Err(format!("{ka} became {kb}"));
        }
        if ra.iter().zip(rb).any(|(x, y)| (x - y).abs() > 0.5) {
            return Err(format!("{ka} moved: {ra:?} -> {rb:?}"));
        }
    }
    Ok(())
}

#[test]
fn a_flight_in_and_back_out_ends_exactly_where_it_began() {
    let mut rt = runtime(fixtures::overview_plain);
    let camera = (rt.state.mission.camera.at(), rt.state.mission.camera.k());
    let before = rects(&rt, node_key);
    assert!(!before.is_empty());

    key(&mut rt, Key::Text("1".into()));
    // On the way in, the profile's elements start as small as the painted
    // dots they take over from, and the names wait for the branches.
    assert!(rt.state.mission.motion.journeying());
    let first = rt.elements();
    let core = first
        .iter()
        .find(|e| e.key.as_deref() == Some("mc-core-zlo"))
        .expect("the core is an element at once");
    assert!(core.scale < 0.95, "the core starts at the painted size");
    settle(&mut rt);
    assert_eq!(rt.state.mission.camera.level, Level::L2);
    assert!(!rt.state.mission.motion.journeying(), "the flight landed");
    assert_rests(&mut rt, "landed in a profile");

    key(&mut rt, Key::Escape);
    // On the way out its elements stay until the camera lands.
    assert_eq!(rt.state.mission.motion.leaving(), Some("zlo"));
    assert!(
        rt.elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("mc-p-zlo-start"))
    );
    settle(&mut rt);
    assert_eq!(rt.state.mission.motion.leaving(), None);
    assert_eq!(rt.state.mission.camera.level, Level::L1);
    assert_eq!(
        (rt.state.mission.camera.at(), rt.state.mission.camera.k()),
        camera,
        "the camera is back where it was"
    );
    if let Err(why) = same(&before, &rects(&rt, node_key)) {
        panic!("not back where it started: {why}");
    }
    assert_rests(&mut rt, "back at the overview");
}

#[test]
fn a_hover_moves_only_names_and_comes_to_rest() {
    let mut rt = runtime(fixtures::focused);
    let nodes = rects(&rt, node_key);
    let names = rects(&rt, |k| k.starts_with("mc-tl-") || k.starts_with("mc-pl-"));
    let hover = NodeId::Task("zlo-bench".into());
    rt.update(|s, tx| super::near::hovered(s, &hover, true, tx));
    settle(&mut rt);
    if let Err(why) = same(&nodes, &rects(&rt, node_key)) {
        panic!("a hover moved a node: {why}");
    }
    let hovered = rects(&rt, |k| k.starts_with("mc-tl-") || k.starts_with("mc-pl-"));
    assert_ne!(
        names, hovered,
        "the hovered name unfolded and moved its neighbours"
    );
    assert!(
        rt.elements()
            .iter()
            .all(|e| e.key.as_deref() != Some("mc-card")),
        "there was room to unfold: no card covers the map"
    );
    let unfolded = rt.elements().iter().any(|e| {
        e.text
            .as_deref()
            .is_some_and(|t| t.contains("warm index on disk"))
    });
    assert!(unfolded, "the name unfolded into what the task found");
    assert_rests(&mut rt, "hovering");

    rt.update(|s, tx| super::near::hovered(s, &hover, false, tx));
    settle(&mut rt);
    if let Err(why) = same(
        &names,
        &rects(&rt, |k| k.starts_with("mc-tl-") || k.starts_with("mc-pl-")),
    ) {
        panic!("the names did not go back: {why}");
    }
    assert_rests(&mut rt, "after the hover");
}

#[test]
fn a_send_lands_on_the_core_and_its_branch_unfolds_then_all_rests() {
    let mut rt = runtime(fixtures::overview_plain);
    rt.update(|s, _| s.mission.bar.input.replace_text("@zlo Ship mission polish"));
    rt.update(super::bar::submit);
    rt.frame(1. / 60.);
    assert_eq!(
        rt.state.mission.motion.flares().len(),
        1,
        "the hit is drawn over the painted profile"
    );
    // The new project's dot waits for the light to reach its slot.
    let new = rt.state.mission.motion.landing("zlo");
    assert_eq!(new.len(), 1, "the new project is held back");
    let painted = |rt: &Runtime<State>| {
        let s = &rt.state;
        let pp = s
            .mission
            .placed
            .profiles
            .iter()
            .find(|p| p.profile_id == "zlo")
            .expect("zlo placed");
        pp.projects.iter().any(|pj| {
            pj.project_id == new[0] && !s.mission.motion.landing("zlo").contains(&pj.project_id)
        })
    };
    assert!(!painted(&rt), "no dot before the light lands");
    // The flare runs on the frame clock: its ring is out by half a second.
    for _ in 0..42 {
        rt.frame(1. / 60.);
    }
    let ring = rt
        .elements()
        .iter()
        .find(|e| {
            e.key
                .as_deref()
                .is_some_and(|k| k.ends_with("-ring") && k.starts_with("mc-flare"))
        })
        .map(|e| e.layer_opacity);
    assert!(ring.is_some(), "the hit ring is drawn");
    settle_long(&mut rt);
    assert!(painted(&rt), "the dot shows once the light has landed");
    assert!(
        rt.state.mission.motion.flares().is_empty(),
        "the flare is spent"
    );
    assert_rests(&mut rt, "after a send");
}

#[test]
fn a_settle_draws_the_work_into_its_core_then_all_rests() {
    let mut rt = runtime(fixtures::focused);
    rt.update(|s, tx| super::focus_profile(s, "thesis", tx));
    rt.update(|s, _| super::mark_read(s, "thesis-ch3"));
    settle(&mut rt);
    assert!(rt.state.mission.store.can_settle("thesis-ch3"));
    rt.update(|s, tx| super::settle(s, "thesis-ch3", tx));
    rt.frame(1. / 60.);
    assert_eq!(
        rt.state.mission.motion.flares().len(),
        1,
        "the core takes the work as it lands"
    );
    settle(&mut rt);
    assert!(
        rt.state.mission.store.project("thesis-ch3").is_none(),
        "it left the map"
    );
    assert_rests(&mut rt, "after a settle");
}

#[test]
fn a_map_where_agents_work_but_nothing_happens_comes_to_rest() {
    for fill in [
        fixtures::overview as fn(&mut State),
        fixtures::focused,
        fixtures::live,
    ] {
        let mut rt = runtime(fill);
        assert_rests(&mut rt, "agents at work, window in front");
    }
}
