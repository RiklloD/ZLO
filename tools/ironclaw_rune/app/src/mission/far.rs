//! The far tier: a whole profile as one painted shape.
//!
//! Used at L0 and L1 and for every profile but the focused one at L2. The
//! core, its notches, the links and every project and task dot are one
//! `Shape` on one element, repainted only when that profile's content, the
//! level or the palette changes (`El::shape_with_live`, bumped from a
//! signature of what it draws). The ring is an element so the profile takes
//! hover and a press; the name and status line are a screen-sized block so
//! they stay crisp at any zoom. Amber "needs you" dots are not painted here:
//! they are real elements at every level (`mission::attention_dots`).

use std::cell::RefCell;
use std::collections::HashMap;
use std::f32::consts::TAU;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use rune::{Color, El, LineCap, LiveRev, Shape, TextStyle, col, el, row, text};
use zlo_client::mission::{MapProfile, MapProject, MapProjectState, MapTask, MapTaskState};

use super::camera::{HALF, Level};
use super::layout::{PlacedProfile, RING_R};
use crate::design::Palette;
use crate::state::State;

/// Room round the ring inside a profile's canvas.
const PAD: f32 = 30.;
/// The canvas's side and its middle.
pub const BOX: f32 = 2. * (RING_R + PAD);
const MID: f32 = BOX / 2.;
/// The label block under a ring.
const LABEL_W: f32 = 280.;

/// World-point radii of what is painted.
pub const CORE_R: f32 = 4.5;
const PROJECT_DOT: f32 = 6.;
const TASK_DOT: f32 = 4.;
const NOTCH_R: f32 = 1.2;
const NOTCH_AT: f32 = 13.;

/// How a profile is drawn this frame.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Look {
    pub level: Level,
    /// Another profile is focused: this one steps back.
    pub dim: bool,
    /// This profile's nodes are real elements (`near`): paint the core only.
    pub near: bool,
    /// Its name would be cut by the stage's edge: it is left out.
    pub unnamed: bool,
}

/// One thing the shape draws, in the canvas's own points.
#[derive(Clone, Copy)]
enum Prim {
    Line([f32; 2], [f32; 2], Color),
    Disc([f32; 2], f32, Color),
    Ring([f32; 2], f32, f32, Color),
}

