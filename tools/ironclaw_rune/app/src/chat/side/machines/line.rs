//! The line map: the app at the head, every computer a station on the
//! line down from it. Adding a computer (one found on the tailnet, or
//! "Add a computer") is listed by the Computer tab; only a line with no
//! computer yet ends in those as stops not built. A station's dot and its branch to the card say
//! how the connection stands: solid when ZLO is connected, dashed when
//! the computer is asleep or not connected yet, red when it needs fixing.
//!
//! Narrow, the open station unfolds in place. From [`SPLIT_MIN`] the map
//! keeps to the left and the open station fills the right half.

use rune::{Color, El, col, el, icon, row};
use rune_kit::Kit;
use zlo_client::environment_access::PairingMethod;

use super::super::ui::{self, sm_med, tiny, xs, xs_semi};
use super::card;
use super::{Machine, fleet, open_key, step_of};
use crate::design::kit::loops;
use crate::icons;
use crate::remote::{EnvState, pairing};
use crate::state::{Page, State};

/// The pane width from which the open station sits beside the map.
const SPLIT_MIN: f32 = 640.;
const MAP_W: f32 = 300.;

/// The gutter the line runs in, the line's x in it, its stroke, the gap
/// between stops, and how far down a stop its dot sits (the middle of a
/// station's head).
const GUTTER: f32 = 22.;
const LINE_X: f32 = 6.;
const STROKE: f32 = 1.5;
const GAP: f32 = 8.;
const NODE_Y: f32 = 23.;
const NODE: f32 = 9.;
/// The ring around the dot of the computer in use.
const HERE: f32 = 13.;

/// How a stop hangs on the line.
#[derive(Clone, Copy, PartialEq)]
enum Link {
    /// Connected.
    Solid,
    /// Asleep, not connected yet, or not a saved computer yet.
    Dashed,
    /// Being connected: the dot breathes.
    Live,
    /// Needs fixing.
    Broken,
}

fn link_of(st: &EnvState) -> Link {
    match st {
        EnvState::Connected => Link::Solid,
        EnvState::Connecting => Link::Live,
        EnvState::Silent | EnvState::Asleep | EnvState::Saved => Link::Dashed,
        EnvState::Blocked(_) => Link::Broken,
    }
}

/// The dock's own fill, for a hollow dot to cover the line behind it.
fn ground(s: &State) -> Color {
    s.palette.surface
}

/// How one stop hangs on the line: its link and the dot's colour, whether
/// it is the computer in use (`here`), whether the line above it is lit,
/// and whether the line ends at it.
struct Hang {
    link: Link,
    ink: Color,
    here: bool,
    lit: bool,
    last: bool,
}

impl Hang {
    /// A stop not built yet.
    fn unbuilt(s: &State, last: bool) -> Self {
        Self {
            link: Link::Dashed,
            ink: s.palette.text_faint,
            here: false,
            lit: false,
            last,
        }
    }
}

