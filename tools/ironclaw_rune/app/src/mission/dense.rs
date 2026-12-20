//! `mission-dense`: a profile as a week of errands between two computers
//! leaves it. Names run a whole sentence, results are raw markdown with
//! tables in them, half the work stopped on an error, and thirty tasks hang
//! on five projects. The map has to stay readable through all of it.

use zlo_client::mission::{
    MapEnvironment, MapProjectState as P, MapTask, MapTaskState as T, MissionMap,
};

use super::fixtures::{self, NOW, profile, project, task};
use crate::state::State;

const MINUTE: i64 = 60_000;

/// A result as an agent writes it: a heading, prose, then a table.
const FLATS: &str = "## Zurich flats, 20.12.2026\n\nThe Zurich flat search for 20.12.2026 \
ran against six portals. Homegate returned HTTP 408, Flatfox timed out on DNS, and two \
agencies returned 403.\n\n| Listing | Rooms | Rent | Link |\n|---|---|---|---|\n\
| Wiedikon, near the park | 3.5 | 3,480 | https://flats.example/zuerich/8003-zuerich-a45cc6ee.html |\n\
| Oerlikon, by the station | 3 | 2,950 | https://flats.example/zuerich/8050-zuerich-dedfa9b5.html |\n\
| Altstetten | 3.5 | 3,100 | https://flats.example/zuerich/8048-zuerich-76f9b4c2.html |\n\n\
The second row matches the known listing, not a new one: matched on postcode, rooms, price and m2.";

const ASLEEP: &str = "The Mac was asleep from 09:13:23 to 09:30:29 (17 min). It woke on \
its own; the tunnel reconnected 40 s later.\n\n- No kernel panic in the log\n- Power Nap is off";

fn on(mut t: MapTask, label: &str) -> MapTask {
    t.runs_on = Some(MapEnvironment {
        environment_id: label.to_lowercase().replace(' ', "-"),
        label: label.into(),
        reachable: true,
    });
    t
}

fn found(mut t: MapTask, text: &str) -> MapTask {
    t.outcome = Some(text.into());
    t
}

fn aged(mut tasks: Vec<MapTask>) -> Vec<MapTask> {
    for (i, t) in tasks.iter_mut().enumerate() {
        t.last_activity_at = NOW - (i as i64 + 2) * 9 * MINUTE;
    }
    tasks
}

