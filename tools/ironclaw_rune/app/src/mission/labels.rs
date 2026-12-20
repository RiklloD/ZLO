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
//!
//! A hovered task's or project's name unfolds in place into a short
//! explanation ([`Unfold`]): it takes the room those lines need, so the same
//! passes push its neighbours aside. Where it still lies on something
//! ([`Labels::unfolded`] is `None`) the card covers instead.

use std::collections::{HashMap, HashSet};

use rune::Color;
use zlo_client::mission::{MapProfile, MapProject, MapProjectState, MapTask, MapTaskState};

use super::card;
use super::layout::{PlacedProfile, PlacedProject, Side};
use super::model::NodeId;
use super::near::{
    GAUGE_ROOM, GROUP_D, LABEL_W, PROJECT_D, PROJECT_LABEL_W, TASK_D, elapsed, task_line,
};
use super::quiet;
use super::shapes;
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
/// An unfolded name's state line, and each line of what it found or asks.
const STATE_LINE: f32 = 16.;
const DETAIL_LINE: f32 = 17.;
/// The most lines of what it found or asks an unfolded name shows.
pub(super) const DETAIL_LINES: usize = 3;
/// Points a character of the detail (body text) takes.
const DETAIL_CH: f32 = 6.3;
/// The furthest a task's name moves off its node's line.
const MAX_SHIFT: f32 = 38.;
/// Past this far out from its node, a crowded profile's task name is dropped.
const ADRIFT: f32 = 28.;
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
/// Clear room kept between a name and the profile's dial's strokes.
const RING_AIR: f32 = 6.;
/// What a project's name lying across the dial costs: more than covering
/// a node, so it takes any clear place first.
const DIAL_COST: f32 = 20_000.;
/// Points a character of the focused profile's own name takes.
const PROFILE_CH: f32 = 9.;
/// What each point a project's name steps out from its node costs, squared:
/// it stays by its node unless that place lies on something.
const OUT_COST: f32 = 1.5;
/// The furthest a task's name steps out from its node to clear the dial.
const MAX_OUT: f32 = 96.;
/// The steps it takes out.
const OUT_STEP: f32 = 12.;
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
        let gap = PROJECT_D / 2. + GAUGE_ROOM + 2. + self.out;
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

    /// A wide fan can surround its hub on three sides. Offer a seat
    /// on the same line just beyond the last task it would obscure.
    fn past_tasks(mut self, rect: Rect, owner: usize, nodes: &[NodeRoom]) -> Option<(Self, f32)> {
        let shift = nodes
            .iter()
            .filter(|b| b.owner == Some(owner) && b.rect[3] > rect[1] && b.rect[1] < rect[3])
            .map(|b| {
                if self.right {
                    b.rect[2] - rect[0]
                } else {
                    rect[2] - b.rect[0]
                }
            })
            .fold(0., f32::max);
        if shift <= 0. {
            return None;
        }
        let step = shift + AIR_X;
        if self.rise == Rise::Level {
            self.out += step;
        } else {
            self.slide += step;
        }
        Some((self, step))
    }
}

/// The side of a "Parked" or "+ n more" node its caption sits on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Seat {
    Above,
    Left,
    Right,
    Below,
}

impl Seat {
    /// Lift an otherwise boxed-in caption past the adjacent task row.
    pub(super) const LIFT: f32 = 38.;

    /// The room a caption `w` wide takes here, round the node at `c`.
    fn rect(self, c: [f32; 2], w: f32) -> Rect {
        let gap = GROUP_D / 2. + 6.;
        match self {
            Self::Left => [c[0] - gap - w, c[1] - 9., c[0] - gap, c[1] + 9.],
            Self::Right => [c[0] + gap, c[1] - 9., c[0] + gap + w, c[1] + 9.],
            Self::Above => [
                c[0] - w / 2.,
                c[1] - Self::LIFT - ONE_LINE,
                c[0] + w / 2.,
                c[1] - Self::LIFT,
            ],
            Self::Below => [c[0] - w / 2., c[1] + 12., c[0] + w / 2., c[1] + 30.],
        }
    }
}

