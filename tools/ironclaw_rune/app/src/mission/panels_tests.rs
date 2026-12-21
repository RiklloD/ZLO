//! The panels as one instrument with the map: a sheet or the ledger is
//! tied to its node by a tether, rolls back the way it came and leaves the
//! camera where it was and nothing running; the question shows once; the
//! rail answers the map's hover; `Esc` backs out one level at a time.

use rune::{Key, Runtime};

use super::fixtures;
use super::model::NodeId;
use super::runtime_tests::{key, runtime, settle, shown};
use crate::state::State;

/// Where the camera rests: its corner and its scale.
fn camera(rt: &Runtime<State>) -> ([f32; 2], f32) {
    let c = &rt.state.mission.camera;
    (c.at(), c.k())
}

fn assert_same_camera(a: ([f32; 2], f32), b: ([f32; 2], f32), why: &str) {
    let near = |x: f32, y: f32| (x - y).abs() < 0.5;
    assert!(
        near(a.0[0], b.0[0]) && near(a.0[1], b.0[1]) && (a.1 - b.1).abs() < 1e-3,
        "{why}: the camera did not come back: {a:?} then {b:?}"
    );
}

/// Nothing drawn, nothing animating, nothing paced soon.
fn assert_rests(rt: &mut Runtime<State>, why: &str) {
    rt.update(|s, tx| crate::window_focus(s, false, tx));
    settle(rt);
    for _ in 0..30 {
        assert!(!rt.frame(1. / 60.), "{why}: a resting map drew a frame");
    }
    assert!(!rt.animating(), "{why}: something is still animating");
    let soon = std::time::Duration::from_secs(1);
    assert!(
        rt.next_wake().is_none_or(|w| w > soon),
        "{why}: a paced loop is still running"
    );
}

#[test]
fn a_sheet_is_tied_to_its_node_and_rolls_back_to_where_the_camera_was() {
    let mut rt = runtime(fixtures::focused);
    let before = camera(&rt);
    rt.click("mc-t-zlo-layout");
    settle(&mut rt);
    assert!(shown(&rt, "mc-sheet"));
    assert!(shown(&rt, "mc-tether"), "the node is tied to its sheet");
    assert!(
        shown(&rt, "mc-sheet-mark"),
        "the header wears the node's mark"
    );
    // The tether's eye sits on the node, wherever the camera put it.
    let node = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("mc-t-zlo-layout") && !e.exiting)
        .map(|e| [e.rect[0] + e.rect[2] / 2., e.rect[1] + e.rect[3] / 2.]);
    let eye = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("mc-tether-eye") && !e.exiting)
        .map(|e| [e.rect[0] + e.rect[2] / 2., e.rect[1] + e.rect[3] / 2.]);
    let (node, eye) = (node.expect("the node"), eye.expect("the eye"));
    assert!(
        (node[0] - eye[0]).abs() < 1. && (node[1] - eye[1]).abs() < 1.,
        "the tether starts at its node: {node:?} vs {eye:?}"
    );

    key(&mut rt, Key::Escape);
    settle(&mut rt);
    assert!(!shown(&rt, "mc-sheet") && !shown(&rt, "mc-tether"));
    assert_eq!(rt.state.mission.focus.as_deref(), Some("zlo"));
    assert_same_camera(before, camera(&rt), "after the sheet");
    assert_rests(&mut rt, "after the sheet");
}

