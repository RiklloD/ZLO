//! Where the focused profile's words go so that none lies on another.
//!
//! Everything is worked out in screen points at the camera's scale (world
//! points times `k`), because names keep their size while their nodes move
//! apart or together with the zoom. Three passes, each against what the
//! one before settled:
//!
//! 1. **Task names** hang beside their nodes on the side the layout gave
//!    them. Where two would share a line they push each other up and down,
//!    a few points each, until every pair is clear.
//! 2. **The "Parked" and "+ n more" captions** take the side of their node
//!    that no link crosses ([`Seat`]).
//! 3. **Project names** pick, of the places round their node, the one that
//!    covers least: never a node, then as little of a name, a caption or a
//!    link as it can ([`Place`]).

use std::collections::HashMap;

use zlo_client::mission::{MapProfile, MapProject, MapProjectState};

use super::layout::{PlacedProfile, PlacedProject, Side};
use super::model::NodeId;
use super::near::{GROUP_D, LABEL_W, PROJECT_D, TASK_D, elapsed, task_line};
use crate::state::State;

/// A rectangle in screen points: `[x0, y0, x1, y1]`.
pub(super) type Rect = [f32; 4];

pub(super) fn overlap(a: Rect, b: Rect) -> f32 {
    let w = (a[2].min(b[2]) - a[0].max(b[0])).max(0.);
    let h = (a[3].min(b[3]) - a[1].max(b[1])).max(0.);
    w * h
}

/// `r` with air round it: names that only just miss still read as touching.
fn padded(r: Rect) -> Rect {
    [r[0] - AIR_X, r[1] - AIR_Y, r[2] + AIR_X, r[3] + AIR_Y]
}

/// Clear room kept between two names, sideways and between their lines.
const AIR_X: f32 = 5.;
const AIR_Y: f32 = 6.;
/// Points a character of a name and of its second line take, a little wide.
const NAME_CH: f32 = 6.9;
const LINE_CH: f32 = 5.7;
/// The height of a name alone, and of a name with its second line.
const ONE_LINE: f32 = 18.;
const TWO_LINES: f32 = 34.;
/// The furthest a task's name moves off its node's line.
const MAX_SHIFT: f32 = 38.;
/// How far a project's name steps out when the place beside its node is taken.
pub(super) const LABEL_STEP: f32 = 18.;
/// The most steps out a name takes.
pub(super) const LABEL_STEPS: usize = 2;

/// A name over a node hides the node; a name over a name is only crowded;
/// a name over a link is a struck-through name.
const NODE_WEIGHT: f32 = 8.;
const NAME_WEIGHT: f32 = 1.;
/// A project's own tasks and their names weigh more for its name than
/// anybody else's: the name reads with its node, not inside its fan.
const OWN_WEIGHT: f32 = 2.5;
/// What one sampled point of a link under a name costs (as an area).
const LINK_COST: f32 = 120.;
/// How much a project's own links weigh under its own name.
const OWN_LINK: f32 = 0.3;
/// Points between two samples along a link.
const LINK_STEP: f32 = 5.;
/// Clear room kept between a task's name and the profile's ring's stroke.
const RING_AIR: f32 = 8.;
/// Clear room kept between a project's name and a neighbouring project's
/// ring: wider, so the name never reads as the neighbour's.
const NAME_AIR: f32 = 20.;
/// The furthest a project's name slides sideways out of that room.
const MAX_SLIDE: f32 = 24.;
/// How far a planning project's dashed ring stands off its node.
pub(super) const PLAN_RING: f32 = 6.;

/// A caption's width: its fixed words (`letters` of them) and a count.
fn caption_w(count: usize, letters: f32) -> f32 {
    (letters + count.to_string().len() as f32) * LINE_CH + 6.
}

/// A label's drawn width, near enough to keep names apart.
fn text_w(words: &str, per_char: f32) -> f32 {
    (words.chars().count() as f32 * per_char).min(LABEL_W)
}

/// The gap between a task's node and its name: wider while the node wears
/// its selection ring.
pub(super) fn task_gap(selected: bool) -> f32 {
    TASK_D / 2. + if selected { 13. } else { 7. }
}

/// Where a project's name sits against its node.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Rise {
    Above,
    Below,
    /// Beside the node, on its own line.
    Level,
}

/// A project's name's place: which way it runs from the node, where it
/// sits, and how far it steps out from the place nearest the node.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Place {
    pub right: bool,
    pub rise: Rise,
    pub out: f32,
    /// How far it starts sideways from its node's centre, to stand clear
    /// of a neighbouring project's ring (above and below the node only).
    pub slide: f32,
}

