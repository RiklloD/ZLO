//! The index: the map's accessible mirror. A canvas of dots says nothing to
//! a screen reader, so the left column is a real tree (profiles, the
//! focused profile's projects, their tasks) with states and counts in its
//! labels, walked with Tab and the arrows. It renders from the same store
//! and layout as the map, so the two cannot disagree. Hidden below 860 pt.
//!
//! It answers the map's hover: the row of the node under the pointer
//! lights, and a row under the pointer brings its node out on the map
//! (both through `MissionState::hover` / `hover_profile`).

use rune::{Color, El, TextStyle, Tx, col, el, row, text};

use super::model::NodeId;
use super::optics;
use super::sheet::scale;
use super::sky::Sign;
use crate::state::State;

/// A nested row's state mark.
const MARK_D: f32 = 6.;

/// What a project or task row says at its end, without words: the names
/// keep the column.
#[derive(Clone, Copy, PartialEq)]
enum Mark {
    /// Pale lime: it needs the person.
    NeedsYou,
    /// Red: it broke or stopped on an error.
    Broken,
    /// Platinum ring: it is running.
    Working,
    /// Soft ivory dot: unread result, on track.
    New,
}

impl Mark {
    fn of(sign: Sign) -> Option<Self> {
        match sign {
            Sign::Asks => Some(Self::NeedsYou),
            Sign::Broken => Some(Self::Broken),
            Sign::News => Some(Self::New),
            Sign::Working => Some(Self::Working),
            Sign::Still => None,
        }
    }
}

/// One row of the tree.
struct Entry {
    id: NodeId,
    depth: u8,
    name: String,
    /// The few words at a profile row's end, and their colour.
    meta: Option<(String, Color)>,
    /// A nested row's state, as a small mark at its end.
    mark: Option<Mark>,
    /// What a screen reader says.
    spoken: String,
    /// The number key that flies to it (profiles 1 to 9).
    number: Option<usize>,
}

