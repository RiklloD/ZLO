//! What needs the person: which decisions there are, which one is up, and
//! what each answer does. `asking.rs` sets the one Nova asks at the foot of
//! the garden, `ask.rs` the ones on the open sheet.
//!
//! **The safety rule (design section 9.3).** `Enter` takes the recommended
//! choice only on a question, a failed check or a broken turn, and only when
//! the agent itself recommended it. On an approval, a CLI approval, a
//! sign-in, a secret or a link request nothing is preselected, every button
//! has the same weight, and `Enter` does nothing: the person clicks. Nova's
//! suggestion is words beside a question's buttons, never a default, and is
//! dropped for every other kind ([`suggestion`]). A start Nova proposes is
//! the person's click too. The number keys follow the same rule: they answer
//! questions, checks and broken turns, never an approval ([`take_number`]).
//!
//! Answering calls the gate's own command (`live::Request`); no surface has
//! an answer path of its own, so the first answer wins everywhere.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use ironclaw_host_api::agent_plan::QuestionValue;
use rune::Tx;
use zlo_client::mission::{
    AttentionChoice, AttentionItem, AttentionKind, MissionOrigin, MissionPendingStart,
    MissionStartRequest,
};

use super::live::{self, Decision, Request};
use super::model;
use crate::state::State;

/// A project Nova wants to start, waiting for the person's word.
#[derive(Clone, Debug, PartialEq)]
pub struct Confirm {
    pub start: MissionPendingStart,
    pub message: Option<String>,
}

#[derive(Default)]
pub struct QueueState {
    /// Nova's suggested choice per question (by source ref).
    pub suggested: HashMap<String, String>,
    /// The item Nova asked to bring forward: its card is first.
    pub surfaced: Option<String>,
    pub confirm: Option<Confirm>,
    /// The stack being answered one by one (its first item's source ref).
    pub stepping: Option<String>,
    /// The signal in the spotlight ([`Signal::id`]); `None` is the first.
    pub spot: Option<String>,
    /// The question (its source ref) being answered in the person's own
    /// words: the writing line is its answer.
    pub writing: Option<String>,
    /// The decision answered a moment ago, still in view with its answer lit.
    pub held: Option<super::asking::Held>,
    /// When something new last took the place of what was asked: for a
    /// moment no answer is taken ([`too_soon`]).
    pub risen: Option<Instant>,
}

/// What a press on a choice does.
#[derive(Clone, Debug, PartialEq)]
pub enum Act {
    Send(Request),
    /// The answer needs the thread (a sign-in page, a secret to type, a
    /// look at what failed): its sheet opens.
    Open,
    /// It needs an AI account first: Settings > Providers opens.
    Providers,
    /// Another model may do it: its thread opens with the choice of one.
    Model,
    /// Its page to sign in on opens in the browser, by way of its thread,
    /// which says when that is done.
    SignIn,
}

/// A choice of this window's own, offered where an account is what is
/// missing ([`Act::Providers`]).
const PROVIDERS: &str = "open_providers";
/// The same where the model is what failed ([`Act::Model`]).
const MODEL: &str = "another_model";

