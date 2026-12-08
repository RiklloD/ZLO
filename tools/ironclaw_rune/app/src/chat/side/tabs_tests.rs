//! Outputs and Agents driven through the window, over `rune::Runtime`:
//! what a click does, and that nothing spills out of a narrow pane.

use rune::{Env, Runtime};

use super::{fixtures, poll};
use crate::state::State;

fn runtime(fixture: fn(&mut State), size: (f32, f32)) -> Runtime<State> {
    let mut s = crate::chat::fixtures::test_state();
    fixture(&mut s);
    let mut rt = Runtime::new(s, crate::view, size, Env::new(true, 1.));
    settle(&mut rt);
    rt
}

fn settle(rt: &mut Runtime<State>) {
    for i in 0..90 {
        let t = i as f64 / 60.;
        rt.frame(1. / 60.);
        rt.update(|s, tx| {
            poll(s, t, tx);
        });
    }
}

fn click(rt: &mut Runtime<State>, key: &str) {
    let (r, _) = rt
        .presented(key)
        .unwrap_or_else(|| panic!("{key} is not on screen"));
    let (x, y) = (r[0] + r[2] / 2., r[1] + r[3] / 2.);
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    settle(rt);
}

fn top(rt: &Runtime<State>, key: &str) -> f32 {
    rt.presented(key)
        .unwrap_or_else(|| panic!("{key} is not on screen"))
        .0[1]
}

const REPORT: &str = "output-/workspace/launch_report.md";
const OLDEST: &str = "output-/workspace/ten_words.pdf";

#[test]
fn outputs_lists_the_newest_file_first_and_opens_one_in_place() {
    let mut rt = runtime(fixtures::outputs_narrow, (1280., 820.));
    assert!(
        top(&rt, REPORT) < top(&rt, OLDEST),
        "the file the turn just wrote leads the list"
    );
    // An open folder's files sit under it.
    assert!(
        top(&rt, "output-/workspace/reports") < top(&rt, "output-/workspace/reports/q3_summary.md")
    );

    click(&mut rt, REPORT);
    assert!(
        rt.presented("outputs-back").is_some(),
        "the preview took the list's place"
    );
    assert!(rt.presented(OLDEST).is_none(), "the list left");
    assert!(
        rt.presented("outputs-next").is_some(),
        "more files follow: the preview steps to them"
    );

    click(&mut rt, "outputs-back");
    assert!(rt.presented(REPORT).is_some(), "Back returns to the list");
}

#[test]
fn a_narrow_outputs_pane_keeps_every_row_inside_it() {
    let rt = runtime(fixtures::outputs_narrow, (1100., 700.));
    let (pane, _) = rt.presented("side-work-pane").expect("pane drawn");
    let right = pane[0] + pane[2];
    for key in [REPORT, OLDEST, "output-/workspace/reports/q3_tables.xlsx"] {
        let (row, _) = rt.presented(key).expect("row drawn");
        assert!(
            row[0] >= pane[0] && row[0] + row[2] <= right + 0.5,
            "{key} spills out of the pane: {row:?} in {pane:?}"
        );
    }
}

#[test]
fn a_wide_outputs_pane_keeps_the_list_beside_the_open_file() {
    let rt = runtime(fixtures::outputs_wide, (1440., 900.));
    let (row, _) = rt.presented(REPORT).expect("the list stays");
    let (close, _) = rt.presented("outputs-back").expect("the preview shows");
    assert!(
        row[0] + row[2] <= close[0],
        "the preview sits to the right of the list"
    );
}

#[test]
fn an_agents_chip_narrows_the_list_to_its_group() {
    let mut rt = runtime(fixtures::agents, (1280., 820.));
    for key in ["agent-c1", "agent-c4", "agent-c2", "agent-task-a3"] {
        assert!(rt.presented(key).is_some(), "{key} listed");
    }
    assert!(
        top(&rt, "agent-c1") < top(&rt, "agent-c2"),
        "working agents come before finished ones"
    );

    click(&mut rt, "agents-chip-failed");
    assert!(rt.presented("agent-task-a3").is_some());
    assert!(rt.presented("agent-c1").is_none(), "working agents leave");
    // In its own chat the main agent has no lane: it would only say so.
    assert!(rt.presented("agent-t1").is_none());

    click(&mut rt, "agents-chip-all");
    assert!(rt.presented("agent-c1").is_some(), "All brings them back");
}

#[test]
fn pressing_a_lane_opens_its_drawer_in_place() {
    let mut rt = runtime(fixtures::agents, (1280., 820.));
    let before = rt.presented("agent-c2").expect("listed").0[3];
    click(&mut rt, "agent-c2-head");
    let after = rt.presented("agent-c2").expect("still listed").0[3];
    assert!(after > before, "the lane grew to hold its drawer");
    assert!(
        rt.presented("agent-reply-c2").is_some(),
        "with a line to write to the agent"
    );
    // Looking is not leaving: the conversation stays where it was.
    assert_eq!(
        rt.state.chat.as_ref().map(|c| c.thread_id.as_str()),
        Some("t1")
    );
    // One drawer at a time.
    click(&mut rt, "agent-c4-head");
    assert!(rt.presented("agent-reply-c2").is_none());
    assert!(rt.presented("agent-reply-c4").is_some());
    click(&mut rt, "agent-c4-head");
    assert!(
        rt.presented("agent-reply-c4").is_none(),
        "a second press shuts it"
    );
}

#[test]
fn every_lane_shares_one_time_axis() {
    let rt = runtime(fixtures::agents, (1280., 820.));
    let bar = |key: &str| rt.presented(key).unwrap_or_else(|| panic!("{key} drawn")).0;
    // c2 finished five minutes ago; c1 still runs: its bar ends further right.
    let (done, live) = (bar("c2-track"), bar("c1-track"));
    assert_eq!(done[0], live[0], "tracks start at the same edge");
    assert_eq!(done[2], live[2], "and are as wide as each other");
}

#[test]
fn a_wide_agents_pane_keeps_an_inspector_beside_the_lanes() {
    let mut rt = runtime(fixtures::agents_wide, (1440., 900.));
    let (lane, _) = rt.presented("agent-c1").expect("lanes listed");
    // Nobody was picked: the first working agent (the newest) is inspected.
    let (reply, _) = rt.presented("agent-reply-c4").expect("its drawer shows");
    assert!(
        reply[0] >= lane[0] + lane[2],
        "the inspector sits to the right of the lanes"
    );
    let before = lane[3];
    click(&mut rt, "agent-c2-head");
    assert!(
        rt.presented("agent-reply-c2").is_some(),
        "the pick moves it"
    );
    assert_eq!(
        rt.presented("agent-c1").expect("still listed").0[3],
        before,
        "and the lanes keep their height"
    );
}
