//! The question on the open sheet: what it asks, why, and the answers it
//! offers, as things to press. The rules for what may be a default are the
//! queue's (`queue::answers`).

use rune::{Cursor, El, Tx, col, el, row, text};
use zlo_client::mission::AttentionItem;

use super::optics;
use super::queue::{self, Answer};
use crate::state::State;

/// What waits on the person in the open sheet, one stack per question.
pub(super) fn waiting(s: &State) -> Vec<Vec<AttentionItem>> {
    let Some(thread) = s.mission.sheet.as_ref().and_then(|x| x.thread.as_deref()) else {
        return Vec::new();
    };
    let mut all = queue::stacks(s);
    all.retain(|stack| {
        stack
            .iter()
            .any(|a| a.thread_id == thread || a.root_thread_id == thread)
    });
    all
}

/// Take an answer here. One that needs the thread itself (a page to sign in
/// on, a key to type) goes on to the full thread: this sheet is open already.
fn take(s: &mut State, answer: Answer, tx: &mut Tx) {
    let needs_thread = waiting(s)
        .iter()
        .flatten()
        .find(|a| answer.is_for(&a.source_ref))
        .is_some_and(|a| queue::act(a, answer.choice_id()) == queue::Act::Open);
    if needs_thread {
        super::sheet::open_full(s);
    } else {
        queue::choose(s, answer, tx);
    }
}

/// A number key while a sheet asks: the answer with that number.
pub(super) fn take_number(s: &mut State, n: usize, tx: &mut Tx) -> bool {
    let answer = waiting(s)
        .first()
        .filter(|stack| queue::by_number(stack))
        .and_then(|stack| queue::answers(s, stack).into_iter().nth(n.wrapping_sub(1)));
    match answer {
        Some(answer) => {
            take(s, answer, tx);
            true
        }
        None => false,
    }
}

/// One answer. The agent's own recommendation is solid; the rest are plain.
fn choice(s: &State, answer: Answer, n: Option<usize>, about: Option<String>) -> El {
    let p = &s.palette;
    let (fill, over, ink, quiet) = if answer.default {
        (p.text, p.text.mix(p.bg, 0.12), p.bg, p.bg.alpha(0.62))
    } else {
        (optics::wash(p), optics::wash_hover(p), p.text, p.text_muted)
    };
    let mut words = col().min_w(0.).shrink().child(
        text(answer.label.clone())
            .font(optics::name())
            .color(ink)
            .truncate(),
    );
    if let Some(about) = &about {
        words = words.child(
            text(about.clone())
                .font(optics::line())
                .color(quiet)
                .wrap()
                .max_lines(3),
        );
    }
    let line = row()
        .key(answer.key.clone())
        .px(14.)
        .gap(9.)
        .radius(11.)
        .fill(fill)
        .hover_fill(over)
        .press_scale(crate::design::motion::press())
        .role("button")
        .cursor(Cursor::Pointer)
        .label(answer.label.clone())
        .children(n.map(|n| {
            text(n.to_string())
                .font(optics::small().lh(19.))
                .color(quiet)
                .a11y_hidden()
        }))
        .child(words)
        .on_press(move |s: &mut State, tx: &mut Tx| take(s, answer.clone(), tx));
    if about.is_some() {
        line.w_full().py(10.).items_start()
    } else {
        line.h(38.).center_y()
    }
}

/// One question with its answers. `numbered`: the number keys take them.
fn question(s: &State, stack: &[AttentionItem], numbered: bool) -> El {
    let p = &s.palette;
    let Some(first) = stack.first() else {
        return el();
    };
    let stepping = s.mission.queue.stepping.as_deref() == Some(first.source_ref.as_str());
    let many = stack.len() > 1 && !stepping;
    let ask = queue::headline(s, stack);
    let mut said = col().w_full().gap(8.).child(
        text(ask.clone())
            .key(queue::question_id(&first.source_ref))
            .font(optics::lead())
            .color(p.text)
            .w_full()
            .wrap_anywhere()
            .max_lines(6),
    );
    if !many && let Some(why) = &first.why {
        said = said.child(
            text(why.clone())
                .font(optics::reading())
                .color(p.text_muted)
                .w_full()
                .wrap(),
        );
    }
    // Several alike: what each one is, so none is allowed unseen.
    if many {
        said = said.child(col().w_full().gap(4.).children(stack.iter().map(|a| {
            text(a.question.clone())
                .font(optics::line())
                .color(p.text_muted)
                .truncate()
        })));
    }
    let about = |id: &str| {
        let of = first.choices.iter().find(|c| c.id == id);
        of.and_then(|c| c.description.clone())
    };
    let numbered = numbered && queue::by_number(stack);
    let answers = queue::answers(s, stack);
    let explained = answers.iter().any(|a| about(a.choice_id()).is_some());
    let mut offers = if explained {
        col().w_full().gap(6.)
    } else {
        row().w_full().flex_wrap().gap(8.)
    };
    for (i, answer) in answers.into_iter().enumerate() {
        let n = (numbered && i < 9).then_some(i + 1);
        let about = explained.then(|| about(answer.choice_id()).unwrap_or_default());
        offers = offers.child(choice(s, answer, n, about.filter(|x| !x.is_empty())));
    }
    if stack.len() > 1 {
        let first_ref = first.source_ref.clone();
        let label = if stepping {
            "Answer together"
        } else {
            "One by one"
        };
        offers = offers.child(
            super::pane::word(s, &format!("mc-q-{first_ref}-step"), label)
                .h(38.)
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    tx.animated();
                    let q = &mut s.mission.queue;
                    q.stepping = match q.stepping.take() {
                        Some(on) if on == first_ref => None,
                        _ => Some(first_ref.clone()),
                    };
                }),
        );
    }
    let mut block = col()
        .key(format!("mc-q-{}", first.source_ref))
        .w_full()
        .gap(16.)
        .role("group")
        .label(format!("Needs you: {ask}"))
        .child(said)
        .child(offers);
    // Beside the answers, never in place of one.
    if !many && let Some(choice) = queue::suggestion(s, first) {
        block = block.child(
            text(format!("Nova suggests {}.", choice.label))
                .font(optics::line())
                .color(p.text_muted)
                .wrap(),
        );
    }
    block
}

/// Every question the open sheet holds.
pub(super) fn view(s: &State, waiting: &[Vec<AttentionItem>]) -> Vec<El> {
    waiting
        .iter()
        .enumerate()
        .map(|(i, stack)| question(s, stack, i == 0))
        .collect()
}
