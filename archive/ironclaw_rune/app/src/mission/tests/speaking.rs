//! The person's words: whom they reach, what stands in the garden for them,
//! and what `Esc` and Backspace do to a draft.

use rune::Key;
use zlo_client::mission::{MapProjectState, MissionOrigin};

use super::super::bar::{self, Address};
use super::super::live::Request;
use super::*;

fn write(rt: &mut Runtime<State>, words: &'static str) {
    typed(rt, "/");
    rt.update(move |s, _| s.mission.bar.input.replace_text(words));
    rt.frame(TICK);
    key(rt, Key::Enter);
}

/// Nova's thread is there: what was said to it goes.
fn nova_answers(rt: &mut Runtime<State>) {
    assert_eq!(sent(rt).last(), Some(&Request::NovaThread));
    rt.update(|s, tx| super::super::talk::arrived(s, "nova".into(), tx));
}

#[test]
fn words_at_a_planet_start_a_project_there_and_its_moon_stands_in() {
    let mut rt = runtime(|s| {
        calm(s);
        super::super::focus_profile(s, "thesis");
    });
    write(&mut rt, "Outline chapter 4\nwith three parts");
    land(&mut rt);
    let Some(Request::Start { start, .. }) = sent(&rt).last() else {
        panic!("no start was sent: {:?}", sent(&rt));
    };
    assert_eq!(start.profile_id, "thesis");
    assert_eq!(start.prompt, "Outline chapter 4\nwith three parts");
    assert_eq!(start.origin, MissionOrigin::Person);
    assert_eq!(focus(&rt), None, "a send returns to the overview");
    let sky = &rt.state.mission.sky;
    let moons = &sky.planet("thesis").expect("thesis").moons;
    let new = moons
        .iter()
        .find_map(|m| {
            let project = rt.state.mission.store.project(&m.project_id)?;
            (project.state == MapProjectState::Planning).then_some(project)
        })
        .expect("a planning moon until the gateway lists the real one");
    assert_eq!(new.title, "Outline chapter 4");
    // It has no thread yet: a press on it opens nothing.
    let id = project(&new.project_id);
    rt.update(move |s, tx| super::super::open_node(s, &id, tx));
    assert!(rt.state.mission.sheet.is_none());
}

#[test]
fn an_at_name_wins_over_the_open_sheet_until_backspace_lets_it_go() {
    let mut rt = runtime(calm);
    rt.update(|s, tx| super::super::open_node(s, &task("res-backtest"), tx));
    land(&mut rt);
    let name = |rt: &mut Runtime<State>| {
        for part in ["@", "z", "l", "o", " "] {
            typed(rt, part);
        }
    };
    name(&mut rt);
    let zlo = Address::Profile {
        id: "zlo".into(),
        name: "ZLO".into(),
    };
    assert_eq!(bar::address(&rt.state), zlo);
    assert_eq!(
        rt.state.mission.bar.input.text, "",
        "taken out of the field"
    );
    key(&mut rt, Key::Backspace);
    assert!(matches!(bar::address(&rt.state), Address::Task { .. }));

    name(&mut rt);
    rt.update(|s, _| s.mission.bar.input.replace_text("Ship polish"));
    key(&mut rt, Key::Enter);
    let Some(Request::Start { start, .. }) = sent(&rt).last() else {
        panic!("no project was started: {:?}", sent(&rt));
    };
    assert_eq!(
        (start.profile_id.as_str(), start.prompt.as_str()),
        ("zlo", "Ship polish")
    );
    let messaged = |r: &Request| matches!(r, Request::Message { .. });
    assert!(!sent(&rt).iter().any(messaged), "nothing to the open task");
}