/// A hovered node's name, unfolded: its state, and one short paragraph of
/// what it found or asks.
pub(super) struct Unfold {
    pub state: String,
    pub ink: Color,
    pub detail: Option<String>,
}

impl Unfold {
    /// How many lines the detail wraps to (at most [`DETAIL_LINES`]).
    pub(super) fn detail_lines(&self) -> usize {
        self.detail.as_deref().map_or(0, |d| {
            let per_line = (LABEL_W - 8.) / DETAIL_CH;
            ((d.chars().count() as f32 / per_line).ceil() as usize).clamp(1, DETAIL_LINES)
        })
    }

    /// The room the unfolded name takes, in screen points.
    pub(super) fn size(&self) -> [f32; 2] {
        [
            LABEL_W,
            ONE_LINE + STATE_LINE + DETAIL_LINE * self.detail_lines() as f32 + 2.,
        ]
    }
}

/// What `id`'s name unfolds into while it is hovered: tasks and projects.
pub(super) fn unfold(s: &State, id: &NodeId) -> Option<Unfold> {
    if !matches!(id, NodeId::Task(_) | NodeId::Project(_)) {
        return None;
    }
    let p = &s.palette;
    let facts = card::inspect(s, id)?;
    let mut state = facts.state;
    let mut detail = facts.body;
    if let NodeId::Task(thread_id) = id
        && let Some(task) = s.mission.store.task(thread_id)
        && let Some((line, _)) = task_line(s, task, p)
    {
        match task.state {
            // What it asks is the detail; the state says so in amber.
            MapTaskState::NeedsYou => {
                if detail.is_none() {
                    detail = Some(line);
                }
            }
            // What it found is the detail already: the state adds only
            // where it ran.
            MapTaskState::NewResult => {
                if let Some(env) = &task.runs_on {
                    state = format!("{state} · on {}", env.label);
                }
            }
            // A line that opens with the state says it once.
            _ if line.starts_with(state.as_str()) => state = line,
            _ => state = format!("{state} · {line}"),
        }
    }
    // A project says how its tasks stand beside its own state.
    if let NodeId::Project(project_id) = id
        && let Some(project) = s.mission.store.project(project_id)
    {
        let count = |want: MapTaskState| project.tasks.iter().filter(|t| t.state == want).count();
        let parts: Vec<String> = [
            (count(MapTaskState::NeedsYou), "need you"),
            (count(MapTaskState::Working), "working"),
            (count(MapTaskState::NewResult), "new"),
            (count(MapTaskState::Done), "done"),
        ]
        .into_iter()
        .filter(|(n, _)| *n > 0)
        .map(|(n, word)| match (n, word) {
            (1, "need you") => "1 needs you".to_string(),
            (n, word) => format!("{n} {word}"),
        })
        .collect();
        if !parts.is_empty() {
            state = format!("{state} · {}", parts.join(" · "));
        }
        if detail.is_none() {
            detail = project.live_verb.clone();
        }
    }
    // Amber is for what needs the person, and nothing else.
    let ink = match facts.state_ink {
        Some(ink) if ink == p.warning => p.warning,
        Some(ink) if ink == super::optics::mint(p) => ink,
        _ => p.text_muted,
    };
    if detail.as_deref().is_some_and(|d| d.trim().is_empty()) {
        detail = None;
    }
    Some(Unfold { state, ink, detail })
}

/// Where everything the focused profile says goes.
pub(super) struct Labels {
    /// How far each task's name moves off its node's line (by thread id),
    /// in screen points, down positive.
    pub shifts: HashMap<String, f32>,
    /// How much further out than its usual gap each task's name starts (by
    /// thread id), to clear the dial.
    pub outs: HashMap<String, f32>,
    /// Each task's name that took another side than the layout gave it, to
    /// clear the dial.
    pub sides: HashMap<String, Side>,
    /// How far the profile's own name steps down under its dial, past the
    /// names that hang there.
    pub name_drop: f32,
    /// Each project's name's place and room, in `pp.projects` order.
    pub projects: Vec<Option<(Place, Rect)>>,
    pub parked: Seat,
    pub more: Seat,
    /// The room of every node and name, for the camera and the hover card.
    pub rects: Vec<Rect>,
    /// The hovered node, when its name unfolded clear of everything else.
    pub unfolded: Option<NodeId>,
    /// The tasks that show no name here (by thread id): at rest in a
    /// crowded profile, or with no room that is not another's ([`quiet`]).
    pub quiet: HashSet<String>,
    /// More tasks than can all be named: a result's line is left to the
    /// pointer too.
    pub crowded: bool,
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
    /// How much further than `gap` it starts from its node: past the
    /// dial's outline when its node sits just inside it.
    out: f32,
    /// How much it matters now ([`quiet::voice`]).
    voice: u8,
    /// Hovered or selected: it is shown whatever it covers.
    held: bool,
}

