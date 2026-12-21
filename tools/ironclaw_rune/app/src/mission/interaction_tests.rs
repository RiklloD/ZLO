//! The pointer and the bar, driven through `rune::Runtime` like
//! `runtime_tests`: dragging and wheeling the map, `@profile` over an open
//! sheet, and what folds away while a sheet or the ledger is read.

use rune::{Key, KeyEvent, Mods, Runtime};
use zlo_client::mission::MissionOrigin;

use super::camera::Level;
use super::fixtures;
use super::live::Request;
use super::model::NodeId;
use super::runtime_tests::{key, runtime, sent, settle, shown, typed};
use crate::state::State;

/// A point of the stage with nothing on it: the gap between two rings,
/// under Nova's deck.
fn empty_point(rt: &Runtime<State>) -> (f32, f32) {
    let m = &rt.state.mission;
    let [left, right] = super::stage_edges(&rt.state);
    let top = super::nova::room(&rt.state, 0.) + 50.;
    let mut best = ((left + right) / 2., top, 0.);
    for xi in 0..40 {
        for yi in 0..24 {
            let x = left + 20. + (right - left - 40.) * xi as f32 / 39.;
            let y = top + (m.camera.viewport[1] - top - 20.) * yi as f32 / 23.;
            let clear = m
                .placed
                .profiles
                .iter()
                .map(|pp| {
                    let c = m.camera.screen_of(pp.center);
                    ((c[0] - x).powi(2) + (c[1] - y).powi(2)).sqrt() - pp.radius * m.camera.k()
                })
                .fold(f32::MAX, f32::min);
            if clear > best.2 {
                best = (x, y, clear);
            }
        }
    }
    assert!(best.2 > 12., "the overview leaves empty map between rings");
    (best.0, best.1)
}

#[test]
fn a_drag_on_empty_map_pans_it_by_the_pointers_travel() {
    let mut rt = runtime(fixtures::overview_plain);
    let (x, y) = empty_point(&rt);
    let before = rt.state.mission.camera.at();
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.frame(1. / 60.);
    for step in 1..=7 {
        let t = step as f32 / 7.;
        rt.pointer_move(x - 140. * t, y + 60. * t);
        rt.frame(1. / 60.);
    }
    rt.pointer_up(x - 140., y + 60.);
    rt.frame(1. / 60.);
    let after = rt.state.mission.camera.at();
    assert!(
        (after[0] - before[0] + 140.).abs() < 0.01 && (after[1] - before[1] - 60.).abs() < 0.01,
        "the map moved with the pointer: {before:?} -> {after:?}"
    );
    assert!(rt.state.mission.camera.touched);
    assert_eq!(
        rt.state.mission.camera.level,
        Level::L1,
        "a pan is no click"
    );
    assert_eq!(rt.state.mission.focus, None);
}

fn drag(rt: &mut Runtime<State>, from: (f32, f32), by: (f32, f32)) {
    rt.pointer_move(from.0, from.1);
    rt.pointer_down(from.0, from.1);
    rt.frame(1. / 60.);
    for step in 1..=7 {
        let t = step as f32 / 7.;
        rt.pointer_move(from.0 + by.0 * t, from.1 + by.1 * t);
        rt.frame(1. / 60.);
    }
    rt.pointer_up(from.0 + by.0, from.1 + by.1);
    rt.frame(1. / 60.);
}

#[test]
fn a_drag_that_starts_on_a_profile_pans_the_map_and_a_press_still_flies_to_it() {
    // Rings cover most of the overview: a drag that starts on one must move
    // the map all the same (it used to be swallowed as a press).
    let mut rt = runtime(fixtures::overview_plain);
    let m = &rt.state.mission;
    let zlo = m
        .placed
        .profiles
        .iter()
        .find(|p| p.profile_id == "zlo")
        .expect("ZLO is on the map");
    let c = m.camera.screen_of(zlo.center);
    // Inside the ring, off its core and nodes, and clear of Nova's deck
    // just above the first row.
    let r = zlo.radius * m.camera.k();
    let from = (c[0] - r * 0.75, c[1] - r * 0.2);
    let before = m.camera.at();
    drag(&mut rt, from, (-140., 60.));
    let m = &rt.state.mission;
    let after = m.camera.at();
    assert!(
        (after[0] - before[0] + 140.).abs() < 0.01 && (after[1] - before[1] - 60.).abs() < 0.01,
        "the map moved with the pointer: {before:?} -> {after:?}"
    );
    assert_eq!(m.focus, None, "a drag does not fly to the profile");
    assert!(!m.camera.panning, "the hand opens again on release");
    assert_eq!(rt.cursor(), rune::Cursor::Grab);

    // A press with no travel is still a press.
    rt.click("mc-ring-zlo");
    settle(&mut rt);
    assert_eq!(rt.state.mission.focus.as_deref(), Some("zlo"));
}