impl Place {
    /// The room a name of `size` takes here, round the node at scaled
    /// point `c`.
    fn rect(self, c: [f32; 2], size: [f32; 2]) -> Rect {
        let [w, h] = size;
        let gap = PROJECT_D / 2. + 4. + self.out;
        let x = match (self.rise, self.right) {
            (Rise::Level, true) => [c[0] + gap + 2., c[0] + gap + 2. + w],
            (Rise::Level, false) => [c[0] - gap - 2. - w, c[0] - gap - 2.],
            (_, true) => [c[0] + self.slide, c[0] + self.slide + w],
            (_, false) => [c[0] - self.slide - w, c[0] - self.slide],
        };
        let y = match self.rise {
            Rise::Below => [c[1] + gap, c[1] + gap + h],
            Rise::Above => [c[1] - gap - h, c[1] - gap],
            Rise::Level => [c[1] - h / 2., c[1] + h / 2.],
        };
        [x[0], y[0], x[1], y[1]]
    }
}

/// The side of a "Parked" or "+ n more" node its caption sits on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Seat {
    Left,
    Right,
    Below,
}

impl Seat {
    /// The room a caption `w` wide takes here, round the node at `c`.
    fn rect(self, c: [f32; 2], w: f32) -> Rect {
        let gap = GROUP_D / 2. + 6.;
        match self {
            Self::Left => [c[0] - gap - w, c[1] - 9., c[0] - gap, c[1] + 9.],
            Self::Right => [c[0] + gap, c[1] - 9., c[0] + gap + w, c[1] + 9.],
            Self::Below => [c[0] - w / 2., c[1] + 12., c[0] + w / 2., c[1] + 30.],
        }
    }
}

/// Where everything the focused profile says goes.
pub(super) struct Labels {
    /// How far each task's name moves off its node's line (by thread id),
    /// in screen points, down positive.
    pub shifts: HashMap<String, f32>,
    /// Each project's name's place and room, in `pp.projects` order.
    pub projects: Vec<Option<(Place, Rect)>>,
    pub parked: Seat,
    pub more: Seat,
    /// The room of every node and name, for the camera and the hover card.
    pub rects: Vec<Rect>,
}

/// A task's name while it is being placed.
struct TaskName {
    thread_id: String,
    /// The project it belongs to (an index into `pp.projects`).
    owner: usize,
    /// Its node, in scaled points.
    c: [f32; 2],
    side: Side,
    size: [f32; 2],
    gap: f32,
    shift: f32,
}

impl TaskName {
    fn rect(&self) -> Rect {
        let ([w, h], c, gap) = (self.size, self.c, self.gap);
        let y = c[1] + self.shift;
        match self.side {
            Side::Right => [c[0] + gap, y - h / 2., c[0] + gap + w, y + h / 2.],
            Side::Left => [c[0] - gap - w, y - h / 2., c[0] - gap, y + h / 2.],
            Side::Below => [c[0] - w / 2., y + gap, c[0] + w / 2., y + gap + h],
            Side::Above => [c[0] - w / 2., y - gap - h, c[0] + w / 2., y - gap],
        }
    }

    /// Move by `dy`, as far as its side and the limit allow: a name above
    /// its node never comes down onto it, nor one below it up.
    fn push(&mut self, dy: f32) {
        let (lo, hi) = match self.side {
            Side::Above => (-MAX_SHIFT, 0.),
            Side::Below => (0., MAX_SHIFT),
            Side::Right | Side::Left => (-MAX_SHIFT, MAX_SHIFT),
        };
        self.shift = (self.shift + dy).clamp(lo, hi);
    }
}

/// A node's room, with the project it belongs to (for a task's node).
struct NodeRoom {
    rect: Rect,
    owner: Option<usize>,
    /// The task whose node it is: its own name sits beside it already.
    thread: Option<String>,
}

/// A drawn link, and the project it belongs to.
struct Link {
    ends: [[f32; 2]; 2],
    owner: Option<usize>,
}

fn round(c: [f32; 2], r: f32) -> Rect {
    [c[0] - r, c[1] - r, c[0] + r, c[1] + r]
}

