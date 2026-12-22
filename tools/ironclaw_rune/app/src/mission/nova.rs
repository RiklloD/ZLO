//! Nova's voice: words at the foot of the garden, the way a film speaks. No
//! panel, no composer, no counters. It is one of these at a time:
//!
//! - **at rest** (`rest.rs`), one sentence about the day, its nouns the way
//!   there;
//! - **asking** (`asking.rs`), a decision that waits on the person;
//! - **catching the person up** (`round.rs`), one result after another;
//! - **listening** (`listen.rs`), the person's own words as they type them;
//! - **talking** (`talk.rs`), the conversation, over that same writing line;
//! - and over any of these one passing line: what settled, what failed.
//!
//! Nova itself is the lantern in the middle of the garden: it leans towards
//! what it speaks about ([`attends`]) and light walks out from it while it
//! thinks ([`thinking`]). A press on it opens the conversation.

use rune::{Color, Cursor, El, Spring, SpringPair, Transition, Tx, col, el, row, text};
use rune_kit::Kit;

use super::bar::{self, Address};
use super::model::NodeId;
use super::orrery::DISC;
use super::{asking, listen, optics, phrase, queue, rest, round, stage, talk};
use crate::state::State;

/// The caption's measure, and its foot above the page's edge.
const WIDTH: f32 = 620.;
const FOOT: f32 = 20.;
/// The writing line's own foot: its keys stand under it.
const WRITING_FOOT: f32 = 12.;
/// A page lower than this has less to give the words.
pub(super) const LOW: f32 = 600.;
/// Over the caption, before the garden begins.
const CLEAR: f32 = 14.;
/// The conversation's share of the page.
const TALK: f32 = 0.56;

/// The planet Nova turns to: the one under the pointer (in the garden or in
/// its words), the one it speaks about, else the one its question is about.
pub(super) fn attends(s: &State) -> Option<String> {
    let m = &s.mission;
    if let Some(id) = m.hover.as_ref().and_then(|id| talk::profile_of(s, id)) {
        return Some(id);
    }
    if talk::showing(s) {
        // The one the words being written are for, else what it just said.
        if let Address::Profile { id, .. } = bar::address(s) {
            return Some(id);
        }
        return talk::reading(s);
    }
    if m.focus.is_some() || queue::folded(s) {
        return None;
    }
    if m.bar.commanding()
        && let Address::Profile { id, .. } = bar::address(s)
    {
        return Some(id);
    }
    queue::spotlight(s).map(|x| x.profile_id().to_string())
}

/// Whether Nova is at work on something the person asked it.
pub(super) fn thinking(s: &State) -> bool {
    talk::chat(s).is_some_and(|c| c.running_run().is_some())
}

/// The caption's width: its measure, or what the window has.
fn width(s: &State) -> f32 {
    let [left, right] = stage::edges(s);
    WIDTH.min(right - left - 48.).max(200.)
}

/// What the foot of the page shows.
enum Now {
    Talking,
    Listening,
    /// A question, answered in the person's own words.
    Answering,
    Folded,
    /// A panel has the person's attention: Nova keeps still.
    Still,
    /// A result on the way of catching up, or its end.
    Telling,
    Asking,
    Resting,
}

fn now(s: &State) -> Now {
    if talk::showing(s) {
        Now::Talking
    } else if s.mission.bar.commanding() {
        match bar::address(s) {
            Address::Answer { .. } => Now::Answering,
            _ => Now::Listening,
        }
    } else if talk::fold(s).is_some() {
        Now::Folded
    } else if queue::folded(s) {
        Now::Still
    } else if round::speaks(s) {
        Now::Telling
    } else if asking::asking(s) {
        Now::Asking
    } else {
        Now::Resting
    }
}

/// The conversation's height, writing line included.
fn talk_height(s: &State) -> f32 {
    let h = s.mission.size[1];
    if talk::has_words(s) {
        (h * TALK).clamp(280., 580.)
    } else {
        listen::height(s, width(s)) + WRITING_FOOT + CLEAR
    }
}

/// How much of the page's foot the caption keeps: the garden stands above it.
pub(super) fn room(s: &State) -> f32 {
    let w = width(s);
    let h = s.mission.size[1];
    // A low window gives the words less so the garden stays one.
    let most = h * 0.42;
    let caption = match now(s) {
        // The first of the column's faded top is as good as bare: the garden's
        // near rim may stand there, and no more, or the oldest words show
        // through the name of the planet in front.
        Now::Talking => return talk_height(s) - if talk::has_words(s) { 14. } else { 0. },
        Now::Listening => listen::height(s, w) + WRITING_FOOT + CLEAR,
        Now::Answering => {
            asking::height_over_writing(s, w) + listen::height(s, w) + WRITING_FOOT + CLEAR + 12.
        }
        Now::Folded => {
            let more = talk::fold(s).map_or(0., |fold| {
                let font = optics::reading();
                let (words, measure) = remarked(s, fold, w);
                let lines = phrase::lines(&words, &font, measure).clamp(1, remark_lines(w));
                (lines as f32 - 2.).max(0.) * font.line_height
            });
            96. + more
        }
        Now::Still => 30.,
        Now::Telling => round::height(s, w) + FOOT + CLEAR,
        Now::Asking => asking::height(s, w) + FOOT + CLEAR,
        Now::Resting if s.mission.focus.is_some() => {
            let intro = rest::introduction_height(s, w);
            58. + if intro > 0. { intro + 8. } else { 0. }
        }
        Now::Resting => rest::height(s, w) + 38. + FOOT + CLEAR,
    };
    // A passing line stands over all of these, except where it is the caption.
    let resting = matches!(now(s), Now::Resting) && s.mission.focus.is_none();
    let over = match &s.mission.toast {
        Some(toast) if !resting => {
            let font = optics::line();
            6. + phrase::lines(&toast.text, &font, passing_width(s)) as f32 * font.line_height
        }
        _ => 0.,
    };
    (caption + over).min(most)
}

