//! The near tier: the focused profile as real elements.
//!
//! At L2 and L3 every project and task of the focused profile is an element
//! with hover, a press, a context menu and a name. They are all direct
//! children of the world layer (one flat layer, no per-project containers),
//! because `El::shape_between` builds a connector from keyed *siblings'*
//! presented rectangles: each link is one canvas that follows its two nodes
//! while they spring, with no bookkeeping here.
//!
//! Nodes and their labels are screen-sized (`El::screen_box`): the camera
//! moves where they are, not how big they draw.

use std::time::Instant;

use rune::{Align, Color, El, PointerPress, PopupItem, PopupMenu, TextStyle, Tx};
use rune::{col, el, row, text};
use zlo_client::mission::{MapProfile, MapProject, MapProjectState, MapTask, MapTaskState};

use super::camera::{HALF, Level};
use super::far::{BOX, CORE_R};
use super::labels::{self, LABEL_STEP, LABEL_STEPS, Place, Rise, Seat};
use super::layout::{PlacedProfile, PlacedProject, PlacedTask, Side};
use super::model::NodeId;
use super::{card, motion, optics};
use crate::design::Palette;
use crate::state::State;

/// Screen sizes of the nodes.
pub(super) const PROJECT_D: f32 = 22.;
pub(super) const TASK_D: f32 = 14.;
pub(super) const GROUP_D: f32 = 16.;
const CORE_D: f32 = 14.;
/// The painted tier's radii of a project's and a task's dot, in world
/// points (`far.rs`): what a node matches at the moment it becomes an
/// element, and when it goes back to paint.
const FAR_PROJECT_R: f32 = 6.;
const FAR_TASK_R: f32 = 4.;
/// A label block's width and a task label's height.
pub(super) const LABEL_W: f32 = 230.;
const TASK_LABEL_H: f32 = 36.;

/// How far what is off the hovered branch recedes, and how fast.
const RECEDE: f32 = 0.36;
const RECEDE_TIME: f32 = 0.16;

/// A task's name (the type scale's 12.5 regular).
fn task_font() -> TextStyle {
    TextStyle::new(12.5, 400.)
}

/// A project's name (13.5 medium).
fn project_font() -> TextStyle {
    TextStyle::new(13.5, 500.)
}

/// A name of the focused profile: it comes in after its branch on a
/// flight in, `rank`th in line ([`motion::Motion::name_fade`]).
trait Named {
    fn names(self, s: &State, rank: usize) -> Self;
}

impl Named for El {
    fn names(self, s: &State, rank: usize) -> Self {
        s.mission.motion.name_fade(rank, self)
    }
}

/// What is off the hovered branch steps back by `f` (1 on it), easing.
fn recede(e: El, f: f32) -> El {
    e.opacity(f)
        .opacity_motion(rune::Curve::tween(RECEDE_TIME, rune::Easing::EASE_OUT))
}

pub(super) fn small_font() -> TextStyle {
    TextStyle::new(11.5, 400.)
}

/// A screen-sized box centred on world point `pos`.
fn centred(pos: [f32; 2], w: f32, h: f32) -> El {
    el().pin(
        Some(HALF + pos[0] - w / 2.),
        Some(HALF + pos[1] - h / 2.),
        None,
        None,
    )
    .size(w, h)
    .screen_box(true)
}

/// "4m", "2h 5m": how long something has run.
pub fn elapsed(since_ms: i64, now_ms: i64) -> String {
    let minutes = (now_ms.saturating_sub(since_ms) / 60_000).max(0);
    match minutes {
        0 => "under a minute".to_string(),
        m if m < 60 => format!("{m}m"),
        m => format!("{}h {}m", m / 60, m % 60),
    }
}

pub fn task_state_label(state: MapTaskState) -> &'static str {
    match state {
        MapTaskState::Queued => "Queued",
        MapTaskState::Working => "Working",
        MapTaskState::NeedsYou => "Needs you",
        MapTaskState::Limited => "Waiting for the provider",
        MapTaskState::NewResult => "New result",
        MapTaskState::Done => "Done",
        MapTaskState::Broken => "Stopped on an error",
    }
}

pub fn project_state_label(state: MapProjectState) -> &'static str {
    match state {
        MapProjectState::Planning => "Planning",
        MapProjectState::Open => "Open",
        MapProjectState::CompleteUnread => "New result",
        MapProjectState::CompleteRead => "Read",
        MapProjectState::Parked => "Parked",
    }
}

/// A link between two keyed sibling nodes, drawn on a canvas over the
/// profile's box. Until both nodes are laid out it runs between where the
/// layout puts them. It is still: a report travels it once
/// ([`super::motion::Motion::pulse`]), and nothing runs along it by itself.
fn link(key: String, pp: &PlacedProfile, ends: [(String, [f32; 2]); 2], ink: Color) -> El {
    let corner = [pp.center[0] - BOX / 2., pp.center[1] - BOX / 2.];
    let [(a_key, a), (b_key, b)] = ends;
    let rest = [a, b].map(|p| [p[0] - corner[0], p[1] - corner[1]]);
    let middle = |[x, y, w, h]: [f32; 4]| [x + w / 2., y + h / 2.];
    el().key(key)
        .pin(Some(HALF + corner[0]), Some(HALF + corner[1]), None, None)
        .size(BOX, BOX)
        .inert()
        .shape_between([a_key, b_key], move |frames, shape| {
            let [from, to] = frames.map(|f| f.map(middle)).unwrap_or(rest);
            optics::filament_lit(shape, from, to, ink, None)
        })
}