#[test]
fn the_ledger_is_drawn_from_its_core_and_goes_back_into_it() {
    let mut rt = runtime(fixtures::focused);
    let before = camera(&rt);
    rt.update(|s, tx| super::ledger::open(s, "zlo", tx));
    settle(&mut rt);
    assert!(shown(&rt, "mc-ledger"));
    assert!(shown(&rt, "mc-tether"), "the core is tied to its ledger");
    assert!(
        shown(&rt, "mc-ledger-mark"),
        "the header wears the core's dial"
    );
    let first = &fixtures::ledger_rows("zlo")[0];
    let summary = rt
        .elements()
        .into_iter()
        .find(|e| e.text.as_deref() == first.outcome.as_deref())
        .expect("the first settled outcome");
    assert!(
        summary.rect[3] >= 28.,
        "long ledger outcomes get a second line"
    );
    let elements = rt.elements();
    let search = elements.iter().find(|e| e.key.as_deref() == Some("mc-ledger-search")).expect("search field");
    assert!((search.rect[0]-summary.rect[0]).abs() <= 1., "search text aligns with row copy");
    let right = search.rect[0] + search.rect[2];
    for action in elements.iter().filter(|e| matches!(e.text.as_deref(), Some("Keep" | "Close"))) {
        assert!((action.rect[0]+action.rect[2]-right).abs() <= 1., "{:?} misses the right column",action.text);
    }

    key(&mut rt, Key::Escape);
    settle(&mut rt);
    assert!(rt.state.mission.ledger.is_none());
    assert!(!shown(&rt, "mc-ledger") && !shown(&rt, "mc-tether"));
    assert_eq!(
        rt.state.mission.focus.as_deref(),
        Some("zlo"),
        "Esc closed the ledger only"
    );
    assert_same_camera(before, camera(&rt), "after the ledger");
    assert_rests(&mut rt, "after the ledger");
}

#[test]
fn a_sheet_on_a_decision_shows_its_question_once() {
    let rt = runtime(fixtures::sheet_decision);
    let question = rt
        .state
        .mission
        .store
        .map
        .attention
        .iter()
        .find(|a| a.source_ref == "ask-build")
        .map(|a| a.question.clone())
        .expect("the fixture's question");
    let sheet = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("mc-sheet") && !e.exiting)
        .expect("the sheet")
        .rect;
    let inside = |r: [f32; 4]| r[0] >= sheet[0] - 1. && r[0] + r[2] <= sheet[0] + sheet[2] + 1.;
    let copies = rt
        .elements()
        .into_iter()
        .filter(|e| !e.exiting && e.text.as_deref() == Some(question.as_str()) && inside(e.rect))
        .count();
    assert_eq!(copies, 1, "the question is in the sheet once");
    assert!(
        !rt.elements()
            .iter()
            .any(|e| !e.exiting && inside(e.rect) && e.text.as_deref() == Some("Needs you")),
        "no second word saying what the question says"
    );
}

#[test]
fn the_active_row_and_compact_badge_keep_their_contrast_in_both_schemes() {
    for scheme in ["dark", "light"] {
        let mut rt = runtime(fixtures::sheet_decision);
        rt.set_viewport((1440., 900.), 1.);
        rt.update(move |s, _| {
            s.workspace.sidebar.set_open(true);
            s.prefs.scheme = scheme.into();
            s.set_palette(crate::design::resolve(&s.prefs, false));
        });
        settle(&mut rt);
        let elements = rt.elements();
        let get = |key: &str| elements.iter().find(|e| !e.exiting && e.key.as_deref() == Some(key)).unwrap_or_else(|| panic!("missing {key}"));
        let panel = get("mc-index");
        let wash = get("mc-ix-wash");
        assert!(wash.rect[0] >= panel.rect[0]+1.);
        assert_ne!(wash.fill, panel.fill);
        assert_eq!(wash.border_color, Some(super::optics::cobalt(&rt.state.palette)));
        let expected_tile = if rt.state.palette.light {
            rune::Color::srgb(0xefede7)
        } else {
            rune::Color::srgb(0x111110)
        };
        assert_eq!(get("mc-fold-tile").fill, expected_tile);
    }
}

#[test]
fn the_rail_lights_the_row_of_the_node_under_the_pointer() {
    let mut rt = runtime(fixtures::focused);
    let fill = |rt: &Runtime<State>, key: &str| {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
            .map(|e| e.fill.a)
            .expect("the row")
    };
    let row = "mc-ix-mc-t-zlo-layout";
    assert_eq!(fill(&rt, row), 0., "unlit at rest");
    rt.update(|s, _| s.mission.hover = Some(NodeId::Task("zlo-layout".into())));
    settle(&mut rt);
    assert!(fill(&rt, row) > 0., "the hovered node's row is lit");
    rt.update(|s, _| s.mission.hover_profile = Some("club".into()));
    settle(&mut rt);
    assert!(
        fill(&rt, "mc-ix-mc-core-club") > 0.,
        "a hovered profile's row too"
    );
    rt.update(|s, _| {
        s.mission.hover = None;
        s.mission.hover_profile = None;
    });
    settle(&mut rt);
    assert_eq!(fill(&rt, row), 0.);
}

