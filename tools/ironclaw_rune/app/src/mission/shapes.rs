//! The ten dial designs a profile can wear. A profile keeps its dial: the
//! default comes from its id (and is stored the first time it is seen, so
//! two profiles rarely share one), and the person changes it from the
//! command menu ("Dial shape"). Dials never change by themselves.
//!
//! A dial is drawn around the polar positions of a profile's projects and
//! tasks; it never moves them. Every outline but the diamond's keeps its
//! inner edge at or outside the radius it is given, so nothing the layout
//! puts inside the ring falls outside the dial. [`paint`] is the one entry point, for the
//! far tier and for anyone else who draws a profile's dial.

use std::f32::consts::{FRAC_PI_2, PI, TAU};

use rune::{Color, LineCap, Shape};

/// The ten dials, in the order the menu and the `mission-shapes` scene list
/// them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Dial {
    /// A plain circle with four cardinal ticks.
    Halo,
    /// A rounded square (a superellipse).
    Tile,
    /// A flat-topped hexagon with a bead on every vertex.
    Hex,
    /// An octagon with short inner ticks on its corners.
    Octa,
    /// Twelve arcs with open gaps between them.
    Segments,
    /// Two concentric rings, the inner one fine.
    Twin,
    /// A ring broken in three places, each break marked inward.
    Notch,
    /// Four corner brackets: a frame with no sides.
    Brackets,
    /// Two crossed ellipses round the core.
    Orbit,
    /// A square stood on its corner.
    Diamond,
}

pub const ALL: [Dial; 10] = [
    Dial::Halo,
    Dial::Tile,
    Dial::Hex,
    Dial::Octa,
    Dial::Segments,
    Dial::Twin,
    Dial::Notch,
    Dial::Brackets,
    Dial::Orbit,
    Dial::Diamond,
];

/// How far past its radius a dial may reach (the diamond's corners): what
/// a canvas that paints one must leave round it.
pub const REACH: f32 = 1.24;

impl Dial {
    pub fn name(self) -> &'static str {
        match self {
            Self::Halo => "Halo",
            Self::Tile => "Tile",
            Self::Hex => "Hex",
            Self::Octa => "Octagon",
            Self::Segments => "Segments",
            Self::Twin => "Twin",
            Self::Notch => "Notch",
            Self::Brackets => "Brackets",
            Self::Orbit => "Orbit",
            Self::Diamond => "Diamond",
        }
    }

    pub fn index(self) -> usize {
        ALL.iter().position(|d| *d == self).unwrap_or(0)
    }

    pub fn from_index(i: usize) -> Option<Self> {
        ALL.get(i).copied()
    }

    /// How far below its middle a dial of radius `r` reaches: where its
    /// name can start.
    pub fn below(self, r: f32) -> f32 {
        let t = (r * 0.07).clamp(3., 9.);
        match self {
            Self::Halo => r + 2. + t * 1.1,
            Self::Tile => r * 1.02,
            Self::Twin => r + 5.,
            Self::Brackets => r * 1.04,
            Self::Orbit => r * 1.065,
            Self::Diamond => r * 0.86 * std::f32::consts::SQRT_2,
            _ => r,
        }
    }

    /// The dial after this one, for the menu's "next dial".
    pub fn next(self) -> Self {
        ALL[(self.index() + 1) % ALL.len()]
    }

    /// The dial a profile id leans to: FNV-1a over its bytes, so it is the
    /// same on every run and every computer.
    pub fn preferred(profile_id: &str) -> usize {
        let mut h: u32 = 0x811c_9dc5;
        for b in profile_id.bytes() {
            h ^= u32::from(b);
            h = h.wrapping_mul(0x0100_0193);
        }
        (h % ALL.len() as u32) as usize
    }
}

fn polar(at: [f32; 2], r: f32, a: f32) -> [f32; 2] {
    [at[0] + r * a.cos(), at[1] + r * a.sin()]
}

/// A polyline through `pts`, closed when `closed`.
fn poly(mut shape: Shape, pts: &[[f32; 2]], w: f32, c: Color, closed: bool) -> Shape {
    let n = pts.len();
    let edges = if closed { n } else { n.saturating_sub(1) };
    for i in 0..edges {
        shape = shape.segment(pts[i], pts[(i + 1) % n], w, LineCap::Round, c);
    }
    shape
}