/// The command a choice stands for, from the item's kind and the choice's
/// id as the gateway names them.
pub fn act(item: &AttentionItem, choice_id: &str) -> Act {
    let gate = |decision| match &item.run_id {
        Some(run_id) => Act::Send(Request::ResolveGate {
            thread_id: item.thread_id.clone(),
            run_id: run_id.clone(),
            gate_ref: item.source_ref.clone(),
            decision,
        }),
        None => Act::Open,
    };
    match (item.kind, choice_id) {
        (AttentionKind::Approval, "approve_once") | (AttentionKind::CliApproval, "allow") => {
            gate(Decision::Approve { always: false })
        }
        (AttentionKind::Approval, "always_allow") => gate(Decision::Approve { always: true }),
        (AttentionKind::Approval | AttentionKind::CliApproval | AttentionKind::SignIn, "deny") => {
            gate(Decision::Decline)
        }
        (AttentionKind::Secret | AttentionKind::LinkComputer, "decline") => {
            Act::Send(Request::DeclineAgentAsk {
                request_id: item.source_ref.clone(),
            })
        }
        (AttentionKind::CheckFailed, "retry_check") => {
            // `goal:<thread>:<revision>`: the check the person was shown.
            match item
                .source_ref
                .rsplit(':')
                .next()
                .and_then(|r| r.parse().ok())
            {
                Some(revision) => Act::Send(Request::RunGoalCheck {
                    thread_id: item.thread_id.clone(),
                    revision,
                }),
                None => Act::Open,
            }
        }
        (AttentionKind::Broken, PROVIDERS) => Act::Providers,
        (AttentionKind::Broken, MODEL) => Act::Model,
        (AttentionKind::SignIn, "open_sign_in") => Act::SignIn,
        (AttentionKind::Broken, "continue") => Act::Send(Request::Continue {
            thread_id: item.thread_id.clone(),
            run_id: item.run_id.clone(),
        }),
        (AttentionKind::Question, choice) if choice != "open_sheet" => {
            // Answered from here only when the item names its run, its
            // form's field and the option; else its sheet has the form.
            let label = item.choices.iter().find(|c| c.id == choice);
            match (&item.run_id, &item.question_field_id, label) {
                (Some(run_id), Some(field_id), Some(option)) => {
                    Act::Send(Request::AnswerQuestion {
                        thread_id: item.thread_id.clone(),
                        run_id: run_id.clone(),
                        call_id: item.source_ref.clone(),
                        field_id: field_id.clone(),
                        value: QuestionValue::Choices(vec![option.label.clone()]),
                    })
                }
                _ => Act::Open,
            }
        }
        _ => Act::Open,
    }
}

/// The choice `Enter` takes on `item`: the agent's own recommendation, and
/// only where a default is allowed at all.
pub fn enter_choice(item: &AttentionItem) -> Option<&AttentionChoice> {
    if item.kind.forbids_preselect() {
        return None;
    }
    item.choices.iter().find(|c| c.recommended)
}

/// Nova's suggested choice for `item`, on questions only.
pub fn suggestion<'a>(s: &'a State, item: &'a AttentionItem) -> Option<&'a AttentionChoice> {
    if item.kind != AttentionKind::Question {
        return None;
    }
    let id = s
        .mission
        .queue
        .suggested
        .get(&item.source_ref)
        .or(item.nova_suggestion.as_ref())?;
    item.choices.iter().find(|c| &c.id == id)
}

fn find(s: &State, source_ref: &str) -> Option<AttentionItem> {
    s.mission
        .store
        .map
        .attention
        .iter()
        .find(|a| a.source_ref == source_ref)
        .cloned()
}

/// Answer one item with one of its choices.
pub fn answer(s: &mut State, source_ref: &str, choice_id: &str, tx: &mut Tx) {
    let Some(item) = find(s, source_ref) else {
        return;
    };
    tx.animated();
    match act(&item, choice_id) {
        Act::Send(request) => {
            // While it is listed: that says which computer asked.
            live::send(s, request);
            // Gone here at once; every other surface drops it on the next hint.
            super::bar::let_go(s, source_ref);
            s.mission.store.drop_attention(source_ref);
            s.mission.queue.suggested.remove(source_ref);
            if s.mission.walked.as_deref() == Some(source_ref) {
                s.mission.walked = None;
            }
            if s.mission.queue.surfaced.as_deref() == Some(source_ref) {
                s.mission.queue.surfaced = None;
            }
        }
        Act::Open => super::go_to_attention(s, &item, tx),
        Act::Providers => crate::workspace::show(s, crate::state::Page::Providers),
        Act::Model => {
            super::sheet::close(s);
            super::open_thread(s, &item.thread_id);
            crate::chat::model_picker::ask(s, &item.thread_id);
        }
        Act::SignIn => {
            super::sheet::close(s);
            super::open_thread(s, &item.thread_id);
            crate::chat::auth_gate::sign_in(s, &item.thread_id, item.source_ref.clone());
        }
    }
}

