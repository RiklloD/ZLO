//! What waits on the person: how it is answered, and what no key may ever
//! answer for them.

use ironclaw_host_api::agent_plan::QuestionValue;
use rune::Key;
use zlo_client::mission::{
    MissionOrigin, MissionPendingStart, MissionPresentAction, MissionPresentDirective,
};

use super::super::live::{Decision, Request, present};
use super::super::{fixtures, queue};
use super::*;

/// The kinds a default is never allowed on.
const GUARDED: [AttentionKind; 5] = [
    AttentionKind::Approval,
    AttentionKind::CliApproval,
    AttentionKind::SignIn,
    AttentionKind::Secret,
    AttentionKind::LinkComputer,
];

fn waits(rt: &Runtime<State>, source: &str) -> bool {
    let all = &rt.state.mission.store.map.attention;
    all.iter().any(|a| a.source_ref == source)
}

/// The day's questions, each with the run that asked it.
fn questions() -> Vec<AttentionItem> {
    let mut items = fixtures::day().attention;
    for item in &mut items {
        item.run_id = Some(format!("run-{}", item.source_ref));
    }
    items
}

fn directive(action: MissionPresentAction) -> MissionPresentDirective {
    MissionPresentDirective {
        action,
        profile_id: None,
        thread_id: None,
        attention_ref: None,
        nova_suggestion: None,
        pending_start: None,
        message: None,
        place: None,
        file: None,
    }
}

#[test]
fn enter_takes_the_agents_own_recommendation_on_a_question() {
    let mut rt = runtime(waiting(questions()));
    typed(&mut rt, " ");
    assert_eq!(rt.state.mission.walked.as_deref(), Some("ask-event"));
    key(&mut rt, Key::Enter);
    let Some(Request::AnswerQuestion {
        call_id,
        field_id,
        value,
        run_id,
        ..
    }) = sent(&rt).last()
    else {
        panic!("no answer was sent: {:?}", sent(&rt));
    };
    assert_eq!((call_id.as_str(), field_id.as_str()), ("ask-event", "q1"));
    assert_eq!(run_id, "run-ask-event");
    assert_eq!(
        value,
        &QuestionValue::Choices(vec!["Mark it Planned".into()])
    );
    assert!(!waits(&rt, "ask-event"), "answered, it leaves at once");

    // A question whose form the gateway did not name is not answered blind:
    // its sheet opens, where the whole form is.
    let mut items = questions();
    items.iter_mut().for_each(|a| a.question_field_id = None);
    let mut rt = runtime(waiting(items));
    typed(&mut rt, " ");
    key(&mut rt, Key::Enter);
    assert!(waits(&rt, "ask-event"));
    let answered = |r: &Request| matches!(r, Request::AnswerQuestion { .. });
    assert!(!sent(&rt).iter().any(answered));
    let sheet = rt.state.mission.sheet.as_ref().expect("its sheet");
    assert_eq!(sheet.thread.as_deref(), Some("club-event"));
}

#[test]
fn no_key_ever_answers_an_approval() {
    for kind in GUARDED {
        // A poisoned payload marks one as recommended and as Nova's advice.
        let mut item = approval("gate-push");
        item.kind = kind;
        item.choices[0].recommended = true;
        item.nova_suggestion = Some("approve_once".into());
        assert!(queue::enter_choice(&item).is_none(), "{kind:?}");

        // On the overview, up close, walked to: nothing on the keyboard.
        for walked in [false, true] {
            let mut rt = runtime(waiting(vec![item.clone()]));
            assert!(queue::suggestion(&rt.state, &item).is_none());
            if walked {
                typed(&mut rt, " ");
                assert_eq!(rt.state.mission.walked.as_deref(), Some("gate-push"));
            }
            for press in ["1", "2", "3", "e", "r"] {
                typed(&mut rt, press);
                key(&mut rt, Key::Enter);
                key(&mut rt, Key::Escape);
            }
            assert!(waits(&rt, "gate-push"), "a key answered {kind:?}");
            let answered = |r: &Request| {
                matches!(
                    r,
                    Request::ResolveGate { .. } | Request::DeclineAgentAsk { .. }
                )
            };
            assert!(!sent(&rt).iter().any(answered), "{kind:?}");
        }
        let rt = runtime(waiting(vec![item.clone()]));
        let default = |a: &queue::Answer| a.default;
        assert!(
            !queue::answers(&rt.state, &[item]).iter().any(default),
            "{kind:?} has a preselected answer"
        );
    }
}