/// The tree's rows, top to bottom: every profile, and under the focused one
/// its projects and their tasks.
fn entries(s: &State) -> Vec<Entry> {
    let p = &s.palette;
    let m = &s.mission;
    let mut out = Vec::new();
    for (n, planet) in m.sky.planets.iter().enumerate() {
        let Some(profile) = m.store.map.profiles.get(planet.index) else {
            continue;
        };
        let parts = super::words::status(planet.tally, profile);
        let spoken = parts
            .iter()
            .map(|(line, _)| line.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        let meta = parts
            .first()
            .filter(|(_, sign)| *sign != Sign::Still)
            .map(|(line, sign)| (line.clone(), super::words::sign_ink(p, *sign)));
        out.push(Entry {
            id: NodeId::Profile(planet.profile_id.clone()),
            depth: 0,
            name: profile.display_name.clone(),
            meta,
            mark: None,
            spoken: format!("Profile {}, {spoken}", profile.display_name),
            number: (n < 9).then_some(n + 1),
        });
        if m.focus.as_deref() != Some(planet.profile_id.as_str()) {
            continue;
        }
        for moon in &planet.moons {
            let Some(project) = m.store.project(&moon.project_id) else {
                continue;
            };
            let state = super::words::project_state_label(project.state);
            out.push(Entry {
                id: NodeId::Project(moon.project_id.clone()),
                depth: 1,
                name: project.title.clone(),
                meta: None,
                mark: Mark::of(moon.sign),
                spoken: format!(
                    "Project {}, {state}, {} tasks{}",
                    project.title,
                    project.tasks.len(),
                    if moon.sign == Sign::Asks {
                        ", needs you"
                    } else {
                        ""
                    }
                ),
                number: None,
            });
            for pebble in &moon.pebbles {
                let Some(task) = m.store.task(&pebble.thread_id) else {
                    continue;
                };
                let state = super::words::task_state_label(task.state);
                out.push(Entry {
                    id: NodeId::Task(pebble.thread_id.clone()),
                    depth: 2,
                    name: task.title.clone(),
                    meta: None,
                    mark: Mark::of(pebble.sign),
                    spoken: format!("Task {}, {state}", task.title),
                    number: None,
                });
            }
        }
    }
    out
}

/// Move the cursor one row down (`forward`) or up, wrapping.
pub fn walk(s: &mut State, forward: bool, tx: &mut Tx) -> bool {
    let rows = entries(s);
    if rows.is_empty() {
        return false;
    }
    let at = s
        .mission
        .cursor
        .as_ref()
        .and_then(|c| rows.iter().position(|e| &e.id == c));
    let next = match (at, forward) {
        (None, true) => 0,
        (None, false) => rows.len() - 1,
        (Some(i), true) => (i + 1) % rows.len(),
        (Some(i), false) => (i + rows.len() - 1) % rows.len(),
    };
    if s.workspace.sidebar.is_open() {
        tx.scroll_into_view(format!("mc-ix-{}", rows[next].id.key()));
    }
    s.mission.cursor = Some(rows[next].id.clone());
    true
}

/// `Enter`: go to what the cursor is on.
pub fn activate(s: &mut State, tx: &mut Tx) -> bool {
    let Some(id) = s.mission.cursor.clone() else {
        return false;
    };
    press(s, &id, tx);
    true
}

fn press(s: &mut State, id: &NodeId, tx: &mut Tx) {
    s.mission.cursor = Some(id.clone());
    match id {
        NodeId::Profile(profile_id) => {
            if s.mission.focus.as_deref() == Some(profile_id.as_str())
                && s.mission.selected.is_none()
            {
                super::overview(s);
            } else {
                super::focus_profile(s, profile_id);
            }
        }
        other => super::open_node(s, other, tx),
    }
}

/// Whether `id` is what the pointer is over in the garden.
fn hovered(s: &State, id: &NodeId) -> bool {
    s.mission.hover.as_ref() == Some(id)
}

/// The pointer came onto a row (or left it): its body answers in the garden
/// as if the pointer were over it there.
fn rail_hover(s: &mut State, id: &NodeId, inside: bool) {
    let hover = &mut s.mission.hover;
    if inside {
        *hover = Some(id.clone());
    } else if hover.as_ref() == Some(id) {
        *hover = None;
    }
}

/// Mission control's full-height `Profiles` sidebar for `SplitView`
/// (docked when open, hover-peeking when folded closed).
pub fn sidebar_view(s: &State) -> El {
    let p = &s.palette;
    let m = &s.mission;
    let all = entries(s);
    let is = |id: &NodeId, want: Option<&NodeId>| want == Some(id);
    let focus = m.focus.clone().map(NodeId::Profile);
    let lead = [m.selected.as_ref(), m.cursor.as_ref(), focus.as_ref()]
        .into_iter()
        .flatten()
        .find_map(|want| all.iter().position(|e| is(&e.id, Some(want))));
    let row_h = |e: &Entry| if e.depth == 0 { 32. } else { 27. };
    let wash = lead.map(|at| {
        let top: f32 = all.iter().take(at).map(|e| row_h(e) + 1.).sum();
        el().key("mc-ix-wash")
            .pin(Some(0.), Some(top), Some(0.), None)
            .h(row_h(&all[at]))
            .radius(optics::CONTROL_RADIUS)
            .fill(p.surface_raised)
            .border_sides([0., 0., 0., 2.], optics::cobalt(p))
            .a11y_hidden()
            .inert()
            .motion(crate::design::motion::pill())
            .transition(rune::Transition::opacity())
    });
    let rows = build_rows(s, all, &row_h);
    let list = col()
        .key("mc-index-scroll")
        .w_full()
        .grow(1.)
        .min_h(0.)
        .scroll(rune::ScrollSpec {
            stick_bottom: false,
        })
        .child(col().w_full().gap(1.).children(wash).children(rows));
    // Peeking over the map needs an opaque matte surface; docked shares the shell.
    let peeking = !s.workspace.sidebar.is_open();
    let surface = if peeking { optics::plate(p) } else { p.surface };
    let top_pad = if peeking {
        10.
    } else {
        crate::design::TITLEBAR_HEIGHT + 6.
    };
    col()
        .key("mc-index")
        .w_full()
        .h_full()
        .pt(top_pad)
        .pb(10.)
        .px(10.)
        .fill(surface)
        .border_sides([0., 1., 0., 0.], optics::rule(p))
        .shadow(
            if peeking { 16. } else { 0. },
            0.,
            Color::BLACK.alpha(if peeking { 0.42 } else { 0. }),
        )
        .role("group")
        .label("Profiles, projects and tasks")
        .child(
            row()
                .w_full()
                .h(28.)
                .mb(6.)
                .px(8.)
                .center_y()
                .border_sides([0., 0., 1., 0.], optics::rule(p))
                .child(
                    text("Profiles")
                        .font(TextStyle::new(12.5, 600.))
                        .color(p.text_muted),
                )
                .child(el().grow(1.))
                .child(
                    text(format!("{:02}", m.sky.planets.len()))
                        .font(optics::label(11.))
                        .color(optics::bronze(p)),
                ),
        )
        .child(crate::design::look::scroll_bar(list))
}

fn build_rows(s: &State, all: Vec<Entry>, row_h: &dyn Fn(&Entry) -> f32) -> Vec<El> {
    let p = &s.palette;
    let m = &s.mission;
    all.into_iter()
        .map(|e| {
            let on = m.cursor.as_ref() == Some(&e.id)
                || m.selected.as_ref() == Some(&e.id)
                || matches!(&e.id, NodeId::Profile(id) if m.focus.as_deref() == Some(id.as_str()));
            let ink = if on || e.depth == 0 {
                p.text
            } else {
                p.text_muted
            };
            let key = format!("mc-ix-{}", e.id.key());
            let id = e.id.clone();
            let here =
                matches!(&e.id, NodeId::Profile(id) if m.focus.as_deref() == Some(id.as_str()));
            let lit = !on && hovered(s, &e.id);
            let lead = match (&e.id, e.depth) {
                (NodeId::Profile(profile_id), 0) => match e.number {
                    Some(n) => el()
                        .size(20., 20.)
                        .radius(10.)
                        .center()
                        .fill(if here {
                            optics::lime_fill()
                        } else if lit {
                            p.text
                        } else {
                            p.surface_raised
                        })
                        .child(
                            text(n.to_string())
                                .font(TextStyle::new(11., 600.).mono().lh(14.))
                                .color(if here {
                                    optics::on_lime_fill()
                                } else if lit {
                                    optics::ground(p)
                                } else {
                                    p.text_muted
                                }),
                        ),
                    None => super::sheet::dial_mark(s, profile_id, 20.),
                },
                (_, 0) => el().w(20.),
                (_, 1) => el()
                    .size(7., 7.)
                    .radius(3.5)
                    .border(1.25, optics::bronze(p).alpha(0.75)),
                (_, _) => el()
                    .size(4., 4.)
                    .radius(2.)
                    .fill(optics::line(p).alpha(0.55)),
            };
            let hover_id = e.id.clone();
            let mut line = row()
                .key(key)
                .w_full()
                .h(row_h(&e))
                .pl(match e.depth {
                    0 => 7.,
                    1 => 14.,
                    _ => 27.,
                })
                .pr(9.)
                .gap(if e.depth == 0 { 9. } else { 7. })
                .center_y()
                .fill(if lit { p.hover } else { Color::TRANSPARENT })
                .hover_fill(p.hover)
                .role("button")
                .cursor(rune::Cursor::Pointer)
                .label(e.spoken)
                .on_hover_change(move |s: &mut State, inside, _: &mut Tx| {
                    rail_hover(s, &hover_id, inside)
                })
                .on_press(move |s: &mut State, tx: &mut Tx| press(s, &id, tx))
                .child(lead)
                .child(
                    el().grow(1.).min_w(0.).child(
                        text(e.name)
                            .font(match e.depth {
                                0 => crate::design::display(scale::PROFILE_LIST),
                                1 => TextStyle::new(scale::PROJECT, 700.).tracking(-0.16),
                                _ => TextStyle::new(scale::BODY, 400.),
                            })
                            .color(if lit {
                                p.text
                            } else if e.depth == 2 && !on {
                                p.text_muted.mix(p.text_faint, 0.20)
                            } else {
                                ink
                            })
                            .truncate(),
                    ),
                );
            if let Some((meta, meta_ink)) = e.meta {
                line = line.child(
                    text(meta)
                        .font(TextStyle::new(11., 500.).mono())
                        .color(meta_ink),
                );
            }
            if let Some(mark) = e.mark {
                let dot = el().size(MARK_D, MARK_D).radius(MARK_D / 2.);
                line = line.child(match mark {
                    Mark::NeedsYou => optics::diamond(MARK_D + 1., optics::orange(p)),
                    Mark::Broken => dot.fill(optics::crimson(p)),
                    Mark::Working => dot.border(1.4, optics::working(p)),
                    Mark::New => dot.fill(optics::emerald(p)),
                });
            }
            line
        })
        .collect()
}
