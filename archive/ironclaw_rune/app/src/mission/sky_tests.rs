use std::collections::HashMap;

use zlo_client::mission::{MapProjectState, MapTaskState, MissionMap};

use super::super::fixtures::{self, profile, project, task};
use super::*;

fn placed(map: &MissionMap) -> Sky {
    placed_with(map, &[])
}

/// With `back`, the projects the person just brought back.
fn placed_with(map: &MissionMap, back: &[&str]) -> Sky {
    let none = HashMap::new();
    let back = back.iter().map(|id| id.to_string()).collect();
    place(
        map,
        &Kept {
            seats: &none,
            slots: &none,
            dials: &none,
            back: &back,
            open: None,
        },
    )
}

fn at(p: &Planet) -> [f32; 2] {
    [p.orbit * p.angle.cos(), p.orbit * p.angle.sin()]
}

#[test]
fn no_two_planets_touch_however_many_there_are() {
    for map in [
        fixtures::day(),
        fixtures::crowd(),
        fixtures::many(),
        fixtures::day_busy(),
    ] {
        let sky = placed(&map);
        assert_eq!(sky.planets.len(), map.profiles.len());
        for (i, a) in sky.planets.iter().enumerate() {
            for b in &sky.planets[i + 1..] {
                let d = (at(a)[0] - at(b)[0]).hypot(at(a)[1] - at(b)[1]);
                assert!(
                    d > a.r + b.r + 12.,
                    "{} touches {}: {d}",
                    a.profile_id,
                    b.profile_id
                );
            }
        }
    }
}

#[test]
fn what_wants_the_person_is_nearest_nova() {
    let map = MissionMap {
        profiles: vec![
            profile("quiet", "Quiet", 3, vec![]),
            profile(
                "asks",
                "Asks",
                0,
                vec![project(
                    "a",
                    "A",
                    MapProjectState::Open,
                    vec![task("t", "T", MapTaskState::NeedsYou)],
                )],
            ),
            profile(
                "runs",
                "Runs",
                0,
                vec![project(
                    "b",
                    "B",
                    MapProjectState::Open,
                    vec![task("u", "U", MapTaskState::Working)],
                )],
            ),
        ],
        ..MissionMap::default()
    };
    let sky = placed(&map);
    let orbit = |id: &str| sky.planet(id).expect("placed").orbit;
    assert!(orbit("asks") < orbit("runs") && orbit("runs") < orbit("quiet"));
}

/// A person learns where a profile is: work starting or ending there moves
/// it nearer or farther, never round to somebody else's bearing.
#[test]
fn a_profile_keeps_its_bearing_when_its_work_changes() {
    let quiet = |busy: bool| MissionMap {
        profiles: (0..5)
            .map(|i| {
                let work = if busy && i == 2 {
                    vec![project(
                        "p",
                        "P",
                        MapProjectState::Open,
                        vec![task("t", "T", MapTaskState::Working)],
                    )]
                } else {
                    vec![]
                };
                profile(&format!("p{i}"), "P", 1, work)
            })
            .collect(),
        ..MissionMap::default()
    };
    let before = placed(&quiet(false));
    let after = place(
        &quiet(true),
        &Kept {
            seats: &before.seats,
            slots: &before.slots,
            dials: &before.dials,
            back: &Default::default(),
            open: None,
        },
    );
    for (a, b) in before.planets.iter().zip(&after.planets) {
        assert!(
            (a.angle - b.angle).abs() < 0.2,
            "{} moved round",
            a.profile_id
        );
        assert_eq!(a.dial, b.dial);
    }
}

/// Idle work stays in sight until the person settles it.
#[test]
fn idle_projects_stay_as_moons_on_the_outer_ring() {
    let mut p = profile(
        "p",
        "P",
        0,
        vec![
            project(
                "live",
                "Live",
                MapProjectState::Open,
                vec![task("t", "T", MapTaskState::Working)],
            ),
            project("idle", "Idle", MapProjectState::Parked, vec![]),
        ],
    );
    p.parked_projects = vec![project("old", "Old", MapProjectState::Parked, vec![])];
    let sky = placed(&MissionMap {
        profiles: vec![p],
        ..MissionMap::default()
    });
    let ring = |id: &str| sky.moon(id).expect("a moon").1.ring;
    assert_eq!((ring("live"), ring("idle"), ring("old")), (0, 1, 1));
}

