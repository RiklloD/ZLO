//! The ten glazes a planet can wear (`orrery.wgsl` paints them). A profile
//! keeps its own: the first comes from its id and is stored when it is first
//! seen, so two profiles rarely share one, and the person changes it from the
//! command menu.

/// In the order they are stored by: only ever add at the end.
pub const NAMES: [&str; 10] = [
    "Plain", "Banded", "Dipped", "Marble", "Strata", "Ringed", "Pocked", "Speckled", "Swirl",
    "Fluted",
];

/// The glaze `profile_id` leans to.
pub fn preferred(profile_id: &str) -> usize {
    let mut h: u32 = 0x811c_9dc5;
    for b in profile_id.bytes() {
        h ^= u32::from(b);
        h = h.wrapping_mul(0x0100_0193);
    }
    (h % NAMES.len() as u32) as usize
}

/// `mission-planets`: one planet of each glaze.
pub fn scene(s: &mut crate::state::State) {
    use super::fixtures::{profile, project, task};
    use zlo_client::mission::{MapProjectState, MapTaskState, MissionMap};
    let profiles = NAMES
        .iter()
        .enumerate()
        .map(|(i, name)| {
            let id = format!("glaze-{i}");
            let projects = (0..i % 4)
                .map(|j| {
                    let pid = format!("{id}-p{j}");
                    let tasks = vec![task(&format!("{pid}-t"), "Task", MapTaskState::Working)];
                    project(&pid, "Project", MapProjectState::Open, tasks)
                })
                .collect();
            profile(&id, name, 3, projects)
        })
        .collect();
    super::fixtures::scene(s, MissionMap::default());
    for i in 0..NAMES.len() {
        s.prefs.mission_dials.insert(format!("glaze-{i}"), i);
    }
    super::set_map(
        s,
        MissionMap {
            revision: 1,
            profiles,
            ..MissionMap::default()
        },
    );
}
