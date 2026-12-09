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

const REPORT: &str = "output-card-/workspace/launch_report.md";
const TABLE: &str = "output-card-/workspace/cohort_export.csv";

#[test]
fn the_shelf_leads_with_the_latest_turn_and_stages_a_card_in_place() {
    let mut rt = runtime(fixtures::outputs_narrow, (1280., 1400.));
    assert!(
        top(&rt, REPORT) < top(&rt, TABLE),
        "what the latest turn made comes first"
    );
    assert!(
        top(&rt, "outputs-turn-m3") < top(&rt, REPORT)
            && top(&rt, REPORT) < top(&rt, "outputs-turn-m2"),
        "each card sits under the prompt that made it"
    );

    click(&mut rt, REPORT);
    assert!(
        rt.presented("outputs-back").is_some(),
        "the stage took the shelf's place"
    );
    assert!(rt.presented(TABLE).is_none(), "the shelf left");
    assert!(rt.presented("outputs-ask").is_some());
    assert!(
        rt.presented("outputs-next").is_some(),
        "more cards follow: the stage steps to them"
    );

    click(&mut rt, "outputs-back");
    assert!(rt.presented(REPORT).is_some(), "Back returns to the shelf");
}

#[test]
fn a_turns_working_files_unfold_under_its_cards() {
    let mut rt = runtime(fixtures::outputs_narrow, (1280., 1400.));
    let row = "output-/workspace/reports/q3_summary.md";
    assert!(rt.presented(row).is_none(), "never named: folded away");
    click(&mut rt, "outputs-working-m2");
    assert!(rt.presented(row).is_some());
    click(&mut rt, "outputs-working-m2");
    assert!(rt.presented(row).is_none());
}

#[test]
fn a_lens_keeps_one_kind_of_file() {
    let mut rt = runtime(fixtures::outputs_narrow, (1280., 1400.));
    click(&mut rt, "outputs-lens-image");
    assert!(
        rt.presented("output-card-/workspace/signups_by_week.png")
            .is_some()
    );
    assert!(rt.presented(REPORT).is_none());
    click(&mut rt, "outputs-lens-all");
    assert!(rt.presented(REPORT).is_some());
}

#[test]
fn a_narrow_outputs_pane_keeps_every_card_inside_it() {
    let rt = runtime(fixtures::outputs_narrow, (1100., 1400.));
    let (pane, _) = rt.presented("side-work-pane").expect("pane drawn");
    let right = pane[0] + pane[2];
    for key in [REPORT, TABLE, "outputs-lens-strip", "outputs-turn-m3"] {
        let (card, _) = rt.presented(key).expect("drawn");
        assert!(
            card[0] >= pane[0] && card[0] + card[2] <= right + 0.5,
            "{key} spills out of the pane: {card:?} in {pane:?}"
        );
    }
}

#[test]
fn a_wide_outputs_pane_stages_the_latest_file_beside_the_shelf() {
    let mut rt = runtime(fixtures::outputs_wide, (1440., 900.));
    let (card, _) = rt.presented(REPORT).expect("the shelf shows");
    let (ask, _) = rt
        .presented("outputs-ask")
        .expect("the stage shows the lead");
    assert!(
        card[0] + card[2] <= ask[0],
        "the stage sits to the right of the shelf"
    );
    assert!(
        rt.presented("outputs-back").is_none(),
        "nothing was picked: there is nothing to close"
    );
    // The files' tree is one switch away, and keeps the stage.
    click(&mut rt, "outputs-mode-seg-1");
    assert!(rt.presented("output-/workspace/launch_report.md").is_some());
    assert!(rt.presented("outputs-ask").is_some());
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
    // Nobody was picked: the first working agent (the newest) is inspected,
    // with a way to write to it but no half-open message.
    let (write, _) = rt.presented("agent-write-c4").expect("its drawer shows");
    assert!(
        write[0] >= lane[0] + lane[2],
        "the inspector sits to the right of the lanes"
    );
    assert!(rt.presented("agent-reply-c4").is_none());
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

#[test]
fn a_rewritten_file_shows_what_changed_on_request() {
    let mut rt = runtime(fixtures::outputs_diff, (1440., 900.));
    // The fixture opens on the changes: an added line is marked.
    assert!(rt.presented("outputs-changes").is_some());
    let marked = |rt: &Runtime<State>| rt.presented("line-2").is_some();
    assert!(marked(&rt), "the changed lines show");
    click(&mut rt, "outputs-changes");
    assert!(!marked(&rt), "a second press shows the file again");
    // The prompt that made it is one press away.
    assert!(rt.presented("outputs-staged-turn").is_some());
}

#[test]
fn a_table_file_opens_as_a_table() {
    let rt = runtime(fixtures::outputs_table, (1440., 900.));
    // Its columns are the header's, left to right.
    let column = |ix: usize| rt.presented(&ix.to_string()).expect("a header cell").0;
    assert!(column(0)[0] < column(1)[0] && column(1)[0] < column(4)[0]);
    // And every row of the file has its line under them.
    let (rows, _) = rt.presented("rows").expect("the rows");
    assert!(
        rows[3] >= 8. * 20.,
        "eight rows take eight lines' room: {rows:?}"
    );
    assert!(rows[1] >= column(0)[1] + column(0)[3] - 0.5);
}
