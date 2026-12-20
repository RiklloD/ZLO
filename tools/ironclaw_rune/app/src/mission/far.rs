//! The far tier: a whole profile as one painted shape.
//!
//! Used at L0 and L1 and for every profile but the focused one at L2. The
//! core, its notches, the links and every project and task dot are one
//! `Shape` on one element, repainted only when that profile's content, the
//! level or the palette changes (`El::shape_with_live`, bumped from a
//! signature of what it draws, the dial included). The profile's dial
//! (`shapes.rs`) is painted here too, round the same core; an invisible
//! round element under it takes hover and a press. The name is a
//! screen-sized block so it stays crisp at any zoom; counts live on focus,
//! in the index and in the accessible tree, not under every dial. Amber "needs you" dots are not painted here:
//! they are real elements at every level (`mission::attention_dots`).

use std::cell::RefCell;
use std::collections::HashMap;
use std::f32::consts::TAU;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use rune::{Color, El, LineCap, LiveRev, Path, Shape, TextStyle, col, el, row, text};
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
/// amber dot (12 across, glowing) and the name.
const NAME_GAP: f32 = 4.;
const DOT_CLEAR: f32 = 12.;

/// World-point radii of what is painted.
pub const CORE_R: f32 = 4.5;
/// The profile's shape: the mark at the middle of its graph, which is what
/// tells one profile from another. Nothing is drawn round the graph.
pub const CORE_SHAPE_R: f32 = 18.;
const PROJECT_DOT: f32 = 6.;
const TASK_DOT: f32 = 4.;

/// Recent settled work: a short ring of notches just outside the shape.
const NOTCH_AT: f32 = CORE_SHAPE_R * 1.3 + 4.;
const NOTCH_LEN: f32 = 3.;

/// The way the `i`th notch points from the core: clockwise from twelve.
fn notch_dir(i: usize) -> [f32; 2] {
    let a = i as f32 / 18. * TAU - TAU / 4.;
    [a.cos(), a.sin()]
}

/// The room `notches` notches take round a core at scaled point `core`,
/// at camera scale `k`: the arc they stand on, with a little air.
pub(super) fn notch_room(notches: usize, core: [f32; 2], k: f32) -> Option<[f32; 4]> {
    let reach = (NOTCH_AT + NOTCH_LEN) * k;
    (0..notches)
        .map(notch_dir)
        .map(|[x, y]| [core[0] + x * reach, core[1] + y * reach])
        .fold(None, |room: Option<[f32; 4]>, [x, y]| {
            let [x0, y0, x1, y1] = room.unwrap_or([x, y, x, y]);
            Some([x0.min(x), y0.min(y), x1.max(x), y1.max(y)])
        })
        .map(|[x0, y0, x1, y1]| [x0 - 3., y0 - 3., x1 + 3., y1 + 3.])
}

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
    /// A dial at a radius round a point, with its detail or without.
    Dial(Dial, [f32; 2], f32, Color, bool),
    Arc([f32; 2], f32, Color),
    Tick([f32; 2], [f32; 2], Color),
    Line([f32; 2], [f32; 2], Color, f32),
    Disc([f32; 2], f32, Color),
    Ring([f32; 2], f32, f32, Color),
}

