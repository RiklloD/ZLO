//! The far tier: a whole profile as one painted shape.
//!
//! Used at L0 and L1 and for every profile but the focused one at L2. The
//! core, its notches, the links and every project and task dot are one
//! `Shape` on one element, repainted only when that profile's content, the
//! level or the palette changes (`El::shape_with_live`, bumped from a
//! signature of what it draws, the dial included). The profile's dial
//! (`shapes.rs`) is painted here too, round the same core; an invisible
//! round element under it takes hover and a press. The name is a
//! screen-sized block with compact state counters underneath. Orange
//! decision diamonds are independent of the cached layer, since
//! they are real elements at every level (`mission::attention_dots`).

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use rune::{Color, El, LineCap, LiveRev, Shape, TextStyle, col, el, row, text};
use zlo_client::mission::{MapProfile, MapProject, MapProjectState, MapTask, MapTaskState};

use super::camera::{HALF, Level};
use super::layout::{PlacedProfile, RING_R};
use super::optics;
use super::shapes::{self, Dial};
use crate::design::Palette;
use crate::state::State;

/// Room round the ring inside a profile's canvas: the furthest a dial
/// reaches past its radius.
const PAD: f32 = RING_R * (shapes::REACH - 1.) + 4.;
/// The canvas's side and its middle.
pub const BOX: f32 = 2. * (RING_R + PAD);
const MID: f32 = BOX / 2.;
/// The label block under a ring.
const LABEL_W: f32 = 280.;

/// How far a stepped-back neighbour fades: its dial and its name still
/// read, and say no more than where it is.
const DIM: f32 = 0.34;
/// How long it takes to fade: about the camera's journey.
const DIM_TIME: f32 = 0.36;

/// Screen points between a dial and the name under it, and between a low
/// orange diamond and the name.
const NAME_GAP: f32 = 4.;
const DOT_CLEAR: f32 = 12.;

/// World-point radii of what is painted.
pub const CORE_R: f32 = 4.5;
/// The profile's shape: the mark at the middle of its graph, which is what
/// tells one profile from another. Nothing is drawn round the graph.
pub const CORE_SHAPE_R: f32 = 18.;
const PROJECT_DOT: f32 = 6.;
const TASK_DOT: f32 = 4.;

/// How a neighbour steps back and comes forward again.
pub(super) fn dim_motion() -> rune::Curve {
    rune::Curve::tween(DIM_TIME, rune::Easing::EASE_OUT)
}

/// How a profile is drawn this frame.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Look {
    pub level: Level,
    /// Another profile is focused: this one steps back.
    pub dim: bool,
    /// A stepped-back neighbour that does not show whole on the stage (cut
    /// by the index, a panel, Nova's deck or the page's edge) does not
    /// show at all: half a dial reads as a fault, not as a neighbour.
    pub hidden: bool,
    /// The camera is still flying between the tiers: a stepped-back
    /// neighbour keeps its tasks while it fades.
    pub flying: bool,
    /// This profile's nodes are real elements (`near`): paint the core only.
    pub near: bool,
}

/// One thing the shape draws, in the canvas's own points.
#[derive(Clone, Copy)]
enum Prim {
    Segmented([f32; 2], f32, Color),
    /// The profile silhouette, radius and state colour.
    Dial(Dial, [f32; 2], f32, Color, Color),
    Tick([f32; 2], [f32; 2], Color),
    Line([f32; 2], [f32; 2], Color, f32),
    Block([f32; 2], f32, Color),
    Frame([f32; 2], f32, f32, Color),
}

impl Prim {
    fn mark(&self, h: &mut impl Hasher) {
        let mut put = |values: &[f32]| values.iter().for_each(|v| v.to_bits().hash(h));
        match self {
            Self::Segmented(at, r, c) => put(&[3., at[0], at[1], *r, c.r, c.g, c.b, c.a]),
            Self::Dial(d, at, r, c, bg) => put(&[
                4.,
                d.index() as f32,
                at[0],
                at[1],
                *r,
                c.r,
                c.g,
                c.b,
                c.a,
                bg.r,
                bg.g,
                bg.b,
            ]),
            Self::Tick(a, b, c) => put(&[6., a[0], a[1], b[0], b[1], c.r, c.g, c.b, c.a]),
            Self::Line(a, b, c, w) => put(&[0., *w, a[0], a[1], b[0], b[1], c.r, c.g, c.b, c.a]),
            Self::Block(at, r, c) => put(&[1., at[0], at[1], *r, c.r, c.g, c.b, c.a]),
            Self::Frame(at, r, w, c) => put(&[2., at[0], at[1], *r, *w, c.r, c.g, c.b, c.a]),
        }
    }
}