/// Hover, press and the context menu shared by every node.
fn interactive(node: El, id: &NodeId, label: String) -> El {
    let (hover, press, menu) = (id.clone(), id.clone(), id.clone());
    node.role("button")
        .label(label)
        .on_hover_change(move |s: &mut State, inside, tx: &mut Tx| hovered(s, &hover, inside, tx))
        .on_press(move |s: &mut State, tx: &mut Tx| super::open_node(s, &press, tx))
        .on_secondary_press(move |s: &mut State, at: PointerPress, tx: &mut Tx| {
            context_menu(s, &menu, at, tx)
        })
}

/// The pointer came onto `id` or left it: its branch is inspected, or
/// nothing is. The person's move, so the labels unfold and the rest
/// recedes on their own motion.
pub(super) fn hovered(s: &mut State, id: &NodeId, inside: bool, tx: &mut Tx) {
    if inside {
        tx.animated();
        s.mission.hover = Some(id.clone());
    } else if s.mission.hover.as_ref() == Some(id) {
        tx.animated();
        s.mission.hover = None;
    }
}

/// Mark read, Settle, Keep and Open thread, for a project or one of its tasks.
fn context_menu(s: &mut State, id: &NodeId, at: PointerPress, tx: &mut Tx) {
    let thread = match id {
        NodeId::Project(project_id) => s
            .mission
            .store
            .project(project_id)
            .map(|p| p.lead_thread_id.clone()),
        NodeId::Task(thread_id) => Some(thread_id.clone()),
        _ => None,
    };
    let Some(thread) = thread else { return };
    let Some(project_id) = s
        .mission
        .store
        .locate(&thread)
        .map(|(_, project)| project.project_id.clone())
    else {
        return;
    };
    let project = s.mission.store.project(&project_id);
    let keep = project.is_some_and(|p| p.keep);
    let unread = project.is_some_and(|p| {
        p.state == MapProjectState::CompleteUnread
            || p.tasks.iter().any(|t| t.state == MapTaskState::NewResult)
    });
    let menu = PopupMenu::new()
        .item(PopupItem::new("open", "Open full thread"))
        .separator()
        .item(PopupItem::new("read", "Mark read").enabled(unread))
        .item(PopupItem::new("settle", "Settle").enabled(s.mission.store.can_settle(&project_id)))
        .item(PopupItem::new(
            "keep",
            if keep {
                "Unpin from the map"
            } else {
                "Keep on the map"
            },
        ));
    tx.popup_menu(menu, at, move |s: &mut State, picked, tx| match picked {
        Some("open") => super::open_thread(s, &thread),
        Some("read") => super::mark_read(s, &project_id),
        Some("settle") => {
            tx.animated();
            super::settle(s, &project_id, tx)
        }
        Some("keep") => super::toggle_keep(s, &project_id),
        _ => {}
    });
}

fn project_node(s: &State, pj: &PlacedProject, project: &MapProject, f: f32) -> El {
    let p = &s.palette;
    let id = NodeId::Project(pj.project_id.clone());
    let selected = s.mission.selected.as_ref() == Some(&id);
    let dim = project.state == MapProjectState::CompleteRead;
    let ink = match project.state {
        MapProjectState::CompleteRead | MapProjectState::Parked => p.text.alpha(0.3),
        MapProjectState::Planning => p.text.alpha(0.45),
        MapProjectState::Open => optics::ice(p),
        MapProjectState::CompleteUnread => optics::mint(p),
    };
    let done = matches!(
        project.state,
        MapProjectState::CompleteUnread | MapProjectState::CompleteRead
    );
    let mut node = centred(pj.pos, PROJECT_D, PROJECT_D)
        .key(id.key())
        .radius(PROJECT_D / 2.)
        .fill(p.bg)
        .gradient(ink.alpha(0.22), ink.alpha(0.04))
        .border(1.5, ink)
        .hover_border(p.text)
        .press_scale(crate::design::motion::press())
        .center();
    if done {
        let d = PROJECT_D * 0.4;
        node = node.child(el().size(d, d).radius(d / 2.).fill(ink));
    }
    if selected {
        node = node.outline(1.25, 5., p.text);
    } else if project.state == MapProjectState::CompleteUnread {
        node = node
            .outline(1., 3., optics::mint(p))
            .shadow(0., 14., optics::mint(p).alpha(0.42));
    } else if project.heat.is_some() {
        node = node.outline(1., 4., p.warning.alpha(0.65));
    }
    let node = interactive(node, &id, format!("Project {}", project.title));
    let own = if super::model::unreachable(&project.runs_on) {
        0.4
    } else if dim {
        0.85
    } else {
        1.
    };
    s.mission.motion.bind(&id, recede(node, own * f))
}

