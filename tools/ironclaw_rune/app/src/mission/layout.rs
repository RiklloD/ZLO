//! Where everything on the map sits: `layout(map, prefs) -> Placed`.
//!
//! Pure: no I/O and no clock (the caller passes `now_ms`), so the result is
//! the same for the same input and is checked with plain asserts
//! (`layout_tests.rs`). Positions are world points around `(0, 0)`.
//!
//! - A profile sits in a cell of one lattice that fans out from just under
//!   Nova: cells are ranked by how near they are to Nova (wide rather than
//!   deep, with a hole where Nova's keep-clear zone is), and each section
//!   owns a sector of the fan. The cell is taken once and stored; nobody
//!   shifts when a profile comes, goes or gets busy. Profiles seen for the
//!   first time together take cells in order of what matters now (needing
//!   the person, then the most open work), so those sit nearest Nova.
//! - A ring's size follows its open work in three steps ([`Size`]), with
//!   hysteresis, and stays inside its cell: a smaller ring sits toward the
//!   cell's outer side, so quiet profiles recede to the edge of the field.
//! - Each profile wears one of ten dials ([`super::shapes`]), stored once.
//! - A project takes one of eight angle slots on its profile's ring and keeps
//!   it until it settles.
//! - Tasks fan out from their project, away from the profile's core.
//! - Every level has a ceiling (the `MAX_*` constants).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::f32::consts::PI;

use zlo_client::mission::{
    MapProfile, MapProject, MapProjectState, MapTask, MapTaskState, MissionMap,
};

/// A profile ring's radius, in world points.
pub const RING_R: f32 = 120.;
/// Distance between neighbouring seats.
pub const SEAT_PITCH: f32 = 330.;
/// Distance between two rows of seats: the lattice's own row height plus
/// room for a profile's name and status line, which sit under its ring and
/// must stay clear of the rings of the row below.
pub const ROW_PITCH: f32 = SEAT_PITCH * 0.866_025_4 + 36.;
/// A project's distance from its profile's core.
pub const PROJECT_R: f32 = 60.;
/// A task's distance from its project (alternates with [`TASK_R_FAR`] in a
/// full fan, so neighbours don't touch).
pub const TASK_R: f32 = 42.;
pub const TASK_R_FAR: f32 = 54.;
/// How much smaller a dormant profile draws.
pub const DORMANT_SCALE: f32 = 0.4;
/// Load (see [`load`]) at which a ring grows to [`Size::Major`], and below
/// which a major ring steps back down: the gap is the hysteresis.
pub const MAJOR_FROM: u32 = 7;
pub const MAJOR_UNTIL: u32 = 4;
/// Nova's keep-clear zone at the overview, in screen points: centred on
/// the stage, from the top of the page.
pub const NOVA_ZONE: [f32; 2] = [600., 220.];
/// How much wider than deep the seats are taken: at one, the field grows
/// as a hexagon from the cell under Nova (three, then four under them), so
/// a handful of profiles fills the stage's height as well as its width.
const RANK_WIDE: f32 = 1.;
/// Past this many profiles every ring draws smaller, so neighbours keep
/// clear air and room for their names at the overview's small scale.
pub const CROWD_FROM: usize = 12;
pub const CROWD_SCALE: f32 = 0.68;
/// A section's band: three seats across, so its group reads as one block.
const BAND: f32 = 3. * SEAT_PITCH;
/// Extra air between two sections' bands.
const BAND_GAP: f32 = 0.45 * SEAT_PITCH;
/// The fan's reach either side of straight down, in radians: up to just
/// past level with Nova.
const FAN: f32 = 2.2;
/// How much wider than deep the fan grows.
const FAN_WIDE: f32 = 1.9;
/// No open work and nothing new for this long: dormant.
pub const DORMANT_AFTER_MS: i64 = 14 * 24 * 60 * 60 * 1000;

pub const SLOTS: usize = 8;
pub const MAX_TASKS: usize = 7;
pub const MAX_SUB_DOTS: u32 = 4;
pub const MAX_NOTCHES: usize = 18;