#[test]
fn escape_closes_one_level_at_a_time() {
    let mut rt = runtime(fixtures::sheet_decision);
    assert!(rt.state.mission.sheet.is_some());
    key(&mut rt, Key::Escape);
    settle(&mut rt);
    let m = &rt.state.mission;
    assert!(m.sheet.is_none() && m.selected.is_none());
    assert_eq!(m.focus.as_deref(), Some("zlo"), "the profile stays");

    rt.update(|s, tx| super::ledger::open(s, "zlo", tx));
    settle(&mut rt);
    key(&mut rt, Key::Escape);
    settle(&mut rt);
    assert!(rt.state.mission.ledger.is_none());
    assert_eq!(rt.state.mission.focus.as_deref(), Some("zlo"));

    key(&mut rt, Key::Escape);
    settle(&mut rt);
    assert_eq!(rt.state.mission.focus, None, "then the profile lets go");
}

/// The app's own headless runtime: it lands commits no input caused, as
/// the window does (MOTION-HELPERS lesson 10).
fn windowed(fill: fn(&mut State)) -> Runtime<State> {
    let app = rune::App::new(rune::AppSpec::new(
        "ZLO test",
        (1280., 820.),
        || unreachable!("tests build the state themselves"),
        crate::view,
    ));
    let mut s = State::new(crate::jobs::Rt::new(app.handle()));
    fill(&mut s);
    let mut rt = app
        .init(move || s)
        .headless_runtime((1280., 820.), rune::Env::new(true, 1.));
    rt.poll = Some(crate::poll);
    rt.on_key = Some(crate::on_key);
    rt.frame(0.);
    settle(&mut rt);
    rt
}

/// The ghost: a panel that fades while it is still over the map lets the
/// map's names show through its text. A sheet and the ledger leave opaque
/// until they are all but off the window.
#[test]
fn titlebar_toggles_open_and_close_ledger_and_nova_sidebar() {
    let mut rt = runtime(fixtures::overview_plain);
    assert!(shown(&rt, "mc-work-toggle"));
    assert!(shown(&rt, "mc-side-toggle"));

    rt.click("mc-side-toggle");
    settle(&mut rt);
    assert!(rt.state.mission.sheet.as_ref().is_some_and(|s| s.nova));
    rt.click("mc-side-toggle");
    settle(&mut rt);
    assert!(rt.state.mission.sheet.is_none());

    rt.click("mc-work-toggle");
    settle(&mut rt);
    assert!(rt.state.mission.ledger.is_some());
    rt.click("mc-work-toggle");
    settle(&mut rt);
    assert!(rt.state.mission.ledger.is_none());
}

#[test]
fn a_closing_panel_stays_opaque_while_it_is_over_the_map() {
    for (open, panel) in [
        (
            (|s: &mut State, tx: &mut rune::Tx| {
                super::open_node(s, &NodeId::Task("zlo-layout".into()), tx)
            }) as fn(&mut State, &mut rune::Tx),
            "mc-sheet-zlo-layout",
        ),
        (
            |s: &mut State, tx: &mut rune::Tx| super::ledger::open(s, "zlo", tx),
            super::sheet::LEDGER_KEY,
        ),
    ] {
        let mut rt = windowed(fixtures::focused);
        rt.update(open);
        settle(&mut rt);
        key(&mut rt, Key::Escape);
        let mut seen = 0;
        for _ in 0..40 {
            rt.frame(1. / 60.);
            for e in rt.elements() {
                if e.key.as_deref() == Some(panel) && e.exiting {
                    seen += 1;
                    // Over the map is: its left edge still inside the window.
                    if e.rect[0] < 1280. - 40. {
                        assert!(
                            e.opacity > 0.99,
                            "{panel} faded while over the map: {:?} at {}",
                            e.rect,
                            e.opacity
                        );
                    }
                }
            }
        }
        assert!(seen > 3, "{panel} left with a movement, not a cut");
    }
}
