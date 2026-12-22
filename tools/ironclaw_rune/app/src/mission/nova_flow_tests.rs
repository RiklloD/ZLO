//! Nova, driven through `rune::Runtime` with the app's real view, poll and
//! keys: the conversation in and out, the names in its answers, asking and
//! being answered, the writing line, the resting sentence, and refusals.

use ironclaw_host_api::agent_plan::QuestionValue;
use ironclaw_host_api::failure::summary::reborn_failure_summary_for_category;
use rune::{App, AppSpec, Env, Key, KeyEvent, Mods, Runtime, Tx};
use zlo_client::ClientError;
use zlo_client::mission::{AttentionItem, AttentionKind, MapProjectState, MissionMap};

use super::live::{Decision, Request};
use super::model::NodeId;
use super::{Toast, asking, bar, fixtures, nova, nova_fixtures, optics, phrase, queue, rest, talk};
use crate::state::State;

const SIZE: (f32, f32) = (1280., 820.);

fn no_init() -> State {
    unreachable!("tests build the state themselves")
}

fn runtime(fill: fn(&mut State)) -> Runtime<State> {
    // The real capture hook: without it Rune blurs the field on Escape
    // before the page hears the key.
    let app = App::new(AppSpec::new("ZLO test", SIZE, no_init, crate::view))
        .on_key_capture(super::on_key_capture);
    let mut s = State::new(crate::jobs::Rt::new(app.handle()));
    fill(&mut s);
    let mut rt = app
        .init(move || s)
        .headless_runtime(SIZE, Env::new(true, 1.));
    rt.poll = Some(crate::poll);
    rt.on_key = Some(crate::on_key);
    rt.frame(0.);
    run(&mut rt, 1.);
    rt
}

