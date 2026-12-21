//! The chrome round the garden, pressed and typed at as a person does: the
//! two panels and their toggles, what the sheet says and takes, the history's
//! rows, the sidebar's order, and one step back at a time.

use rune::{App, AppSpec, Env, Key, KeyEvent, Mods, Runtime};

use super::live::Request;
use super::sky::Sign;
use super::{NodeId, chrome_scenes, fixtures, index, now, pane, sheet};
use crate::state::State;

const SIZE: (f32, f32) = (1280., 820.);

fn no_init() -> State {
    unreachable!("tests build the state themselves")
}

fn runtime(fill: fn(&mut State)) -> Runtime<State> {
    let app = App::new(AppSpec::new("ZLO test", SIZE, no_init, crate::view));
    let mut s = State::new(crate::jobs::Rt::new(app.handle()));
    fill(&mut s);
    let mut rt = app
        .on_key_capture(super::on_key_capture)
        .init(move || s)
        .headless_runtime(SIZE, Env::new(true, 1.));
    rt.poll = Some(crate::poll);
    rt.on_key = Some(crate::on_key);
    rt.window_focus(true);
    rt.frame(0.);
    settle(&mut rt);
    rt
}

fn settle(rt: &mut Runtime<State>) {
    for _ in 0..120 {
        rt.frame(1. / 60.);
    }
}

fn press(rt: &mut Runtime<State>, key: &str) {
    rt.click(key);
    settle(rt);
}

fn key(rt: &mut Runtime<State>, key: Key) {
    rt.key(KeyEvent {
        key,
        mods: Mods::default(),
    });
    rt.frame(1. / 60.);
}

fn typed(rt: &mut Runtime<State>, text: &str) {
    key(rt, Key::Text(text.into()));
}

/// Where `key` is, and how clearly it shows; `None` when it is not there.
fn at(rt: &Runtime<State>, key: &str) -> Option<([f32; 4], f32)> {
    rt.elements()
        .iter()
        .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
        .map(|e| (e.rect, e.opacity))
}

fn shown(rt: &Runtime<State>, key: &str) -> bool {
    at(rt, key).is_some()
}

/// Every text on the pane, top to bottom.
fn words(rt: &Runtime<State>) -> Vec<String> {
    let Some((pane, _)) = at(rt, "mc-pane") else {
        return Vec::new();
    };
    rt.elements()
        .iter()
        .filter(|e| !e.exiting && e.rect[0] >= pane[0] && e.path.contains("mc-pane"))
        .filter_map(|e| e.text.clone())
        .collect()
}

#[test]
fn the_right_toggle_opens_what_is_going_on_and_closes_whatever_is_there() {
    let mut rt = runtime(fixtures::overview);
    assert!(!shown(&rt, "mc-pane"));
    press(&mut rt, "mc-side-toggle");
    assert!(shown(&rt, "mc-now"));
    assert!(pane::room(&rt.state) > 400., "the garden moves over");

    // A row goes to its place, and the same pane now shows it.
    press(&mut rt, "mc-now-mc-t-zlo-build");
    assert_eq!(
        rt.state.mission.selected,
        Some(NodeId::Task("zlo-build".into()))
    );
    assert!(shown(&rt, "mc-sheet") && !shown(&rt, "mc-now"));

    // Closing the sheet comes back to it; the toggle closes the panel.
    press(&mut rt, "mc-sheet-close");
    assert!(shown(&rt, "mc-now") && !shown(&rt, "mc-sheet"));
    press(&mut rt, "mc-now-mc-t-zlo-build");
    press(&mut rt, "mc-side-toggle");
    assert!(!shown(&rt, "mc-pane"));
}

#[test]
fn now_groups_by_meaning_and_says_each_thing_once() {
    let mut rt = runtime(chrome_scenes::now);
    let groups = now::groups(&rt.state);
    let signs: Vec<Sign> = groups.iter().map(|(sign, _)| *sign).collect();
    assert_eq!(signs, [Sign::Asks, Sign::News, Sign::Working]);
    let mut ids: Vec<_> = groups.iter().flat_map(|(_, l)| l).map(|x| &x.id).collect();
    let all = ids.len();
    ids.sort_by_key(|id| id.key());
    ids.dedup();
    assert_eq!(ids.len(), all, "nothing is listed twice");
    assert_eq!(
        groups[0].1[0].title, "List the undated event",
        "longest wait first"
    );
    drop(groups);
    chrome_scenes::now_quiet(&mut rt.state);
    assert!(now::groups(&rt.state).is_empty());
}

#[test]
fn a_pane_can_be_pressed_while_it_still_comes_in() {
    let mut rt = runtime(fixtures::overview);
    rt.click("mc-side-toggle");
    for _ in 0..4 {
        rt.frame(1. / 60.);
    }
    rt.click("mc-side-toggle");
    settle(&mut rt);
    assert!(!shown(&rt, "mc-pane"));
}

