//! The sidebar in Mission Control: the profiles, in the order they stand
//! round the lantern, each with its planet and what it has to say. A press
//! flies there; the row of the planet under the pointer lights, and a row
//! under the pointer lights its planet. Docked it is the window's own left
//! column, as in the normal view; peeking it is a pane of glass over the
//! garden.
//!
//! The keyboard walks the same order (`walk`), and on into the moons and
//! pebbles of the planet the person is at.

use rune::{Color, Cursor, El, Tx, col, el, row, text};

use super::model::NodeId;
use super::sky::{Planet, Sign};
use super::stage::BAND;
use super::{optics, pane, words};
use crate::state::State;

/// The planet at a row's start.
const BALL: f32 = 18.;
/// A row that only has a name, and one that has something to say.
const QUIET_H: f32 = 40.;
const SAYS_H: f32 = 54.;
const HEADING_H: f32 = 34.;
/// Between the list and the column's edges, and a row's own inset.
const INSET: f32 = 8.;
const ROW_PAD: f32 = 10.;
/// How far a peeking pane stands off the window's edges.
const OFF: f32 = 8.;

/// The planets as they stand: section by section, then seat by seat.
pub(super) fn order(s: &State) -> Vec<&Planet> {
    let m = &s.mission;
    let mut all: Vec<&Planet> = m.sky.planets.iter().collect();
    all.sort_by_key(|x| {
        let section = m.store.map.profiles.get(x.index);
        (
            section.and_then(|p| p.section.as_deref()),
            m.sky.seats.get(&x.profile_id).copied(),
        )
    });
    all
}

/// Everything the keyboard walks: the planets, and under the one the person
/// is at its moons and their pebbles.
fn stops(s: &State) -> Vec<NodeId> {
    let mut out = Vec::new();
    for planet in order(s) {
        out.push(NodeId::Profile(planet.profile_id.clone()));
        if s.mission.focus.as_ref() != Some(&planet.profile_id) {
            continue;
        }
        for moon in &planet.moons {
            out.push(NodeId::Project(moon.project_id.clone()));
            out.extend(
                moon.pebbles
                    .iter()
                    .map(|t| NodeId::Task(t.thread_id.clone())),
            );
        }
    }
    out
}

fn row_key(id: &NodeId) -> String {
    format!("mc-ix-{}", id.key())
}

/// Move the cursor one stop on (`forward`) or back, wrapping. What it is on
/// lights in the garden.
pub fn walk(s: &mut State, forward: bool, tx: &mut Tx) -> bool {
    let stops = stops(s);
    let n = stops.len();
    if n == 0 {
        return false;
    }
    let at = s
        .mission
        .cursor
        .as_ref()
        .and_then(|c| stops.iter().position(|id| id == c));
    let next = match (at, forward) {
        (None, true) => 0,
        (None, false) => n - 1,
        (Some(i), true) => (i + 1) % n,
        (Some(i), false) => (i + n - 1) % n,
    };
    tx.animated();
    let to = stops[next].clone();
    if s.workspace.sidebar.is_open() && matches!(to, NodeId::Profile(_)) {
        tx.scroll_into_view(row_key(&to));
    }
    s.mission.hover = Some(to.clone());
    s.mission.cursor = Some(to);
    // `Enter` is for what the cursor is on now.
    s.mission.walked = None;
    true
}

/// `Enter`: go to what the cursor is on.
pub fn activate(s: &mut State, tx: &mut Tx) -> bool {
    let Some(id) = s.mission.cursor.clone() else {
        return false;
    };
    tx.animated();
    match &id {
        NodeId::Profile(profile_id) => press(s, profile_id),
        other => super::open_node(s, other, tx),
    }
    true
}

/// Fly to a planet, or back out of the one the person is at.
fn press(s: &mut State, profile_id: &str) {
    let there = s.mission.focus.as_deref() == Some(profile_id);
    if there && s.mission.selected.is_none() {
        super::overview(s);
    } else {
        super::close_panels(s);
        super::focus_profile(s, profile_id);
    }
}

/// One line of the column.
enum Line<'a> {
    Section(&'a str),
    Profile {
        planet: &'a Planet,
        name: &'a str,
        says: Vec<(String, Sign)>,
    },
}

impl Line<'_> {
    fn height(&self) -> f32 {
        match self {
            Line::Section(_) => HEADING_H,
            Line::Profile { says, .. } if says.is_empty() => QUIET_H,
            Line::Profile { .. } => SAYS_H,
        }
    }
}

fn lines(s: &State) -> Vec<Line<'_>> {
    let mut out = Vec::new();
    let mut last = None;
    for planet in order(s) {
        let Some(profile) = s.mission.store.map.profiles.get(planet.index) else {
            continue;
        };
        if let Some(section) = profile.section.as_deref()
            && last != Some(section)
        {
            out.push(Line::Section(section));
            last = Some(section);
        }
        out.push(Line::Profile {
            planet,
            name: &profile.display_name,
            says: words::under(planet.tally, profile),
        });
    }
    out
}

/// What a profile says, its parts in their own inks.
fn said(s: &State, says: Vec<(String, Sign)>) -> El {
    let p = &s.palette;
    let mut line = row().gap(8.);
    for (words, sign) in says {
        line = line.child(
            text(words)
                .font(optics::small())
                .color(words::sign_ink(p, sign).alpha(if sign == Sign::News { 0.86 } else { 1. })),
        );
    }
    line
}

