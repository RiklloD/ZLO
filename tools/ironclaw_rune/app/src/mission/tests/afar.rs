//! A thread that runs on a linked computer, read and answered in its sheet.

use rune::Key;
use zlo_client::ClientError;
use zlo_client::mission::MissionHintEvent;
use zlo_client::transcript::Row;
use zlo_client::wire::{SubmitAck, TimelinePage};

use super::super::{afar, held};
use super::gateway::linked;
use super::*;

const THREAD: &str = "box-bench";

/// Its timeline: the person's words and the answers, in turn.
fn page(said: &[&str]) -> TimelinePage {
    let messages: Vec<serde_json::Value> = said
        .iter()
        .enumerate()
        .map(|(i, words)| {
            let (kind, status) = [("user", "accepted"), ("assistant", "finalized")][i % 2];
            serde_json::json!({"message_id": format!("m{i}"), "sequence": i + 1, "kind": kind,
                "status": status, "turn_run_id": format!("r{}", i / 2), "content": words})
        })
        .collect();
    serde_json::from_value(serde_json::json!({
        "thread": {"thread_id": THREAD, "title": null}, "messages": messages
    }))
    .expect("a timeline page")
}

/// The computer is linked, and its project's sheet is open.
fn opened(reachable: bool) -> Runtime<State> {
    let mut rt = runtime(calm);
    rt.update(|s, _| super::super::live::take(s, None, "Mac", true, fixtures::day()));
    linked(&mut rt, reachable);
    rt.update(|s, tx| super::super::open_node(s, &project(THREAD), tx));
    land(&mut rt);
    rt
}

fn tells(rt: &mut Runtime<State>, asked: u64, said: &[&str]) -> bool {
    let page = page(said);
    let news = std::rc::Rc::new(std::cell::Cell::new(false));
    let told = news.clone();
    rt.update(move |s, _| told.set(afar::landed(s, THREAD, asked, Ok(page))));
    rt.frame(TICK);
    news.get()
}

/// The person's last words in it, and whether an answer to them is shown.
fn last(rt: &Runtime<State>) -> (String, bool) {
    let said = afar::rows(&rt.state).iter().rev().find_map(|r| match &**r {
        Row::User { text, .. } => Some(text.clone()),
        _ => None,
    });
    (said.unwrap_or_default(), shown(rt, "mc-sheet-answer"))
}

#[test]
fn a_web_link_in_a_sheets_answer_opens_in_the_persons_browser() {
    let mut rt = opened(true);
    let answer = "[the whole report is on this page](https://example.com/report)";
    assert!(tells(&mut rt, 1, &["Where is it?", answer]));
    land(&mut rt);
    let [x, y, _, h] = rect(&rt, "mc-sheet-answer");
    let at = (x + 40., y + h / 2.);
    rt.pointer_move(at.0, at.1);
    rt.pointer_down(at.0, at.1);
    rt.pointer_up(at.0, at.1);
    rt.frame(TICK);
    assert_eq!(rt.take_url_requests(), ["https://example.com/report"]);
    // Not in the chat's Browser tab, which this page does not show.
    assert!(crate::chat::side::browser::page().is_none());
    assert_eq!(rt.state.page, crate::state::Page::Mission);
}

#[test]
fn a_linked_computers_answer_is_read_and_answered_in_its_sheet() {
    let mut rt = opened(true);
    assert!(afar::reading(&rt.state), "its computer is asked at once");
    assert!(rt.state.chat.is_none(), "it is no chat of this computer");
    assert!(tells(&mut rt, 1, &["Time the build", "It takes 40 s."]));
    assert_eq!(last(&rt), ("Time the build".into(), true));

    // Words written there go to its thread, and stand in the sheet at once
    // without the answer to the words before them.
    typed(&mut rt, "And cold?");
    key(&mut rt, Key::Enter);
    rt.frame(TICK);
    let Some(Request::Message {
        thread_id, text, ..
    }) = sent(&rt).last()
    else {
        panic!("its words went out");
    };
    assert_eq!((thread_id.as_str(), text.as_str()), (THREAD, "And cold?"));
    assert_eq!(last(&rt), ("And cold?".into(), false));
    assert!(rt.state.mission.sheet.is_some(), "the sheet stays");

    // Its computer has them: one copy, then the answer. A read that was
    // overtaken changes nothing.
    let ack: SubmitAck = serde_json::from_str("{}").expect("an ack");
    rt.update(move |s, _| afar::sent(s, THREAD, Some(&ack)));
    let all = ["Time the build", "It takes 40 s.", "And cold?", "90 s."];
    assert!(tells(&mut rt, 3, &all));
    assert_eq!(last(&rt), ("And cold?".into(), true));
    let said = afar::rows(&rt.state)
        .iter()
        .filter(|r| matches!(***r, Row::User { .. }));
    assert_eq!(said.count(), 2);
    assert!(!tells(&mut rt, 2, &all[..2]));
    assert_eq!(last(&rt).0, "And cold?");
}