/// Whether `item` takes an answer in the person's own words from here.
pub fn takes_words(item: &AttentionItem) -> bool {
    item.kind == AttentionKind::Question
        && item.question_open
        && item.run_id.is_some()
        && item.question_field_id.is_some()
}

/// The question being answered in words, while it still waits.
pub fn writing(s: &State) -> Option<&AttentionItem> {
    let source_ref = s.mission.queue.writing.as_deref()?;
    let items = &s.mission.store.map.attention;
    items.iter().find(|a| a.source_ref == source_ref)
}

/// Answer `source_ref` in the person's own words.
pub fn answer_in_words(s: &mut State, source_ref: &str, words: String) {
    let Some(item) = find(s, source_ref) else {
        return;
    };
    let (Some(run_id), Some(field_id)) = (item.run_id, item.question_field_id) else {
        return;
    };
    // Beside choices the words stand where a pick would; alone they are text.
    let value = if item.choices.is_empty() {
        QuestionValue::Text(words)
    } else {
        QuestionValue::Choices(vec![words])
    };
    live::send(
        s,
        Request::AnswerQuestion {
            thread_id: item.thread_id,
            run_id,
            call_id: item.source_ref,
            field_id,
            value,
        },
    );
    s.mission.store.drop_attention(source_ref);
    s.mission.queue.suggested.remove(source_ref);
}

/// Answer every item of a stack with the same choice.
pub fn answer_all(s: &mut State, source_refs: &[String], choice_id: &str, tx: &mut Tx) {
    for source_ref in source_refs {
        answer(s, source_ref, choice_id, tx);
    }
    s.mission.queue.stepping = None;
}

/// Whether the person has `source_ref` in front of them: on the open sheet,
/// or asked by Nova with nothing before it.
fn in_view(s: &State, source_ref: &str) -> bool {
    let holds = |stack: &Vec<AttentionItem>| stack.iter().any(|a| a.source_ref == source_ref);
    if s.mission.sheet.is_some() {
        return super::ask::waiting(s).iter().any(holds);
    }
    super::asking::hears(s)
        && s.mission.queue.held.is_none()
        && matches!(spotlight(s), Some(Signal::Decision(stack)) if holds(&stack))
}

/// `Enter` on the decision the person walked to. `false` when there is none
/// in view (the key then goes to the index). On a kind that forbids a
/// default the key is taken and nothing happens.
pub fn enter(s: &mut State, tx: &mut Tx) -> bool {
    let walked = s.mission.walked.as_ref();
    let Some(item) = walked
        .and_then(|r| find(s, r))
        .filter(|a| in_view(s, &a.source_ref))
    else {
        return false;
    };
    if let Some(choice) = enter_choice(&item).map(|c| c.id.clone()) {
        answer(s, &item.source_ref, &choice, tx);
    }
    true
}

/// Start what Nova proposed, with the person's word: it runs at its
/// profile's own access, like a project they start themselves.
pub fn confirm_start(s: &mut State, tx: &mut Tx) {
    let Some(confirm) = s.mission.queue.confirm.take() else {
        return;
    };
    tx.animated();
    let start = confirm.start;
    super::began(s, &start.profile_id, &start.prompt);
    s.mission.rig.spark(&start.profile_id);
    super::say(
        s,
        format!("{} is starting on it.", profile_name(s, &start.profile_id)),
        tx,
    );
    live::send(
        s,
        Request::Start {
            on: start.computer,
            start: MissionStartRequest {
                profile_id: start.profile_id,
                prompt: start.prompt,
                goal: start.goal,
                origin: MissionOrigin::Nova,
                confirmed: true,
                client_action_id: Some(zlo_client::client_action_id()),
            },
        },
    );
}