fn task_node(s: &State, pt: &PlacedTask, task: &MapTask, f: f32) -> El {
    let p = &s.palette;
    let id = NodeId::Task(pt.thread_id.clone());
    let selected = s.mission.selected.as_ref() == Some(&id);
    let mut node = centred(pt.pos, TASK_D, TASK_D)
        .key(id.key())
        .radius(TASK_D / 2.)
        .hover_border(p.text)
        .press_scale(crate::design::motion::press())
        .center();
    node = match task.state {
        MapTaskState::Working => {
            let d = TASK_D * 0.36;
            node.fill(p.bg)
                .border(1.5, optics::ice(p))
                .shadow(0., 12., optics::ice(p).alpha(0.52))
                .outline(1., 2.5, optics::ice(p).alpha(0.3))
                .child(el().size(d, d).radius(d / 2.).fill(p.text))
                // The sheen of work: one arc of light round the node.
                .child(
                    motion::sheen(
                        format!("mc-sheen-{}", pt.thread_id),
                        TASK_D + 12.,
                        1.5,
                        optics::ice(p),
                        pt.pos[0] * 0.05 + pt.pos[1] * 0.03,
                        3.4,
                        super::ambient(s),
                    )
                    .pin(Some(-6.), Some(-6.), None, None),
                )
        }
        MapTaskState::NeedsYou => node.fill(p.warning).border(1.5, p.warning),
        MapTaskState::NewResult => {
            optics::pearl(node, TASK_D, optics::mint(p)).border(1., optics::mint(p))
        }
        MapTaskState::Done => node
            .fill(p.text.alpha(0.34))
            .border(1.5, Color::TRANSPARENT),
        MapTaskState::Broken => node.fill(p.bg).border(1.5, p.warning.alpha(0.8)),
        MapTaskState::Queued | MapTaskState::Limited => node
            .fill(p.bg)
            .border(1.25, p.text.alpha(0.62))
            .border_dash(2., 2.),
    };
    if selected {
        node = node.outline(1.25, 5., p.text);
    } else if task.state == MapTaskState::NewResult {
        node = node
            .outline(1., 3., optics::mint(p))
            .shadow(0., 14., optics::mint(p).alpha(0.42));
    } else if task.heat.is_some() {
        node = node.outline(1., 4., p.warning.alpha(0.65));
    }
    if pt.sub_dots > 0 || task.state == MapTaskState::Working {
        node = node.child(
            optics::satellites(pt.sub_dots, TASK_D, optics::ice(p))
                .key(format!("mc-subs-{}", pt.thread_id)),
        );
    }
    let node = interactive(
        node,
        &id,
        format!("Task {}, {}", task.title, task_state_label(task.state)),
    );
    let own = if super::model::unreachable(&task.runs_on) {
        0.4
    } else {
        1.
    };
    s.mission.motion.bind(&id, recede(node, own * f))
}

/// The second line under a task's name: what it is doing, asking or found.
pub(super) fn task_line(s: &State, task: &MapTask, p: &Palette) -> Option<(String, Color)> {
    match task.state {
        MapTaskState::Working => {
            let verb = task.live_verb.clone().unwrap_or_else(|| "Working".into());
            let time = task
                .working_since
                .map(|since| format!(" · {}", elapsed(since, s.mission.now_ms())));
            Some((format!("{verb}{}", time.unwrap_or_default()), p.text_muted))
        }
        MapTaskState::NeedsYou => {
            let question = s
                .mission
                .store
                .map
                .attention
                .iter()
                .find(|a| a.thread_id == task.thread_id)
                .map(|a| a.question.clone());
            Some((question.unwrap_or_else(|| "Needs you".into()), p.warning))
        }
        MapTaskState::NewResult => task.outcome.clone().map(|o| (o, p.text_muted)),
        MapTaskState::Limited | MapTaskState::Broken => {
            Some((task_state_label(task.state).into(), p.text_faint))
        }
        MapTaskState::Queued | MapTaskState::Done => None,
    }
    .or_else(|| {
        task.runs_on
            .as_ref()
            .map(|env| (format!("on {}", env.label), p.text_faint))
    })
    .map(|(line, ink)| match &task.runs_on {
        // Work on a linked computer says where it runs.
        Some(env) if !line.starts_with("on ") => (format!("{line} · on {}", env.label), ink),
        _ => (line, ink),
    })
}

/// How a label is drawn: when it comes in on a flight, how far it steps
/// back off the hovered branch, and what it unfolds into while hovered.
struct Say<'a> {
    rank: usize,
    f: f32,
    unfold: Option<&'a labels::Unfold>,
    /// The side a task's name took instead of its layout's, to clear the dial.
    side: Option<Side>,
}

