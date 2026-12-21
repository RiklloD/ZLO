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
    // Bind the real capture hook. A naked Runtime blurs the field on
    // Escape before a non-empty draft can return to the decision.
    let size = (1280., 820.);
    let app = rune::App::new(rune::AppSpec::new(
        "Nova",
        size,
        || unreachable!(),
        crate::view,
    ))
    .on_key_capture(super::on_key_capture);
    let mut state = State::new(crate::jobs::Rt::new(app.handle()));
    fixtures::overview_plain(&mut state);
    let mut rt = app
        .init(move || state)
        .headless_runtime(size, rune::Env::new(true, 1.));
    rt.on_key = Some(crate::on_key);
    rt.poll = Some(crate::poll);
    rt.frame(0.);
    settle(&mut rt);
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
    settle(&mut rt);
    assert!(
        shown(&rt, "mc-deck-next"),
        "Escape returns to the question even with a draft"
    );
    rt.click("mc-nova");
    settle(&mut rt);
    assert_eq!(rt.state.mission.bar.input.text, "S");
    rt.click("mc-bar-submit");
    assert!(
        matches!(super::runtime_tests::sent(&rt).last(), Some(Request::NovaMessage(words)) if words=="S")
    );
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
        question_open: false,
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
    // None of the protected prompts can promote a poisoned recommendation,
    // including while walking the queue with the editor closed.
    for kind in [
        AttentionKind::Approval,
        AttentionKind::CliApproval,
        AttentionKind::SignIn,
        AttentionKind::Secret,
        AttentionKind::LinkComputer,
    ] {
        rt.update(|s, _| {
            let item = s
                .mission
                .store
                .map
                .attention
                .iter_mut()
                .find(|a| a.source_ref == "gate-push")
                .expect("the walked item");
            item.kind = kind;
            item.nova_suggestion = Some("approve_once".into());
        });
        settle(&mut rt);
        assert!(!shown(&rt, "mc-q-gate-push-nova"));
        let sent_before = super::runtime_tests::sent(&rt).len();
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
        assert_eq!(
            super::runtime_tests::sent(&rt).len(),
            sent_before,
            "Enter answered {kind:?}"
        );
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
        assert_centered_signature(&rt);
        assert!(!rt.state.mission.queue.aim.running());
        rt.update(|s, tx| crate::window_focus(s, false, tx));
        assert_still(&mut rt, "Nova at rest");
    }
}

fn assert_centered_signature(rt: &Runtime<State>) {
    let [x, y, _, h] = rect(rt, "mc-deck-pane");
    let [l, top, w, _] = rect(rt, "mc-nova");
    let [_, t, _, height] = rect(rt, "mc-nova-thread");
    let [right, _, _, _] = rect(rt, "mc-deck");
    let bottom = y + h - t - height;
    assert!((top - y - bottom).abs() <= 1., "top {} bottom {bottom}", top-y);
    assert!((l - x - (right - 20. - l - w)).abs() <= 1.);
}

fn rect(rt: &Runtime<State>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| !e.exiting && e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing {key}"))
        .rect
}