#[test]
fn words_its_computer_refused_do_not_stand_there_as_said() {
    let mut rt = opened(true);
    tells(&mut rt, 1, &["Time the build", "It takes 40 s."]);
    typed(&mut rt, "And cold?");
    key(&mut rt, Key::Enter);
    rt.update(|s, _| afar::sent(s, THREAD, None));
    rt.frame(TICK);
    assert_eq!(last(&rt), ("Time the build".into(), true));
}

#[test]
fn what_is_not_sent_there_waits_for_the_next_visit() {
    let mut rt = opened(true);
    typed(&mut rt, "Later");
    key(&mut rt, Key::Escape);
    key(&mut rt, Key::Escape);
    assert!(rt.state.mission.sheet.is_none());
    rt.update(|s, tx| super::super::open_node(s, &task("zlo-build"), tx));
    assert_ne!(rt.state.mission.reply.text, "Later");
    rt.update(|s, tx| super::super::open_node(s, &project(THREAD), tx));
    assert_eq!(rt.state.mission.reply.text, "Later");
}

#[test]
fn a_computer_that_is_away_is_not_asked_and_a_failed_read_says_where_it_is() {
    let rt = opened(false);
    assert!(!afar::reading(&rt.state));

    let mut rt = opened(true);
    assert!(shown(&rt, "mc-sheet-field"));
    let gone = ClientError::Config("away".into());
    rt.update(move |s, _| assert!(afar::landed(s, THREAD, 1, Err(gone))));
    rt.frame(TICK);
    assert!(!afar::reading(&rt.state) && !afar::read_once(&rt.state));
    assert!(afar::rows(&rt.state).is_empty());
}

/// Work on the other computer is put away and brought back there, though the
/// map no longer lists it when its computer is asked.
#[test]
fn a_linked_computers_work_settles_and_comes_back_there() {
    let mut rt = runtime(calm);
    rt.update(|s, _| super::super::live::take(s, None, "Mac", true, fixtures::day()));
    linked(&mut rt, true);
    rt.update(|s, tx| {
        let mut all = s.mission.store.map.profiles.iter_mut();
        let project = all.find_map(|p| p.projects.iter_mut().find(|p| p.project_id == THREAD));
        let project = project.expect("theirs");
        project.state = zlo_client::mission::MapProjectState::CompleteRead;
        project.tasks.clear();
        super::super::settle(s, THREAD, tx);
        super::super::finish_settle(s);
        assert!(s.mission.store.project(THREAD).is_none(), "it left the map");
        let there = |s: &State| {
            let last = s.mission.live.sent.last().expect("sent");
            super::super::live::asked_of(s, last)
        };
        assert_eq!(there(s).as_deref(), Some("fedora"));
        super::super::undo_settle(s, tx);
        assert_eq!(there(s).as_deref(), Some("fedora"));
    });
}

/// Both computers' settled work is one history. One that has older work left
/// to tell is listed only as far down as it has told, and what is opened or
/// put back from the list is asked of the computer that holds it.
#[test]
fn history_is_every_computers_and_what_is_picked_from_it_is_asked_there() {
    use super::super::ledger;
    use zlo_client::mission::{MissionLedgerPage, MissionLedgerRow};
    let mut rt = runtime(calm);
    rt.update(|s, _| super::super::live::take(s, None, "Mac", true, fixtures::day()));
    linked(&mut rt, true);
    rt.update(|s, tx| ledger::open(s, None, tx));
    let asked: Vec<_> = sent(&rt)
        .iter()
        .filter_map(|r| match r {
            Request::Ledger { on, asked, .. } => Some((on.clone(), *asked)),
            _ => None,
        })
        .collect();
    let [(None, number), (Some(there), _)] = asked.as_slice() else {
        panic!("both are asked: {asked:?}");
    };
    let (number, there) = (*number, Some(there.clone()));
    let page = |rows: &[(&str, i64)], next: Option<&str>| MissionLedgerPage {
        rows: rows
            .iter()
            .map(|(id, hours)| MissionLedgerRow {
                thread_id: (*id).into(),
                profile_id: "zlo".into(),
                title: format!("Settled {id}"),
                goal_objective: None,
                outcome: None,
                outcome_source: None,
                settled_at: fixtures::NOW - hours * 3_600_000,
                last_activity_at: 0,
                task_count: 0,
            })
            .collect(),
        next_cursor: next.map(Into::into),
        total_count: 9,
    };
    let here = page(&[("a", 1), ("c", 3), ("e", 5)], None);
    let far = page(&[("b", 2), ("d", 4)], Some("2"));
    let on = there.clone();
    rt.update(move |s, _| {
        ledger::landed(s, &None, number, false, Ok(here));
        ledger::landed(s, &on, number, false, Ok(far));
    });
    let listed = |rt: &Runtime<State>| -> String {
        let ledger = rt.state.mission.ledger.as_ref().expect("open");
        ledger.rows.iter().map(|r| r.thread_id.as_str()).collect()
    };
    assert_eq!(listed(&rt), "abcd", "e may not be the next one");
    let older = page(&[("f", 6)], None);
    rt.update(move |s, _| ledger::landed(s, &there, number, true, Ok(older)));
    assert_eq!(listed(&rt), "abcdef");

    land(&mut rt);
    rt.click("mc-ledger-b-open");
    land(&mut rt);
    assert!(rt.state.chat.is_none(), "it is no chat of this computer");
    assert!(afar::reading(&rt.state), "its computer is asked for it");
    rt.click("mc-sheet-reopen");
    let back = sent(&rt).last().expect("sent").clone();
    assert!(matches!(back, Request::Settle(_)));
    let to = super::super::live::asked_of(&rt.state, &back);
    assert!(to.is_some(), "and put back there");
}

