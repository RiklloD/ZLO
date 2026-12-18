//! What needs the person, above the bar: at most three compact decision
//! cards, shown only while something waits and folded to a count while the
//! person types. The same card is the sheet's "needs you" block.
//!
//! **The safety rule (design section 9.3).** `Enter` takes the recommended
//! choice only on a question, a failed check or a broken turn, and only when
//! the agent itself recommended it. On an approval, a CLI approval, a
//! sign-in, a secret or a link request nothing is preselected, every button
//! has the same weight, and `Enter` does nothing: the person clicks. Nova's
//! suggestion is words beside a question's buttons, never a default, and is
//! dropped for every other kind ([`suggestion`]).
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

/// Decision cards drawn at once.
pub const MAX_CARDS: usize = 3;
pub const CARD_W: f32 = 640.;
/// A compact card's height with the gap under it.
const CARD_ROOM: f32 = 50.;
/// The folded count's height with the gap under it.
const PILL_ROOM: f32 = 34.;
/// A two-line compact card's extra height.
const SECOND_LINE: f32 = 33.;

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

/// A small text button on the map's cards.
pub fn button(s: &State, key: String, label: &str, weight: Weight) -> El {
    let p = &s.palette;
    let (fill, ink, hover) = match weight {
        Weight::Primary => (p.text, p.bg, p.text.alpha(0.86)),
        Weight::Plain => (p.text.alpha(0.075), p.text, p.active),
        Weight::Quiet => (Color::TRANSPARENT, p.text_muted, p.hover),
    };
    row()
        .key(key)
        .h(28.)
        .px(10.)
        .center()
        .radius(14.)
        .fill(fill)
        .shadow(
            2.,
            5.,
            Color::BLACK.alpha(if weight == Weight::Primary { 0.14 } else { 0. }),
        )
        .hover_fill(hover)
        .press_scale(crate::design::motion::press())
        .role("button")
        .label(label.to_string())
        .child(
            text(label.to_string())
                .font(TextStyle::new(12.5, 500.))
                .color(ink),
        )
}

fn caption(s: &State, words: String, ink: Color) -> El {
    let _ = s;
    text(words).font(TextStyle::new(11.5, 500.)).color(ink)
}

/// One decision card for a stack of one or several items. `full` (the
/// sheet, and the first card of the queue) shows the context line.
pub fn card(s: &State, stack: &[AttentionItem], full: bool, width: f32) -> El {
    let p = &s.palette;
    let Some(first) = stack.first() else {
        return el();
    };
    let key = format!("mc-q-{}", first.source_ref);
    let stepping = s.mission.queue.stepping.as_deref() == Some(first.source_ref.as_str());
    let many = stack.len() > 1 && !stepping;
    let walked = stack
        .iter()
        .any(|a| s.mission.walked.as_deref() == Some(a.source_ref.as_str()));
    let nudged = stack.iter().any(nudging);
    let now = s.mission.now_ms();

    let profile = s
        .mission
        .store
        .map
        .profiles
        .iter()
        .find(|x| x.profile_id == first.profile_id)
        .map(|x| x.display_name.clone())
        .unwrap_or_default();
    let mut place = format!(
        "{} · {profile} › {}",
        kind_label(first.kind),
        first.project_title
    );
    if let Some(sub) = &first.subagent_title {
        place.push_str(&format!(" › {sub}"));
    }
    let mut head = row().w_full().gap(8.).center_y().child(
        el().grow(1.).min_w(0.).child(
            text(place.to_uppercase())
                .font(TextStyle::new(10.5, 600.))
                .color(if nudged { p.warning } else { p.text_faint })
                .truncate(),
        ),
    );
    if first.blocks > 0 {
        head = head.child(caption(
            s,
            format!("{} waiting on this", first.blocks),
            p.text_muted,
        ));
    }
    head = head.child(caption(s, elapsed(first.raised_at, now), p.text_faint));

    let title = headline(s, stack);
    let question = |words: String| text(words).font(TextStyle::new(13.5, 600.)).color(p.text);
    let mut body = col().w_full().gap(6.).child(head);
    if full {
        body = body.child(question(title.clone()).wrap());
    }
    if nudged {
        body = body.child(caption(
            s,
            format!("Nova: this has waited {}.", elapsed(first.raised_at, now)),
            p.warning,
        ));
    }
    if full
        && !many
        && let Some(why) = &first.why
    {
        body = body.child(
            text(why.clone())
                .font(TextStyle::new(12.5, 400.))
                .color(p.text_muted)
                .wrap(),
        );
    }

    // The buttons: one per choice. Only a kind that allows a default shows
    // one, and only the agent's own recommendation is it.
    let default = (!many).then(|| enter_choice(first)).flatten();
    let refs: Vec<String> = stack.iter().map(|a| a.source_ref.clone()).collect();
    let mut buttons = row().gap(6.).center_y();
    if full {
        buttons = buttons.w_full();
    }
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
    body = if full {
        body.child(buttons)
    } else {
        // Compact: where it is from, the question and its buttons on one
        // line; in a narrow stage the question takes a line of its own, so
        // it reads whole instead of ending mid-word. The sheet has the rest.
        let dot = el()
            .size(7., 7.)
            .radius(3.5)
            .shadow(0., 8., p.warning.alpha(0.5))
            .fill(if first.seen_at.is_some() {
                p.warning.alpha(0.5)
            } else {
                p.warning
            });
        let from = caption(s, profile.clone(), p.text_muted);
        if two_lines(s, stack, width) {
            col()
                .w_full()
                .gap(5.)
                .child(
                    row()
                        .w_full()
                        .gap(8.)
                        .center_y()
                        .child(dot)
                        .child(from)
                        .child(el().grow(1.).min_w(0.).child(question(title).truncate())),
                )
                .child(row().w_full().justify_end().child(buttons))
        } else {
            col().w_full().child(
                row()
                    .w_full()
                    .gap(9.)
                    .center_y()
                    .child(dot)
                    .child(from)
                    .child(el().grow(1.).min_w(0.).child(question(title).truncate()))
                    .child(buttons),
            )
        }
    };

    let border = if nudged {
        p.warning.alpha(0.7)
    } else if walked {
        p.text.alpha(0.55)
    } else {
        p.border_strong
    };
    let item = first.clone();
    super::optics::glass(col(), p)
        .key(key)
        .w(width)
        .px(12.)
        .py(if full { 12. } else { 7. })
        .radius(16.)
        .shadow(
            4.,
            12.,
            Color::BLACK.alpha(if p.light { 0.06 } else { 0.22 }),
        )
        .border_gradient(1., border, p.border)
        .transition(crate::design::motion::pop(6.))
        .role("group")
        .label(format!("Needs you: {}", first.question))
        .on_press(move |s: &mut State, tx: &mut Tx| {
            // A press on the card (not a button) goes to its node.
            tx.animated();
            super::go_to_attention(s, &item, tx);
        })
        .child(body)
}