/// The lantern's own press: Nova's conversation.
pub(super) fn lantern(s: &State) -> Option<El> {
    let lamp = &s.mission.rig.lamp;
    Some(
        el().key("mc-nova")
            .pin(Some(0.), Some(0.), None, None)
            .size(DISC, DISC)
            .radius(DISC / 2.)
            .live_offset(&lamp.disc)
            .live_scale(&lamp.disc_k)
            .role("button")
            .cursor(Cursor::Pointer)
            .label("Nova: open the conversation")
            .click_slop(stage::SLOP)
            .on_drag(|s: &mut State, d: &mut rune::Drag, tx: &mut Tx| {
                stage::dragged(s, d, tx);
            })
            .on_press(talk::toggle),
    )
}

/// A press on a planet while the person writes says who the words are for;
/// a second press on it goes there. `false` when the press is the garden's.
pub(super) fn pressed(s: &mut State, id: &NodeId) -> bool {
    let NodeId::Profile(profile_id) = id else {
        return false;
    };
    let words = !s.mission.bar.input.text.trim().is_empty();
    if !words || !s.mission.bar.commanding() {
        return false;
    }
    match bar::address(s) {
        Address::Profile { id, .. } if &id == profile_id => false,
        Address::Answer { .. } => false,
        _ => {
            bar::pick(s, profile_id);
            true
        }
    }
}

/// Put away what Nova holds open over the garden (Escape, or a press on the
/// bare sand): the writing line, the conversation, the line it folded to, a
/// failure that was read. `false` when there was none of it.
pub(super) fn hush(s: &mut State) -> bool {
    if talk::showing(s) || s.mission.bar.commanding() {
        bar::dismiss(s);
        return true;
    }
    if talk::fold(s).is_some() && !queue::folded(s) {
        s.mission.talk.fold = None;
        return true;
    }
    if s.mission.toast.as_ref().is_some_and(|t| t.retry.is_some()) {
        s.mission.toast = None;
        return true;
    }
    false
}

/// The room either side of a quiet action's words.
pub(super) const ACTION_PAD: f32 = 11.;

/// A quiet action: words, and the key that does the same.
pub(super) fn action(s: &State, key: &str, label: String, hint: &str) -> El {
    let p = &s.palette;
    row()
        .key(key.to_string())
        .h(28.)
        .px(ACTION_PAD)
        .gap(7.)
        .center_y()
        .radius(optics::CONTROL_RADIUS)
        .hover_group()
        .hover_fill(optics::wash(p))
        .press_scale(crate::design::motion::press())
        .role("button")
        .cursor(Cursor::Pointer)
        .label(label.clone())
        .child(
            text(label)
                .font(optics::word())
                .color(p.text_muted)
                .group_color(p.text)
                .nowrap(),
        )
        .children((!hint.is_empty()).then(|| {
            text(hint.to_string())
                .font(optics::small())
                .color(p.text_faint)
        }))
}

/// How Nova's words come and go: they rise a little into place, and leave
/// faster than they came.
pub(super) fn rise() -> Transition {
    let mut t = Transition::offset(0., 7.);
    t.insertion.opacity = 0.;
    t.removal = rune::Effect {
        opacity: 0.,
        ..rune::Effect::IDENTITY
    };
    t.springs(SpringPair::with_exit_ratio(Spring::new(0.26, 0.), 0.45))
}

/// `line` as the `nth` of a caption's lines: each settles a breath after
/// the one above it.
pub(super) fn settling(line: El, nth: usize) -> El {
    line.transition(rise()).enter_delay(0.05 * nth as f32)
}

/// The measure of a passing line, beside the way back or on.
fn passing_width(s: &State) -> f32 {
    width(s) * 0.8
}