/// The stacks to draw, first to last: what Nova surfaced, then what an agent
/// waits for before what has stopped; in each, what was left unseen past its
/// wait and then the gateway's order (blocking first).
pub fn stacks(s: &State) -> Vec<Vec<AttentionItem>> {
    let items = &s.mission.store.map.attention;
    let mut out: Vec<Vec<AttentionItem>> = model::stacks(items)
        .into_iter()
        .map(|stack| stack.items.iter().map(|i| items[*i].clone()).collect())
        .collect();
    let surfaced = s.mission.queue.surfaced.as_deref();
    out.sort_by_key(|stack: &Vec<AttentionItem>| {
        let front = stack
            .iter()
            .any(|a| Some(a.source_ref.as_str()) == surfaced);
        let stopped = stack.iter().all(|a| a.kind == AttentionKind::Broken);
        let nudged = stack.iter().any(nudging);
        (!front, stopped, !nudged)
    });
    out
}

/// Left unseen past its wait: the card says so until it is seen.
pub(super) fn nudging(item: &AttentionItem) -> bool {
    item.nudged_at.is_some() && item.seen_at.is_none()
}

/// One thing Nova holds up for the person: a start it proposes, or a stack
/// of decisions (several identical approvals in one project are one).
#[derive(Clone, Debug, PartialEq)]
pub enum Signal {
    Start(Confirm),
    Decision(Vec<AttentionItem>),
}

/// What names Nova's proposed start in [`QueueState::spot`].
const START_ID: &str = "nova:start";

impl Signal {
    /// What names it in [`QueueState::spot`].
    pub fn id(&self) -> &str {
        match self {
            Self::Start(_) => START_ID,
            Self::Decision(stack) => stack.first().map_or("", |a| a.source_ref.as_str()),
        }
    }

    /// The profile it is about.
    pub fn profile_id(&self) -> &str {
        match self {
            Self::Start(confirm) => &confirm.start.profile_id,
            Self::Decision(stack) => stack.first().map_or("", |a| a.profile_id.as_str()),
        }
    }
}

/// A sheet or the ledger is open: the person is reading one thing, and what
/// else waits folds to Nova's count so the panel and the map keep their room.
pub fn folded(s: &State) -> bool {
    let m = &s.mission;
    m.sheet.is_some() || m.ledger.is_some() || m.reading.is_some()
}

/// Everything Nova could ask, first to last: its own proposed start,
/// then the decisions. What the open sheet already asks is not asked twice.
pub fn signals(s: &State) -> Vec<Signal> {
    let mut out = Vec::new();
    if let Some(confirm) = &s.mission.queue.confirm {
        out.push(Signal::Start(confirm.clone()));
    }
    let open = s.mission.sheet.as_ref().and_then(|x| x.thread.clone());
    // Up close, what the focused profile asks comes first.
    let mut waiting = stacks(s);
    if let Some(focus) = &s.mission.focus {
        waiting.sort_by_key(|stack| stack.first().is_none_or(|a| &a.profile_id != focus));
    }
    out.extend(
        waiting
            .into_iter()
            .filter(|stack| {
                !stack.iter().any(|a| {
                    open.as_deref()
                        .is_some_and(|t| a.thread_id == t || a.root_thread_id == t)
                })
            })
            .map(Signal::Decision),
    );
    out
}

/// Which of `signals` is in the spotlight.
pub fn spot(s: &State, signals: &[Signal]) -> usize {
    s.mission
        .queue
        .spot
        .as_deref()
        .and_then(|id| signals.iter().position(|x| x.id() == id))
        .unwrap_or(0)
}

/// What Nova asks here. Up close it only speaks of the planet it is at: the
/// rest waits for the person to come back out.
pub fn asked(s: &State) -> Vec<Signal> {
    let mut all = signals(s);
    if let Some(focus) = &s.mission.focus {
        all.retain(|x| x.profile_id() == focus);
    }
    all
}

/// The one it asks now.
pub fn spotlight(s: &State) -> Option<Signal> {
    let all = asked(s);
    let at = spot(s, &all);
    all.into_iter().nth(at)
}

/// How long a question that pushed another aside takes no answer.
const NOTICED: Duration = Duration::from_millis(900);