/// The unfolded lines under a hovered node's name: its state, then what it
/// found or asks, in the body size.
fn unfolded_lines(block: El, unfold: &labels::Unfold, align: Align, s: &State) -> El {
    let p = &s.palette;
    // The ground's own colour under the words, so a ring or a link behind
    // them does not strike them through. No edge and no shadow: it is the
    // label, not a card.
    let mut block = block.fill(p.bg.alpha(0.82)).radius(6.).px(4.).py(2.).child(
        text(unfold.state.clone())
            .font(small_font())
            .color(unfold.ink)
            .align(align)
            .truncate(),
    );
    if let Some(detail) = &unfold.detail {
        block = block.child(
            text(detail.clone())
                .font(TextStyle::new(12.5, 400.))
                .color(p.text_muted)
                .align(align)
                .w(LABEL_W - 8.)
                .wrap()
                .max_lines(labels::DETAIL_LINES),
        );
    }
    block
}

/// A task's name, its line, and its live subagents, beside its node; while
/// hovered, unfolded into its state and what it found or asks.
fn task_label(s: &State, pt: &PlacedTask, task: &MapTask, at: (f32, f32), say: Say) -> El {
    let (shift, out) = at;
    let side = say.side.unwrap_or(pt.side);
    let p = &s.palette;
    // Amber for what needs the person, mint for a fresh result; the rest in
    // the text's own greys. One weight: the colour says the state.
    let ink = match task.state {
        MapTaskState::NeedsYou => p.warning,
        MapTaskState::NewResult => optics::mint(p),
        MapTaskState::Working => p.text,
        MapTaskState::Queued | MapTaskState::Limited | MapTaskState::Broken => p.text_muted,
        MapTaskState::Done => p.text_faint,
    };
    let align = match side {
        Side::Right => Align::Start,
        Side::Left => Align::End,
        Side::Above | Side::Below => Align::Center,
    };
    let mut name = row().gap(6.).center_y().child(
        text(task.title.clone())
            .font(task_font())
            .color(ink)
            .truncate(),
    );
    if pt.sub_more > 0 {
        name = name.child(
            text(format!("+{}", pt.sub_more))
                .font(small_font())
                .color(p.text_faint),
        );
    }
    let mut block = col()
        .key(format!("mc-tl-{}", pt.thread_id))
        .w(LABEL_W)
        .justify_center()
        .screen_box(true)
        .inert()
        .names(s, say.rank);
    let selected = s.mission.selected.as_ref() == Some(&NodeId::Task(pt.thread_id.clone()));
    let gap = labels::task_gap(selected) + out;
    // `shift` moves the words up or down from their node's line, in screen
    // points, to clear a neighbour's: the block grows both ways and pads
    // one, so it still hangs on the node at any zoom.
    let (up, down) = ((-shift).max(0.), shift.max(0.));
    let (x, y) = (HALF + pt.pos[0], HALF + pt.pos[1]);
    let w = match side {
        Side::Right => side_room(s, pt.pos[0], true),
        Side::Left => side_room(s, pt.pos[0], false),
        Side::Above | Side::Below => LABEL_W,
    };
    let h = say.unfold.map_or(TASK_LABEL_H, |u| u.size()[1]);
    let tall = h + 2. * shift.abs();
    block = block.w(w);
    block = match side {
        Side::Right => block
            .pin(Some(x), Some(y - tall / 2.), None, None)
            .origin(0., 0.5)
            .h(tall)
            .pt(2. * down)
            .pb(2. * up)
            .pl(gap)
            .items_start(),
        Side::Left => block
            .pin(Some(x - w), Some(y - tall / 2.), None, None)
            .origin(1., 0.5)
            .h(tall)
            .pt(2. * down)
            .pb(2. * up)
            .pr(gap)
            .items_end(),
        Side::Below => block
            .pin(Some(x - w / 2.), Some(y), None, None)
            .origin(0.5, 0.)
            .h(h + gap + down)
            .pt(gap + down)
            .justify_start()
            .items_center(),
        Side::Above => block
            .pin(Some(x - w / 2.), Some(y - h - gap - up), None, None)
            .origin(0.5, 1.)
            .h(h + gap + up)
            .pb(gap + up)
            .justify_end()
            .items_center(),
    };
    let mut words = col().gap(1.);
    words = match align {
        Align::Start => words.items_start(),
        Align::End => words.items_end(),
        _ => words.items_center(),
    };
    words = words.child(name);
    match say.unfold {
        Some(unfold) => words = unfolded_lines(words, unfold, align, s),
        None => {
            if let Some((line, ink)) = task_line(s, task, p) {
                words = words.child(
                    text(line)
                        .font(small_font())
                        .color(ink)
                        .align(align)
                        .truncate(),
                );
            }
        }
    }
    block.child(recede(words, say.f))
}

/// The width a name running sideways from world point `x` may take: its
/// block's own, or what the stage leaves on that side while the camera is
/// where it was sent, so a long name ends in an ellipsis and never under
/// the index or a sheet.
fn side_room(s: &State, x: f32, right: bool) -> f32 {
    let camera = &s.mission.camera;
    if camera.touched {
        return LABEL_W;
    }
    let at = camera.screen_of([x, 0.])[0];
    let [left, edge] = super::stage_edges(s);
    let room = if right { edge - at } else { at - left };
    (room - 6.).clamp(48., LABEL_W)
}

