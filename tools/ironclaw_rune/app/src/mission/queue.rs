//! What needs the person: which decisions there are, which one is up, what
//! each answer does, and the same decision as the sheet's "needs you" block
//! ([`card`]). `ask.rs` sets the one Nova asks at the foot of the garden.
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

use ironclaw_host_api::agent_plan::QuestionValue;
use rune::{Color, El, TextStyle, Tx, col, el, row, text};
use zlo_client::mission::{
    AttentionChoice, AttentionItem, AttentionKind, MissionOrigin, MissionPendingStart,
    MissionStartRequest,
};

use super::live::{self, Decision, Request};
use super::model;
use super::words::elapsed;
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
}

/// What a press on a choice does.
#[derive(Clone, Debug, PartialEq)]
pub enum Act {
    Send(Request),
    /// The answer needs the thread (a sign-in page, a secret to type, a
    /// look at what failed): its sheet opens.
    Open,
}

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
            // Gone here at once; every other surface drops it on the next hint.
            s.mission.store.drop_attention(source_ref);
            s.mission.queue.suggested.remove(source_ref);
            if s.mission.walked.as_deref() == Some(source_ref) {
                s.mission.walked = None;
            }
            if s.mission.queue.surfaced.as_deref() == Some(source_ref) {
                s.mission.queue.surfaced = None;
            }
            live::send(s, request);
        }
        Act::Open => super::go_to_attention(s, &item, tx),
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
    s.mission.store.drop_attention(source_ref);
    s.mission.queue.suggested.remove(source_ref);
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
}

/// Answer every item of a stack with the same choice.
pub fn answer_all(s: &mut State, source_refs: &[String], choice_id: &str, tx: &mut Tx) {
    for source_ref in source_refs {
        answer(s, source_ref, choice_id, tx);
    }
    s.mission.queue.stepping = None;
}

/// `Enter` on the decision the person walked to. `false` when there is none
/// (the key then goes to the index). On a kind that forbids a default the
/// key is taken and nothing happens.
pub fn enter(s: &mut State, tx: &mut Tx) -> bool {
    let Some(item) = s.mission.walked.as_ref().and_then(|r| find(s, r)) else {
        return false;
    };
    if let Some(choice) = enter_choice(&item).map(|c| c.id.clone()) {
        answer(s, &item.source_ref, &choice, tx);
    }
    true
}

/// Start what Nova proposed, with the person's word. Approvals stay on: the
/// gateway marks a Nova-started run as unattended whatever the profile says.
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
        Request::Start(MissionStartRequest {
            profile_id: start.profile_id,
            prompt: start.prompt,
            goal: start.goal,
            origin: MissionOrigin::Nova,
            confirmed: true,
        }),
    );
}

/// The stacks to draw, first to last: what Nova surfaced, what was left
/// unseen past its wait, then the gateway's order (blocking first).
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
        let nudged = stack.iter().any(nudging);
        (!front, !nudged)
    });
    out
}

/// Left unseen past its wait: the card says so until it is seen.
pub(super) fn nudging(item: &AttentionItem) -> bool {
    item.nudged_at.is_some() && item.seen_at.is_none()
}

fn kind_label(kind: AttentionKind) -> &'static str {
    match kind {
        AttentionKind::Approval | AttentionKind::CliApproval => "Approval",
        AttentionKind::SignIn => "Sign-in",
        AttentionKind::Question => "Question",
        AttentionKind::Secret => "Key needed",
        AttentionKind::LinkComputer => "Link a computer",
        AttentionKind::CheckFailed => "Check failed",
        AttentionKind::Broken => "Stopped",
    }
}

/// How a button weighs.
#[derive(Clone, Copy, PartialEq)]
pub enum Weight {
    /// The one `Enter` takes.
    Primary,
    Plain,
    Quiet,
}

pub(super) const BUTTON_PAD: f32 = 14.;

/// Primary actions wear electric pale lime with dark ink on both schemes.
/// Explicit choices use calm hairline surfaces; quiet actions are type only.
pub fn button(s: &State, key: String, label: &str, weight: Weight) -> El {
    let p = &s.palette;
    let lime = super::optics::lime_fill();
    let (fill, rim, ink, hover) = match weight {
        Weight::Primary => (
            lime,
            Color::TRANSPARENT,
            super::optics::on_lime_fill(),
            lime.mix(Color::WHITE, 0.16),
        ),
        Weight::Plain => (
            p.surface_raised,
            super::optics::rule(p),
            p.text,
            p.hover.mix(super::optics::bronze(p), 0.12),
        ),
        Weight::Quiet => (
            Color::TRANSPARENT,
            Color::TRANSPARENT,
            p.text_muted,
            p.hover,
        ),
    };
    let weight_pt = if weight == Weight::Primary {
        650.
    } else {
        500.
    };
    row()
        .key(key)
        .h(30.)
        .px(BUTTON_PAD)
        .center()
        .radius(super::optics::CONTROL_RADIUS)
        .fill(fill)
        .border(1., rim)
        .hover_fill(hover)
        .press_scale(crate::design::motion::press())
        .role("button")
        .cursor(rune::Cursor::Pointer)
        .label(label.to_string())
        .child(
            text(label.to_string())
                .font(TextStyle::new(12.5, weight_pt))
                .color(ink),
        )
}

