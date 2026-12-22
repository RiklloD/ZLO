//! The garden below the page: which bodies the picture carries and where
//! the shader finds them, which names are read, and what takes a press.

use std::collections::HashMap;
use std::f32::consts::TAU;

use rune::{Color, Pixels};

use super::super::fixtures;
use super::super::model::NodeId;
use super::super::sky::{self, Kept, Sign, Sky};
use super::cast::Set;
use super::glide::Glide;
use super::lens::{Lens, Pose};
use super::pack::{BEARINGS, Body, Inlay, MAX_BODIES, Matter, PER_TILE, SWEEP, TILES, pack};
use super::rig::{LAMP_R, LAMP_Y, Look, Rig};

const PAGE: [f32; 2] = [1280., 820.];
const LAMP: [f32; 3] = [0., LAMP_Y, 0.];

/// The picture read back the way the shader reads it.
struct Sheet(Vec<u8>);

impl Sheet {
    fn of(bodies: &[Body], lens: &Lens) -> Self {
        let out = Pixels::new();
        pack(&out, bodies, lens, PAGE, LAMP);
        Self(out.to_rgba().expect("a picture").2)
    }

    fn texel(&self, n: usize) -> [u8; 3] {
        [self.0[n * 4], self.0[n * 4 + 1], self.0[n * 4 + 2]]
    }

    fn number(&self, n: usize) -> f32 {
        let [a, b, c] = self.texel(n).map(f32::from);
        (a * 65536. + b * 256. + c) / 16_777_215. * 8192. - 4096.
    }

    /// Where the body in `slot` stands and how large it is.
    fn body(&self, slot: u8) -> [f32; 4] {
        std::array::from_fn(|i| self.number(usize::from(slot) * 10 + i))
    }

    /// The bodies the tile at `at` (page points) knows.
    fn tile(&self, at: [f32; 2]) -> Vec<u8> {
        let [x, y] = [0, 1].map(|i| (at[i] / PAGE[i] * TILES[i] as f32) as usize);
        let base = MAX_BODIES * 10 + (y * TILES[0] + x) * PER_TILE / 3;
        let slots = (0..PER_TILE / 3).flat_map(|i| self.texel(base + i));
        slots.filter(|s| *s != 255).collect()
    }

    /// The body whose inlay lies at `at` on the floor.
    fn inlay(&self, at: [f32; 2]) -> u8 {
        let rad = at[0].hypot(at[1]);
        let own = at[1].atan2(at[0]) - SWEEP * rad.ln();
        let bin = ((own / TAU + 2.).fract() * BEARINGS as f32) as usize;
        let spokes = MAX_BODIES * 10 + TILES[0] * TILES[1] * PER_TILE / 3;
        self.texel(spokes + bin)[0]
    }
}

fn above() -> Lens {
    Pose {
        target: [0.; 3],
        yaw: 0.3,
        pitch: 0.7,
        distance: 1600.,
        focal: 1600.,
        center: [PAGE[0] / 2., PAGE[1] / 2.],
    }
    .lens()
}

fn body(pos: [f32; 3], r: f32) -> Body {
    Body {
        pos,
        r,
        presence: 1.,
        ..Body::default()
    }
}

fn near(a: f32, b: f32) -> bool {
    (a - b).abs() < 0.01
}

#[test]
fn a_full_tile_drops_its_smallest_bodies_and_never_a_planet() {
    let lens = above();
    let at = [120., 30., 60.];
    let seen = lens.see(at).expect("in view");
    // A planet behind a crowd of small things, and one in front of it: the
    // crowd fills the tile either way round.
    for depth in [-20., 20.] {
        let mut bodies: Vec<Body> = (0..30)
            .map(|i| body([at[0] + i as f32 * 0.1, at[1], at[2]], 2. + i as f32 * 0.1))
            .collect();
        let step = lens.ahead.map(|a| a * depth);
        let planet = [at[0] + step[0], at[1] + step[1], at[2] + step[2]];
        bodies.insert(7, body(planet, 26.));
        let sheet = Sheet::of(&bodies, &lens);
        let tile = sheet.tile(seen.at);
        assert_eq!(tile.len(), PER_TILE);
        let sizes: Vec<f32> = tile.iter().map(|s| sheet.body(*s)[3]).collect();
        assert!(sizes.iter().any(|r| near(*r, 26.)), "the planet is gone");
        // The eleven others are the largest of the crowd, farthest first.
        let least = sizes.iter().copied().fold(f32::MAX, f32::min);
        assert!(least > 2. + 18.5 * 0.1, "{least} stayed for a larger one");
        assert!(tile.is_sorted(), "painted out of order: {tile:?}");
    }
}