/// A project's name, beside its node where it touches nothing: not the
/// core or its notches, not a neighbouring project, not a task or its name
/// ([`label_places`]). It starts at the node and runs away from it; while
/// hovered it unfolds into its state and what it found.
fn project_label(
    s: &State,
    pj: &PlacedProject,
    project: &MapProject,
    place: Place,
    say: Say,
) -> El {
    let p = &s.palette;
    let (line, _) = labels::project_words(s, project);
    let ink = match project.state {
        MapProjectState::CompleteRead | MapProjectState::Parked => p.text_faint,
        _ => p.text,
    };
    let unfolded_h = say.unfold.map_or(0., |u| u.size()[1]);
    let gap = PROJECT_D / 2. + 4. + place.out;
    // Tall enough for the words wherever they step out to.
    let h = (40. + LABEL_STEP * LABEL_STEPS as f32)
        .max(unfolded_h + LABEL_STEP * 2.)
        .max(gap + 40.)
        .max(gap + unfolded_h + 8.);
    let (x, y) = (HALF + pj.pos[0], HALF + pj.pos[1]);
    let w = side_room(s, pj.pos[0], place.right);
    let mut block = col()
        .key(format!("mc-pl-{}", pj.project_id))
        .w(w)
        .h(h)
        .screen_box(true)
        .inert()
        .names(s, say.rank);
    block = match (place.right, place.rise) {
        (true, Rise::Below) => block
            .pin(Some(x), Some(y), None, None)
            .origin(0., 0.)
            .pt(gap)
            .pl(place.slide)
            .items_start()
            .justify_start(),
        (true, Rise::Above) => block
            .pin(Some(x), Some(y - h), None, None)
            .origin(0., 1.)
            .pb(gap)
            .pl(place.slide)
            .items_start()
            .justify_end(),
        (false, Rise::Below) => block
            .pin(Some(x - w), Some(y), None, None)
            .origin(1., 0.)
            .pt(gap)
            .pr(place.slide)
            .items_end()
            .justify_start(),
        (false, Rise::Above) => block
            .pin(Some(x - w), Some(y - h), None, None)
            .origin(1., 1.)
            .pb(gap)
            .pr(place.slide)
            .items_end()
            .justify_end(),
        (true, Rise::Level) => block
            .pin(Some(x), Some(y - h / 2.), None, None)
            .origin(0., 0.5)
            .pl(gap + 2.)
            .items_start()
            .justify_center(),
        (false, Rise::Level) => block
            .pin(Some(x - w), Some(y - h / 2.), None, None)
            .origin(1., 0.5)
            .pr(gap + 2.)
            .items_end()
            .justify_center(),
    };
    let align = if place.right {
        Align::Start
    } else {
        Align::End
    };
    let mut words = col().gap(1.);
    words = if place.right {
        words.items_start()
    } else {
        words.items_end()
    };
    words = words.child(
        text(project.title.clone())
            .font(project_font())
            .color(ink)
            .truncate(),
    );
    match say.unfold {
        Some(unfold) => words = unfolded_lines(words, unfold, align, s),
        None => {
            if let Some(line) = line {
                words = words.child(text(line).font(small_font()).color(p.text_muted).truncate());
            }
        }
    }
    block.child(recede(words, say.f))
}

/// A small dim node standing for several things, with its caption.
fn group_node(
    s: &State,
    id: NodeId,
    pos: [f32; 2],
    caption: String,
    seat: Seat,
    say: Say,
) -> [El; 2] {
    let p = &s.palette;
    let node = centred(pos, GROUP_D, GROUP_D)
        .key(id.key())
        .radius(GROUP_D / 2.)
        .fill(p.bg)
        .border(1.25, p.text.alpha(0.28))
        .hover_border(p.text_muted);
    let (hover, press) = (id.clone(), id.clone());
    let node = node.press_scale(crate::design::motion::press()).on_press(
        move |s: &mut State, tx: &mut Tx| {
            // What the node stands for, listed with its actions.
            tx.animated();
            s.mission.hover = None;
            s.mission.drawer = match s.mission.drawer.take() {
                Some(open) if open == press => None,
                _ => Some(press.clone()),
            };
        },
    );
    let node = node
        .role("button")
        .label(caption.clone())
        .on_hover_change(move |s: &mut State, inside, tx: &mut Tx| hovered(s, &hover, inside, tx))
        // It comes in with the names: it is a caption's anchor more than a
        // branch.
        .names(s, say.rank);
    // Where its caption is clear of every link and name (`labels`).
    let label = col()
        .key(format!("{}-label", id.key()))
        .w(120.)
        .screen_box(true)
        .inert()
        .names(s, say.rank);
    let (x, y) = (HALF + pos[0], HALF + pos[1]);
    let label = match seat {
        Seat::Left => label
            .pin(Some(x - 120.), Some(y - 10.), None, None)
            .h(20.)
            .origin(1., 0.5)
            .pr(GROUP_D / 2. + 6.)
            .justify_center()
            .items_end(),
        Seat::Right => label
            .pin(Some(x), Some(y - 10.), None, None)
            .h(20.)
            .origin(0., 0.5)
            .pl(GROUP_D / 2. + 6.)
            .justify_center()
            .items_start(),
        Seat::Below => label
            .pin(Some(x - 60.), Some(y), None, None)
            .origin(0.5, 0.)
            .pt(GROUP_D / 2. + 4.)
            .items_center(),
    }
    .child(recede(
        text(caption).font(small_font()).color(p.text_faint),
        say.f,
    ));
    [recede(node, say.f), label]
}

