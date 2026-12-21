//! The map driven through `rune::Runtime` with the app's real view, poll and
//! keys: flying to a profile, the sheet in and out, sending from the bar,
//! walking and answering what needs you (and the keys that must do nothing),
//! settling with undo, the ledger, live hints, peers, and an idle map asking
//! for no frames.

use rune::{App, AppSpec, Env, Key, KeyEvent, Mods, Runtime};
use zlo_client::mission::{
    AttentionChoice, AttentionItem, AttentionKind, MapEnvironment, MapProjectState, MapTaskState,
    MissionHintEvent, MissionHintKind, MissionLiveVerb, MissionOrigin, MissionPendingStart,
    MissionPresentAction, MissionPresentDirective,
};

use super::camera::Level;
use super::fixtures;
use super::live::{Decision, Request};
use super::model::NodeId;
use crate::state::{Page, State};

fn no_init() -> State {
    unreachable!("tests build the state themselves")
}

pub(super) fn runtime(fill: fn(&mut State)) -> Runtime<State> {
    let app = App::new(AppSpec::new(
        "ZLO test",
        (1280., 820.),
        no_init,
        crate::view,
    ));
    let mut s = State::new(crate::jobs::Rt::new(app.handle()));
    fill(&mut s);
    let mut rt = Runtime::new(s, crate::view, (1280., 820.), Env::new(true, 1.));
    rt.poll = Some(crate::poll);
    rt.on_key = Some(crate::on_key);
    rt.frame(0.);
    settle(&mut rt);
    rt
}

/// Run frames until every spring has landed.
pub(super) fn settle(rt: &mut Runtime<State>) {
    for _ in 0..240 {
        rt.frame(1. / 60.);
    }
}

pub(super) fn key(rt: &mut Runtime<State>, key: Key) {
    rt.key(KeyEvent {
        key,
        mods: Mods::default(),
    });
    rt.frame(1. / 60.);
}

fn command(rt: &mut Runtime<State>, c: char) {
    rt.key(KeyEvent {
        key: Key::Command(c),
        mods: Mods {
            cmd: true,
            ..Mods::default()
        },
    });
    rt.frame(1. / 60.);
}

pub(super) fn typed(rt: &mut Runtime<State>, text: &str) {
    key(rt, Key::Text(text.into()));
}

pub(super) fn shown(rt: &Runtime<State>, key: &str) -> bool {
    rt.elements()
        .iter()
        .any(|e| e.key.as_deref() == Some(key) && !e.exiting)
}

pub(super) fn sent(rt: &Runtime<State>) -> &[Request] {
    &rt.state.mission.live.sent
}