/// A new map is in: when it brought something that stands where the person
/// was reading, an answer already on its way was meant for the other one.
pub(super) fn arrived(s: &mut State, was: Option<Signal>) {
    let Some(was) = was else { return };
    let all = asked(s);
    let now = all.get(spot(s, &all)).map(Signal::id);
    if now != Some(was.id()) && all.iter().any(|x| x.id() == was.id()) {
        s.mission.queue.risen = Some(Instant::now());
    }
}

/// Whether what is asked came up a moment ago in another question's place.
pub(super) fn too_soon(s: &State) -> bool {
    let risen = s.mission.queue.risen;
    risen.is_some_and(|at| at.elapsed() < NOTICED)
}

/// Turn the spotlight to the next signal (or the one before), round and
/// round. Nothing is answered and nothing is marked seen: Nova only looks.
pub fn step(s: &mut State, forward: bool, tx: &mut Tx) -> bool {
    let all = asked(s);
    if all.len() < 2 {
        return false;
    }
    let at = spot(s, &all);
    let next = if forward {
        (at + 1) % all.len()
    } else {
        (at + all.len() - 1) % all.len()
    };
    tx.animated();
    s.mission.queue.spot = Some(all[next].id().to_string());
    true
}

/// Put the spotlight on the stack that holds `source_ref`.
pub fn spot_on(s: &mut State, source_ref: &str) {
    let id = stacks(s)
        .into_iter()
        .find(|stack| stack.iter().any(|a| a.source_ref == source_ref))
        .and_then(|stack| stack.first().map(|a| a.source_ref.clone()));
    if id.is_some() {
        s.mission.queue.spot = id;
    }
}

/// Nova's proposed start came (or came again): it is what the spotlight
/// shows.
pub fn spot_on_start(s: &mut State) {
    s.mission.queue.spot = Some(START_ID.to_string());
}

pub(super) fn profile_name(s: &State, profile_id: &str) -> String {
    super::profile_name(s, profile_id).unwrap_or_else(|| profile_id.to_string())
}

/// One answer Nova offers: what it says, what taking it does, and whether it
/// is the agent's own recommendation (the only one `Enter` takes).
#[derive(Clone)]
pub struct Answer {
    pub(super) key: String,
    pub label: String,
    /// What the choice means, in the agent's words.
    pub(super) more: Option<String>,
    refs: Vec<String>,
    choice: String,
    next: Option<String>,
    pub default: bool,
    pub quiet: bool,
}

impl Answer {
    /// The choice it stands for, as the gateway names it.
    pub(super) fn choice_id(&self) -> &str {
        &self.choice
    }
}

/// The answers to a stack, in the order the number keys take them. Only a
/// kind that allows a default has one, and only the agent's own
/// recommendation is it.
pub fn answers(s: &State, stack: &[AttentionItem]) -> Vec<Answer> {
    let Some(first) = stack.first() else {
        return Vec::new();
    };
    let stepping = s.mission.queue.stepping.as_deref() == Some(first.source_ref.as_str());
    let many = stack.len() > 1 && !stepping;
    let default = (!many).then(|| enter_choice(first)).flatten();
    let refs: Vec<String> = stack.iter().map(|a| a.source_ref.clone()).collect();
    let why = first.why.as_deref();
    let why = why.filter(|_| first.kind == AttentionKind::Broken);
    let way = why.and_then(|why| {
        use zlo_client::transcript::{needs_account, wants_another_model};
        if needs_account(why) {
            Some((PROVIDERS, "Open Providers"))
        } else {
            (!many && wants_another_model(why)).then_some((MODEL, "Another model"))
        }
    });
    let way = way.map(|(id, label)| AttentionChoice {
        id: id.into(),
        label: label.into(),
        description: None,
        recommended: false,
    });
    // After what tries again, before what only looks.
    let looks = |c: &&AttentionChoice| c.id == "open_sheet";
    let tries = first.choices.iter().filter(|c| !looks(c));
    tries
        .chain(&way)
        .chain(first.choices.iter().filter(looks))
        .map(|choice| Answer {
            key: format!("mc-q-{}-{}", first.source_ref, choice.id),
            label: if many && choice.id != PROVIDERS {
                format!("{} all", choice.label)
            } else {
                choice.label.clone()
            },
            more: choice.description.clone(),
            refs: if many {
                refs.clone()
            } else {
                vec![first.source_ref.clone()]
            },
            choice: choice.id.clone(),
            // One by one: the next of the stack is up after this one.
            next: stepping.then(|| refs.get(1).cloned()).flatten(),
            default: default.is_some_and(|d| d.id == choice.id),
            quiet: matches!(
                choice.id.as_str(),
                "deny" | "decline" | "open_sheet" | PROVIDERS | MODEL
            ),
        })
        .collect()
}