#[test]
fn a_press_on_an_approvals_button_answers_it_through_the_gate() {
    for (choice, decision) in [
        ("approve_once", Decision::Approve { always: false }),
        ("always_allow", Decision::Approve { always: true }),
        ("deny", Decision::Decline),
    ] {
        let mut rt = runtime(waiting(vec![approval("gate-push")]));
        rt.click(&format!("mc-q-gate-push-{choice}"));
        rt.frame(TICK);
        assert_eq!(
            sent(&rt).last(),
            Some(&Request::ResolveGate {
                thread_id: "mob-push".into(),
                run_id: "run-push".into(),
                gate_ref: "gate-push".into(),
                decision,
            })
        );
        assert!(!waits(&rt, "gate-push"));
    }
}

#[test]
fn approvals_of_one_tool_are_answered_together_or_one_by_one() {
    let stack: Vec<_> = ["g0", "g1", "g2"].map(approval).into();
    let gates = |rt: &Runtime<State>| -> Vec<String> {
        sent(rt)
            .iter()
            .filter_map(|r| match r {
                Request::ResolveGate { gate_ref, .. } => Some(gate_ref.clone()),
                _ => None,
            })
            .collect()
    };
    let mut rt = runtime(waiting(stack.clone()));
    assert_eq!(queue::stacks(&rt.state).len(), 1, "one thing to look at");
    assert!(!shown(&rt, "mc-q-g1-approve_once"));
    assert_eq!(
        queue::headline(&rt.state, &queue::stacks(&rt.state)[0]),
        "Run these three commands?"
    );
    rt.click("mc-q-g0-approve_once");
    assert_eq!(gates(&rt), ["g0", "g1", "g2"], "one press for the stack");

    let mut rt = runtime(waiting(stack));
    rt.click("mc-q-g0-step");
    land(&mut rt);
    rt.click("mc-q-g0-approve_once");
    assert_eq!(gates(&rt), ["g0"]);
    land(&mut rt);
    rt.click("mc-q-g1-deny");
    assert_eq!(gates(&rt), ["g0", "g1"], "the next one was up after it");
    assert!(waits(&rt, "g2"));
}

#[test]
fn novas_advice_sits_beside_a_question_and_is_never_what_enter_takes() {
    let mut items = questions();
    items.push(approval("gate-push"));
    let mut rt = runtime(waiting(items));
    let surface = |source: &str, choice: &str| MissionPresentDirective {
        attention_ref: Some(source.into()),
        nova_suggestion: Some(choice.into()),
        ..directive(MissionPresentAction::SurfaceDecision)
    };
    let to = surface("ask-build", "c1");
    rt.update(move |s, tx| present(s, &to, tx));
    rt.frame(TICK);
    let stacks = queue::stacks(&rt.state);
    let ask = &stacks[0][0];
    assert_eq!(ask.source_ref, "ask-build", "brought to the front");
    let advice = queue::suggestion(&rt.state, ask).map(|c| c.id.as_str());
    assert_eq!(advice, Some("c1"));
    assert_eq!(queue::enter_choice(ask).map(|c| c.id.as_str()), Some("c0"));

    let to = surface("gate-push", "approve_once");
    rt.update(move |s, tx| present(s, &to, tx));
    rt.frame(TICK);
    let q = &rt.state.mission.queue;
    assert!(!q.suggested.contains_key("gate-push"), "dropped on a gate");
    key(&mut rt, Key::Enter);
    assert!(waits(&rt, "gate-push"), "brought forward, it takes a click");
}