#[test]
fn more_bodies_than_the_picture_holds_cost_the_smallest_and_never_what_is_seen_least() {
    let lens = above();
    // Two hundred bodies gone into the dark take nobody's place.
    let mut bodies: Vec<Body> = (0..200)
        .map(|i| Body {
            presence: 0.,
            ..body([i as f32 - 100., 20., 0.], 24.)
        })
        .collect();
    bodies.extend((0..100).map(|i| body([i as f32 * 4. - 200., 6., 100.], 3.)));
    let sheet = Sheet::of(&bodies, &lens);
    let drawn = |sheet: &Sheet, r: f32| {
        (0..MAX_BODIES)
            .filter(|s| near(sheet.body(*s as u8)[3], r))
            .count()
    };
    assert_eq!(drawn(&sheet, 3.), 100, "the unseen took their places");

    // Past the limit the small go first, in whatever order they came.
    let mut bodies: Vec<Body> = (0..400)
        .map(|i| body([i as f32 - 200., 6., 100.], 1.))
        .collect();
    bodies.extend((0..60).map(|i| body([i as f32 * 8. - 240., 30., 0.], 24.)));
    let sheet = Sheet::of(&bodies, &lens);
    assert_eq!(drawn(&sheet, 24.), 60, "a planet gave way to a crumb");
    assert_eq!(drawn(&sheet, 1.), MAX_BODIES - 60);
}

#[test]
fn a_bearing_points_at_the_planet_its_inlay_runs_to() {
    let sky = placed(&fixtures::day_busy());
    let bodies: Vec<Body> = sky
        .planets
        .iter()
        .map(|p| Body {
            inlay: Inlay::Quiet,
            laid: 1.,
            ..body([p.orbit * p.angle.cos(), 30., p.orbit * p.angle.sin()], p.r)
        })
        .chain([body([150., 6., 150.], 4.)])
        .collect();
    let sheet = Sheet::of(&bodies, &above());
    for p in &sky.planets {
        // Along the whole spiral from Nova out to the planet.
        for t in [0.3, 0.6, 0.9, 1.] {
            let rad = p.orbit * t;
            let a = p.angle + SWEEP * (rad / p.orbit).ln();
            let slot = sheet.inlay([rad * a.cos(), rad * a.sin()]);
            assert_ne!(slot, 255, "{} has no inlay", p.profile_id);
            let [x, _, z, _] = sheet.body(slot);
            assert!(
                near(x, p.orbit * p.angle.cos()) && near(z, p.orbit * p.angle.sin()),
                "{}: its inlay is another's at {t}",
                p.profile_id
            );
        }
    }
    // With nobody there the floor is bare.
    assert_eq!(Sheet::of(&[], &above()).inlay([200., 0.]), 255);
}

#[test]
fn a_light_reaches_every_tile_it_shines_on() {
    let lens = above();
    let lamp = Body {
        matter: Matter::Lamp,
        reach: 14.,
        spill: 1.,
        ..body([60., 6., 80.], 5.)
    };
    let sheet = Sheet::of(&[lamp], &lens);
    for i in 0..16 {
        let a = TAU * i as f32 / 16.;
        let floor = [60. + 60. * a.cos(), 0., 80. + 60. * a.sin()];
        let seen = lens.see(floor).expect("in view");
        assert_eq!(sheet.tile(seen.at), [0], "cut off at {a}");
    }
}

// ---- the names, and what takes a press ----

fn placed(map: &zlo_client::mission::MissionMap) -> Sky {
    let none = HashMap::new();
    sky::place(
        map,
        &Kept {
            seats: &none,
            slots: &none,
            dials: &none,
            back: &Default::default(),
            open: None,
        },
    )
}

