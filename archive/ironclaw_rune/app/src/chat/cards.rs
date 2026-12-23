//! The cards a run waits on: a question, an approval, a sign-in. They share
//! one look, Mission Control's: what is asked is set to be read first, and
//! the answers are plates to press. Lime (the theme's warning) is on the rim
//! while the card waits on the person, and nowhere else.

use rune::{Cursor, El, TextEdit, Tx, col, el, icon, row, text};
use rune_kit::Kit;

use super::flow;
use crate::state::State;

/// How high a plate of one line is.
const PLATE_H: f32 = 34.;
/// The corner of plates, and of the blocks and lines beside them.
pub(super) const RADIUS: f32 = 10.;

/// How much a plate asks to be pressed.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Weight {
    /// The one that is picked, or that is taken most.
    Lit,
    Plain,
    /// Out of the way: words alone until the pointer is over them.
    Quiet,
}

/// The card itself. `open`: it waits on the person.
pub(super) fn frame(s: &State, key: String, open: bool) -> El {
    let p = &s.palette;
    let rim = if open {
        p.warning.alpha(0.4)
    } else {
        p.text.alpha(0.08)
    };
    col()
        .key(key)
        .role("group")
        .w_full()
        .gap(14.)
        .px(18.)
        .py(16.)
        .radius(16.)
        .border(1., rim)
        .fill(p.text.alpha(0.03))
        // Answering turns the rim quiet on the slide spring, not at once.
        .motion(crate::design::styles::Style::of(&s.prefs).slide)
        .transition(flow::rise(8.))
}

/// What is asked.
pub(super) fn asked(s: &State, words: String) -> El {
    text(words)
        .font(flow::type_at(s, 15., 22., 500.))
        .color(s.palette.text)
        .wrap()
        .selectable(true)
}

/// What there is to know about it.
pub(super) fn about(s: &State, words: String) -> El {
    text(words)
        .font(flow::type_at(s, 13., 20., 400.))
        .color(s.palette.text_muted)
        .wrap()
        .selectable(true)
}

/// An answer to press.
pub(super) struct Plate<'a> {
    pub label: &'a str,
    /// What it means, under it.
    pub about: Option<&'a str>,
    /// Its keys, beside it.
    pub keys: Option<&'a str>,
    pub weight: Weight,
    /// Another one was taken: it steps back and takes no press.
    pub dim: bool,
}

impl<'a> Plate<'a> {
    pub fn new(label: &'a str, weight: Weight) -> Self {
        Self {
            label,
            about: None,
            keys: None,
            weight,
            dim: false,
        }
    }

    pub fn build(self, s: &State) -> El {
        let p = &s.palette;
        let wash = |a: f32| p.text.alpha(a);
        let (fill, over, ink, quiet) = match self.weight {
            Weight::Lit => (p.text, p.text.mix(p.bg, 0.12), p.bg, p.bg.alpha(0.62)),
            Weight::Plain => (wash(0.08), wash(0.13), p.text, p.text_muted),
            Weight::Quiet => (wash(0.), wash(0.08), p.text_muted, p.text_faint),
        };
        let name = text(self.label.to_string())
            .font(flow::type_at(s, 13., 19., 500.))
            .color(ink)
            .wrap();
        let small = |words: &str, line: f32| {
            text(words.to_string())
                .font(flow::type_at(s, 12.5, line, 400.))
                .color(quiet)
        };
        let words = col()
            .min_w(0.)
            .shrink()
            .child(name)
            .children(self.about.map(|about| small(about, 18.).wrap()));
        let plate = row()
            .px(13.)
            .gap(8.)
            .radius(RADIUS)
            .fill(fill)
            .role("button")
            .label(self.label.to_string())
            // Picking fills it on the slide spring instead of the plate
            // cutting in, and it sinks a little while pressed.
            .motion(crate::design::styles::Style::of(&s.prefs).slide)
            .child(words)
            .children(self.keys.map(|keys| small(keys, 19.).a11y_hidden()));
        let plate = if self.about.is_some() {
            plate.w_full().py(8.)
        } else {
            plate.min_h(PLATE_H).py(6.).center_y()
        };
        if self.dim {
            return plate.opacity(0.4);
        }
        plate
            .hover_fill(over)
            .press_scale(crate::design::motion::press())
            .cursor(Cursor::Pointer)
    }
}

/// A row of plates. A quiet one that leads it stands with its words on the
/// card's edge.
pub(super) fn plates() -> El {
    row().w_full().flex_wrap().gap(8.)
}

/// The line in the plates' place once one was pressed.
pub(super) fn taken(s: &State, words: &str, k: &Kit) -> El {
    row()
        .min_h(PLATE_H)
        .gap(8.)
        .center_y()
        .child(crate::design::kit::Spinner::new().size(12.).build(k))
        .child(
            text(words.to_string())
                .font(flow::type_at(s, 13., 19., 400.))
                .color(s.palette.text_muted),
        )
}

/// How large the words of [`line`] are.
const LINE_SIZE: f32 = 13.5;

/// The writing itself, for [`line`]: a field that grows with its words.
pub(super) fn writing(s: &State, input: &TextEdit, hint: &str) -> El {
    crate::workspace::ui::plain_area(input, LINE_SIZE, hint, &s.palette)
}

/// A line to write in, `field` made by [`writing`]. `send`: what its round
/// button does, which is there once there is something to send.
pub(super) fn line(
    s: &State,
    key: &str,
    field: El,
    send: Option<impl Fn(&mut State, &mut Tx) + 'static>,
) -> El {
    use crate::workspace::ui;
    const SEND: f32 = 26.;
    let p = &s.palette;
    let high = ui::plain_area_line(LINE_SIZE);
    row()
        .w_full()
        .pl(13.)
        .pr(6.)
        .py(6.)
        .gap(8.)
        .items_end()
        .radius(RADIUS + 2.)
        .fill(p.text.alpha(0.05))
        .preserve_focus_on_press(true)
        .child(
            el().grow(1.)
                .min_w(0.)
                .py((SEND - high) / 2.)
                .child(ui::grow_box(field, high, 1, 6)),
        )
        .children(send.map(|send| {
            el().key(format!("{key}-send"))
                .size(SEND, SEND)
                .radius(SEND / 2.)
                .center()
                .fill(p.text)
                .press_scale(crate::design::motion::press())
                .role("button")
                .cursor(Cursor::Pointer)
                .label("Send")
                .on_press(send)
                .transition(crate::design::motion::reveal())
                .child(icon(&crate::icons::ARROW_UP, 15.).color(p.bg))
        }))
}
