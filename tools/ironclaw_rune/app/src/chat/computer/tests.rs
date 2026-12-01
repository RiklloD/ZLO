use super::*;
use super::{WireState, apply, fixture};
use crate::chat::fixtures::{close_side_chat, test_state, with_side_chat};
use crate::chat::{chat_for, chat_ref};
use crate::jobs::Generation;

fn wire() -> WireState {
    WireState {
        enabled: false,
        now: 0,
        sessions: fixture("sc2").session.clone().into_iter().collect(),
        ..WireState::default()
    }
}

#[test]
fn a_poll_lands_in_its_own_chat_and_is_dropped_once_that_chat_closed() {
    let mut s = test_state();
    with_side_chat(&mut s, "sc2");
    if let Some(c) = chat_for(&mut s, "sc2") {
        c.computer.thread_id = "sc2".into();
    }
    apply(&mut s, "sc2", Generation::default(), wire(), Instant::now());
    assert!(chat_ref(&s, "sc2").is_some_and(|c| c.computer.session.is_some()));
    assert!(
        chat_ref(&s, "t1").is_some_and(|c| c.computer.session.is_none()),
        "the open chat's share is its own"
    );
    close_side_chat(&mut s);
    apply(&mut s, "sc2", Generation::default(), wire(), Instant::now());
    assert!(chat_ref(&s, "t1").is_some_and(|c| c.computer.session.is_none()));
}

fn open_chat(s: &mut State, id: &str) {
    s.chat = Some(crate::chat::ChatState::new(id.into()));
}

#[test]
fn a_reopened_chat_does_not_match_the_old_polls() {
    let mut s = crate::chat::fixtures::test_state();
    open_chat(&mut s, "A");
    start(&mut s, "A");
    let old = slot(&mut s, "A").map(|cu| cu.generation).expect("share");
    open_chat(&mut s, "B");
    open_chat(&mut s, "A");
    start(&mut s, "A");
    let new = slot(&mut s, "A").map(|cu| cu.generation).expect("share");
    assert!(
        same(&mut s, "A", old).is_none(),
        "the old poll loop would run beside the new one"
    );
    assert!(same(&mut s, "A", new).is_some());
}

#[test]
fn a_take_over_landing_after_close_is_handed_back() {
    let mut s = crate::chat::fixtures::test_state();
    open_chat(&mut s, "A");
    start(&mut s, "A");
    let (generation, viewer) = slot(&mut s, "A")
        .map(|cu| (cu.generation, cu.viewer.clone()))
        .expect("share");
    // Take Over is pending; the chat closes (its Drop sees `mine == false`).
    open_chat(&mut s, "B");
    control_landed(
        &mut s,
        "A",
        generation,
        viewer.clone(),
        ComputerControl::TakeOver,
        Ok(()),
    );
    let sent = HANDED_BACK.with(|h| h.borrow_mut().drain(..).collect::<Vec<_>>());
    assert_eq!(sent, vec![("A".to_string(), viewer)]);

    // A failed one, or a hand back, needs nothing.
    control_landed(
        &mut s,
        "A",
        generation,
        "v".into(),
        ComputerControl::HandBack,
        Ok(()),
    );
    assert!(HANDED_BACK.with(|h| h.borrow().is_empty()));
}

/// The read-only toggle shows the backend's answer: on when it said so,
/// unchanged (with its sentence) when it refused.
#[test]
fn the_read_only_toggle_follows_the_backends_answer() {
    let mut s = test_state();
    with_side_chat(&mut s, "sc2");
    if let Some(c) = chat_for(&mut s, "sc2") {
        c.computer.thread_id = "sc2".into();
    }
    apply(&mut s, "sc2", Generation::default(), wire(), Instant::now());
    let generation = slot(&mut s, "sc2").map(|cu| cu.generation).expect("share");
    let read_only = |s: &State| {
        chat_ref(s, "sc2").is_some_and(|c| {
            c.computer.read_only
                && c.computer
                    .session
                    .as_ref()
                    .is_some_and(|session| session.read_only)
        })
    };
    assert!(!read_only(&s));
    read_only_landed(&mut s, "sc2", generation, Ok(true));
    assert!(read_only(&s));
    read_only_landed(
        &mut s,
        "sc2",
        generation,
        Err(zlo_client::ClientError::Refused {
            code: "read_only".into(),
            message: "Could not save the read-only setting.".into(),
        }),
    );
    assert!(read_only(&s), "a refusal changes nothing");
    let note = chat_ref(&s, "sc2").and_then(|c| c.computer.note.clone());
    assert_eq!(
        note.as_deref(),
        Some("Could not save the read-only setting.")
    );
}