/// Fifteen profiles in two sections; the first is the dense one.
pub fn map() -> MissionMap {
    const WORD: &str = "Reply with ONLY the exact word";
    let reply = |id: &str, word: &str, state: T| {
        task(id, &format!("{WORD} {word} and nothing else."), state)
    };
    let from_mac = |id: &str, word: &str, state: T| {
        on(
            task(
                id,
                &format!("From the studio MacBook Pro: {WORD} {word} and nothing else."),
                state,
            ),
            "fedora",
        )
    };
    let mut flats = project(
        "d-flats",
        "Best flat size for two housemates",
        P::Open,
        aged(vec![
            on(
                found(task("d-f1", "Zurich flats 2026-12-20", T::NewResult), FLATS),
                "fedora",
            ),
            on(
                task("d-f2", "Flats: more central Zurich listings", T::Broken),
                "fedora",
            ),
            found(
                task("d-f3", "Send zurich-flats files to fedora", T::NewResult),
                "No files were sent. The supplied source folder is empty on this machine.",
            ),
            on(task("d-f4", "Zurich flats 2026-12-19", T::Done), "fedora"),
            on(task("d-f5", "Zurich flats 2026-12-18", T::Done), "fedora"),
            on(task("d-f6", "Zurich flats 2026-12-17", T::Done), "fedora"),
        ]),
    );
    flats.runs_on = Some(MapEnvironment {
        environment_id: "fedora".into(),
        label: "fedora".into(),
        reachable: true,
    });
    let outside = project(
        "d-outside",
        "Outside agent · this machine's operator",
        P::Open,
        aged(vec![
            found(
                reply("d-o1", "FEDORA_LIVE_OK", T::NewResult),
                "FEDORA_LIVE_OK\n\n(Ran on fedora.)",
            ),
            found(
                reply("d-o2", "FEDORA_ZERO_CONFIG_OK", T::NewResult),
                "FEDORA_ZERO_CONFIG_OK\n\n(Ran on fedora.)",
            ),
            reply("d-o3", "FEDORA_ZERO_CONFIG_OK", T::Broken),
            reply("d-o4", "FEDORA_OK", T::Broken),
            reply("d-o5", "FEDORA_OK", T::Broken),
            task(
                "d-o6",
                "Reply with ONLY your hostname and current OS kernel (`uname -sr`), nothing else.",
                T::Broken,
            ),
        ]),
    );
    let mut linked_mac = project(
        "d-mac",
        "Linked from the studio MacBook Pro",
        P::Open,
        aged(vec![
            found(
                from_mac("d-m1", "FEDORA_LIVE_OK", T::NewResult),
                "FEDORA_LIVE_OK",
            ),
            found(
                from_mac("d-m2", "FEDORA_ZERO_CONFIG_OK", T::NewResult),
                "FEDORA_ZERO_CONFIG_OK",
            ),
            from_mac("d-m3", "FEDORA_ZERO_CONFIG_OK", T::Broken),
            from_mac("d-m4", "FEDORA_OK", T::Broken),
            from_mac("d-m5", "FEDORA_OK", T::Broken),
            on(
                task(
                    "d-m6",
                    "From the studio MacBook Pro: Reply with ONLY your hostname and current OS \
                     kernel (`uname -sr`), nothing else.",
                    T::Broken,
                ),
                "fedora",
            ),
            from_mac("d-m7", "FEDORA_OK", T::Broken),
        ]),
    );
    linked_mac.runs_on = flats.runs_on.clone();
    let linked_fedora = project(
        "d-fedora",
        "Linked from fedora",
        P::Open,
        vec![found(
            task(
                "d-l1",
                "From fedora: Diagnose Mac outage + t3connect tunnel",
                T::NewResult,
            ),
            ASLEEP,
        )],
    );
    let mut default = profile(
        "default",
        "Default",
        1612,
        vec![flats, outside, linked_mac, linked_fedora],
    );
    default.parked_projects = (0..9)
        .map(|i| {
            project(
                &format!("d-parked-{i}"),
                &format!("Compare broadband offers for the flat, round {}", i + 1),
                P::Parked,
                Vec::new(),
            )
        })
        .collect();
    let names = [
        ("Techclub", "Uni"),
        ("Thesis", "Uni"),
        ("zlo mobile", "Dev"),
        ("Futurchoices", "Dev"),
        ("ZLO", "Dev"),
        ("Rune", "Dev"),
        ("Verpin", "Dev"),
        ("Ardia", "Dev"),
        ("Site", "Dev"),
        ("Exams", "Uni"),
        ("Reading", "Uni"),
        ("Home", ""),
        ("Travel", ""),
        ("Money", ""),
    ];
    let mut profiles = vec![default];
    profiles.extend(names.iter().enumerate().map(|(i, (name, section))| {
        let id = name.to_lowercase().replace(' ', "-");
        let mut one = profile(&id, name, (i as u64 * 37) % 90, Vec::new());
        one.section = (!section.is_empty()).then(|| (*section).to_string());
        one.last_activity_at = Some(NOW - (i as i64 + 1) * 90 * MINUTE);
        one
    }));
    MissionMap {
        revision: 1,
        profiles,
        attention: Vec::new(),
        nova_thread_id: None,
    }
}

/// `mission-dense`: the dense profile fills the stage.
pub fn focused(s: &mut State) {
    fixtures::scene(s, map());
    let mut tx = rune::Tx::default();
    super::focus_profile(s, "default", &mut tx);
    super::refit(s, true);
}

/// `mission-dense-overview`: the same day from the default distance.
pub fn overview(s: &mut State) {
    fixtures::scene(s, map());
}