/// What settled or failed a moment ago, and the way back or on.
fn passing(s: &State, toast: &super::Toast, large: bool) -> El {
    let p = &s.palette;
    let font = if large {
        optics::lead()
    } else {
        optics::line()
    };
    let measure = phrase::balanced(&toast.text, &font, passing_width(s));
    let words = text(toast.text.clone())
        .key("mc-toast-words")
        .font(font)
        .color(if large { p.text } else { p.text_muted })
        .max_w(measure)
        .wrap()
        .align(rune::Align::Center);
    let mut line = row()
        .key(format!("mc-toast-{}", toast.text))
        .gap(4.)
        .center()
        .flex_wrap()
        .role("status")
        .child(words);
    if toast.undo {
        line = line.child(
            action(
                s,
                "mc-toast-undo",
                "Undo".into(),
                zlo_client::mac_or!("⌘Z", "Ctrl+Z"),
            )
            .on_press(|s: &mut State, tx: &mut Tx| {
                super::undo_settle(s, tx);
            }),
        );
    }
    if let Some(request) = &toast.retry {
        let request = (**request).clone();
        line = line.child(
            action(s, "mc-toast-retry", "Try again".into(), "").on_press(
                move |s: &mut State, tx: &mut Tx| {
                    tx.animated();
                    s.mission.toast = None;
                    super::live::send(s, request.clone());
                },
            ),
        );
    }
    settling(line, 0)
}

/// The words the conversation folded to, and their measure.
fn remarked(s: &State, fold: &talk::Fold, width: f32) -> (String, f32) {
    let words = if fold.words.is_empty() {
        talk::last_answer(s).unwrap_or_else(|| "Have a look.".into())
    } else {
        fold.words.clone()
    };
    let measure = phrase::balanced(&words, &optics::reading(), width * 0.9);
    (words, measure)
}

/// Beside a page the garden is narrow, and the same words take more lines.
fn remark_lines(width: f32) -> usize {
    if width < 420. { 5 } else { 2 }
}

/// What the conversation folded to when the person went to look at what it
/// named: that line, and the way back.
fn remark(s: &State, fold: &talk::Fold, width: f32) -> Vec<El> {
    let p = &s.palette;
    let (words, measure) = remarked(s, fold, width);
    // The line is only how the answer begins: the way back is the way to it.
    let back = if fold.more || talk::says_more(s, &words) {
        "Read all of it"
    } else {
        "Back to Nova"
    };
    vec![
        settling(
            text(words)
                .key("mc-fold")
                .font(optics::reading())
                .color(p.text)
                .max_w(measure)
                .align(rune::Align::Center)
                .wrap()
                .max_lines(remark_lines(width)),
            0,
        ),
        settling(
            action(s, "mc-fold-back", back.into(), "/")
                .mt(4.)
                .on_press(talk::open),
            1,
        ),
    ]
}

/// The floor under the conversation: the lamplight does not reach it, so
/// words read there as on a page.
fn dusk(s: &State, tall: f32) -> El {
    let bg = s.palette.bg;
    let at = |a: f32| -> Color { bg.alpha(a) };
    el().key("mc-dusk")
        .pin(Some(0.), None, Some(0.), Some(0.))
        .h(tall + 70.)
        .linear_gradient(
            std::f32::consts::PI,
            [
                (0., at(0.)),
                (0.16, at(0.55)),
                (0.34, at(0.86)),
                (1., at(0.94)),
            ],
        )
        .inert()
        .a11y_hidden()
        .transition(Transition::opacity())
}

pub fn view(s: &State, k: &Kit) -> Vec<El> {
    let m = &s.mission;
    let [left, right] = stage::edges(s);
    let w = width(s);
    let now = now(s);
    let writing = matches!(now, Now::Talking | Now::Listening | Now::Answering);
    let resting = matches!(now, Now::Resting) && m.focus.is_none();
    let toast = m.toast.as_ref().map(|t| passing(s, t, resting));
    let mut caption = col()
        .key("mc-caption")
        .pin(Some(left), None, Some(m.size[0] - right), Some(0.))
        .pb(if writing { WRITING_FOOT } else { FOOT })
        .items_center();
    let mut out = Vec::new();
    match now {
        // The garden comes first (`orrery/dawn.rs`).
        Now::Resting | Now::Asking | Now::Folded if m.rig.hushed() => return out,
        Now::Resting if resting => caption = caption.children(rest::view(s, w, toast)),
        _ => {
            caption = caption.children(toast);
            caption = match now {
                Now::Talking => {
                    if talk::has_words(s) {
                        let tall = talk_height(s);
                        out.push(dusk(s, tall));
                        let column = tall - listen::height(s, w) - WRITING_FOOT - 22.;
                        caption = caption.child(talk::view(s, k, w, column.max(80.)).mb(22.));
                    }
                    caption.child(listen::view(s, w))
                }
                Now::Listening => caption.child(listen::view(s, w)),
                Now::Answering => caption
                    .children(asking::over_writing(s, w))
                    .child(el().h(12.))
                    .child(listen::view(s, w)),
                Now::Folded => match talk::fold(s) {
                    Some(fold) => caption.children(remark(s, fold, w)),
                    None => caption,
                },
                Now::Still => caption,
                Now::Telling => caption.children(round::view(s, w)),
                Now::Asking => caption.children(asking::view(s, w)),
                Now::Resting => caption.children(rest::view(s, w, None)),
            };
        }
    }
    out.push(caption);
    out
}