/// How much of the links runs under `rect`, in samples a few points apart.
/// The links of project `own` count for less: they leave its node in every
/// direction, and its name has to start somewhere among them.
fn crossed(rect: Rect, links: &[Link], own: Option<usize>) -> f32 {
    let mut cost = 0.;
    for Link {
        ends: [a, b],
        owner,
    } in links
    {
        let mut hits = 0;
        let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
        let steps = ((dx * dx + dy * dy).sqrt() / LINK_STEP).ceil().max(1.) as usize;
        for i in 1..steps {
            let t = i as f32 / steps as f32;
            let (x, y) = (a[0] + dx * t, a[1] + dy * t);
            if x > rect[0] && x < rect[2] && y > rect[1] && y < rect[3] {
                hits += 1;
            }
        }
        let weight = if own.is_some() && *owner == own {
            OWN_LINK
        } else {
            1.
        };
        cost += hits as f32 * weight;
    }
    cost
}

/// Push task names that share a line apart, and off any node that is not
/// their own, until every pair is clear or the limit is reached.
fn spread(names: &mut [TaskName], nodes: &[NodeRoom]) {
    for _ in 0..32 {
        let mut moved = false;
        for i in 0..names.len() {
            for j in i + 1..names.len() {
                let (a, b) = (padded(names[i].rect()), names[j].rect());
                if overlap(a, b) <= 0. {
                    continue;
                }
                let by = (a[3].min(b[3]) - a[1].max(b[1])) / 2. + 0.5;
                // The one whose words are higher goes up.
                let mid = |r: Rect| r[1] + r[3];
                let i_up = (mid(a), names[i].c[1], i) <= (mid(padded(b)), names[j].c[1], j);
                let (up, down) = if i_up { (i, j) } else { (j, i) };
                names[up].push(-by);
                names[down].push(by);
                moved = true;
            }
        }
        for name in names.iter_mut() {
            let rect = name.rect();
            for node in nodes {
                if node.thread.as_deref() == Some(name.thread_id.as_str())
                    || overlap(rect, node.rect) <= 0.
                {
                    continue;
                }
                let mid = (node.rect[1] + node.rect[3]) / 2.;
                let by = rect[3].min(node.rect[3]) - rect[1].max(node.rect[1]) + 1.;
                name.push(if (rect[1] + rect[3]) / 2. < mid {
                    -by
                } else {
                    by
                });
                moved = true;
            }
        }
        if !moved {
            break;
        }
    }
}

/// Whether the circle of radius `r` round `c` runs through `rect`.
pub(super) fn struck(rect: Rect, c: [f32; 2], r: f32) -> bool {
    let near = [
        c[0].clamp(rect[0], rect[2]) - c[0],
        c[1].clamp(rect[1], rect[3]) - c[1],
    ];
    let far = [
        (rect[0] - c[0]).abs().max((rect[2] - c[0]).abs()),
        (rect[1] - c[1]).abs().max((rect[3] - c[1]).abs()),
    ];
    near[0].hypot(near[1]) < r && far[0].hypot(far[1]) > r
}

/// Move a task name the profile's ring runs through off the stroke, by the
/// least that clears it without landing on another name or a node. A name
/// with nowhere to go stays where it was.
fn off_ring(names: &mut [TaskName], nodes: &[NodeRoom], core: [f32; 2], r: f32) {
    let air = |b: Rect| [b[0], b[1] - RING_AIR, b[2], b[3] + RING_AIR];
    for i in 0..names.len() {
        if !struck(air(names[i].rect()), core, r) {
            continue;
        }
        let was = names[i].shift;
        let clear = |names: &[TaskName]| {
            let rect = names[i].rect();
            !struck(air(rect), core, r)
                && names
                    .iter()
                    .enumerate()
                    .all(|(j, other)| j == i || overlap(padded(rect), other.rect()) <= 0.)
                && nodes.iter().all(|node| {
                    node.thread.as_deref() == Some(names[i].thread_id.as_str())
                        || overlap(rect, node.rect) <= 0.
                })
        };
        let found = (1..=MAX_SHIFT as i32).flat_map(|d| [-d, d]).any(|d| {
            names[i].shift = was;
            names[i].push(d as f32);
            clear(names)
        });
        if !found {
            names[i].shift = was;
        }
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
            all.push(Place {
                right,
                rise,
                out,
                slide: 0.,
            });
        }
        // Level with the node there is one line only, and no stepping out.
        if step == 0 {
            for right in [!away, away] {
                all.push(Place {
                    right,
                    rise: Rise::Level,
                    out,
                    slide: 0.,
                });
            }
        }
    }
    all
}

