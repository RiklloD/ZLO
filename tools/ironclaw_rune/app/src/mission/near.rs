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

use rune::{Align, Color, El, LineCap, PointerPress, PopupItem, PopupMenu, TextStyle, Tx};
use rune::{col, el, row, text};
use zlo_client::mission::{MapProfile, MapProject, MapProjectState, MapTask, MapTaskState};

use super::camera::HALF;
use super::card;
use super::far::BOX;
use super::layout::{PlacedProfile, PlacedProject, PlacedTask, Side};
use super::model::NodeId;
use crate::design::Palette;
use crate::state::State;

/// Screen sizes of the nodes.
const PROJECT_D: f32 = 22.;
const TASK_D: f32 = 14.;
const GROUP_D: f32 = 16.;
const CORE_D: f32 = 14.;
/// A label block's width and a task label's height.
const LABEL_W: f32 = 230.;
const TASK_LABEL_H: f32 = 36.;

fn label_font(weight: f32) -> TextStyle {
    TextStyle::new(12.5, weight)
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
/// layout puts them.
fn link(key: String, pp: &PlacedProfile, ends: [(String, [f32; 2]); 2], ink: Color) -> El {
    let corner = [pp.center[0] - BOX / 2., pp.center[1] - BOX / 2.];
    let [(a_key, a), (b_key, b)] = ends;
    let rest = [a, b].map(|p| [p[0] - corner[0], p[1] - corner[1]]);
    el().key(key)
        .pin(Some(HALF + corner[0]), Some(HALF + corner[1]), None, None)
        .size(BOX, BOX)
        .inert()
        .shape_between([a_key, b_key], move |frames, shape| {
            let [from, to] = frames
                .map(|f| f.map(|[x, y, w, h]| [x + w / 2., y + h / 2.]))
                .unwrap_or(rest);
            shape.segment(from, to, 1., LineCap::Butt, ink)
        })
}

/// Hover, press and the context menu shared by every node.
fn interactive(node: El, id: &NodeId, label: String) -> El {
    let (hover, press, menu) = (id.clone(), id.clone(), id.clone());
    node.role("button")
        .label(label)
        .on_hover_change(move |s: &mut State, inside, _: &mut Tx| {
            if inside {
                s.mission.hover = Some(hover.clone());
            } else if s.mission.hover.as_ref() == Some(&hover) {
                s.mission.hover = None;
            }
        })
        .on_press(move |s: &mut State, tx: &mut Tx| super::open_node(s, &press, tx))
        .on_secondary_press(move |s: &mut State, at: PointerPress, tx: &mut Tx| {
            context_menu(s, &menu, at, tx)
        })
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

fn project_node(s: &State, pj: &PlacedProject, project: &MapProject) -> El {
    let p = &s.palette;
    let id = NodeId::Project(pj.project_id.clone());
    let selected = s.mission.selected.as_ref() == Some(&id);
    let dim = project.state == MapProjectState::CompleteRead;
    let ink = match project.state {
        MapProjectState::CompleteRead | MapProjectState::Parked => p.text.alpha(0.3),
        MapProjectState::Planning => p.text.alpha(0.45),
        MapProjectState::Open => p.text.alpha(0.75),
        MapProjectState::CompleteUnread => p.text,
    };
    let done = matches!(
        project.state,
        MapProjectState::CompleteUnread | MapProjectState::CompleteRead
    );
    let mut node = centred(pj.pos, PROJECT_D, PROJECT_D)
        .key(id.key())
        .radius(PROJECT_D / 2.)
        .fill(p.bg)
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
        node = node.outline(1., 3., p.text);
    } else if project.heat.is_some() {
        node = node.outline(1., 4., p.warning.alpha(0.65));
    }
    let node = interactive(node, &id, format!("Project {}", project.title));
    let node = if super::model::unreachable(&project.runs_on) {
        node.opacity(0.4)
    } else if dim {
        node.opacity(0.85)
    } else {
        node
    };
    match s.mission.motion.node(&id) {
        Some(live) => live.bind(node),
        None => node,
    }
}

fn task_node(s: &State, pt: &PlacedTask, task: &MapTask) -> El {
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
                .border(1.5, p.text.alpha(0.85))
                .child(el().size(d, d).radius(d / 2.).fill(p.text))
        }
        MapTaskState::NeedsYou => node.fill(p.warning).border(1.5, p.warning),
        MapTaskState::NewResult => node.fill(p.text).border(1.5, p.text),
        MapTaskState::Done => node
            .fill(p.text.alpha(0.34))
            .border(1.5, Color::TRANSPARENT),
        MapTaskState::Broken => node.fill(p.bg).border(1.5, p.warning.alpha(0.8)),
        MapTaskState::Queued | MapTaskState::Limited => {
            node.fill(p.bg).border(1.5, p.text.alpha(0.38))
        }
    };
    if selected {
        node = node.outline(1.25, 5., p.text);
    } else if task.state == MapTaskState::NewResult {
        node = node.outline(1., 3., p.text);
    } else if task.heat.is_some() {
        node = node.outline(1., 4., p.warning.alpha(0.65));
    }
    let node = interactive(
        node,
        &id,
        format!("Task {}, {}", task.title, task_state_label(task.state)),
    );
    let node = if super::model::unreachable(&task.runs_on) {
        node.opacity(0.4)
    } else {
        node
    };
    match s.mission.motion.node(&id) {
        Some(live) => live.bind(node),
        None => node,
    }
}