impl Prim {
    fn mark(&self, h: &mut impl Hasher) {
        let mut put = |values: &[f32]| values.iter().for_each(|v| v.to_bits().hash(h));
        match self {
            Self::Segmented(at, r, c) => put(&[3., at[0], at[1], *r, c.r, c.g, c.b, c.a]),
            Self::Dial(d, at, r, c, detail) => put(&[
                4.,
                d.index() as f32,
                at[0],
                at[1],
                *r,
                c.r,
                c.g,
                c.b,
                c.a,
                f32::from(u8::from(*detail)),
            ]),
            Self::Arc(at, r, c) => put(&[5., at[0], at[1], *r, c.r, c.g, c.b, c.a]),
            Self::Tick(a, b, c) => put(&[6., a[0], a[1], b[0], b[1], c.r, c.g, c.b, c.a]),
            Self::Line(a, b, c, w) => put(&[0., *w, a[0], a[1], b[0], b[1], c.r, c.g, c.b, c.a]),
            Self::Disc(at, r, c) => put(&[1., at[0], at[1], *r, c.r, c.g, c.b, c.a]),
            Self::Ring(at, r, w, c) => put(&[2., at[0], at[1], *r, *w, c.r, c.g, c.b, c.a]),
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

/// Translucent closed paths trigger Rune's expanded stroke tessellator.
/// Small beads need only twelve chords, the wide project guide up to 64.
fn track(mut shape: Shape, at: [f32; 2], r: f32, w: f32, c: Color, dashed: bool) -> Shape {
    let n = if dashed {
        16
    } else {
        ((r * 2.) as usize).clamp(12, 64)
    };
    let mut last = [at[0] + r, at[1]];
    for i in 1..=n {
        let (sin, cos) = (i as f32 * TAU / n as f32).sin_cos();
        let next = [at[0] + r * cos, at[1] + r * sin];
        if !dashed || i % 2 == 1 {
            shape = shape.segment(last, next, w, LineCap::Butt, c);
        }
        last = next;
    }
    shape
}

fn paint(prims: &[Prim], mut shape: Shape) -> Shape {
    for prim in prims {
        shape = match *prim {
            Prim::Tick(a, b, c) => shape.segment(a, b, 1.25, LineCap::Round, c),
            Prim::Line(a, b, c, w) => optics::strand(shape, a, b, c, w, false),
            Prim::Arc(at, r, c) => {
                shape.stroke_path(&Path::arc(at, r, -2.6, -0.45), 1.45, LineCap::Round, c)
            }
            Prim::Segmented(at, r, c) => track(shape, at, r, 1., c, true),
            Prim::Dial(d, at, r, c, detail) => shapes::paint(shape, d, at, r, c, detail),
            Prim::Disc(at, r, c) => {
                shape.rounded_rect([at[0] - r, at[1] - r, 2. * r, 2. * r], r, c)
            }
            Prim::Ring(at, r, w, c) => track(shape, at, r, w, c, false),
        };
    }
    shape
}

/// A task's dot. A task that needs the person paints nothing: its amber
/// element sits there.
fn task_dot(out: &mut Vec<Prim>, at: [f32; 2], task: &MapTask, p: &Palette, g: f32) {
    // A computer that cannot be reached: its last-known nodes, dimmed.
    let g = if super::model::unreachable(&task.runs_on) {
        g * 0.4
    } else {
        g
    };
    let ink = |a: f32| optics::line(p).alpha(a * g);
    match task.state {
        MapTaskState::NeedsYou => {}
        MapTaskState::Working => {
            let ice = optics::ice(p).alpha(g);
            out.push(Prim::Arc(at, 7., ice));
            out.push(Prim::Disc(at, TASK_DOT, optics::ground(p)));
            out.push(Prim::Ring(at, TASK_DOT, 2., ice));
            out.push(Prim::Disc(at, TASK_DOT * 0.55, ink(0.9)));
        }
        MapTaskState::NewResult => {
            let mint = optics::mint(p).alpha(g);
            out.push(Prim::Disc(at, TASK_DOT, mint));
            out.push(Prim::Ring(at, TASK_DOT + 3., 1., mint));
        }
        MapTaskState::Done => out.push(Prim::Disc(at, TASK_DOT * 0.8, ink(0.36))),
        MapTaskState::Broken => {
            out.push(Prim::Disc(at, TASK_DOT * 0.8, optics::ground(p)));
            out.push(Prim::Ring(
                at,
                TASK_DOT * 0.8,
                1.25,
                optics::coral(p).alpha(0.9 * g),
            ));
        }
        MapTaskState::Queued | MapTaskState::Limited => {
            out.push(Prim::Disc(at, TASK_DOT * 0.8, optics::ground(p)));
            out.push(Prim::Segmented(at, TASK_DOT * 0.8, ink(0.58)));
        }
    }
    if task.heat.is_some() {
        out.push(Prim::Ring(at, TASK_DOT + 5.5, 1., p.warning.alpha(0.6 * g)));
    }
}

fn project_dot(out: &mut Vec<Prim>, at: [f32; 2], project: &MapProject, p: &Palette, g: f32) {
    let g = if super::model::unreachable(&project.runs_on) {
        g * 0.4
    } else {
        g
    };
    let ink = |a: f32| optics::line(p).alpha(a * g);
    out.push(Prim::Disc(at, PROJECT_DOT, optics::ground(p)));
    match project.state {
        MapProjectState::Planning => {
            out.push(Prim::Ring(at, PROJECT_DOT, 1., ink(0.45)));
            out.push(Prim::Segmented(
                at,
                PROJECT_DOT + 4.,
                optics::ice(p).alpha(0.75 * g),
            ));
        }
        MapProjectState::Open => {
            out.push(Prim::Ring(at, PROJECT_DOT, 2.5, optics::ice(p).alpha(g)));
        }
        MapProjectState::CompleteUnread => {
            out.push(Prim::Ring(at, PROJECT_DOT, 2., ink(1.)));
            out.push(Prim::Disc(at, PROJECT_DOT * 0.6, optics::mint(p).alpha(g)));
            out.push(Prim::Ring(
                at,
                PROJECT_DOT + 3.5,
                1.,
                optics::mint(p).alpha(g),
            ));
        }
        MapProjectState::CompleteRead | MapProjectState::Parked => {
            out.push(Prim::Ring(at, PROJECT_DOT, 1.7, ink(0.66)));
            out.push(Prim::Disc(at, PROJECT_DOT * 0.45, ink(0.3)));
        }
    }
    if project.heat.is_some() {
        out.push(Prim::Ring(
            at,
            PROJECT_DOT + 6.,
            1.,
            p.warning.alpha(0.6 * g),
        ));
    }
}

fn health(pp: &PlacedProfile, p: &Palette) -> Color {
    if pp.needs > 0 {
        p.warning
    } else if pp.working > 0 {
        optics::ice(p)
    } else if pp.fresh > 0 {
        optics::mint(p)
    } else {
        optics::brass(p).mix(optics::line(p), 0.25)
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
    p: &Palette,
    look: Look,
    lit: bool,
    landing: &[String],
) -> Vec<Prim> {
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
    let detail = !(look.dim && !look.flying) && look.level != Level::L0;
    // The graph stands free: no outline round it. Its middle wears the
    // profile's shape (painted last, over the links' inner ends). Busier
    // profiles draw it a little firmer; hover and focus firm it up again.
    let firm: f32 = match pp.size {
        super::layout::Size::Major => 0.95,
        super::layout::Size::Standard => 0.85,
        super::layout::Size::Minor => 0.72,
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
            out.push(Prim::Line(core, at, tint.alpha(0.54 * g), optics::TRUNK));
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
            out.push(Prim::Disc(at, PROJECT_DOT * 0.8, optics::ground(p)));
            out.push(Prim::Ring(at, PROJECT_DOT * 0.8, 1., ink(0.26)));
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
                out.push(Prim::Disc(local(fold.pos), TASK_DOT * 0.7, ink(0.26)));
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
        // Keep its engraving inside the notches.
        CORE_SHAPE_R * 1.15
    } else {
        CORE_SHAPE_R
    };
    let core_r = if far_away { CORE_R * 1.8 } else { CORE_R };
    // The dial keeps its unique silhouette. Calibrate the inner limb
    // against it, leaving the outer notches exclusively for the ledger.
    let brass = optics::brass(p);
    let aura = if pp.needs + pp.working + pp.fresh > 0 {
        tint
    } else {
        optics::ice(p)
    };
    for (scale, alpha) in [(1.48, 0.04), (1.2, 0.07), (0.86, 0.1)] {
        out.push(Prim::Disc(core, shape_r * scale, aura.alpha(alpha * g)));
    }
    out.push(Prim::Disc(core, shape_r * 0.86, optics::ground(p)));
    out.push(Prim::Ring(
        core,
        shape_r * 0.72,
        1.25,
        brass.alpha(0.72 * g),
    ));
    if look.near {
        out.push(Prim::Ring(core, shape_r * 0.54, 1., tint.alpha(0.48 * g)));
        for i in 0..24 {
            let (y, x) = (TAU * i as f32 / 24.).sin_cos();
            let at = |scale: f32| [MID + x * shape_r * scale, MID + y * shape_r * scale];
            let major = i % 6 == 0;
            out.push(Prim::Tick(
                at(if major { 0.52 } else { 0.64 }),
                at(0.72),
                brass.alpha(if major { g } else { 0.52 * g }),
            ));
        }
    }
    out.push(Prim::Dial(
        pp.dial,
        core,
        shape_r,
        tint.alpha(firm.min(1.) * g),
        false,
    ));
    if detail {
        for i in 0..pp.notches {
            let [x, y] = notch_dir(i);
            let at = [MID + x * NOTCH_AT, MID + y * NOTCH_AT];
            out.push(Prim::Tick(
                at,
                [at[0] + x * NOTCH_LEN, at[1] + y * NOTCH_LEN],
                brass.alpha(0.82 * g),
            ));
        }
    }
    if !look.near {
        out.push(Prim::Disc(core, core_r * 1.8, tint.alpha(0.29 * g)));
        out.push(Prim::Disc(core, core_r * 1.15, tint.alpha(g)));
        out.push(Prim::Disc(
            core,
            core_r * 0.65,
            Color::srgb(0xfff1cd).alpha(g),
        ));
    }
    out
}

/// The status line's parts: what needs the person first, in amber.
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
    if pp.working > 0 {
        parts.push((format!("{} working", pp.working), optics::ice(p)));
    }
    let idle = profile
        .projects
        .iter()
        .filter(|project| project.state == MapProjectState::Parked)
        .count();
    if pp.fresh > 0 {
        parts.push((format!("{} new", pp.fresh), optics::mint(p)));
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
    let drawn = Rc::new(prims(pp, profile, p, look, focused || hovered, &landing));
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

    // The name alone, at screen size under the dial: the counts are on
    // focus, in the index and in the accessible tree.
    let name_ink = if look.dim { p.text_muted } else { p.text };
    // Titles stay screen-sized as the seats converge. Leave air for the
    // neighbouring dial's title and the small outward offset of quiet seats.
    let pitch = super::layout::SEAT_PITCH * s.mission.camera.k();
    let width = (pitch * 0.92 - 10.).clamp(42., LABEL_W);
    let size = if focused {
        22.
    } else if look.level == Level::L0 {
        15.5
    } else {
        18.
    };
    // Under what is drawn (a stepped-back neighbour is its dial alone), and
    // under an amber dot that sits low on it.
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
                .font(crate::design::display(size).tracking(-0.2))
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
            let mark = |ink: Color, ring: bool| {
                let dot = el().size(6., 6.).radius(3.);
                if ring {
                    dot.border(1.5, ink)
                } else {
                    dot.fill(ink)
                }
            };
            let counts = [
                (pp.needs, p.warning, false),
                (pp.working, optics::ice(p), true),
                (pp.fresh, optics::mint(p), false),
            ];
            let mut line = row()
                .gap(if width < 90. { 5. } else { 9. })
                .center_y()
                .mt(3.);
            for (n, ink, ring) in counts.into_iter().filter(|(n, _, _)| *n > 0) {
                line = line.child(
                    row().gap(4.).center_y().child(mark(ink, ring)).child(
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

#[test]
fn profile_paint_signature_tracks_attention_even_with_only_the_core_visible() {
    let rt = super::runtime_tests::runtime(super::fixtures::focused);
    let s = &rt.state;
    let mut pp = s.mission.placed.profiles[0].clone();
    let profile = &s.mission.store.map.profiles[pp.index];
    let signature = |pp: &PlacedProfile| {
        let look = Look {
            level: Level::L2,
            dim: false,
            hidden: false,
            flying: false,
            near: true,
        };
        let mut h = std::collections::hash_map::DefaultHasher::new();
        for prim in prims(pp, profile, &s.palette, look, false, &[]) {
            prim.mark(&mut h);
        }
        h.finish()
    };
    pp.needs = 0;
    let before = signature(&pp);
    pp.needs = 1;
    assert_ne!(before, signature(&pp)); // safety: unit test inside #[cfg(test)]
}