/// A project's second line (what its lead is doing, where it runs) and the
/// room its name and that line take, in screen points.
pub(super) fn project_words(s: &State, project: &MapProject) -> (Option<String>, [f32; 2]) {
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
        text_w(&project.title, NAME_CH + 0.3)
            .max(line.as_deref().map_or(0., |l| text_w(l, LINE_CH)))
            + 6.,
        if line.is_some() { TWO_LINES } else { ONE_LINE },
    ];
    (line, size)
}

/// Place every word of the focused profile at scale `k`.
pub(super) fn layout(s: &State, pp: &PlacedProfile, profile: &MapProfile, k: f32) -> Labels {
    let at = |q: [f32; 2]| [q[0] * k, q[1] * k];
    let core = at(pp.center);
    let mut nodes = vec![NodeRoom {
        rect: round(core, 14. * k + 8.),
        owner: None,
        thread: None,
    }];
    let mut links: Vec<Link> = Vec::new();
    let link = |a, b, owner| Link {
        ends: [a, b],
        owner,
    };
    for group in pp.parked.iter().chain(&pp.more) {
        let c = at(group.pos);
        nodes.push(NodeRoom {
            rect: round(c, GROUP_D / 2. + 2.),
            owner: None,
            thread: None,
        });
        links.push(link(core, c, None));
    }
    let mut names: Vec<TaskName> = Vec::new();
    // Each project's ring with air round it: a neighbour's name stays out.
    let mut halos: Vec<Rect> = Vec::new();
    for (n, pj) in pp.projects.iter().enumerate() {
        let c = at(pj.pos);
        let planning = profile
            .projects
            .get(pj.index)
            .is_some_and(|project| project.state == MapProjectState::Planning);
        let ring = PROJECT_D / 2. + if planning { PLAN_RING } else { 0. };
        halos.push(round(c, ring + NAME_AIR));
        nodes.push(NodeRoom {
            rect: round(c, PROJECT_D / 2. + 3.),
            owner: None,
            thread: None,
        });
        links.push(link(core, c, Some(n)));
        let Some(project) = profile.projects.get(pj.index) else {
            continue;
        };
        for pt in &pj.tasks {
            let Some(task) = project.tasks.get(pt.index) else {
                continue;
            };
            let tc = at(pt.pos);
            links.push(link(c, tc, Some(n)));
            nodes.push(NodeRoom {
                rect: round(tc, TASK_D / 2. + 3.),
                owner: Some(n),
                thread: Some(pt.thread_id.clone()),
            });
            let line = task_line(s, task, &s.palette);
            let h = if line.is_some() { TWO_LINES } else { ONE_LINE };
            let line = line.map_or(0., |(l, _)| text_w(&l, LINE_CH));
            // Reserve clearance for the satellite arc and overflow count.
            let dots = if pt.sub_dots > 0 {
                6. + 7. * pt.sub_dots as f32 + if pt.sub_more > 0 { 22. } else { 0. }
            } else {
                0.
            };
            let w = ((text_w(&task.title, NAME_CH) + dots).max(line) + 6.).min(LABEL_W);
            let selected = s.mission.selected.as_ref() == Some(&NodeId::Task(pt.thread_id.clone()));
            names.push(TaskName {
                thread_id: pt.thread_id.clone(),
                owner: n,
                c: tc,
                side: pt.side,
                size: [w, h],
                gap: task_gap(selected),
                shift: 0.,
            });
        }
        if let Some(fold) = &pj.folded {
            let fc = at(fold.pos);
            links.push(link(c, fc, Some(n)));
        }
    }

    // 1. Task names clear of each other and of every node.
    spread(&mut names, &nodes);
    off_ring(&mut names, &nodes, core, pp.radius * k);
    let task_rects: Vec<(Rect, usize)> = names.iter().map(|t| (t.rect(), t.owner)).collect();

    let mut rects: Vec<Rect> = nodes.iter().map(|b| b.rect).collect();
    rects.extend(task_rects.iter().map(|(rect, _)| *rect));

    // 2. The captions, on the side no link crosses.
    let node_count = nodes.len();
    let mut seat = |pos: Option<[f32; 2]>, w: f32, order: [Seat; 3]| {
        let Some(c) = pos.map(at) else {
            return order[0];
        };
        let best = order
            .into_iter()
            .enumerate()
            .map(|(rank, seat)| {
                let rect = seat.rect(c, w);
                let probe = padded(rect);
                // The nodes come first in `rects`: covering one costs most.
                let on: f32 = rects
                    .iter()
                    .enumerate()
                    .map(|(i, b)| {
                        let weight = if i < node_count {
                            NODE_WEIGHT
                        } else {
                            NAME_WEIGHT
                        };
                        overlap(probe, *b) * weight
                    })
                    .sum();
                let cost = on + crossed(probe, &links, None) * LINK_COST + rank as f32 * 2.;
                (seat, rect, cost)
            })
            .min_by(|a, b| a.2.total_cmp(&b.2));
        match best {
            Some((seat, rect, _)) => {
                rects.push(rect);
                seat
            }
            None => order[0],
        }
    };
    let parked = seat(
        pp.parked.as_ref().map(|g| g.pos),
        caption_w(pp.parked.as_ref().map_or(0, |g| g.ids.len()), 9.),
        [Seat::Left, Seat::Right, Seat::Below],
    );
    let more = seat(
        pp.more.as_ref().map(|g| g.pos),
        caption_w(pp.more.as_ref().map_or(0, |g| g.ids.len()), 7.),
        [Seat::Below, Seat::Right, Seat::Left],
    );

    let captions: Vec<Rect> = rects[node_count + task_rects.len()..].to_vec();

    // 3. Project names, each where it covers least. Placed in turn and then
    // once more against where the others ended up, so an early name gives
    // way when a later one had nowhere else to go.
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
            let c = at(pj.pos);
            let cost = |rect: Rect| {
                let probe = padded(rect);
                let own = |owner: Option<usize>| if owner == Some(n) { OWN_WEIGHT } else { 1. };
                let on_nodes: f32 = nodes
                    .iter()
                    .map(|b| overlap(rect, b.rect) * NODE_WEIGHT * own(b.owner))
                    .sum();
                let on_tasks: f32 = task_rects
                    .iter()
                    .map(|(b, owner)| overlap(probe, *b) * NAME_WEIGHT * own(Some(*owner)))
                    .sum();
                let on_names: f32 = chosen
                    .iter()
                    .enumerate()
                    .filter(|(m, _)| *m != n)
                    .filter_map(|(_, other)| other.as_ref())
                    .map(|(_, other)| overlap(probe, *other) * NAME_WEIGHT * 2.)
                    .sum();
                let on_captions: f32 = captions
                    .iter()
                    .map(|b| overlap(probe, *b) * NAME_WEIGHT * 2.)
                    .sum();
                let on_rings: f32 = halos
                    .iter()
                    .enumerate()
                    .filter(|(m, _)| *m != n)
                    .map(|(_, halo)| overlap(rect, *halo) * NODE_WEIGHT)
                    .sum();
                on_nodes
                    + on_rings
                    + on_tasks
                    + on_names
                    + on_captions
                    + crossed(probe, &links, Some(n)) * LINK_COST
            };
            let best = places(pp, pj)
                .into_iter()
                .enumerate()
                .map(|(rank, mut place)| {
                    let mut rect = place.rect(c, size);
                    // Beside a neighbour's ring the name starts a little
                    // further along, out of the ring's room.
                    if place.rise != Rise::Level {
                        let slide = halos
                            .iter()
                            .enumerate()
                            .filter(|(m, halo)| *m != n && overlap(rect, **halo) > 0.)
                            .map(|(_, halo)| {
                                if place.right {
                                    halo[2] - rect[0]
                                } else {
                                    rect[2] - halo[0]
                                }
                            })
                            .fold(0., f32::max);
                        if slide <= MAX_SLIDE {
                            place.slide = slide;
                            rect = place.rect(c, size);
                        }
                    }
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

    rects.extend(chosen.iter().flatten().map(|(_, rect)| *rect));

    Labels {
        shifts: names.into_iter().map(|t| (t.thread_id, t.shift)).collect(),
        projects: chosen,
        parked,
        more,
        rects,
    }
}

/// Everything the focused profile draws at scale `k`, names included, as
/// one rectangle in scaled points (world points times `k`). The camera
/// frames this beside a sheet, where a name must not run under a panel.
pub(super) fn extent(s: &State, pp: &PlacedProfile, profile: &MapProfile, k: f32) -> Rect {
    let placed = layout(s, pp, profile, k);
    let (cx, cy, r) = (pp.center[0] * k, pp.center[1] * k, pp.radius * k);
    placed
        .rects
        .iter()
        .fold([cx - r, cy - r, cx + r, cy + r], |e, b| {
            [
                e[0].min(b[0]),
                e[1].min(b[1]),
                e[2].max(b[2]),
                e[3].max(b[3]),
            ]
        })
}