/// An arc from `a0` to `a1` (radians, clockwise on screen) as chords.
fn arc(shape: Shape, at: [f32; 2], r: f32, a0: f32, a1: f32, w: f32, c: Color) -> Shape {
    let span = (a1 - a0).abs();
    let n = ((r * span / 12.).ceil() as usize).clamp(2, 32);
    let pts: Vec<[f32; 2]> = (0..=n)
        .map(|i| polar(at, r, a0 + (a1 - a0) * i as f32 / n as f32))
        .collect();
    poly(shape, &pts, w, c, false)
}

/// How many chords a closed curve of radius `r` takes: enough to read
/// round at its size, and no more (each chord is one instance to draw).
fn chords(r: f32, most: usize) -> usize {
    ((r * TAU / 14.).ceil() as usize).clamp(8, most)
}

fn circle(shape: Shape, at: [f32; 2], r: f32, w: f32, c: Color) -> Shape {
    let n = chords(r, 48);
    let pts: Vec<[f32; 2]> = (0..n)
        .map(|i| polar(at, r, i as f32 * TAU / n as f32))
        .collect();
    poly(shape, &pts, w, c, true)
}

/// A regular polygon whose sides are `r` from the middle, its first vertex
/// at angle `turn`.
fn regular(at: [f32; 2], r: f32, sides: usize, turn: f32) -> Vec<[f32; 2]> {
    let outer = r / (PI / sides as f32).cos();
    (0..sides)
        .map(|i| polar(at, outer, turn + i as f32 * TAU / sides as f32))
        .collect()
}

/// A tick from radius `r0` to `r1` at angle `a`.
fn tick(shape: Shape, at: [f32; 2], r0: f32, r1: f32, a: f32, w: f32, c: Color) -> Shape {
    shape.segment(polar(at, r0, a), polar(at, r1, a), w, LineCap::Round, c)
}

fn bead(shape: Shape, at: [f32; 2], d: f32, c: Color) -> Shape {
    shape.rounded_rect([at[0] - d / 2., at[1] - d / 2., d, d], d / 2., c)
}

