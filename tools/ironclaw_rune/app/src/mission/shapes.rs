//! The ten circular / precision astrolabe dial designs a profile can wear.
//! A profile keeps its dial: the default comes from its id (and is stored
//! the first time it is seen, so two profiles rarely share one), and the
//! person changes it from the command menu ("Dial shape").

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

/// How far past its radius a dial may reach: what a canvas that paints one
/// must leave round it.
pub const REACH: f32 = 1.24;

impl Dial {
    pub fn name(self) -> &'static str {
        match self {
            Self::Halo => "Halo",
            Self::Tile => "Ring",
            Self::Hex => "Hex",
            Self::Octa => "Octagon",
            Self::Segments => "Arcs",
            Self::Twin => "Twin",
            Self::Notch => "Notch",
            Self::Brackets => "Compass",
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

    pub fn next(self) -> Self {
        ALL[(self.index() + 1) % ALL.len()]
    }

    pub fn preferred(profile_id: &str) -> usize {
        let mut h: u32 = 0x811c_9dc5;
        for b in profile_id.bytes() {
            h ^= u32::from(b);
            h = h.wrapping_mul(0x0100_0193);
        }
        (h % ALL.len() as u32) as usize
    }
}

fn arc(radius: f32, start: f32, end: f32, steps: usize) -> Vec<[f32; 2]> {
    (0..=steps)
        .map(|i| {
            let a = start + (end - start) * (i as f32) / (steps as f32);
            [radius * a.cos(), radius * a.sin()]
        })
        .collect()
}

fn polygon(sides: usize, radius: f32, offset: f32) -> Vec<[f32; 2]> {
    (0..=sides)
        .map(|i| {
            let a = offset + std::f32::consts::TAU * (i as f32) / (sides as f32);
            [radius * a.cos(), radius * a.sin()]
        })
        .collect()
}

/// Precision circular & astronomical contours in unit space.
fn paths(dial: Dial, at: [f32; 2], r: f32) -> Vec<Vec<[f32; 2]>> {
    use std::f32::consts::{FRAC_PI_2, FRAC_PI_4, FRAC_PI_6, TAU};
    let raw: Vec<Vec<[f32; 2]>> = match dial {
        Dial::Halo => vec![arc(1.0, 0., TAU, 48)],
        Dial::Tile => vec![
            arc(1.02, 0., TAU, 48),
            vec![[0., -1.16], [0., -0.96]],
            vec![[0., 0.96], [0., 1.16]],
        ],
        Dial::Hex => vec![polygon(6, 1.06, -FRAC_PI_6)],
        Dial::Octa => vec![polygon(8, 1.04, FRAC_PI_4 / 2.)],
        Dial::Segments => vec![
            arc(1.0, -FRAC_PI_2 + 0.24, FRAC_PI_2 - 0.24, 24),
            arc(1.0, FRAC_PI_2 + 0.24, TAU - FRAC_PI_2 - 0.24, 24),
        ],
        Dial::Twin => vec![arc(1.12, 0., TAU, 48), arc(0.84, 0., TAU, 40)],
        Dial::Notch => vec![
            arc(1.0, -0.34, TAU - 0.80, 40),
            vec![[0.64, -0.64], [0.80, -0.80]],
        ],
        Dial::Brackets => vec![
            arc(1.06, -0.45, 0.45, 12),
            arc(1.06, FRAC_PI_2 - 0.45, FRAC_PI_2 + 0.45, 12),
            arc(1.06, std::f32::consts::PI - 0.45, std::f32::consts::PI + 0.45, 12),
            arc(1.06, -FRAC_PI_2 - 0.45, -FRAC_PI_2 + 0.45, 12),
        ],
        Dial::Orbit => vec![
            arc(1.0, 0., TAU, 48),
            arc(1.18, -0.9, 0.7, 16),
        ],
        Dial::Diamond => vec![polygon(4, 1.12, -FRAC_PI_2)],
    };
    raw.into_iter()
        .map(|pts| {
            pts.into_iter()
                .map(|[x, y]| [at[0] + x * r, at[1] + y * r])
                .collect()
        })
        .collect()
}

/// Fill the circular medallion under incoming filaments so links stop cleanly
/// at the rim.
pub fn mask(shape: Shape, dial: Dial, at: [f32; 2], r: f32, ground: Color) -> Shape {
    let fill_pts = match dial {
        Dial::Hex => polygon(6, 1.06, -std::f32::consts::FRAC_PI_6)
            .into_iter()
            .take(6)
            .map(|[x, y]| [at[0] + x * r, at[1] + y * r])
            .collect(),
        Dial::Octa => polygon(8, 1.04, std::f32::consts::FRAC_PI_4 / 2.)
            .into_iter()
            .take(8)
            .map(|[x, y]| [at[0] + x * r, at[1] + y * r])
            .collect(),
        Dial::Diamond => polygon(4, 1.12, -std::f32::consts::FRAC_PI_2)
            .into_iter()
            .take(4)
            .map(|[x, y]| [at[0] + x * r, at[1] + y * r])
            .collect(),
        _ => super::optics::circle_pts(at, r * 1.0, 40),
    };
    shape.fill(fill_pts, ground)
}

pub fn paint(mut shape: Shape, dial: Dial, at: [f32; 2], r: f32, ink: Color) -> Shape {
    for (i, mut points) in paths(dial, at, r).into_iter().enumerate() {
        let closed = points.len() > 2
            && points
                .first()
                .zip(points.last())
                .is_some_and(|(a, b)| (a[0] - b[0]).hypot(a[1] - b[1]) < 0.01);
        if closed {
            points.pop();
        }
        let width = if i == 1 && matches!(dial, Dial::Twin | Dial::Orbit) {
            1.1
        } else if r < 12. {
            1.4
        } else {
            1.8
        };
        shape = shape.stroke_with(points, closed, width, LineCap::Round, ink);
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

fn seat_at(at: [f32; 2]) -> usize {
    let cells = super::layout::section_cells(&super::layout::cells(), 0, 1);
    cells
        .iter()
        .position(|c| (c[0] - at[0]).abs() < 1. && (c[1] - at[1]).abs() < 1.)
        .unwrap_or(0)
}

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

pub fn scene_light(s: &mut crate::state::State, small: bool) {
    scene(s, small);
    s.prefs.scheme = "light".into();
    s.set_palette(crate::design::resolve(&s.prefs, false));
}