/// Each profile's repaint counter and the signature of what it last drew.
#[derive(Default)]
pub struct Paints(RefCell<HashMap<String, (u64, LiveRev)>>);

impl Paints {
    /// The profile's counter, bumped when `sig` differs from last time.
    fn rev(&self, profile_id: &str, sig: u64) -> LiveRev {
        let mut all = self.0.borrow_mut();
        match all.get_mut(profile_id) {
            Some((last, rev)) => {
                if *last != sig {
                    *last = sig;
                    rev.bump();
                }
                rev.clone()
            }
            None => {
                let rev = LiveRev::new();
                all.insert(profile_id.to_string(), (sig, rev.clone()));
                rev
            }
        }
    }
}

/// A circular outline with optional dashes, shared by planning and queued work.
fn track(mut shape: Shape, at: [f32; 2], r: f32, w: f32, c: Color, dashed: bool) -> Shape {
    if !dashed {
        return shape.stroke_with(
            optics::circle_pts(at, r, 32),
            true,
            w,
            LineCap::Round,
            c,
        );
    }
    let dashes = 8usize;
    let step = std::f32::consts::TAU / (dashes as f32);
    for i in 0..dashes {
        let a0 = i as f32 * step;
        let a1 = a0 + step * 0.52;
        let pts: Vec<[f32; 2]> = (0..=4)
            .map(|j| {
                let a = a0 + (a1 - a0) * (j as f32 / 4.);
                [at[0] + r * a.cos(), at[1] + r * a.sin()]
            })
            .collect();
        shape = shape.stroke_with(pts, false, w, LineCap::Round, c);
    }
    shape
}

fn paint(prims: &[Prim], mut shape: Shape) -> Shape {
    for prim in prims {
        shape = match *prim {
            Prim::Tick(a, b, c) => shape.segment(a, b, 1.1, LineCap::Round, c),
            Prim::Line(a, b, c, w) => optics::strand(shape, a, b, c, w),
            Prim::Segmented(at, r, c) => track(shape, at, r, 1.1, c, true),
            Prim::Dial(d, at, r, c, bg) => {
                shapes::paint(shapes::mask(shape, d, at, r, bg), d, at, r, c)
            }
            Prim::Block(at, r, c) => shape.fill(optics::circle_pts(at, r, 24), c),
            Prim::Frame(at, r, w, c) => track(shape, at, r, w, c, false),
        };
    }
    shape
}

/// A task's circular dot. A task that needs the person paints nothing: its
/// pale-lime attention beacon sits there as a real element.
fn task_dot(out: &mut Vec<Prim>, at: [f32; 2], task: &MapTask, p: &Palette, g: f32) {
    let g = if super::model::unreachable(&task.runs_on) {
        g * 0.4
    } else {
        g
    };
    let ink = |a: f32| optics::line(p).alpha(a * g);
    match task.state {
        MapTaskState::NeedsYou => {}
        MapTaskState::Working => {
            let work = optics::working(p).alpha(g);
            out.push(Prim::Block(at, TASK_DOT, optics::ground(p)));
            out.push(Prim::Frame(at, TASK_DOT, 1.6, work));
            out.push(Prim::Block(at, TASK_DOT * 0.4, work));
        }
        MapTaskState::NewResult => {
            let bronze = optics::emerald(p).alpha(g);
            out.push(Prim::Block(at, TASK_DOT, bronze));
        }
        MapTaskState::Done => out.push(Prim::Block(at, TASK_DOT * 0.65, ink(0.45))),
        MapTaskState::Broken => {
            out.push(Prim::Block(at, TASK_DOT * 0.9, optics::ground(p)));
            out.push(Prim::Frame(
                at,
                TASK_DOT * 0.9,
                1.25,
                optics::crimson(p).alpha(0.9 * g),
            ));
            for dy in [-1.5, 1.5] {
                out.push(Prim::Tick(
                    [at[0] - 1.5, at[1] - dy],
                    [at[0] + 1.5, at[1] + dy],
                    optics::crimson(p).alpha(g),
                ));
            }
        }
        MapTaskState::Queued | MapTaskState::Limited => {
            out.push(Prim::Block(at, TASK_DOT * 0.85, optics::ground(p)));
            out.push(Prim::Segmented(at, TASK_DOT * 0.85, ink(0.55)));
        }
    }
    if task.heat.is_some() {
        out.push(Prim::Frame(
            at,
            TASK_DOT + 5.,
            1.,
            p.warning.alpha(0.55 * g),
        ));
    }
}