fn profile_row(s: &State, planet: &Planet, name: &str, says: Vec<(String, Sign)>) -> El {
    let p = &s.palette;
    let m = &s.mission;
    let id = NodeId::Profile(planet.profile_id.clone());
    let here = m.focus.as_ref() == Some(&planet.profile_id);
    let lit = !here && m.hover.as_ref() == Some(&id);
    let spoken = std::iter::once(name)
        .chain(says.iter().map(|(words, _)| words.as_str()))
        .collect::<Vec<_>>()
        .join(", ");
    let height = if says.is_empty() { QUIET_H } else { SAYS_H };
    let (go, over) = (planet.profile_id.clone(), id.clone());
    let mut words = col()
        .grow(1.)
        .min_w(0.)
        .gap(1.)
        .child(text(name).font(optics::name()).color(p.text).truncate());
    if !says.is_empty() {
        words = words.child(said(s, says));
    }
    row()
        .key(row_key(&id))
        .w_full()
        .h(height)
        .px(ROW_PAD)
        .gap(12.)
        .center_y()
        .radius(optics::CONTROL_RADIUS + 2.)
        .fill(if lit {
            optics::wash(p).alpha(0.05)
        } else {
            Color::TRANSPARENT
        })
        .press_scale(crate::design::motion::press_card())
        .role("button")
        .cursor(Cursor::Pointer)
        .label(spoken)
        .on_hover_change(move |s: &mut State, inside, _: &mut Tx| {
            // Its planet answers as if the pointer were over it there.
            let hover = &mut s.mission.hover;
            if inside {
                *hover = Some(over.clone());
            } else if hover.as_ref() == Some(&over) {
                *hover = None;
            }
        })
        .on_press(move |s: &mut State, tx: &mut Tx| {
            tx.animated();
            press(s, &go);
        })
        .child(pane::ball(s, &planet.profile_id, BALL))
        .child(words)
}

/// The column for the window's `SplitView`: docked when open, peeking over
/// the garden from the window's left edge when folded.
pub fn sidebar_view(s: &State) -> El {
    let p = &s.palette;
    let docked = s.workspace.sidebar.is_open();
    let all = lines(s);
    // Where the person is: one wash that glides from row to row.
    let mut top = 0.;
    let mut wash = None;
    for line in &all {
        if let Line::Profile { planet, .. } = line
            && s.mission.focus.as_ref() == Some(&planet.profile_id)
        {
            wash = Some(
                el().key("mc-ix-wash")
                    .pin(Some(INSET), Some(top), Some(INSET), None)
                    .h(line.height())
                    .radius(optics::CONTROL_RADIUS + 2.)
                    .fill(optics::wash_hover(p))
                    .a11y_hidden()
                    .inert()
                    .motion(crate::design::motion::pill())
                    .transition(rune::Transition::opacity()),
            );
        }
        top += line.height();
    }
    let empty = all.is_empty();
    let rows = all.into_iter().map(|line| match line {
        Line::Section(name) => row()
            .key(format!("mc-ix-section-{name}"))
            .w_full()
            .h(HEADING_H)
            .px(ROW_PAD)
            .pb(6.)
            .items_end()
            .child(
                text(name.to_string())
                    .font(optics::small())
                    .color(p.text_faint),
            ),
        Line::Profile { planet, name, says } => profile_row(s, planet, name, says),
    });
    let list = col()
        .key("mc-index-scroll")
        .w_full()
        .grow(1.)
        .min_h(0.)
        .scroll(rune::ScrollSpec {
            stick_bottom: false,
        })
        .scroll_edge_fade(20.)
        .child(
            col()
                .w_full()
                .px(INSET)
                .pb(12.)
                .children(wash)
                .children(empty.then(|| {
                    text("No profiles yet")
                        .font(optics::line())
                        .color(p.text_faint)
                        .px(ROW_PAD)
                        .py(8.)
                }))
                .children(rows),
        );
    let surface = el().key("mc-index-surface").inert();
    let surface = if docked {
        surface
            .pin(Some(0.), Some(-BAND), Some(0.), Some(0.))
            .fill(p.surface)
            .border_sides([0., 1., 0., 0.], p.border)
    } else {
        optics::glass(surface, p)
            .pin(Some(OFF), Some(OFF - BAND), Some(0.), Some(OFF))
            .radius(optics::PANEL_RADIUS)
    };
    // Its name, past the window's buttons, as the normal sidebar's.
    let title = row()
        .pin(Some(0.), Some(-BAND), Some(0.), None)
        .h(BAND)
        .pl(crate::workspace::shell::CRUMBS_FROM)
        .center_y()
        .window_drag()
        .child(text("Profiles").font(optics::name()).color(p.text));
    let column = col()
        .w_full()
        .h_full()
        .min_h(0.)
        .pt(6.)
        .pl(if docked { 0. } else { OFF })
        .pb(if docked { 0. } else { OFF })
        .child(crate::design::look::scroll_bar(list));
    el().key("mc-index")
        .w_full()
        .h_full()
        .role("group")
        .label("Profiles")
        .child(surface)
        .child(column)
        .child(title)
}
