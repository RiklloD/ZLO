//! The keyboard's way round the garden: the planets in the order they stand
//! round the lantern, section by section, and on into the moons and pebbles
//! of the one the person is at. What the cursor is on lights in the garden;
//! there is no list of it.

use rune::Tx;

use super::model::NodeId;
use super::sky::Planet;
use crate::state::State;

/// The planets as they stand: section by section, then seat by seat.
pub(super) fn order(s: &State) -> Vec<&Planet> {
    let m = &s.mission;
    let mut all: Vec<&Planet> = m.sky.planets.iter().collect();
    all.sort_by_key(|x| {
        let section = m.store.map.profiles.get(x.index);
        (
            section.and_then(|p| p.section.as_deref()),
            m.sky.seats.get(&x.profile_id).copied(),
        )
    });
    all
}

/// Everything the keyboard walks: the planets, and under the one the person
/// is at its moons and their pebbles.
fn stops(s: &State) -> Vec<NodeId> {
    let mut out = Vec::new();
    for planet in order(s) {
        out.push(NodeId::Profile(planet.profile_id.clone()));
        if s.mission.focus.as_ref() != Some(&planet.profile_id) {
            continue;
        }
        for moon in &planet.moons {
            out.push(NodeId::Project(moon.project_id.clone()));
            out.extend(
                moon.pebbles
                    .iter()
                    .map(|t| NodeId::Task(t.thread_id.clone())),
            );
        }
    }
    out
}

/// Move the cursor one stop on (`forward`) or back, wrapping. What it is on
/// lights in the garden.
pub fn walk(s: &mut State, forward: bool, tx: &mut Tx) -> bool {
    let stops = stops(s);
    let n = stops.len();
    if n == 0 {
        return false;
    }
    let at = s
        .mission
        .cursor
        .as_ref()
        .and_then(|c| stops.iter().position(|id| id == c));
    let next = match (at, forward) {
        (None, true) => 0,
        (None, false) => n - 1,
        (Some(i), true) => (i + 1) % n,
        (Some(i), false) => (i + n - 1) % n,
    };
    tx.animated();
    let to = stops[next].clone();
    s.mission.hover = Some(to.clone());
    s.mission.cursor = Some(to);
    // `Enter` is for what the cursor is on now.
    s.mission.walked = None;
    true
}

/// `Enter`: go to what the cursor is on.
pub fn activate(s: &mut State, tx: &mut Tx) -> bool {
    let Some(id) = s.mission.cursor.clone() else {
        return false;
    };
    tx.animated();
    match &id {
        NodeId::Profile(profile_id) => press(s, profile_id),
        other => super::open_node(s, other, tx),
    }
    true
}

/// Fly to a planet, or back out of the one the person is at.
fn press(s: &mut State, profile_id: &str) {
    let there = s.mission.focus.as_deref() == Some(profile_id);
    if there && s.mission.selected.is_none() {
        super::overview(s);
    } else {
        super::close_panels(s);
        super::focus_profile(s, profile_id);
    }
}