fn project_dot(out: &mut Vec<Prim>, at: [f32; 2], project: &MapProject, p: &Palette, g: f32) {
    let g = if super::model::unreachable(&project.runs_on) {
        g * 0.4
    } else {
        g
    };
    let ink = |a: f32| optics::line(p).alpha(a * g);
    out.push(Prim::Block(at, PROJECT_DOT, optics::plate(p)));
    match project.state {
        MapProjectState::Planning => {
            out.push(Prim::Segmented(
                at,
                PROJECT_DOT,
                optics::bronze(p).alpha(0.75 * g),
            ));
        }
        MapProjectState::Open => {
            out.push(Prim::Frame(
                at,
                PROJECT_DOT,
                1.8,
                optics::working(p).alpha(0.85 * g),
            ));
        }
        MapProjectState::CompleteUnread => {
            out.push(Prim::Frame(at, PROJECT_DOT, 1.4, optics::bronze(p).alpha(g)));
            out.push(Prim::Block(
                at,
                PROJECT_DOT * 0.55,
                optics::emerald(p).alpha(g),
            ));
            out.push(Prim::Frame(
                at,
                PROJECT_DOT + 3.2,
                0.9,
                optics::emerald(p).alpha(0.45 * g),
            ));
        }
        MapProjectState::CompleteRead | MapProjectState::Parked => {
            out.push(Prim::Frame(
                at,
                PROJECT_DOT,
                1.3,
                optics::bronze(p).alpha(0.65 * g),
            ));
            if project.state == MapProjectState::Parked {
                out.push(Prim::Tick(
                    [at[0] - 1.7, at[1] - 2.3],
                    [at[0] - 1.7, at[1] + 2.3],
                    ink(0.9),
                ));
                out.push(Prim::Tick(
                    [at[0] + 1.7, at[1] - 2.3],
                    [at[0] + 1.7, at[1] + 2.3],
                    ink(0.9),
                ));
            } else {
                out.push(Prim::Block(at, PROJECT_DOT * 0.4, ink(0.35)));
            }
        }
    }
    if project.heat.is_some() {
        out.push(Prim::Frame(
            at,
            PROJECT_DOT + 5.5,
            1.,
            p.warning.alpha(0.55 * g),
        ));
    }
}

fn health(pp: &PlacedProfile, p: &Palette) -> Color {
    if pp.broken > 0 {
        optics::crimson(p)
    } else if pp.needs > 0 {
        optics::orange(p)
    } else if pp.working > 0 || pp.fresh > 0 {
        optics::working(p)
    } else {
        optics::bronze(p)
    }
}

/// How far below its middle a profile's graph reaches (world points):
/// its name goes under what is drawn, not under an outline that is not.
pub fn reach_below(pp: &PlacedProfile) -> f32 {
    let mut y = CORE_SHAPE_R * 1.25;
    for pj in &pp.projects {
        y = y.max(pj.pos[1] - pp.center[1] + PROJECT_DOT);
        for pt in &pj.tasks {
            y = y.max(pt.pos[1] - pp.center[1] + TASK_DOT);
        }
        if let Some(f) = &pj.folded {
            y = y.max(f.pos[1] - pp.center[1] + TASK_DOT);
        }
    }
    for group in pp.more.iter().chain(&pp.parked) {
        y = y.max(group.pos[1] - pp.center[1] + PROJECT_DOT);
    }
    y.min(pp.radius)
}