/// Nova's proposed start, above everything else that waits.
fn confirm_card(s: &State, confirm: &Confirm) -> El {
    let p = &s.palette;
    let profile = s
        .mission
        .store
        .map
        .profiles
        .iter()
        .find(|x| x.profile_id == confirm.start.profile_id)
        .map_or_else(
            || confirm.start.profile_id.clone(),
            |x| x.display_name.clone(),
        );
    let mut body = col()
        .w_full()
        .gap(6.)
        .child(
            text("NOVA · START A PROJECT")
                .font(TextStyle::new(10.5, 600.))
                .color(p.text_faint),
        )
        .child(
            text(format!(
                "Nova wants to start a project in {profile} — approvals stay on"
            ))
            .font(TextStyle::new(13.5, 600.))
            .color(p.text)
            .wrap(),
        )
        .child(
            text(confirm.start.prompt.clone())
                .font(TextStyle::new(12.5, 400.))
                .color(p.text_muted)
                .wrap(),
        );
    if let Some(message) = &confirm.message {
        body = body.child(caption(s, message.clone(), p.text_faint));
    }
    // No default here either: starting work is the person's click.
    body = body.child(
        row()
            .gap(6.)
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
    );
    col()
        .key("mc-confirm")
        .w(CARD_W)
        .padding(12.)
        .radius(12.)
        .fill(p.surface_overlay)
        .border(1., p.border_strong)
        .transition(crate::design::motion::pop(6.))
        .child(body)
}

/// The rows above the bar, top to bottom: Nova's proposed start, then the
/// decision cards (or their count while the person types).
pub fn view(s: &State, typing: bool, width: f32) -> Vec<El> {
    let p = &s.palette;
    let mut out = Vec::new();
    if let Some(confirm) = &s.mission.queue.confirm {
        out.push(confirm_card(s, confirm).w(width));
    }
    // What the open sheet already asks is not asked twice.
    let open = s.mission.sheet.as_ref().and_then(|x| x.thread.clone());
    let stacks: Vec<_> = stacks(s)
        .into_iter()
        .filter(|stack| {
            !stack.iter().any(|a| {
                open.as_deref()
                    .is_some_and(|t| a.thread_id == t || a.root_thread_id == t)
            })
        })
        .collect();
    if stacks.is_empty() {
        return out;
    }
    // While the person types, or reads a sheet or the ledger, what else
    // waits is a count: one quiet pill, and `Space` still walks them.
    let reading = folded(s);
    if typing || reading {
        let waiting = if reading {
            stacks.len()
        } else {
            s.mission.store.map.attention.len()
        };
        let label = match (reading && s.mission.sheet.is_some(), waiting) {
            (true, 1) => "1 more needs you".to_string(),
            (true, n) => format!("{n} more need you"),
            (false, 1) => "1 needs you".to_string(),
            (false, n) => format!("{n} need you"),
        };
        out.push(
            row()
                .key("mc-queue-pill")
                .h(26.)
                .px(10.)
                .gap(7.)
                .center_y()
                .radius(13.)
                .fill(p.surface_overlay)
                .border(1., p.border_strong)
                .hover_fill(p.hover)
                .transition(crate::design::motion::pop(4.))
                .role("button")
                .label(format!("{label}. Go to the next one"))
                .help("Next  Space")
                .on_press(|s: &mut State, tx: &mut Tx| {
                    super::next_attention(s, tx);
                })
                .child(el().size(7., 7.).radius(3.5).fill(p.warning))
                .child(text(label).font(TextStyle::new(12., 500.)).color(p.warning)),
        );
        return out;
    }
    let limit = shown_cards(s);
    let more = stacks.len().saturating_sub(limit);
    if more > 0 {
        out.push(
            caption(s, format!("+ {more} more · Space walks them"), p.text_faint)
                .key("mc-queue-more"),
        );
    }
    // The first to answer sits nearest the bar.
    for stack in stacks.iter().take(limit).rev() {
        out.push(card(s, stack, false, width));
    }
    out
}