impl TaskName {
    fn rect(&self) -> Rect {
        let ([w, h], c, gap) = (self.size, self.c, self.gap + self.out);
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

/// `rect` with the air a name keeps from the dial.
fn dial_air(b: Rect) -> Rect {
    [
        b[0] - RING_AIR,
        b[1] - RING_AIR,
        b[2] + RING_AIR,
        b[3] + RING_AIR,
    ]
}

/// Move every task name that lies on something (the dial's strokes,
/// another name or a node) to the nearest place that is clear of all of
/// them: up or down a little, then another side of its node, then further
/// out, away from the core only, past the dial's outline. A name with nowhere to go
/// stays where it was.
fn settle_names(
    names: &mut [TaskName],
    blocks: &[NodeRoom],
    dial: &[[[f32; 2]; 2]],
    core: [f32; 2],
) {
    const NUDGE: [f32; 3] = [0., -8., 8.];
    // The ring the dial's strokes lie in: a name wholly inside or wholly
    // outside it cannot touch them, so most places skip the strokes.
    let reach = |p: [f32; 2]| (p[0] - core[0]).hypot(p[1] - core[1]);
    let (r_in, r_out) = dial.iter().flatten().fold((f32::MAX, 0f32), |(lo, hi), p| {
        (lo.min(reach(*p)), hi.max(reach(*p)))
    });
    // A chord dips inside its ends; the air keeps names off the stroke.
    let (r_in, r_out) = (r_in * 0.96 - RING_AIR - 2., r_out + RING_AIR + 2.);
    let on_dial = |rect: Rect| {
        let near = [
            core[0].clamp(rect[0], rect[2]) - core[0],
            core[1].clamp(rect[1], rect[3]) - core[1],
        ];
        let far = [
            (rect[0] - core[0]).abs().max((rect[2] - core[0]).abs()),
            (rect[1] - core[1]).abs().max((rect[3] - core[1]).abs()),
        ];
        near[0].hypot(near[1]) < r_out
            && far[0].hypot(far[1]) > r_in
            && shapes::strikes(dial, dial_air(rect))
    };
    // Cheapest first: other names and nodes, then the dial's strokes.
    let clear = |rect: Rect, others: &[Rect], blocks: &[Rect]| {
        let padded_rect = padded(rect);
        others.iter().all(|o| overlap(padded_rect, *o) <= 0.)
            && blocks.iter().all(|b| overlap(rect, *b) <= 0.)
            && !on_dial(rect)
    };
    for i in 0..names.len() {
        let others: Vec<Rect> = names
            .iter()
            .enumerate()
            .filter(|(j, _)| *j != i)
            .map(|(_, o)| o.rect())
            .collect();
        let mine: Vec<Rect> = blocks
            .iter()
            .filter(|b| b.thread.as_deref() != Some(names[i].thread_id.as_str()))
            .map(|b| b.rect)
            .collect();
        if clear(names[i].rect(), &others, &mine) {
            continue;
        }
        let (side, shift, out) = (names[i].side, names[i].shift, names[i].out);
        let c = names[i].c;
        let mut tries: Vec<(Side, f32, f32)> = (1..=(MAX_SHIFT / 4.) as i32)
            .flat_map(|d| [-d, d])
            .map(|d| (side, shift + 2. * d as f32, out))
            .collect();
        for other in [Side::Right, Side::Left, Side::Below, Side::Above] {
            if other != side {
                tries.extend(NUDGE.map(|d| (other, d, 0.)));
            }
        }
        // Out, away from the core: sideways first, then up or down.
        let away = [
            if c[0] >= core[0] {
                Side::Right
            } else {
                Side::Left
            },
            if c[1] >= core[1] {
                Side::Below
            } else {
                Side::Above
            },
        ];
        for step in 1..=(MAX_OUT / OUT_STEP) as i32 {
            for x in away {
                tries.extend(NUDGE.map(|d| (x, d, step as f32 * OUT_STEP)));
            }
        }
        let found = tries.iter().any(|(x, d, o)| {
            names[i].side = *x;
            names[i].shift = 0.;
            names[i].out = *o;
            names[i].push(*d);
            clear(names[i].rect(), &others, &mine)
        });
        if !found {
            names[i].side = side;
            names[i].shift = shift;
            names[i].out = out;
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
    let name_w = (project.title.chars().count() as f32 * (NAME_CH + 0.3)).min(PROJECT_LABEL_W);
    let size = [
        name_w.max(line.as_deref().map_or(0., |l| text_w(l, LINE_CH))) + 6.,
        if line.is_some() { TWO_LINES } else { ONE_LINE },
    ];
    (line, size)
}

/// Place every word of the focused profile at scale `k`.
pub(super) fn layout(s: &State, pp: &PlacedProfile, profile: &MapProfile, k: f32) -> Labels {
    place_all(s, pp, profile, k, true)
}

/// [`layout`], with task names left beside their nodes when `settle` is
/// false: a cheap first look for the camera's search for a scale.
fn place_all(s: &State, pp: &PlacedProfile, profile: &MapProfile, k: f32, settle: bool) -> Labels {
    let at = |q: [f32; 2]| [q[0] * k, q[1] * k];
    // The hovered node's name takes the room of its unfolded words.
    let hovered: Option<(NodeId, Unfold)> = s
        .mission
        .hover
        .as_ref()
        .and_then(|id| unfold(s, id).map(|u| (id.clone(), u)));
    let core = at(pp.center);
    let mut nodes = vec![NodeRoom {
        rect: round(core, 14. * k + 8.),
        owner: None,
        thread: None,
    }];
    // The notches of settled work stand off the dial: a name keeps clear
    // of the arc they take, as of a node.
    if let Some(rect) = super::far::notch_room(pp.notches, core, k) {
        nodes.push(NodeRoom {
            rect,
            owner: None,
            thread: None,
        });
    }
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
    // Past what a profile can name, work at rest keeps only its dot.
    let crowded = crowded(pp);
    let mut silent: HashSet<String> = HashSet::new();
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
            rect: round(c, PROJECT_D / 2. + GAUGE_ROOM),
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
            let task_id = NodeId::Task(pt.thread_id.clone());
            let selected = s.mission.selected.as_ref() == Some(&task_id);
            let held = selected || hovered.as_ref().is_some_and(|(id, _)| *id == task_id);
            let voice = quiet::voice(task.state);
            if crowded && voice == 0 && !held {
                silent.insert(pt.thread_id.clone());
                continue;
            }
            let line = says_line(crowded, task)
                .then(|| task_line(s, task, &s.palette))
                .flatten();
            let h = if line.is_some() { TWO_LINES } else { ONE_LINE };
            let line = line.map_or(0., |(l, _)| text_w(&l, LINE_CH));
            // Reserve clearance for the satellite arc and overflow count.
            let dots = if pt.sub_dots > 0 {
                6. + 7. * pt.sub_dots as f32 + if pt.sub_more > 0 { 22. } else { 0. }
            } else {
                0.
            };
            let w = ((text_w(&task.title, NAME_CH) + dots).max(line) + 6.).min(LABEL_W);
            let [w, h] = match hovered.as_ref().filter(|(id, _)| *id == task_id) {
                Some((_, unfolded)) => unfolded.size(),
                None => [w, h],
            };
            names.push(TaskName {
                thread_id: pt.thread_id.clone(),
                owner: n,
                c: tc,
                side: pt.side,
                size: [w, h],
                gap: task_gap(selected),
                shift: 0.,
                out: 0.,
                voice,
                held,
            });
        }
        if let Some(fold) = &pj.folded {
            let fc = at(fold.pos);
            links.push(link(c, fc, Some(n)));
        }
    }

    // 1. Task names clear of each other, of every node and of the dial.
    let dial = shapes::outline(pp.dial, core, super::far::CORE_SHAPE_R * k);
    spread(&mut names, &nodes);
    if settle {
        settle_names(&mut names, &nodes, &dial, core);
    }
    // A name that still lies on another, or on a node, gives way.
    let spoken: Vec<quiet::Spoken> = names
        .iter()
        .map(|t| quiet::Spoken {
            rect: t.rect(),
            voice: t.voice,
            held: t.held,
        })
        .collect();
    let fixed: Vec<(Rect, Option<usize>)> = nodes
        .iter()
        .map(|b| {
            let own = b
                .thread
                .as_deref()
                .and_then(|id| names.iter().position(|t| t.thread_id == id));
            (b.rect, own)
        })
        .collect();
    let mut gone = quiet::dropped(&spoken, &fixed).into_iter();
    names.retain(|t| {
        // In a crowd, a name that found room only far from its node reads
        // as nobody's: it goes too.
        let adrift = crowded && !t.held && t.out > ADRIFT;
        let drop = gone.next().unwrap_or(false) || adrift;
        if drop {
            silent.insert(t.thread_id.clone());
        }
        !drop
    });
    let task_rects: Vec<(Rect, usize)> = names.iter().map(|t| (t.rect(), t.owner)).collect();

    let mut rects: Vec<Rect> = nodes.iter().map(|b| b.rect).collect();
    rects.extend(task_rects.iter().map(|(rect, _)| *rect));

    // 2. The captions, on the side no link crosses.
    let node_count = nodes.len();
    let mut seat = |pos: Option<[f32; 2]>, w: f32, order: [Seat; 4]| {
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
        [Seat::Left, Seat::Right, Seat::Below, Seat::Above],
    );
    let more = seat(
        pp.more.as_ref().map(|g| g.pos),
        caption_w(pp.more.as_ref().map_or(0, |g| g.ids.len()), 7.),
        [Seat::Below, Seat::Right, Seat::Left, Seat::Above],
    );

    let captions: Vec<Rect> = rects[node_count + task_rects.len()..].to_vec();

    // 3. Project names, each where it covers least. Placed in turn and then
    // once more against where the others ended up, so an early name gives
    // way when a later one had nowhere else to go.
    let sizes: Vec<Option<[f32; 2]>> = pp
        .projects
        .iter()
        .map(|pj| {
            let id = NodeId::Project(pj.project_id.clone());
            match hovered.as_ref().filter(|(h, _)| *h == id) {
                Some((_, unfolded)) => Some(unfolded.size()),
                None => profile
                    .projects
                    .get(pj.index)
                    // In a crowd, idle work keeps its plate and leaves its
                    // name to the pointer, as a task at rest does.
                    .filter(|project| {
                        !crowded
                            || project.state != MapProjectState::Parked
                            || s.mission.selected.as_ref() == Some(&id)
                    })
                    .map(|project| project_words(s, project).1),
            }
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
                    .map(|(b, owner)| overlap(probe, *b) * NODE_WEIGHT * own(Some(*owner)))
                    .sum();
                let on_names: f32 = chosen
                    .iter()
                    .enumerate()
                    .filter(|(m, _)| *m != n)
                    .filter_map(|(_, other)| other.as_ref())
                    .map(|(_, other)| overlap(probe, *other) * NODE_WEIGHT)
                    .sum();
                let on_captions: f32 = captions
                    .iter()
                    .map(|b| overlap(probe, *b) * NODE_WEIGHT)
                    .sum();
                let on_rings: f32 = halos
                    .iter()
                    .enumerate()
                    .filter(|(m, _)| *m != n)
                    .map(|(_, halo)| overlap(rect, *halo) * NODE_WEIGHT)
                    .sum();
                let on_dial = if shapes::strikes(&dial, dial_air(rect)) {
                    DIAL_COST
                } else {
                    0.
                };
                on_nodes
                    + on_dial
                    + on_rings
                    + on_tasks
                    + on_names
                    + on_captions
                    + crossed(probe, &links, Some(n)) * LINK_COST
            };
            let mut options = places(pp, pj);
            // Where every place by the node lies across the dial: the same
            // directions again, each stepped out just past it.
            let near_count = options.len();
            for i in 0..near_count {
                let mut place = options[i];
                if place.out > 0. {
                    continue;
                }
                let jump = (1..=MAX_OUT as i32 / 6).map(|o| o as f32 * 6.).find(|out| {
                    place.out = *out;
                    !shapes::strikes(&dial, dial_air(place.rect(c, size)))
                });
                if let Some(out) = jump.filter(|o| *o > LABEL_STEP * LABEL_STEPS as f32) {
                    place.out = out;
                    options.push(place);
                }
            }
            let best = options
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
                    let far = place.out * place.out * OUT_COST;
                    let mut score = cost(rect) + far;
                    if crowded && let Some((outer, step)) = place.past_tasks(rect, n, &nodes) {
                        let beyond = outer.rect(c, size);
                        let moved = cost(beyond) + far + step * step * OUT_COST / NODE_WEIGHT;
                        if moved < score {
                            (place, rect, score) = (outer, beyond, moved);
                        }
                    }
                    // On a near tie, the name stays by its node.
                    (place, rect, score + rank as f32 * 2.)
                })
                // The first of the least: `min_by` keeps the earliest.
                .min_by(|a, b| a.2.total_cmp(&b.2));
            chosen[n] = best.map(|(place, rect, _)| (place, rect));
        }
        if chosen == before {
            break;
        }
    }

    // Two project names that still lie on each other: the later gives way,
    // unless it is the one being read.
    for n in 0..chosen.len() {
        let Some((_, rect)) = chosen[n] else { continue };
        let read = pp.projects.get(n).is_some_and(|pj| {
            let id = NodeId::Project(pj.project_id.clone());
            hovered.as_ref().is_some_and(|(h, _)| *h == id)
                || s.mission.selected.as_ref() == Some(&id)
        });
        // Nor does it lie on another project's plate or on the core: a
        // plate with no name still says its count, a name on a plate hides
        // both. A task's bead is small enough to pass under a name.
        let own = round(at(pp.projects[n].pos), PROJECT_D / 2. + GAUGE_ROOM);
        let on_node = nodes
            .iter()
            .filter(|b| b.owner.is_none())
            .any(|b| b.rect != own && quiet::crowds(rect, b.rect));
        let under = !read
            && (on_node
                || chosen[..n]
                    .iter()
                    .flatten()
                    .any(|(_, other)| quiet::crowds(rect, *other)));
        if under {
            chosen[n] = None;
        }
    }
    // A project's name outranks a task's: a task name one came to lie on
    // gives way, unless it is the one being read.
    names.retain(|t| {
        let rect = t.rect();
        let under = !t.held
            && chosen
                .iter()
                .flatten()
                .any(|(_, name)| quiet::crowds(rect, *name));
        if under {
            silent.insert(t.thread_id.clone());
            rects.retain(|r| *r != rect);
        }
        !under
    });
    rects.extend(chosen.iter().flatten().map(|(_, rect)| *rect));

    // 4. The profile's own name, under the dial (`far::profile`): it steps
    // down past every name that hangs there.
    let name_w = s
        .mission
        .store
        .map
        .profiles
        .get(pp.index)
        .map_or(0., |p| text_w(&p.display_name, PROFILE_CH))
        + 16.;
    let name_top = (pp.center[1] + super::far::reach_below(pp) + 10.) * k;
    let span = [core[0] - name_w / 2., core[0] + name_w / 2.];
    let name_drop = rects[node_count..]
        .iter()
        .filter(|r| r[0] < span[1] && r[2] > span[0] && r[3] > name_top - 2.)
        .map(|r| r[3] + 6. - name_top)
        .fold(0f32, f32::max);
    rects.push([
        span[0],
        name_top + name_drop,
        span[1],
        // Its name and the status line under it.
        name_top + name_drop + 40.,
    ]);

    // The unfolded name, if it came out clear: of every node but its own,
    // of the names of its own branch, and inside the stage. The rest of
    // the map has stepped back while it is read (`near::RECEDE`), so the
    // unfolded words may lie over another branch's name or a caption: they
    // are drawn last, on the ground's own colour.
    let unfolded = hovered.and_then(|(id, _)| {
        let (mine, own_node, branch): (Rect, Option<Rect>, usize) = match &id {
            NodeId::Task(thread_id) => {
                let i = names.iter().position(|t| &t.thread_id == thread_id)?;
                (names[i].rect(), None, names[i].owner)
            }
            NodeId::Project(project_id) => {
                let n = pp
                    .projects
                    .iter()
                    .position(|pj| &pj.project_id == project_id)?;
                let (_, rect) = chosen[n]?;
                (
                    rect,
                    Some(round(at(pp.projects[n].pos), PROJECT_D / 2. + GAUGE_ROOM)),
                    n,
                )
            }
            _ => return None,
        };
        let own_thread = match &id {
            NodeId::Task(t) => Some(t.as_str()),
            _ => None,
        };
        let on_node = nodes.iter().any(|b| {
            let own = own_thread.is_some() && b.thread.as_deref() == own_thread;
            !own && Some(b.rect) != own_node && overlap(mine, b.rect) > 0.
        });
        let others = names
            .iter()
            .filter(|t| t.owner == branch && Some(t.thread_id.as_str()) != own_thread)
            .map(|t| t.rect())
            .chain(
                chosen
                    .get(branch)
                    .copied()
                    .flatten()
                    .map(|(_, r)| r)
                    .filter(|r| *r != mine),
            );
        let on_name = others.into_iter().any(|r| overlap(mine, r) > 0.);
        let inside = on_stage(s, mine);
        (!on_node && !on_name && inside).then_some(id)
    });

    Labels {
        sides: names
            .iter()
            .filter_map(|t| {
                let pt = pp
                    .projects
                    .iter()
                    .flat_map(|pj| &pj.tasks)
                    .find(|pt| pt.thread_id == t.thread_id)?;
                (pt.side != t.side).then(|| (t.thread_id.clone(), t.side))
            })
            .collect(),
        outs: names
            .iter()
            .filter(|t| t.out > 0.)
            .map(|t| (t.thread_id.clone(), t.out))
            .collect(),
        shifts: names.into_iter().map(|t| (t.thread_id, t.shift)).collect(),
        projects: chosen,
        name_drop,
        parked,
        more,
        rects,
        unfolded,
        quiet: silent,
        crowded,
    }
}