/// Everything the profile's shape draws.
fn prims(
    pp: &PlacedProfile,
    profile: &MapProfile,
    s: &State,
    look: Look,
    lit: bool,
    landing: &[String],
) -> Vec<Prim> {
    let p = &s.palette;
    // A stepped-back neighbour is painted whole and faded by its element's
    // opacity, which eases along the camera's journey (`profile`).
    let g = if pp.dormant {
        if p.light { 0.72 } else { 0.58 }
    } else {
        1.
    };
    let local = |at: [f32; 2]| [at[0] - pp.center[0] + MID, at[1] - pp.center[1] + MID];
    let ink = |a: f32| optics::line(p).alpha(a * g);
    let core = [MID, MID];
    let mut out = Vec::new();
    let tint = health(pp, p);
    // The graph stands free: no outline round it. Its middle wears the
    // profile's shape (painted last, over the links' inner ends). Busier
    // profiles draw it a little firmer; hover and focus firm it up again.
    let firm: f32 = match pp.size {
        super::layout::Size::Major => 0.95,
        super::layout::Size::Standard => 0.85,
        super::layout::Size::Minor => 0.96,
    } + if lit { 0.1 } else { 0. };
    // A neighbour that stepped back is its dial and its core: its projects
    // and tasks would be faint specks with nothing to tie them together,
    // and they are most of what a profile paints.
    let tree = look.level != Level::L0 && !look.near && !(look.dim && !look.flying);
    // A project a sent command just made shows once the light reaches its
    // slot (`motion::Motion::landing`).
    let shown = |pj: &&super::layout::PlacedProject| !landing.contains(&pj.project_id);
    if tree {
        for pj in pp.projects.iter().filter(shown) {
            let at = local(pj.pos);
            out.push(Prim::Line(core, at, tint.alpha(0.85 * g), optics::TRUNK));
            for pt in &pj.tasks {
                if let Some(task) = profile
                    .projects
                    .get(pj.index)
                    .and_then(|pr| pr.tasks.get(pt.index))
                {
                    let c = optics::thread(p, task.state);
                    out.push(Prim::Line(
                        at,
                        local(pt.pos),
                        c.alpha(c.a * g),
                        optics::branch_width(task.state),
                    ));
                }
            }
            if let Some(fold) = &pj.folded {
                out.push(Prim::Line(at, local(fold.pos), ink(0.28), 1.));
            }
        }
        for group in pp.more.iter().chain(&pp.parked) {
            let at = local(group.pos);
            out.push(Prim::Line(core, at, ink(0.24), 1.6));
            out.push(Prim::Block(at, PROJECT_DOT * 0.8, optics::ground(p)));
            out.push(Prim::Frame(at, PROJECT_DOT * 0.8, 1., ink(0.26)));
        }
        for pj in pp.projects.iter().filter(shown) {
            let Some(project) = profile.projects.get(pj.index) else {
                continue;
            };
            for pt in &pj.tasks {
                if let Some(task) = project.tasks.get(pt.index) {
                    task_dot(&mut out, local(pt.pos), task, p, g);
                }
            }
            if let Some(fold) = &pj.folded {
                out.push(Prim::Block(local(fold.pos), TASK_DOT * 0.7, ink(0.26)));
            }
            project_dot(&mut out, local(pj.pos), project, p, g);
        }
    }
    // The core: the profile's shape in the colour of how it stands, with
    // a point at its heart, and one notch for each project settled lately.
    let far_away = look.level == Level::L0;
    let shape_r = if far_away {
        CORE_SHAPE_R * 1.6
    } else if !look.near && !look.dim && pp.projects.is_empty() {
        // An empty profile has only its dial to identify it at a distance.
        CORE_SHAPE_R * 1.15
    } else {
        CORE_SHAPE_R
    };
    let core_r = if far_away {
        CORE_R * 1.8
    } else {
        CORE_R * 1.15
    };
    // The circular dark-bronze medallion masks all route ends. Recent
    // settlements are delicate radial ticks inside the medallion rim.
    out.push(Prim::Dial(
        pp.dial,
        core,
        shape_r,
        tint.alpha(firm.min(1.) * g),
        optics::core_fill(p),
    ));
    let camera = &s.mission.camera;
    let k = camera.k();
    let snap = |v: f32| if look.near { (v * k).round() / k } else { v };
    let face = if look.near {
        camera.screen_of(pp.center).map(|v| MID + (v.round() - v) / k)
    } else {
        core
    };
    if (!look.dim || look.flying) && !far_away && pp.notches > 0 {
        let r0 = snap(shape_r * 0.56);
        let r1 = snap(shape_r * 0.72);
        let n = pp.notches;
        for i in 0..n {
            let a = -std::f32::consts::FRAC_PI_2 + std::f32::consts::TAU * (i as f32) / (n as f32);
            let (ca, sa) = (a.cos(), a.sin());
            out.push(Prim::Tick(
                [face[0] + r0 * ca, face[1] + r0 * sa],
                [face[0] + r1 * ca, face[1] + r1 * sa],
                optics::bronze(p).alpha(if look.near { 0.85 } else { 0.55 }),
            ));
        }
    }
    if look.near {
        out.push(Prim::Frame(
            face,
            snap(shape_r * 0.31),
            1.2,
            optics::bronze(p).alpha(0.55),
        ));
        out.push(Prim::Block(face, snap(shape_r * 0.15), p.text));
    } else {
        out.push(Prim::Block(core, core_r * 0.82, tint.alpha(g)));
    }
    out
}