fn look<'a>(focus: Option<&'a str>, size: [f32; 2]) -> Look<'a> {
    Look {
        size,
        stage: [24., 50., 24., 90.],
        focus,
        selected: None,
        hover: None,
        hidden: &|_| false,
        leaving: None,
        attends: None,
        thinking: false,
        ambient: false,
        light: false,
        ground: Color::BLACK,
        lines: [Color::WHITE; 3],
    }
}

/// A rig that stands still over `sky`.
fn standing(sky: &Sky, look: &Look) -> Rig {
    let mut rig = Rig::default();
    rig.wear(&sky.planets, |_| (0., 1., 0));
    for i in 0..4 {
        rig.still();
        rig.frame(sky, look, f64::from(i));
    }
    rig
}

fn sign_of(sky: &Sky, id: &NodeId) -> Sign {
    match id {
        NodeId::Profile(id) => sky.planet(id).map(|p| p.tally.sign()),
        NodeId::Project(id) => sky.moon(id).map(|(_, m)| m.sign),
        _ => None,
    }
    .unwrap_or_default()
}

/// The names of what asks that are read when `keep` says which may compete.
fn read(
    rig: &mut Rig,
    sky: &Sky,
    look: &Look,
    keep: impl Fn(&NodeId, Sign) -> bool,
) -> Vec<String> {
    let lens = rig.pose(sky, look).lens();
    for tag in rig.tags.values_mut() {
        tag.left = false;
        tag.spot = 0;
        tag.fade = Glide::default();
    }
    let mut set: Set = rig.set_out(look, &lens, 400., true);
    set.names.retain(|n| keep(&n.id, sign_of(sky, &n.id)));
    rig.name(look, set, 0., true);
    let mut out: Vec<String> = rig
        .tags
        .iter()
        .filter(|(id, tag)| tag.ink.get() > 0.05 && sign_of(sky, id) == Sign::Asks)
        .map(|(id, _)| id.key())
        .collect();
    out.sort();
    out
}

#[test]
fn what_asks_is_never_nameless_where_a_quieter_name_could_give_way() {
    let mut hidden = 0;
    for size in [[600., 500.], PAGE] {
        for map in [fixtures::crowd(), fixtures::day_busy(), crowded_asks()] {
            let sky = placed(&map);
            for focus in [None, Some(map.profiles[0].profile_id.as_str())] {
                let look = look(focus, size);
                let mut rig = standing(&sky, &look);
                for step in 0..24 {
                    // Up close it is the planet's ring that turns.
                    rig.circle(TAU / 24., 0., false);
                    rig.still();
                    rig.frame(&sky, &look, 10. + f64::from(step));
                    // The planet the person is at says where they are.
                    let here = focus.map(|id| NodeId::Profile(id.to_string()));
                    let alone = read(&mut rig, &sky, &look, |id, s| {
                        s == Sign::Asks || Some(id) == here.as_ref()
                    });
                    let among = read(&mut rig, &sky, &look, |_, _| true);
                    for name in &alone {
                        assert!(
                            among.contains(name),
                            "{name} gave way to a quieter name at {size:?}, step {step}"
                        );
                    }
                    let asking = sky.planets.iter().filter(|p| p.tally.asks > 0);
                    hidden += asking.count().saturating_sub(among.len());
                }
            }
        }
    }
    assert!(hidden > 0, "no view was crowded enough to test anything");
}

/// The room for a name was measured by all its letters, though what does
/// not fit is cut: a long one found room nowhere, and its planet had none.
#[test]
fn a_long_name_is_cut_and_never_left_out() {
    let long = "Neighbourhood Allotment and Orchard Restoration Committee";
    for size in [[760., 520.], PAGE] {
        for ix in 0..fixtures::day().profiles.len() {
            let look = look(None, size);
            let shown = |name: Option<&str>| {
                let mut map = fixtures::day();
                if let Some(name) = name {
                    map.profiles[ix].display_name = name.into();
                }
                let sky = placed(&map);
                let rig = standing(&sky, &look);
                let id = NodeId::Profile(map.profiles[ix].profile_id.clone());
                rig.tags[&id].ink.get() > 0.05
            };
            assert!(shown(Some(long)) || !shown(None), "{ix} at {size:?}");
        }
    }
}