/// The thread's Read only setting before its first computer-use call: it is
/// offered only once the backend says an engine is installed, shows the
/// backend's list of read-only threads (no session needed), follows the
/// toggle's answer, and a poll asked before that answer cannot undo it.
#[test]
fn read_only_is_offered_before_a_session_and_follows_the_backend() {
    let mut s = test_state();
    with_side_chat(&mut s, "sc2");
    if let Some(c) = chat_for(&mut s, "sc2") {
        c.computer.thread_id = "sc2".into();
    }
    let generation = slot(&mut s, "sc2").map(|cu| cu.generation).expect("share");
    assert_eq!(
        read_only_setting(&s, "sc2"),
        None,
        "unknown before the backend answers"
    );
    let no_engine = WireState {
        attached: Some(false),
        ..WireState::default()
    };
    apply(&mut s, "sc2", generation, no_engine, Instant::now());
    assert_eq!(read_only_setting(&s, "sc2"), None, "no engine, no setting");

    let installed = |threads: &[&str]| WireState {
        enabled: true,
        attached: Some(true),
        read_only_threads: threads.iter().map(|t| t.to_string()).collect(),
        ..WireState::default()
    };
    apply(&mut s, "sc2", generation, installed(&[]), Instant::now());
    assert_eq!(read_only_setting(&s, "sc2"), Some((false, false)));
    // Another thread's setting is not this one's; this one's shows on reload
    // without any session.
    apply(
        &mut s,
        "sc2",
        generation,
        installed(&["t1"]),
        Instant::now(),
    );
    assert_eq!(read_only_setting(&s, "sc2"), Some((false, false)));
    apply(
        &mut s,
        "sc2",
        generation,
        installed(&["sc2"]),
        Instant::now(),
    );
    assert_eq!(read_only_setting(&s, "sc2"), Some((true, false)));
    assert!(chat_ref(&s, "sc2").is_some_and(|c| c.computer.session.is_none()));
    let everywhere = WireState {
        read_only_everywhere: true,
        ..installed(&[])
    };
    apply(&mut s, "sc2", generation, everywhere, Instant::now());
    assert_eq!(
        read_only_setting(&s, "sc2"),
        Some((true, true)),
        "fails closed, and cannot be changed while the backend cannot read it"
    );
    set_read_only(&mut s, "sc2", false);
    assert!(
        !chat_ref(&s, "sc2").is_some_and(|c| c.computer.busy),
        "nothing sent"
    );
    apply(
        &mut s,
        "sc2",
        generation,
        installed(&["sc2"]),
        Instant::now(),
    );
    assert_eq!(read_only_setting(&s, "sc2"), Some((true, false)));

    // The toggle's answer turns it off; a poll sent before that answer
    // landed still lists the thread and changes nothing; a later one rules.
    let asked_before = Instant::now();
    read_only_landed(&mut s, "sc2", generation, Ok(false));
    assert_eq!(read_only_setting(&s, "sc2"), Some((false, false)));
    apply(&mut s, "sc2", generation, installed(&["sc2"]), asked_before);
    assert_eq!(
        read_only_setting(&s, "sc2"),
        Some((false, false)),
        "an older poll"
    );
    apply(
        &mut s,
        "sc2",
        generation,
        installed(&["sc2"]),
        Instant::now(),
    );
    assert_eq!(
        read_only_setting(&s, "sc2"),
        Some((true, false)),
        "a newer poll"
    );

    // A gateway from before the field: the live view's switch decides.
    let old_gateway = WireState {
        enabled: true,
        ..WireState::default()
    };
    apply(&mut s, "sc2", generation, old_gateway, Instant::now());
    assert_eq!(read_only_setting(&s, "sc2"), Some((false, false)));
}