#[test]
fn at_offers_the_profiles_and_a_press_picks_one() {
    let mut rt = runtime(calm);
    typed(&mut rt, "@");
    assert!(shown(&rt, "mc-pick-zlo") && shown(&rt, "mc-pick-club"));
    typed(&mut rt, "t");
    typed(&mut rt, "h");
    assert!(!shown(&rt, "mc-pick-zlo"));
    rt.click("mc-pick-thesis");
    rt.frame(TICK);
    assert_eq!(rt.state.mission.bar.picked.as_deref(), Some("thesis"));
    assert!(
        rt.state.mission.bar.input.focused,
        "the keys stay in the field"
    );
    // Back, with nothing written: the pick goes with it.
    rt.click("mc-nova-dismiss");
    rt.frame(TICK);
    assert!(rt.state.mission.bar.picked.is_none());
    assert_eq!(bar::address(&rt.state), Address::Nova);
}

#[test]
fn typing_starts_a_message_and_escape_puts_it_by_without_losing_it() {
    let mut rt = runtime(calm);
    typed(&mut rt, "S");
    assert_eq!(rt.state.mission.bar.input.text, "S");
    assert!(shown(&rt, "mc-bar-input"));
    key(&mut rt, Key::Escape);
    rt.frame(TICK);
    assert!(!rt.state.mission.bar.commanding(), "Nova speaks again");
    assert!(!shown(&rt, "mc-bar-input"));
    // The words are still there when the person comes back to them.
    typed(&mut rt, "/");
    assert_eq!(rt.state.mission.bar.input.text, "S");
    rt.click("mc-bar-submit");
    nova_answers(&mut rt);
    let nova = Request::NovaMessage("S".into());
    assert_eq!(sent(&rt).last(), Some(&nova));
}

#[test]
fn the_quick_composer_sends_to_whom_the_page_is_addressed() {
    let mut rt = runtime(|s| {
        calm(s);
        super::super::focus_profile(s, "club");
    });
    rt.update(|s, _| super::super::quick_send(s, "Book the room".into()));
    let Some(Request::Start { start, .. }) = sent(&rt).last() else {
        panic!("no start was sent: {:?}", sent(&rt));
    };
    assert_eq!(start.profile_id, "club");
    rt.update(|s, _| super::super::quick_send(s, "What is left?".into()));
    nova_answers(&mut rt);
    let nova = Request::NovaMessage("What is left?".into());
    assert_eq!(sent(&rt).last(), Some(&nova));
    // Words half written in the bar are not lost to it.
    typed(&mut rt, "D");
    rt.update(|s, _| super::super::quick_send(s, "And this?".into()));
    assert_eq!(rt.state.mission.bar.input.text, "D");
}

/// The page hosts Nova's thread as its chat. Classic never showed it as one
/// more "New conversation".
#[test]
fn classic_does_not_take_novas_thread_for_a_chat() {
    let mut rt = runtime(calm);
    write(&mut rt, "What is waiting on me?");
    nova_answers(&mut rt);
    let hosted = |s: &State| s.chat.as_ref().map(|c| c.thread_id.clone());
    assert_eq!(hosted(&rt.state).as_deref(), Some("nova"));
    rt.update(|s, _| super::super::classic(s));
    assert_ne!(hosted(&rt.state).as_deref(), Some("nova"));
    assert_ne!(rt.state.page, crate::state::Page::Mission);
}

/// One place to write at a time: a sheet has its own line, and coming back
/// to the conversation the words begun there are still on its line.
#[test]
fn a_sheet_opened_from_the_conversation_is_the_only_place_to_write() {
    let mut rt = runtime(calm);
    typed(&mut rt, "/");
    typed(&mut rt, "And then");
    assert!(rt.state.mission.bar.input.focused);
    rt.update(|s, tx| super::super::open_node(s, &project("club-sponsors"), tx));
    land(&mut rt);
    assert!(rt.state.mission.sheet.is_some());
    assert!(!rt.state.mission.bar.input.focused);
    assert!(
        !shown(&rt, "mc-bar-input"),
        "no second line under the sheet"
    );
    key(&mut rt, Key::Escape);
    land(&mut rt);
    assert_eq!(rt.state.mission.bar.input.text, "And then");
}
