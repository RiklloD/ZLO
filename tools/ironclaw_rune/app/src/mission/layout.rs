//! Where everything on the map sits: `layout(map, prefs) -> Placed`.
//!
//! Pure: no I/O and no clock (the caller passes `now_ms`), so the result is
//! the same for the same input and is checked with plain asserts
//! (`layout_tests.rs`). Positions are world points around `(0, 0)`.
//!
//! - A profile sits in a cell of its section's hexagonal spiral. The cell is
//!   taken once and stored; nobody shifts when a profile comes or goes.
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
pub const DORMANT_SCALE: f32 = 0.6;
/// No open work and nothing new for this long: dormant.
pub const DORMANT_AFTER_MS: i64 = 14 * 24 * 60 * 60 * 1000;
/// Room between two sections' spirals.
pub const SECTION_GAP: f32 = 70.;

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
    pub now_ms: i64,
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
    /// The ring's radius (smaller when dormant).
    pub radius: f32,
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

/// The centre of seat `i` of a hexagonal spiral: 0 is the middle, then ring
/// after ring, each ring walked from its right-hand corner.
pub fn hex_seat(i: usize) -> [f32; 2] {
    if i == 0 {
        return [0., 0.];
    }
    // Ring `r` holds seats `3r(r-1)+1 ..= 3r(r+1)`.
    let mut ring = 1usize;
    while 3 * ring * (ring + 1) < i {
        ring += 1;
    }
    let first = 3 * ring * (ring - 1) + 1;
    let step = i - first;
    let (side, along) = (step / ring, step % ring);
    // Axial corners, each followed by the direction to the next corner.
    const CORNERS: [(i32, i32); 6] = [(1, 0), (0, 1), (-1, 1), (-1, 0), (0, -1), (1, -1)];
    let (cq, cr) = CORNERS[side % 6];
    let (nq, nr) = CORNERS[(side + 1) % 6];
    let (ring, along) = (ring as i32, along as i32);
    let q = cq * ring + (nq - cq) * along;
    let r = cr * ring + (nr - cr) * along;
    let (q, r) = (q as f32, r as f32);
    [SEAT_PITCH * (q + r / 2.), ROW_PITCH * r]
}

/// The centre of seat `i` when the map has several sections: each section
/// is a staggered column two seats wide, filled top to bottom, so sections
/// stand side by side as tall blocks and a crowded map uses the stage's
/// height instead of running off its width. Cells are the same hexagonal
/// lattice as the spiral's (no two rings touch).
pub fn column_seat(i: usize) -> [f32; 2] {
    let (row, col) = (i / 2, i % 2);
    let stagger = if row % 2 == 1 { SEAT_PITCH / 2. } else { 0. };
    [
        (col as f32 - 0.75) * SEAT_PITCH + stagger,
        row as f32 * ROW_PITCH,
    ]
}

/// Half the width of a column section, and the rows `seats` fill.
const COLUMN_HALF: f32 = 0.75 * SEAT_PITCH + RING_R;

/// The ring a seat is on (0 for the middle).
fn seat_ring(i: usize) -> usize {
    let mut ring = 0usize;
    while 3 * ring * (ring + 1) < i {
        ring += 1;
    }
    ring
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
    // Sections left to right: the unnamed one first, then by name.
    let mut by_section: BTreeMap<Option<&str>, Vec<usize>> = BTreeMap::new();
    for (index, profile) in map.profiles.iter().enumerate() {
        by_section
            .entry(profile.section.as_deref())
            .or_default()
            .push(index);
    }
    let mut placed = Placed::default();
    let mut cursor_x = 0f32;
    let mut first = true;
    // One section is a spiral round the middle; several are columns.
    let columns = by_section.len() > 1;
    for (name, members) in by_section {
        let seats = assign_seats(map, &members, prefs.seats);
        let ring = seats.values().map(|s| seat_ring(*s)).max().unwrap_or(0);
        let half = if columns {
            COLUMN_HALF
        } else {
            ring as f32 * SEAT_PITCH + RING_R
        };
        if !first {
            cursor_x += SECTION_GAP + half;
        }
        first = false;
        let center = [cursor_x, 0.];
        placed.sections.push(PlacedSection {
            name: name.map(str::to_string),
            center,
            top: if columns {
                -RING_R
            } else {
                -(ring as f32 * ROW_PITCH + RING_R)
            },
        });
        for index in members {
            let profile = &map.profiles[index];
            let Some(seat) = seats.get(profile.profile_id.as_str()).copied() else {
                continue;
            };
            let cell = if columns {
                column_seat(seat)
            } else {
                hex_seat(seat)
            };
            let at = [center[0] + cell[0], center[1] + cell[1]];
            let one = place_profile(map, profile, index, seat, at, prefs, &mut placed.slots);
            placed.seats.insert(profile.profile_id.clone(), seat);
            placed.profiles.push(one);
        }
        cursor_x += half;
    }
    placed.profiles.sort_by_key(|p| p.index);
    placed.bounds = bounds(&placed.profiles);
    placed
}

fn bounds(profiles: &[PlacedProfile]) -> [f32; 4] {
    let mut b = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
    for p in profiles {
        b[0] = b[0].min(p.center[0] - RING_R);
        b[1] = b[1].min(p.center[1] - RING_R);
        b[2] = b[2].max(p.center[0] + RING_R);
        b[3] = b[3].max(p.center[1] + RING_R);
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
    // The rest in the order the map lists them: the first profile ever seen
    // takes the middle.
    for index in members {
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

fn place_profile(
    map: &MissionMap,
    profile: &MapProfile,
    index: usize,
    seat: usize,
    center: [f32; 2],
    prefs: &LayoutPrefs,
    slots_out: &mut HashMap<String, usize>,
) -> PlacedProfile {
    let dormant = dormant(profile, prefs.now_ms);
    let k = if dormant { DORMANT_SCALE } else { 1. };
    let needs: Vec<bool> = profile.projects.iter().map(|p| needs_you(map, p)).collect();

    // Who is drawn: everyone while they fit; past eight, the least recently
    // active projects that need nothing fold into "+ n more" (which takes a
    // slot itself). A project that needs the person is never folded.
    let mut drawn: Vec<usize> = (0..profile.projects.len()).collect();
    let mut folded: Vec<usize> = Vec::new();
    if drawn.len() > SLOTS {
        let mut calm: Vec<usize> = drawn.iter().copied().filter(|i| !needs[*i]).collect();
        calm.sort_by_key(|i| {
            let p = &profile.projects[*i];
            (p.keep, p.last_activity_at, p.project_id.clone())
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
        dormant,
        projects,
        more,
        parked,
        notches: profile.recent_settled_notches.len().min(MAX_NOTCHES),
        notch_count: (profile.settled_count > MAX_NOTCHES as u64).then_some(profile.settled_count),
        needs: attention.max(count(MapTaskState::NeedsYou)),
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
    let spread = (34f32 * nodes.saturating_sub(1) as f32)
        .min(204.)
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