#[test]
fn a_start_nova_proposes_waits_for_the_persons_press() {
    let proposal = || MissionPresentDirective {
        pending_start: Some(MissionPendingStart {
            profile_id: "club".into(),
            prompt: "Send the sponsor emails".into(),
            ..MissionPendingStart::default()
        }),
        ..directive(MissionPresentAction::ConfirmStart)
    };
    let started = |rt: &Runtime<State>| {
        let start = |r: &Request| match r {
            Request::Start { start, .. } => Some(start.clone()),
            _ => None,
        };
        sent(rt).iter().find_map(start)
    };
    let mut rt = runtime(calm);
    rt.update(move |s, tx| present(s, &proposal(), tx));
    land(&mut rt);
    for _ in 0..2 {
        key(&mut rt, Key::Enter);
    }
    typed(&mut rt, "1");
    assert_eq!(started(&rt), None, "nothing starts on a key");
    rt.update(|s, _| super::super::overview(s));
    land(&mut rt);
    rt.click("mc-confirm-start");
    let start = started(&rt).expect("the start was sent");
    assert_eq!((start.origin, start.confirmed), (MissionOrigin::Nova, true));
    assert!(rt.state.mission.queue.confirm.is_none());

    let mut rt = runtime(calm);
    rt.update(move |s, tx| present(s, &proposal(), tx));
    land(&mut rt);
    rt.click("mc-confirm-cancel");
    assert!(rt.state.mission.queue.confirm.is_none());
    assert_eq!(started(&rt), None);
}

#[test]
fn looking_through_what_waits_answers_and_marks_nothing() {
    let mut rt = runtime(fixtures::overview_plain);
    let at = |s: &State| queue::spotlight(s).expect("asked").id().to_string();
    let first = at(&rt.state);
    let all = queue::signals(&rt.state).len();
    for turn in 1..=all {
        rt.click("mc-ask-on");
        land(&mut rt);
        assert_eq!(at(&rt.state) == first, turn == all, "round and round");
    }
    assert_eq!(rt.state.mission.store.unseen().count(), 2);
    assert!(sent(&rt).is_empty());
    assert_eq!(focus(&rt), None, "Nova only looked");
}

#[test]
fn an_agent_that_waits_comes_before_one_that_stopped() {
    let mut stopped = approval("stopped");
    stopped.kind = AttentionKind::Broken;
    stopped.thread_id = "mob-rel".into();
    stopped.task_title = None;
    stopped.choices[0].id = "continue".into();
    stopped.choices[0].label = "Retry".into();
    // It has been left unseen for a while, too.
    stopped.nudged_at = Some(fixtures::NOW - 1_000);
    let mut rt = runtime(waiting(vec![stopped]));
    let up = |rt: &Runtime<State>| match queue::spotlight(&rt.state) {
        Some(queue::Signal::Decision(stack)) => stack[0].source_ref.clone(),
        other => panic!("nothing asked: {other:?}"),
    };
    assert_eq!(up(&rt), "stopped");

    // A question comes up in its place just as the person presses "1": the
    // key was meant for the other one, so nothing is answered.
    let question = questions().remove(0);
    let asked = question.source_ref.clone();
    remap(&mut rt, move |map| map.attention.push(question));
    assert_eq!(up(&rt), asked);
    typed(&mut rt, "1");
    assert!(waits(&rt, &asked) && waits(&rt, "stopped"));

    // Once it has been there to see, the key answers it.
    rt.state.mission.queue.risen = None;
    typed(&mut rt, "1");
    assert!(!waits(&rt, &asked) && waits(&rt, "stopped"));
}

/// Signing in happens on a page of its own: one press goes there, by way of
/// the thread that says when it is done.
#[test]
fn sign_in_goes_straight_on() {
    let mut item = questions().remove(0);
    item.kind = AttentionKind::SignIn;
    item.source_ref = "gate:auth-1".into();
    item.choices[0].id = "open_sign_in".into();
    assert_eq!(queue::act(&item, "open_sign_in"), queue::Act::SignIn);
    let thread = item.thread_id.clone();
    let mut rt = runtime(waiting(vec![item]));
    rt.update(|s, tx| queue::answer(s, "gate:auth-1", "open_sign_in", tx));
    let s = &rt.state;
    let wanted = s.mission.signing_in.as_ref().map(|(gate, _)| gate.as_str());
    assert_eq!(wanted, Some("gate:auth-1"));
    assert_eq!(
        s.chat.as_ref().map(|c| c.thread_id.as_str()),
        Some(thread.as_str())
    );
}