/// "1 waits on you" lay across the ring under Nova and the line that ran to
/// it, and another name on its neighbour's ring, with free sand beside both.
#[test]
fn a_name_is_not_written_across_a_line_with_free_sand_beside_it() {
    let mut read = 0;
    for size in [PAGE, [1280., 800.], [1440., 900.]] {
        for map in [fixtures::day(), fixtures::day_busy()] {
            let sky = placed(&map);
            let mut look = look(None, size);
            look.stage[3] = 240.;
            let mut rig = standing(&sky, &look);
            let lens = rig.pose(&sky, &look).lens();
            let set = rig.set_out(&look, &lens, 400., true);
            for named in &set.names {
                let (Some(places), tag) = (named.places, &rig.tags[&named.id]) else {
                    continue;
                };
                if tag.ink.get() < 0.05 {
                    continue;
                }
                read += 1;
                let rect = places[tag.spot];
                let across = set.shades.iter().filter(|s| {
                    let x = s.at[0].clamp(rect[0], rect[2]);
                    let y = s.at[1].clamp(rect[1], rect[3]);
                    s.cost.is_some() && (s.at[0] - x).hypot(s.at[1] - y) < s.r
                });
                let across = across.count();
                assert!(across < 3, "{:?} lies on {across} at {size:?}", named.id);
            }
        }
    }
    assert!(read > 30, "{read} names were read");
}

/// Forty profiles, every third of which asks.
fn crowded_asks() -> zlo_client::mission::MissionMap {
    use zlo_client::mission::{MapProjectState, MapTaskState};
    let mut map = fixtures::empty();
    map.profiles = (0..40)
        .map(|i| {
            let state = if i % 3 == 0 {
                MapTaskState::NeedsYou
            } else {
                MapTaskState::Working
            };
            let task = fixtures::task(&format!("w{i}-t"), "A task", state);
            let open = MapProjectState::Open;
            let one = fixtures::project(&format!("w{i}-p"), "A project", open, vec![task]);
            fixtures::profile(&format!("w{i}"), &format!("Profile {i}"), 1, vec![one])
        })
        .collect();
    map
}

#[test]
fn nothing_that_has_stepped_back_takes_a_press() {
    let sky = placed(&fixtures::many());
    let look = look(Some("p00"), PAGE);
    let mut rig = standing(&sky, &look);
    let lens = rig.pose(&sky, &look).lens();
    let set = rig.set_out(&look, &lens, 400., true);
    let mut gone = 0;
    for id in rig.globes.keys() {
        let at = rig.globe_at(id).expect("placed").0;
        // One behind the camera is not set out at all.
        let Some(body) = set.bodies.iter().find(|b| b.pos == at) else {
            continue;
        };
        let tag = &rig.tags[&NodeId::Profile(id.clone())];
        let [x, y] = tag.disc.get();
        let reachable = [x, y] != [-400., -400.];
        if body.presence < 0.1 {
            gone += 1;
            assert!(!reachable, "{id} is unseen and takes a press at {x}, {y}");
        } else if body.presence > 0.5 {
            assert!(reachable, "{id} is seen and takes none");
        }
    }
    assert!(gone > 5, "most of the garden steps back up close");
}

#[test]
fn a_garden_let_go_hides_no_planet_behind_the_lantern() {
    let sky = placed(&fixtures::day());
    let look = look(None, PAGE);
    // How far the lantern's disc covers the middle of a planet behind it.
    let covered = |rig: &mut Rig| {
        let lens = rig.pose(&sky, &look).lens();
        let lamp = lens.see(rig.lantern().0).expect("in sight");
        let mut most = 0f32;
        for id in rig.globes.keys() {
            let seen = lens.see(rig.globe_at(id).expect("placed").0);
            let seen = seen.expect("in sight");
            if seen.depth > lamp.depth {
                let off = (seen.at[0] - lamp.at[0]).hypot(seen.at[1] - lamp.at[1]);
                most = most.max(LAMP_R * lamp.scale - off);
            }
        }
        most
    };
    let mut hidden = 0;
    for i in 0..48 {
        let mut rig = standing(&sky, &look);
        rig.circle(TAU / 48. * i as f32, 0., false);
        hidden += usize::from(covered(&mut rig) > 0.);
        rig.let_go();
        let mut clock = 10.;
        while rig.frame(&sky, &look, clock).moving {
            clock += 1. / 60.;
            assert!(clock < 20., "it never rests");
        }
        assert!(covered(&mut rig) <= 0., "a planet is hidden at turn {i}");
    }
    assert!(hidden > 0, "no turn hid one to begin with");
}