/// Paint dial `dial` round `at` with its inner edge at `r`. `ink` is the
/// outline's colour; `detail` adds the dial's own tick or bead pattern
/// (left out far away, where only the silhouette reads). Line widths are
/// in the shape's points, so they follow the camera's screen scaling.
pub fn paint(
    mut shape: Shape,
    dial: Dial,
    at: [f32; 2],
    r: f32,
    ink: Color,
    detail: bool,
) -> Shape {
    let w = if r < 30. { 1.1 } else { 1.35 };
    let soft = ink.alpha(ink.a * 0.5);
    let fine = ink.alpha(ink.a * 0.32);
    // Ticks scale with the dial but never vanish on a small one.
    let t = (r * 0.07).clamp(3., 9.);
    match dial {
        Dial::Halo => {
            shape = circle(shape, at, r, w, ink);
            for i in 0..4 {
                let a = i as f32 * FRAC_PI_2 - FRAC_PI_2;
                shape = tick(shape, at, r + 2., r + 2. + t * 1.1, a, w * 1.2, ink);
            }
            if detail {
                for i in 0..24 {
                    if i % 6 != 0 {
                        let a = i as f32 * TAU / 24. - FRAC_PI_2;
                        shape = tick(shape, at, r - t * 0.55, r - 1.5, a, 0.9, fine);
                    }
                }
            }
        }
        Dial::Tile => {
            // |x|^4 + |y|^4 = s^4, sized so its sides are `r` out.
            let s = r * 1.02;
            let n = chords(r, 40).div_ceil(4) * 4;
            let pts: Vec<[f32; 2]> = (0..n)
                .map(|i| {
                    let a = i as f32 * TAU / n as f32;
                    let (c, si) = (a.cos(), a.sin());
                    let x = s * c.signum() * c.abs().sqrt();
                    let y = s * si.signum() * si.abs().sqrt();
                    [at[0] + x, at[1] + y]
                })
                .collect();
            shape = poly(shape, &pts, w, ink, true);
            if detail {
                // A short rule at the middle of each side.
                for i in 0..4 {
                    let a = i as f32 * FRAC_PI_2;
                    shape = tick(shape, at, s - t, s - 1.5, a, w, soft);
                }
            }
        }
        Dial::Hex => {
            let pts = regular(at, r, 6, 0.);
            shape = poly(shape, &pts, w, ink, true);
            for p in &pts {
                shape = bead(shape, *p, if detail { 4.5 } else { 3.5 }, ink);
            }
        }
        Dial::Octa => {
            let pts = regular(at, r, 8, PI / 8.);
            shape = poly(shape, &pts, w, ink, true);
            if detail {
                for i in 0..8 {
                    let a = PI / 8. + i as f32 * TAU / 8.;
                    let outer = r / (PI / 8.).cos();
                    shape = tick(shape, at, outer - t * 1.2, outer - 2., a, w, soft);
                }
            }
        }
        Dial::Segments => {
            let n = 12;
            let gap = 0.11;
            for i in 0..n {
                let a0 = i as f32 * TAU / n as f32 - FRAC_PI_2 + gap;
                let a1 = (i + 1) as f32 * TAU / n as f32 - FRAC_PI_2 - gap;
                shape = arc(shape, at, r, a0, a1, w * 1.5, ink);
            }
        }
        Dial::Twin => {
            shape = circle(shape, at, r + 5., w, ink);
            shape = circle(shape, at, r - 3., 0.9, soft);
            if detail {
                for i in 0..12 {
                    let a = i as f32 * TAU / 12. - FRAC_PI_2;
                    shape = tick(shape, at, r - 3., r + 5., a, 0.9, soft);
                }
            }
        }
        Dial::Notch => {
            let gap = 0.2;
            for i in 0..3 {
                let mid = i as f32 * TAU / 3. - FRAC_PI_2;
                shape = arc(shape, at, r, mid + gap, mid + TAU / 3. - gap, w, ink);
                // The break's two lips turn inward.
                for side in [-1f32, 1.] {
                    let a = mid + side * gap;
                    shape = tick(shape, at, r - t * 1.3, r, a, w, ink);
                }
            }
            if detail {
                for i in 0..3 {
                    let a = i as f32 * TAU / 3. - FRAC_PI_2 + TAU / 6.;
                    shape = tick(shape, at, r - t, r - 2., a, 0.9, soft);
                }
            }
        }
        Dial::Brackets => {
            let s = r * 1.04;
            let arm = s * 0.42;
            for (sx, sy) in [(-1f32, -1f32), (1., -1.), (1., 1.), (-1., 1.)] {
                let corner = [at[0] + sx * s, at[1] + sy * s];
                shape = poly(
                    shape,
                    &[
                        [corner[0] - sx * arm, corner[1]],
                        corner,
                        [corner[0], corner[1] - sy * arm],
                    ],
                    w * 1.4,
                    ink,
                    false,
                );
            }
            if detail {
                shape = circle(shape, at, r * 0.98, 0.8, fine);
            }
        }
        Dial::Orbit => {
            // Two ellipses crossed at sixty degrees, each `r` along its
            // short axis: everything inside `r` stays inside both.
            let (a_r, b_r) = (r * 1.24, r);
            let n = chords(r * 1.1, 44);
            for tilt in [PI / 6., -PI / 6.] {
                let (st, ct) = tilt.sin_cos();
                let pts: Vec<[f32; 2]> = (0..n)
                    .map(|i| {
                        let t = i as f32 * TAU / n as f32;
                        let (x, y) = (a_r * t.cos(), b_r * t.sin());
                        [at[0] + x * ct - y * st, at[1] + x * st + y * ct]
                    })
                    .collect();
                shape = poly(shape, &pts, w, ink, true);
            }
            if detail {
                shape = bead(shape, polar(at, r, -FRAC_PI_2), 4.5, ink);
            }
        }
        Dial::Diamond => {
            // Corners at 1.22 r, so it stays clear of the names round it;
            // its sides cut inside the ring only on the diagonals, between
            // the slots, where at most a far task's dot sits on the line.
            let pts = regular(at, r * 0.86, 4, -FRAC_PI_2);
            shape = poly(shape, &pts, w, ink, true);
            if detail {
                let inner = regular(at, r * 0.79, 4, -FRAC_PI_2);
                for (o, i) in pts.iter().zip(&inner) {
                    shape = shape.segment(*o, *i, w, LineCap::Round, soft);
                }
            }
        }
    }
    shape
}