/// The hovered node's branch, as the project it belongs to: what stays in
/// full contrast while the rest steps back. `None` when nothing in this
/// profile is hovered.
fn branch(s: &State, pp: &PlacedProfile) -> Option<String> {
    match s.mission.hover.as_ref()? {
        NodeId::Project(project_id) => pp
            .projects
            .iter()
            .any(|pj| &pj.project_id == project_id)
            .then(|| project_id.clone()),
        NodeId::Task(thread_id) => pp
            .projects
            .iter()
            .find(|pj| pj.tasks.iter().any(|t| &t.thread_id == thread_id))
            .map(|pj| pj.project_id.clone()),
        _ => None,
    }
}

/// The focused profile's nodes, links, labels and card, as flat
/// world-layer siblings: links first, then nodes over them, then text.
///
/// Hovering a task or project inspects it: its branch (its link to the
/// core, its project, its sibling tasks) keeps full contrast while the
/// rest recedes, and its own name unfolds in place into its state and what
/// it found or asks, pushing its neighbours' names aside. The card covers
/// only where the unfolded name found no clear room, and for the "+ n
/// more" and "Parked" nodes, whose contents are a list.
/// Also how far the profile's own name steps down under its dial.
pub fn profile(s: &State, pp: &PlacedProfile, profile: &MapProfile) -> (Vec<El>, f32) {
    let p = &s.palette;
    let core_id = NodeId::Profile(pp.profile_id.clone());
    let core_key = core_id.key();
    let mut links = Vec::new();
    let mut nodes = Vec::new();
    let mut labels = Vec::new();
    let placed = labels::layout(s, pp, profile, s.mission.camera.k());
    let on = branch(s, pp);
    let f = |project_id: &str| match &on {
        Some(b) if b != project_id => RECEDE,
        _ => 1.,
    };
    let quiet = if on.is_some() { RECEDE } else { 1. };
    let hover = s
        .mission
        .hover
        .as_ref()
        .filter(|id| s.mission.drawer.as_ref() != Some(id));
    let unfolded = hover
        .filter(|id| placed.unfolded.as_ref() == Some(*id))
        .and_then(|id| labels::unfold(s, id));
    // The card, where the name has no room to unfold. While it is up it
    // says the node's name, so the name on the map steps aside.
    let carded = hover
        .filter(|id| placed.unfolded.as_ref() != Some(*id))
        .filter(|id| card::position(pp, id).is_some());
    let unfold_for = |id: &NodeId| {
        unfolded
            .as_ref()
            .filter(|_| placed.unfolded.as_ref() == Some(id))
    };
    // Names come in after the branches, projects first, then tasks.
    let mut task_rank = pp.projects.len() + 1;

    for (n, pj) in pp.projects.iter().enumerate() {
        let Some(project) = profile.projects.get(pj.index) else {
            continue;
        };
        let fp = f(&pj.project_id);
        let project_id = NodeId::Project(pj.project_id.clone());
        let project_key = project_id.key();
        links.push(recede(
            link(
                format!("mc-link-{}", pj.project_id),
                pp,
                [(core_key.clone(), pp.center), (project_key.clone(), pj.pos)],
                optics::ice(p).alpha(if on.as_deref() == Some(&pj.project_id) {
                    0.8
                } else {
                    0.48
                }),
            ),
            fp,
        ));
        for pt in &pj.tasks {
            let Some(task) = project.tasks.get(pt.index) else {
                continue;
            };
            let task_id = NodeId::Task(pt.thread_id.clone());

            links.push(recede(
                link(
                    format!("mc-link-{}", pt.thread_id),
                    pp,
                    [(project_key.clone(), pj.pos), (task_id.key(), pt.pos)],
                    optics::thread(p, task.state),
                ),
                fp,
            ));
            // The report dot that travels this link when the task acts.
            if let Some(live) = s.mission.motion.node(&task_id) {
                let d = 5.;
                let dot = centred(pt.pos, d, d)
                    .key(format!("mc-pulse-{}", pt.thread_id))
                    .radius(d / 2.)
                    .fill(p.text)
                    .shadow(0., 8., optics::ice(p).alpha(0.8))
                    .inert();
                links.push(live.bind_pulse(dot));
            }
            nodes.push(task_node(s, pt, task, fp));
            let shift = placed.shifts.get(&pt.thread_id).copied().unwrap_or(0.);
            let out = placed.outs.get(&pt.thread_id).copied().unwrap_or(0.);
            if carded != Some(&task_id) {
                let say = Say {
                    rank: task_rank,
                    f: fp,
                    unfold: unfold_for(&task_id),
                    side: placed.sides.get(&pt.thread_id).copied(),
                };
                labels.push(task_label(s, pt, task, (shift, out), say));
            }
            task_rank += 1;
        }
        if let Some(fold) = &pj.folded {
            let caption = if fold.all_done {
                format!("+ {} done", fold.count)
            } else {
                format!("+ {} more", fold.count)
            };
            let d = TASK_D * 0.7;
            nodes.push(recede(
                centred(fold.pos, d, d)
                    .key(format!("mc-fold-{}", pj.project_id))
                    .radius(d / 2.)
                    .fill(p.text.alpha(0.24))
                    .inert(),
                fp,
            ));
            labels.push(
                col()
                    .key(format!("mc-fold-label-{}", pj.project_id))
                    .pin(
                        Some(HALF + fold.pos[0] - 50.),
                        Some(HALF + fold.pos[1]),
                        None,
                        None,
                    )
                    .w(100.)
                    .origin(0.5, 0.)
                    .pt(d / 2. + 3.)
                    .screen_box(true)
                    .inert()
                    .items_center()
                    .names(s, task_rank)
                    .child(recede(
                        text(caption).font(small_font()).color(p.text_faint),
                        fp,
                    )),
            );
        }
        if project.state == MapProjectState::Planning {
            // Dashed and still: not started yet. It grows and shrinks with
            // its project's node.
            let d = PROJECT_D + 2. * labels::PLAN_RING;
            let ring = s.mission.motion.planning_ring(
                format!("mc-plan-{}", pj.project_id),
                d,
                optics::ice(p).alpha(0.85),
            );
            let ring = ring
                .pin(
                    Some(HALF + pj.pos[0] - d / 2.),
                    Some(HALF + pj.pos[1] - d / 2.),
                    None,
                    None,
                )
                .screen_box(true);
            nodes.push(s.mission.motion.bind(&project_id, recede(ring, fp)));
        }
        nodes.push(project_node(s, pj, project, fp));
        if let (Some((place, _)), false) = (placed.projects[n], carded == Some(&project_id)) {
            let say = Say {
                rank: n,
                f: fp,
                unfold: unfold_for(&project_id),
                side: None,
            };
            labels.push(project_label(s, pj, project, place, say));
        }
    }
    let group_rank = pp.projects.len();
    if let Some(group) = &pp.more {
        let id = NodeId::More(pp.profile_id.clone());
        links.push(recede(
            link(
                format!("mc-link-more-{}", pp.profile_id),
                pp,
                [(core_key.clone(), pp.center), (id.key(), group.pos)],
                p.text.alpha(0.12),
            ),
            quiet,
        ));
        let say = Say {
            rank: group_rank,
            f: quiet,
            unfold: None,
            side: None,
        };
        let caption = format!("+ {} more", group.ids.len());
        let [node, label] = group_node(s, id, group.pos, caption, placed.more, say);
        nodes.push(node);
        labels.push(label);
    }
    if let Some(group) = &pp.parked {
        let id = NodeId::Parked(pp.profile_id.clone());
        links.push(recede(
            link(
                format!("mc-link-parked-{}", pp.profile_id),
                pp,
                [(core_key.clone(), pp.center), (id.key(), group.pos)],
                p.text.alpha(0.12),
            ),
            quiet,
        ));
        let say = Say {
            rank: group_rank,
            f: quiet,
            unfold: None,
            side: None,
        };
        let caption = format!("Parked · {}", group.ids.len());
        let [node, label] = group_node(s, id, group.pos, caption, placed.parked, say);
        nodes.push(node);
        labels.push(label);
    }
    // The core, over the links' inner ends; past 18 notches it carries the
    // count of settled work. A command lands on it and finished work is
    // drawn into it: it takes each as a short swell (`motion`).
    // A press on the core opens the profile's ledger: where the past lives.
    let ledger = pp.profile_id.clone();
    let core = optics::pearl(centred(pp.center, CORE_D, CORE_D), CORE_D, p.text)
        .key(core_key)
        .radius(CORE_D / 2.)
        .fill(p.text)
        .press_scale(crate::design::motion::press())
        .role("button")
        .label(format!(
            "{}: ledger, {} settled",
            profile.display_name, profile.settled_count
        ))
        .help("Ledger  L")
        .on_press(move |s: &mut State, tx: &mut Tx| super::ledger::open(s, &ledger, tx));
    nodes.push(s.mission.motion.bind(&core_id, core));
    if let Some(count) = pp.notch_count {
        labels.push(
            col()
                .key(format!("mc-settled-{}", pp.profile_id))
                .pin(
                    Some(HALF + pp.center[0] - 50.),
                    Some(HALF + pp.center[1] - 40.),
                    None,
                    None,
                )
                .w(100.)
                .h(40.)
                .origin(0.5, 1.)
                .pb(CORE_D / 2. + 16.)
                .justify_end()
                .screen_box(true)
                .inert()
                .items_center()
                .names(s, 0)
                .child(
                    text(format!("{count} settled"))
                        .font(small_font())
                        .color(p.text_faint),
                ),
        );
    }
    let card = carded.and_then(|id| card::card(s, id, card::position(pp, id)?, &placed.rects));
    let drawn = links
        .into_iter()
        .chain(nodes)
        .chain(labels)
        .chain(card)
        .collect();
    (drawn, placed.name_drop)
}