fn run(rt: &mut Runtime<State>, seconds: f32) {
    for _ in 0..(seconds * 60.) as usize {
        rt.frame(1. / 60.);
    }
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

fn shown(rt: &Runtime<State>, key: &str) -> bool {
    rt.elements()
        .iter()
        .any(|e| e.key.as_deref() == Some(key) && !e.exiting)
}

/// Whether the page has these words on it.
fn reads(rt: &Runtime<State>, words: &str) -> bool {
    let has = |e: &rune::ElementInfo| e.text.as_deref() == Some(words) && !e.exiting;
    rt.elements().iter().any(has)
}

/// Where the element with this key stands, on the page.
fn place(rt: &Runtime<State>, key: &str) -> [f32; 4] {
    rt.elements()
        .iter()
        .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
        .map(|e| e.rect)
        .unwrap_or_else(|| panic!("{key} is not on the page"))
}

fn sent(rt: &Runtime<State>) -> &[Request] {
    &rt.state.mission.live.sent
}

fn write(rt: &mut Runtime<State>, words: &str) {
    rt.update(|s, _| s.mission.bar.input.replace_text(words));
    rt.frame(1. / 60.);
}

/// The day with only `item` waiting.
fn only(item: AttentionItem) -> MissionMap {
    let mut map = nova_fixtures::calm();
    map.attention = vec![item];
    map
}

/// A question of the fixture day that can be answered from the garden.
fn question() -> AttentionItem {
    let mut item = fixtures::day().attention.remove(0);
    assert_eq!(item.kind, AttentionKind::Question);
    item.run_id = Some("run".into());
    item
}

fn approval() -> AttentionItem {
    let item = fixtures::day_busy()
        .attention
        .into_iter()
        .find(|a| a.kind == AttentionKind::CliApproval);
    item.expect("the busy day has approvals")
}

// ---- The conversation -------------------------------------------------------

#[test]
fn slash_opens_the_conversation_and_escape_or_the_sand_closes_it() {
    let mut rt = runtime(nova_fixtures::rest);
    assert!(!shown(&rt, "mc-bar-input"));
    typed(&mut rt, "/");
    run(&mut rt, 1.);
    assert!(talk::showing(&rt.state));
    assert!(rt.state.mission.bar.input.focused);
    assert!(shown(&rt, "mc-bar-input"));
    assert_eq!(sent(&rt), [Request::NovaThread], "its thread is made once");
    key(&mut rt, Key::Escape);
    run(&mut rt, 1.);
    assert!(!talk::showing(&rt.state));
    assert!(!shown(&rt, "mc-bar-input"));

    let mut rt = runtime(nova_fixtures::talk);
    assert!(shown(&rt, "mc-talk"));
    rt.update(|s, _| {
        super::back(s, &mut rune::Tx::default());
    });
    run(&mut rt, 1.);
    assert!(!shown(&rt, "mc-talk"), "a press on the sand closes it");
}

#[test]
fn the_writing_line_stands_in_one_place_whatever_is_above_it() {
    let line = |fill: fn(&mut State)| {
        let rt = runtime(fill);
        place(&rt, "mc-bar-field")
    };
    let (alone, talking) = (line(nova_fixtures::talk_first), line(nova_fixtures::talk));
    let (busy, asked) = (line(nova_fixtures::talk_busy), line(nova_fixtures::listen));
    for (other, what) in [
        (talking, "talking"),
        (busy, "busy"),
        (asked, "to a profile"),
    ] {
        for i in 0..4 {
            assert!(
                (alone[i] - other[i]).abs() < 0.5,
                "{what}: {alone:?} against {other:?}"
            );
        }
    }
}

#[test]
fn words_to_nova_open_the_conversation_and_wait_there() {
    let mut rt = runtime(nova_fixtures::rest);
    typed(&mut rt, "W");
    assert!(
        !talk::showing(&rt.state),
        "typing is not yet a conversation"
    );
    write(&mut rt, "What happened today?");
    rt.update(bar::submit);
    run(&mut rt, 1.);
    assert_eq!(sent(&rt), [Request::NovaThread], "its thread comes first");
    assert!(talk::showing(&rt.state));
    assert!(rt.state.mission.bar.input.focused, "ready for more");
    assert_eq!(
        talk::probe::read(&rt.state),
        ["said: What happened today?", "busy: Thinking"]
    );
}

/// With no AI account that can answer, Nova says so in one sentence made
/// for people, and offers the way to the accounts. "Try again" asks the
/// same words once more, and the old failure then offers nothing.
#[test]
fn an_answer_no_account_could_give_leads_to_the_accounts() {
    // Even a run that could go on asks anew: it would go on with the account
    // that is signed out.
    for retryable in [false, true] {
        let fill: fn(&mut State) = if retryable {
            |s| nova_fixtures::no_account(s, true)
        } else {
            nova_fixtures::talk_no_account
        };
        let mut rt = runtime(fill);
        run(&mut rt, 0.5);
        let read = talk::probe::read(&rt.state);
        let why = "failed: I can't answer yet: no AI account that works for me is signed in on \
                   this computer.";
        assert_eq!(read.last().map(String::as_str), Some(why));
        rt.click("mc-talk-again");
        assert_eq!(
            sent(&rt).last(),
            Some(&Request::NovaMessage(
                "What is waiting on me right now?".into()
            ))
        );
    }

    let mut rt = runtime(nova_fixtures::talk_no_account);
    run(&mut rt, 0.5);
    rt.click("mc-talk-accounts");
    assert_eq!(rt.state.page, crate::state::Page::Providers);
}

/// Work that stopped for want of an account leads to the accounts too, in
/// the sentences the gateway says it with.
#[test]
fn work_no_account_could_do_leads_to_the_accounts() {
    let with = |why: &str| {
        let mut map = nova_fixtures::stopped();
        map.attention.truncate(1);
        map.attention[0].why = Some(why.into());
        let mut rt = runtime(nova_fixtures::rest);
        rt.update(|s, _| fixtures::scene(s, map));
        rt
    };
    let labels = |rt: &Runtime<State>| -> Vec<String> {
        let all = queue::answers(&rt.state, &rt.state.mission.store.map.attention);
        all.into_iter().map(|a| a.label).collect()
    };
    for category in ["model_not_configured", "model_credentials_unavailable"] {
        let mut rt = with(reborn_failure_summary_for_category(Some(category)));
        assert_eq!(labels(&rt), ["Retry", "Open Providers", "Inspect"]);
        run(&mut rt, 0.5);
        let id = rt.state.mission.store.map.attention[0].source_ref.clone();
        rt.click(&format!("mc-q-{id}-open_providers"));
        assert_eq!(rt.state.page, crate::state::Page::Providers);
        assert_eq!(sent(&rt), [], "it still waits to be tried again");
    }
    let rt = with("The disk is full.");
    assert_eq!(labels(&rt), ["Retry", "Inspect"]);
    // "Add some, or choose another model" only offered to try again.
    let credit = reborn_failure_summary_for_category(Some("model_credits_exhausted"));
    let mut rt = with(credit);
    assert_eq!(labels(&rt), ["Retry", "Another model", "Inspect"]);
    run(&mut rt, 0.5);
    let item = rt.state.mission.store.map.attention[0].clone();
    rt.click(&format!("mc-q-{}-another_model", item.source_ref));
    assert_eq!(rt.state.page, crate::state::Page::Chat);
    assert_eq!(rt.state.mission.picking.as_deref(), Some(&*item.thread_id));
}

#[test]
fn nova_out_of_reach_says_so_in_plain_words_and_keeps_them() {
    let mut rt = runtime(nova_fixtures::rest);
    write(&mut rt, "What happened today?");
    rt.update(|s, _| bar::focus(s, ""));
    rt.update(bar::submit);
    let e = ClientError::Api {
        status: 400,
        message: "Missing field (client_action_id)".into(),
        body: Box::default(),
    };
    rt.update(|s, tx| talk::unreachable(s, phrase::refusal(&e), tx));
    run(&mut rt, 1.);
    assert_eq!(
        talk::probe::read(&rt.state),
        [
            "said: What happened today?",
            "failed: ZLO's engine turned it down."
        ]
    );
    let before = sent(&rt).len();
    rt.click("mc-talk-again");
    assert_eq!(
        sent(&rt)[before..],
        [Request::NovaThread],
        "Try again looks for Nova once more"
    );
    rt.update(|s, tx| talk::arrived(s, "nova".into(), tx));
    assert_eq!(
        sent(&rt).last(),
        Some(&Request::NovaMessage("What happened today?".into())),
        "and hands over the same words"
    );
}

#[test]
fn an_answer_that_comes_after_closing_is_what_the_garden_says() {
    let mut rt = runtime(nova_fixtures::talk_busy);
    assert!(super::nova::thinking(&rt.state));
    key(&mut rt, Key::Escape);
    rt.update(|s, _| {
        s.mission.store.map.attention.clear();
    });
    run(&mut rt, 1.);
    assert_eq!(rest::words(&rt.state), "Nova is thinking it over.");
    // A model that hangs kept saying just that, with no way to end it.
    rt.update(|s, _| {
        let now = s.mission.now_ms();
        s.mission.talk.asked_at = Some(now - 3 * 60_000);
    });
    run(&mut rt, 1.);
    assert_eq!(rest::words(&rt.state), "Nova has been thinking for 3 min.");
    assert!(rt.presented("mc-nova-stop").is_some(), "and can be stopped");
}

/// Words said to Nova, and `answer` of its reply so far.
fn answering(rt: &mut Runtime<State>, answer: &str) {
    rt.update(|s, _| {
        let mut rows = vec![
            fixtures::said("msg:1", "What happened while I was away?"),
            fixtures::answered("msg:2", "Nothing yet."),
            fixtures::said("msg:3", "Explain it all to me."),
        ];
        if !answer.is_empty() {
            rows.push(fixtures::answered("msg:4", answer));
        }
        // They are in the thread, not waiting for it.
        s.mission.talk.waiting = None;
        if let Some(chat) = s.chat.as_mut() {
            crate::chat::fixtures::fill(chat, rows, true);
        }
    });
    run(rt, 0.4);
}

/// A long answer ran on to its end, and the person had to go back up to
/// where it starts before they could read it.
#[test]
fn a_long_answer_is_read_from_its_beginning() {
    let paragraph = "The engine keeps every run, so what an agent did can be read again later.";
    let grown = |n: usize| vec![paragraph; n].join("\n\n");
    let ask = |rt: &mut Runtime<State>| {
        rt.update(|s, tx| talk::say(s, "Explain it all to me.".into(), tx));
        answering(rt, "");
    };
    let mut rt = runtime(nova_fixtures::talk);
    ask(&mut rt);
    answering(&mut rt, &grown(2));
    let view = place(&rt, "mc-talk-scroll");
    let end = |rt: &Runtime<State>| {
        let last = place(rt, "mc-talk-msg:4");
        last[1] + last[3]
    };
    assert!(
        end(&rt) <= view[1] + view[3] + 1.,
        "a short one is all there"
    );
    for n in 3..40 {
        answering(&mut rt, &grown(n));
    }
    let view = place(&rt, "mc-talk-scroll");
    let question = place(&rt, "mc-talk-msg:3");
    assert!(
        (question[1] - view[1] - 56.).abs() < 2.,
        "its question is at the top: {question:?} in {view:?}"
    );
    assert!(end(&rt) > view[1] + view[3], "and the rest is further down");

    // Someone who went to its end stays with it.
    rt.update(|_, tx| tx.scroll_to_bottom("mc-talk-scroll"));
    run(&mut rt, 1.);
    answering(&mut rt, &grown(41));
    answering(&mut rt, &grown(42));
    assert!(end(&rt) <= view[1] + view[3] + 1., "followed again");
}

#[test]
fn names_in_an_answer_lead_into_the_garden_and_the_talk_folds() {
    let rt = runtime(nova_fixtures::talk);
    let s = &rt.state;
    assert_eq!(
        talk::probe::named(s, "ZLO Mobile waits for ZLO, not for ZLOs or Thesisward."),
        [
            NodeId::Profile("mobile".into()),
            NodeId::Profile("zlo".into())
        ],
        "whole names, the longest first"
    );
    assert_eq!(
        talk::reading(s).as_deref(),
        Some("club"),
        "Nova turns to what it named last"
    );
    let mut rt = runtime(nova_fixtures::fold);
    assert_eq!(rt.state.mission.focus.as_deref(), Some("thesis"));
    assert!(!talk::showing(&rt.state));
    assert!(shown(&rt, "mc-fold"));
    let fold = talk::fold(&rt.state).expect("the talk folded");
    assert!(fold.words.starts_with("Thesis finished"), "{}", fold.words);
    assert!(reads(&rt, "Read all of it"), "the answer goes on after it");
    rt.click("mc-fold-back");
    run(&mut rt, 1.);
    assert!(talk::showing(&rt.state));
    assert_eq!(rt.state.mission.focus, None);
}

/// Nova opens a page while she answers: her words go on under the garden,
/// beside the page. Over the whole garden they leave with it.
#[test]
fn what_nova_says_of_a_page_she_opened_is_read_beside_it() {
    let mut rt = runtime(nova_fixtures::talk);
    let to = serde_json::from_value(serde_json::json!({"action": "open_history"}));
    let to = to.expect("a directive");
    rt.update(|s, tx| super::live::present(s, &to, tx));
    run(&mut rt, 1.);
    assert!(rt.state.mission.ledger.is_some() && !talk::showing(&rt.state));
    assert_eq!(rt.state.mission.focus, None);
    let last = talk::last_answer(&rt.state).expect("an answer");
    assert!(reads(&rt, &last), "{last}");
    key(&mut rt, Key::Escape);
    run(&mut rt, 1.);
    assert!(rt.state.mission.ledger.is_none(), "the page goes first");
    assert!(!shown(&rt, "mc-fold"), "and her words with it");
}

/// A page about somebody's work has that work's chat: Nova's own answer is
/// read apart, once it is there, and never what she said on the way to it.
#[test]
fn an_answer_is_heard_while_her_chat_is_not_the_pages() {
    let message = |n: u64, kind: &str, said: &str, commentary: bool| {
        let one = serde_json::json!({"message_id": format!("m{n}"), "sequence": n, "kind": kind,
            "status": "finalized", "content": said, "commentary": commentary});
        serde_json::from_value(one).expect("a message")
    };
    let mut all = vec![
        message(1, "user", "What did it change?", false),
        message(2, "assistant", "It changed nothing then.", false),
        message(3, "user", "And today?", false),
        message(4, "assistant", "Let me look.", true),
    ];
    let mut rt = runtime(nova_fixtures::talk);
    let to = serde_json::from_value(serde_json::json!({"action": "open_history"}));
    let to = to.expect("a directive");
    rt.update(|s, tx| super::live::present(s, &to, tx));
    rt.update(|s, _| s.chat = None);
    let hears = |rt: &mut Runtime<State>, all: &[zlo_client::wire::TimelineMessage]| {
        rt.update(|s, _| talk::probe_overheard(s, all));
        run(rt, 1.);
    };
    hears(&mut rt, &all);
    assert!(reads(&rt, "Have a look."), "nothing is said yet");
    all.push(message(
        5,
        "assistant",
        "Two files. The parser reads dates.\n\nMint wants its own bed.",
        false,
    ));
    hears(&mut rt, &all);
    assert!(
        reads(&rt, "Two files. The parser reads dates."),
        "{:?}",
        talk::fold(&rt.state)
    );
    assert!(reads(&rt, "Read all of it"));
}

/// Nova flies off with the person's hands still on the line: it closes, and
/// the keys go to the garden, not to the next button in the titlebar.
#[test]
fn the_keys_are_the_gardens_once_nova_flies_off() {
    let mut rt = runtime(nova_fixtures::talk);
    rt.update(|s, _| bar::focus(s, ""));
    run(&mut rt, 1.);
    assert!(rt.elements().iter().any(|e| e.focused), "on the line");
    rt.update(|s, _| talk::probe_go(s, "Thesis finished.", &NodeId::Profile("thesis".into())));
    run(&mut rt, 1.);
    let held: Vec<_> = rt
        .elements()
        .into_iter()
        .filter_map(|e| e.focused.then_some(e.key))
        .collect();
    assert_eq!(held, [], "nothing on the page holds the keys");
    // Esc lets the words go, then the planet.
    for _ in 0..2 {
        key(&mut rt, Key::Escape);
        run(&mut rt, 1.);
    }
    assert_eq!(rt.state.mission.focus, None, "Esc is the garden's way out");
}

#[test]
fn nothing_moves_by_itself_once_the_conversation_stands() {
    let mut rt = runtime(nova_fixtures::talk);
    run(&mut rt, 2.);
    assert!(
        !rt.frame(1. / 60.),
        "an idle conversation asks for no frames"
    );
}

// ---- Asking -----------------------------------------------------------------

#[test]
fn no_key_answers_an_approval() {
    let mut rt = runtime(|s| fixtures::scene(s, only(approval())));
    assert!(asking::asking(&rt.state));
    for k in ["1", "2", "3", "9"] {
        typed(&mut rt, k);
    }
    key(&mut rt, Key::Enter);
    run(&mut rt, 1.);
    assert_eq!(sent(&rt), [], "nothing was answered");
    assert_eq!(rt.state.mission.focus, None, "and the camera stayed");
    assert!(asking::asking(&rt.state));
    // A press does.
    let id = approval().source_ref;
    rt.click(&format!("mc-q-{id}-allow"));
    assert!(matches!(
        sent(&rt),
        [Request::ResolveGate {
            decision: Decision::Approve { always: false },
            ..
        }]
    ));
}

#[test]
fn an_answer_settles_before_the_next_question_rises() {
    let mut rt = runtime(nova_fixtures::ask_many);
    let first = queue::spotlight(&rt.state).expect("asked").id().to_string();
    typed(&mut rt, "1");
    assert!(
        matches!(sent(&rt), [Request::AnswerQuestion { .. }]),
        "sent at once: {:?}",
        sent(&rt)
    );
    assert!(
        shown(&rt, &format!("mc-ask-from-{first}")),
        "still in view, its answer lit"
    );
    typed(&mut rt, "1");
    assert_eq!(sent(&rt).len(), 1, "a second tap does not answer the next");
    run(&mut rt, 1.5);
    assert!(rt.state.mission.queue.held.is_none());
    assert!(!shown(&rt, &format!("mc-ask-from-{first}")));
    let next = queue::spotlight(&rt.state)
        .expect("the next")
        .id()
        .to_string();
    assert_ne!(first, next);
    assert!(shown(&rt, &format!("mc-ask-from-{next}")));
}

#[test]
fn a_question_takes_an_answer_in_the_persons_own_words() {
    let mut rt = runtime(|s| {
        fixtures::scene(s, only(question()));
        // A draft for someone else waits meanwhile.
        s.mission.bar.input.replace_text("Look at the logs");
        bar::dismiss(s);
    });
    let id = question().source_ref;
    rt.click(&format!("mc-q-{id}-write"));
    run(&mut rt, 1.);
    assert!(matches!(
        bar::address(&rt.state),
        bar::Address::Answer { .. }
    ));
    assert!(rt.state.mission.bar.input.text.is_empty(), "an empty line");
    write(&mut rt, "@home Neither: ask me on Friday");
    rt.update(bar::submit);
    assert!(
        matches!(
            sent(&rt),
            [Request::AnswerQuestion { value: QuestionValue::Choices(words), .. }]
                if words == &["@home Neither: ask me on Friday"]
        ),
        "{:?}",
        sent(&rt)
    );
    run(&mut rt, 1.5);
    assert!(!asking::asking(&rt.state));
    assert_eq!(rt.state.mission.bar.input.text, "Look at the logs");
    assert!(!rt.state.mission.bar.commanding(), "tucked away again");
}

#[test]
fn a_question_with_no_choices_is_answered_as_text() {
    let mut item = question();
    item.choices.clear();
    let id = item.source_ref.clone();
    let mut rt = runtime(nova_fixtures::rest);
    rt.update(move |s, _| fixtures::scene(s, only(item.clone())));
    rt.update(|s, tx| asking::write(s, &id, tx));
    write(&mut rt, "Friday");
    rt.update(bar::submit);
    assert!(matches!(
        sent(&rt),
        [Request::AnswerQuestion { value: QuestionValue::Text(words), .. }] if words == "Friday"
    ));
}

#[test]
fn escape_gives_up_the_answer_and_the_question_stays() {
    let mut rt = runtime(nova_fixtures::ask_write);
    key(&mut rt, Key::Escape);
    run(&mut rt, 1.);
    assert_eq!(sent(&rt), []);
    assert!(rt.state.mission.queue.writing.is_none());
    assert!(asking::asking(&rt.state));
    assert!(rt.state.mission.bar.input.text.is_empty());
}

#[test]
fn up_close_nova_speaks_only_of_the_planet_it_is_at() {
    let mut rt = runtime(nova_fixtures::ask_many);
    rt.update(|s, _| super::focus_profile(s, "homelab"));
    run(&mut rt, 1.);
    assert!(!asking::asking(&rt.state));
    let asks = question().profile_id;
    rt.update(|s, _| super::focus_profile(s, &asks));
    assert!(asking::asking(&rt.state));
}

/// The open sheet asks by the same rules Nova does.
#[test]
fn the_sheet_never_lets_a_key_allow_something() {
    let item = approval();
    let thread = item.thread_id.clone();
    let mut rt = runtime(nova_fixtures::rest);
    rt.update(move |s, tx| {
        fixtures::scene(s, only(item.clone()));
        super::sheet::open(s, &thread, "Release".into(), tx);
    });
    run(&mut rt, 1.);
    let sheet = rt.state.mission.sheet.clone();
    for n in ["1", "2", "3"] {
        typed(&mut rt, n);
    }
    assert_eq!(sent(&rt), []);
    assert_eq!(rt.state.mission.sheet, sheet, "nor flies away from it");
}

// ---- Listening --------------------------------------------------------------

#[test]
fn a_goal_for_a_profile_flies_off_and_nova_says_so_in_one_line() {
    let mut rt = runtime(nova_fixtures::rest);
    typed(&mut rt, "@");
    write(&mut rt, "@thes Outline chapter 4");
    rt.update(bar::submit);
    run(&mut rt, 1.);
    assert!(
        matches!(sent(&rt).last(), Some(Request::Start { start, .. }) if start.profile_id == "thesis")
    );
    assert_eq!(rt.state.mission.focus, None, "back at the overview");
    let line = rt.state.mission.toast.as_ref().map(|t| t.text.as_str());
    assert_eq!(line, Some("Thesis is starting on it."));
    assert!(!rt.state.mission.bar.commanding(), "and out of the way");
}

#[test]
fn a_planet_pressed_while_writing_is_who_the_words_are_for() {
    let mut rt = runtime(nova_fixtures::rest);
    typed(&mut rt, "F");
    write(&mut rt, "Fix the flicker");
    let zlo = NodeId::Profile("zlo".into());
    rt.update(|s, tx| super::names::press(s, &zlo, tx));
    let m = &rt.state.mission;
    assert_eq!(m.focus, None, "the camera stays");
    assert_eq!(bar::address(&rt.state).label(), "@ZLO");
    assert_eq!(m.bar.input.text, "Fix the flicker");
    rt.update(|s, tx| super::names::press(s, &zlo, tx));
    assert_eq!(rt.state.mission.focus.as_deref(), Some("zlo"));
}

#[test]
fn long_words_step_down_and_the_line_stops_growing() {
    let mut rt = runtime(nova_fixtures::listen);
    let one = place(&rt, "mc-bar-field")[3];
    write(
        &mut rt,
        &"Measure what it costs, and write it down. ".repeat(4),
    );
    run(&mut rt, 1.);
    let some = place(&rt, "mc-bar-field")[3];
    write(
        &mut rt,
        &"Measure what it costs, and write it down. ".repeat(60),
    );
    run(&mut rt, 1.);
    let much = place(&rt, "mc-bar-field")[3];
    assert!(one < some && some < much, "{one} {some} {much}");
    assert!(much < 140., "then it scrolls: {much}");
}

// ---- At rest ----------------------------------------------------------------

fn says(fill: impl FnOnce(&mut State)) -> String {
    let mut rt = runtime(nova_fixtures::rest);
    rt.update(|s, _| fill(s));
    rest::words(&rt.state)
}

#[test]
fn at_rest_nova_says_what_is_true() {
    assert_eq!(
        says(nova_fixtures::rest_still),
        "All quiet. Nothing needs you."
    );
    let next = says(nova_fixtures::rest_next);
    assert!(next.starts_with("All quiet. Zurich flats runs "), "{next}");
    assert_eq!(
        says(nova_fixtures::rest_away),
        "While you were away, Thesis finished Chapter 3 draft."
    );
    assert!(says(nova_fixtures::rest).ends_with("are working. Thesis finished Chapter 3 draft."));
    assert!(says(nova_fixtures::rest_empty).starts_with("No profiles yet."));
    assert!(says(nova_fixtures::rest_offline).ends_with("ZLO's engine isn't answering."));
    assert_eq!(says(|s| s.mission = Default::default()), "One moment.");
}

/// With nothing new, what was done before is one press away.
#[test]
fn a_quiet_garden_leads_to_what_was_done_before() {
    let with = |settled: usize| {
        let mut rt = runtime(nova_fixtures::rest_still);
        rt.update(|s, _| {
            let profiles = &mut s.mission.store.map.profiles;
            profiles
                .iter_mut()
                .for_each(|p| p.settled_count = settled as _);
        });
        run(&mut rt, 1.);
        rt
    };
    assert!(!shown(&with(0), "mc-nova-history"), "nothing was done yet");
    let mut rt = with(3);
    assert!(shown(&rt, "mc-nova-history"));
    rt.click("mc-nova-history");
    run(&mut rt, 1.);
    let ledger = rt.state.mission.ledger.as_ref().expect("the history");
    assert_eq!(ledger.profile_id, None, "everybody's");
}

/// A planet pointed at says what its agent is at, and what it is doing now.
#[test]
fn a_planet_pointed_at_says_what_it_does_right_now() {
    let with = |verb: Option<&str>| {
        says(|s| {
            let mut map = nova_fixtures::still();
            let mut p = fixtures::project("t1", "Port the ledger", MapProjectState::Open, vec![]);
            p.working_since = Some(fixtures::NOW);
            p.live_verb = verb.map(String::from);
            map.profiles[0].projects = vec![p];
            let at = map.profiles[0].profile_id.clone();
            fixtures::scene(s, map);
            s.mission.hover = Some(NodeId::Profile(at));
        })
    };
    let said = with(Some("Running ls **/*.md"));
    assert_eq!(
        said,
        "ZLO is working on Port the ledger. Running ls **/*.md."
    );
    assert_eq!(with(None), "ZLO is working on Port the ledger.");
}

#[test]
fn a_title_too_long_to_say_is_told_by_its_place() {
    let with = |titles: &'static [(usize, &'static str)]| {
        says(move |s| {
            let mut map = nova_fixtures::still();
            for (at, title) in titles {
                let mut p =
                    fixtures::project(title, title, MapProjectState::CompleteUnread, vec![]);
                p.project_id = format!("new-{at}");
                map.profiles[*at].projects.push(p);
            }
            fixtures::scene(s, map);
        })
    };
    let one = with(&[(0, "Outside agent, this machine's operator, on the phone")]);
    assert_eq!(one, "ZLO has a new result.");
    let two = with(&[
        (0, "Outside agent, this machine's operator, on the phone"),
        (1, "Chapter 3"),
    ]);
    assert_eq!(two, "ZLO and ZLO Mobile have new results.");
}