/// The strokes of dial `dial` round `at` with its inner edge at `r`, as
/// straight segments: what a name must not lie across. The same geometry
/// [`paint`] draws (its outline and the ticks that stand off it), without
/// the faint detail inside.
pub fn outline(dial: Dial, at: [f32; 2], r: f32) -> Vec<[[f32; 2]; 2]> {
    let t = (r * 0.07).clamp(3., 9.);
    let mut out: Vec<[[f32; 2]; 2]> = Vec::new();
    let ring = |pts: &[[f32; 2]], closed: bool, out: &mut Vec<[[f32; 2]; 2]>| {
        let n = pts.len();
        let edges = if closed { n } else { n.saturating_sub(1) };
        out.extend((0..edges).map(|i| [pts[i], pts[(i + 1) % n]]));
    };
    let round = |r: f32, a0: f32, a1: f32| -> Vec<[f32; 2]> {
        let n = ((r * (a1 - a0).abs() / 12.).ceil() as usize).clamp(2, 48);
        (0..=n)
            .map(|i| polar(at, r, a0 + (a1 - a0) * i as f32 / n as f32))
            .collect()
    };
    match dial {
        Dial::Halo => {
            ring(&round(r, 0., TAU), false, &mut out);
            for i in 0..4 {
                let a = i as f32 * FRAC_PI_2 - FRAC_PI_2;
                out.push([polar(at, r + 2., a), polar(at, r + 2. + t * 1.1, a)]);
            }
        }
        Dial::Tile => {
            let s = r * 1.02;
            let pts: Vec<[f32; 2]> = (0..40)
                .map(|i| {
                    let a = i as f32 * TAU / 40.;
                    let (c, si) = (a.cos(), a.sin());
                    [
                        at[0] + s * c.signum() * c.abs().sqrt(),
                        at[1] + s * si.signum() * si.abs().sqrt(),
                    ]
                })
                .collect();
            ring(&pts, true, &mut out);
        }
        Dial::Hex => ring(&regular(at, r, 6, 0.), true, &mut out),
        Dial::Octa => ring(&regular(at, r, 8, PI / 8.), true, &mut out),
        Dial::Segments => {
            for i in 0..12 {
                let a0 = i as f32 * TAU / 12. - FRAC_PI_2 + 0.11;
                let a1 = (i + 1) as f32 * TAU / 12. - FRAC_PI_2 - 0.11;
                ring(&round(r, a0, a1), false, &mut out);
            }
        }
        Dial::Twin => {
            ring(&round(r + 5., 0., TAU), false, &mut out);
            ring(&round(r - 3., 0., TAU), false, &mut out);
        }
        Dial::Notch => {
            for i in 0..3 {
                let mid = i as f32 * TAU / 3. - FRAC_PI_2;
                ring(&round(r, mid + 0.2, mid + TAU / 3. - 0.2), false, &mut out);
                for side in [-1f32, 1.] {
                    let a = mid + side * 0.2;
                    out.push([polar(at, r - t * 1.3, a), polar(at, r, a)]);
                }
            }
        }
        Dial::Brackets => {
            let s = r * 1.04;
            let arm = s * 0.42;
            for (sx, sy) in [(-1f32, -1f32), (1., -1.), (1., 1.), (-1., 1.)] {
                let c = [at[0] + sx * s, at[1] + sy * s];
                out.push([[c[0] - sx * arm, c[1]], c]);
                out.push([c, [c[0], c[1] - sy * arm]]);
            }
        }
        Dial::Orbit => {
            let (a_r, b_r) = (r * 1.24, r);
            for tilt in [PI / 6., -PI / 6.] {
                let (st, ct) = tilt.sin_cos();
                let pts: Vec<[f32; 2]> = (0..44)
                    .map(|i| {
                        let t = i as f32 * TAU / 44.;
                        let (x, y) = (a_r * t.cos(), b_r * t.sin());
                        [at[0] + x * ct - y * st, at[1] + x * st + y * ct]
                    })
                    .collect();
                ring(&pts, true, &mut out);
            }
        }
        Dial::Diamond => ring(&regular(at, r * 0.86, 4, -FRAC_PI_2), true, &mut out),
    }
    out
}

