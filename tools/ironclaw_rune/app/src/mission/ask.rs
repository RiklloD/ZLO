//! The question on the open sheet: what it asks, why, and the answers it
//! offers, as things to press. The rules for what may be a default are the
//! queue's (`queue::answers`).

use rune::{El, Tx, col, el, row, text};
use zlo_client::mission::AttentionItem;

use super::asking::{self, Weight};
use super::queue::{self, Answer};
use super::{edit, optics};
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
fn take(s: &mut State, answer: &Answer, tx: &mut Tx) {
    if queue::settles(s, answer) || queue::leaves(s, answer) {
        queue::take(s, answer, tx);
    } else {
        super::sheet::open_full(s);
    }
}

/// A number key while a sheet asks: the answer with that number. The key is
/// taken whether or not it answers: an approval has no numbers.
pub(super) fn take_number(s: &mut State, n: usize, tx: &mut Tx) -> bool {
    let waiting = waiting(s);
    let Some(stack) = waiting.first() else {
        return false;
    };
    if queue::numbered(stack)
        && let Some(answer) = queue::answers(s, stack).get(n.wrapping_sub(1))
    {
        take(s, answer, tx);
    }
    true
}

/// The open sheet's question the person may answer in their own words.
pub(super) fn takes_words(s: &State) -> Option<String> {
    let first = waiting(s).into_iter().next()?.into_iter().next()?;
    queue::takes_words(&first).then_some(first.source_ref)
}

/// Whether the open sheet's question comes with answers to press.
pub(super) fn offers_answers(s: &State) -> bool {
    let first = waiting(s).into_iter().next();
    first.is_some_and(|stack| !queue::answers(s, &stack).is_empty())
}

/// One question with its answers. `numbered`: the number keys take them.
fn question(s: &State, stack: &[AttentionItem], numbered: bool) -> El {
    let p = &s.palette;
    let Some(first) = stack.first() else {
        return el();
    };
    let stepping = s.mission.queue.stepping.as_deref() == Some(first.source_ref.as_str());
    let many = stack.len() > 1 && !stepping;
    let ask = asking::asked(s, stack);
    let mut said = col().w_full().gap(8.).child(
        text(ask.clone())
            .key(queue::question_id(&first.source_ref))
            .font(optics::lead())
            .color(p.text)
            .w_full()
            .wrap_anywhere()
            .max_lines(6),
    );
    // Each thing it would let through, letter for letter: the reading face
    // joins "--" into a dash.
    if let Some(each) = asking::unseen(s, stack) {
        said = said.child(col().w_full().gap(4.).children(each.into_iter().map(|one| {
            text(one.to_string())
                .font(optics::line().mono())
                .color(p.text_muted)
                .w_full()
                .wrap_anywhere()
                .max_lines(3)
        })));
    } else if let Some(why) = &first.why {
        said = said.child(
            text(why.clone())
                .font(optics::reading())
                .color(p.text_muted)
                .w_full()
                .wrap(),
        );
    }
    if let Some(change) = asking::change(s, stack) {
        said = said.child(edit::view(s, change, f32::MAX, edit::MANY).w_full());
    }
    let about = |id: &str| {
        let of = first.choices.iter().find(|c| c.id == id);
        of.and_then(|c| c.description.clone())
    };
    let numbered = numbered && queue::numbered(stack);
    let answers = queue::answers(s, stack);
    let explained = answers.iter().any(|a| about(a.choice_id()).is_some());
    let mut offers = if explained {
        col().w_full().gap(6.)
    } else {
        row().w_full().flex_wrap().gap(8.)
    };
    let nothing = answers.is_empty() && stack.len() == 1;
    for (i, answer) in answers.into_iter().enumerate() {
        let n = (numbered && i < 9).then_some(i + 1);
        let about = about(answer.choice_id()).filter(|_| explained);
        let weight = if answer.default {
            Weight::Primary
        } else {
            Weight::Plain
        };
        let plate = asking::plate(
            s,
            answer.key.clone(),
            n,
            &answer.label,
            about.as_deref(),
            weight,
        );
        offers = offers.child(
            if explained { plate.w_full() } else { plate }
                .on_press(move |s: &mut State, tx: &mut Tx| take(s, &answer, tx)),
        );
    }
    if stack.len() > 1 {
        let first_ref = first.source_ref.clone();
        let label = if stepping {
            "Answer together"
        } else {
            "One by one"
        };
        offers = offers.child(
            asking::plate(
                s,
                format!("mc-q-{first_ref}-step"),
                None,
                label,
                None,
                Weight::Quiet,
            )
            .on_press(move |s: &mut State, tx: &mut Tx| queue::step_through(s, &first_ref, tx)),
        );
    }
    let mut block = col()
        .key(format!("mc-q-{}", first.source_ref))
        .w_full()
        .gap(16.)
        .role("group")
        .label(format!("Needs you: {ask}"))
        .child(said)
        .children((!nothing).then_some(offers));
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