/// The status line's parts: what needs the person first, in orange.
pub fn status(pp: &PlacedProfile, profile: &MapProfile, p: &Palette) -> Vec<(String, Color)> {
    let mut parts = Vec::new();
    if pp.needs > 0 {
        let word = if pp.needs == 1 {
            "needs you"
        } else {
            "need you"
        };
        parts.push((format!("{} {word}", pp.needs), p.warning));
    }
    if pp.broken > 0 {
        parts.push((format!("{} stopped", pp.broken), optics::crimson(p)));
    }
    if pp.working > 0 {
        parts.push((format!("{} working", pp.working), optics::working(p)));
    }
    let idle = profile
        .projects
        .iter()
        .filter(|project| project.state == MapProjectState::Parked)
        .count();
    if pp.fresh > 0 {
        parts.push((format!("{} new", pp.fresh), optics::emerald(p)));
    }
    // Open work nobody is on: still tracked, until it is settled.
    if idle > 0 {
        parts.push((format!("{idle} idle"), p.text_muted));
    }
    if parts.is_empty() {
        let line = if !profile.projects.is_empty() {
            "All read".to_string()
        } else if !profile.parked_projects.is_empty() {
            format!("{} parked", profile.parked_projects.len())
        } else if profile.settled_count == 0 {
            format!("Give {} a goal", profile.display_name)
        } else if pp.dormant {
            "Quiet".to_string()
        } else {
            "Nothing open".to_string()
        };
        parts.push((line, p.text_faint));
    }
    parts
}

