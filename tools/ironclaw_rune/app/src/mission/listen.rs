//! The writing line: the person's own words, as large as Nova's, always in
//! the same place at the foot of the page. It is the same field whether the
//! garden is behind it or the conversation is above it. Alone it is centred
//! under the garden; under a conversation it keeps the column's left edge.

use rune::{Align, Cursor, El, TextStyle, Transition, Tx, col, el, row, text};

use super::bar::{self, Address};
use super::{nova, optics, phrase, talk};
use crate::design::styles::rem;
use crate::state::State;
use crate::workspace::ui;

/// The type steps down as the words grow: a size, and the lines it holds
/// before the next one takes over.
fn steps() -> [(f32, usize); 3] {
    [
        (optics::title().size, 2),
        (optics::lead().size, 4),
        (optics::reading().size, usize::MAX),
    ]
}
/// Past this many lines the field scrolls inside itself.
const LINES: usize = 5;
/// The same in a window too low to give it that much.
const LINES_LOW: usize = 3;
pub(super) const KEYS_H: f32 = 28.;
const TO_H: f32 = 22.;
/// The key that sends, as it is written on the keyboard.
const ENTER: &str = zlo_client::mac_or!("return", "enter");

struct Setting {
    size: f32,
    /// How many lines the field stands tall.
    lines: usize,
    most: usize,
}

/// How the words are set. Measured, for the garden makes room by it.
fn setting(s: &State, width: f32) -> Setting {
    let words = &s.mission.bar.input.text;
    let count = |size: f32| phrase::lines(words, &TextStyle::new(rem(size), 400.), width);
    let steps = steps();
    let (size, lines) = steps
        .iter()
        .map(|(size, most)| (*size, *most, count(*size)))
        .find(|(_, most, n)| n <= most)
        .map_or((steps[2].0, 1), |(size, _, n)| (size, n));
    let most = if s.mission.size[1] < nova::LOW {
        LINES_LOW
    } else {
        LINES
    };
    Setting {
        size,
        lines: lines.clamp(1, most),
        most,
    }
}

/// Whether the line says who it is for: always, except where it goes
/// without saying (in the conversation, and under a question).
fn says_to(s: &State, to: &Address) -> bool {
    match to {
        Address::Nova => !talk::showing(s),
        Address::Answer { .. } => false,
        _ => true,
    }
}

/// How tall the writing line and what belongs to it stand.
pub(super) fn height(s: &State, width: f32) -> f32 {
    let set = setting(s, width);
    let to = if says_to(s, &bar::address(s)) {
        TO_H
    } else {
        0.
    };
    set.lines as f32 * ui::plain_area_line(set.size) + KEYS_H + to
}

fn hint(to: &Address) -> &'static str {
    match to {
        Address::Nova => "Ask for anything",
        Address::Profile { .. } => "What should it get done?",
        Address::Task { .. } => "Say what to change",
        Address::Answer { .. } => "Your answer",
    }
}

fn to_line(s: &State, to: &Address) -> El {
    let p = &s.palette;
    let name = to.label().trim_start_matches('@').to_string();
    row()
        .key("mc-bar-to")
        .h(TO_H)
        .px(8.)
        .gap(4.)
        .center_y()
        .hover_group()
        .role("button")
        .cursor(Cursor::Pointer)
        .label(format!("To {name}. Choose who this is for"))
        .help("Choose who this is for  @")
        .on_press(|s: &mut State, tx: &mut Tx| {
            tx.animated();
            bar::choose(s);
        })
        .child(text("To").font(optics::line()).color(p.text_faint))
        .child(
            text(name)
                .font(optics::word())
                .color(p.text_muted)
                .group_color(p.text)
                .truncate()
                .max_w(320.),
        )
}

/// The few keys that matter now, or who the words could go to.
fn keys(s: &State, width: f32) -> El {
    let mut hits = bar::matches(s);
    if !hits.is_empty() {
        // One row of them; typing "@na" reaches the rest.
        let mut room = width + 24. - 60.;
        hits.retain(|(_, name)| {
            room -= phrase::width(name, &optics::word()) + 24.;
            room > 0.
        });
        let typing = !s.mission.bar.choosing;
        return row()
            .key("mc-bar-pick")
            .h(KEYS_H)
            .center()
            .transition(Transition::opacity())
            .children(hits.into_iter().enumerate().map(|(i, (id, name))| {
                let key = if i == 0 && typing { ENTER } else { "" };
                nova::action(s, &format!("mc-pick-{id}"), name, key)
                    .on_press(move |s: &mut State| bar::pick(s, &id))
            }));
    }
    let empty = s.mission.bar.input.text.trim().is_empty();
    let mut line = row()
        .key("mc-bar-keys")
        .h(KEYS_H)
        .center_y()
        .transition(Transition::opacity());
    if !empty {
        line = line
            .child(nova::action(s, "mc-bar-submit", "Send".into(), ENTER).on_press(bar::submit));
    } else if talk::showing(s) && nova::thinking(s) {
        line = line.child(nova::action(s, "mc-talk-stop", "Stop".into(), "").on_press(
            |s: &mut State, tx: &mut Tx| {
                tx.animated();
                if let Some(id) = s.mission.store.map.nova_thread_id.clone() {
                    crate::chat::actions::stop(s, &id, tx);
                }
            },
        ));
    }
    let back = if talk::showing(s) { "Close" } else { "Back" };
    line.child(
        nova::action(s, "mc-nova-dismiss", back.into(), "esc").on_press(
            |s: &mut State, tx: &mut Tx| {
                tx.animated();
                bar::dismiss(s);
            },
        ),
    )
}

/// The line, who it is for above it and its keys under it.
pub(super) fn view(s: &State, width: f32) -> El {
    let p = &s.palette;
    let input = &s.mission.bar.input;
    let to = bar::address(s);
    let hint = hint(&to);
    let set = setting(s, width);
    // Empty, the caret stands before the hint's first letter, so the hint
    // is centred by its own width and the field starts where it starts.
    let empty = input.text.is_empty();
    let column = talk::showing(s) && talk::has_words(s);
    let inset = if empty && !column {
        ((width - phrase::width(hint, &TextStyle::new(rem(set.size), 400.))) / 2.).max(0.)
    } else {
        0.
    };
    let field = ui::grow_box(
        ui::plain_area(input, set.size, hint, p)
            .key("mc-bar-input")
            .align(if empty || column {
                Align::Start
            } else {
                Align::Center
            })
            .label("Message")
            .on_edit(|s: &mut State| &mut s.mission.bar.input)
            .on_input_change(|s: &mut State, _: &mut Tx| bar::input_changed(s))
            .on_key(bar::on_input_key)
            .on_submit(bar::submit),
        ui::plain_area_line(set.size),
        1,
        set.most,
    );
    let lines = col()
        .key("mc-listening")
        .preserve_focus_on_press(true)
        .w(width);
    let lines = if column {
        lines.items_start()
    } else {
        lines.items_center()
    };
    lines
        .transition(nova::rise())
        .role("group")
        .label(format!("Message {}", to.label()))
        .children(says_to(s, &to).then(|| to_line(s, &to)))
        .child(el().key("mc-bar-field").w(width).pl(inset).child(field))
        // The keys' words, not their edges, stand on the column's edge.
        .child(keys(s, width).ml(if column { -11. } else { 0. }))
}
