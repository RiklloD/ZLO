//! The few pieces every place on the desk is made of: a leading sentence, a
//! heading over a group, a row that is pressed, and one quiet sentence where
//! there is nothing to list.

use rune::{Color, Cursor, Effect, El, Transition, col, el, row, text};

use crate::mission::optics;
use crate::state::State;

/// The line the type hangs from.
pub const GUTTER: f32 = 18.;
/// How far a row's wash reaches past its words.
pub const HANG: f32 = 9.;
/// Between a row's sign and its words.
pub const GAP: f32 = 11.;
/// Between two groups.
pub const APART: f32 = 24.;

/// What a place says first, at reading distance.
pub fn lead(s: &State, words: impl Into<String>) -> El {
    text(words.into())
        .key("mc-desk-lead")
        .font(optics::lead())
        .color(s.palette.text)
        .px(GUTTER)
        .w_full()
        .wrap()
}

/// The one sentence a place says when it has nothing to list.
pub fn note(s: &State, words: impl Into<String>) -> El {
    text(words.into())
        .font(optics::reading())
        .color(s.palette.text_muted)
        .px(GUTTER)
        .w_full()
        .wrap()
}

/// A place with nothing in it: how things stand, and what would change that.
pub fn empty(s: &State, how: &str, then: &str) -> El {
    col()
        .w_full()
        .gap(6.)
        .child(lead(s, how))
        .child(note(s, then))
}

/// A name over a group.
pub fn heading(words: impl Into<String>, ink: Color) -> El {
    text(words.into())
        .font(optics::word())
        .color(ink)
        .px(GUTTER)
        .truncate()
}

/// A row that is pressed: its wash hangs past the words, which stay on the
/// column's line.
pub fn pressed(s: &State, key: String, spoken: String) -> El {
    row()
        .key(key)
        .w_full()
        .px(HANG)
        .py(7.)
        .gap(GAP)
        .items_start()
        .radius(optics::CONTROL_RADIUS + 1.)
        .hover_fill(optics::wash(&s.palette))
        .hover_group()
        .press_scale(crate::design::motion::press_card())
        .role("button")
        .cursor(Cursor::Pointer)
        .label(spoken)
}

/// [`pressed`] for a thread: while its sheet is open, its row says so.
pub fn thread_row(s: &State, key: String, spoken: String, thread: &str) -> El {
    let sheet = s.mission.sheet.as_ref();
    let open = sheet.and_then(|x| x.thread.as_deref()) == Some(thread);
    let wash = optics::wash(&s.palette);
    pressed(s, key, spoken).fill(if open { wash } else { wash.alpha(0.) })
}

/// A group's rows, set so that their words stand on the column's line.
pub fn rows(rows: impl IntoIterator<Item = El>) -> El {
    col().w_full().px(GUTTER - HANG).children(rows)
}

/// A sign at a row's start, on the middle of the first line of its name.
pub fn sign(sign: El, high: f32) -> El {
    el().pt(((optics::name().line_px() - high) / 2.).max(0.))
        .child(sign)
}

/// A name that takes what its row leaves it.
pub fn name(words: impl Into<String>, ink: Color) -> El {
    el().grow(1.).min_w(0.).child(
        text(words.into())
            .font(optics::name())
            .color(ink)
            .truncate(),
    )
}

/// A time at the end of a row's first line.
pub fn time(s: &State, words: impl Into<String>) -> El {
    text(words.into())
        .font(optics::small().lh(19.))
        .color(s.palette.text_faint)
}

/// The line under a name: each part in its own ink, the last giving way.
pub fn under(parts: Vec<(String, Color)>) -> El {
    under_to(parts, 170.)
}

/// The same with every part but the last at most `most` wide.
pub fn under_to(parts: Vec<(String, Color)>, most: f32) -> El {
    let last = parts.len().saturating_sub(1);
    let mut line = row().w_full().gap(8.);
    for (i, (words, ink)) in parts.into_iter().enumerate() {
        let words = text(words).font(optics::line()).color(ink).truncate();
        let part = el().child(words);
        line = line.child(if i == last {
            part.shrink().min_w(0.)
        } else {
            part.max_w(most)
        });
    }
    line
}

/// The rest of the column, which scrolls.
pub fn scroll(key: &str, content: El) -> El {
    crate::mission::pane::scroll(key, content.pt(18.).pb(24.)).grow(1.)
}

/// A place, or a part of one, coming into view: it fades up a few points,
/// and what it takes the place of is gone at once.
pub fn arrive() -> Transition {
    Transition {
        insertion: Effect {
            opacity: 0.,
            offset: rune::Vec2::new(0., 6.),
            ..Effect::IDENTITY
        },
        removal: Effect {
            opacity: 0.,
            ..Effect::IDENTITY
        },
        ..Transition::identity()
    }
    .springs(rune::SpringPair::new(
        crate::design::panels::reveal(),
        rune::Spring::NONE,
    ))
}

/// Which logo stands for an engine; a plain sign when it is not known.
pub fn engine(s: &State, ids: &[String], size: f32) -> El {
    let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
    let ink = engine_ink(s);
    if ids.is_empty() {
        return rune::icon(&crate::icons::BOT, size).color(ink);
    }
    crate::design::brands::provider_mark(s, &ids, size, ink)
}

/// One plain ink for every logo: on the desk colour says how things stand,
/// not whose they are.
pub fn engine_ink(s: &State) -> Color {
    s.palette.text_muted
}