#[test]
fn the_signature_opens_novas_thread_and_the_fold_still_writes_beside_it() {
    let mut rt = runtime(fixtures::overview_plain);
    assert!(shown(&rt, "mc-nova-thread"));
    rt.click("mc-nova-thread");
    settle(&mut rt);
    assert!(
        rt.state
            .mission
            .sheet
            .as_ref()
            .is_some_and(|sheet| sheet.nova)
    );
    assert!(!shown(&rt, "mc-sight"));
    for key in ["mc-deck-running", "mc-deck-new", "mc-deck-waiting"] {
        assert!(shown(&rt, key));
    }
    let cue = |rt: &Runtime<State>, action: &str| {
        rt.elements()
            .iter()
            .any(|e| !e.exiting && e.text.as_deref() == Some(action))
    };
    assert!(cue(&rt, "to write to Nova"));
    // The aperture sits about three points inside the optic's hit box.
    let [x, _, w, _] = rect(&rt, "mc-slim-pane");
    let [end, _, last, _] = rect(&rt, "mc-deck-waiting");
    let left = rect(&rt, "mc-nova")[0] + 3. - x;
    let right = x + w - end - last;
    assert!(
        (left - right).abs() < 2. && (12. ..=30.).contains(&right),
        "compact Nova margins: {left} and {right}"
    );
    for key in ["mc-fold-tile", "mc-nova-mark"] {
        let tile = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
            .expect("recessed Nova badge");
        let expected = if rt.state.palette.light {
            rune::Color::srgb(0xefede7)
        } else {
            rune::Color::srgb(0x111110)
        };
        assert_eq!(tile.fill, expected);
        assert_eq!(tile.rect[2], tile.rect[3]);
    }
    rt.set_viewport((860., 650.), 1.);
    settle(&mut rt);
    let [left, right] = super::stage_edges(&rt.state);
    for key in ["mc-nova", "mc-nova-thread", "mc-deck-waiting"] {
        let [l, _, w, _] = rect(&rt, key);
        assert!(
            l >= left && l + w <= right,
            "{key} overlaps the rail or sheet"
        );
    }
    rt.set_viewport((720., 600.), 1.);
    settle(&mut rt);
    rt.click("mc-nova");
    settle(&mut rt);
    assert!(rt.state.mission.bar.input.focused);
    assert!(!cue(&rt, "to write to Nova"));
    assert!(cue(&rt, "to close the editor"));
    let [_, t, _, h] = rect(&rt, "mc-deck-command");
    assert_editor_columns(&rt);
    assert!(
        t + h <= rect(&rt, "mc-sheet")[1],
        "a full width sheet must clear the command"
    );
    assert_eq!(super::bar::address(&rt.state), super::bar::Address::Nova);
    assert!(shown(&rt, "mc-deck-waiting"));
}

fn assert_editor_columns(rt: &Runtime<State>) {
    let [left, _, width, _] = rect(rt, "mc-bar-rule");
    let [x, y, w, h] = rect(rt, "mc-bar-submit");
    let [esc, _, key_w, _] = rect(rt, "mc-nova-dismiss");
    let [field, top, _, height] = rect(rt, "mc-bar-input");
    assert!((left-field).abs() <= 1. && left + width <= x - 8.);
    assert!((esc + key_w/2. - x - w/2.).abs() <= 1.);
    assert!((y + h/2. - top - height/2.).abs() <= 1.);
}

#[test]
fn the_pager_stays_together_and_all_sides_of_the_note_clear_the_map() {
    let mut rt = runtime(fixtures::overview);
    let prev = rect(&rt, "mc-deck-prev");
    let next = rect(&rt, "mc-deck-next");
    assert!(next[0] > prev[0] && next[0] - prev[0] < 100.);
    let [x, _, w, h] = super::nova::keep_clear(&rt.state, 0.).expect("full Nova");
    let top = rect(&rt, "mission")[1];
    for _ in 0..3 {
        for key in [
            "mc-nova",
            "mc-nova-thread",
            "mc-deck",
            "mc-deck-running",
            "mc-deck-waiting",
            "mc-nova-write",
        ] {
            let [l, t, width, height] = rect(&rt, key);
            assert!(
                l >= x && t >= top && l + width <= x + w && t + height <= top + h,
                "{key} escaped its zone"
            );
        }
        assert_eq!(rect(&rt, "mc-deck-next"), next);
        rt.click("mc-deck-next");
        settle(&mut rt);
    }
    assert!(shown(&rt, "mc-q-ask-event"));
    rt.click("mc-nova-write");
    settle(&mut rt);
    assert!(rt.state.mission.bar.input.focused);
    typed(&mut rt, "@");
    settle(&mut rt);
    assert!(shown(&rt, "mc-bar-pick"));
    assert_centered_signature(&rt);
    assert_editor_columns(&rt);
    for e in rt
        .elements()
        .into_iter()
        .filter(|e| e.key.as_deref().is_some_and(|k| k.starts_with("mc-pick-")))
    {
        let [l, t, width, height] = e.rect;
        assert!(l >= x && l + width <= x + w && t + height <= top + h);
    }

    rt.click("mc-pick-zlo");
    settle(&mut rt);
    assert_eq!(rt.state.mission.bar.picked.as_deref(), Some("zlo"));
    assert!(rt.state.mission.bar.input.focused);
    rt.click("mc-nova-dismiss");
    settle(&mut rt);
    assert!(shown(&rt, "mc-q-ask-event"));
    assert!(rt.state.mission.bar.picked.is_none());
}