#[test]
fn what_broke_comes_before_what_is_new() {
    let all = says(nova_fixtures::rest_broken);
    let (broke, new) = all.split_once(". ").expect("two sentences");
    assert!(
        broke.starts_with("10 tasks stopped on an error in "),
        "{all}"
    );
    assert!(new.contains("Thesis finished Chapter 3 draft"), "{all}");
    let away = says(|s| {
        nova_fixtures::rest_broken(s);
        s.mission.rest = rest::Rest::after([]);
    });
    assert!(
        away.starts_with("While you were away, 10 tasks stopped"),
        "{away}"
    );
    let one = says(|s| {
        let mut map = nova_fixtures::stopped();
        map.attention.retain(|a| a.thread_id == "stopped-1");
        for profile in &mut map.profiles {
            for project in &mut profile.projects {
                project
                    .tasks
                    .retain(|t| !t.thread_id.starts_with("stopped-") || t.thread_id == "stopped-1");
            }
        }
        fixtures::scene(s, map);
    });
    assert!(
        one.starts_with("Check source 2 stopped on an error. "),
        "{one}"
    );
}

#[test]
fn a_planet_under_the_pointer_is_answered_without_moving_anything() {
    let mut rt = runtime(nova_fixtures::rest);
    let (room, ask) = (nova::room(&rt.state), place(&rt, "mc-nova-write"));
    let zlo = NodeId::Profile("zlo".into());
    rt.update(move |s, _| s.mission.hover = Some(zlo));
    run(&mut rt, 1.);
    assert!(shown(&rt, "mc-said-of-zlo"));
    assert_eq!(nova::room(&rt.state), room, "the garden keeps its place");
    assert_eq!(place(&rt, "mc-nova-write"), ask);
    rt.update(|s, _| s.mission.hover = None);
    run(&mut rt, 1.);
    assert!(shown(&rt, "mc-said"));
}

