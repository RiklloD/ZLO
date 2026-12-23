//! The right panel: one pane of glass over the garden, and the few pieces
//! everything on it is made of. What it shows is a document being read
//! (`reader.rs`), else the sheet of what is open (`sheet.rs`), else a planet's settled work (`ledger.rs`), else, on the
//! first day, setting ZLO up (`setup.rs`).
//!
//! The pane itself slides in from the window's edge and stays while what it
//! shows changes: only the words change, and the glass takes their height.

use rune::{Cursor, Effect, El, Icon, Transition, Tx, Vec2, col, el, row, text};
use rune_kit::Kit;

use super::model::NodeId;
use super::{ledger, optics, reader, setup, sheet};
use crate::state::State;

/// The column the type hangs from.
pub(super) const GUTTER: f32 = 26.;
/// Between the pane and the window's edges.
const MARGIN: f32 = 10.;
/// How much a pressed word's wash hangs past its letters.
pub(super) const WORD_PAD: f32 = 9.;

/// The pane's width: beside the garden, or all of it in a narrow window.
pub fn width(s: &State) -> f32 {
    let w = s.mission.size[0];
    if covers(s) {
        w
    } else if setup::in_front(s) {
        (w * 0.5).clamp(468., 580.)
    } else if let Some(reading) = &s.mission.reading {
        if reading.is_wide() {
            // Columns stand side by side.
            (w * 0.6).clamp(440., 960.)
        } else {
            // A page is read at a page's width.
            (w * 0.48).clamp(440., 700.)
        }
    } else {
        (w * 0.355).clamp(400., 540.)
    }
}

/// A narrow window: the pane covers the garden.
pub fn covers(s: &State) -> bool {
    s.mission.size[0] < super::NARROW_W
}

/// Whether anything is on the right.
pub fn open(s: &State) -> bool {
    let m = &s.mission;
    m.reading.is_some() || m.sheet.is_some() || m.ledger.is_some() || setup::here(s)
}

/// The room the pane takes from the garden's right.
pub fn room(s: &State) -> f32 {
    if open(s) && !covers(s) {
        width(s) + MARGIN
    } else {
        0.
    }
}

/// Whether the history is what stands on the pane.
pub(super) fn history(s: &State) -> bool {
    let m = &s.mission;
    m.ledger.is_some() && m.sheet.is_none() && m.reading.is_none()
}

/// The titlebar's other toggle: the history comes, or goes. It is that of
/// the planet the person is at, and everybody's when they are at none.
pub fn toggle_history(s: &mut State) {
    if history(s) {
        s.mission.ledger = None;
    } else if s.mission.ledger.is_some() {
        // Behind what was opened from it.
        reader::close(s);
        sheet::close(s);
    } else {
        let at = s.mission.focus.clone();
        ledger::open(s, at.as_deref(), &mut Tx::default());
    }
}

/// How high the pane may stand.
fn tallest(s: &State) -> f32 {
    let h = s.mission.size[1];
    if covers(s) { h } else { h - 2. * MARGIN }
}

/// What stands on the pane.
pub(super) struct Face {
    /// What it is about: another one's words fade in on the same glass.
    pub key: String,
    /// It stands as high as the window lets it, else as high as its words.
    pub tall: bool,
    pub body: El,
}

pub fn view(s: &State, k: &Kit) -> Option<El> {
    let face = reader::view(s, k)
        .or_else(|| sheet::view(s, k))
        .or_else(|| ledger::view(s))
        .or_else(|| setup::view(s, k))?;
    let p = &s.palette;
    let cover = covers(s);
    let tall = tallest(s);
    let slide = Effect {
        offset: Vec2::new(width(s) + 40., 0.),
        ..Effect::IDENTITY
    };
    // Glass cannot fade: what is behind it would show through unblurred. It
    // travels whole, in from the window's edge and back out.
    let transition = Transition {
        insertion: slide,
        removal: slide,
        ..Transition::identity()
    }
    .springs(rune::SpringPair::with_exit_ratio(
        crate::design::panels::reveal(),
        0.8,
    ))
    .fade_last(0.01);
    let plate = optics::glass(
        el().key("mc-pane-glass")
            .pin(Some(0.), Some(0.), Some(0.), Some(0.))
            .radius(if cover { 0. } else { optics::PANEL_RADIUS })
            .inert(),
        p,
    )
    .motion(crate::design::panels::reveal());
    let words = col()
        .key(format!("mc-face-{}", face.key))
        .w_full()
        .max_h(tall)
        .child(face.body)
        .transition(Transition {
            insertion: Effect {
                opacity: 0.,
                ..Effect::IDENTITY
            },
            // What it showed before does not linger under what it shows now.
            removal: Effect::IDENTITY,
            ..Transition::identity()
        });
    let words = if face.tall { words.h(tall) } else { words };
    let pane = col()
        .key("mc-pane")
        .role("group")
        .preserve_focus_on_press(false)
        .transition(transition)
        // The garden under it hears nothing that happens on the pane. A
        // wheel is left alone: a handler here would take it before the
        // lists on the pane could scroll, and the garden is no ancestor.
        .on_press(|_: &mut State| {})
        .on_pointer_move_local(|s: &mut State, e: rune::PointerEvent, tx: &mut Tx| {
            // A resting pointer is told again when what is under it changes,
            // such as by the answer coming in: that is nobody's move.
            let moved = s.mission.pane_pointer.replace((e.x, e.y));
            let moved = moved.is_some_and(|was| was != (e.x, e.y));
            if !moved || !sheet::beheld(s, tx) {
                tx.live_only();
            }
        })
        .child(plate)
        .child(words);
    Some(if cover {
        pane.pin(Some(0.), Some(0.), Some(0.), None)
    } else {
        pane.pin(None, Some(MARGIN), Some(MARGIN), None).w(width(s))
    })
}

