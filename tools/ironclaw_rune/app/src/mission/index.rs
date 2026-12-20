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
use zlo_client::mission::{MapProjectState, MapTaskState};

use super::model::NodeId;
use super::sheet::scale;
use crate::state::State;

/// A nested row's state mark.
const MARK_D: f32 = 6.;

/// What a project or task row says at its end, without words: the names
/// keep the column.
#[derive(Clone, Copy, PartialEq)]
enum Mark {
    /// Amber: it needs the person.
    NeedsYou,
    /// A dim dot: an agent is on it.
    Working,
    /// A hollow ring: a result nobody has read yet.
    New,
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
    for (n, pp) in m.placed.profiles.iter().enumerate() {
        let Some(profile) = m.store.map.profiles.get(pp.index) else {
            continue;
        };
        let parts = super::far::status(pp, profile, p);
        let spoken = parts
            .iter()
            .map(|(line, _)| line.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        let meta = if pp.needs > 0 {
            Some((pp.needs.to_string(), p.warning))
        } else if pp.working > 0 {
            Some((format!("{} working", pp.working), super::optics::ice(p)))
        } else if pp.fresh > 0 {
            Some((format!("{} new", pp.fresh), super::optics::mint(p)))
        } else {
            None
        };
        out.push(Entry {
            id: NodeId::Profile(pp.profile_id.clone()),
            depth: 0,
            name: profile.display_name.clone(),
            meta,
            mark: None,
            spoken: format!("Profile {}, {spoken}", profile.display_name),
            number: (n < 9).then_some(n + 1),
        });
        if m.focus.as_deref() != Some(pp.profile_id.as_str()) {
            continue;
        }
        for pj in &pp.projects {
            let Some(project) = profile.projects.get(pj.index) else {
                continue;
            };
            let state = super::near::project_state_label(project.state);
            out.push(Entry {
                id: NodeId::Project(pj.project_id.clone()),
                depth: 1,
                name: project.title.clone(),
                meta: None,
                mark: if pj.needs_you {
                    Some(Mark::NeedsYou)
                } else if project.state == MapProjectState::CompleteUnread {
                    Some(Mark::New)
                } else {
                    None
                },
                spoken: format!(
                    "Project {}, {state}, {} tasks{}",
                    project.title,
                    project.tasks.len(),
                    if pj.needs_you { ", needs you" } else { "" }
                ),
                number: None,
            });
            for pt in &pj.tasks {
                let Some(task) = project.tasks.get(pt.index) else {
                    continue;
                };
                let state = super::near::task_state_label(task.state);
                let mark = match task.state {
                    MapTaskState::NeedsYou => Some(Mark::NeedsYou),
                    MapTaskState::NewResult => Some(Mark::New),
                    MapTaskState::Working => Some(Mark::Working),
                    _ => None,
                };
                out.push(Entry {
                    id: NodeId::Task(pt.thread_id.clone()),
                    depth: 2,
                    name: task.title.clone(),
                    meta: None,
                    mark,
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
    if super::index_shown(s) {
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
                super::focus_profile(s, profile_id, tx);
            }
        }
        other => super::open_node(s, other, tx),
    }
}

/// Whether `id` is what the pointer is over on the map.
fn hovered(s: &State, id: &NodeId) -> bool {
    let m = &s.mission;
    match id {
        NodeId::Profile(profile_id) => m.hover_profile.as_deref() == Some(profile_id.as_str()),
        other => m.hover.as_ref() == Some(other),
    }
}

/// The pointer came onto a row (or left it): its node comes out on the
/// map as if the pointer were over it there.
fn rail_hover(s: &mut State, id: &NodeId, inside: bool) {
    let m = &mut s.mission;
    match id {
        NodeId::Profile(profile_id) => {
            if inside {
                m.hover_profile = Some(profile_id.clone());
            } else if m.hover_profile.as_ref() == Some(profile_id) {
                m.hover_profile = None;
            }
        }
        other => {
            if inside {
                m.hover = Some(other.clone());
            } else if m.hover.as_ref() == Some(other) {
                m.hover = None;
            }
        }
    }
}

pub fn view(s: &State, width: f32) -> El {
    let p = &s.palette;
    let m = &s.mission;
    let all = entries(s);
    // The row the person is on: the open node, else the cursor, else the
    // focused profile. One wash glides to it on a spring.
    let is = |id: &NodeId, want: Option<&NodeId>| want == Some(id);
    let focus = m.focus.clone().map(NodeId::Profile);
    let lead = [m.selected.as_ref(), m.cursor.as_ref(), focus.as_ref()]
        .into_iter()
        .flatten()
        .find_map(|want| all.iter().position(|e| is(&e.id, Some(want))));
    let row_h = |e: &Entry| if e.depth == 0 { 32. } else { 27. };
    // Stop at a whole row above the status bar. The cursor and its wash
    // share the same scroll content so they move together.
    const PAD: f32 = 7.;
    const MARGIN: f32 = 10.;
    let room = (m.camera.viewport[1] - 2. * (MARGIN + PAD)).max(0.);
    let mut height = 0.;
    for entry in &all {
        let next = height + row_h(entry) + if height > 0. { 1. } else { 0. };
        if next > room {
            break;
        }
        height = next;
    }
    let wash = lead.map(|at| {
        let top: f32 = all.iter().take(at).map(|e| row_h(e) + 1.).sum();
        el().key("mc-ix-wash")
            .pin(Some(0.), Some(top), Some(0.), None)
            .h(row_h(&all[at]))
            .radius(8.)
            .continuous_corners()
            .fill(super::optics::ice(p).alpha(if p.light { 0.08 } else { 0.1 }))
            .border_gradient(
                1.,
                super::optics::ice(p).alpha(0.24),
                super::optics::ice(p).alpha(0.06),
            )
            .a11y_hidden()
            .inert()
            .motion(crate::design::motion::pill())
            .transition(rune::Transition::opacity())
    });
    let rows = all.into_iter().map(|e| {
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
        // The focused profile's keycap is lit: a fine ring of ice and a
        // breath of it inside.
        let here = matches!(&e.id, NodeId::Profile(id) if m.focus.as_deref() == Some(id.as_str()));
        let ice = super::optics::ice(p);
        // The node under the pointer on the map lights its row here.
        let lit = !on && hovered(s, &e.id);
        let lead = match (&e.id, e.depth) {
            // A profile's keycap is its own dial: the number that flies
            // to it (profiles 1 to 9), framed by the silhouette it wears
            // on the map. Past nine the dial shows alone.
            (NodeId::Profile(profile_id), 0) => {
                let ink = if here {
                    ice
                } else if lit {
                    p.text.alpha(0.6)
                } else {
                    super::optics::brass(p).alpha(0.67)
                };
                let mark = super::sheet::dial_mark(s, profile_id, 20., ink).center();
                match e.number {
                    Some(n) => mark.child(
                        // Knock out any spokes that enter the counter.
                        el().size(13., 13.)
                            .radius(6.5)
                            .fill(super::optics::ground(p))
                            .center()
                            .child(
                                text(n.to_string())
                                    .font(TextStyle::new(10.5, 600.).mono().lh(13.))
                                    .color(p.text),
                            ),
                    ),
                    None => mark,
                }
            }
            (_, 0) => el().w(20.),
            // A project is a small ring, a task a point: the tree reads by
            // its marks as well as by its indent.
            (_, 1) => el()
                .size(6., 6.)
                .radius(3.)
                .border(1.5, super::optics::brass(p).alpha(0.82)),
            (_, _) => el().size(3., 3.).radius(1.5).fill(p.text_faint.alpha(0.7)),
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
            .radius(7.)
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
                            0 => crate::design::display(scale::PROFILE_LIST).tracking(-0.12),
                            1 => TextStyle::new(scale::PROJECT, 600.),
                            _ => TextStyle::new(scale::BODY, 400.),
                        })
                        .color(if lit {
                            p.text
                        } else if e.depth == 2 && !on {
                            p.text_muted.mix(p.text_faint, 0.35)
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
                Mark::NeedsYou => dot.fill(p.warning).shadow(0., 6., p.warning.alpha(0.42)),
                Mark::Working => dot.fill(super::optics::ice(p)),
                Mark::New => dot.border(1.25, super::optics::mint(p)),
            });
        }
        line
    });
    let list = col()
        .key("mc-index-scroll")
        .w_full()
        .h(height)
        .scroll(rune::ScrollSpec {
            stick_bottom: false,
        })
        .child(col().w_full().gap(1.).children(wash).children(rows));
    super::optics::glass(col(), p)
        .key("mc-index")
        .pin(Some(MARGIN), Some(MARGIN), None, None)
        .padding(PAD)
        .radius(17.)
        .w(width - MARGIN)
        .role("group")
        .label("Profiles, projects and tasks")
        .child(crate::design::look::scroll_bar(list))
}