#[test]
fn an_absence_is_reported_once_and_only_when_it_was_one() {
    let mut rt = runtime(nova_fixtures::rest_still);
    let away = |rt: &mut Runtime<State>, minutes: i64| {
        rt.update(|s, _| s.workspace.window_active = false);
        rt.frame(1. / 60.);
        rt.update(move |s, _| {
            s.mission.clock_ms = s.mission.clock_ms.map(|t| t + minutes * 60_000);
            super::set_map(s, {
                let mut map = nova_fixtures::calm();
                map.revision += 100 + minutes as u64;
                map
            });
            s.workspace.window_active = true;
        });
        rt.frame(1. / 60.);
        rest::words(&rt.state)
    };
    rt.update(|s, _| s.workspace.window_active = true);
    rt.frame(1. / 60.);
    assert!(!away(&mut rt, 2).starts_with("While"), "a glance elsewhere");
    let mut rt = runtime(nova_fixtures::rest_still);
    rt.update(|s, _| s.workspace.window_active = true);
    rt.frame(1. / 60.);
    assert!(away(&mut rt, 45).starts_with("While you were away, Thesis"));
    rt.update(|s, _| super::overview(s));
    assert!(!rest::words(&rt.state).starts_with("While"));
}

#[test]
fn a_refusal_stays_until_it_is_read_and_can_be_tried_again() {
    let again = Request::Continue {
        thread_id: "zlo-build".into(),
        run_id: None,
    };
    let mut rt = runtime(nova_fixtures::rest);
    let request = again.clone();
    rt.update(|s, tx| {
        s.fixture = false;
        super::refused(s, "That didn't go through.".into(), Some(request), tx);
        s.fixture = true;
    });
    run(&mut rt, 12.);
    assert!(rt.state.mission.toast.is_some());
    rt.click("mc-toast-retry");
    assert_eq!(sent(&rt), [again]);
    assert!(rt.state.mission.toast.is_none());

    rt.update(|s, _| {
        s.mission.toast = Some(Toast {
            text: "That didn't go through.".into(),
            undo: false,
            retry: Some(Box::new(Request::NovaThread)),
            until: None,
        })
    });
    key(&mut rt, Key::Escape);
    assert!(rt.state.mission.toast.is_none(), "Escape reads it");
}

