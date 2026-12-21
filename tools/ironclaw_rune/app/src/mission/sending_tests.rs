//! What the person sends goes where they meant it, once, and only when they
//! meant it: Nova's first words, an answer whose question goes away, keys
//! for a question that is not in view, and work on other computers.

use rune::{App, AppSpec, Env, Key, KeyEvent, Mods, Runtime};
use zlo_client::mission::{AttentionItem, AttentionKind, MissionMap};

use super::live::{self, Request};
use super::model::NodeId;
use super::{asking, bar, fixtures, nova_fixtures, talk};
use crate::state::State;

const SIZE: (f32, f32) = (1280., 820.);

fn runtime(fill: impl FnOnce(&mut State)) -> Runtime<State> {
    let init = || -> State { unreachable!("tests build the state themselves") };
    let app = App::new(AppSpec::new("ZLO test", SIZE, init, crate::view))
        .on_key_capture(super::on_key_capture);
    let mut s = State::new(crate::jobs::Rt::new(app.handle()));
    fill(&mut s);
    let mut rt = app
        .init(move || s)
        .headless_runtime(SIZE, Env::new(true, 1.));
    rt.poll = Some(crate::poll);
    rt.on_key = Some(crate::on_key);
    rt.frame(0.);
    rt.frame(1. / 60.);
    rt
}

fn key(rt: &mut Runtime<State>, key: Key) {
    rt.key(KeyEvent {
        key,
        mods: Mods::default(),
    });
    rt.frame(1. / 60.);
}

fn say(rt: &mut Runtime<State>, words: &str) {
    rt.update(|s, _| {
        bar::focus(s, "");
        s.mission.bar.input.replace_text(words);
    });
    rt.update(bar::submit);
}

fn sent(rt: &Runtime<State>) -> &[Request] {
    &rt.state.mission.live.sent
}

/// The calm day with only `items` waiting.
fn only(items: Vec<AttentionItem>) -> MissionMap {
    let mut map = nova_fixtures::calm();
    map.attention = items;
    map
}

/// A question that is answered from the garden, in words too.
fn question() -> AttentionItem {
    let mut item = fixtures::day().attention.remove(0);
    assert_eq!(item.kind, AttentionKind::Question);
    item.run_id = Some("run".into());
    item
}

fn check(recommended: bool) -> AttentionItem {
    let mut item = question();
    item.kind = AttentionKind::CheckFailed;
    item.source_ref = "goal:zlo-build:3".into();
    item.choices.truncate(1);
    item.choices[0].id = "retry_check".into();
    item.choices[0].recommended = recommended;
    item
}

#[test]
fn a_check_nobody_allowed_yet_is_not_one_digit_away() {
    for (recommended, runs) in [(true, true), (false, false)] {
        let mut rt = runtime(|s| fixtures::scene(s, only(vec![check(recommended)])));
        assert!(asking::asking(&rt.state));
        key(&mut rt, Key::Text("1".into()));
        let ran = matches!(sent(&rt), [Request::RunGoalCheck { .. }]);
        assert_eq!(ran, runs, "recommended: {recommended}");
    }
}

#[test]
fn novas_thread_is_asked_for_once_and_takes_each_word_once() {
    let mut rt = runtime(nova_fixtures::rest);
    rt.update(talk::open);
    say(&mut rt, "One");
    say(&mut rt, "Two");
    assert_eq!(sent(&rt), [Request::NovaThread]);
    rt.update(|s, tx| talk::arrived(s, "nova".into(), tx));
    assert_eq!(
        sent(&rt)[1..],
        [Request::NovaMessage("One\n\nTwo".into())],
        "both, in order, once"
    );
    assert!(rt.state.mission.talk.waiting.is_none());
}

#[test]
fn words_for_nova_go_even_with_a_sheet_open_and_wait_again_when_refused() {
    let mut rt = runtime(nova_fixtures::rest);
    say(&mut rt, "One");
    let profiles = rt.state.mission.store.map.profiles.iter();
    let project = profiles.flat_map(|p| &p.projects).next();
    let id = NodeId::Project(project.expect("a project").project_id.clone());
    rt.update(|s, tx| super::open_node(s, &id, tx));
    assert!(
        rt.state.mission.sheet.is_some(),
        "a task was opened meanwhile"
    );
    rt.update(|s, tx| talk::arrived(s, "nova".into(), tx));
    assert_eq!(sent(&rt).last(), Some(&Request::NovaMessage("One".into())));
    rt.update(|s, tx| talk::unsaid(s, "One".into(), "No.".into(), tx));
    assert_eq!(rt.state.mission.talk.waiting.as_deref(), Some("One"));
}