/// One stop: the line through its gutter, its dot, the branch, then `body`.
/// `node_y` is the dot's height in the stop; the last stop's line ends at
/// its dot.
fn stop(s: &State, key: &str, hang: Hang, body: El) -> El {
    let Hang {
        link,
        ink,
        here,
        lit,
        last,
    } = hang;
    let node_y = NODE_Y;
    let p = &s.palette;
    let through = el()
        .pin(
            Some(LINE_X),
            Some(-GAP),
            None,
            if last { None } else { Some(0.) },
        )
        .w(STROKE)
        .fill(if lit { p.text_muted } else { p.border_strong });
    let through = if last {
        through.h(GAP + node_y)
    } else {
        through
    };
    let branch_y = node_y - STROKE / 2.;
    let from = LINE_X + NODE / 2. + 2.;
    let branch = match link {
        Link::Dashed => {
            let mut dashes = row()
                .pin(Some(from), Some(branch_y), Some(0.), None)
                .h(STROKE)
                .gap(1.75);
            for _ in 0..3 {
                dashes = dashes.child(el().w(2.).h(STROKE).fill(p.border_strong));
            }
            dashes
        }
        _ => el()
            .pin(Some(from), Some(branch_y), Some(0.), None)
            .h(STROKE)
            .fill(if link == Link::Broken {
                p.danger
            } else {
                p.border_strong
            }),
    };
    let dot_at = |dot: El| {
        dot.pin(
            Some(LINE_X + STROKE / 2. - NODE / 2.),
            Some(node_y - NODE / 2.),
            None,
            None,
        )
    };
    let dot = match link {
        Link::Dashed => dot_at(
            el().size(NODE, NODE)
                .radius(NODE / 2.)
                .fill(ground(s))
                .border(STROKE, ink),
        ),
        Link::Live => dot_at(ui::dot(ink, NODE)).cycle(loops::breathe(1.2, 0., &loops::BREATH_45)),
        // "You are here": the computer in use wears a ring.
        Link::Solid if here => el()
            .pin(
                Some(LINE_X + STROKE / 2. - HERE / 2.),
                Some(node_y - HERE / 2.),
                None,
                None,
            )
            .size(HERE, HERE)
            .radius(HERE / 2.)
            .fill(ground(s))
            .border(STROKE, ink)
            .center()
            .child(ui::dot(ink, 5.)),
        Link::Solid | Link::Broken => dot_at(ui::dot(ink, NODE)),
    };
    row()
        .key(format!("machine-stop-{key}"))
        .w_full()
        .transition(rune::Transition::reveal(rune::Edge::Top))
        .child(
            el().w(GUTTER)
                .self_stretch()
                .child(through)
                .child(branch)
                .child(dot),
        )
        .child(el().grow(1.).min_w(0.).child(body))
}