#[test]
fn a_garden_that_changes_all_day_keeps_no_tags_of_what_left() {
    let mut rig = Rig::default();
    for i in 0..50 {
        let sky = {
            let mut map = fixtures::empty();
            map.profiles = vec![fixtures::profile(&format!("p{i}"), "P", 0, Vec::new())];
            placed(&map)
        };
        rig.tagged([NodeId::Profile(format!("p{i}"))].into_iter());
        for _ in 0..120 {
            rig.frame(&sky, &look(None, PAGE), f64::from(i));
        }
    }
    assert!(
        rig.tags.len() <= 2,
        "{} tags for one planet",
        rig.tags.len()
    );
    assert_eq!(rig.globes.len(), 1);
}

#[test]
fn the_lanterns_place_is_where_the_shader_draws_it() {
    let sky = placed(&fixtures::day());
    let look = look(None, PAGE);
    let mut rig = standing(&sky, &look);
    let seen = rig.pose(&sky, &look).lens().see(LAMP).expect("in view");
    let [x, y] = rig.lamp.disc.get();
    let half = super::DISC / 2.;
    assert!((x + half - seen.at[0]).abs() < 0.5 && (y + half - seen.at[1]).abs() < 0.5);
    let k = rig.lamp.disc_k.get() * half;
    assert!((k - LAMP_R * seen.scale).abs() < 0.5);
}

/// What a frame costs apart from the window: every spring stepped and every
/// body set out, packed and named.
#[test]
#[ignore = "bench: run optimised with --ignored --nocapture"]
fn what_a_frame_costs() {
    for count in [8, 18, 60] {
        let sky = placed(&fixtures::many_of(count));
        for focus in [None, Some("p00")] {
            let mut look = look(focus, PAGE);
            look.ambient = true;
            let mut rig = Rig::default();
            rig.wear(&sky.planets, |_| (0., 1., 0));
            rig.still();
            rig.frame(&sky, &look, 0.);
            let mut each: Vec<f64> = (0..600)
                .map(|i| {
                    rig.circle(0.01, 0., false);
                    let from = std::time::Instant::now();
                    rig.frame(&sky, &look, f64::from(i + 1) / 120.);
                    from.elapsed().as_secs_f64() * 1e3
                })
                .collect();
            each.sort_by(f64::total_cmp);
            let bodies = {
                let lens = rig.pose(&sky, &look).lens();
                rig.set_out(&look, &lens, 400., true).bodies
            };
            let lens = rig.pose(&sky, &look).lens();
            let from = std::time::Instant::now();
            for _ in 0..200 {
                pack(&Pixels::new(), &bodies, &lens, PAGE, [0., 30., 0.]);
            }
            let packed = from.elapsed().as_secs_f64() * 1e3 / 200.;
            eprintln!(
                "COST {count} profiles, {}: {} bodies, rig and pack p50 {:.3} ms p99 {:.3} ms, \
                 of it pack {packed:.3} ms",
                focus.map_or("overview", |_| "entered"),
                bodies.len(),
                each[300],
                each[594],
            );
        }
    }
}

#[test]
fn an_empty_garden_has_nowhere_to_go_in_to() {
    let sky = placed(&zlo_client::mission::MissionMap::default());
    let look = look(None, PAGE);
    let mut rig = standing(&sky, &look);
    for i in 0..20 {
        rig.pull(0.1, None, f64::from(i) / 60.);
    }
    assert_eq!(rig.depth.x, 0.);
    assert_eq!(rig.released(1., true).unwrap_or(0), 0);
}
