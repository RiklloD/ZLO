//! The first day: setting ZLO up in the garden, and what it says while
//! nothing in it can think yet.

use super::*;
use crate::onboarding::{Decision, Step, fixtures as setup};
use crate::state::Page;

/// The garden of a computer where nothing was ever done.
fn first_day(s: &mut State) {
    super::super::nova_fixtures::first_day(s, setup::connect);
}

/// Setup used to wait on the old home screen, which nobody sees first any
/// more: a newcomer got "All quiet" and an agent that could not answer.
#[test]
fn setup_stands_beside_the_garden_and_nova_says_what_each_step_is() {
    let mut rt = runtime(first_day);
    assert!(shown(&rt, "mc-setup") && !shown(&rt, "onboarding-dialog"));
    let says = |rt: &Runtime<State>| super::super::rest::words(&rt.state);
    assert!(says(&rt).starts_with("This is where your agents live."));
    // Beside it, not over it: the lantern and its words keep their room.
    let (pane, words) = (rect(&rt, "mc-pane"), rect(&rt, "mc-said"));
    assert!(words[0] + words[2] <= pane[0], "{words:?} {pane:?}");

    // The keys are setup's: nothing typed goes to a Nova who cannot answer.
    typed(&mut rt, "h");
    assert!(rt.state.mission.bar.input.text.is_empty());

    for (press, step) in [
        ("connect-continue", Step::Agents),
        ("agents-continue", Step::Memory),
    ] {
        let before = says(&rt);
        rt.click(press);
        land(&mut rt);
        assert_eq!(rt.state.onboarding.step, step);
        assert_ne!(says(&rt), before);
    }

    // The history opens over it, and it is back when that closes.
    rt.click("mc-work-toggle");
    land(&mut rt);
    assert!(shown(&rt, "mc-ledger") && !shown(&rt, "mc-setup"));
    rt.click("mc-work-toggle");
    land(&mut rt);
    assert!(shown(&rt, "mc-setup"));

    rt.click("mc-setup-close");
    land(&mut rt);
    assert_eq!(rt.state.onboarding.decision, Decision::App);
    assert!(!shown(&rt, "mc-pane"));
}

/// A small window has room for one of the two: nothing of the garden's words
/// shows round setup's edge.
#[test]
fn in_a_small_window_setup_covers_the_garden() {
    let rt = sized((700., 600.), first_day);
    let (pane, foot) = (rect(&rt, "mc-pane"), rect(&rt, "mc-setup-foot"));
    assert_eq!(pane[2], 700.);
    assert!(pane[1] + pane[3] >= 599., "{pane:?}");
    assert!(foot[1] + foot[3] <= 600.5, "{foot:?}");
}

/// One account is enough, and Nova notices it.
#[test]
fn nova_says_when_the_agents_can_think() {
    let mut rt = runtime(|s| {
        super::super::nova_fixtures::first_day(s, setup::agents);
        s.pages.providers.llm.as_mut().expect("listed").active = None;
    });
    let says = |rt: &Runtime<State>| super::super::rest::words(&rt.state);
    assert!(says(&rt).starts_with("Every planet here is an agent."));
    rt.update(|s, _| {
        let catalog = s.onboarding.agents.catalog.as_mut().expect("asked");
        catalog[0].authenticated = true;
    });
    assert!(says(&rt).starts_with("They can think now."));
}

/// Nothing was ever done with another agent here: there is nothing to pick,
/// and one button, that ends setup.
#[test]
fn a_computer_with_no_history_is_not_asked_about_it() {
    let mut rt = runtime(|s| {
        super::super::nova_fixtures::first_day(s, setup::projects_none);
    });
    let says = super::super::rest::words(&rt.state);
    assert_eq!(says, "Nothing to bring along: it starts here.");
    assert!(!shown(&rt, "projects-import"));
    rt.click("projects-skip");
    land(&mut rt);
    assert_eq!(rt.state.onboarding.decision, Decision::App);
}

/// In Classic it is the card it always was.
#[test]
fn classic_keeps_its_own_card() {
    let mut rt = runtime(first_day);
    rt.update(|s, _| s.page = Page::Chat);
    land(&mut rt);
    assert!(shown(&rt, "onboarding-dialog") && !shown(&rt, "mc-setup"));
}

/// Setup put off, and nothing signed in: the garden says that, not that all
/// is well, and shows the way.
#[test]
fn a_garden_where_nothing_can_think_says_so() {
    let mut rt = runtime(|s| {
        first_day(s);
        s.onboarding.decision = Decision::App;
        s.onboarding.agents.catalog = Some(Vec::new());
        s.pages.providers.llm.as_mut().expect("listed").active = None;
    });
    let says = |rt: &Runtime<State>| super::super::rest::words(&rt.state);
    assert_eq!(says(&rt), "Your agents have nothing to think with yet.");
    rt.click("mc-nova-connect");
    assert_eq!(rt.state.page, Page::Providers);

    let mut rt = runtime(|s| {
        first_day(s);
        s.onboarding.decision = Decision::App;
        s.onboarding.agents.catalog = Some(Vec::new());
    });
    land(&mut rt);
    assert_eq!(says(&rt), "All set. Ask Nova for the first thing.");
    rt.click("mc-nova-write");
    land(&mut rt);
    assert!(rt.state.mission.bar.input.focused);
}