/// Whether any of `strokes` runs through `rect` (`[x0, y0, x1, y1]`).
pub fn strikes(strokes: &[[[f32; 2]; 2]], rect: [f32; 4]) -> bool {
    strokes.iter().any(|[a, b]| segment_hits(*a, *b, rect))
}

/// Whether the segment `a`–`b` touches `rect` (Liang–Barsky clipping).
fn segment_hits(a: [f32; 2], b: [f32; 2], rect: [f32; 4]) -> bool {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let (mut t0, mut t1) = (0f32, 1f32);
    for (p, q) in [
        (-dx, a[0] - rect[0]),
        (dx, rect[2] - a[0]),
        (-dy, a[1] - rect[1]),
        (dy, rect[3] - a[1]),
    ] {
        if p == 0. {
            if q < 0. {
                return false;
            }
        } else {
            let t = q / p;
            if p < 0. {
                t0 = t0.max(t);
            } else {
                t1 = t1.min(t);
            }
            if t0 > t1 {
                return false;
            }
        }
    }
    true
}

/// The cell index (seat) at `at` in a one-section map, for the scenes.
fn seat_at(at: [f32; 2]) -> usize {
    let cells = super::layout::section_cells(&super::layout::cells(), 0, 1);
    cells
        .iter()
        .position(|c| (c[0] - at[0]).abs() < 1. && (c[1] - at[1]).abs() < 1.)
        .unwrap_or(0)
}

/// `mission-shapes` (`small`: false) and `mission-shapes-small`: the ten
/// dials side by side under their names, five a row, busy (the full ring
/// with its work) or quiet (the smallest ring), for choosing between them.
pub fn scene(s: &mut crate::state::State, small: bool) {
    use super::fixtures::{profile, project, task};
    use super::layout::{ROW_PITCH, SEAT_PITCH};
    use zlo_client::mission::{MapProjectState, MapTaskState, MissionMap};
    super::fixtures::crowded(s);
    let mut profiles = Vec::new();
    s.prefs.mission_seats.clear();
    s.prefs.mission_dials.clear();
    s.prefs.mission_sizes.clear();
    s.prefs.mission_slots.clear();
    for (i, dial) in ALL.iter().enumerate() {
        let id = format!("dial-{i}");
        let projects = if small {
            Vec::new()
        } else {
            (0..2)
                .map(|j| {
                    let pid = format!("{id}-p{j}");
                    let tasks = (0..3)
                        .map(|t| {
                            let state = if t == 1 {
                                MapTaskState::NewResult
                            } else {
                                MapTaskState::Working
                            };
                            task(&format!("{pid}-t{t}"), "Task", state)
                        })
                        .collect();
                    project(&pid, "Project", MapProjectState::Open, tasks)
                })
                .collect()
        };
        let row = (i / 5) as f32 * 2.;
        let col = (i % 5) as f32 - 2.;
        let at = [col * SEAT_PITCH, row * ROW_PITCH];
        s.prefs.mission_seats.insert(id.clone(), seat_at(at));
        s.prefs.mission_dials.insert(id.clone(), i);
        profiles.push(profile(&id, dial.name(), 3, projects));
    }
    let map = MissionMap {
        revision: 1,
        profiles,
        ..MissionMap::default()
    };
    s.mission.store = Default::default();
    s.mission.placed = Default::default();
    s.mission.loaded = false;
    let mut tx = rune::Tx::default();
    super::set_map(s, map, &mut tx);
}

/// [`scene`] in the light theme.
pub fn scene_light(s: &mut crate::state::State, small: bool) {
    scene(s, small);
    s.prefs.scheme = "light".into();
    s.set_palette(crate::design::resolve(&s.prefs, false));
}