/// The profile drawn as elements now: the focused one, up close.
fn near_now(s: &State) -> Option<String> {
    let m = &s.mission;
    if m.camera.level >= Level::L2 {
        m.focus.clone()
    } else {
        None
    }
}

/// Whether `profile_id` is drawn as elements: the focused one up close, and
/// one flying back out until the camera lands.
pub(super) fn drawn(s: &State, profile_id: &str) -> bool {
    near_now(s).as_deref() == Some(profile_id) || s.mission.motion.leaving() == Some(profile_id)
}

/// Every node of a profile drawn as an element, with the scale at which it
/// is as large as the painted tier draws it at camera scale `k`.
fn matched(s: &State, profile_id: &str, k: f32) -> Vec<(NodeId, f32)> {
    let Some(pp) = s
        .mission
        .placed
        .profiles
        .iter()
        .find(|pp| pp.profile_id == profile_id)
    else {
        return Vec::new();
    };
    let fit = |far_r: f32, d: f32| (2. * far_r * k / d).clamp(0.15, 1.);
    let mut out = vec![(NodeId::Profile(profile_id.to_string()), fit(CORE_R, CORE_D))];
    for pj in &pp.projects {
        out.push((
            NodeId::Project(pj.project_id.clone()),
            fit(FAR_PROJECT_R, PROJECT_D),
        ));
        for pt in &pj.tasks {
            out.push((NodeId::Task(pt.thread_id.clone()), fit(FAR_TASK_R, TASK_D)));
        }
    }
    out
}

