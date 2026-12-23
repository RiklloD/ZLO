//! `?`: every key the garden hears, on one sheet of glass over it.
//!
//! What a key does is written once, here; `input.rs` is what does it, and
//! `tests/keys.rs` presses each of them.

use rune::{El, SpringPair, Transition, Tx, col, el, row, text};
use zlo_client::mac_or;

use super::{optics, pane};
use crate::state::State;

/// One line of the sheet: the keys, any of which does it, and what it is.
pub(super) struct Line {
    pub keys: &'static [&'static str],
    pub does: &'static str,
}

const fn line(keys: &'static [&'static str], does: &'static str) -> Line {
    Line { keys, does }
}

pub(super) struct Group {
    pub name: &'static str,
    /// What the widest keys of the group take, so that what they do starts
    /// in one place.
    keys_w: f32,
    pub lines: &'static [Line],
}

const BACK: &str = mac_or!("⌘Z", "Ctrl+Z");
const ANY: &str = mac_or!("⌘K", "Ctrl+K");
const NOVA: &str = mac_or!("⌘N", "Ctrl+N");
const FIRST: &str = mac_or!("⌘1", "Ctrl+1");
const COLUMN: &str = mac_or!("⌘B", "Ctrl+B");
const HISTORY: &str = mac_or!("⌘J", "Ctrl+J");

pub(super) const GROUPS: [Group; 3] = [
    Group {
        name: "Get round",
        keys_w: 64.,
        lines: &[
            line(&["Space"], "Catch up, one thing at a time"),
            line(&["←", "→"], "From planet to planet"),
            line(&["Tab"], "Through planets and projects"),
            line(&["Enter"], "Go in, or take the answer advised"),
            line(&["1", "–", "9"], "Pick an answer, or a planet"),
            line(&["Esc"], "One step back"),
        ],
    },
    Group {
        name: "Say and do",
        keys_w: 50.,
        lines: &[
            line(&["/"], "Talk to Nova, or to who you are at"),
            line(&["@"], "Choose who to talk to"),
            line(&["R"], "Read the next result"),
            line(&["O"], "Open the page it points at"),
            line(&["E"], "Put it away"),
            line(&[BACK], "Bring it back"),
        ],
    },
    Group {
        name: "Open",
        keys_w: 90.,
        lines: &[
            line(&[ANY], "Anything, by its name"),
            line(&[NOVA], "The talk with Nova"),
            line(&[FIRST, "–", "5"], "The left column's places"),
            line(&[COLUMN], "The left column"),
            line(&[HISTORY], "What was done before"),
            line(&["?"], "These keys"),
        ],
    },
];

/// Under this much garden the groups stand in one column.
const ABREAST: f32 = 900.;
const WIDTH: f32 = 960.;
const NARROW: f32 = 420.;
const CAP: f32 = 24.;

pub fn toggle(s: &mut State, tx: &mut Tx) {
    tx.animated();
    s.mission.keys = !s.mission.keys;
}

/// The command menu's way in: from any page to the garden, and the keys
/// over it.
pub fn show(s: &mut State, tx: &mut Tx) {
    tx.animated();
    if s.page != crate::state::Page::Mission {
        super::open(s);
    }
    s.mission.keys = true;
}

/// A key as it looks under a finger.
fn cap(s: &State, key: &'static str) -> El {
    let p = &s.palette;
    let words = text(key).font(optics::small()).color(p.text_muted);
    if key == "–" {
        return words;
    }
    row()
        .h(CAP)
        .min_w(CAP)
        .px(7.)
        .center()
        .radius(7.)
        .fill(optics::wash(p))
        .border_sides(
            [0., 0., 1., 0.],
            p.text.alpha(if p.light { 0.12 } else { 0.16 }),
        )
        .child(words)
}

fn group(s: &State, group: &'static Group) -> El {
    let p = &s.palette;
    col()
        .min_w(0.)
        .gap(10.)
        .child(text(group.name).font(optics::word()).color(p.text_faint))
        .children(group.lines.iter().map(|line| {
            row()
                .min_h(CAP)
                .gap(12.)
                .center_y()
                .child(
                    row()
                        .w(group.keys_w)
                        .gap(4.)
                        .center_y()
                        .children(line.keys.iter().map(|key| cap(s, key))),
                )
                .child(
                    text(line.does)
                        .font(optics::line())
                        .color(p.text)
                        .min_w(0.)
                        .shrink(),
                )
        }))
}

pub(super) fn view(s: &State) -> Option<El> {
    if !s.mission.keys {
        return None;
    }
    let p = &s.palette;
    let [w, h] = s.mission.size;
    let abreast = w >= ABREAST;
    let width = if abreast { WIDTH } else { NARROW }.min(w - 32.);
    let groups = if abreast {
        row().gap(28.)
    } else {
        col().gap(26.)
    }
    .w_full()
    .px(26.)
    .pb(26.)
    .children(GROUPS.iter().map(|g| {
        let g = group(s, g);
        if abreast {
            g.grow(1.).flex_basis(0.)
        } else {
            g
        }
    }));
    let sheet = optics::glass(col().key("mc-keys-pane"), p)
        .w(width)
        .max_h(h - 48.)
        .radius(optics::PANEL_RADIUS)
        .role("group")
        .label("Keys")
        .on_press(|_: &mut State| {})
        .child(
            row()
                .w_full()
                .pl(26.)
                .pr(14.)
                .pt(16.)
                .pb(14.)
                .center_y()
                .child(
                    el().grow(1.)
                        .child(text("Keys").font(optics::lead()).color(p.text)),
                )
                .child(
                    pane::sign_button(s, "mc-keys-close", &crate::icons::CLOSE, "Close  Esc")
                        .on_press(|s: &mut State, tx: &mut Tx| {
                            tx.animated();
                            s.mission.keys = false;
                        }),
                ),
        )
        .child(pane::scroll("mc-keys-scroll", groups));
    Some(
        row()
            .key("mc-keys")
            .pin(Some(0.), Some(0.), Some(0.), Some(0.))
            .center()
            // Glass travels, it does not fade (`pane.rs`).
            .transition(
                Transition::offset(0., 24.)
                    .combined(Transition::opacity())
                    .springs(SpringPair::with_exit_ratio(
                        crate::design::panels::reveal(),
                        0.6,
                    )),
            )
            // A press beside the sheet puts it down and does nothing else.
            .on_press(|s: &mut State, tx: &mut Tx| {
                tx.animated();
                s.mission.keys = false;
            })
            .child(sheet),
    )
}