/// The head of the line: the app, and how much of the line is up.
fn origin(s: &State, fleet: &[Machine<'_>]) -> El {
    let p = &s.palette;
    let lit = fleet
        .iter()
        .any(|m| m.in_use && matches!(m.state, EnvState::Connected));
    let up = fleet
        .iter()
        .filter(|m| matches!(m.state, EnvState::Connected))
        .count();
    let words = match fleet.len() {
        0 => "no computer yet".to_string(),
        1 if up == 1 => "connected to 1 computer".to_string(),
        n => format!("connected to {up} of {n} computers"),
    };
    const H: f32 = 26.;
    const MARK: f32 = 9.;
    row()
        .key("machines-origin")
        .w_full()
        .h(H)
        .items_center()
        .child(
            el().w(GUTTER)
                .self_stretch()
                .child(
                    el().pin(Some(LINE_X), Some(H / 2.), None, Some(0.))
                        .w(STROKE)
                        .fill(if lit { p.text_muted } else { p.border_strong }),
                )
                .child(
                    el().pin(
                        Some(LINE_X + STROKE / 2. - MARK / 2.),
                        Some(H / 2. - MARK / 2.),
                        None,
                        None,
                    )
                    .size(MARK, MARK)
                    .radius(2.5)
                    .fill(p.text),
                ),
        )
        .child(
            row()
                .grow(1.)
                .min_w(0.)
                .gap(6.)
                .items_center()
                .child(ui::line("ZLO", xs_semi(), p.text))
                .child(ui::line(words, xs(), p.text_faint).shrink().min_w(0.)),
        )
}

/// A station's card: its head, and its detail under it when it is open
/// and the pane is narrow. `lit` marks the open station in the wide map.
fn station(s: &State, k: &Kit, m: &Machine<'_>, open: bool, wide: bool) -> El {
    let p = &s.palette;
    let mut plate = col()
        .key(format!("machine-card-{}", m.key))
        .w_full()
        .radius(10.)
        .border(1., if open { p.border_strong } else { p.border })
        .fill(if open && wide {
            p.active
        } else {
            p.surface_card.alpha(if p.light { 0.8 } else { 0.55 })
        })
        .motion(crate::design::motion::slide())
        .child(card::head(s, k, m, open, wide));
    if open && !wide {
        plate = plate.child(
            el().w_full()
                .px(2.)
                .pt(4.)
                .pb(8.)
                .child(card::detail(s, m, false)),
        );
    }
    plate
}

/// A stop not built yet: a quiet row with a glyph tile, two lines and an
/// optional button.
fn ghost(s: &State, key: &str, title: String, sub: String, action: Option<El>) -> El {
    let p = &s.palette;
    let mut line = row()
        .key(key.to_string())
        .w_full()
        .min_h(46.)
        .px(10.)
        .py(7.)
        .gap(10.)
        .items_center()
        .radius(10.)
        .child(
            el().size(30., 30.)
                .radius(8.)
                .center()
                .border(1., p.border)
                .child(icon(&icons::PLUS, 14.).color(p.text_muted)),
        )
        .child(
            col()
                .grow(1.)
                .min_w(0.)
                .gap(2.)
                .child(ui::line(title, sm_med(), p.text_muted))
                .child(ui::line(sub, tiny(), p.text_faint)),
        );
    if let Some(action) = action {
        line = line.child(action);
    }
    line
}

/// The ways to another computer, as the Computer tab lists them under
/// its cards: each computer found on the tailnet that is not saved yet,
/// then "Add a computer". Each comes with the key of its stop on the line,
/// for a line with no computer on it yet ([`unbuilt`]).
pub(in crate::chat::side) fn offers(s: &State, k: &Kit) -> Vec<(String, El)> {
    let p = &s.palette;
    let page = &s.remote.page;
    let mut out = Vec::new();
    for found in pairing::found_unsaved(s) {
        let label = found.descriptor.label.clone();
        let host = found.peer.dns_name.clone();
        let one_click = found
            .descriptor
            .pairing
            .contains(&PairingMethod::TailnetIdentity);
        let pairing_this = page.busy.as_deref() == Some(label.as_str());
        let (origin, name) = (found.origin.clone(), label.clone());
        let button = ui::busy(
            ui::outline(if one_click { "Connect" } else { "Pair" }).on_press(
                move |s: &mut State| {
                    if one_click {
                        pairing::one_click(s, origin.clone(), name.clone());
                    } else {
                        crate::workspace::show(s, Page::Computers);
                    }
                },
            ),
            pairing_this,
        )
        .build(k)
        .key(format!("machine-found-connect-{host}"));
        out.push((
            format!("found-{host}"),
            ghost(
                s,
                &format!("machine-found-{host}"),
                label,
                format!("On your tailnet · {host}"),
                Some(button),
            ),
        ));
    }
    let sub = if page.discovering {
        "Looking on your tailnet…"
    } else {
        "Pair another computer that runs ZLO"
    };
    out.push((
        "add".to_string(),
        ghost(s, "machines-add", "Add a computer".into(), sub.into(), None)
            .hover(p.hover)
            .press(p.hover)
            .hover_motion(
                crate::design::motion::hover(),
                crate::design::motion::hover(),
            )
            .cursor(rune::Cursor::Pointer)
            .role("button")
            .on_press(|s: &mut State| crate::workspace::show(s, Page::Computers)),
    ));
    out
}

/// A line with no computer on it yet ends in the ways to add one, so the
/// map is never a dead end; with computers on it, adding one is the
/// Computer tab's.
fn unbuilt(s: &State, k: &Kit) -> Vec<El> {
    let offers = offers(s, k);
    let n = offers.len();
    offers
        .into_iter()
        .enumerate()
        .map(|(ix, (key, body))| stop(s, &key, Hang::unbuilt(s, ix + 1 == n), body))
        .collect()
}

/// The map: the origin, the stations, the stops not built yet.
fn map(s: &State, k: &Kit, fleet: &[Machine<'_>], open: Option<&str>, wide: bool) -> El {
    let mut list = col()
        .w_full()
        .px(12.)
        .pt(6.)
        .pb(12.)
        .gap(GAP)
        .child(origin(s, fleet));
    if let Some(e) = &s.remote.page.error {
        list = list.child(ui::error_line(s, e.clone()));
    }
    // The line is lit from the app down to the computer in use.
    let here = fleet
        .iter()
        .position(|m| m.in_use && matches!(m.state, EnvState::Connected));
    for (ix, m) in fleet.iter().enumerate() {
        let is_open = open == Some(m.key.as_str());
        list = list.child(stop(
            s,
            &m.key,
            Hang {
                link: link_of(&m.state),
                ink: card::state_color(&m.state, s),
                here: here == Some(ix),
                lit: here.is_some_and(|at| ix <= at),
                last: ix + 1 == fleet.len(),
            },
            station(s, k, m, is_open, wide),
        ));
    }
    if fleet.is_empty() {
        list = list.children(unbuilt(s, k));
    }
    list
}

/// The wide layout's right half: the open station's name, state and next
/// step, then its detail.
fn beside(s: &State, k: &Kit, m: &Machine<'_>) -> El {
    let p = &s.palette;
    let mut head = row()
        .w_full()
        .px(8.)
        .gap(12.)
        .items_center()
        .child(
            el().size(38., 38.)
                .radius(10.)
                .center()
                .fill(p.hover)
                .child(icon(card::glyph(&m.label), 19.).color(p.text)),
        )
        .child(
            col()
                .grow(1.)
                .min_w(0.)
                .gap(2.)
                .child(ui::line(m.label.clone(), ui::sm_semi(), p.text))
                .child(
                    row()
                        .gap(6.)
                        .items_center()
                        .child(ui::dot(card::state_color(&m.state, s), 6.))
                        .child(ui::line(
                            match (&m.state, m.in_use) {
                                (EnvState::Connected, true) => "Connected · in use",
                                (EnvState::Connected, false) => "Connected",
                                (EnvState::Connecting, _) => "Connecting…",
                                (EnvState::Silent, _) => "Not answering",
                                (EnvState::Asleep, _) => "Asleep",
                                (EnvState::Blocked(_), _) => "Not connected",
                                (EnvState::Saved, _) => "Not connected yet",
                            },
                            xs(),
                            p.text_faint,
                        )),
                ),
        );
    if let Some(step) = step_of(m) {
        head = head.child(
            card::step_button(k, m, step, true).key(format!("machine-beside-step-{}", m.key)),
        );
    }
    col()
        .key(format!("machine-beside-{}", m.key))
        .w_full()
        .px(12.)
        .pt(12.)
        .pb(16.)
        .gap(14.)
        .child(head)
        .child(card::detail(s, m, true))
}

pub(in crate::chat::side) fn view(s: &State, k: &Kit, width: f32) -> El {
    let p = &s.palette;
    let fleet = fleet(s);
    let wide = width >= SPLIT_MIN;
    if !wide {
        let open = open_key(s, &fleet);
        return ui::scroll("machines-list", map(s, k, &fleet, open.as_deref(), false));
    }
    // A wide pane always shows a station: folding only applies in place.
    let open = s
        .workspace
        .machines
        .picked
        .as_ref()
        .filter(|key| fleet.iter().any(|m| m.key == **key))
        .cloned()
        .or_else(|| fleet.iter().find(|m| m.in_use).map(|m| m.key.clone()))
        .or_else(|| fleet.first().map(|m| m.key.clone()));
    let right = match open
        .as_deref()
        .and_then(|key| fleet.iter().find(|m| m.key == key))
    {
        Some(m) => ui::scroll("machines-beside", beside(s, k, m)),
        None => ui::blank(
            s,
            &icons::MONITOR,
            "No computer yet",
            "Add one and it shows up here.",
            None,
        ),
    };
    row()
        .w_full()
        .h_full()
        .child(el().w(MAP_W).h_full().child(ui::scroll(
            "machines-list",
            map(s, k, &fleet, open.as_deref(), true),
        )))
        .child(el().w(1.).h_full().fill(p.border))
        .child(el().grow(1.).min_w(0.).h_full().child(right))
}