/// The camera was sent somewhere (`refit`). If that changes which profile
/// is drawn as elements, the change is one journey: flying in, the nodes
/// grow from the painted dots' size with the camera and the names follow;
/// flying out, the names fold, the nodes shrink back with the camera and
/// the paint takes over as it lands. `before` is the profile drawn as
/// elements before, at camera scale `k_before`.
pub(super) fn journey(s: &mut State, before: Option<String>, k_before: f32, instant: bool) {
    let after = near_now(s);
    s.mission.motion.near = after.clone();
    if before == after {
        return;
    }
    // A fixture still never moves; nor does a window in the background.
    if instant || !super::ambient(s) {
        s.mission.motion.end_journey();
        return;
    }
    let now = Instant::now();
    match (before, after) {
        (_, Some(to)) => {
            let nodes = matched(s, &to, k_before);
            s.mission.motion.promote(&to, &nodes, now);
        }
        (Some(from), None) => {
            let nodes = matched(s, &from, s.mission.camera.k());
            s.mission.motion.leave(&from, &nodes, now);
        }
        (None, None) => {}
    }
}

/// The profile drawn as elements, as `refit` sees it before it moves the
/// camera: the focused one up close, or (when the focus was just let go)
/// the one the last refit left up close.
pub(super) fn near_before(s: &State) -> (Option<String>, f32) {
    let m = &s.mission;
    let near = if m.camera.level >= Level::L2 {
        m.focus.clone().or_else(|| m.motion.near.clone())
    } else {
        None
    };
    (near, m.camera.k())
}

/// The ids of `profile_id`'s projects on the map.
pub(super) fn project_ids(s: &State, profile_id: &str) -> Vec<String> {
    s.mission
        .placed
        .profiles
        .iter()
        .find(|pp| pp.profile_id == profile_id)
        .map(|pp| pp.projects.iter().map(|pj| pj.project_id.clone()).collect())
        .unwrap_or_default()
}

/// A command was just sent to `profile_id`, whose projects were `before`:
/// it lands on the core as Nova's light arrives, and the new branch
/// unfolds from the core to its slot.
pub(super) fn arrive(s: &mut State, profile_id: &str, before: &[String]) {
    if !super::ambient(s) {
        return;
    }
    let Some(pp) = s
        .mission
        .placed
        .profiles
        .iter()
        .find(|pp| pp.profile_id == profile_id)
    else {
        return;
    };
    let born: Vec<(NodeId, [f32; 2])> = pp
        .projects
        .iter()
        .filter(|pj| !before.contains(&pj.project_id))
        .map(|pj| {
            (
                NodeId::Project(pj.project_id.clone()),
                [pp.center[0] - pj.pos[0], pp.center[1] - pj.pos[1]],
            )
        })
        .collect();
    let core = pp.center;
    s.mission
        .motion
        .arrive(profile_id, core, &born, Instant::now());
}

/// The flares over painted profiles (a command landing, work drawn in), as
/// world-layer children.
pub(super) fn flares(s: &State) -> Vec<El> {
    let ink = optics::ice(&s.palette);
    s.mission
        .motion
        .flares()
        .iter()
        .flat_map(|flare| motion::flare_els(flare, ink))
        .collect()
}
