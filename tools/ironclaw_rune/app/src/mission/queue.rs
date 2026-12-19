//! What needs the person: the decisions Nova holds up one at a time in its
//! deck's spotlight ([`spotlight`]), and the same decision as the sheet's
//! "needs you" block ([`card`]).
//!
//! **The safety rule (design section 9.3).** `Enter` takes the recommended
//! choice only on a question, a failed check or a broken turn, and only when
//! the agent itself recommended it. On an approval, a CLI approval, a
//! sign-in, a secret or a link request nothing is preselected, every button
//! has the same weight, and `Enter` does nothing: the person clicks. Nova's
//! suggestion is words beside a question's buttons, never a default, and is
//! dropped for every other kind ([`suggestion`]). A start Nova proposes is
//! the person's click too.
//!
//! Answering calls the gate's own command (`live::Request`); no surface has
//! an answer path of its own, so the first answer wins everywhere.

use std::collections::HashMap;

use rune::{Color, El, TextStyle, Tx, col, el, row, text};
use zlo_client::mission::{
    AttentionChoice, AttentionItem, AttentionKind, MissionOrigin, MissionPendingStart,
    MissionStartRequest,
};

use super::live::{self, Decision, Request};
use super::model;
use super::near::elapsed;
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
    /// Where Nova looks, and the switch that changes it.
    pub aim: super::nova::Aim,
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
                        label: option.label.clone(),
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
            let looked = super::nova::looking_at(s);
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
            super::reframe(s);
            super::nova::retarget(s, looked, tx);
        }
        Act::Open => super::go_to_attention(s, &item, tx),
    }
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
    super::reframe(s);
    let start = confirm.start;
    super::began(s, &start.profile_id, &start.prompt, tx);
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
fn nudging(item: &AttentionItem) -> bool {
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

/// A small text button. None of them is the brightest thing on the
/// screen: the one `Enter` takes is a lit outline, the rest are quieter.
pub fn button(s: &State, key: String, label: &str, weight: Weight) -> El {
    let p = &s.palette;
    let (fill, rim, ink, hover) = match weight {
        Weight::Primary => (
            p.text.alpha(if p.light { 0.09 } else { 0.1 }),
            p.text.alpha(if p.light { 0.42 } else { 0.34 }),
            p.text,
            p.text.alpha(0.16),
        ),
        Weight::Plain => (
            p.text.alpha(if p.light { 0.055 } else { 0.06 }),
            p.text.alpha(0.1),
            p.text,
            p.active,
        ),
        Weight::Quiet => (
            Color::TRANSPARENT,
            Color::TRANSPARENT,
            p.text_muted,
            p.hover,
        ),
    };
    let weight_pt = if weight == Weight::Primary {
        600.
    } else {
        500.
    };
    row()
        .key(key)
        .h(28.)
        .px(12.)
        .center()
        .radius(9.)
        .continuous_corners()
        .fill(fill)
        .border(1., rim)
        .hover_fill(hover)
        .press_scale(crate::design::motion::press())
        .role("button")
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

/// Everything Nova could hold up, first to last: its own proposed start,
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

/// Turn the spotlight to the next signal (or the one before), round and
/// round. Nothing is answered and nothing is marked seen: Nova only looks.
pub fn step(s: &mut State, forward: bool, tx: &mut Tx) -> bool {
    let all = signals(s);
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
    let looked = super::nova::looking_at(s);
    s.mission.queue.spot = Some(all[next].id().to_string());
    super::reframe(s);
    super::nova::retarget(s, looked, tx);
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

fn profile_name(s: &State, profile_id: &str) -> String {
    s.mission
        .store
        .map
        .profiles
        .iter()
        .find(|x| x.profile_id == profile_id)
        .map_or_else(|| profile_id.to_string(), |x| x.display_name.clone())
}

/// A stack's buttons: one per choice. Only a kind that allows a default
/// shows one, only the agent's own recommendation is it, and its `↵` shows
/// only once the person has walked to it (`Space`), which is when `Enter`
/// takes it.
fn choices(s: &State, stack: &[AttentionItem], key: &str) -> El {
    let p = &s.palette;
    let mut buttons = row().gap(6.).center_y();
    let Some(first) = stack.first() else {
        return buttons;
    };
    let stepping = s.mission.queue.stepping.as_deref() == Some(first.source_ref.as_str());
    let many = stack.len() > 1 && !stepping;
    let walked = stack
        .iter()
        .any(|a| s.mission.walked.as_deref() == Some(a.source_ref.as_str()));
    let default = (!many).then(|| enter_choice(first)).flatten();
    let refs: Vec<String> = stack.iter().map(|a| a.source_ref.clone()).collect();
    for choice in &first.choices {
        let is_default = default.is_some_and(|d| d.id == choice.id);
        let weight = if is_default {
            Weight::Primary
        } else if matches!(choice.id.as_str(), "deny" | "decline" | "open_sheet") {
            Weight::Quiet
        } else {
            Weight::Plain
        };
        let label = match (many, is_default && walked) {
            (true, _) => format!("{} all", choice.label),
            (false, true) => format!("{}  ↵", choice.label),
            (false, false) => choice.label.clone(),
        };
        let (targets, choice_id) = (
            if many {
                refs.clone()
            } else {
                vec![first.source_ref.clone()]
            },
            choice.id.clone(),
        );
        // One by one: the next of the stack is up after this one.
        let next = stepping.then(|| refs.get(1).cloned()).flatten();
        buttons = buttons.child(
            button(s, format!("{key}-{}", choice.id), &label, weight).on_press(
                move |s: &mut State, tx: &mut Tx| {
                    answer_all(s, &targets, &choice_id, tx);
                    s.mission.queue.stepping = next.clone();
                },
            ),
        );
    }
    if stack.len() > 1 {
        let first_ref = first.source_ref.clone();
        let label = if stepping {
            format!("1 of {} · answer together", stack.len())
        } else {
            "One by one".to_string()
        };
        buttons = buttons.child(
            button(s, format!("{key}-step"), &label, Weight::Quiet).on_press(
                move |s: &mut State, tx: &mut Tx| {
                    tx.animated();
                    let q = &mut s.mission.queue;
                    q.stepping = match q.stepping.take() {
                        Some(on) if on == first_ref => None,
                        _ => Some(first_ref.clone()),
                    };
                },
            ),
        );
    }
    if !many && let Some(choice) = suggestion(s, first) {
        buttons = buttons.child(
            caption(s, format!("Nova suggests {}", choice.label), p.text_muted)
                .key(format!("{key}-nova")),
        );
    }
    buttons
}

/// The matched id the question carries from Nova into the sheet, so it
/// keeps its identity as it travels.
pub fn question_id(source_ref: &str) -> String {
    format!("mc-ask-{source_ref}")
}

/// The decision's question, at the largest size on the screen.
fn question(s: &State, words: String, source_ref: Option<&str>, centred: bool) -> El {
    let mut q = text(words)
        .font(
            TextStyle::new(QUESTION_PT, 600.)
                .tracking(-0.4)
                .lh(QUESTION_LINE),
        )
        .color(s.palette.text)
        .wrap()
        .max_lines(2);
    if centred {
        q = q.align(rune::Align::Center);
    }
    match source_ref {
        Some(r) => q.key(question_id(r)).matched(question_id(r)),
        None => q,
    }
}

/// The sheet's decision: the same question Nova held up (it travels in),
/// its context and its buttons, set straight into the sheet. No box and no
/// badge: the amber line to its node already says it needs the person.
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
                .font(TextStyle::new(11.5, 400.))
                .color(if nudged { p.warning } else { p.text_faint }),
        )
        .child(question(
            s,
            headline(s, stack),
            Some(&first.source_ref),
            false,
        ));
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
                .font(TextStyle::new(12.5, 400.).lh(18.))
                .color(p.text_muted)
                .wrap(),
        );
    }
    body = body
        .child(el().h(4.))
        .child(choices(s, stack, &key).w_full());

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
fn headline(s: &State, stack: &[AttentionItem]) -> String {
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

/// The spotlight's type and measures. Its height is worked out from the
/// words ([`spot_height`]) and the block is exactly that tall, so the camera
/// frames the map under Nova without waiting for a layout.
const QUESTION_PT: f32 = 23.;
const QUESTION_LINE: f32 = 28.;
const KICKER_H: f32 = 16.;
const WHY_LINE: f32 = 17.;
const SPOT_GAP: f32 = 4.;
const BUTTONS_GAP: f32 = 12.;
const BUTTONS_H: f32 = 28.;
/// Points a character of the question takes, a little wide, so the
/// estimate never comes up short.
const QUESTION_CH: f32 = 12.2;
/// The stepper's arrows, one each side of the question.
const STEPPER_W: f32 = 30.;

/// How many lines `words` wrap to in `width` points, at `per_char` points
/// a character.
fn lines(words: &str, per_char: f32, width: f32, most: f32) -> f32 {
    (words.chars().count() as f32 * per_char / width.max(1.))
        .ceil()
        .clamp(1., most)
}

/// The words a signal shows: where it is from, what it asks, and the one
/// quieter line under it.
struct Words {
    kicker: String,
    ask: String,
    more: Option<(String, bool)>,
}

fn words(s: &State, signal: &Signal) -> Words {
    match signal {
        Signal::Start(confirm) => Words {
            kicker: format!(
                "Nova proposes · {}",
                profile_name(s, &confirm.start.profile_id)
            ),
            ask: confirm.start.prompt.clone(),
            more: Some((
                match &confirm.message {
                    Some(message) => format!("{message} Approvals stay on."),
                    None => "A new project. Approvals stay on.".to_string(),
                },
                false,
            )),
        },
        Signal::Decision(stack) => {
            let first = stack.first();
            let stepping = first.is_some_and(|a| {
                s.mission.queue.stepping.as_deref() == Some(a.source_ref.as_str())
            });
            let many = stack.len() > 1 && !stepping;
            let nudged = stack.iter().any(nudging);
            let now = s.mission.now_ms();
            let more = match first {
                Some(first) if nudged => Some((
                    format!("This has waited {}.", elapsed(first.raised_at, now)),
                    true,
                )),
                Some(first) if !many => first.why.clone().map(|why| (why, false)),
                _ => None,
            };
            // Where it is from and how long it has waited; the kind and
            // what waits on it are the sheet's to say.
            let kicker = first.map_or_else(String::new, |a| {
                let mut k = format!("{} › {}", profile_name(s, &a.profile_id), a.project_title);
                if let Some(sub) = &a.subagent_title {
                    k.push_str(&format!(" › {sub}"));
                }
                k.push_str(&format!(" · {}", elapsed(a.raised_at, now)));
                k
            });
            Words {
                kicker,
                ask: headline(s, stack),
                more,
            }
        }
    }
}

/// The question's measure in a spotlight `width` wide.
fn measure(width: f32) -> f32 {
    width - 2. * STEPPER_W
}

/// The quieter line shows only when the question takes one line.
fn shows_more(w: &Words, width: f32) -> bool {
    w.more.is_some() && lines(&w.ask, QUESTION_CH, measure(width), 2.) < 2.
}

/// The height the spotlight takes for `signal` at `width`.
pub fn spot_height(s: &State, signal: &Signal, width: f32) -> f32 {
    let w = words(s, signal);
    let mut h =
        KICKER_H + SPOT_GAP + QUESTION_LINE * lines(&w.ask, QUESTION_CH, measure(width), 2.);
    if shows_more(&w, width) {
        h += 2. + WHY_LINE;
    }
    h + BUTTONS_GAP + BUTTONS_H
}

/// One arrow of the stepper, beside the question.
fn step_button(s: &State, key: &str, glyph: &str, label: &str, forward: bool) -> El {
    let p = &s.palette;
    el().key(key.to_string())
        .size(26., 26.)
        .radius(13.)
        .center()
        .hover_fill(p.hover)
        .press_scale(crate::design::motion::press())
        .role("button")
        .label(label.to_string())
        .help(if forward {
            "The next one  →"
        } else {
            "The one before  ←"
        })
        .on_press(move |s: &mut State, tx: &mut Tx| {
            step(s, forward, tx);
        })
        .child(
            text(glyph.to_string())
                .font(TextStyle::new(17., 400.))
                .color(p.text_faint),
        )
}

/// The spotlight: the one signal Nova holds up, `at` of `signals`, typeset
/// under the optic: where it is from, the question at the largest size on
/// the screen, one quieter line, its buttons, and arrows to the others on
/// each side. `width` wide and exactly [`spot_height`] tall.
pub fn spotlight(s: &State, signals: &[Signal], at: usize, width: f32) -> Option<El> {
    let p = &s.palette;
    let signal = signals.get(at)?;
    let w = words(s, signal);
    let inner = measure(width);
    let height = spot_height(s, signal, width);
    let nudged = matches!(signal, Signal::Decision(stack) if stack.iter().any(nudging));
    let more_shown = shows_more(&w, width);
    let mut kicker = w.kicker.clone();
    if signals.len() > 1 {
        kicker.push_str(&format!("  ·  {} of {}", at + 1, signals.len()));
    }
    let ask_lines = lines(&w.ask, QUESTION_CH, inner, 2.);
    let source_ref = match signal {
        Signal::Decision(stack) => stack.first().map(|a| a.source_ref.clone()),
        Signal::Start(_) => None,
    };
    let arrow = |key: &str, glyph: &str, label: &str, forward: bool| {
        if signals.len() > 1 {
            step_button(s, key, glyph, label, forward)
        } else {
            el().size(26., 26.)
        }
    };
    let mut body = col()
        .w_full()
        .items_center()
        .child(
            el().w_full().h(KICKER_H).center().child(
                text(kicker)
                    .key("mc-deck-kicker")
                    .font(TextStyle::new(11.5, 400.).features("'tnum' 1"))
                    .color(if nudged { p.warning } else { p.text_faint })
                    .truncate(),
            ),
        )
        .child(
            row()
                .key("mc-deck-steps")
                .w_full()
                .mt(SPOT_GAP)
                .h(QUESTION_LINE * ask_lines)
                .center_y()
                .child(arrow("mc-deck-prev", "‹", "The one before", false))
                .child(
                    el().grow(1.)
                        .min_w(0.)
                        .h(QUESTION_LINE * ask_lines)
                        .px(STEPPER_W - 26.)
                        .child(question(s, w.ask.clone(), source_ref.as_deref(), true).w_full()),
                )
                .child(arrow("mc-deck-next", "›", "The next one", true)),
        );
    if more_shown && let Some((more, warn)) = w.more {
        body = body.child(
            el().w(inner).mt(2.).h(WHY_LINE).center().child(
                text(more)
                    .font(TextStyle::new(12.5, 400.).lh(WHY_LINE))
                    .color(if warn { p.warning } else { p.text_muted })
                    .truncate(),
            ),
        );
    }
    let (key, buttons, press): (String, El, Option<AttentionItem>) = match signal {
        // No default here either: starting work is the person's click.
        Signal::Start(_) => (
            "mc-confirm".into(),
            row()
                .gap(8.)
                .center_y()
                .child(
                    button(
                        s,
                        "mc-confirm-start".into(),
                        "Start (approvals on)",
                        Weight::Plain,
                    )
                    .on_press(confirm_start),
                )
                .child(
                    button(s, "mc-confirm-cancel".into(), "Cancel", Weight::Quiet).on_press(
                        |s: &mut State, tx: &mut Tx| {
                            tx.animated();
                            s.mission.queue.confirm = None;
                            super::reframe(s);
                        },
                    ),
                ),
            None,
        ),
        Signal::Decision(stack) => {
            let key = format!("mc-q-{}", signal.id());
            let buttons = choices(s, stack, &key);
            (key, buttons, stack.first().cloned())
        }
    };
    body = body.child(
        row()
            .w_full()
            .mt(BUTTONS_GAP)
            .h(BUTTONS_H)
            .center()
            .child(buttons),
    );
    let mut block = col()
        .key(key)
        .w(width)
        .h(height)
        // The words change at once as the line runs, so two questions never
        // sit on top of each other: the line is what moves.
        .transition(rune::Transition::none())
        .role("group")
        .label(match signal {
            Signal::Start(_) => "Nova proposes a project".to_string(),
            Signal::Decision(stack) => format!(
                "Needs you: {}",
                stack.first().map_or("", |a| a.question.as_str())
            ),
        })
        .child(body);
    if let Some(item) = press {
        block = block.on_press(move |s: &mut State, tx: &mut Tx| {
            // A press on the spotlight (not a button) goes to its node.
            tx.animated();
            super::go_to_attention(s, &item, tx);
        });
    }
    Some(block)
}
