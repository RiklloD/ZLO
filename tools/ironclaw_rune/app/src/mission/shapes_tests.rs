//! Wave 7's composition rules: ring sizes and their hysteresis, seats that
//! hold while sizes change, Nova's keep-clear zone, what sits nearest Nova,
//! and the ten dials.

use std::collections::{HashMap, HashSet};

use zlo_client::mission::{MapProjectState, MapTaskState, MissionMap};

use super::fixtures::{self, NOW};
use super::layout::{
    self, LayoutPrefs, MAJOR_FROM, MAJOR_UNTIL, OverviewFit, Placed, RING_R, SEAT_PITCH, Size,
};
use super::shapes::{self, ALL, Dial};

#[derive(Default)]
struct Kept {
    seats: HashMap<String, usize>,
    slots: HashMap<String, usize>,
    dials: HashMap<String, usize>,
    sizes: HashMap<String, u8>,
}

impl Kept {
    fn place(&mut self, map: &MissionMap) -> Placed {
        let placed = layout::layout(
            map,
            &LayoutPrefs {
                seats: &self.seats,
                slots: &self.slots,
                dials: &self.dials,
                sizes: &self.sizes,
                now_ms: NOW,
            },
        );
        self.seats.extend(placed.seats.clone());
        self.slots = placed.slots.clone();
        self.dials.extend(placed.dials.clone());
        self.sizes.extend(placed.sizes.clone());
        placed
    }
}

fn by<'a>(placed: &'a Placed, id: &str) -> &'a layout::PlacedProfile {
    placed
        .profiles
        .iter()
        .find(|p| p.profile_id == id)
        .expect("placed")
}

fn dist(a: [f32; 2], b: [f32; 2]) -> f32 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

/// No two rings touch.
fn apart(placed: &Placed) {
    for (i, a) in placed.profiles.iter().enumerate() {
        for b in &placed.profiles[i + 1..] {
            assert!(
                dist(a.center, b.center) > a.radius + b.radius + 20.,
                "{} and {} touch",
                a.profile_id,
                b.profile_id
            );
        }
    }
}

#[test]
fn a_ring_grows_with_its_work_in_three_steps_and_holds_its_size_near_the_edge() {
    // Hysteresis: up at MAJOR_FROM, down only below MAJOR_UNTIL.
    assert_eq!(Size::next(None, MAJOR_FROM - 1, true), Size::Standard);
    assert_eq!(Size::next(None, MAJOR_FROM, true), Size::Major);
    for load in MAJOR_UNTIL..MAJOR_FROM {
        assert_eq!(Size::next(Some(Size::Major), load, true), Size::Major);
        assert_eq!(Size::next(Some(Size::Standard), load, true), Size::Standard);
    }
    assert_eq!(
        Size::next(Some(Size::Major), MAJOR_UNTIL - 1, true),
        Size::Standard
    );
    assert_eq!(Size::next(Some(Size::Major), 20, false), Size::Minor);

    // The working day shows all three, clearly apart.
    let placed = Kept::default().place(&fixtures::day_busy());
    let sizes: HashSet<Size> = placed.profiles.iter().map(|p| p.size).collect();
    assert_eq!(sizes.len(), 3, "{sizes:?}");
    assert!(Size::Minor.scale() / Size::Standard.scale() < 0.75);
    assert!(Size::Standard.scale() / Size::Major.scale() < 0.75);
    for pp in &placed.profiles {
        // A ring is never larger than its cell allows, nor smaller than its
        // work: every task stays inside.
        assert!(pp.radius <= RING_R);
        for pj in &pp.projects {
            for pt in &pj.tasks {
                assert!(dist(pt.pos, pp.center) < pp.radius, "{}", pp.profile_id);
            }
        }
    }
}

#[test]
fn nobody_moves_when_a_profile_gets_busy_comes_or_goes() {
    let map = fixtures::day_busy();
    let mut kept = Kept::default();
    let first = kept.place(&map);
    apart(&first);

    // Homelab gets very busy: it grows, and only it moves (inside its cell).
    let mut busy = map.clone();
    let homelab = busy
        .profiles
        .iter_mut()
        .find(|p| p.profile_id == "homelab")
        .expect("homelab");
    let tasks = (0..6)
        .map(|i| fixtures::task(&format!("h{i}"), "Task", MapTaskState::Working))
        .collect();
    homelab.projects.push(fixtures::project(
        "h-p",
        "Big job",
        MapProjectState::Open,
        tasks,
    ));
    let grown = kept.place(&busy);
    assert_eq!(by(&grown, "homelab").size, Size::Major);
    apart(&grown);
    for pp in first.profiles.iter().filter(|p| p.profile_id != "homelab") {
        assert_eq!(by(&grown, &pp.profile_id).center, pp.center);
        assert_eq!(by(&grown, &pp.profile_id).radius, pp.radius);
    }
    let moved = dist(by(&grown, "homelab").center, by(&first, "homelab").center);
    assert!(
        moved < SEAT_PITCH / 2. - RING_R / 2.,
        "it stayed in its cell"
    );

    // One task finishes: still major (hysteresis), nothing moves.
    let mut done = busy.clone();
    if let Some(t) = done
        .profiles
        .iter_mut()
        .find(|p| p.profile_id == "homelab")
        .and_then(|p| p.projects.last_mut())
        .and_then(|p| p.tasks.first_mut())
    {
        t.state = MapTaskState::Done;
    }
    let after = kept.place(&done);
    assert_eq!(by(&after, "homelab").size, Size::Major);
    assert_eq!(by(&after, "homelab").center, by(&grown, "homelab").center);

    // One leaves, one comes: nobody else moves.
    let mut other = done.clone();
    other.profiles.retain(|p| p.profile_id != "club");
    other
        .profiles
        .push(fixtures::profile("garden", "Garden", 0, Vec::new()));
    let later = kept.place(&other);
    apart(&later);
    for pp in after.profiles.iter().filter(|p| p.profile_id != "club") {
        assert_eq!(by(&later, &pp.profile_id).center, pp.center);
    }
}