/// The second line under a task's name: what it is doing, asking or found.
fn task_line(s: &State, task: &MapTask, p: &Palette) -> Option<(String, Color)> {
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

/// A task's name, its line, and its live subagents, beside its node.
fn task_label(s: &State, pt: &PlacedTask, task: &MapTask) -> El {
    let p = &s.palette;
    let (weight, ink) = match task.state {
        MapTaskState::NeedsYou => (600., p.warning),
        MapTaskState::NewResult => (600., p.text),
        MapTaskState::Working => (500., p.text),
        MapTaskState::Queued | MapTaskState::Limited | MapTaskState::Broken => (400., p.text_muted),
        MapTaskState::Done => (400., p.text_faint),
    };
    let align = match pt.side {
        Side::Right => Align::Start,
        Side::Left => Align::End,
        Side::Above | Side::Below => Align::Center,
    };
    let mut name = row().gap(6.).center_y().child(
        text(task.title.clone())
            .font(label_font(weight))
            .color(ink)
            .truncate(),
    );
    if pt.sub_dots > 0 {
        let mut dots = row()
            .key(format!("mc-subs-{}", pt.thread_id))
            .gap(3.)
            .center_y()
            .children((0..pt.sub_dots).map(|_| el().size(4., 4.).radius(2.).fill(p.text_muted)));
        if pt.sub_more > 0 {
            dots = dots.child(
                text(format!("+{}", pt.sub_more))
                    .font(small_font())
                    .color(p.text_faint),
            );
        }
        name = name.child(dots);
    }
    let mut block = col()
        .key(format!("mc-tl-{}", pt.thread_id))
        .w(LABEL_W)
        .h(TASK_LABEL_H)
        .justify_center()
        .screen_box(true)
        .inert();
    let gap = TASK_D / 2. + 7.;
    let (x, y) = (HALF + pt.pos[0], HALF + pt.pos[1]);
    let w = match pt.side {
        Side::Right => side_room(s, pt.pos[0], true),
        Side::Left => side_room(s, pt.pos[0], false),
        Side::Above | Side::Below => LABEL_W,
    };
    let h = TASK_LABEL_H;
    block = block.w(w);
    block = match pt.side {
        Side::Right => block
            .pin(Some(x), Some(y - h / 2.), None, None)
            .origin(0., 0.5)
            .pl(gap)
            .items_start(),
        Side::Left => block
            .pin(Some(x - w), Some(y - h / 2.), None, None)
            .origin(1., 0.5)
            .pr(gap)
            .items_end(),
        Side::Below => block
            .pin(Some(x - w / 2.), Some(y), None, None)
            .origin(0.5, 0.)
            .h(h + gap)
            .pt(gap)
            .items_center(),
        Side::Above => block
            .pin(Some(x - w / 2.), Some(y - h - gap), None, None)
            .origin(0.5, 1.)
            .h(h + gap)
            .pb(gap)
            .items_center(),
    };
    block = block.child(name);
    if let Some((line, ink)) = task_line(s, task, p) {
        block = block.child(
            text(line)
                .font(small_font())
                .color(ink)
                .align(align)
                .truncate(),
        );
    }
    block
}

/// A rectangle in screen points round a project's node: `[x0, y0, x1, y1]`.
type Rect = [f32; 4];

fn overlap(a: Rect, b: Rect) -> f32 {
    let w = (a[2].min(b[2]) - a[0].max(b[0])).max(0.);
    let h = (a[3].min(b[3]) - a[1].max(b[1])).max(0.);
    w * h
}

/// Points a character of a name and of its second line take, a little wide.
const NAME_CH: f32 = 6.8;
const LINE_CH: f32 = 5.6;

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

/// A label's drawn width, near enough to keep names apart.
fn text_w(words: &str, per_char: f32) -> f32 {
    (words.chars().count() as f32 * per_char).min(LABEL_W)
}

/// Something a project's name must stay clear of, and how much it matters:
/// a name over a node hides the node, a name over a name is only crowded.
#[derive(Clone, Copy)]
struct Block {
    rect: Rect,
    weight: f32,
}

const NODE_WEIGHT: f32 = 8.;
const NAME_WEIGHT: f32 = 1.;
/// A project's own tasks and their names weigh more for its name than
/// anybody else's: the name reads with its node, not inside its fan.
const OWN_WEIGHT: f32 = 2.5;

/// Everything a project's name must stay clear of, in screen points at
/// scale `k`: the core and its notches, every project node, the Parked and
/// "+ n more" nodes with their captions, and every task with its name.
/// Each comes with the index of the project it belongs to, if any.
fn obstacles(
    s: &State,
    pp: &PlacedProfile,
    profile: &MapProfile,
    k: f32,
) -> Vec<(Block, Option<usize>)> {
    let at = |q: [f32; 2]| [q[0] * k, q[1] * k];
    let round = |c: [f32; 2], r: f32| [c[0] - r, c[1] - r, c[0] + r, c[1] + r];
    let node = |rect| Block {
        rect,
        weight: NODE_WEIGHT,
    };
    let name = |rect| Block {
        rect,
        weight: NAME_WEIGHT,
    };
    let mut out = vec![(node(round(at(pp.center), 14. * k + 8.)), None)];
    if let Some(group) = &pp.parked {
        let c = at(group.pos);
        out.push((node(round(c, GROUP_D / 2. + 2.)), None));
        out.push((name([c[0] - 100., c[1] - 12., c[0] - 8., c[1] + 12.]), None));
    }
    if let Some(group) = &pp.more {
        let c = at(group.pos);
        out.push((node(round(c, GROUP_D / 2. + 2.)), None));
        out.push((name([c[0] - 45., c[1] + 8., c[0] + 45., c[1] + 30.]), None));
    }
    for (n, pj) in pp.projects.iter().enumerate() {
        out.push((node(round(at(pj.pos), PROJECT_D / 2. + 3.)), None));
        let Some(project) = profile.projects.get(pj.index) else {
            continue;
        };
        for pt in &pj.tasks {
            let Some(task) = project.tasks.get(pt.index) else {
                continue;
            };
            let c = at(pt.pos);
            out.push((node(round(c, TASK_D / 2. + 3.)), Some(n)));
            let line = task_line(s, task, &s.palette);
            let two = line.is_some();
            let line = line.map_or(0., |(l, _)| text_w(&l, LINE_CH));
            let w = text_w(&task.title, NAME_CH).max(line) + 6.;
            let gap = TASK_D / 2. + 7.;
            let half = if two { 18. } else { 10. };
            out.push((
                name(match pt.side {
                    Side::Right => [c[0] + gap, c[1] - half, c[0] + gap + w, c[1] + half],
                    Side::Left => [c[0] - gap - w, c[1] - half, c[0] - gap, c[1] + half],
                    Side::Below => [c[0] - w / 2., c[1] + gap, c[0] + w / 2., c[1] + gap + 36.],
                    Side::Above => [c[0] - w / 2., c[1] - gap - 36., c[0] + w / 2., c[1] - gap],
                }),
                Some(n),
            ));
        }
    }
    out
}

/// Where a project's name sits against its node.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Rise {
    Above,
    Below,
    /// Beside the node, on its own line.
    Level,
}