/// The messages for the other computer that went out: id and words.
fn out(rt: &Runtime<State>) -> Vec<(String, String)> {
    let messages = sent(rt).iter().filter_map(|r| match r {
        Request::Message { id, text, .. } => Some((id.clone(), text.clone())),
        _ => None,
    });
    messages.collect()
}

fn waiting_words(rt: &Runtime<State>) -> Vec<&str> {
    let held = &rt.state.prefs.mission_held;
    held.iter().map(|h| h.text.as_str()).collect()
}

/// A laptop that sleeps used to take no words at all. They wait here, go out
/// one after the other when it is back, and each only once.
#[test]
fn words_for_a_computer_that_is_away_wait_for_it() {
    let mut rt = opened(false);
    for words in ["Time it cold too", "And say which disk"] {
        typed(&mut rt, words);
        key(&mut rt, Key::Enter);
    }
    land(&mut rt);
    assert_eq!(
        waiting_words(&rt),
        ["Time it cold too", "And say which disk"]
    );
    assert!(out(&rt).is_empty(), "nobody is there to hear it");
    assert!(shown(&rt, "mc-held") && rt.state.mission.reply.text.is_empty());

    // It answers again: the first goes, the second once that arrived.
    linked(&mut rt, true);
    let went = out(&rt);
    assert_eq!(went.len(), 1);
    assert_eq!(went[0].1, "Time it cold too");
    let who = Some(rt.state.prefs.mission_held[0].computer.clone());
    // Gone again before it said so: the same words, under the same id.
    let (id, there) = (went[0].0.clone(), who.clone());
    rt.update(move |s, _| held::went(s, &there, &id, None));
    assert_eq!(waiting_words(&rt).len(), 2);
    linked(&mut rt, true);
    assert_eq!(out(&rt)[1], went[0], "the gateway takes an id once");

    let (id, there) = (went[0].0.clone(), who.clone());
    rt.update(move |s, _| held::went(s, &there, &id, Some(true)));
    assert_eq!(out(&rt)[2].1, "And say which disk");
    let id = out(&rt)[2].0.clone();
    rt.update(move |s, _| held::went(s, &who, &id, Some(true)));
    land(&mut rt);
    assert!(waiting_words(&rt).is_empty() && !shown(&rt, "mc-held"));
}

#[test]
fn waiting_words_can_be_taken_back_and_outlast_a_restart() {
    let mut rt = opened(false);
    typed(&mut rt, "Never mind");
    key(&mut rt, Key::Enter);
    land(&mut rt);
    let kept = serde_json::to_value(&rt.state.prefs).expect("prefs");
    let read: crate::design::prefs::Prefs = serde_json::from_value(kept).expect("read again");
    assert_eq!(read.mission_held, rt.state.prefs.mission_held);
    assert_eq!(read.mission_held.len(), 1);

    let id = rt.state.prefs.mission_held[0].id.clone();
    rt.click(&format!("mc-held-back-{id}"));
    land(&mut rt);
    assert!(waiting_words(&rt).is_empty());
    assert_eq!(rt.state.mission.reply.text, "Never mind");
}

/// Nova leaves words for it the same way. Another computer's Nova leaves
/// hers in her own app, and words heard of twice wait once.
#[test]
fn words_nova_leaves_wait_in_the_same_line() {
    let mut rt = opened(false);
    let hint: MissionHintEvent = serde_json::from_value(serde_json::json!({
        "revision": 7, "kind": "present", "thread_ids": [THREAD],
        "present": {"action": "hold_words", "thread_id": THREAD, "message": "Time it cold too"}
    }))
    .expect("a hint");
    let mac = super::super::live::runs_on(&rt.state, THREAD);
    assert!(mac.is_some());
    for who in [mac, None, None] {
        let hint = hint.clone();
        rt.update(move |s, tx| {
            super::super::live::on_hint(s, &who, &hint, tx);
        });
    }
    land(&mut rt);
    assert_eq!(waiting_words(&rt), ["Time it cold too"]);
    assert!(shown(&rt, "mc-held") && out(&rt).is_empty());

    linked(&mut rt, true);
    assert_eq!(out(&rt).len(), 1);
    let id = out(&rt)[0].0.clone();
    let who = Some(rt.state.prefs.mission_held[0].computer.clone());
    rt.update(move |s, _| held::went(s, &who, &id, Some(true)));
    // It is there: what is left now goes out at once.
    let later = MissionHintEvent {
        revision: 8,
        ..hint
    };
    rt.update(move |s, tx| {
        super::super::live::on_hint(s, &None, &later, tx);
    });
    assert_eq!(out(&rt).len(), 2);
}
