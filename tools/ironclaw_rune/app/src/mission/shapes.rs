//! The ten dial designs a profile can wear. A profile keeps its dial: the
//! default comes from its id (and is stored the first time it is seen, so
//! two profiles rarely share one), and the person changes it from the
//! command menu ("Dial shape"). Dials never change by themselves.
//!
//! The shape is the mark at the middle of a profile's graph (and its mark
//! in the rail and a sheet's header); the graph itself stands free, with
//! nothing drawn round it. [`paint`] is the one entry point.

use rune::{Color, LineCap, Shape};

/// The ten dials, in the order the menu and the `mission-shapes` scene list
/// them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Dial {
    // Keep these identities and their order stable for saved preferences.
    Halo,
    Tile,
    Hex,
    Octa,
    Segments,
    Twin,
    Notch,
    Brackets,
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

/// Unit contours shared by the printed badges and the label solver.
/// Closed contours repeat their first point. The short open ones leave
/// deliberate breaks in the frame.
fn contours(dial: Dial) -> &'static [&'static [[f32; 2]]] {
    match dial {
        Dial::Halo => &[&[
            [-1., -0.5],
            [-0.5, -1.],
            [1., -1.],
            [1., 0.5],
            [0.5, 1.],
            [-1., 1.],
            [-1., -0.5],
        ]],
        Dial::Tile => &[&[[-1., -1.], [1., -1.], [1., 1.], [-1., 1.], [-1., -1.]]],
        Dial::Hex => &[&[
            [-1.2, 0.],
            [-0.35, -0.85],
            [0.35, -0.85],
            [1.2, 0.],
            [0.35, 0.85],
            [-0.35, 0.85],
            [-1.2, 0.],
        ]],
        Dial::Octa => &[&[
            [-1., -0.45],
            [-0.45, -1.],
            [0.45, -1.],
            [1., -0.45],
            [1., 0.45],
            [0.45, 1.],
            [-0.45, 1.],
            [-1., 0.45],
            [-1., -0.45],
        ]],
        Dial::Segments => &[
            &[[-0.18, -1.], [-1., -1.], [-1., 1.], [-0.18, 1.]],
            &[[0.18, 1.], [1., 1.], [1., -1.], [0.18, -1.]],
        ],
        Dial::Twin => &[
            &[
                [-1.12, -1.12],
                [1.12, -1.12],
                [1.12, 1.12],
                [-1.12, 1.12],
                [-1.12, -1.12],
            ],
            &[
                [-0.73, -0.73],
                [0.73, -0.73],
                [0.73, 0.73],
                [-0.73, 0.73],
                [-0.73, -0.73],
            ],
        ],
        // Leave paper between the re-entrant corner and the core square
        // and between the rightmost tick and the vertical leg.
        Dial::Notch => &[&[
            [-1., -1.],
            [0.54, -1.],
            [0.54, -0.54],
            [1., -0.54],
            [1., 1.],
            [-1., 1.],
            [-1., -1.],
        ]],
        Dial::Brackets => &[
            &[[-1., -0.36], [-1., -1.], [-0.36, -1.]],
            &[[0.36, -1.], [1., -1.], [1., -0.36]],
            &[[1., 0.36], [1., 1.], [0.36, 1.]],
            &[[-0.36, 1.], [-1., 1.], [-1., 0.36]],
        ],
        Dial::Orbit => &[&[
            [-1., 0.25],
            [0.25, -1.],
            [1., -1.],
            [1., -0.25],
            [-0.25, 1.],
            [-1., 1.],
            [-1., 0.25],
        ]],
        Dial::Diamond => &[&[
            [0., -1.22],
            [1.22, 0.],
            [0., 1.22],
            [-1.22, 0.],
            [0., -1.22],
        ]],
    }
}

fn paths(dial: Dial, at: [f32; 2], r: f32) -> impl Iterator<Item = Vec<[f32; 2]>> {
    contours(dial).iter().map(move |points| {
        points
            .iter()
            .map(|[x, y]| [at[0] + x * r, at[1] + y * r])
            .collect()
    })
}

/// Cut out the badge before printing its frame so that the incoming
/// tracks stop flush with it, including on diagonals and cut corners.
pub fn mask(shape: Shape, dial: Dial, at: [f32; 2], r: f32, ground: Color) -> Shape {
    match dial {
        Dial::Segments | Dial::Brackets => {
            shape.rect([at[0] - r, at[1] - r, 2. * r, 2. * r], ground)
        }
        _ => {
            let mut points = paths(dial, at, r).next().unwrap_or_default();
            points.pop();
            shape.fill(points, ground)
        }
    }
}

pub fn paint(mut shape: Shape, dial: Dial, at: [f32; 2], r: f32, ink: Color) -> Shape {
    for (i, mut points) in paths(dial, at, r).enumerate() {
        let closed = points.first() == points.last();
        if closed {
            points.pop();
        }
        let width = if i == 1 && dial == Dial::Twin {
            1.25
        } else if r < 12. {
            1.7
        } else {
            2.5
        };
        shape = shape.stroke_with(points, closed, width, LineCap::Butt, ink);
    }
    shape
}

pub fn outline(dial: Dial, at: [f32; 2], r: f32) -> Vec<[[f32; 2]; 2]> {
    let mut out = Vec::new();
    for path in paths(dial, at, r) {
        out.extend(path.windows(2).map(|pair| [pair[0], pair[1]]));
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