/// It stood there an hour after the question itself was gone.
#[test]
fn a_refused_answer_is_forgotten_once_nothing_waits_for_it() {
    let mut rt = runtime(nova_fixtures::ask_approval);
    let map = rt.state.mission.store.map.clone();
    let waiting = &map.attention[0];
    let again = Request::ResolveGate {
        thread_id: waiting.thread_id.clone(),
        run_id: "run".into(),
        gate_ref: waiting.source_ref.clone(),
        decision: Decision::Decline,
    };
    let still = map.clone();
    rt.update(|s, tx| {
        super::refused(s, "Your answer didn't get through.".into(), Some(again), tx);
        super::set_map(s, still);
    });
    assert!(rt.state.mission.toast.is_some(), "it still waits");
    let mut answered = map;
    answered.revision += 1;
    answered.attention.remove(0);
    rt.update(|s, _| super::set_map(s, answered));
    assert!(rt.state.mission.toast.is_none());
}

// ---- Words ------------------------------------------------------------------

#[test]
fn a_refusal_never_shows_a_code_or_a_field() {
    for status in [400, 401, 404, 409, 429, 500, 503] {
        let e = ClientError::Api {
            status,
            message: "Missing field (client_action_id)".into(),
            body: Box::default(),
        };
        for words in [phrase::refusal(&e), phrase::plain(&e.to_string())] {
            assert!(
                !words.contains("HTTP") && !words.contains('_') && !words.contains("field"),
                "{status}: {words}"
            );
            assert!(words.ends_with('.'));
        }
    }
}