/// An approval on the working day's map, as the gateway lists one.
fn approval(source: &str, thread: &str, root: &str, profile: &str) -> AttentionItem {
    let choice = |id: &str, label: &str| AttentionChoice {
        id: id.into(),
        label: label.into(),
        description: None,
        recommended: false,
    };
    AttentionItem {
        kind: AttentionKind::Approval,
        source_ref: source.into(),
        thread_id: thread.into(),
        root_thread_id: root.into(),
        profile_id: profile.into(),
        project_title: "Android 0.7 release".into(),
        task_title: Some("Push notifications".into()),
        subagent_title: None,
        tool_name: Some("shell".into()),
        question: "Run `git push --force` in ~/zlo-mobile".into(),
        why: None,
        choices: vec![
            choice("approve_once", "Approve once"),
            choice("always_allow", "Always allow"),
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

/// The working day with one approval added in ZLO Mobile, last in the list.
fn with_approval(s: &mut State) {
    fixtures::overview_plain(s);
    let mut map = s.mission.store.map.clone();
    map.revision += 1;
    map.attention
        .push(approval("gate-push", "mob-push", "mob-rel", "mobile"));
    let mut tx = rune::Tx::default();
    super::set_map(s, map, &mut tx);
}

#[test]
fn a_press_on_a_profile_flies_to_it_and_its_nodes_become_real() {
    let mut rt = runtime(fixtures::overview_plain);
    assert_eq!(rt.state.page, Page::Mission);
    assert_eq!(rt.state.mission.camera.level, Level::L1);
    assert!(shown(&rt, "mc-far-zlo"), "the overview paints each profile");
    assert!(!shown(&rt, "mc-p-zlo-start"), "no real nodes from far away");
    assert!(shown(&rt, "mc-index"), "the index shows at 1280 pt");
    assert!(shown(&rt, "mc-deck"), "Nova's deck is always there");
    assert!(shown(&rt, "mc-nova"), "with Nova's optic at its left end");
    assert!(
        !shown(&rt, "mc-bar-input"),
        "and no composer until the person asks for one"
    );

    let far_scale = rt.state.mission.camera.k();
    rt.click("mc-ring-zlo");
    settle(&mut rt);
    let m = &rt.state.mission;
    assert_eq!(m.focus.as_deref(), Some("zlo"));
    assert_eq!(m.camera.level, Level::L2);
    assert!(m.camera.k() > far_scale * 1.5, "the camera moved in");
    for key in [
        "mc-p-zlo-start",
        "mc-t-zlo-build",
        "mc-link-zlo-build",
        "mc-plan-zlo-ledger",
        // Idle work is still open work: a node of its own, not a "Parked" pile.
        "mc-p-zlo-old-1",
        "mc-ix-mc-t-zlo-layout",
    ] {
        assert!(shown(&rt, key), "{key} is missing at L2");
    }
    assert!(!shown(&rt, "mc-p-club-page"), "other profiles stay painted");
    assert_eq!(
        super::bar::address(&rt.state).label(),
        "@ZLO",
        "the bar is addressed to the focused profile"
    );
}

#[test]
fn a_press_on_a_node_opens_its_brief_sheet_and_escape_backs_out() {
    let mut rt = runtime(fixtures::focused);
    let before = rt.state.mission.camera.screen_of([0., 0.]);
    rt.click("mc-t-zlo-layout");
    settle(&mut rt);
    let m = &rt.state.mission;
    assert_eq!(m.selected, Some(NodeId::Task("zlo-layout".into())));
    assert_eq!(m.camera.level, Level::L3, "an open node is L3");
    let sheet = m.sheet.as_ref().expect("the sheet is open");
    assert_eq!(sheet.thread.as_deref(), Some("zlo-layout"));
    assert!(!sheet.work, "the brief first, not the transcript");
    assert!(shown(&rt, "mc-sheet"));
    assert!(
        shown(&rt, "mc-sheet-full"),
        "the full thread is one press away"
    );
    assert_eq!(rt.state.page, Page::Mission, "the sheet is over the map");
    assert_eq!(
        rt.state.chat.as_ref().map(|c| c.thread_id.as_str()),
        Some("zlo-layout"),
        "it hosts the thread's own chat"
    );
    // The profile moved into what the sheet leaves free.
    let after = rt.state.mission.camera.screen_of([0., 0.]);
    assert!(
        after[0] < before[0] - 100.,
        "the camera made room: {after:?}"
    );
    assert_eq!(
        super::bar::address(&rt.state).label(),
        "Map layout engine",
        "the bar is addressed to the open task"
    );

    key(&mut rt, Key::Escape);
    settle(&mut rt);
    let m = &rt.state.mission;
    assert!(m.sheet.is_none() && m.selected.is_none());
    assert_eq!(m.focus.as_deref(), Some("zlo"));
    assert_eq!(m.camera.level, Level::L2);
    assert!(!shown(&rt, "mc-sheet"));

    key(&mut rt, Key::Escape);
    settle(&mut rt);
    assert_eq!(rt.state.mission.focus, None);
    assert_eq!(rt.state.mission.camera.level, Level::L1);
    assert_eq!(rt.state.page, Page::Mission, "Esc never leaves the map");

    // A number key flies straight back in; 0 backs out like Esc.
    typed(&mut rt, "3");
    assert_eq!(rt.state.mission.focus.as_deref(), Some("club"));
    typed(&mut rt, "0");
    assert_eq!(rt.state.mission.focus, None);
}

#[test]
fn opening_a_project_reads_that_project_only() {
    let mut rt = runtime(fixtures::overview_plain);
    rt.update(|s, tx| super::open_project(s, "thesis-ch3", tx));
    settle(&mut rt);
    let store = &rt.state.mission.store;
    assert_eq!(
        store.project("thesis-ch3").map(|p| p.state),
        Some(MapProjectState::CompleteRead)
    );
    assert_eq!(
        store.task("mob-pair").map(|t| t.state),
        Some(MapTaskState::NewResult),
        "another profile's result stays unread"
    );
    let reads: Vec<_> = sent(&rt)
        .iter()
        .filter_map(|r| match r {
            Request::MarkRead(r) => Some(r.thread_id.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(reads, ["thesis-ch3"], "one project, by its lead thread");
    assert!(
        shown(&rt, "mc-sheet-outcome"),
        "the brief leads with the outcome"
    );
    assert!(
        shown(&rt, "mc-sheet-settle"),
        "read and finished: it can settle"
    );
}

#[test]
fn a_send_from_the_bar_closes_the_sheet_and_returns_to_the_overview() {
    let mut rt = runtime(fixtures::focused);
    rt.click("mc-t-zlo-layout");
    settle(&mut rt);
    assert_eq!(rt.state.mission.camera.level, Level::L3);

    // Typing anywhere on the map lands in the bar.
    typed(&mut rt, "A");
    assert!(rt.state.mission.bar.input.focused);
    rt.update(|s, _| s.mission.bar.input.replace_text("Also cover the hex seats"));
    rt.update(super::bar::submit);
    settle(&mut rt);
    let m = &rt.state.mission;
    assert!(m.sheet.is_none(), "the sheet closed");
    assert_eq!(m.focus, None);
    assert_eq!(m.camera.level, Level::L1, "back at the overview");
    assert!(m.bar.input.text.is_empty());
    assert_eq!(
        sent(&rt).last(),
        Some(&Request::Message {
            thread_id: "zlo-layout".into(),
            text: "Also cover the hex seats".into(),
        }),
        "the open task got the message"
    );
}

#[test]
fn a_goal_for_a_profile_starts_a_project_and_a_planning_node_appears() {
    let mut rt = runtime(fixtures::overview_plain);
    assert_eq!(super::bar::address(&rt.state).label(), "Nova");
    // `@` picks who it is for.
    typed(&mut rt, "@");
    rt.update(|s, _| s.mission.bar.input.replace_text("@thes Outline chapter 4"));
    rt.update(super::bar::submit);
    settle(&mut rt);
    let Some(Request::Start(start)) = sent(&rt).last() else {
        panic!("no start was sent: {:?}", sent(&rt));
    };
    assert_eq!(start.profile_id, "thesis");
    assert_eq!(start.prompt, "Outline chapter 4");
    assert_eq!(start.origin, MissionOrigin::Person);
    let thesis = rt
        .state
        .mission
        .store
        .map
        .profiles
        .iter()
        .find(|p| p.profile_id == "thesis")
        .expect("thesis");
    assert!(
        thesis
            .projects
            .iter()
            .any(|p| p.state == MapProjectState::Planning && p.title == "Outline chapter 4"),
        "a planning node stands in until the gateway lists it"
    );
    assert_eq!(rt.state.mission.camera.level, Level::L1);

    // With no profile addressed, the words go to Nova.
    rt.update(|s, _| s.mission.bar.input.replace_text("What happened today?"));
    rt.update(super::bar::submit);
    assert_eq!(
        sent(&rt).last(),
        Some(&Request::NovaMessage("What happened today?".into()))
    );
}

#[test]
fn space_walks_what_needs_you_and_marks_it_seen() {
    let mut rt = runtime(fixtures::overview_plain);
    assert!(shown(&rt, "mc-attn-ask-event"), "amber dots are real at L1");
    assert!(
        shown(&rt, "mc-q-ask-event"),
        "and Nova holds the first one up in its deck"
    );
    assert!(
        !shown(&rt, "mc-q-ask-build"),
        "one at a time: the other waits its turn"
    );
    assert!(shown(&rt, "mc-sight"), "Nova's sightline runs to its node");
    // `Right` turns the spotlight to the next; nothing is seen or opened.
    key(&mut rt, Key::Right);
    assert!(shown(&rt, "mc-q-ask-build") && !shown(&rt, "mc-q-ask-event"));
    key(&mut rt, Key::Left);
    assert!(shown(&rt, "mc-q-ask-event"));
    assert_eq!(rt.state.mission.focus, None, "Nova only looked");
    assert_eq!(rt.state.mission.store.unseen().count(), 2);

    typed(&mut rt, " ");
    settle(&mut rt);
    let m = &rt.state.mission;
    assert_eq!(m.focus.as_deref(), Some("club"), "the oldest one first");
    assert_eq!(m.selected, Some(NodeId::Task("club-event".into())));
    assert_eq!(m.camera.level, Level::L3);
    assert_eq!(m.walked.as_deref(), Some("ask-event"));
    assert_eq!(m.store.unseen().count(), 1, "going to it is seeing it");
    assert!(shown(&rt, "mc-attn-ask-event"), "seen, it is still amber");
    assert!(
        sent(&rt).iter().any(|r| matches!(
            r,
            Request::MarkAttention(mark) if mark.source_ref == "ask-event"
        )),
        "the gateway is told it was seen"
    );

    typed(&mut rt, " ");
    settle(&mut rt);
    let m = &rt.state.mission;
    assert_eq!(m.focus.as_deref(), Some("zlo"));
    assert_eq!(m.selected, Some(NodeId::Task("zlo-build".into())));
    assert_eq!(m.store.unseen().count(), 0);

    // Round again: still on the map.
    typed(&mut rt, " ");
    assert_eq!(rt.state.mission.focus.as_deref(), Some("club"));
    assert_eq!(rt.state.page, Page::Mission);
}

#[test]
fn enter_takes_the_recommended_choice_of_a_question() {
    let mut rt = runtime(fixtures::overview_plain);
    typed(&mut rt, " ");
    settle(&mut rt);
    assert_eq!(rt.state.mission.walked.as_deref(), Some("ask-event"));
    let before = sent(&rt).len();
    key(&mut rt, Key::Enter);
    let answers: Vec<_> = sent(&rt)[before..].to_vec();
    // The fixture's question has no run id, so its answer opens the thread;
    // give it one and it is answered through the gate's own command.
    assert!(answers.is_empty(), "no run to answer on: {answers:?}");

    let mut map = fixtures::day();
    map.revision = 9;
    for item in &mut map.attention {
        item.run_id = Some(format!("run-{}", item.source_ref));
    }
    rt.update(|s, tx| super::set_map(s, map, tx));
    rt.update(|s, _| s.mission.walked = Some("ask-build".into()));
    key(&mut rt, Key::Enter);
    assert_eq!(
        sent(&rt).last(),
        Some(&Request::AnswerQuestion {
            thread_id: "zlo-build".into(),
            run_id: "run-ask-build".into(),
            call_id: "ask-build".into(),
            field_id: "q1".into(),
            label: "Ship compact".into(),
        }),
        "the agent's own recommendation, with the item's own field id"
    );
    assert!(
        rt.state
            .mission
            .store
            .map
            .attention
            .iter()
            .all(|a| a.source_ref != "ask-build"),
        "answered, it leaves the queue at once"
    );

    // A question whose form the gateway did not name is not answered blind:
    // its sheet opens, where the whole form is.
    let mut map = fixtures::day();
    map.revision = 10;
    for item in &mut map.attention {
        item.run_id = Some(format!("run-{}", item.source_ref));
        item.question_field_id = None;
    }
    rt.update(|s, tx| super::set_map(s, map, tx));
    rt.update(|s, _| s.mission.walked = Some("ask-build".into()));
    let before = sent(&rt).len();
    key(&mut rt, Key::Enter);
    assert!(
        !sent(&rt)[before..]
            .iter()
            .any(|r| matches!(r, Request::AnswerQuestion { .. })),
        "no field id, no answer from the queue"
    );
    assert!(
        rt.state
            .mission
            .sheet
            .as_ref()
            .is_some_and(|x| x.thread.as_deref() == Some("zlo-build")),
        "the task's sheet opens instead"
    );
}

#[test]
fn keep_pins_the_project_on_its_gateway_and_unpins_it_again() {
    let mut rt = runtime(fixtures::overview_plain);
    let thread = rt
        .state
        .mission
        .store
        .project("thesis-ch3")
        .expect("on the map")
        .lead_thread_id
        .clone();
    rt.update(|s, _| super::toggle_keep(s, "thesis-ch3"));
    assert!(rt.state.mission.store.project("thesis-ch3").unwrap().keep);
    assert_eq!(
        sent(&rt).last(),
        Some(&Request::Keep {
            thread_id: thread.clone(),
            keep: true,
        }),
        "kept here at once, and pinned where the thread lives"
    );
    rt.update(|s, _| super::toggle_keep(s, "thesis-ch3"));
    assert_eq!(
        sent(&rt).last(),
        Some(&Request::Keep {
            thread_id: thread,
            keep: false,
        })
    );
    // A project that is not on the map asks nothing of anybody.
    let before = sent(&rt).len();
    rt.update(|s, _| super::toggle_keep(s, "no-such-project"));
    assert_eq!(sent(&rt).len(), before);
}

#[test]
fn the_map_is_framed_under_everything_novas_deck_shows() {
    let mut rt = runtime(fixtures::overview_plain);
    // Rings beside Nova may rise into the top corners; the highest ring
    // under Nova's keep-clear zone clears the deck.
    let highest = |rt: &Runtime<State>| {
        let m = &rt.state.mission;
        let [l, r] = super::stage_edges(&rt.state);
        let half = super::layout::NOVA_ZONE[0] / 2.;
        let zone = [(l + r) / 2. - half, (l + r) / 2. + half];
        m.placed
            .profiles
            .iter()
            .filter(|pp| {
                let x0 = m.camera.screen_of([pp.center[0] - pp.radius, 0.])[0];
                let x1 = m.camera.screen_of([pp.center[0] + pp.radius, 0.])[0];
                x1 > zone[0] && x0 < zone[1]
            })
            .map(|pp| m.camera.screen_of([pp.center[0], pp.center[1] - pp.radius])[1])
            .fold(f32::MAX, f32::min)
    };
    let room = |rt: &Runtime<State>| super::nova::room(&rt.state, 0.);
    assert!(
        highest(&rt) >= room(&rt) - 1.,
        "the highest ring clears the deck and its spotlight"
    );
    let plain = room(&rt);
    assert!(plain > 150., "the spotlight has its room: {plain}");
    // Nova proposes a start: the deck holds it up, and the map stays under.
    rt.update(|s, _| {
        s.mission.queue.confirm = Some(super::queue::Confirm {
            start: zlo_client::mission::MissionPendingStart {
                profile_id: "club".into(),
                prompt: "Send the 12 sponsor emails that are drafted.".into(),
                goal: None,
            },
            message: Some("Nova proposed this.".into()),
        });
        super::reframe(s);
    });
    rt.frame(1. / 60.);
    assert!(shown(&rt, "mc-confirm"));
    assert!(room(&rt) >= plain);
    assert!(highest(&rt) >= room(&rt) - 1., "rings stay under the deck");
    // A toast takes its line too.
    let with_card = room(&rt);
    rt.update(|s, _| {
        s.mission.toast = Some(super::Toast {
            text: "Settled".into(),
            undo: true,
            retry: None,
            until: None,
        });
    });
    assert!(room(&rt) > with_card);
    // With nothing waiting the deck is one line, and the map has the room.
    rt.update(|s, _| {
        s.mission.toast = None;
        s.mission.queue.confirm = None;
        s.mission.store.map.attention.clear();
        super::reframe(s);
    });
    assert!(
        room(&rt) < with_card,
        "quiet Nova is its ask line and its offers: less than a decision takes"
    );
}

#[test]
fn enter_on_an_approval_does_nothing_until_a_button_is_pressed() {
    let mut rt = runtime(with_approval);
    // Walk to the approval: it is the third stop.
    for _ in 0..3 {
        typed(&mut rt, " ");
        settle(&mut rt);
    }
    assert_eq!(rt.state.mission.walked.as_deref(), Some("gate-push"));
    let gates = |rt: &Runtime<State>| {
        sent(rt)
            .iter()
            .filter(|r| matches!(r, Request::ResolveGate { .. }))
            .count()
    };
    for _ in 0..3 {
        key(&mut rt, Key::Enter);
    }
    assert_eq!(gates(&rt), 0, "Enter never answers an approval");
    assert!(
        rt.state
            .mission
            .store
            .map
            .attention
            .iter()
            .any(|a| a.source_ref == "gate-push"),
        "it is still waiting"
    );
    assert_eq!(rt.state.page, Page::Mission, "and Enter went nowhere else");

    // The same holds for every kind that forbids a default, whatever a
    // gateway (or a poisoned payload) marks as recommended.
    for kind in [
        AttentionKind::Approval,
        AttentionKind::CliApproval,
        AttentionKind::SignIn,
        AttentionKind::Secret,
        AttentionKind::LinkComputer,
    ] {
        let mut item = approval("x", "mob-push", "mob-rel", "mobile");
        item.kind = kind;
        item.choices[0].recommended = true;
        assert!(
            super::queue::enter_choice(&item).is_none(),
            "{kind:?} must have no Enter choice"
        );
    }
    for kind in [
        AttentionKind::Question,
        AttentionKind::CheckFailed,
        AttentionKind::Broken,
    ] {
        let mut item = approval("x", "mob-push", "mob-rel", "mobile");
        item.kind = kind;
        assert!(
            super::queue::enter_choice(&item).is_none(),
            "{kind:?}: nothing recommended, nothing taken"
        );
        item.choices[1].recommended = true;
        assert_eq!(
            super::queue::enter_choice(&item).map(|c| c.id.as_str()),
            Some("always_allow")
        );
    }

    // A press on its button is what answers it, through the gate's command.
    rt.click("mc-q-gate-push-approve_once");
    assert_eq!(
        sent(&rt).last(),
        Some(&Request::ResolveGate {
            thread_id: "mob-push".into(),
            run_id: "run-push".into(),
            gate_ref: "gate-push".into(),
            decision: Decision::Approve { always: false },
        })
    );
}

#[test]
fn nova_can_suggest_on_a_question_and_never_on_an_approval() {
    let mut rt = runtime(with_approval);
    let surface = |source: &str| MissionPresentDirective {
        action: MissionPresentAction::SurfaceDecision,
        profile_id: None,
        thread_id: None,
        attention_ref: Some(source.into()),
        nova_suggestion: Some("c1".into()),
        pending_start: None,
        message: None,
    };
    rt.update(|s, tx| super::live::present(s, &surface("ask-build"), tx));
    rt.frame(1. / 60.);
    let item = |rt: &Runtime<State>, source: &str| {
        rt.state
            .mission
            .store
            .map
            .attention
            .iter()
            .find(|a| a.source_ref == source)
            .cloned()
            .expect("item")
    };
    let ask = item(&rt, "ask-build");
    assert_eq!(
        super::queue::suggestion(&rt.state, &ask).map(|c| c.label.as_str()),
        Some("Hold both"),
        "Nova's word sits beside the question"
    );
    assert_eq!(
        super::queue::enter_choice(&ask).map(|c| c.id.as_str()),
        Some("c0"),
        "and is never what Enter takes"
    );
    assert!(shown(&rt, "mc-q-ask-build-nova"));

    let mut directive = surface("gate-push");
    directive.nova_suggestion = Some("approve_once".into());
    rt.update(|s, tx| super::live::present(s, &directive, tx));
    rt.frame(1. / 60.);
    let gate = item(&rt, "gate-push");
    assert!(super::queue::suggestion(&rt.state, &gate).is_none());
    assert!(!rt.state.mission.queue.suggested.contains_key("gate-push"));
    assert!(!shown(&rt, "mc-q-gate-push-nova"));
    let before = sent(&rt).len();
    key(&mut rt, Key::Enter);
    assert!(
        !sent(&rt)[before..]
            .iter()
            .any(|r| matches!(r, Request::ResolveGate { .. })),
        "surfaced by Nova, an approval still takes a click"
    );
}

#[test]
fn a_start_nova_proposes_waits_for_the_person() {
    let mut rt = runtime(fixtures::overview_plain);
    let directive = MissionPresentDirective {
        action: MissionPresentAction::ConfirmStart,
        profile_id: None,
        thread_id: None,
        attention_ref: None,
        nova_suggestion: None,
        pending_start: Some(MissionPendingStart {
            profile_id: "club".into(),
            prompt: "Send the sponsor emails".into(),
            goal: None,
        }),
        message: None,
    };
    rt.update(|s, tx| super::live::present(s, &directive, tx));
    rt.frame(1. / 60.);
    assert!(shown(&rt, "mc-confirm"), "Nova holds its proposal up");
    key(&mut rt, Key::Enter);
    assert!(
        !sent(&rt).iter().any(|r| matches!(r, Request::Start(_))),
        "nothing starts on Enter"
    );
    rt.click("mc-confirm-start");
    let Some(Request::Start(start)) = sent(&rt).last() else {
        panic!("the start was not sent");
    };
    assert_eq!(start.origin, MissionOrigin::Nova);
    assert!(start.confirmed);
    assert!(rt.state.mission.queue.confirm.is_none());
}

#[test]
fn the_spotlight_folds_to_a_count_while_the_person_types() {
    let mut rt = runtime(fixtures::overview_plain);
    assert!(shown(&rt, "mc-q-ask-event"));
    assert!(
        !shown(&rt, "mc-deck-command"),
        "no field while Nova watches"
    );
    typed(&mut rt, "S");
    rt.frame(1. / 60.);
    assert!(rt.state.mission.bar.commanding());
    assert!(shown(&rt, "mc-deck-command") && shown(&rt, "mc-bar-input"));
    assert!(shown(&rt, "mc-deck-waiting"), "the count stays in the deck");
    assert!(!shown(&rt, "mc-q-ask-event"));
    assert!(!shown(&rt, "mc-sight"), "and the sightline lets go");
    // Esc hands the keys back and the spotlight returns.
    key(&mut rt, Key::Escape);
    rt.update(|s, _| s.mission.bar.input.replace_text(""));
    rt.frame(1. / 60.);
    assert!(shown(&rt, "mc-q-ask-event"));
    assert!(!shown(&rt, "mc-deck-command"));
    // `/` opens the command line with nothing in it.
    typed(&mut rt, "/");
    assert!(rt.state.mission.bar.input.focused);
    assert!(rt.state.mission.bar.input.text.is_empty());
    assert!(shown(&rt, "mc-bar-input"));
}

#[test]
fn identical_approvals_in_one_project_are_one_card() {
    let mut rt = runtime(fixtures::overview);
    // Nova holds one thing up at a time: step to the approvals.
    for _ in 0..3 {
        if !shown(&rt, "mc-q-gate-bash-0") {
            rt.click("mc-deck-next");
            rt.frame(1. / 60.);
        }
    }
    assert!(
        shown(&rt, "mc-q-gate-bash-0"),
        "three approvals, one signal"
    );
    assert!(!shown(&rt, "mc-q-gate-bash-1"));
    rt.click("mc-q-gate-bash-0-allow");
    let allowed: Vec<_> = sent(&rt)
        .iter()
        .filter_map(|r| match r {
            Request::ResolveGate {
                gate_ref, decision, ..
            } => Some((gate_ref.as_str(), *decision)),
            _ => None,
        })
        .collect();
    let once = Decision::Approve { always: false };
    assert_eq!(
        allowed,
        [
            ("gate-bash-0", once),
            ("gate-bash-1", once),
            ("gate-bash-2", once)
        ],
        "one press answers the stack"
    );
}

#[test]
fn settle_shows_an_undo_toast_and_mod_z_restores_the_project() {
    let mut rt = runtime(fixtures::focused);
    rt.update(|s, tx| super::focus_profile(s, "thesis", tx));
    rt.update(|s, _| super::mark_read(s, "thesis-ch3"));
    settle(&mut rt);
    assert!(shown(&rt, "mc-p-thesis-ch3"));
    rt.update(|s, _| s.mission.cursor = Some(NodeId::Project("thesis-ch3".into())));
    // `e` settles the read project under the cursor.
    typed(&mut rt, "e");
    rt.update(|s, _| {
        super::finish_settle(s);
    });
    rt.frame(1. / 60.);
    assert!(rt.state.mission.store.project("thesis-ch3").is_none());
    assert!(!shown(&rt, "mc-p-thesis-ch3"), "it left the map");
    let toast = rt.state.mission.toast.as_ref().expect("a toast");
    assert_eq!(toast.text, "Settled 'Chapter 3 draft'");
    assert!(toast.undo);
    assert!(shown(&rt, "mc-toast") && shown(&rt, "mc-toast-undo"));
    let settles = |rt: &Runtime<State>| -> Vec<bool> {
        sent(rt)
            .iter()
            .filter_map(|r| match r {
                Request::Settle(r) => Some(r.settle),
                _ => None,
            })
            .collect()
    };
    assert_eq!(settles(&rt), [true]);

    command(&mut rt, 'z');
    rt.frame(1. / 60.);
    assert!(rt.state.mission.store.project("thesis-ch3").is_some());
    assert!(shown(&rt, "mc-p-thesis-ch3"), "it is back on the map");
    assert!(rt.state.mission.toast.is_none());
    assert_eq!(settles(&rt), [true, false], "the gateway is told both ways");
}

#[test]
fn unread_work_never_settles_and_read_work_settles_when_its_hours_are_up() {
    let mut rt = runtime(fixtures::overview_plain);
    let hours = rt.state.prefs.mission_settle_hours;
    assert!(
        rt.state.mission.store.next_auto_settle(hours).is_none(),
        "nothing read, nothing due"
    );
    rt.update(|s, _| super::mark_read(s, "thesis-ch3"));
    let (id, at) = rt
        .state
        .mission
        .store
        .next_auto_settle(hours)
        .expect("read work is due later");
    assert_eq!(id, "thesis-ch3");
    assert_eq!(at, fixtures::NOW + i64::from(hours) * 3_600_000);
    // A kept project never settles by itself.
    rt.update(|s, _| super::toggle_keep(s, "thesis-ch3"));
    assert!(rt.state.mission.store.next_auto_settle(hours).is_none());
    rt.update(|s, _| super::toggle_keep(s, "thesis-ch3"));
    // Its hours pass: the timer settles it, with the same toast and undo.
    rt.update(|s, _| {
        s.fixture = false;
        s.mission.clock_ms = Some(at + 1);
    });
    rt.frame(1. / 60.);
    assert!(rt.state.mission.store.project("thesis-ch3").is_none());
    assert!(rt.state.mission.toast.as_ref().is_some_and(|t| t.undo));
}

#[test]
fn a_press_on_a_profile_core_opens_its_ledger() {
    let mut rt = runtime(fixtures::focused);
    rt.click("mc-core-zlo");
    settle(&mut rt);
    let ledger = rt.state.mission.ledger.as_ref().expect("the ledger opened");
    assert_eq!(ledger.profile_id, "zlo");
    assert!(shown(&rt, "mc-ledger"));
    let Some(Request::Ledger { request, asked }) = sent(&rt).last().cloned() else {
        panic!("no page was asked for");
    };
    assert_eq!(request.profile_id, "zlo");
    assert!(request.cursor.is_none() && request.query.is_none());

    // The fixture's own page is there at once: never a blank panel.
    assert!(
        rt.state
            .mission
            .ledger
            .as_ref()
            .is_some_and(|l| !l.loading && l.rows.len() == 6)
    );

    // A page lands; an older query's page is dropped.
    let page = |rows| zlo_client::mission::MissionLedgerPage {
        rows,
        next_cursor: Some("next".into()),
        total_count: 9,
    };
    rt.update(|s, _| {
        super::ledger::landed(s, "zlo", asked - 1, false, Ok(page(Vec::new())));
    });
    assert_eq!(
        rt.state.mission.ledger.as_ref().map(|l| l.rows.len()),
        Some(6),
        "an older query's empty page changed nothing"
    );
    rt.update(|s, _| {
        super::ledger::landed(
            s,
            "zlo",
            asked,
            false,
            Ok(page(fixtures::ledger_rows("zlo"))),
        );
    });
    rt.update(|_, _| {});
    settle(&mut rt);
    assert_eq!(
        rt.state.mission.ledger.as_ref().map(|l| l.rows.len()),
        Some(6)
    );
    assert!(shown(&rt, "mc-ledger-zlo-settled-1"));

    // Reopen puts it back on the map through the settle command.
    rt.click("mc-ledger-zlo-settled-1-reopen");
    assert_eq!(
        sent(&rt).last(),
        Some(&Request::Settle(
            zlo_client::mission::MissionSettleRequest {
                thread_ids: vec!["zlo-settled-1".into()],
                settle: false,
            }
        ))
    );
    key(&mut rt, Key::Escape);
    assert!(rt.state.mission.ledger.is_none(), "Esc closes it");
    assert_eq!(rt.state.mission.focus.as_deref(), Some("zlo"));

    // `l` opens it from the keyboard.
    typed(&mut rt, "l");
    assert!(rt.state.mission.ledger.is_some());
}

#[test]
fn idle_work_stays_on_the_map_until_it_is_settled() {
    // The gateway lists a project nobody prompted for two days apart, as
    // parked. It is still open: it keeps its node, says "Idle", and goes on
    // or settles from its own sheet.
    let mut rt = runtime(fixtures::focused);
    assert!(!shown(&rt, "mc-parked-zlo"), "nothing is piled away");
    assert!(shown(&rt, "mc-p-zlo-old-1") && shown(&rt, "mc-p-zlo-old-2"));
    let store = &rt.state.mission.store;
    assert!(
        store
            .map
            .profiles
            .iter()
            .all(|p| p.parked_projects.is_empty())
    );
    assert!(store.can_settle("zlo-old-1"));
    rt.click("mc-p-zlo-old-1");
    settle(&mut rt);
    assert!(shown(&rt, "mc-sheet-resume"));
    rt.click("mc-sheet-resume");
    assert_eq!(
        sent(&rt).last(),
        Some(&Request::Continue {
            thread_id: "zlo-old-1".into(),
            run_id: None,
        })
    );
}

#[test]
fn a_thread_on_another_computer_opens_there_and_never_on_this_one() {
    // Asking this computer's gateway for a thread that lives on a linked
    // one is a 404. The map knows where it runs, so it asks there; when
    // that computer is not one this app can open, it says so.
    let mut rt = runtime(fixtures::focused);
    let env = zlo_client::mission::MapEnvironment {
        environment_id: "env-fedora".into(),
        label: "fedora".into(),
        reachable: true,
    };
    for profile in &mut rt.state.mission.store.map.profiles {
        for project in &mut profile.projects {
            for task in &mut project.tasks {
                if task.thread_id == "zlo-build" {
                    task.runs_on = Some(env.clone());
                }
            }
        }
    }
    super::open_thread(&mut rt.state, "zlo-build");
    rt.frame(1. / 60.);
    let s = &rt.state;
    assert_eq!(s.page, crate::state::Page::Mission, "nothing opened here");
    assert!(s.chat.is_none(), "this gateway was never asked for it");
    let said = s.mission.toast.as_ref().map(|t| t.text.as_str());
    assert!(said.is_some_and(|t| t.contains("fedora")), "{said:?}");
}

#[test]
fn nova_opens_in_a_sheet_and_escape_leaves_it_running() {
    let mut rt = runtime(fixtures::overview_plain);
    command(&mut rt, 'n');
    assert!(rt.state.mission.sheet.as_ref().is_some_and(|x| x.nova));
    assert!(
        sent(&rt).contains(&Request::NovaThread),
        "its thread is made on first use"
    );
    assert_eq!(super::bar::address(&rt.state).label(), "Nova");
    key(&mut rt, Key::Escape);
    assert!(rt.state.mission.sheet.is_none());
    assert!(
        !sent(&rt)
            .iter()
            .any(|r| matches!(r, Request::Continue { .. } | Request::Settle(_))),
        "closing the sheet sends nothing about a run"
    );
}

#[test]
fn the_index_is_walked_with_the_keyboard() {
    let mut rt = runtime(fixtures::overview_plain);
    key(&mut rt, Key::Down);
    key(&mut rt, Key::Down);
    assert_eq!(
        rt.state.mission.cursor,
        Some(NodeId::Profile("mobile".into()))
    );
    key(&mut rt, Key::Enter);
    settle(&mut rt);
    assert_eq!(rt.state.mission.focus.as_deref(), Some("mobile"));
    // Its projects and tasks are rows now.
    key(&mut rt, Key::Tab);
    assert_eq!(
        rt.state.mission.cursor,
        Some(NodeId::Project("mob-rel".into()))
    );
    key(&mut rt, Key::Tab);
    key(&mut rt, Key::Enter);
    assert_eq!(
        rt.state.mission.selected,
        Some(NodeId::Task("mob-pair".into()))
    );
    // Opening a project's task reads the project: the new result dims.
    assert_eq!(
        rt.state.mission.store.task("mob-pair").map(|t| t.state),
        Some(MapTaskState::Done)
    );
}

/// No frame drawn, nothing animating, and no wake asked for by the map (the
/// rest of the app keeps its own slow deadlines, such as the idle check).
fn assert_idle(rt: &mut Runtime<State>, why: &str) {
    settle(rt);
    for _ in 0..30 {
        assert!(!rt.frame(1. / 60.), "{why}: an idle map drew a frame");
    }
    assert!(!rt.animating(), "{why}: something is still animating");
    assert_eq!(
        rt.state.mission.wake, None,
        "{why}: the map asked for a wake"
    );
    let soon = std::time::Duration::from_secs(1);
    assert!(
        rt.next_wake().is_none_or(|w| w > soon),
        "{why}: a paced loop is still running"
    );
}

#[test]
fn an_idle_map_asks_for_no_frames_and_no_wake() {
    for fill in [
        fixtures::overview as fn(&mut State),
        fixtures::focused,
        fixtures::crowded,
        fixtures::ceilings,
        fixtures::first_run,
        fixtures::sheet_decision,
        fixtures::sheet_result,
        fixtures::nova,
        fixtures::ledger,
    ] {
        let mut rt = runtime(fill);
        // The window goes to the background: nothing may loop.
        rt.update(|s, tx| crate::window_focus(s, false, tx));
        assert_idle(&mut rt, "in the background");
    }
}

#[test]
fn the_ping_runs_only_while_something_is_unseen() {
    let mut rt = runtime(fixtures::overview_plain);
    rt.update(|s, tx| crate::window_focus(s, true, tx));
    settle(&mut rt);
    assert!(shown(&rt, "mc-attn-ask-build-ping"), "unseen: it pings");
    assert!(
        !rt.animating(),
        "the ping is a still ring: unseen without moving"
    );

    // Both seen: the dots stay amber and the map rests, window in front.
    typed(&mut rt, " ");
    typed(&mut rt, " ");
    key(&mut rt, Key::Escape);
    key(&mut rt, Key::Escape);
    assert_eq!(rt.state.mission.store.unseen().count(), 0);
    assert!(!shown(&rt, "mc-attn-ask-build-ping"));
    assert!(shown(&rt, "mc-attn-ask-build-dot"));
    assert_idle(&mut rt, "everything seen");
}

#[test]
fn a_live_verb_lands_without_a_fetch_and_a_new_task_grows_in() {
    let mut rt = runtime(fixtures::focused);
    let hint = MissionHintEvent {
        revision: 2,
        kind: MissionHintKind::Activity,
        thread_ids: vec!["zlo-layout".into()],
        live_verb: Some(MissionLiveVerb {
            thread_id: "zlo-layout".into(),
            verb: "Editing layout.rs".into(),
            activity_seq: 9,
        }),
        present: None,
    };
    let mut refetch = true;
    rt.update(|s, _| refetch = super::apply_hint(s, &hint));
    rt.frame(1. / 60.);
    assert!(!refetch, "an activity hint is applied in place");
    let verb = rt.state.mission.store.task("zlo-layout");
    assert_eq!(
        verb.and_then(|t| t.live_verb.as_deref()),
        Some("Editing layout.rs")
    );
    assert_eq!(verb.map(|t| t.activity_seq), Some(9));

    // Structure, attention and outcomes ask for a read; so does a gap.
    for kind in [
        MissionHintKind::Structure,
        MissionHintKind::Attention,
        MissionHintKind::Outcome,
    ] {
        let hint = MissionHintEvent {
            revision: 3,
            kind,
            thread_ids: Vec::new(),
            live_verb: None,
            present: None,
        };
        rt.update(|s, _| refetch = super::apply_hint(s, &hint));
        assert!(refetch, "{kind:?} must refetch");
    }
    let gap = MissionHintEvent {
        revision: 40,
        kind: MissionHintKind::Activity,
        thread_ids: Vec::new(),
        live_verb: None,
        present: None,
    };
    rt.update(|s, _| refetch = super::apply_hint(s, &gap));
    assert!(refetch, "a skipped revision must refetch");

    // A map with one more task: structure lands at once, the node springs.
    let mut map = fixtures::day();
    map.revision = 41;
    map.profiles[0].projects[1].tasks.push(fixtures::task(
        "zlo-hit",
        "Hit testing",
        MapTaskState::Queued,
    ));
    rt.update(|s, tx| super::set_map(s, map, tx));
    rt.frame(1. / 60.);
    assert!(shown(&rt, "mc-t-zlo-hit"), "the new task is on the map");
    assert!(
        rt.animating() || rt.next_wake().is_some(),
        "and it grows in"
    );
    assert_eq!(rt.state.mission.focus.as_deref(), Some("zlo"), "focus kept");
    rt.update(|s, tx| crate::window_focus(s, false, tx));
    assert_idle(&mut rt, "after the entrance");
}

#[test]
fn nova_can_fly_the_camera_and_open_a_sheet() {
    let mut rt = runtime(fixtures::overview_plain);
    let directive = |action, profile: Option<&str>, thread: Option<&str>| MissionPresentDirective {
        action,
        profile_id: profile.map(str::to_string),
        thread_id: thread.map(str::to_string),
        attention_ref: None,
        nova_suggestion: None,
        pending_start: None,
        message: None,
    };
    let fly = directive(MissionPresentAction::FlyToProfile, Some("research"), None);
    rt.update(|s, tx| super::live::present(s, &fly, tx));
    settle(&mut rt);
    assert_eq!(rt.state.mission.focus.as_deref(), Some("research"));
    let project = directive(
        MissionPresentAction::FlyToProject,
        None,
        Some("club-drafts"),
    );
    rt.update(|s, tx| super::live::present(s, &project, tx));
    settle(&mut rt);
    assert_eq!(rt.state.mission.focus.as_deref(), Some("club"));
    assert_eq!(
        rt.state.mission.cursor,
        Some(NodeId::Project("club-sponsors".into()))
    );
    let open = directive(MissionPresentAction::OpenSheet, None, Some("thesis-ch3"));
    rt.update(|s, tx| super::live::present(s, &open, tx));
    settle(&mut rt);
    assert_eq!(
        rt.state
            .mission
            .sheet
            .as_ref()
            .and_then(|x| x.thread.as_deref()),
        Some("thesis-ch3")
    );
}

#[test]
fn a_linked_computers_work_joins_the_same_seat() {
    let mut rt = runtime(fixtures::overview_plain);
    let local = fixtures::day();
    // The linked box has the same ZLO profile with one project of its own,
    // and a profile this Mac does not have.
    let mut theirs = fixtures::empty();
    theirs.profiles.truncate(1);
    theirs.profiles[0].projects.push(fixtures::project(
        "box-bench",
        "Benchmark on Linux",
        MapProjectState::Open,
        vec![fixtures::task(
            "box-run",
            "Run the suite",
            MapTaskState::Working,
        )],
    ));
    theirs
        .profiles
        .push(fixtures::profile("boxonly", "Fedora chores", 1, Vec::new()));
    rt.update(|s, tx| super::live::take(s, None, "Mac", true, local, tx));
    rt.update(|s, tx| {
        super::live::take(s, Some("fedora".into()), "Fedora", true, theirs.clone(), tx)
    });
    rt.frame(1. / 60.);
    let map = &rt.state.mission.store.map;
    assert_eq!(
        map.profiles
            .iter()
            .filter(|p| p.profile_id == "zlo")
            .count(),
        1,
        "the same profile is one seat"
    );
    assert!(map.profiles.iter().any(|p| p.profile_id == "boxonly"));
    let project = rt.state.mission.store.project("box-bench").expect("merged");
    let on = |env: &Option<MapEnvironment>| env.as_ref().map(|e| (e.label.clone(), e.reachable));
    assert_eq!(on(&project.runs_on), Some(("Fedora".into(), true)));
    assert_eq!(
        on(&rt
            .state
            .mission
            .store
            .task("box-run")
            .expect("task")
            .runs_on),
        Some(("Fedora".into(), true))
    );
    assert!(
        rt.state
            .mission
            .store
            .project("zlo-start")
            .expect("local")
            .runs_on
            .is_none(),
        "this computer's work carries no mark"
    );

    // The box goes away: its nodes stay, marked unreachable, and nothing
    // like a banner is added.
    rt.update(|s, tx| super::live::take(s, Some("fedora".into()), "Fedora", false, theirs, tx));
    rt.frame(1. / 60.);
    let project = rt.state.mission.store.project("box-bench").expect("kept");
    assert_eq!(on(&project.runs_on), Some(("Fedora".into(), false)));
    assert!(rt.state.mission.toast.is_none());
    for key in ["reconnect-band", "mc-reconnect", "connection-band"] {
        assert!(!shown(&rt, key));
    }
}

#[test]
fn zooming_moves_live_values_and_commits_only_at_a_level_change() {
    let mut rt = runtime(fixtures::overview_plain);
    let at = (700., 420.);
    let wheel = |rt: &mut Runtime<State>, dy: f32| {
        let mods = Mods {
            cmd: true,
            ..Mods::default()
        };
        let ev = rune::WheelEvent::new(0., dy).at(at.0, at.1).mods(mods);
        rt.wheel_event(ev);
        rt.frame(1. / 60.);
    };
    let before = rt.state.mission.camera.orbit_zoom();
    wheel(&mut rt, 20.);
    let after = rt.state.mission.camera.orbit_zoom();
    assert!(after > before, "the wheel zooms in");
    assert_eq!(
        rt.state.mission.camera.level,
        Level::L1,
        "still the overview"
    );
    assert!(!shown(&rt, "mc-p-zlo-start"));
    // Far enough in, the frontmost planet opens at L2.
    for _ in 0..24 {
        wheel(&mut rt, 20.);
    }
    assert_eq!(rt.state.mission.camera.level, Level::L2);
    assert!(rt.state.mission.focus.is_some());
    // Back out past the lower threshold.
    for _ in 0..40 {
        wheel(&mut rt, -20.);
    }
    assert_eq!(rt.state.mission.camera.level, Level::L1);
    assert_eq!(rt.state.mission.focus, None);
}

#[test]
fn a_crowded_map_has_a_section_strip_that_narrows_it() {
    let mut rt = runtime(fixtures::crowded);
    assert!(shown(&rt, "mc-sections"));
    assert!(shown(&rt, "mc-ring-c00") && shown(&rt, "mc-ring-c01"));
    rt.click("mc-section-chip-Study");
    settle(&mut rt);
    assert_eq!(rt.state.mission.section.as_deref(), Some("Study"));
    assert!(shown(&rt, "mc-ring-c01"), "Thesis is in Study");
    assert!(!shown(&rt, "mc-ring-c00"), "ZLO is in Work");
    rt.click("mc-section-chip-All");
    settle(&mut rt);
    assert!(shown(&rt, "mc-ring-c00"));
    // Seven profiles need no strip.
    let rt = runtime(fixtures::overview_plain);
    assert!(!shown(&rt, "mc-sections"));
}
