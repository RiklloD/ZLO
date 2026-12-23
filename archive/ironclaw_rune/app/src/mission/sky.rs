//! Where everything in the garden belongs: `place(map, prefs) -> Sky`.
//!
//! Pure: the same map gives the same sky, so it is checked with plain
//! asserts. World points; Nova's lantern is over `(0, 0)`.
//!
//! - **A profile is a planet.** Its bearing is its own: profiles stand round
//!   the lantern in the order of their stored seats, a section's side by
//!   side, so a person learns where to look. How near it is to Nova says how
//!   much it wants the person: what asks or broke is on the innermost orbit,
//!   what runs or has news on the next, the rest farther out.
//! - **A project is a moon** on its planet's ring, in the order of its
//!   stored slot. Idle ones keep to the outer ring until they are settled.
//! - **A task is a pebble** round its project's moon.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::f32::consts::{FRAC_PI_2, TAU};

use zlo_client::mission::{
    AttentionKind, MapProfile, MapProject, MapProjectState, MapTask, MapTaskState, MissionMap,
};

/// The four orbits, nearest Nova first.
pub const ORBITS: [f32; 4] = [206., 284., 360., 436.];
/// Clear floor kept between two planets: room for the nearer one's name.
const APART: f32 = 62.;
/// The most the second orbit takes before what only works moves out.
const CROWD: usize = 6;
/// A profile's moons past this many fold into one "more".
pub const MAX_MOONS: usize = 14;
/// The most that share a ring.
const INNER_RING: usize = 7;
pub const MAX_PEBBLES: usize = 10;

/// What a body has to say, strongest last.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Sign {
    /// Nothing: read, idle, queued or waiting on a provider.
    #[default]
    Still,
    Working,
    /// An answer nobody has read.
    News,
    Broken,
    /// It waits on the person.
    Asks,
}

impl Sign {
    pub fn of_task(state: MapTaskState) -> Self {
        match state {
            MapTaskState::NeedsYou => Self::Asks,
            MapTaskState::Broken => Self::Broken,
            MapTaskState::NewResult => Self::News,
            MapTaskState::Working => Self::Working,
            MapTaskState::Queued | MapTaskState::Limited | MapTaskState::Done => Self::Still,
        }
    }
}

/// How many of a profile's projects and tasks say each thing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tally {
    pub asks: u32,
    pub broken: u32,
    pub working: u32,
    pub news: u32,
    pub idle: u32,
}