/// A profile's ring, painted content and label, as world-layer children.
/// `drop`: how far its name steps down under the dial up close, past the
/// names that hang there (`labels::Labels::name_drop`).
pub fn profile(
    s: &State,
    pp: &PlacedProfile,
    profile: &MapProfile,
    look: Look,
    drop: f32,
) -> Vec<El> {
    let p = &s.palette;
    let id = &pp.profile_id;
    let focused = s.mission.focus.as_deref() == Some(id.as_str());
    let hovered = s.mission.hover_profile.as_deref() == Some(id.as_str());
    let g: f32 = if look.hidden {
        0.
    } else if look.dim {
        0.6
    } else if pp.dormant {
        if p.light { 0.82 } else { 0.72 }
    } else {
        1.
    };
    // How far a stepped-back neighbour fades: all the way where it would
    // not show whole.
    let fade = match (look.dim, look.hidden) {
        (false, _) => 1.,
        (true, false) => DIM,
        (true, true) => 0.,
    };
    let eased = dim_motion;

    // The ring: the profile's hit target, drawn by the dial in the shape.
    let (r, to) = (pp.radius, id.clone());
    let ring = el()
        .key(format!("mc-ring-{id}"))
        .pin(
            Some(HALF + pp.center[0] - r),
            Some(HALF + pp.center[1] - r),
            None,
            None,
        )
        .size(2. * r, 2. * r)
        .radius(r)
        .role("button")
        .label(format!("Profile {}", profile.display_name))
        // A drag that starts on a profile moves the map all the same; a
        // press flies to it.
        .on_drag(
            move |s: &mut State, d: &mut rune::Drag, tx: &mut rune::Tx| {
                if super::stage::pan(s, d, tx) {
                    tx.animated();
                    super::focus_profile(s, &to, tx);
                }
            },
        );

    // The painted content.
    let landing = s.mission.motion.landing(&pp.profile_id);
    let drawn = Rc::new(prims(pp, profile, s, look, focused || hovered, &landing));
    let mut h = std::collections::hash_map::DefaultHasher::new();
    drawn.iter().for_each(|prim| prim.mark(&mut h));
    let rev = s.mission.paints.rev(id, h.finish());
    let canvas = el()
        .key(format!("mc-far-{id}"))
        .pin(
            Some(HALF + pp.center[0] - MID),
            Some(HALF + pp.center[1] - MID),
            None,
            None,
        )
        .size(BOX, BOX)
        .inert()
        .opacity(fade)
        .opacity_motion(eased())
        .shape_with_live(&rev, move |_, _, shape| paint(&drawn, shape));

    // Names and counters keep their screen size across all zoom levels.
    let name_ink = if look.dim { p.text_muted } else { p.text };
    // Titles stay screen-sized as the seats converge. Leave air for the
    // neighbouring dial's title and the small outward offset of quiet seats.
    let pitch = super::layout::SEAT_PITCH * s.mission.camera.k();
    let width = (pitch - (pitch * 0.08).max(12.)).clamp(42., LABEL_W);
    let size = if focused {
        25.
    } else if look.level == Level::L0 {
        // Keep a common type size across the bank, down to caption size
        // when a compact window leaves less than six em per profile.
        (width / 6.5).clamp(12., 15.5)
    } else {
        18.
    };
    // Under what is drawn (a stepped-back neighbour is its dial alone), and
    // under an orange diamond that sits low on it.
    let reach = if look.dim {
        CORE_SHAPE_R * 1.25
    } else {
        reach_below(pp)
    };
    let base = pp.center[1] + reach + 10.;
    let dot = (!look.near && !look.dim)
        .then(|| {
            s.mission
                .store
                .map
                .attention
                .iter()
                .filter(|a| a.profile_id == *id)
                .filter_map(|a| super::stage::attention_pos(&s.mission.placed, a))
                .map(|at| at[1])
                .filter(|y| *y > pp.center[1] + r * 0.4)
                .fold(f32::MIN, f32::max)
        })
        .filter(|y| *y > f32::MIN);
    let top = dot.map_or(base, |y| y.max(base));
    let block = col()
        .key(format!("mc-label-{id}"))
        .pin(
            Some(HALF + pp.center[0] - LABEL_W / 2.),
            Some(HALF + top),
            None,
            None,
        )
        .w(LABEL_W)
        .origin(0.5, 0.)
        // Up close the lowest tasks' names sit under the ring: the
        // profile's own name steps down past them.
        .pt(if look.near {
            drop
        } else if dot.is_some() {
            DOT_CLEAR
        } else {
            NAME_GAP
        })
        .screen_box(true)
        .inert()
        .items_center()
        .opacity(g)
        .opacity_motion(eased())
        .child(
            text(profile.display_name.clone())
                .font(crate::design::display(size))
                .color(name_ink)
                .max_w(width)
                .truncate(),
        );
    // How it stands, under its name: what needs the person, what runs,
    // what came back. Up close the ledger's count stands with them, off
    // the dial, whose notches already say how much is settled.
    let live = pp.needs + pp.working + pp.fresh > 0;
    let block = if look.dim || !(live || look.near) {
        // A profile at rest is its name alone: a map of "Nothing open"
        // lines says nothing.
        block
    } else {
        let mut parts = status(pp, profile, p);
        if look.near && profile.settled_count > 0 {
            parts.push((format!("{} settled", profile.settled_count), p.text_faint));
        }
        let line = if look.near {
            let mut line = row().gap(5.).center_y().mt(2.);
            for (i, (words, ink)) in parts.into_iter().enumerate() {
                if i > 0 {
                    line = line.child(
                        text("·")
                            .font(TextStyle::new(11.5, 400.))
                            .color(p.text_faint),
                    );
                }
                line = line.child(
                    optics::haloed(text(words), p)
                        .font(TextStyle::new(11., 500.).mono())
                        .color(ink),
                );
            }
            line
        } else {
            // From afar neighbours stand close: each state is its mark and
            // its count, as the legend draws them, never a line of words
            // that runs into the next profile's.
            let counts = [
                (pp.needs, p.warning, MapTaskState::NeedsYou),
                (pp.broken, optics::crimson(p), MapTaskState::Broken),
                (pp.working, optics::working(p), MapTaskState::Working),
                (pp.fresh, optics::emerald(p), MapTaskState::NewResult),
            ];
            let mut line = row()
                .gap(if width < 90. { 5. } else { 9. })
                .center_y()
                .mt(3.);
            for (n, ink, state) in counts.into_iter().filter(|(n, _, _)| *n > 0) {
                line = line.child(
                    row()
                        .gap(4.)
                        .center_y()
                        .child(optics::task_mark(el(), 9., p, state))
                        .child(
                            optics::haloed(text(n.to_string()), p)
                                .font(TextStyle::new(11.5, 600.).mono())
                                .color(ink),
                        ),
                );
            }
            line
        };
        block.child(line)
    };
    // A neighbour that does not show takes no press either: the map under
    // it is empty map.
    let mut out = Vec::with_capacity(3);
    if !look.hidden || look.flying {
        out.push(ring);
    }
    out.extend([canvas, block]);
    out
}