/// A project's name's place: which way it runs from the node, where it
/// sits, and how far it steps out from the place nearest the node.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Place {
    right: bool,
    rise: Rise,
    out: f32,
}

/// How far a project's name steps out when the place beside its node is taken.
const LABEL_STEP: f32 = 18.;
/// The most steps out a name takes.
const LABEL_STEPS: usize = 2;

impl Place {
    /// The room a name of `size` takes here, round the node at scaled
    /// point `c`.
    fn rect(self, c: [f32; 2], size: [f32; 2]) -> Rect {
        let [w, h] = size;
        let gap = PROJECT_D / 2. + 4. + self.out;
        let x = match (self.rise, self.right) {
            (Rise::Level, true) => [c[0] + gap + 2., c[0] + gap + 2. + w],
            (Rise::Level, false) => [c[0] - gap - 2. - w, c[0] - gap - 2.],
            (_, true) => [c[0], c[0] + w],
            (_, false) => [c[0] - w, c[0]],
        };
        let y = match self.rise {
            Rise::Below => [c[1] + gap, c[1] + gap + h],
            Rise::Above => [c[1] - gap - h, c[1] - gap],
            Rise::Level => [c[1] - h / 2., c[1] + h / 2.],
        };
        [x[0], y[0], x[1], y[1]]
    }
}