#[test]
fn an_answer_whose_question_went_away_goes_nowhere_and_is_kept() {
    let mut rt = runtime(|s| {
        fixtures::scene(s, only(vec![question()]));
        super::focus_profile(s, "zlo");
    });
    let id = question().source_ref;
    rt.update(|s, tx| asking::write(s, &id, tx));
    rt.update(|s, _| s.mission.bar.input.replace_text("Ship it on Friday"));
    // Answered on another screen, in the middle of a word.
    rt.update(|s, _| super::set_map(s, only(Vec::new())));
    key(&mut rt, Key::Enter);
    assert_eq!(sent(&rt), [], "no project starts from it");
    assert!(rt.state.mission.toast.is_some(), "Nova says what happened");
    assert_eq!(rt.state.mission.bar.input.text, "Ship it on Friday");
    assert!(!rt.state.mission.bar.input.focused);
}

#[test]
fn turning_to_nova_puts_the_answer_away() {
    let mut rt = runtime(|s| fixtures::scene(s, only(vec![question()])));
    let id = question().source_ref;
    rt.update(|s, tx| asking::write(s, &id, tx));
    rt.update(talk::open);
    say(&mut rt, "What is left?");
    assert!(
        !sent(&rt)
            .iter()
            .any(|r| matches!(r, Request::AnswerQuestion { .. })),
        "words to Nova are no answer: {:?}",
        sent(&rt)
    );
}

#[test]
fn the_question_being_answered_stays_up_when_a_nearer_one_comes() {
    let mut rt = runtime(|s| fixtures::scene(s, only(vec![question()])));
    let id = question().source_ref;
    rt.update(|s, tx| asking::write(s, &id, tx));
    let mut urgent = question();
    urgent.source_ref = "ask-now".into();
    urgent.nudged_at = Some(1);
    rt.update(|s, _| super::set_map(s, only(vec![question(), urgent])));
    rt.frame(1.);
    let up = |id: &str| {
        let key = format!("mc-ask-from-{id}");
        rt.elements().iter().any(|e| e.key.as_deref() == Some(&key))
    };
    assert!(up(&id) && !up("ask-now"));
}

#[test]
fn enter_answers_only_a_question_in_view() {
    let mut rt = runtime(|s| fixtures::scene(s, only(vec![question()])));
    let id = question().source_ref;
    // Walked to, then left for a planet the question is not on.
    rt.update(|s, _| {
        s.mission.walked = Some(id.clone());
        super::focus_profile(s, "homelab");
    });
    assert!(!asking::asking(&rt.state));
    key(&mut rt, Key::Enter);
    assert_eq!(sent(&rt), []);
    // In view it is the one `Enter` answers, unless the cursor moved on.
    rt.update(|s, _| super::overview(s));
    rt.update(|s, tx| {
        super::index::walk(s, true, tx);
    });
    key(&mut rt, Key::Enter);
    assert_eq!(sent(&rt), [], "the cursor has it");
    rt.update(|s, _| {
        super::overview(s);
        s.mission.walked = Some(id.clone());
    });
    key(&mut rt, Key::Enter);
    assert!(matches!(sent(&rt), [Request::AnswerQuestion { .. }]));
}

#[test]
fn a_restarted_gateways_map_is_taken_though_it_counts_from_one() {
    let mut rt = runtime(|s| fixtures::scene(s, MissionMap::default()));
    let mut old = fixtures::day();
    old.revision = 900;
    let mut new = nova_fixtures::calm();
    new.revision = 1;
    new.attention.clear();
    rt.update(|s, _| live::take(s, None, "Mac", true, old));
    assert!(!rt.state.mission.store.map.attention.is_empty());
    rt.update(|s, _| live::take(s, None, "Mac", true, new));
    assert!(rt.state.mission.store.map.attention.is_empty());
}

#[test]
fn what_a_linked_computer_asks_is_answered_there() {
    let mut rt = runtime(|s| fixtures::scene(s, MissionMap::default()));
    // A helper two levels down, which the map does not list, asks; and a key
    // is wanted. Both on the other computer.
    let mut asks = question();
    asks.thread_id = "a-helper".into();
    let mut wants = question();
    wants.kind = AttentionKind::Secret;
    wants.source_ref = "key-1".into();
    let theirs = only(vec![asks, wants]);
    let mut ours = fixtures::day();
    ours.attention.clear();
    ours.profiles.clear();
    rt.update(|s, _| {
        live::take(s, None, "Mac", true, ours);
        live::take(s, Some("box".into()), "Fedora", true, theirs);
    });
    let s = &rt.state;
    let there = Some("box".to_string());
    assert_eq!(
        live::asked_of(
            s,
            &Request::AnswerQuestion {
                thread_id: "a-helper".into(),
                run_id: "run".into(),
                call_id: question().source_ref,
                field_id: "q1".into(),
                value: ironclaw_host_api::agent_plan::QuestionValue::Text("Yes".into()),
            }
        ),
        there
    );
    let decline = Request::DeclineAgentAsk {
        request_id: "key-1".into(),
    };
    assert_eq!(live::asked_of(s, &decline), there);
}