#[test]
fn the_sheet_says_its_title_once_and_takes_an_answer_in_place() {
    let mut rt = runtime(fixtures::sheet_decision);
    let said = words(&rt);
    let times = |x: &str| said.iter().filter(|w| w.as_str() == x).count();
    assert_eq!(times("Choose the release build"), 1, "{said:?}");
    assert_eq!(times("Ship the compact sidebar build?"), 1, "{said:?}");
    for a in &mut rt.state.mission.store.map.attention {
        a.run_id = Some("run".into());
        a.question_field_id = Some("field".into());
    }
    typed(&mut rt, "1");
    assert!(
        rt.state.mission.live.sent.iter().any(|r| matches!(
            r,
            Request::AnswerQuestion { thread_id, .. } if thread_id == "zlo-build"
        )),
        "{:?}",
        rt.state.mission.live.sent
    );
    assert!(rt.state.mission.sheet.is_some(), "and the sheet stays");
}

#[test]
fn typing_with_a_sheet_open_writes_to_it_and_esc_steps_back_one_place_at_a_time() {
    let mut rt = runtime(fixtures::sheet_result);
    rt.state.mission.now = true;
    typed(&mut rt, "A");
    typed(&mut rt, "nd now?");
    assert!(sheet::writing(&rt.state));
    assert!(!rt.state.mission.bar.input.focused);
    key(&mut rt, Key::Enter);
    assert!(
        rt.state.mission.live.sent.iter().any(|r| matches!(
            r,
            Request::Message { thread_id, text } if thread_id == "thesis-ch3" && text == "And now?"
        )),
        "{:?}",
        rt.state.mission.live.sent
    );
    key(&mut rt, Key::Escape);
    assert!(!sheet::writing(&rt.state) && rt.state.mission.sheet.is_some());
    // What was not sent goes back to the thread's own draft.
    typed(&mut rt, "Later");
    key(&mut rt, Key::Escape);
    key(&mut rt, Key::Escape);
    let draft = rt.state.chat.as_ref().map(|c| c.composer.text.to_string());
    assert_eq!(draft.as_deref(), Some("Later"));
    assert!(rt.state.mission.sheet.is_none() && rt.state.mission.focus.is_some());
    key(&mut rt, Key::Escape);
    assert!(rt.state.mission.focus.is_none() && rt.state.mission.now);
    key(&mut rt, Key::Escape);
    assert!(!rt.state.mission.now);
}

#[test]
fn a_history_row_offers_its_way_back_only_under_the_pointer() {
    let mut rt = runtime(fixtures::ledger);
    let reopen = "mc-ledger-zlo-settled-1-reopen";
    let clear = |rt: &Runtime<State>| at(rt, reopen).map(|(_, opacity)| opacity);
    assert!(clear(&rt).is_some_and(|o| o < 0.05), "{:?}", clear(&rt));
    let ([x, y, w, h], _) = at(&rt, "mc-ledger-zlo-settled-1-open").expect("the row");
    rt.pointer_move(x + w / 2., y + h / 2.);
    settle(&mut rt);
    assert!(clear(&rt).is_some_and(|o| o > 0.95), "{:?}", clear(&rt));
    press(&mut rt, "mc-ledger-close");
    assert!(!shown(&rt, "mc-pane"));
}

#[test]
fn the_sidebar_lists_the_garden_in_its_own_order_and_the_keys_follow_it() {
    let mut rt = runtime(chrome_scenes::sidebar_many);
    let order: Vec<String> = index::order(&rt.state)
        .iter()
        .map(|p| p.profile_id.clone())
        .collect();
    assert_eq!(order.len(), 20);
    let top = |id: &str| at(&rt, &format!("mc-ix-mc-core-{id}")).map(|(r, _)| r[1]);
    for pair in order.windows(2) {
        assert!(top(&pair[0]) < top(&pair[1]), "{pair:?}");
    }
    // Lighting a row lights its planet; the arrows walk the same rows.
    key(&mut rt, Key::Down);
    let first = NodeId::Profile(order[0].clone());
    assert_eq!(rt.state.mission.hover, Some(first.clone()));
    key(&mut rt, Key::Enter);
    assert_eq!(rt.state.mission.focus.as_ref(), Some(&order[0]));
    press(&mut rt, &format!("mc-ix-mc-core-{}", order[1]));
    assert_eq!(rt.state.mission.focus.as_ref(), Some(&order[1]));
}

#[test]
fn the_garden_runs_to_the_windows_foot_and_a_still_page_asks_for_no_frames() {
    let mut rt = runtime(chrome_scenes::now);
    assert!(!shown(&rt, "status-bar"));
    assert_eq!(rt.state.mission.size[1], SIZE.1 - super::stage::BAND);
    settle(&mut rt);
    assert!(!rt.frame(1. / 60.), "nothing moves by itself");
}

#[test]
fn a_small_idle_project_is_pressed_from_a_little_way_off() {
    let mut rt = runtime(fixtures::focused);
    let idle = rt
        .state
        .mission
        .sky
        .planets
        .iter()
        .filter(|p| rt.state.mission.focus.as_ref() == Some(&p.profile_id))
        .flat_map(|p| &p.moons)
        .find(|x| x.parked)
        .map(|x| NodeId::Project(x.project_id.clone()))
        .expect("an idle project on the entered planet");
    let (disc, _) = at(&rt, &idle.key()).expect("it can be pressed");
    // Above it, away from its name and its line to the planet.
    let (x, y) = (disc[0] + disc[2] / 2., disc[1] + disc[3] / 2. - 19.);
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    settle(&mut rt);
    assert_eq!(rt.state.mission.selected, Some(idle));
}