#[test]
fn a_mouse_wheel_zooms_about_the_pointer_and_a_trackpad_scroll_pans() {
    let mut rt = runtime(fixtures::overview_plain);
    let at = (760., 300.);
    let (k0, at0) = (rt.state.mission.camera.k(), rt.state.mission.camera.at());

    // One notch of a mouse wheel, no modifier: closer, about the pointer.
    let mut notch = rune::WheelEvent::new(0., 40.).at(at.0, at.1);
    notch.precise = false;
    notch.notch = true;
    rt.wheel_event(notch);
    settle(&mut rt);
    let camera = &rt.state.mission.camera;
    assert!(camera.k() > k0 * 1.1, "a notch zooms in");
    // The one point of the stage that did not move is the pointer's (the
    // wheel's point is the viewport's own: the titlebar's height above).
    let r = camera.k() / k0;
    let fixed = [0, 1].map(|i| (camera.at()[i] - at0[i] * r) / (1. - r));
    assert!(
        (fixed[0] - at.0).abs() < 0.05 && fixed[1] > at.1 - 90. && fixed[1] <= at.1 + 0.05,
        "the point under the pointer stays put: {fixed:?}"
    );
    assert!(camera.touched);

    // Two fingers on a trackpad: the same scale, the map moves.
    let (k1, at1) = (camera.k(), camera.at());
    let mut swipe = rune::WheelEvent::new(-30., 12.).at(at.0, at.1);
    swipe.precise = true;
    rt.wheel_event(swipe);
    rt.frame(1. / 60.);
    let camera = &rt.state.mission.camera;
    assert_eq!(camera.k(), k1, "a precise scroll does not zoom");
    assert_eq!(camera.at(), [at1[0] - 30., at1[1] + 12.]);
    assert_ne!(at0, at1);
}

#[test]
fn an_at_profile_typed_over_an_open_sheet_starts_a_project_there() {
    let mut rt = runtime(fixtures::overview_plain);
    rt.update(|s, tx| super::open_node(s, &NodeId::Task("res-backtest".into()), tx));
    settle(&mut rt);
    assert_eq!(rt.state.mission.camera.level, Level::L3);
    assert!(matches!(
        super::bar::address(&rt.state),
        super::bar::Address::Task { .. }
    ));

    // `@zlo ` is taken out of the field and becomes the address, although
    // the sheet is still open.
    for part in ["@", "z", "l", "o", " "] {
        typed(&mut rt, part);
    }
    assert_eq!(rt.state.mission.bar.picked.as_deref(), Some("zlo"));
    assert_eq!(
        super::bar::address(&rt.state),
        super::bar::Address::Profile {
            id: "zlo".into(),
            name: "ZLO".into()
        },
        "the profile said outright wins over the open sheet"
    );

    // Backspace in the empty field gives the bar back to the sheet's task.
    // (The app hands this hook to Rune as its key capture; the test
    // runtime has no slot for it, so it is called as Rune would.)
    rt.update(|s, tx| {
        let ev = KeyEvent {
            key: Key::Backspace,
            mods: Mods::default(),
        };
        assert!(super::on_key_capture(s, &ev, tx));
    });
    assert!(matches!(
        super::bar::address(&rt.state),
        super::bar::Address::Task { .. }
    ));

    for part in ["@", "z", "l", "o", " "] {
        typed(&mut rt, part);
    }
    rt.update(|s, _| s.mission.bar.input.replace_text("Ship polish"));
    key(&mut rt, Key::Enter);
    settle(&mut rt);
    let Some(Request::Start(start)) = sent(&rt)
        .iter()
        .rev()
        .find(|r| matches!(r, Request::Start(_)))
    else {
        panic!("no project was started: {:?}", sent(&rt));
    };
    assert_eq!(start.profile_id, "zlo");
    assert_eq!(start.prompt, "Ship polish");
    assert_eq!(start.origin, MissionOrigin::Person);
    assert!(
        !sent(&rt)
            .iter()
            .any(|r| matches!(r, Request::Message { .. })),
        "nothing went to the task whose sheet was open"
    );
    let m = &rt.state.mission;
    assert!(m.sheet.is_none(), "the sheet closed");
    assert_eq!(m.focus, None);
    assert_eq!(m.camera.level, Level::L1, "back at the overview");
}