/// The places a project's name may take, best first: above or below its
/// node, facing the core vertically and running away from it (where a fan
/// of tasks leaves most room), then the other corners, then level with the
/// node; each again one and two lines further out.
fn places(pp: &PlacedProfile, pj: &PlacedProject) -> Vec<Place> {
    let toward = if pj.pos[1] < pp.center[1] {
        Rise::Below
    } else {
        Rise::Above
    };
    let off = if toward == Rise::Below {
        Rise::Above
    } else {
        Rise::Below
    };
    let away = pj.pos[0] >= pp.center[0];
    let mut all = Vec::new();
    for step in 0..=LABEL_STEPS {
        let out = step as f32 * LABEL_STEP;
        for (right, rise) in [(away, toward), (away, off), (!away, off), (!away, toward)] {
            all.push(Place { right, rise, out });
        }
        // Level with the node there is one line only, and no stepping out.
        if step == 0 {
            all.push(Place {
                right: !away,
                rise: Rise::Level,
                out,
            });
            all.push(Place {
                right: away,
                rise: Rise::Level,
                out,
            });
        }
    }
    all
}

/// Where every project's name goes, in `pp.projects` order, with the room
/// each takes at scale `k`. A name takes the place that covers least:
/// never a node if any place avoids it, then as little of other names as
/// it can, and on a tie the place nearest its node. Names are placed in
/// turn and then each once more against where the others ended up, so an
/// early name gives way when a later one had nowhere else to go.
fn label_places(
    s: &State,
    pp: &PlacedProfile,
    profile: &MapProfile,
    k: f32,
) -> (Vec<Option<(Place, Rect)>>, Vec<Rect>) {
    let fixed = obstacles(s, pp, profile, k);
    let sizes: Vec<Option<[f32; 2]>> = pp
        .projects
        .iter()
        .map(|pj| {
            profile
                .projects
                .get(pj.index)
                .map(|project| project_words(s, project).1)
        })
        .collect();
    let mut chosen: Vec<Option<(Place, Rect)>> = vec![None; pp.projects.len()];
    for _pass in 0..3 {
        let before = chosen.clone();
        for (n, pj) in pp.projects.iter().enumerate() {
            let Some(size) = sizes[n] else { continue };
            let c = [pj.pos[0] * k, pj.pos[1] * k];
            let cost = |rect: Rect| {
                let on_fixed: f32 = fixed
                    .iter()
                    .map(|(b, owner)| {
                        let own = if *owner == Some(n) { OWN_WEIGHT } else { 1. };
                        overlap(rect, b.rect) * b.weight * own
                    })
                    .sum();
                let on_names: f32 = chosen
                    .iter()
                    .enumerate()
                    .filter(|(m, _)| *m != n)
                    .filter_map(|(_, other)| other.as_ref())
                    .map(|(_, other)| overlap(rect, *other) * NAME_WEIGHT * 2.)
                    .sum();
                on_fixed + on_names
            };
            let best = places(pp, pj)
                .into_iter()
                .enumerate()
                .map(|(rank, place)| {
                    let rect = place.rect(c, size);
                    // A touch for every place passed over: on a tie, and
                    // on a near tie, the name stays by its node.
                    (place, rect, cost(rect) + rank as f32 * 2.)
                })
                // The first of the least: `min_by` keeps the earliest.
                .min_by(|a, b| a.2.total_cmp(&b.2));
            chosen[n] = best.map(|(place, rect, _)| (place, rect));
        }
        if chosen == before {
            break;
        }
    }
    let mut rects: Vec<Rect> = fixed.iter().map(|(b, _)| b.rect).collect();
    rects.extend(chosen.iter().flatten().map(|(_, rect)| *rect));
    (chosen, rects)
}