impl Prim {
    fn mark(&self, h: &mut impl Hasher) {
        let mut put = |values: &[f32]| values.iter().for_each(|v| v.to_bits().hash(h));
        match self {
            Self::Line(a, b, c) => put(&[0., a[0], a[1], b[0], b[1], c.r, c.g, c.b, c.a]),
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

fn circle(at: [f32; 2], r: f32) -> Vec<[f32; 2]> {
    let n = ((r * 2.4) as usize).clamp(10, 96);
    (0..n)
        .map(|i| {
            let a = i as f32 / n as f32 * TAU;
            [at[0] + a.cos() * r, at[1] + a.sin() * r]
        })
        .collect()
}

fn paint(prims: &[Prim], mut shape: Shape) -> Shape {
    for prim in prims {
        shape = match *prim {
            Prim::Line(a, b, c) => shape.segment(a, b, 1., LineCap::Butt, c),
            Prim::Disc(at, r, c) => shape.fill(circle(at, r), c),
            Prim::Ring(at, r, w, c) => shape.stroke_with(circle(at, r), true, w, LineCap::Butt, c),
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
    let ink = |a: f32| p.text.alpha(a * g);
    match task.state {
        MapTaskState::NeedsYou => {}
        MapTaskState::Working => {
            out.push(Prim::Disc(at, TASK_DOT, p.bg));
            out.push(Prim::Ring(at, TASK_DOT, 1.25, ink(0.8)));
            out.push(Prim::Disc(at, TASK_DOT * 0.4, ink(0.9)));
        }
        MapTaskState::NewResult => {
            out.push(Prim::Disc(at, TASK_DOT, ink(1.)));
            out.push(Prim::Ring(at, TASK_DOT + 3., 1., ink(0.9)));
        }
        MapTaskState::Done => out.push(Prim::Disc(at, TASK_DOT * 0.8, ink(0.36))),
        MapTaskState::Queued | MapTaskState::Limited | MapTaskState::Broken => {
            out.push(Prim::Disc(at, TASK_DOT * 0.8, p.bg));
            out.push(Prim::Ring(at, TASK_DOT * 0.8, 1., ink(0.4)));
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
    let ink = |a: f32| p.text.alpha(a * g);
    out.push(Prim::Disc(at, PROJECT_DOT, p.bg));
    match project.state {
        MapProjectState::Planning => {
            out.push(Prim::Ring(at, PROJECT_DOT, 1., ink(0.45)));
            out.push(Prim::Ring(at, PROJECT_DOT + 4., 1., ink(0.3)));
        }
        MapProjectState::Open => {
            out.push(Prim::Ring(at, PROJECT_DOT, 1.25, ink(0.7)));
        }
        MapProjectState::CompleteUnread => {
            out.push(Prim::Ring(at, PROJECT_DOT, 1.25, ink(1.)));
            out.push(Prim::Disc(at, PROJECT_DOT * 0.45, ink(1.)));
            out.push(Prim::Ring(at, PROJECT_DOT + 3.5, 1., ink(0.9)));
        }
        MapProjectState::CompleteRead | MapProjectState::Parked => {
            out.push(Prim::Ring(at, PROJECT_DOT, 1., ink(0.3)));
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

/// Everything the profile's shape draws.
fn prims(pp: &PlacedProfile, profile: &MapProfile, p: &Palette, look: Look) -> Vec<Prim> {
    let g = if look.dim {
        0.22
    } else if pp.dormant {
        0.5
    } else {
        1.
    };
    let local = |at: [f32; 2]| [at[0] - pp.center[0] + MID, at[1] - pp.center[1] + MID];
    let ink = |a: f32| p.text.alpha(a * g);
    let core = [MID, MID];
    let mut out = Vec::new();
    let tree = look.level != Level::L0 && !look.near;
    // A neighbour that stepped back is a ring, a core and its projects:
    // its tasks would be faint specks, most of them off the stage, and
    // they are most of what a profile paints.
    let tasks = tree && !look.dim;
    if tree {
        for pj in &pp.projects {
            let at = local(pj.pos);
            out.push(Prim::Line(core, at, ink(0.2)));
            if !tasks {
                continue;
            }
            for pt in &pj.tasks {
                out.push(Prim::Line(at, local(pt.pos), ink(0.15)));
            }
            if let Some(fold) = &pj.folded {
                out.push(Prim::Line(at, local(fold.pos), ink(0.1)));
            }
        }
        for group in pp.more.iter().chain(&pp.parked) {
            let at = local(group.pos);
            out.push(Prim::Line(core, at, ink(0.1)));
            out.push(Prim::Disc(at, PROJECT_DOT * 0.8, p.bg));
            out.push(Prim::Ring(at, PROJECT_DOT * 0.8, 1., ink(0.26)));
        }
        for pj in &pp.projects {
            let Some(project) = profile.projects.get(pj.index) else {
                continue;
            };
            if tasks {
                for pt in &pj.tasks {
                    if let Some(task) = project.tasks.get(pt.index) {
                        task_dot(&mut out, local(pt.pos), task, p, g);
                    }
                }
                if let Some(fold) = &pj.folded {
                    out.push(Prim::Disc(local(fold.pos), TASK_DOT * 0.7, ink(0.26)));
                }
            }
            project_dot(&mut out, local(pj.pos), project, p, g);
        }
    }
    // The core, and one notch for each project settled lately.
    let core_r = if look.level == Level::L0 {
        CORE_R * 1.8
    } else {
        CORE_R
    };
    if look.level != Level::L0 {
        for i in 0..pp.notches {
            let a = i as f32 / 18. * TAU - TAU / 4.;
            let at = [MID + a.cos() * NOTCH_AT, MID + a.sin() * NOTCH_AT];
            out.push(Prim::Disc(at, NOTCH_R, ink(0.5)));
        }
    }
    out.push(Prim::Disc(core, core_r, ink(0.92)));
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
        parts.push((format!("{} working", pp.working), p.text_muted));
    }
    if pp.fresh > 0 {
        parts.push((format!("{} new", pp.fresh), p.text));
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
pub fn profile(s: &State, pp: &PlacedProfile, profile: &MapProfile, look: Look) -> Vec<El> {
    let p = &s.palette;
    let id = &pp.profile_id;
    let focused = s.mission.focus.as_deref() == Some(id.as_str());
    let hovered = s.mission.hover_profile.as_deref() == Some(id.as_str());
    let g: f32 = if look.dim {
        0.3
    } else if pp.dormant {
        0.6
    } else {
        1.
    };

    // The ring: the profile's hit target. Its border stays one point wide.
    let ring_ink = if focused || hovered {
        p.border_strong
    } else {
        p.border
    };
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
        .border(1., ring_ink.alpha(ring_ink.a * g.max(0.5)))
        .hover_border(p.border_strong)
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
    let drawn = Rc::new(prims(pp, profile, p, look));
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
        .shape_with_live(&rev, move |_, _, shape| paint(&drawn, shape));

    // The name and one line of status, at screen size under the ring.
    let name_ink = if look.dim { p.text_muted } else { p.text };
    let mut block = col()
        .key(format!("mc-label-{id}"))
        .pin(
            Some(HALF + pp.center[0] - LABEL_W / 2.),
            Some(HALF + pp.center[1] + r + 8.),
            None,
            None,
        )
        .w(LABEL_W)
        .origin(0.5, 0.)
        // Up close the lowest tasks' names sit under the ring: the
        // profile's own name steps down past them.
        .pt(if look.near { 44. } else { 0. })
        .screen_box(true)
        .inert()
        .items_center()
        .gap(2.)
        .opacity(g)
        .child(
            text(profile.display_name.clone())
                .font(TextStyle::new(13., 600.))
                .color(name_ink)
                .truncate(),
        );
    // From furthest away a profile is a ring and a name; the amber dots
    // still say where the person is needed.
    if !look.dim && look.level != Level::L0 {
        let parts = status(pp, profile, p);
        block = block.child(
            row().gap(10.).children(
                parts
                    .into_iter()
                    .map(|(line, ink)| text(line).font(TextStyle::new(12., 400.)).color(ink)),
            ),
        );
    }
    if look.unnamed {
        return vec![ring, canvas];
    }
    vec![ring, canvas, block]
}