#[test]
fn balanced_words_take_no_more_lines_and_leave_no_word_alone() {
    let words = "The venue is confirmed, the date is not. I would mark it Planned so the page is not empty today.";
    for measure in [300., 380., 460., 540.] {
        let n = phrase::lines(words, &optics::name(), measure);
        let set = phrase::balanced(words, &optics::name(), measure);
        assert!(set <= measure);
        assert_eq!(phrase::lines(words, &optics::name(), set), n);
        // Greedy lines at that width: the last is at least half as long.
        let (mut line, mut last) = (String::new(), 0.);
        for word in words.split(' ') {
            let next = if line.is_empty() {
                word.to_string()
            } else {
                format!("{line} {word}")
            };
            if phrase::width(&next, &optics::name()) > set {
                line = word.to_string();
            } else {
                line = next;
            }
            last = phrase::width(&line, &optics::name());
        }
        assert!(last > set * 0.5, "at {measure}: {last} of {set}");
    }
}

#[test]
fn reduced_motion_shows_every_caption_at_once() {
    let mut rt = runtime(nova_fixtures::rest);
    rt.update(|s, tx: &mut Tx| talk::open(s, tx));
    rt.frame(1. / 60.);
    // A press is never held up by words on their way in.
    assert!(shown(&rt, "mc-nova-dismiss"));
    rt.click("mc-nova-dismiss");
    assert!(!talk::showing(&rt.state));
}
