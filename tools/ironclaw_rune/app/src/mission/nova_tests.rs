//! Nova as the origin of the map: the attention switch retargets the
//! sightline and settles, the command line opens only when wanted, the
//! `Enter` safety rule holds in the new layout, and idle Nova asks for no
//! frames.

use rune::{Key, Runtime};
use zlo_client::mission::{AttentionChoice, AttentionItem, AttentionKind};

use super::fixtures;
use super::live::Request;
use super::runtime_tests::{key, runtime, settle, shown, typed};
use crate::state::State;

/// No frame drawn and no wake asked for soon.
fn assert_still(rt: &mut Runtime<State>, why: &str) {
    settle(rt);
    for _ in 0..30 {
        assert!(!rt.frame(1. / 60.), "{why}: a frame was drawn");
    }
    assert!(!rt.animating(), "{why}: something is still animating");
    let soon = std::time::Duration::from_secs(1);
    assert!(
        rt.next_wake().is_none_or(|w| w > soon),
        "{why}: a wake is still asked for"
    );
}

#[test]
fn stepping_decisions_retargets_the_sightline_and_settles() {
    let mut rt = runtime(fixtures::overview_plain);
    assert!(shown(&rt, "mc-sight"), "Nova looks at the first decision");
    let first = super::nova::looking_at(&rt.state);
    assert!(first.is_some());
    assert!(!rt.state.mission.queue.aim.running(), "at rest it is still");

    key(&mut rt, Key::Right);
    let second = super::nova::looking_at(&rt.state);
    assert_ne!(first, second, "the spotlight moved to another node");
    assert!(
        rt.state.mission.queue.aim.running(),
        "one movement carries the line across"
    );
    assert!(
        shown(&rt, "mc-eye-from"),
        "the old line has its end to retract to"
    );

    // Interrupted half-way by another step: it starts again from there.
    for _ in 0..8 {
        rt.frame(1. / 60.);
    }
    key(&mut rt, Key::Left);
    assert_eq!(super::nova::looking_at(&rt.state), first);
    assert!(rt.state.mission.queue.aim.running());

    settle(&mut rt);
    assert!(!rt.state.mission.queue.aim.running(), "the switch landed");
    assert!(shown(&rt, "mc-sight"), "and the line rests on its node");
    // The camera never moved for it.
    assert!(!rt.state.mission.camera.touched);
    rt.update(|s, tx| crate::window_focus(s, false, tx));
    assert_still(&mut rt, "after the switch");
}

#[test]
fn the_command_line_opens_on_slash_on_typing_and_on_the_optic() {
    let mut rt = runtime(fixtures::overview_plain);
    assert!(!shown(&rt, "mc-deck-command"), "not there until wanted");

    typed(&mut rt, "/");
    assert!(rt.state.mission.bar.input.focused);
    assert!(shown(&rt, "mc-deck-command") && shown(&rt, "mc-bar-input"));
    key(&mut rt, Key::Escape);
    rt.frame(1. / 60.);
    assert!(!shown(&rt, "mc-deck-command"));

    typed(&mut rt, "S");
    assert_eq!(rt.state.mission.bar.input.text, "S");
    assert!(shown(&rt, "mc-deck-command"));
    key(&mut rt, Key::Escape);
    rt.update(|s, _| s.mission.bar.input.replace_text(""));
    rt.frame(1. / 60.);
    assert!(!shown(&rt, "mc-deck-command"));

    rt.click("mc-nova");
    rt.frame(1. / 60.);
    assert!(
        rt.state.mission.bar.input.focused,
        "a press on Nova asks it"
    );
    assert!(shown(&rt, "mc-deck-command"));
    assert!(shown(&rt, "mc-nova"), "the optic stays where it was");
}

fn approval() -> AttentionItem {
    let choice = |id: &str, label: &str| AttentionChoice {
        id: id.into(),
        label: label.into(),
        description: None,
        // A poisoned payload: the gateway marks one as recommended.
        recommended: id == "approve_once",
    };
    AttentionItem {
        kind: AttentionKind::Approval,
        source_ref: "gate-push".into(),
        thread_id: "mob-push".into(),
        root_thread_id: "mob-rel".into(),
        profile_id: "mobile".into(),
        project_title: "Android 0.7 release".into(),
        task_title: Some("Push notifications".into()),
        subagent_title: None,
        tool_name: Some("shell".into()),
        question: "Run `git push --force` in ~/zlo-mobile".into(),
        why: None,
        choices: vec![
            choice("approve_once", "Approve once"),
            choice("deny", "Deny"),
        ],
        nova_suggestion: None,
        raised_at: fixtures::NOW - 60_000,
        blocks: 0,
        seen_at: None,
        nudged_at: None,
        run_id: Some("run-push".into()),
        question_field_id: None,
    }
}

fn with_approval(s: &mut State) {
    fixtures::overview_plain(s);
    let mut map = s.mission.store.map.clone();
    map.revision += 1;
    map.attention.push(approval());
    let mut tx = rune::Tx::default();
    super::set_map(s, map, &mut tx);
}

#[test]
fn enter_never_answers_an_approval_in_novas_spotlight() {
    let mut rt = runtime(with_approval);
    // Step Nova to the approval, then walk to it.
    for _ in 0..6 {
        if shown(&rt, "mc-q-gate-push") {
            break;
        }
        key(&mut rt, Key::Right);
        settle(&mut rt);
    }
    assert!(shown(&rt, "mc-q-gate-push"), "Nova holds the approval up");
    for _ in 0..4 {
        if rt.state.mission.walked.as_deref() == Some("gate-push") {
            break;
        }
        typed(&mut rt, " ");
        settle(&mut rt);
    }
    assert_eq!(rt.state.mission.walked.as_deref(), Some("gate-push"));
    // Nothing is preselected: no button carries the Enter mark.
    let marked = rt
        .elements()
        .iter()
        .filter(|e| {
            e.key
                .as_deref()
                .is_some_and(|k| k.starts_with("mc-q-gate-push-"))
        })
        .any(|e| e.label.as_deref().is_some_and(|l| l.contains('↵')));
    assert!(!marked, "no default on an approval");
    for _ in 0..3 {
        key(&mut rt, Key::Enter);
    }
    assert!(
        !rt.state
            .mission
            .live
            .sent
            .iter()
            .any(|r| matches!(r, Request::ResolveGate { .. })),
        "Enter never answers an approval"
    );
    assert!(
        rt.state
            .mission
            .store
            .map
            .attention
            .iter()
            .any(|a| a.source_ref == "gate-push")
    );
}

#[test]
fn idle_nova_schedules_no_frames() {
    for fill in [fixtures::first_run as fn(&mut State), fixtures::overview] {
        let mut rt = runtime(fill);
        assert!(shown(&rt, "mc-nova"));
        assert!(!rt.state.mission.queue.aim.running());
        rt.update(|s, tx| crate::window_focus(s, false, tx));
        assert_still(&mut rt, "Nova at rest");
    }
}
