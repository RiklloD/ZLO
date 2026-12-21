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
use super::optics;
use super::sheet::scale;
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
        } else if pp.broken > 0 {
            Some((format!("{} stopped", pp.broken), optics::crimson(p)))
        } else if pp.working > 0 {
            Some((format!("{} working", pp.working), optics::working(p)))
        } else if pp.fresh > 0 {
            Some((format!("{} new", pp.fresh), optics::emerald(p)))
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
                } else if project.tasks.iter().any(|t| t.state == MapTaskState::Broken) {
                    Some(Mark::Broken)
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
                    MapTaskState::Broken => Some(Mark::Broken),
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
    let surface = if peeking {
        optics::plate(p)
    } else {
        p.surface
    };
    let top_pad = if peeking { 10. } else { crate::design::TITLEBAR_HEIGHT + 6. };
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
                    text(format!("{:02}", m.placed.profiles.len()))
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
                    None => super::sheet::dial_mark(s, profile_id, 20., optics::bronze(p)),
                },
                (_, 0) => el().w(20.),
                (_, 1) => el()
                    .size(7., 7.)
                    .radius(3.5)
                    .border(1.25, optics::bronze(p).alpha(0.75)),
                (_, _) => el().size(4., 4.).radius(2.).fill(optics::line(p).alpha(0.55)),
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
    const HEAD: f32 = 34.;
    let room = (m.camera.viewport[1] - 2. * (MARGIN + PAD) - HEAD).max(0.);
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
            .radius(optics::CONTROL_RADIUS)
            .fill(p.surface_raised)
            .border_sides([0., 0., 0., 2.], optics::cobalt(p))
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
        let here = matches!(&e.id, NodeId::Profile(id) if m.focus.as_deref() == Some(id.as_str()));
        // The node under the pointer on the map lights its row here.
        let lit = !on && hovered(s, &e.id);
        let lead = match (&e.id, e.depth) {
            // Numbered shortcuts wear circular badges; focused profile wears pale lime.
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
                None => super::sheet::dial_mark(s, profile_id, 20., optics::bronze(p)),
            },
            (_, 0) => el().w(20.),
            (_, 1) => el()
                .size(7., 7.)
                .radius(3.5)
                .border(1.25, optics::bronze(p).alpha(0.75)),
            (_, _) => el().size(4., 4.).radius(2.).fill(optics::line(p).alpha(0.55)),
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
    });
    let list = col()
        .key("mc-index-scroll")
        .w_full()
        .h(height)
        .scroll(rune::ScrollSpec {
            stick_bottom: false,
        })
        .child(col().w_full().gap(1.).children(wash).children(rows));
    optics::panel(col(), p)
        .key("mc-index")
        .pin(Some(MARGIN), Some(MARGIN), None, None)
        .padding(PAD)
        .w(width - MARGIN)
        .role("group")
        .label("Profiles, projects and tasks")
        .child(
            row()
                .w_full()
                .h(HEAD - 5.)
                .mb(5.)
                .px(8.)
                .center_y()
                .border_sides([0., 0., 1., 0.], optics::rule(p))
                .child(
                    text("Profiles")
                        .font(TextStyle::new(12., 600.))
                        .color(p.text_muted),
                )
                .child(el().grow(1.))
                .child(
                    text(format!("{:02}", m.placed.profiles.len()))
                        .font(optics::label(11.))
                        .color(optics::bronze(p)),
                ),
        )
        .child(crate::design::look::scroll_bar(list))
}