/// A project's name, beside its node where it touches nothing: not the
/// core or its notches, not a neighbouring project, not a task or its name
/// ([`label_places`]). It starts at the node and runs away from it.
fn project_label(s: &State, pj: &PlacedProject, project: &MapProject, place: Place) -> El {
    let p = &s.palette;
    let (line, _) = project_words(s, project);
    let ink = match project.state {
        MapProjectState::CompleteRead | MapProjectState::Parked => p.text_faint,
        _ => p.text,
    };
    let h = 40. + LABEL_STEP * LABEL_STEPS as f32;
    let gap = PROJECT_D / 2. + 4. + place.out;
    let (x, y) = (HALF + pj.pos[0], HALF + pj.pos[1]);
    let w = side_room(s, pj.pos[0], place.right);
    let mut block = col()
        .key(format!("mc-pl-{}", pj.project_id))
        .w(w)
        .h(h)
        .screen_box(true)
        .inert();
    block = match (place.right, place.rise) {
        (true, Rise::Below) => block
            .pin(Some(x), Some(y), None, None)
            .origin(0., 0.)
            .pt(gap)
            .items_start()
            .justify_start(),
        (true, Rise::Above) => block
            .pin(Some(x), Some(y - h), None, None)
            .origin(0., 1.)
            .pb(gap)
            .items_start()
            .justify_end(),
        (false, Rise::Below) => block
            .pin(Some(x - w), Some(y), None, None)
            .origin(1., 0.)
            .pt(gap)
            .items_end()
            .justify_start(),
        (false, Rise::Above) => block
            .pin(Some(x - w), Some(y - h), None, None)
            .origin(1., 1.)
            .pb(gap)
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
    block = block.child(
        text(project.title.clone())
            .font(label_font(600.))
            .color(ink)
            .truncate(),
    );
    if let Some(line) = line {
        block = block.child(text(line).font(small_font()).color(p.text_muted).truncate());
    }
    block
}

/// A project's second line (what its lead is doing, where it runs) and the
/// room its name and that line take, in screen points.
fn project_words(s: &State, project: &MapProject) -> (Option<String>, [f32; 2]) {
    // A project with no tasks says what its lead is doing; work on a linked
    // computer says where.
    let on = project
        .runs_on
        .as_ref()
        .map(|env| format!("on {}", env.label));
    let doing = match (&project.live_verb, project.tasks.is_empty()) {
        (Some(verb), true) => {
            let time = project
                .working_since
                .map(|since| format!(" · {}", elapsed(since, s.mission.now_ms())));
            Some(format!("{verb}{}", time.unwrap_or_default()))
        }
        _ => None,
    };
    let line = match (doing, on) {
        (Some(doing), Some(on)) => Some(format!("{doing} · {on}")),
        (doing, on) => doing.or(on),
    };
    let size = [
        text_w(&project.title, NAME_CH + 0.2)
            .max(line.as_deref().map_or(0., |l| text_w(l, LINE_CH)))
            + 6.,
        if line.is_some() { 34. } else { 18. },
    ];
    (line, size)
}

/// Everything the focused profile draws at scale `k`, names included, as
/// one rectangle in scaled points (world points times `k`). The camera
/// frames this beside a sheet, where a name must not run under a panel.
pub(super) fn extent(s: &State, pp: &PlacedProfile, profile: &MapProfile, k: f32) -> Rect {
    let (_, rects) = label_places(s, pp, profile, k);
    let (cx, cy, r) = (pp.center[0] * k, pp.center[1] * k, pp.radius * k);
    rects.iter().fold([cx - r, cy - r, cx + r, cy + r], |e, b| {
        [
            e[0].min(b[0]),
            e[1].min(b[1]),
            e[2].max(b[2]),
            e[3].max(b[3]),
        ]
    })
}

/// A small dim node standing for several things, with its caption.
fn group_node(s: &State, id: NodeId, pos: [f32; 2], caption: String, beside: bool) -> [El; 2] {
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
    let node = node.role("button").label(caption.clone()).on_hover_change(
        move |s: &mut State, inside, _: &mut Tx| {
            if inside {
                s.mission.hover = Some(hover.clone());
            } else if s.mission.hover.as_ref() == Some(&hover) {
                s.mission.hover = None;
            }
        },
    );
    // Beside the node when `beside` (the Parked node, which sits between
    // projects), else under it.
    let label = col()
        .key(format!("{}-label", id.key()))
        .w(120.)
        .screen_box(true)
        .inert();
    let label = if beside {
        label
            .pin(
                Some(HALF + pos[0] - 120.),
                Some(HALF + pos[1] - 10.),
                None,
                None,
            )
            .h(20.)
            .origin(1., 0.5)
            .pr(GROUP_D / 2. + 6.)
            .justify_center()
            .items_end()
    } else {
        label
            .pin(Some(HALF + pos[0] - 60.), Some(HALF + pos[1]), None, None)
            .origin(0.5, 0.)
            .pt(GROUP_D / 2. + 4.)
            .items_center()
    }
    .child(text(caption).font(small_font()).color(p.text_faint));
    [node, label]
}

/// The focused profile's nodes, links, labels and card, as flat
/// world-layer siblings: links first, then nodes over them, then text.
pub fn profile(s: &State, pp: &PlacedProfile, profile: &MapProfile) -> Vec<El> {
    let p = &s.palette;
    let core_id = NodeId::Profile(pp.profile_id.clone());
    let core_key = core_id.key();
    let mut links = Vec::new();
    let mut nodes = Vec::new();
    let mut labels = Vec::new();
    let (placed, _) = label_places(s, pp, profile, s.mission.camera.k());

    for (n, pj) in pp.projects.iter().enumerate() {
        let Some(project) = profile.projects.get(pj.index) else {
            continue;
        };
        let project_key = NodeId::Project(pj.project_id.clone()).key();
        links.push(link(
            format!("mc-link-{}", pj.project_id),
            pp,
            [(core_key.clone(), pp.center), (project_key.clone(), pj.pos)],
            p.text.alpha(0.24),
        ));
        for pt in &pj.tasks {
            let Some(task) = project.tasks.get(pt.index) else {
                continue;
            };
            let task_id = NodeId::Task(pt.thread_id.clone());
            let queued = task.state == MapTaskState::Queued;
            links.push(link(
                format!("mc-link-{}", pt.thread_id),
                pp,
                [(project_key.clone(), pj.pos), (task_id.key(), pt.pos)],
                p.text.alpha(if queued { 0.12 } else { 0.2 }),
            ));
            // The report dot that travels this link when the task acts.
            if let Some(live) = s.mission.motion.node(&task_id) {
                let dot = centred(pt.pos, 4., 4.)
                    .key(format!("mc-pulse-{}", pt.thread_id))
                    .radius(2.)
                    .fill(p.text)
                    .inert();
                links.push(live.bind_pulse(dot));
            }
            nodes.push(task_node(s, pt, task));
            labels.push(task_label(s, pt, task));
        }
        if let Some(fold) = &pj.folded {
            let caption = if fold.all_done {
                format!("+ {} done", fold.count)
            } else {
                format!("+ {} more", fold.count)
            };
            let d = TASK_D * 0.7;
            nodes.push(
                centred(fold.pos, d, d)
                    .key(format!("mc-fold-{}", pj.project_id))
                    .radius(d / 2.)
                    .fill(p.text.alpha(0.24))
                    .inert(),
            );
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
                    .child(text(caption).font(small_font()).color(p.text_faint)),
            );
        }
        if project.state == MapProjectState::Planning {
            let d = PROJECT_D + 12.;
            let ring = s.mission.motion.planning_ring(
                format!("mc-plan-{}", pj.project_id),
                d,
                p.text.alpha(0.7),
            );
            nodes.push(
                ring.pin(
                    Some(HALF + pj.pos[0] - d / 2.),
                    Some(HALF + pj.pos[1] - d / 2.),
                    None,
                    None,
                )
                .screen_box(true),
            );
        }
        nodes.push(project_node(s, pj, project));
        if let Some((place, _)) = placed[n] {
            labels.push(project_label(s, pj, project, place));
        }
    }
    if let Some(group) = &pp.more {
        let id = NodeId::More(pp.profile_id.clone());
        links.push(link(
            format!("mc-link-more-{}", pp.profile_id),
            pp,
            [(core_key.clone(), pp.center), (id.key(), group.pos)],
            p.text.alpha(0.12),
        ));
        let [node, label] = group_node(
            s,
            id,
            group.pos,
            format!("+ {} more", group.ids.len()),
            false,
        );
        nodes.push(node);
        labels.push(label);
    }
    if let Some(group) = &pp.parked {
        let id = NodeId::Parked(pp.profile_id.clone());
        links.push(link(
            format!("mc-link-parked-{}", pp.profile_id),
            pp,
            [(core_key.clone(), pp.center), (id.key(), group.pos)],
            p.text.alpha(0.12),
        ));
        let [node, label] = group_node(
            s,
            id,
            group.pos,
            format!("Parked · {}", group.ids.len()),
            true,
        );
        nodes.push(node);
        labels.push(label);
    }
    // The core, over the links' inner ends; past 18 notches it carries the
    // count of settled work.
    // A press on the core opens the profile's ledger: where the past lives.
    let ledger = pp.profile_id.clone();
    nodes.push(
        centred(pp.center, CORE_D, CORE_D)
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
            .on_press(move |s: &mut State, tx: &mut Tx| super::ledger::open(s, &ledger, tx)),
    );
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
                .child(
                    text(format!("{count} settled"))
                        .font(small_font())
                        .color(p.text_faint),
                ),
        );
    }
    // The card is for the pointer; an open node has its sheet.
    let shown = s
        .mission
        .hover
        .as_ref()
        .filter(|id| s.mission.drawer.as_ref() != Some(id));
    let card = shown.and_then(|id| card::card(s, id, card::position(pp, id)?));
    links
        .into_iter()
        .chain(nodes)
        .chain(labels)
        .chain(card)
        .collect()
}
