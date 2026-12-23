//! The virtual inbox in the real view: only mounted rows exist, and a
//! resorted row glides to its new place instead of jumping.

use rune::{App, AppSpec, Env, Runtime};
use zlo_client::inbox::InboxState;

use crate::state::State;

fn no_init() -> State {
    unreachable!("tests build the state themselves")
}

fn runtime(fill: fn(&mut State)) -> Runtime<State> {
    let app = App::new(AppSpec::new(
        "ZLO test",
        (1280., 820.),
        no_init,
        crate::view,
    ));
    let mut s = State::new(crate::jobs::Rt::new(app.handle()));
    fill(&mut s);
    let mut rt = Runtime::new(s, crate::view, (1280., 820.), Env::new(true, 1.));
    rt.frame(0.);
    rt
}

/// The drawn top of the element keyed `key`.
fn top(rt: &Runtime<State>, key: &str) -> Option<f32> {
    rt.elements()
        .into_iter()
        .find(|e| !e.exiting && e.key.as_deref() == Some(key))
        .map(|e| e.rect[1])
}

#[test]
fn a_long_history_builds_only_the_rows_on_screen() {
    let mut rt = runtime(crate::workspace::fixtures::fixture_inbox_long);
    rt.frame(1. / 60.);
    let built = rt
        .elements()
        .into_iter()
        .filter(|e| {
            e.key
                .as_deref()
                // The cards themselves, not their keyed parts.
                .is_some_and(|k| k.starts_with("row-this-mac:t-long") || k.starts_with("slim-row-"))
        })
        .count();
    assert!(built > 0, "rows show");
    assert!(built < 100, "1,000 threads, {built} rows built");
}

#[test]
fn a_pinned_row_glides_to_the_top() {
    let mut rt = runtime(crate::workspace::fixtures::fixture_shell);
    rt.frame(1. / 60.);
    let from = top(&rt, "row-this-mac:t-plain").expect("the row shows");
    rt.update(|s, _| {
        let rows = &mut s.workspace.inbox.list.rows;
        if let Some(r) = rows.iter_mut().find(|r| r.thread_id == "t-plain") {
            r.state = InboxState::Pinned;
        }
    });
    let mut seen = Vec::new();
    for _ in 0..60 {
        rt.frame(1. / 60.);
        seen.extend(top(&rt, "row-this-mac:t-plain"));
    }
    let to = *seen.last().expect("still shown");
    assert!(to < from, "pinned rows sit on top: {from} → {to}");
    let between = seen
        .iter()
        .filter(|y| **y < from - 1. && **y > to + 1.)
        .count();
    assert!(between >= 3, "it glides through {between} frames: {seen:?}");
}

#[test]
fn a_short_list_seats_its_shelves_at_the_bottom() {
    let mut rt = runtime(crate::workspace::fixtures::fixture_inbox_short);
    for _ in 0..10 {
        rt.frame(1. / 60.);
    }
    let card = top(&rt, "row-this-mac:t-short-2").expect("the last card shows");
    let fold = top(&rt, "fold-settled").expect("the Settled fold shows");
    let footer = top(&rt, "sidebar-footer").expect("the footer shows");
    assert!(
        fold - card > 300.,
        "the fold leaves the cards: {card} → {fold}"
    );
    assert!(
        (footer - fold - 36.).abs() < 16.,
        "and sits on the footer: fold {fold}, footer {footer}"
    );
}

/// A working row shows only the pulsing dots: a "Working 2m 33s" label
/// crowded the profile name, and the row already sits on the Working shelf.
#[test]
fn a_working_row_shows_dots_not_a_label() {
    let mut rt = runtime(crate::workspace::fixtures::fixture_inbox_statuses);
    rt.frame(1. / 60.);
    let widths: Vec<f32> = rt
        .elements()
        .into_iter()
        .filter(|e| {
            !e.exiting
                && e.key
                    .as_deref()
                    .is_some_and(|k| k.starts_with("status-") && k.ends_with("Some(Working)"))
        })
        .map(|e| e.rect[2])
        .collect();
    assert!(!widths.is_empty(), "the working row's status shows");
    for w in widths {
        assert!(w < 24., "three dots, no label: {w}px wide");
    }
}

fn first_thread(rt: &mut Runtime<State>, state: InboxState) {
    rt.update(move |s, tx| {
        tx.animated();
        let rows = &mut s.workspace.inbox.list.rows;
        if let Some(r) = rows.iter_mut().find(|r| r.thread_id == "t-long-0") {
            r.state = state;
        }
    });
    for _ in 0..40 {
        rt.frame(1. / 60.);
    }
}

/// Answering the first thread sends it to the Working shelf at the bottom
/// and back a second later: the list must not go down there after it.
#[test]
fn a_list_at_its_top_stays_there_when_the_first_thread_leaves_and_returns() {
    let mut rt = runtime(crate::workspace::fixtures::fixture_inbox_long);
    rt.frame(1. / 60.);
    let at = |rt: &Runtime<State>| rt.scroll_offset_f64(super::SCROLL).map(|o| o.1);
    let shows = |rt: &Runtime<State>| top(rt, "row-this-mac:t-long-0").is_some();
    assert_eq!(at(&rt), Some(0.));
    first_thread(&mut rt, InboxState::Working);
    assert_eq!(at(&rt), Some(0.));
    first_thread(&mut rt, InboxState::Inbox);
    assert_eq!(at(&rt), Some(0.));
    assert!(shows(&rt), "it is back where it was");

    // Further down, what is being read stays under the eyes.
    rt.update(|_, tx| tx.scroll_to_instant(super::SCROLL, 0., 500.));
    rt.frame(1. / 60.);
    let read = top(&rt, "row-this-mac:t-long-6");
    assert!(read.is_some());
    first_thread(&mut rt, InboxState::Working);
    assert_eq!(top(&rt, "row-this-mac:t-long-6"), read);
}