/// Render one profile as a 3D-projected orbiting planet on the overview stage.
pub fn planet(
    s: &State,
    pp: &PlacedProfile,
    profile: &MapProfile,
    pl: super::orbit::Planet,
    show_label: bool,
) -> Vec<El> {
    let p = &s.palette;
    let id = &pp.profile_id;
    let hovered = s.mission.hover_profile.as_deref() == Some(id.as_str());
    let [sx, sy] = pl.screen;
    let scale = pl.scale;
    // Scale the visual size gracefully with depth while keeping a healthy hit area.
    let base_r = (pp.radius * 0.68).clamp(32., 76.);
    let hit_r = (base_r * scale).max(26.);
    let alpha = if hovered { 1. } else { pl.alpha };
    let look = Look {
        level: Level::L1,
        dim: false,
        hidden: false,
        flying: false,
        near: false,
    };

    let to = id.clone();
    let hover_in = id.clone();
    let ring = el()
        .key(format!("mc-ring-{id}"))
        .pin(Some(sx - hit_r), Some(sy - hit_r), None, None)
        .size(2. * hit_r, 2. * hit_r)
        .radius(hit_r)
        .cursor(rune::Cursor::Pointer)
        .click_slop(super::CLICK_SLOP)
        .role("button")
        .label(format!("Profile {}", profile.display_name))
        .on_hover_change(move |s: &mut State, inside, _tx: &mut rune::Tx| {
            if inside {
                s.mission.hover_profile = Some(hover_in.clone());
            } else if s.mission.hover_profile.as_deref() == Some(hover_in.as_str()) {
                s.mission.hover_profile = None;
            }
        })
        .on_drag(
            move |s: &mut State, d: &mut rune::Drag, tx: &mut rune::Tx| {
                if super::stage::orbit_pan(s, d, tx) {
                    tx.animated();
                    super::focus_profile(s, &to, tx);
                }
            },
        );

    let landing = s.mission.motion.landing(&pp.profile_id);
    let drawn = Rc::new(prims(pp, profile, s, look, hovered, &landing));
    let mut h = std::collections::hash_map::DefaultHasher::new();
    drawn.iter().for_each(|prim| prim.mark(&mut h));
    let rev = s.mission.paints.rev(id, h.finish());
    let draw_scale = (scale * 0.68).clamp(0.36, 0.92);
    let canvas = el()
        .key(format!("mc-far-{id}"))
        .pin(Some(sx - MID), Some(sy - MID), None, None)
        .size(BOX, BOX)
        .origin(0.5, 0.5)
        .scale(draw_scale)
        .inert()
        .opacity(alpha)
        .shape_with_live(&rev, move |_, _, shape| paint(&drawn, shape));

    let label_offset = (reach_below(pp) * draw_scale).max(20. * scale) + 10. * scale;
    let font_size = (10.5 + 6.5 * pl.depth).clamp(11., 17.5);
    let max_name_w = (120. + 130. * pl.depth).clamp(120., 250.);
    let name_ink = if pl.depth > 0.35 || hovered {
        p.text
    } else {
        p.text_muted
    };
    let mut block = col()
        .key(format!("mc-label-{id}"))
        .pin(
            Some(sx - LABEL_W / 2.),
            Some(sy + label_offset),
            None,
            None,
        )
        .w(LABEL_W)
        .inert()
        .items_center()
        .opacity(alpha.max(0.45))
        .child(
            optics::haloed(text(profile.display_name.clone()), p)
                .font(crate::design::display(font_size))
                .color(name_ink)
                .max_w(max_name_w)
                .truncate(),
        );
    let counts = [
        (pp.needs, p.warning, MapTaskState::NeedsYou),
        (pp.broken, optics::crimson(p), MapTaskState::Broken),
        (pp.working, optics::working(p), MapTaskState::Working),
        (pp.fresh, optics::emerald(p), MapTaskState::NewResult),
    ];
    let has_counts = counts.iter().any(|(n, _, _)| *n > 0);
    if has_counts && pl.depth > 0.15 {
        let mut line = row().gap(8.).center_y().mt(3.);
        for (n, ink, state) in counts.into_iter().filter(|(n, _, _)| *n > 0) {
            line = line.child(
                row()
                    .gap(4.)
                    .center_y()
                    .child(optics::task_mark(el(), 8.5, p, state))
                    .child(
                        optics::haloed(text(n.to_string()), p)
                            .font(TextStyle::new(11., 600.).mono())
                            .color(ink),
                    ),
            );
        }
        block = block.child(line);
    }
    if show_label {
        vec![canvas, ring, block]
    } else {
        vec![canvas, ring]
    }
}

