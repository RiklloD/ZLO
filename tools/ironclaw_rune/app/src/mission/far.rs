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

use rune::{Color, El, LineCap, LiveRev, Path, Shape, TextStyle, col, el, row, text};
use zlo_client::mission::{MapProfile, MapProject, MapProjectState, MapTask, MapTaskState};

use super::camera::{HALF, Level};
use super::layout::{PlacedProfile, RING_R};
use super::optics;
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
    Segmented([f32; 2], f32, Color),
    Dial(f32, Color),
    Arc([f32; 2], f32, Color),
    Tick([f32; 2], [f32; 2], Color),
    Line([f32; 2], [f32; 2], Color),
    Disc([f32; 2], f32, Color),
    Ring([f32; 2], f32, f32, Color),
}

impl Prim {
    fn mark(&self, h: &mut impl Hasher) {
        let mut put = |values: &[f32]| values.iter().for_each(|v| v.to_bits().hash(h));
        match self {
            Self::Segmented(at, r, c) => put(&[3., at[0], at[1], *r, c.r, c.g, c.b, c.a]),
            Self::Dial(r, c) => put(&[4., *r, c.r, c.g, c.b, c.a]),
            Self::Arc(at, r, c) => put(&[5., at[0], at[1], *r, c.r, c.g, c.b, c.a]),
            Self::Tick(a, b, c) => put(&[6., a[0], a[1], b[0], b[1], c.r, c.g, c.b, c.a]),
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
            Prim::Line(a, b, c) => optics::filament(shape, a, b, c),
            Prim::Arc(at, r, c) => {
                shape.stroke_path(&Path::arc(at, r, -2.6, -0.45), 1.45, LineCap::Round, c)
            }
            Prim::Segmented(at, r, c) => track(shape, at, r, 1., c, true),
            Prim::Dial(r, c) => {
                shape = track(shape, [MID, MID], r * 0.5, 0.85, c.alpha(c.a * 0.23), false);
                for i in 0..36 {
                    let a = i as f32 * TAU / 36.;
                    let point = |d: f32| [MID + d * a.cos(), MID + d * a.sin()];
                    let major = i % 9 == 0;
                    shape = shape.segment(
                        point(r - if major { 9. } else { 5. }),
                        point(r - 2.),
                        if major { 1.5 } else { 1. },
                        LineCap::Round,
                        if major { c } else { c.alpha(c.a * 0.46) },
                    );
                }
                shape
            }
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
    let ink = |a: f32| p.text.alpha(a * g);
    match task.state {
        MapTaskState::NeedsYou => {}
        MapTaskState::Working => {
            let ice = optics::ice(p).alpha(g);
            out.push(Prim::Disc(at, 8., ice.alpha(0.16 * g)));
            out.push(Prim::Arc(at, 7., ice));
            out.push(Prim::Disc(at, TASK_DOT, p.bg));
            out.push(Prim::Ring(at, TASK_DOT, 1.25, ice));
            out.push(Prim::Disc(at, TASK_DOT * 0.55, ink(0.9)));
        }
        MapTaskState::NewResult => {
            let mint = optics::mint(p).alpha(g);
            out.push(Prim::Disc(at, 10., mint.alpha(0.16 * g)));
            out.push(Prim::Disc(at, TASK_DOT, mint));
            out.push(Prim::Ring(at, TASK_DOT + 3., 1., mint));
        }
        MapTaskState::Done => out.push(Prim::Disc(at, TASK_DOT * 0.8, ink(0.36))),
        MapTaskState::Queued | MapTaskState::Limited | MapTaskState::Broken => {
            out.push(Prim::Disc(at, TASK_DOT * 0.8, p.bg));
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
    let ink = |a: f32| p.text.alpha(a * g);
    out.push(Prim::Disc(at, PROJECT_DOT, p.bg));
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
            out.push(Prim::Ring(at, PROJECT_DOT, 1.4, optics::ice(p).alpha(g)));
        }
        MapProjectState::CompleteUnread => {
            out.push(Prim::Ring(at, PROJECT_DOT, 1.25, ink(1.)));
            out.push(Prim::Disc(at, PROJECT_DOT * 0.6, optics::mint(p).alpha(g)));
            out.push(Prim::Ring(
                at,
                PROJECT_DOT + 3.5,
                1.,
                optics::mint(p).alpha(g),
            ));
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

fn health(pp: &PlacedProfile, p: &Palette) -> Color {
    if pp.needs > 0 {
        p.warning
    } else if pp.working > 0 {
        optics::ice(p)
    } else if pp.fresh > 0 {
        optics::mint(p)
    } else {
        p.text_muted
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
    let tint = health(pp, p);
    let detail = !look.dim && look.level != Level::L0;
    if detail {
        out.push(Prim::Dial(
            pp.radius,
            p.text.mix(tint, 0.48).alpha(g * 0.39),
        ));
        out.push(Prim::Ring(core, 8.5, 1., tint.alpha(0.66 * g)));
    }
    let tree = look.level != Level::L0 && !look.near;
    // A neighbour that stepped back is a ring, a core and its projects:
    // its tasks would be faint specks, most of them off the stage, and
    // they are most of what a profile paints.
    let tasks = tree && !look.dim;
    if tree {
        for pj in &pp.projects {
            let at = local(pj.pos);
            if tasks {
                out.push(Prim::Line(core, at, optics::ice(p).alpha(0.48 * g)));
            }
            if !tasks {
                continue;
            }
            for pt in &pj.tasks {
                if let Some(task) = profile
                    .projects
                    .get(pj.index)
                    .and_then(|pr| pr.tasks.get(pt.index))
                {
                    let c = optics::thread(p, task.state);
                    out.push(Prim::Line(at, local(pt.pos), c.alpha(c.a * g)));
                }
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
            if tasks {
                project_dot(&mut out, local(pj.pos), project, p, g);
            } else {
                out.push(Prim::Disc(local(pj.pos), PROJECT_DOT, ink(0.62)));
            }
        }
    }
    // The core, and one notch for each project settled lately.
    let core_r = if look.level == Level::L0 {
        CORE_R * 1.8
    } else {
        CORE_R
    };
    if detail {
        for i in 0..pp.notches {
            let a = i as f32 / 18. * TAU - TAU / 4.;
            let at = [MID + a.cos() * NOTCH_AT, MID + a.sin() * NOTCH_AT];
            out.push(Prim::Tick(
                at,
                [at[0] + a.cos() * 3., at[1] + a.sin() * 3.],
                ink(0.85),
            ));
        }
    }
    if !look.near {
        out.push(Prim::Disc(core, core_r, ink(0.92)));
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
        parts.push((format!("{} working", pp.working), p.text_muted));
    }
    if pp.fresh > 0 {
        parts.push((format!("{} new", pp.fresh), optics::mint(p)));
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
        p.text.alpha(0.19)
    };
    let (r, to) = (pp.radius, id.clone());
    let hue = health(pp, p);
    let strength = g * if p.light { 0.13 } else { 0.17 };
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
        .radial_gradient(
            [0.5, 0.5],
            r,
            [
                (0., hue.alpha(strength * 3.2)),
                (0.09, hue.alpha(strength * 1.85)),
                (0.22, hue.alpha(strength * 0.82)),
                (0.48, hue.alpha(strength * 0.39)),
                (1., hue.alpha(0.)),
            ],
        )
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
        let font = TextStyle::new(12., 400.).features("'tnum' 1");
        let mut line = row().gap(6.).center_y();
        for (n, (words, ink)) in parts.into_iter().enumerate() {
            if n > 0 {
                line = line.child(text("·").font(font).color(p.text_faint));
            }
            line = line.child(text(words).font(font).color(ink));
        }
        block = block.child(line);
    }
    let mut out = vec![ring, canvas];
    // The sheen of work: one arc of light on the dial of a profile whose
    // agents are working, sweeping it slowly while the map breathes.
    if pp.working > 0 && !look.dim && !look.near && look.level != Level::L0 {
        out.push(
            super::motion::sheen(
                format!("mc-dial-sheen-{id}"),
                2. * r,
                1.6,
                optics::ice(p).alpha(0.9 * g),
                0.9 + pp.index as f32 * 1.7,
                9. + f64::from(pp.index as u8 % 3) * 1.5,
                super::ambient(s),
            )
            .pin(
                Some(HALF + pp.center[0] - r),
                Some(HALF + pp.center[1] - r),
                None,
                None,
            ),
        );
    }
    if !look.unnamed {
        out.push(block);
    }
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
            near: true,
            unnamed: false,
        };
        let mut h = std::collections::hash_map::DefaultHasher::new();
        for prim in prims(pp, profile, &s.palette, look) {
            prim.mark(&mut h);
        }
        h.finish()
    };
    pp.needs = 0;
    let before = signature(&pp);
    pp.needs = 1;
    assert_ne!(before, signature(&pp)); // safety: unit test inside #[cfg(test)]
}