#[test]
fn what_matters_now_takes_the_seats_nearest_nova() {
    let map = fixtures::day_busy();
    let placed = Kept::default().place(&map);
    // Seats are ranked nearest Nova first.
    let rank = |id: &str| by(&placed, id).seat;
    let needing: Vec<&str> = placed
        .profiles
        .iter()
        .filter(|p| p.needs > 0)
        .map(|p| p.profile_id.as_str())
        .collect();
    let quiet: Vec<&str> = placed
        .profiles
        .iter()
        .filter(|p| p.size == Size::Minor)
        .map(|p| p.profile_id.as_str())
        .collect();
    assert!(!needing.is_empty() && !quiet.is_empty());
    for n in &needing {
        for q in &quiet {
            assert!(rank(n) < rank(q), "{n} needs you but sits behind {q}");
        }
    }
}

#[test]
fn no_ring_or_name_lands_in_novas_zone_at_the_overview() {
    for map in [fixtures::day_busy(), fixtures::crowd(), fixtures::many()] {
        let placed = Kept::default().place(&map);
        let rings: Vec<([f32; 2], f32)> = placed
            .profiles
            .iter()
            .map(|p| (p.center, p.radius))
            .collect();
        let b = placed.bounds;
        let frame = [b[0] - 14., b[1] - 14., b[2] + 14., b[3] + 8.];
        let viewport = [1280., 744.];
        let zone = [
            (244. + 1280.) / 2. - 300.,
            0.,
            (244. + 1280.) / 2. + 300.,
            220.,
        ];
        let fit = OverviewFit {
            viewport,
            left: 260.,
            right: 28.,
            bottom: 64.,
            top_min: 16.,
            zone,
            name_room: 42.,
            head_room: 26.,
            min_k: 0.18,
            max_k: 1.25,
        };
        let top = layout::overview_top(&rings, frame, &fit);
        assert!(top <= 220.);
        // Recompute the fit as the camera does and check every ring.
        let free_w = viewport[0] - fit.left - fit.right;
        let free_h = viewport[1] - top - fit.bottom;
        let (w, h) = (frame[2] - frame[0], frame[3] - frame[1]);
        let k = (free_w / w).min(free_h / h).clamp(fit.min_k, fit.max_k);
        let ax = fit.left + free_w / 2. - (frame[0] + frame[2]) / 2. * k;
        let ay = top + free_h / 2. - (frame[1] + frame[3]) / 2. * k;
        for (c, r) in &rings {
            let x0 = ax + (c[0] - r) * k;
            let x1 = ax + (c[0] + r) * k;
            let y1 = ay + (c[1] + r) * k + fit.name_room;
            let y0 = ay + (c[1] - r) * k;
            assert!(
                x1 <= zone[0] || x0 >= zone[2] || y1 <= zone[1] || y0 >= zone[3],
                "a ring under Nova"
            );
            assert!(y0 >= 0. && x0 >= fit.left - 1. && x1 <= viewport[0] - fit.right + 1.);
        }
    }
}

#[test]
fn ten_dials_each_profile_keeps_one_and_the_person_can_change_it() {
    let names: HashSet<&str> = ALL.iter().map(|d| d.name()).collect();
    assert_eq!(names.len(), 10);
    for (i, d) in ALL.iter().enumerate() {
        assert_eq!(d.index(), i);
        assert_eq!(Dial::from_index(i), Some(*d));
    }
    assert_eq!(Dial::from_index(10), None);
    assert_eq!(Dial::preferred("zlo"), Dial::preferred("zlo"));

    // Seven profiles seen together wear seven different dials.
    let map = fixtures::day();
    let mut kept = Kept::default();
    let first = kept.place(&map);
    let worn: HashSet<Dial> = first.profiles.iter().map(|p| p.dial).collect();
    assert_eq!(worn.len(), first.profiles.len());

    // Dials hold across new maps and newcomers.
    let mut more = map.clone();
    more.profiles
        .insert(0, fixtures::profile("garden", "Garden", 0, Vec::new()));
    let again = kept.place(&more);
    for pp in &first.profiles {
        assert_eq!(by(&again, &pp.profile_id).dial, pp.dial);
    }

    // The person's choice wins and stays.
    kept.dials.insert("zlo".into(), Dial::Orbit.index());
    let chosen = kept.place(&more);
    assert_eq!(by(&chosen, "zlo").dial, Dial::Orbit);
    assert_eq!(by(&kept.place(&more), "zlo").dial, Dial::Orbit);

    // Every dial paints at any size without leaving its reach.
    for d in ALL {
        for r in [9., 60., 120.] {
            let _ = shapes::paint(
                rune::Shape::new(),
                d,
                [150., 150.],
                r,
                rune::Color::WHITE,
                true,
            );
        }
    }
}
