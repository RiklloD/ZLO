//! No profile at all, one, eighteen and sixty; the smallest window ZLO
//! allows and a very large one: everything stays in reach.

use rune::Key;
use zlo_client::mission::{MapProjectState, MapTaskState};

use super::super::fixtures;
use super::*;

const SIZES: [(f32, f32); 3] = [(600., 500.), (1280., 820.), (3000., 1800.)];

/// `n` profiles, every sixth of which asks.
fn many(n: usize) -> MissionMap {
    let mut map = MissionMap {
        revision: 1,
        ..MissionMap::default()
    };
    for i in 0..n {
        let state = [
            MapTaskState::NeedsYou,
            MapTaskState::Working,
            MapTaskState::NewResult,
            MapTaskState::Done,
            MapTaskState::Queued,
            MapTaskState::Broken,
        ][i % 6];
        let tasks = vec![
            fixtures::task(&format!("n{i}-t"), "A task", state),
            fixtures::task(&format!("n{i}-u"), "Another", MapTaskState::Done),
        ];
        let id = format!("n{i}-p");
        let one = fixtures::project(&id, "A project", MapProjectState::Open, tasks);
        let name = format!("Profile number {i}");
        map.profiles
            .push(fixtures::profile(&format!("n{i}"), &name, 2, vec![one]));
    }
    map
}

#[test]
fn the_garden_stands_at_any_size_with_any_number_of_profiles() {
    for size in SIZES {
        for n in [0, 1, 18, 60] {
            let mut rt = sized(size, |s| fixtures::scene(s, many(n)));
            let why = format!("{n} profiles at {size:?}");
            let page = rect(&rt, "mc-viewport");
            let inside = |rt: &Runtime<State>, key: &str| {
                let (x, y) = middle(rt, key);
                assert!(x.is_finite() && y.is_finite(), "{why}: {key}");
                assert!(
                    x > page[0] && x < page[0] + page[2] && y > 0. && y < page[1] + page[3],
                    "{why}: {key} is off the page at {x}, {y}"
                );
            };
            inside(&rt, "mc-nova");
            for i in 0..n {
                inside(&rt, &format!("mc-core-n{i}"));
            }
            for go in [Key::Right, Key::Enter, Key::Down, Key::Escape] {
                key(&mut rt, go);
                land(&mut rt);
            }
            if n > 0 {
                rt.update(|s, tx| super::super::open_project(s, "n0-p", tx));
                land(&mut rt);
                assert_eq!(focus(&rt), Some("n0"), "{why}");
                inside(&rt, "mc-p-n0-p");
            }
        }
    }
}

#[test]
fn what_a_moon_says_ends_before_the_stage_does() {
    // As the gateway reports a run: the title fits, the line under it does not.
    let line = "The 21.12 run worked: 179 new listings, and 12 of them start in February";
    let mut read = 0;
    for size in [(900., 640.), (1280., 820.), (1352., 849.)] {
        for n in 1..=5 {
            let mut rt = sized(size, |s| {
                let mut map = many(1);
                map.profiles[0].projects = (0..n)
                    .map(|i| {
                        let done = vec![fixtures::task(
                            &format!("m{i}-t"),
                            "A task",
                            MapTaskState::NewResult,
                        )];
                        let title = ["Flats", "Zurich daily flat hunt scope"][i % 2];
                        let state = MapProjectState::CompleteUnread;
                        let mut one = fixtures::project(&format!("m{i}"), title, state, done);
                        one.outcome = Some(line.into());
                        one
                    })
                    .collect();
                fixtures::scene(s, map);
                // The sidebar covers what runs under it.
                s.workspace.sidebar.set_open(true);
            });
            rt.click("mc-core-n0");
            land(&mut rt);
            let page = rect(&rt, "mc-viewport");
            for e in rt.elements() {
                let said = e.text.as_deref().unwrap_or_default();
                let name = said == line || said == "Zurich daily flat hunt scope";
                if !name || !e.path.contains("mc-name-") || e.opacity < 0.1 {
                    continue;
                }
                read += 1;
                let [x, _, w, _] = e.rect;
                assert!(
                    x >= page[0] && x + w <= page[0] + page[2],
                    "{n} projects at {size:?}: {said:?} runs from {x} to {} on {page:?}",
                    x + w
                );
            }
        }
    }
    assert!(read > 20, "only {read} names were read");
}
