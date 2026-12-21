//! The ten dial designs a profile can wear. A profile keeps its dial: the
//! default comes from its id (and is stored the first time it is seen, so
//! two profiles rarely share one), and the person changes it from the
//! command menu ("Dial shape"). Dials never change by themselves.
//!
//! The shape is the mark at the middle of a profile's graph (and its mark
//! in the rail and a sheet's header); the graph itself stands free, with
//! nothing drawn round it. [`paint`] is the one entry point.

use std::f32::consts::{FRAC_PI_2, PI, TAU};

use rune::{Color, LineCap, Shape};

/// The ten dials, in the order the menu and the `mission-shapes` scene list
/// them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Dial {
    /// A plain circle.
    Halo,
    /// A rounded square (a superellipse).
    Tile,
    /// A flat-topped hexagon.
    Hex,
    /// A regular octagon.
    Octa,
    /// Six arcs with open gaps between them.
    Segments,
    /// Two concentric rings, the inner one fine.
    Twin,
    /// A ring with three machined breaks.
    Notch,
    /// Four corner brackets: a frame with no sides.
    Brackets,
    /// A single angled ellipse.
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

/// How far past its radius a dial may reach: what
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

/// A regular polygon whose sides are `r` from the middle, its first vertex
/// at angle `turn`.
fn regular(at: [f32; 2], r: f32, sides: usize, turn: f32) -> Vec<[f32; 2]> {
    let outer = r / (PI / sides as f32).cos();
    (0..sides)
        .map(|i| polar(at, outer, turn + i as f32 * TAU / sides as f32))
        .collect()
}

/// Keep the printed silhouette and the label exclusion geometry identical.
/// The same outlines also frame the index numerals and sheet headings.
pub fn paint(mut shape: Shape, dial: Dial, at: [f32; 2], r: f32, ink: Color) -> Shape {
    let weight = if r < 12. { 1.45 } else { 2.65 };
    let strokes = outline(dial, at, r);
    for (i, [a, b]) in strokes.iter().enumerate() {
        let width = if dial == Dial::Twin && i >= strokes.len() / 2 {
            weight * 0.48
        } else {
            weight
        };
        shape = shape.segment(*a, *b, width, LineCap::Round, ink);
    }
    shape
}

/// Straight chords, clockwise in screen coordinates. Use the same chord
/// count on both rings of Twin so its return stroke can be lighter.
pub fn outline(dial: Dial, at: [f32; 2], r: f32) -> Vec<[[f32; 2]; 2]> {
    let mut out = Vec::new();
    let mut trace = |pts: Vec<[f32; 2]>, closed: bool| {
        out.extend(pts.windows(2).map(|pair| [pair[0], pair[1]]));
        if closed && let (Some(&last), Some(&first)) = (pts.last(), pts.first()) {
            out.push([last, first]);
        }
    };
    let steps = ((r * TAU / 4.).ceil() as usize)
        .clamp(16, 48)
        .next_multiple_of(4);
    let round = |radius| {
        (0..steps)
            .map(|i| polar(at, radius, TAU * i as f32 / steps as f32))
            .collect()
    };
    match dial {
        Dial::Halo => trace(round(r), true),
        Dial::Tile => {
            let pts = (0..steps)
                .map(|i| {
                    let a = TAU * i as f32 / steps as f32;
                    let side = |x: f32| r * 1.02 * x.signum() * x.abs().sqrt();
                    [at[0] + side(a.cos()), at[1] + side(a.sin())]
                })
                .collect();
            trace(pts, true);
        }
        Dial::Hex => trace(regular(at, r, 6, 0.), true),
        Dial::Octa => trace(regular(at, r, 8, PI / 8.), true),
        Dial::Segments | Dial::Notch => {
            let n = if dial == Dial::Segments { 6 } else { 3 };
            let gap = if r < 12. { 0.2 } else { 0.145 };
            let span = TAU / n as f32;
            let count = steps.div_ceil(n);
            for i in 0..n {
                let start = i as f32 * span - FRAC_PI_2 + gap;
                trace(
                    (0..=count)
                        .map(|j| polar(at, r, start + (span - 2. * gap) * j as f32 / count as f32))
                        .collect(),
                    false,
                );
            }
        }
        Dial::Twin => {
            trace(round(r * 1.18), true);
            trace(round(r * 0.9), true);
        }
        Dial::Brackets => {
            let s = r * 1.04;
            let arm = s * 0.56;
            for (sx, sy) in [(-1f32, -1f32), (1., -1.), (1., 1.), (-1., 1.)] {
                let c = [at[0] + sx * s, at[1] + sy * s];
                trace(
                    vec![[c[0] - sx * arm, c[1]], c, [c[0], c[1] - sy * arm]],
                    false,
                );
            }
        }
        Dial::Orbit => {
            let (st, ct) = (-PI / 6.).sin_cos();
            trace(
                (0..steps)
                    .map(|i| {
                        let t = i as f32 * TAU / steps as f32;
                        let (x, y) = (r * REACH * t.cos(), r * t.sin());
                        [at[0] + x * ct - y * st, at[1] + x * st + y * ct]
                    })
                    .collect(),
                true,
            );
        }
        Dial::Diamond => trace(regular(at, r * 0.86, 4, -FRAC_PI_2), true),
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