#[test]
fn what_else_waits_folds_to_a_count_while_a_sheet_or_the_ledger_is_open() {
    let mut rt = runtime(fixtures::overview);
    // Tech Club's question: nothing to do with Research's sheet.
    let cards = |rt: &Runtime<State>| usize::from(shown(rt, "mc-q-ask-event"));
    assert!(cards(&rt) > 0, "the overview shows the cards");
    let room_before = super::nova::room(&rt.state, 0.);

    rt.update(|s, tx| super::open_node(s, &NodeId::Task("res-backtest".into()), tx));
    settle(&mut rt);
    assert!(shown(&rt, "mc-deck-waiting"), "one quiet count");
    assert_eq!(cards(&rt), 0, "no card over the sheet's map");
    assert!(
        super::nova::room(&rt.state, 0.) < room_before,
        "the camera gets the room back"
    );

    key(&mut rt, Key::Escape);
    rt.click("mc-core-research");
    settle(&mut rt);
    assert!(rt.state.mission.ledger.is_some());
    assert!(shown(&rt, "mc-deck-waiting") && cards(&rt) == 0);
    // A fixture's ledger opens on its rows, never on a blank panel.
    let ledger = rt.state.mission.ledger.as_ref().expect("the ledger");
    assert!(!ledger.loading && ledger.rows.len() == 3);
    assert!(shown(&rt, "mc-ledger-research-settled-1"));
    // And it searches.
    rt.update(|s, _| {
        if let Some(l) = s.mission.ledger.as_mut() {
            l.query.replace_text("survey");
        }
    });
    rt.click("mc-ledger-search");
    typed(&mut rt, " ");
    let ledger = rt.state.mission.ledger.as_ref().expect("the ledger");
    assert_eq!(ledger.rows.len(), 1, "one settled project mentions it");

    key(&mut rt, Key::Escape);
    key(&mut rt, Key::Escape);
    settle(&mut rt);
    // Back at Research with nothing open: Nova holds a decision up again,
    // and up close it is the focused profile's own that comes first.
    assert_eq!(rt.state.mission.focus.as_deref(), Some("research"));
    assert!(
        shown(&rt, "mc-q-gate-bash-0"),
        "the spotlight is back, on Research's approvals"
    );
}

#[test]
fn a_hovered_node_unfolds_its_name_in_place() {
    let rt = runtime(super::demo::hover);
    // There is room: the name unfolds where it is, and no card covers the
    // map.
    assert!(!shown(&rt, "mc-card"));
    assert!(shown(&rt, "mc-pl-zlo-map"));
    assert!(shown(&rt, "mc-pl-zlo-ledger") || shown(&rt, "mc-pl-zlo-cold"));

    let rt = runtime(fixtures::focused);
    assert!(shown(&rt, "mc-pl-zlo-map"));
}

#[test]
fn a_dial_strikes_only_the_names_its_strokes_run_through() {
    use super::shapes::{ALL, outline, strikes};
    for dial in ALL {
        let strokes = outline(dial, [0., 0.], 100.);
        for [[x0, y0], [x1, y1]] in &strokes {
            let dx = (x1 - x0).abs();
            let dy = (y1 - y0).abs();
            assert!(dx == 0. || dy == 0. || (dx - dy).abs() < 0.001, "{dial:?}");
        }
        // Well inside every dial, and well outside every dial.
        assert!(!strikes(&strokes, [-30., -20., 30., -5.]), "{dial:?}");
        assert!(!strikes(&strokes, [-40., -190., 40., -172.]), "{dial:?}");
        // Across its outline on the right, where every dial has a stroke.
        if dial != super::shapes::Dial::Brackets {
            assert!(strikes(&strokes, [60., -20., 150., 20.]), "{dial:?}");
        }
    }
}