impl Tally {
    pub fn sign(self) -> Sign {
        if self.asks > 0 {
            Sign::Asks
        } else if self.broken > 0 {
            Sign::Broken
        } else if self.news > 0 {
            Sign::News
        } else if self.working > 0 {
            Sign::Working
        } else {
            Sign::Still
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Sky {
    /// In the map's order.
    pub planets: Vec<Planet>,
    /// The orbits somebody is on, and how far out the garden goes.
    pub orbits: [f32; 4],
    pub garden: f32,
    /// What the caller stores, so the next sky finds it taken.
    pub seats: HashMap<String, usize>,
    pub slots: HashMap<String, usize>,
    pub dials: HashMap<String, usize>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Planet {
    pub profile_id: String,
    /// Index into `MissionMap::profiles`.
    pub index: usize,
    /// Which of the ten glazes it wears.
    pub dial: usize,
    pub angle: f32,
    pub orbit: f32,
    pub r: f32,
    /// How long its name is, in characters: what the names' room is judged
    /// by before any is drawn.
    pub letters: usize,
    pub tally: Tally,
    pub moons: Vec<Moon>,
    /// Projects past [`MAX_MOONS`]: read and idle ones, then old results.
    pub more: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Moon {
    pub project_id: String,
    pub sign: Sign,
    /// 0 the inner ring, 1 the outer.
    pub ring: u8,
    /// Round its planet, 0 towards the person once the planet is entered.
    pub angle: f32,
    pub parked: bool,
    /// On a computer that is away.
    pub away: bool,
    pub letters: usize,
    pub pebbles: Vec<Pebble>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Pebble {
    pub thread_id: String,
    pub sign: Sign,
    pub angle: f32,
}

/// What `place` reads besides the map: the stored seats, slots and glazes.
#[derive(Clone, Copy)]
pub struct Kept<'a> {
    pub seats: &'a HashMap<String, usize>,
    pub slots: &'a HashMap<String, usize>,
    pub dials: &'a HashMap<String, usize>,
    /// Projects the person just brought back from the history.
    pub back: &'a HashSet<String>,
    /// The project whose sheet is open: it never folds away under the
    /// person's eyes, though being read made it one of the quiet ones.
    pub open: Option<&'a str>,
}

/// What a task says on the map. A helper that failed went back to the agent
/// that sent it, which tries again or says so; it is red only while the
/// gateway lists it among what waits for a person.
pub fn sign_of_task(map: &MissionMap, task: &MapTask) -> Sign {
    let listed = || {
        map.attention
            .iter()
            .any(|a| a.kind == AttentionKind::Broken && a.thread_id == task.thread_id)
    };
    match Sign::of_task(task.state) {
        Sign::Broken if !listed() => Sign::Still,
        sign => sign,
    }
}

/// The strongest thing a project says, its tasks and its open questions
/// included.
pub fn sign_of(map: &MissionMap, project: &MapProject) -> Sign {
    let asked = map
        .attention
        .iter()
        .filter(|a| a.root_thread_id == project.project_id || a.thread_id == project.lead_thread_id)
        .map(|a| match a.kind {
            AttentionKind::Broken => Sign::Broken,
            _ => Sign::Asks,
        });
    let tasks = project.tasks.iter().map(|t| sign_of_task(map, t));
    let own = match project.state {
        MapProjectState::CompleteUnread => Sign::News,
        MapProjectState::Planning => Sign::Working,
        _ if project.working_since.is_some() => Sign::Working,
        _ => Sign::Still,
    };
    asked.chain(tasks).chain([own]).max().unwrap_or_default()
}

fn tally(map: &MissionMap, profile: &MapProfile) -> Tally {
    let mut t = Tally::default();
    let count = |state: MapTaskState| {
        profile
            .projects
            .iter()
            .flat_map(|p| &p.tasks)
            .filter(|x| x.state == state)
            .count() as u32
    };
    let of =
        |f: &dyn Fn(&MapProject) -> bool| profile.projects.iter().filter(|p| f(p)).count() as u32;
    let mine = || {
        map.attention
            .iter()
            .filter(|a| a.profile_id == profile.profile_id)
    };
    let asked = mine().filter(|a| a.kind != AttentionKind::Broken).count() as u32;
    t.asks = asked.max(count(MapTaskState::NeedsYou));
    t.broken = mine().filter(|a| a.kind == AttentionKind::Broken).count() as u32;
    // A lead at work with tasks of its own is one thing at work, not two; and
    // one that waits for a word still runs, but works on nothing.
    let waits = |p: &MapProject| {
        mine().any(|a| a.kind != AttentionKind::Broken && a.thread_id == p.lead_thread_id)
    };
    t.working = count(MapTaskState::Working)
        + of(&|p| {
            (p.working_since.is_some() || p.state == MapProjectState::Planning)
                && p.tasks.is_empty()
                && !waits(p)
        });
    t.news = of(&|p| {
        p.state == MapProjectState::CompleteUnread
            || p.tasks.iter().any(|x| x.state == MapTaskState::NewResult)
    });
    t.idle = of(&|p| p.state == MapProjectState::Parked) + profile.parked_projects.len() as u32;
    t
}

/// The lowest numbers nobody holds, for everyone in `ids` without one; the
/// stored ones stay. Served in the order given.
fn numbered<'a>(
    ids: impl Iterator<Item = &'a str> + Clone,
    stored: &HashMap<String, usize>,
) -> HashMap<&'a str, usize> {
    let mut taken = HashSet::new();
    let mut out = HashMap::new();
    for id in ids.clone() {
        if let Some(n) = stored.get(id).copied()
            && taken.insert(n)
        {
            out.insert(id, n);
        }
    }
    for id in ids {
        if !out.contains_key(id) {
            let n = (0..).find(|n| !taken.contains(n)).unwrap_or(0);
            taken.insert(n);
            out.insert(id, n);
        }
    }
    out
}

/// Each profile's glaze: the stored one, else the one its id leans to, or
/// the next one no present profile wears yet.
fn glazes<'a>(map: &'a MissionMap, stored: &HashMap<String, usize>) -> HashMap<&'a str, usize> {
    let count = super::glaze::NAMES.len();
    let mut ids: Vec<&str> = map.profiles.iter().map(|p| p.profile_id.as_str()).collect();
    ids.sort_unstable();
    let mut out = HashMap::new();
    let mut worn = vec![0usize; count];
    for id in &ids {
        if let Some(dial) = stored.get(*id).copied().filter(|d| *d < count) {
            worn[dial] += 1;
            out.insert(*id, dial);
        }
    }
    for id in &ids {
        if out.contains_key(id) {
            continue;
        }
        let least = worn.iter().copied().min().unwrap_or(0);
        let start = super::glaze::preferred(id);
        let pick = (0..count)
            .map(|o| (start + o) % count)
            .find(|i| worn[*i] == least)
            .unwrap_or(start);
        worn[pick] += 1;
        out.insert(*id, pick);
    }
    out
}

/// `n` bearings round a ring, half on either side: nothing right in front
/// of what they go round, nor hidden right behind it, and a clear side for
/// every name.
fn round(n: usize, i: usize) -> f32 {
    const REACH: f32 = 0.9;
    let right = n.div_ceil(2);
    let (side, of, at) = if i < right {
        (TAU / 4., right, i)
    } else {
        // On round the ring: up the right side, down the left.
        (TAU * 0.75, n - right, i - right)
    };
    // Evenly up the page, not along the ring: each name gets the same room.
    let up = (at as f32 + 0.5) / of as f32 * 2. - 1.;
    side + (REACH * up).asin()
}

fn moons(
    map: &MissionMap,
    profile: &MapProfile,
    slots: &HashMap<String, usize>,
    kept: &Kept,
) -> (Vec<Moon>, Vec<String>) {
    let mut all: Vec<(&MapProject, bool, Sign)> = profile
        .projects
        .iter()
        .map(|p| (p, p.state == MapProjectState::Parked, sign_of(map, p)))
        .chain(
            profile
                .parked_projects
                .iter()
                .map(|p| (p, true, sign_of(map, p))),
        )
        .collect();
    // Past the most a planet carries, the quietest and oldest fold: never
    // one the person keeps, or just asked back. What is being worked on now
    // comes before the results of before.
    let calls = |sign: Sign| match sign {
        Sign::Asks => 0,
        Sign::Broken => 1,
        Sign::Working => 2,
        Sign::News => 3,
        Sign::Still => 4,
    };
    all.sort_by_key(|(p, parked, sign)| {
        (
            *parked && *sign == Sign::Still,
            calls(*sign),
            !p.keep && !kept.back.contains(&p.project_id),
            std::cmp::Reverse(p.last_activity_at),
            p.project_id.clone(),
        )
    });
    // It takes the last place, so no other moon changes its ring.
    let open = all
        .iter()
        .position(|(p, _, _)| kept.open == Some(p.project_id.as_str()));
    if let Some(at) = open.filter(|at| *at >= MAX_MOONS) {
        all.swap(at, MAX_MOONS - 1);
    }
    let more = all
        .split_off(all.len().min(MAX_MOONS))
        .into_iter()
        .map(|(p, _, _)| p.project_id.clone())
        .collect();
    let resting = |(_, parked, sign): &(&MapProject, bool, Sign)| *parked && *sign == Sign::Still;
    let live = all.iter().filter(|x| !resting(x)).count();
    // The inner ring is what is live; idle work joins it only when it has it
    // to itself. In a crowd what matters most stands on the outer one: its
    // name has clear room there, while one further in has a neighbour where
    // its name would go.
    let crowd = all.len() > INNER_RING;
    let front = live
        .min(INNER_RING)
        .max(all.len().saturating_sub(INNER_RING));
    let mut on: Vec<_> = all
        .iter()
        .enumerate()
        .map(|(i, x)| {
            let outer = if crowd {
                i < front
            } else {
                live > 0 && resting(x)
            };
            (*x, u8::from(outer))
        })
        .collect();
    // Every moon has a bearing of its own, whichever ring it is on, so no
    // line and no name lies on another.
    on.sort_by_key(|((p, _, _), _)| {
        (
            slots.get(&p.project_id).copied().unwrap_or(usize::MAX),
            p.project_id.clone(),
        )
    });
    let n = on.len();
    let out = on
        .into_iter()
        .enumerate()
        .map(|(i, ((project, parked, sign), ring))| {
            let shown = project.tasks.len().min(MAX_PEBBLES);
            let mut tasks: Vec<_> = project.tasks.iter().collect();
            tasks.sort_by_key(|t| (std::cmp::Reverse(sign_of_task(map, t)), t.thread_id.clone()));
            tasks.truncate(shown);
            tasks.sort_by_key(|t| t.thread_id.clone());
            Moon {
                project_id: project.project_id.clone(),
                sign,
                ring,
                angle: round(n, i),
                parked,
                away: project.runs_on.as_ref().is_some_and(|e| !e.reachable),
                letters: project.title.chars().count(),
                pebbles: tasks
                    .into_iter()
                    .enumerate()
                    .map(|(j, t)| Pebble {
                        thread_id: t.thread_id.clone(),
                        sign: sign_of_task(map, t),
                        angle: round(shown, j),
                    })
                    .collect(),
            }
        })
        .collect();
    (out, more)
}

/// The bearing of the `rank`th of `n`: round from the person's side, with a
/// gap on the far one, where the lantern would hide whoever stood there.
fn bearing(rank: usize, n: usize) -> f32 {
    const ROUND: f32 = 0.87;
    let half = if n.is_multiple_of(2) { 0.5 } else { 0. };
    let turn = (rank as f32 + half) / n as f32;
    let turn = if turn > 0.5 { turn - 1. } else { turn };
    FRAC_PI_2 + TAU * turn * ROUND
}

/// Let planets that stand too close step aside, along their orbits only:
/// how near one is to Nova means something, its exact bearing does not.
fn step_aside(planets: &mut [Planet]) {
    const ROUNDS: usize = 160;
    for round in 0..ROUNDS {
        // A crowd cannot all have what one or two would: every round asks
        // for a little less, down to what keeps them from touching.
        let gives = round as f32 / ROUNDS as f32;
        let (apart_by, aslant) = (APART + (18. - APART) * gives, 0.66 + 0.34 * gives);
        let mut moved = false;
        for i in 0..planets.len() {
            for j in i + 1..planets.len() {
                let (a, b) = (&planets[i], &planets[j]);
                let at = |p: &Planet| [p.orbit * p.angle.cos(), p.orbit * p.angle.sin()];
                let (pa, pb) = (at(a), at(b));
                // Seen aslant, depth counts for less: what stands behind
                // another needs more floor between them.
                let d = (pa[0] - pb[0]).hypot((pa[1] - pb[1]) * aslant);
                let want = a.r + b.r + apart_by;
                if d >= want {
                    continue;
                }
                let apart = (b.angle - a.angle + TAU / 2.).rem_euclid(TAU) - TAU / 2.;
                let side = if apart >= 0. { 1. } else { -1. };
                let push = (want - d) * 0.3 + 0.5;
                let (oa, ob) = (a.orbit, b.orbit);
                planets[i].angle -= side * push / oa;
                planets[j].angle += side * push / ob;
                moved = true;
            }
        }
        if !moved {
            return;
        }
    }
}

pub fn place(map: &MissionMap, kept: &Kept) -> Sky {
    let dials = glazes(map, kept.dials);
    let seats = numbered(
        map.profiles.iter().map(|p| p.profile_id.as_str()),
        kept.seats,
    );
    // Bearings: by section, then by seat.
    let mut order: BTreeMap<(Option<&str>, usize), usize> = BTreeMap::new();
    for (index, p) in map.profiles.iter().enumerate() {
        order.insert((p.section.as_deref(), seats[p.profile_id.as_str()]), index);
    }
    let n = map.profiles.len().max(1);
    let mut second = 0;
    let mut planets: Vec<Planet> = Vec::with_capacity(n);
    let mut slots = HashMap::new();
    for (rank, index) in order.into_values().enumerate() {
        let profile = &map.profiles[index];
        let projects = profile.projects.iter().chain(&profile.parked_projects);
        let mine: HashMap<String, usize> =
            numbered(projects.map(|p| p.project_id.as_str()), kept.slots)
                .into_iter()
                .map(|(k, v)| (k.to_string(), v))
                .collect();
        let tally = tally(map, profile);
        let orbit = match tally.sign() {
            Sign::Asks | Sign::Broken => 0,
            Sign::Working if second >= CROWD => 2,
            Sign::News | Sign::Working => {
                second += 1;
                1
            }
            // Quiet ones take the two outer orbits in turn: room for names.
            // With few profiles the garden is a smaller one.
            Sign::Still if n <= 5 => 2,
            Sign::Still => 2 + rank % 2,
        };
        let open = profile.projects.len() as f32;
        let r = (19. + 4.6 * open.sqrt() + (1. + profile.settled_count as f32).ln()).min(36.);
        let (moons, more) = moons(map, profile, &mine, kept);
        slots.extend(mine);
        planets.push(Planet {
            profile_id: profile.profile_id.clone(),
            index,
            dial: dials[profile.profile_id.as_str()],
            angle: bearing(rank, n),
            orbit: ORBITS[orbit],
            r,
            letters: profile.display_name.chars().count(),
            tally,
            moons,
            more,
        });
    }
    step_aside(&mut planets);
    let on = |o: f32| planets.iter().any(|p| (p.orbit - o).abs() < 0.5);
    let orbits = ORBITS.map(|o| if on(o) { o } else { 0. });
    let garden = orbits.iter().copied().fold(ORBITS[1], f32::max);
    planets.sort_by_key(|p| p.index);
    Sky {
        planets,
        orbits,
        garden,
        seats: seats.into_iter().map(|(k, v)| (k.to_string(), v)).collect(),
        slots,
        dials: dials.into_iter().map(|(k, v)| (k.to_string(), v)).collect(),
    }
}

impl Sky {
    pub fn planet(&self, profile_id: &str) -> Option<&Planet> {
        self.planets.iter().find(|p| p.profile_id == profile_id)
    }

    /// The planet and moon of a project.
    pub fn moon(&self, project_id: &str) -> Option<(&Planet, &Moon)> {
        self.planets
            .iter()
            .find_map(|p| Some((p, p.moons.iter().find(|m| m.project_id == project_id)?)))
    }

    /// The planet and moon a task goes round.
    pub fn pebble(&self, thread_id: &str) -> Option<(&Planet, &Moon, &Pebble)> {
        self.planets.iter().find_map(|p| {
            p.moons
                .iter()
                .find_map(|m| Some((p, m, m.pebbles.iter().find(|t| t.thread_id == thread_id)?)))
        })
    }
}

#[cfg(test)]
#[path = "sky_tests.rs"]
mod tests;