fn caption(s: &State, words: String, ink: Color) -> El {
    let _ = s;
    text(words).font(TextStyle::new(11.5, 500.)).color(ink)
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
    s.mission.sheet.is_some() || s.mission.ledger.is_some()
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
    s.mission
        .store
        .map
        .profiles
        .iter()
        .find(|x| x.profile_id == profile_id)
        .map_or_else(|| profile_id.to_string(), |x| x.display_name.clone())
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
    first
        .choices
        .iter()
        .map(|choice| Answer {
            key: format!("mc-q-{}-{}", first.source_ref, choice.id),
            label: if many {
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
            quiet: matches!(choice.id.as_str(), "deny" | "decline" | "open_sheet"),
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

/// Whether a stack's answers have numbers: only where a default could be
/// allowed at all. An approval is never one keystroke away.
pub(super) fn numbered(stack: &[AttentionItem]) -> bool {
    stack.first().is_some_and(|a| !a.kind.forbids_preselect())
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

/// The sheet's answers, side by side.
fn choices(s: &State, stack: &[AttentionItem]) -> El {
    let p = &s.palette;
    let mut buttons = row().flex_wrap().gap(6.).center_y();
    let Some(first) = stack.first() else {
        return buttons;
    };
    let stepping = s.mission.queue.stepping.as_deref() == Some(first.source_ref.as_str());
    for x in answers(s, stack) {
        let weight = match (x.default, x.quiet) {
            (true, _) => Weight::Primary,
            (_, true) => Weight::Quiet,
            _ => Weight::Plain,
        };
        buttons = buttons.child(
            super::asking::plate(s, x.key.clone(), None, &x.label, weight)
                .on_press(move |s: &mut State, tx: &mut Tx| take(s, &x, tx)),
        );
    }
    if stack.len() > 1 {
        let first_ref = first.source_ref.clone();
        let label = if stepping {
            "Answer together"
        } else {
            "One by one"
        };
        buttons = buttons.child(
            super::asking::plate(
                s,
                format!("mc-q-{first_ref}-step"),
                None,
                label,
                Weight::Quiet,
            )
            .on_press(move |s: &mut State, tx: &mut Tx| step_through(s, &first_ref, tx)),
        );
    }
    if (stack.len() == 1 || stepping)
        && let Some(choice) = suggestion(s, first)
    {
        buttons = buttons.child(
            caption(s, format!("Nova suggests {}", choice.label), p.text_muted)
                .key(format!("mc-q-{}-nova", first.source_ref)),
        );
    }
    buttons
}

/// The matched id the question carries from Nova into the sheet, so it
/// keeps its identity as it travels.
pub fn question_id(source_ref: &str) -> String {
    format!("mc-ask-{source_ref}")
}

/// The decision's question, the sheet's headline.
fn question(s: &State, words: String, source_ref: Option<&str>) -> El {
    let q = text(words)
        .font(crate::design::display(QUESTION_PT).lh(QUESTION_LINE))
        .color(s.palette.text)
        .wrap_anywhere()
        .max_lines(2);
    match source_ref {
        Some(r) => q.key(question_id(r)).matched(question_id(r)),
        None => q,
    }
}

/// The sheet's decision: the same question Nova held up (it travels in),
/// its context and its buttons, set straight into the sheet. No box and no
/// badge: the orange line to its node already says it needs the person.
/// `sheet.rs` calls this.
pub fn card(s: &State, stack: &[AttentionItem], width: f32) -> El {
    let p = &s.palette;
    let Some(first) = stack.first() else {
        return el();
    };
    let key = format!("mc-q-{}", first.source_ref);
    let many =
        stack.len() > 1 && s.mission.queue.stepping.as_deref() != Some(first.source_ref.as_str());
    let nudged = stack.iter().any(nudging);
    let now = s.mission.now_ms();

    let mut context = format!(
        "{} · {}",
        kind_label(first.kind),
        elapsed(first.raised_at, now)
    );
    if first.blocks > 0 {
        context.push_str(&format!(" · {} waiting on this", first.blocks));
    }
    let mut body = col()
        .w_full()
        .gap(8.)
        .child(
            text(context)
                .font(TextStyle::new(12.5, 500.))
                .color(p.warning),
        )
        .child(question(s, headline(s, stack), Some(&first.source_ref)));
    if nudged {
        body = body.child(caption(
            s,
            format!("Nova: this has waited {}.", elapsed(first.raised_at, now)),
            p.warning,
        ));
    }
    if !many && let Some(why) = &first.why {
        body = body.child(
            text(why.clone())
                .font(TextStyle::new(13., 400.).lh(19.))
                .color(p.text_muted)
                .wrap(),
        );
    }
    body = body.child(el().h(4.)).child(choices(s, stack).w_full());

    let item = first.clone();
    col()
        .key(key)
        .w(width)
        .transition(crate::design::motion::pop(6.))
        .role("group")
        .label(format!("Needs you: {}", first.question))
        .on_press(move |s: &mut State, tx: &mut Tx| {
            // A press on the decision (not a button) goes to its node.
            tx.animated();
            super::go_to_attention(s, &item, tx);
        })
        .child(body)
}

/// What a stack asks, in one line.
pub(super) fn headline(s: &State, stack: &[AttentionItem]) -> String {
    let Some(first) = stack.first() else {
        return String::new();
    };
    let stepping = s.mission.queue.stepping.as_deref() == Some(first.source_ref.as_str());
    if stack.len() > 1 && !stepping {
        let tool = first.tool_name.clone().unwrap_or_else(|| "tool".into());
        format!(
            "{} {tool} approvals in {}",
            stack.len(),
            first.project_title
        )
    } else {
        first.question.clone()
    }
}

const QUESTION_PT: f32 = 21.;
const QUESTION_LINE: f32 = 26.;