/// A sheet or the ledger is open: the person is reading one thing, and what
/// else waits folds to a count so the panel and the map keep their room.
fn folded(s: &State) -> bool {
    s.mission.sheet.is_some() || s.mission.ledger.is_some()
}

/// What a stack's card asks, in one line.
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

/// Whether a compact card `width` wide gives its question a line of its
/// own: when the question and its buttons would not both fit on one, the
/// question reads whole above them instead of ending in an ellipsis.
fn two_lines(s: &State, stack: &[AttentionItem], width: f32) -> bool {
    let Some(first) = stack.first() else {
        return false;
    };
    let chars = |words: &str| words.chars().count() as f32;
    let many = stack.len() > 1;
    let mut buttons: f32 = first
        .choices
        .iter()
        .map(|c| (chars(&c.label) + if many { 4. } else { 0. }) * 7.2 + 26.)
        .sum();
    if many {
        buttons += 96.;
    }
    if let Some(choice) = suggestion(s, first) {
        buttons += (chars(&choice.label) + 14.) * 6.2 + 6.;
    }
    let profile = s
        .mission
        .store
        .map
        .profiles
        .iter()
        .find(|x| x.profile_id == first.profile_id)
        .map_or(0., |x| chars(&x.display_name));
    let question = chars(&headline(s, stack)) * 7.9;
    24. + 7. + profile * 6.4 + question + buttons + 30. > width
}

/// Cards drawn now: three from the overview; one while a profile fills the
/// stage, where the map needs the room (the rest are a count, and `Space`).
fn shown_cards(s: &State) -> usize {
    if s.mission.focus.is_some() {
        1
    } else {
        MAX_CARDS
    }
}

/// How many lines `words` wrap to in `width` points, at `per_char` points
/// a character (a little wide, so the estimate never comes up short).
fn lines(words: &str, per_char: f32, width: f32) -> f32 {
    (words.chars().count() as f32 * per_char / width.max(1.))
        .ceil()
        .max(1.)
}

/// The height Nova's proposed start takes at `width`, with the gap under it.
fn confirm_room(confirm: &Confirm, width: f32) -> f32 {
    let inner = width - 24.;
    // The title names the profile; its fixed words are 43 characters.
    let title = 43 + confirm.start.profile_id.chars().count();
    let mut h = 24. + 14. + 6. + 19. * (title as f32 * 7.2 / inner).ceil().max(1.);
    h += 6. + 17. * lines(&confirm.start.prompt, 6.3, inner);
    if confirm.message.is_some() {
        h += 6. + 15.;
    }
    h + 6. + 28. + 8.
}

/// The room everything stacked above the bar takes at `width`, for the
/// camera: Nova's proposed start, the decision cards and their count. The
/// map is framed in what they leave.
pub fn room(s: &State, width: f32) -> f32 {
    let open = s.mission.sheet.as_ref().and_then(|x| x.thread.clone());
    let waiting: Vec<_> = stacks(s)
        .into_iter()
        .filter(|stack| {
            !stack.iter().any(|a| {
                open.as_deref()
                    .is_some_and(|t| a.thread_id == t || a.root_thread_id == t)
            })
        })
        .collect();
    let confirm = s
        .mission
        .queue
        .confirm
        .as_ref()
        .map_or(0., |c| confirm_room(c, width));
    if folded(s) {
        return confirm + if waiting.is_empty() { 0. } else { PILL_ROOM };
    }
    let shown = shown_cards(s);
    let more = if waiting.len() > shown { 22. } else { 0. };
    let cards: f32 = waiting
        .iter()
        .take(shown)
        .map(|stack| {
            if two_lines(s, stack, width) {
                CARD_ROOM + SECOND_LINE
            } else {
                CARD_ROOM
            }
        })
        .sum();
    cards + more + confirm
}