/// Take one of a stack's answers.
pub(super) fn take(s: &mut State, answer: &Answer, tx: &mut Tx) {
    answer_all(s, &answer.refs, &answer.choice, tx);
    s.mission.queue.stepping = answer.next.clone();
}

/// Whether taking `answer` settles it, rather than opening its thread.
pub(super) fn settles(s: &State, answer: &Answer) -> bool {
    answer
        .refs
        .iter()
        .filter_map(|r| find(s, r))
        .all(|item| matches!(act(&item, &answer.choice), Act::Send(_)))
}

/// Whether taking `answer` goes to another page.
pub(super) fn leaves(s: &State, answer: &Answer) -> bool {
    let mut items = answer.refs.iter().filter_map(|r| find(s, r));
    items.any(|item| {
        matches!(
            act(&item, &answer.choice),
            Act::Providers | Act::Model | Act::SignIn
        )
    })
}

/// Whether a stack's answers have numbers: only where a default could be
/// allowed at all. An approval is never one keystroke away, and neither is
/// a goal's check that was never allowed to run: that one comes as a failed
/// check with nothing recommended.
pub(super) fn numbered(stack: &[AttentionItem]) -> bool {
    stack.first().is_some_and(|a| {
        let unapproved =
            a.kind == AttentionKind::CheckFailed && !a.choices.iter().any(|c| c.recommended);
        !a.kind.forbids_preselect() && !unapproved
    })
}

/// A number key: the answer with that number to what Nova asks now. While
/// anything is asked the key is taken, whether or not it answers: the next
/// question may have come up under the person's finger, and a digit must
/// neither approve something nor fly the camera away from it.
pub fn take_number(s: &mut State, n: usize, tx: &mut Tx) -> bool {
    if !super::asking::hears(s) {
        return false;
    }
    if s.mission.queue.held.is_some() {
        return true;
    }
    let stack = match spotlight(s) {
        Some(Signal::Decision(stack)) => stack,
        Some(Signal::Start(_)) => return true,
        None => return false,
    };
    if numbered(&stack) {
        let all = answers(s, &stack);
        match all.get(n.wrapping_sub(1)) {
            Some(answer) => super::asking::take(s, answer, tx),
            None if n == all.len() + 1 && takes_words(&stack[0]) => {
                super::asking::write(s, &stack[0].source_ref, tx);
            }
            None => {}
        }
    }
    true
}

/// "One by one" on a stack answered together, and back.
pub(super) fn step_through(s: &mut State, first_ref: &str, tx: &mut Tx) {
    tx.animated();
    let q = &mut s.mission.queue;
    q.stepping = match q.stepping.take() {
        Some(on) if on == first_ref => None,
        _ => Some(first_ref.to_string()),
    };
}

/// The matched id the question carries from Nova into the sheet, so it
/// keeps its identity as it travels.
pub fn question_id(source_ref: &str) -> String {
    format!("mc-ask-{source_ref}")
}

/// What a stack asks, in one line.
pub(super) fn headline(s: &State, stack: &[AttentionItem]) -> String {
    let Some(first) = stack.first() else {
        return String::new();
    };
    let stepping = s.mission.queue.stepping.as_deref() == Some(first.source_ref.as_str());
    if stack.len() > 1 && !stepping {
        super::phrase::all_of(first, stack.len())
    } else {
        first.question.clone()
    }
}