/// What `layout` reads besides the map: the stored seats and slots, and the
/// time dormancy is judged at.
#[derive(Clone, Copy)]
pub struct LayoutPrefs<'a> {
    pub seats: &'a HashMap<String, usize>,
    pub slots: &'a HashMap<String, usize>,
    /// Each profile's dial (an index into [`super::shapes::ALL`]).
    pub dials: &'a HashMap<String, usize>,
    /// Each profile's last size ([`Size::code`]), for the hysteresis.
    pub sizes: &'a HashMap<String, u8>,
    pub now_ms: i64,
}

/// A ring's size, from its open work.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Size {
    /// Nothing open: a small ring toward the edge.
    Minor,
    #[default]
    Standard,
    /// A lot open: the full ring.
    Major,
}

impl Size {
    pub fn scale(self) -> f32 {
        match self {
            Self::Minor => 0.5,
            Self::Standard => 0.72,
            Self::Major => 1.,
        }
    }

    pub fn code(self) -> u8 {
        self as u8
    }

    pub fn from_code(code: u8) -> Option<Self> {
        [Self::Minor, Self::Standard, Self::Major]
            .get(usize::from(code))
            .copied()
    }

    /// The size for `load` coming from `prev`. A profile with open
    /// projects is never minor (its tasks need the room); it grows at
    /// [`MAJOR_FROM`] and shrinks again only below [`MAJOR_UNTIL`].
    pub fn next(prev: Option<Self>, load: u32, open: bool) -> Self {
        if !open {
            return Self::Minor;
        }
        let major = if prev == Some(Self::Major) {
            load >= MAJOR_UNTIL
        } else {
            load >= MAJOR_FROM
        };
        if major { Self::Major } else { Self::Standard }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Placed {
    pub profiles: Vec<PlacedProfile>,
    pub sections: Vec<PlacedSection>,
    /// The world rectangle holding every ring: `[x0, y0, x1, y1]`.
    pub bounds: [f32; 4],
    /// Every present profile's seat and every drawn project's slot: what
    /// the caller stores, so the next layout finds them taken.
    pub seats: HashMap<String, usize>,
    pub slots: HashMap<String, usize>,
    /// Every present profile's dial and size, stored the same way.
    pub dials: HashMap<String, usize>,
    pub sizes: HashMap<String, u8>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PlacedSection {
    pub name: Option<String>,
    pub center: [f32; 2],
    /// Top of the section's rings, for its heading.
    pub top: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PlacedProfile {
    pub profile_id: String,
    /// Index into `MissionMap::profiles`.
    pub index: usize,
    pub seat: usize,
    pub center: [f32; 2],
    /// The ring's radius: [`RING_R`] times its size's scale (smaller still
    /// when dormant).
    pub radius: f32,
    pub size: Size,
    pub dial: super::shapes::Dial,
    pub dormant: bool,
    pub projects: Vec<PlacedProject>,
    /// "+ n more": open projects past the eight slots.
    pub more: Option<PlacedGroup>,
    /// The one dim "Parked" node.
    pub parked: Option<PlacedGroup>,
    /// Notches drawn on the core, and the number shown instead past 18.
    pub notches: usize,
    pub notch_count: Option<u64>,
    pub needs: u32,
    pub broken: u32,
    pub working: u32,
    pub fresh: u32,
}

/// A node standing for several projects or tasks.
#[derive(Clone, Debug, PartialEq)]
pub struct PlacedGroup {
    pub pos: [f32; 2],
    pub ids: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PlacedProject {
    pub project_id: String,
    /// Index into the profile's `projects`.
    pub index: usize,
    pub slot: usize,
    pub pos: [f32; 2],
    pub needs_you: bool,
    pub tasks: Vec<PlacedTask>,
    /// "+ n done": tasks past the seven drawn.
    pub folded: Option<PlacedFold>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PlacedFold {
    pub pos: [f32; 2],
    pub count: usize,
    /// Every folded task is finished and read ("+ n done"), else "+ n more".
    pub all_done: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PlacedTask {
    pub thread_id: String,
    /// Index into the project's `tasks`.
    pub index: usize,
    pub pos: [f32; 2],
    /// Where the task's name goes: the side of its project it is on.
    pub side: Side,
    pub sub_dots: u32,
    /// Live subagents past the four dots.
    pub sub_more: u32,
}

/// Which side of a node its label sits on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Right,
    Left,
    Above,
    Below,
}

impl Side {
    /// The side a node in direction `angle` from its parent labels on:
    /// sideways, unless it is nearly straight above or below.
    fn of(angle: f32) -> Self {
        let (x, y) = (angle.cos(), angle.sin());
        if x.abs() < 0.3 {
            if y > 0. { Self::Below } else { Self::Above }
        } else if x > 0. {
            Self::Right
        } else {
            Self::Left
        }
    }
}

/// One cell of the lattice the map is seated on.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cell {
    pub at: [f32; 2],
    /// How far from Nova it reads: lower is nearer, taken first.
    pub rank: f32,
    /// Its direction from Nova, in radians from straight down (right is
    /// positive): which section's sector it is in.
    pub angle: f32,
}

/// Every cell of the lattice, nearest Nova first. A hexagonal lattice (no
/// two rings can touch at the largest size) from the middle row down: the
/// first row sits right under Nova's zone, so nothing floats beside it.
pub fn cells() -> Vec<Cell> {
    let mut out = Vec::new();
    for r in 0i32..=16 {
        for q in -24i32..=24 {
            let x = SEAT_PITCH * (q as f32 + r as f32 / 2.);
            if x.abs() > 12.5 * SEAT_PITCH {
                continue;
            }
            let y = ROW_PITCH * r as f32;
            // Measured on the fan's own (widened) shape, so sectors split
            // its width evenly rather than its angle.
            let angle = (x / FAN_WIDE).atan2(y + 0.6 * ROW_PITCH);
            if angle.abs() > FAN {
                continue;
            }
            let rank = (x / RANK_WIDE).hypot(y + 0.4 * ROW_PITCH);
            out.push(Cell {
                at: [x, y],
                rank,
                angle,
            });
        }
    }
    out.sort_by(|a, b| a.rank.total_cmp(&b.rank).then(a.at[0].total_cmp(&b.at[0])));
    out
}

/// The cells of section `i` of `n`: its own band of the field, side by
/// side left to right in section order and [`BAND`] wide, each filling
/// from just under Nova downward, a row at a time. One section has the
/// whole field.
pub fn section_cells(all: &[Cell], i: usize, n: usize) -> Vec<[f32; 2]> {
    let n = n.max(1);
    if n == 1 {
        return all.iter().map(|c| c.at).collect();
    }
    // Three sections or more stand two seats wide each: the field is as
    // deep as it is wide, as the stage under Nova is, and every ring is
    // drawn larger for it.
    let band = if n >= 3 { BAND * 2. / 3. } else { BAND };
    let mid = (i as f32 - (n - 1) as f32 / 2.) * band;
    let (lo, hi) = (mid - band / 2., mid + band / 2.);
    let mut band: Vec<[f32; 2]> = all
        .iter()
        .filter(|c| c.at[0] >= lo && c.at[0] < hi)
        .map(|c| c.at)
        .collect();
    // A row at a time from the top, each from the band's middle out: the
    // group grows as a block and its first seats are right under Nova.
    band.sort_by(|a, b| {
        a[1].total_cmp(&b[1])
            .then((a[0] - mid).abs().total_cmp(&(b[0] - mid).abs()))
            .then(a[0].total_cmp(&b[0]))
    });
    // Groups stand a little apart, so each reads as one.
    let apart = (i as f32 - (n - 1) as f32 / 2.) * BAND_GAP;
    band.iter_mut().for_each(|c| c[0] += apart);
    band
}

/// Where seat `seat` is in `cells`, or far below the field when a map has
/// more profiles than the fan holds.
fn cell_at(cells: &[[f32; 2]], seat: usize) -> [f32; 2] {
    cells
        .get(seat)
        .copied()
        .unwrap_or([0., ROW_PITCH * (18 + seat) as f32])
}

/// How much open work a profile holds: open projects, open tasks, and what
/// needs the person counted twice more.
pub fn load(map: &MissionMap, profile: &MapProfile) -> u32 {
    let open_tasks = profile
        .projects
        .iter()
        .flat_map(|p| p.tasks.iter())
        .filter(|t| t.state != MapTaskState::Done)
        .count() as u32;
    let open_projects = profile
        .projects
        .iter()
        .filter(|p| !matches!(p.state, MapProjectState::CompleteRead))
        .count() as u32;
    let needs = profile
        .projects
        .iter()
        .filter(|p| needs_you(map, p))
        .count() as u32;
    open_projects + open_tasks + 2 * needs
}

/// The overview's top inset: the least that keeps every ring and its name
/// out of Nova's keep-clear `zone` (screen `[x0, y0, x1, y1]`) when the map
/// is fitted as `Camera::fly_to` fits it. Rings beside Nova may rise into
/// the top corners; anything that would sit under Nova pushes the map down.
pub fn overview_top(rings: &[([f32; 2], f32)], frame: [f32; 4], fit: &OverviewFit) -> f32 {
    let [vw, vh] = fit.viewport;
    let (w, h) = ((frame[2] - frame[0]).max(1.), (frame[3] - frame[1]).max(1.));
    let (cx, cy) = ((frame[0] + frame[2]) / 2., (frame[1] + frame[3]) / 2.);
    let clear = |t: f32| {
        let free_w = (vw - fit.left - fit.right).max(1.);
        let free_h = (vh - t - fit.bottom).max(1.);
        let k = (free_w / w).min(free_h / h).clamp(fit.min_k, fit.max_k);
        let ax = fit.left + free_w / 2. - cx * k;
        let ay = t + free_h / 2. - cy * k;
        rings.iter().all(|(c, r)| {
            let x0 = ax + (c[0] - r) * k;
            let x1 = ax + (c[0] + r) * k;
            let y0 = ay + (c[1] - r) * k - fit.head_room;
            let y1 = ay + (c[1] + r) * k + fit.name_room;
            x1 <= fit.zone[0] || x0 >= fit.zone[2] || y1 <= fit.zone[1] || y0 >= fit.zone[3]
        })
    };
    let mut t = fit.top_min;
    while t < fit.zone[3] {
        if clear(t) {
            return t;
        }
        t += 4.;
    }
    fit.zone[3].max(fit.top_min)
}

/// What [`overview_top`] fits into.
#[derive(Clone, Copy, Debug)]
pub struct OverviewFit {
    pub viewport: [f32; 2],
    pub left: f32,
    pub right: f32,
    /// The bottom inset, the lowest names' room included.
    pub bottom: f32,
    /// The least top inset (the stage's own top).
    pub top_min: f32,
    pub zone: [f32; 4],
    /// The room a name takes under its ring, in screen points.
    pub name_room: f32,
    /// The room a section's heading takes over its rings (none without
    /// headings), in screen points.
    pub head_room: f32,
    pub min_k: f32,
    pub max_k: f32,
}

/// A slot's angle in radians. No slot points straight down, where the
/// profile's name sits. Slots past the eighth (only when more than seven
/// projects need the person) fall between the first eight.
pub fn slot_angle(slot: usize) -> f32 {
    let step = 2. * PI / SLOTS as f32;
    let base = -3. * PI / 8.;
    if slot < SLOTS {
        base + step * slot as f32
    } else {
        base + step * (slot - SLOTS) as f32 + step / 2.
    }
}

/// The free slot furthest from every taken one (lowest index on a tie).
fn furthest_free(taken: &HashSet<usize>) -> Option<usize> {
    let free = (0..SLOTS).filter(|s| !taken.contains(s));
    if taken.is_empty() {
        return free.min();
    }
    let gap = |s: usize| {
        taken
            .iter()
            .filter(|t| **t < SLOTS)
            .map(|t| {
                let d = s.abs_diff(*t);
                d.min(SLOTS - d)
            })
            .min()
            .unwrap_or(SLOTS)
    };
    // `max_by_key` keeps the last maximum; reverse so the lowest index wins.
    free.rev().max_by_key(|s| gap(*s))
}

fn task_needs_you(t: &MapTask) -> bool {
    t.state == MapTaskState::NeedsYou
}

fn needs_you(map: &MissionMap, project: &MapProject) -> bool {
    project.tasks.iter().any(task_needs_you)
        || map
            .attention
            .iter()
            .any(|a| a.root_thread_id == project.lead_thread_id)
}

fn dormant(profile: &MapProfile, now_ms: i64) -> bool {
    if !profile.projects.is_empty() || !profile.parked_projects.is_empty() {
        return false;
    }
    let last = profile.last_activity_at.max(profile.last_settled_at);
    // A profile nothing was ever asked of is new, not dormant.
    last.is_some_and(|at| now_ms.saturating_sub(at) > DORMANT_AFTER_MS)
}

pub fn layout(map: &MissionMap, prefs: &LayoutPrefs) -> Placed {
    // Sections left to right round the fan: the unnamed one first, then
    // by name.
    let mut by_section: BTreeMap<Option<&str>, Vec<usize>> = BTreeMap::new();
    for (index, profile) in map.profiles.iter().enumerate() {
        by_section
            .entry(profile.section.as_deref())
            .or_default()
            .push(index);
    }
    let lattice = cells();
    let count = by_section.len();
    let crowd = if map.profiles.len() > CROWD_FROM {
        CROWD_SCALE
    } else {
        1.
    };
    let dials = assign_dials(map, prefs.dials);
    let mut placed = Placed::default();
    for (i, (name, members)) in by_section.into_iter().enumerate() {
        let cells = section_cells(&lattice, i, count);
        let seats = assign_seats(map, &members, prefs.seats);
        // The heading sits over the section's first row, centred on it.
        let mut seated: Vec<[f32; 2]> = Vec::new();
        for index in members {
            let profile = &map.profiles[index];
            let Some(seat) = seats.get(profile.profile_id.as_str()).copied() else {
                continue;
            };
            let cell = cell_at(&cells, seat);
            let dormant = dormant(profile, prefs.now_ms);
            let prev = prefs
                .sizes
                .get(&profile.profile_id)
                .and_then(|c| Size::from_code(*c));
            let size = if dormant {
                Size::Minor
            } else {
                Size::next(prev, load(map, profile), !profile.projects.is_empty())
            };
            let own = if dormant { DORMANT_SCALE } else { size.scale() };
            let k = crowd * own;
            // A smaller ring leans out of its cell, away from Nova.
            let slack = RING_R * crowd * (1. - own) * 0.4;
            let out = [cell[0], cell[1] + 0.6 * ROW_PITCH];
            let len = out[0].hypot(out[1]).max(1.);
            let at = [
                cell[0] + slack * out[0] / len,
                cell[1] + slack * out[1] / len,
            ];
            seated.push(cell);
            let dial = dials
                .get(profile.profile_id.as_str())
                .copied()
                .unwrap_or(super::shapes::Dial::Halo);
            let one = place_profile(
                map,
                profile,
                Seated {
                    index,
                    seat,
                    center: at,
                    k,
                    size,
                    dial,
                    dormant,
                },
                prefs,
                &mut placed.slots,
            );
            placed.seats.insert(profile.profile_id.clone(), seat);
            placed
                .dials
                .insert(profile.profile_id.clone(), dial.index());
            placed.sizes.insert(profile.profile_id.clone(), size.code());
            placed.profiles.push(one);
        }
        let first = seated.iter().map(|c| c[1]).fold(f32::MAX, f32::min);
        let row: Vec<f32> = seated
            .iter()
            .filter(|c| c[1] < first + ROW_PITCH / 2.)
            .map(|c| c[0])
            .collect();
        let (x0, x1) = row
            .iter()
            .fold((f32::MAX, f32::MIN), |(a, b), x| (a.min(*x), b.max(*x)));
        let head = if row.is_empty() {
            cell_at(&cells, 0)
        } else {
            [(x0 + x1) / 2., first]
        };
        placed.sections.push(PlacedSection {
            name: name.map(str::to_string),
            center: head,
            // Over the largest ring the row could hold, so every heading
            // stands at one height.
            top: head[1] - RING_R * crowd,
        });
    }
    placed.profiles.sort_by_key(|p| p.index);
    placed.bounds = bounds(&placed.profiles);
    placed
}

/// Each profile's dial: the stored one, else the one its id leans to, or
/// the next one no present profile wears yet (served in id order, so a
/// clash resolves the same way every time).
fn assign_dials<'a>(
    map: &'a MissionMap,
    stored: &HashMap<String, usize>,
) -> HashMap<&'a str, super::shapes::Dial> {
    use super::shapes::{ALL, Dial};
    let mut ids: Vec<&str> = map.profiles.iter().map(|p| p.profile_id.as_str()).collect();
    ids.sort_unstable();
    let mut out = HashMap::new();
    let mut worn = [0usize; ALL.len()];
    for id in &ids {
        if let Some(dial) = stored.get(*id).and_then(|i| Dial::from_index(*i)) {
            worn[dial.index()] += 1;
            out.insert(*id, dial);
        }
    }
    for id in &ids {
        if out.contains_key(id) {
            continue;
        }
        let least = worn.iter().copied().min().unwrap_or(0);
        let start = Dial::preferred(id);
        let pick = (0..ALL.len())
            .map(|o| (start + o) % ALL.len())
            .find(|i| worn[*i] == least)
            .unwrap_or(start);
        worn[pick] += 1;
        out.insert(*id, ALL[pick]);
    }
    out
}

fn bounds(profiles: &[PlacedProfile]) -> [f32; 4] {
    let mut b = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
    for p in profiles {
        b[0] = b[0].min(p.center[0] - p.radius);
        b[1] = b[1].min(p.center[1] - p.radius);
        b[2] = b[2].max(p.center[0] + p.radius);
        b[3] = b[3].max(p.center[1] + p.radius);
    }
    if profiles.is_empty() {
        [-RING_R, -RING_R, RING_R, RING_R]
    } else {
        b
    }
}

/// Each member's seat: the stored one when it is still free, else the first
/// free cell. Profiles are served in id order so a clash resolves the same
/// way every time.
fn assign_seats<'a>(
    map: &'a MissionMap,
    members: &[usize],
    stored: &HashMap<String, usize>,
) -> HashMap<&'a str, usize> {
    let mut ids: Vec<&str> = members
        .iter()
        .map(|i| map.profiles[*i].profile_id.as_str())
        .collect();
    ids.sort_unstable();
    let mut taken = HashSet::new();
    let mut seats = HashMap::new();
    for id in &ids {
        if let Some(seat) = stored.get(*id).copied()
            && taken.insert(seat)
        {
            seats.insert(*id, seat);
        }
    }
    // The rest by what matters now: needing the person, then the most open
    // work, then the order the map lists them. The cells are ranked nearest
    // Nova first, so the newcomer that matters most sits nearest.
    let mut newcomers: Vec<usize> = members
        .iter()
        .copied()
        .filter(|i| !seats.contains_key(map.profiles[*i].profile_id.as_str()))
        .collect();
    newcomers.sort_by_key(|i| {
        let profile = &map.profiles[*i];
        let needs = profile.projects.iter().any(|p| needs_you(map, p))
            || map
                .attention
                .iter()
                .any(|a| a.profile_id == profile.profile_id);
        (
            std::cmp::Reverse(needs),
            std::cmp::Reverse(load(map, profile)),
            *i,
        )
    });
    for index in &newcomers {
        let id = map.profiles[*index].profile_id.as_str();
        if seats.contains_key(id) {
            continue;
        }
        let seat = (0..).find(|s| !taken.contains(s)).unwrap_or(0);
        taken.insert(seat);
        seats.insert(id, seat);
    }
    seats
}

/// Where a profile was seated and how large it draws.
struct Seated {
    index: usize,
    seat: usize,
    center: [f32; 2],
    k: f32,
    size: Size,
    dial: super::shapes::Dial,
    dormant: bool,
}

fn place_profile(
    map: &MissionMap,
    profile: &MapProfile,
    seated: Seated,
    prefs: &LayoutPrefs,
    slots_out: &mut HashMap<String, usize>,
) -> PlacedProfile {
    let Seated {
        index,
        seat,
        center,
        k,
        size,
        dial,
        dormant,
    } = seated;
    let needs: Vec<bool> = profile.projects.iter().map(|p| needs_you(map, p)).collect();

    // Who is drawn: everyone while they fit; past eight, the least recently
    // active projects that need nothing fold into "+ n more" (which takes a
    // slot itself). A project that needs the person is never folded.
    let mut drawn: Vec<usize> = (0..profile.projects.len()).collect();
    let mut folded: Vec<usize> = Vec::new();
    if drawn.len() > SLOTS {
        let mut calm: Vec<usize> = drawn.iter().copied().filter(|i| !needs[*i]).collect();
        // Idle work folds first, then what is finished and read; open and
        // unread work keeps its seat longest.
        calm.sort_by_key(|i| {
            let p = &profile.projects[*i];
            let rank = match p.state {
                MapProjectState::Parked => 0,
                MapProjectState::CompleteRead => 1,
                _ => 2,
            };
            (rank, p.keep, p.last_activity_at, p.project_id.clone())
        });
        let over = drawn.len() - (SLOTS - 1);
        folded = calm.into_iter().take(over).collect();
        drawn.retain(|i| !folded.contains(i));
    }

    // Slots: stored ones first, then the furthest free one for each new
    // project, oldest first so the result does not depend on list order.
    let mut taken: HashSet<usize> = HashSet::new();
    let mut slot_of: HashMap<usize, usize> = HashMap::new();
    let mut by_id = drawn.clone();
    by_id.sort_by_key(|i| profile.projects[*i].project_id.clone());
    for i in &by_id {
        if let Some(slot) = prefs.slots.get(&profile.projects[*i].project_id).copied()
            && slot < SLOTS
            && taken.insert(slot)
        {
            slot_of.insert(*i, slot);
        }
    }
    let mut fresh: Vec<usize> = drawn
        .iter()
        .copied()
        .filter(|i| !slot_of.contains_key(i))
        .collect();
    fresh.sort_by_key(|i| {
        let p = &profile.projects[*i];
        (p.last_activity_at, p.project_id.clone())
    });
    let mut overflow = SLOTS;
    for i in fresh {
        let slot = furthest_free(&taken).unwrap_or_else(|| {
            overflow += 1;
            overflow - 1
        });
        taken.insert(slot);
        slot_of.insert(i, slot);
    }
    let at = |slot: usize, r: f32| {
        let a = slot_angle(slot);
        [center[0] + a.cos() * r * k, center[1] + a.sin() * r * k]
    };

    let mut projects: Vec<PlacedProject> = drawn
        .iter()
        .filter_map(|i| {
            let slot = *slot_of.get(i)?;
            let project = &profile.projects[*i];
            slots_out.insert(project.project_id.clone(), slot);
            let pos = at(slot, PROJECT_R);
            let (tasks, folded) = place_tasks(project, pos, slot_angle(slot), k);
            Some(PlacedProject {
                project_id: project.project_id.clone(),
                index: *i,
                slot,
                pos,
                needs_you: needs[*i],
                tasks,
                folded,
            })
        })
        .collect();
    projects.sort_by_key(|p| p.index);

    let more = (!folded.is_empty()).then(|| {
        let slot = furthest_free(&taken).unwrap_or(SLOTS);
        PlacedGroup {
            pos: at(slot, PROJECT_R),
            ids: folded
                .iter()
                .map(|i| profile.projects[*i].project_id.clone())
                .collect(),
        }
    });
    // Parked sits inside the ring, straight down from the core, clear of
    // every slot and of the name under the ring.
    let parked = (!profile.parked_projects.is_empty()).then(|| PlacedGroup {
        pos: [center[0], center[1] + RING_R * 0.22 * k],
        ids: profile
            .parked_projects
            .iter()
            .map(|p| p.project_id.clone())
            .collect(),
    });

    let tasks = || profile.projects.iter().flat_map(|p| p.tasks.iter());
    let count = |state: MapTaskState| tasks().filter(|t| t.state == state).count() as u32;
    let attention = map
        .attention
        .iter()
        .filter(|a| a.profile_id == profile.profile_id)
        .count() as u32;
    let lead = |state: MapProjectState| {
        profile.projects.iter().filter(|p| p.state == state).count() as u32
    };
    let lead_working = profile
        .projects
        .iter()
        .filter(|p| p.working_since.is_some() && p.tasks.is_empty())
        .count() as u32;
    PlacedProfile {
        profile_id: profile.profile_id.clone(),
        index,
        seat,
        center,
        radius: RING_R * k,
        size,
        dial,
        dormant,
        projects,
        more,
        parked,
        notches: profile.recent_settled_notches.len().min(MAX_NOTCHES),
        notch_count: (profile.settled_count > MAX_NOTCHES as u64).then_some(profile.settled_count),
        needs: attention.max(count(MapTaskState::NeedsYou)),
        broken: count(MapTaskState::Broken),
        working: count(MapTaskState::Working) + lead_working,
        fresh: count(MapTaskState::NewResult).max(lead(MapProjectState::CompleteUnread)),
    }
}

/// How early a task folds when its project has more than seven: finished and
/// read first, then waiting ones; never one that needs the person.
fn fold_rank(state: MapTaskState) -> u8 {
    match state {
        MapTaskState::Done => 0,
        MapTaskState::Queued => 1,
        MapTaskState::Limited => 2,
        MapTaskState::NewResult => 3,
        MapTaskState::Working => 4,
        MapTaskState::Broken => 5,
        MapTaskState::NeedsYou => 6,
    }
}

fn place_tasks(
    project: &MapProject,
    origin: [f32; 2],
    outward: f32,
    k: f32,
) -> (Vec<PlacedTask>, Option<PlacedFold>) {
    let mut shown: Vec<usize> = (0..project.tasks.len()).collect();
    let mut fold: Vec<usize> = Vec::new();
    if shown.len() > MAX_TASKS {
        let mut order = shown.clone();
        order.sort_by_key(|i| {
            let t = &project.tasks[*i];
            (fold_rank(t.state), t.last_activity_at, t.thread_id.clone())
        });
        let over = shown.len() - (MAX_TASKS - 1);
        fold = order
            .into_iter()
            .filter(|i| !task_needs_you(&project.tasks[*i]))
            .take(over)
            .collect();
        shown.retain(|i| !fold.contains(i));
    }
    let nodes = shown.len() + usize::from(!fold.is_empty());
    // The nearest neighbouring slot is 45° away. Keep even the end
    // tasks eight degrees outside the tangent, clear of its seal.
    let spread = (34f32 * nodes.saturating_sub(1) as f32)
        .min(164.)
        .to_radians();
    let point = |j: usize| {
        let t = if nodes > 1 {
            j as f32 / (nodes - 1) as f32 - 0.5
        } else {
            0.
        };
        let angle = outward + t * spread;
        let r = if nodes > 4 && j % 2 == 1 {
            TASK_R_FAR
        } else {
            TASK_R
        };
        (
            [
                origin[0] + angle.cos() * r * k,
                origin[1] + angle.sin() * r * k,
            ],
            Side::of(angle),
        )
    };
    let tasks = shown
        .iter()
        .enumerate()
        .map(|(j, i)| {
            let task = &project.tasks[*i];
            let (pos, side) = point(j);
            PlacedTask {
                thread_id: task.thread_id.clone(),
                index: *i,
                pos,
                side,
                sub_dots: task.live_subagents.min(MAX_SUB_DOTS),
                sub_more: task.live_subagents.saturating_sub(MAX_SUB_DOTS),
            }
        })
        .collect();
    let folded = (!fold.is_empty()).then(|| PlacedFold {
        pos: point(shown.len()).0,
        count: fold.len(),
        all_done: fold
            .iter()
            .all(|i| project.tasks[*i].state == MapTaskState::Done),
    });
    (tasks, folded)
}