/// A quiet word that does something.
pub(super) fn word(s: &State, key: &str, label: &str) -> El {
    let p = &s.palette;
    row()
        .key(key.to_string())
        .h(28.)
        .px(WORD_PAD)
        .center_y()
        .radius(optics::CONTROL_RADIUS)
        .hover_fill(optics::wash(p))
        .hover_group()
        .press_scale(crate::design::motion::press())
        .role("button")
        .cursor(Cursor::Pointer)
        .label(label.to_string())
        .child(
            text(label.to_string())
                .font(optics::word())
                .color(p.text_muted)
                .group_color(p.text),
        )
}

/// A small round control with a sign on it.
pub(super) fn sign_button(s: &State, key: &str, sign: &'static Icon, label: &str) -> El {
    let p = &s.palette;
    el().key(key.to_string())
        .size(28., 28.)
        .radius(14.)
        .center()
        .hover_fill(optics::wash(p))
        .hover_group()
        .press_scale(crate::design::motion::press())
        .role("button")
        .cursor(Cursor::Pointer)
        .label(label.to_string())
        .help(label.to_string())
        .child(
            rune::icon(sign, 16.)
                .color(p.text_muted)
                .group_color(p.text),
        )
}

/// The way out, at every pane's top right.
pub(super) fn close(s: &State, key: &str) -> El {
    sign_button(s, key, &crate::icons::CLOSE, "Close  Esc").on_press(
        |s: &mut State, tx: &mut Tx| {
            tx.animated();
            if !reader::close(s) && !sheet::close(s) {
                s.mission.ledger = None;
            }
            super::round::resume(s, tx);
        },
    )
}

/// A profile's planet, small, as the garden shows it.
pub(super) fn ball(s: &State, profile_id: &str, d: f32) -> El {
    let name = super::profile_name(s, profile_id).unwrap_or_default();
    let (hue, much) = crate::workspace::profile_hue(&name);
    optics::ball(super::orrery::tint(hue, much), d)
}

/// Where a pane's subject sits, each step the way there: the planet, and the
/// project when a task is open.
pub(super) fn place(s: &State, profile_id: &str, project: Option<(String, String)>) -> El {
    let p = &s.palette;
    let step = |key: &str, label: String| {
        row()
            .key(key.to_string())
            .h(28.)
            .shrink()
            .min_w(0.)
            .gap(8.)
            .center_y()
            .hover_group()
            .role("button")
            .cursor(Cursor::Pointer)
            .label(format!("Go to {label}"))
    };
    let said = |label: String| {
        text(label)
            .font(optics::word())
            .color(p.text_muted)
            .group_color(p.text)
            .shrink()
            .min_w(0.)
            .truncate()
    };
    let name = super::profile_name(s, profile_id).unwrap_or_default();
    let id = profile_id.to_string();
    let mut line = row().w_full().min_w(0.).gap(8.).center_y().child(
        step("mc-place-profile", name.clone())
            .on_press(move |s: &mut State, tx: &mut Tx| {
                tx.animated();
                super::close_panels(s);
                super::focus_profile(s, &id);
            })
            .child(ball(s, profile_id, 12.))
            .child(said(name)),
    );
    if let Some((project_id, title)) = project {
        line = line
            .child(
                text("/")
                    .font(optics::line())
                    .color(p.text_faint.alpha(0.7))
                    .inert(),
            )
            .child(
                step("mc-place-project", title.clone())
                    .shrink()
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        super::open_node(s, &NodeId::Project(project_id.clone()), tx);
                    })
                    .child(said(title)),
            );
    }
    line
}

/// A pane's first line: where, then what may be done, then the way out.
pub(super) fn head(place: El, close: El) -> El {
    row()
        .w_full()
        .h(28.)
        .gap(12.)
        .center_y()
        .child(el().grow(1.).min_w(0.).child(place))
        .child(close)
}

/// The part of a pane that scrolls, its edges soft where words run on.
pub(super) fn scroll(key: &str, content: El) -> El {
    crate::design::look::scroll_bar(
        col()
            .key(key.to_string())
            .w_full()
            .shrink()
            .min_h(0.)
            .scroll(rune::ScrollSpec {
                stick_bottom: false,
            })
            .scroll_edge_fade(28.)
            .child(content),
    )
}