#[test]
fn profile_paint_signature_tracks_attention_even_with_only_the_core_visible() {
    let rt = super::runtime_tests::runtime(super::fixtures::focused);
    let s = &rt.state;
    let mut pp = s.mission.placed.profiles[0].clone();
    let profile = &s.mission.store.map.profiles[pp.index];
    let look = Look {
        level: Level::L2,
        dim: false,
        hidden: false,
        flying: false,
        near: true,
    };
    let signature = |pp: &PlacedProfile| {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        for prim in prims(pp, profile, s, look, false, &[]) {
            prim.mark(&mut h);
        }
        h.finish()
    };
    // The scale is inside the dial. Each tick means one recent settlement,
    // including on the busiest profiles, with no extra decorative marks.
    pp.dial = Dial::Notch;
    let outline = shapes::outline(pp.dial, [MID, MID], CORE_SHAPE_R);
    for n in [0, 3, 18] {
        pp.notches = n;
        let mut ticks = 0;
        for prim in prims(&pp, profile, s, look, false, &[]) {
            if let Prim::Block([x,y], r, _) = prim {
                let pad = r + 2.;
                assert!(!shapes::strikes(&outline, [x-pad,y-pad,x+pad,y+pad]), "core square touches its dial");
            }
            if let Prim::Tick(a, b, _) = prim {
                ticks += 1;
                for [x, y] in [a, b] {
                    assert!((x - MID).hypot(y - MID) < CORE_SHAPE_R);
                }
            }
        }
        assert_eq!(ticks, n);
    }
    pp.needs = 0;
    let before = signature(&pp);
    pp.needs = 1;
    assert_ne!(before, signature(&pp)); // safety: unit test inside #[cfg(test)]
}