/// Whether `pp` holds more tasks than can all be named.
pub(super) fn crowded(pp: &PlacedProfile) -> bool {
    pp.projects.iter().map(|pj| pj.tasks.len()).sum::<usize>() > quiet::NAMES_FULL
}

/// Whether `task` shows its second line beside its name: always in a
/// profile with room, and in a crowded one only while it runs or asks.
pub(super) fn says_line(crowded: bool, task: &MapTask) -> bool {
    !crowded || quiet::voice(task.state) >= 2
}

/// Whether `rect` (scaled points) is inside the stage while the camera rests
/// where it was sent: under Nova, beside the index and any panel.
fn on_stage(s: &State, rect: Rect) -> bool {
    let camera = &s.mission.camera;
    if camera.viewport[0] <= 0. {
        return true;
    }
    let zero = camera.screen_of([0., 0.]);
    let [left, right] = super::stage_edges(s);
    let top = super::nova::room(s, super::panel_room(s)) - 8.;
    let (x0, y0, x1, y1) = (
        rect[0] + zero[0],
        rect[1] + zero[1],
        rect[2] + zero[0],
        rect[3] + zero[1],
    );
    x0 >= left && x1 <= right && y0 >= top && y1 <= camera.viewport[1]
}

/// Everything the focused profile draws at scale `k`, names included, as
/// one rectangle in scaled points (world points times `k`). The camera
/// frames this beside a sheet, where a name must not run under a panel.
/// `settle` false takes the cheap first look ([`place_all`]).
pub(super) fn extent(
    s: &State,
    pp: &PlacedProfile,
    profile: &MapProfile,
    k: f32,
    settle: bool,
) -> Rect {
    let placed = place_all(s, pp, profile, k, settle);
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