#[test]
fn a_crowded_planet_folds_its_quietest_and_never_what_asks() {
    let mut projects: Vec<_> = (0..20)
        .map(|i| {
            project(
                &format!("p{i:02}"),
                "P",
                MapProjectState::CompleteRead,
                vec![],
            )
        })
        .collect();
    projects.push(project(
        "asks",
        "Asks",
        MapProjectState::Open,
        vec![task("t", "T", MapTaskState::NeedsYou)],
    ));
    let sky = placed(&MissionMap {
        profiles: vec![profile("p", "P", 0, projects)],
        ..MissionMap::default()
    });
    let planet = &sky.planets[0];
    assert_eq!(planet.moons.len(), MAX_MOONS);
    assert_eq!(planet.more.len(), 21 - MAX_MOONS);
    assert_eq!(sky.moon("asks").expect("shown").1.sign, Sign::Asks);
}

/// Fourteen unread results stood round a planet, and the one thing its agent
/// was at that moment working on was folded away behind them.
#[test]
fn what_is_worked_on_now_stands_before_old_results() {
    let results = (0..20).map(|i| {
        let state = MapProjectState::CompleteUnread;
        project(&format!("p{i:02}"), "P", state, vec![])
    });
    let mut projects: Vec<_> = results.collect();
    let mut now = project("now", "Now", MapProjectState::Open, vec![]);
    now.working_since = Some(1);
    now.last_activity_at -= 3_600_000;
    projects.push(now);
    let sky = placed(&MissionMap {
        profiles: vec![profile("p", "P", 0, projects)],
        ..MissionMap::default()
    });
    let now = sky.moon("now").expect("shown").1;
    assert_eq!(now.sign, Sign::Working);
    // In front, where its name has clear room: on the inner ring an old
    // result stood where it would be written.
    assert_eq!(now.ring, 1);
    let inner = sky.planets[0].moons.iter().filter(|m| m.ring == 0).count();
    assert_eq!(inner, 7);
}

/// Reopened from the history of a crowded planet, it went straight into the
/// fold: the person had brought it back and could not see it.
#[test]
fn what_the_person_brings_back_or_keeps_is_never_folded() {
    let mut projects: Vec<_> = (0..20)
        .map(|i| {
            let state = MapProjectState::CompleteRead;
            let mut p = project(&format!("p{i:02}"), "P", state, vec![]);
            p.last_activity_at -= i * 60_000;
            p
        })
        .collect();
    projects[18].keep = true;
    let map = MissionMap {
        profiles: vec![profile("p", "P", 0, projects)],
        ..MissionMap::default()
    };
    let shown = |sky: &Sky, id: &str| sky.moon(id).is_some();
    let sky = placed(&map);
    assert!(shown(&sky, "p18") && !shown(&sky, "p19"));
    let sky = placed_with(&map, &["p19"]);
    assert!(shown(&sky, "p19") && shown(&sky, "p18") && !shown(&sky, "p17"));
    assert_eq!(sky.planets[0].moons.len(), MAX_MOONS);
}

/// "1 waits on you · 1 working" for one letter that waits to be saved.
#[test]
fn what_waits_for_a_word_is_not_working_too() {
    let mut letter = project("letter", "The letter", MapProjectState::Planning, vec![]);
    letter.working_since = Some(1);
    let mut map = fixtures::empty();
    map.profiles = vec![profile("ops", "Ops", 0, vec![letter])];
    let tally = |map: &MissionMap| {
        let ops = placed(map).planets.remove(0);
        (ops.tally.asks, ops.tally.working)
    };
    assert_eq!(tally(&map), (0, 1));
    let lead = task("letter", "The letter", MapTaskState::Working);
    let titles = ("The letter", "The letter");
    let mut wait = fixtures::stop("ops", "letter", titles, &lead);
    wait.kind = AttentionKind::Approval;
    map.attention.push(wait);
    assert_eq!(tally(&map), (1, 0));
}

#[test]
fn only_a_stop_the_gateway_lists_is_red() {
    let failed = task("helper", "Reply with the hostname", MapTaskState::Broken);
    let mut map = fixtures::empty();
    let ping = project(
        "ping",
        "Ping the server",
        MapProjectState::CompleteUnread,
        vec![failed.clone()],
    );
    map.profiles = vec![profile("ops", "Ops", 0, vec![ping])];
    // The agent that sent the helper has answered since: there is a result
    // to read, and nothing is wrong.
    let ops = &placed(&map).planets[0];
    assert_eq!((ops.tally.broken, ops.tally.news), (0, 1));
    assert_eq!(ops.moons[0].sign, Sign::News);
    assert_eq!(ops.moons[0].pebbles[0].sign, Sign::Still);
    let titles = ("Ping the server", "Reply with the hostname");
    map.attention
        .push(fixtures::stop("ops", "ping", titles, &failed));
    let ops = &placed(&map).planets[0];
    assert_eq!((ops.tally.broken, ops.tally.sign()), (1, Sign::Broken));
    assert_eq!(ops.moons[0].pebbles[0].sign, Sign::Broken);
}
