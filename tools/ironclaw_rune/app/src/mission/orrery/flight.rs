//! One frame of the garden: step every spring and stand the camera. What is
//! then drawn is `cast.rs`'s, and which names are read `labels.rs`'s.

use std::f32::consts::{FRAC_PI_2, TAU};

use super::super::model::NodeId;
use super::super::sky::{Planet, Sign, Sky};
use super::glide::{Glide, ease, mix, mix3};
use super::lens::{Lens, Pose, V3};
use super::rig::*;

impl Rig {
    /// Step to `clock` (seconds) and write the frame.
    pub fn frame(&mut self, sky: &Sky, look: &Look, clock: f64) -> Stepped {
        let dt = match self.clock {
            // The first frame after a rest is one frame long.
            Some(last) if clock > last && clock - last < 0.1 => (clock - last) as f32,
            _ => 1. / 120.,
        };
        self.clock = Some(clock);
        let snap = std::mem::take(&mut self.snap);
        if !std::mem::replace(&mut self.woken, true) {
            self.wake = Glide::default();
            self.wake.to = 1.;
        }
        let mut moving = self.pulled.is_some();
        moving |= self.wake.step(dt, WAKE, 0.002);
        let hushed = self.hushed();
        if let Some(dawn) = &mut self.dawn {
            moving |= dawn.step(dt, !sky.planets.is_empty());
            if dawn.over() {
                self.dawn = None;
            }
        }
        moving |= self.follow(sky, look, dt, snap);
        moving |= self.populate(sky, look, dt, snap);

        let pose = self.pose(sky, look);
        let lens = pose.lens();
        self.front = self.foremost(sky, look, &lens);
        let set = self.set_out(look, &lens, sky.garden.max(300.), snap);
        self.write(sky, look, &lens, &set.bodies);
        self.tie(look, &set.links);
        let (fading, rebuild) = self.name(look, set, dt, snap);
        Stepped {
            moving: moving | fading,
            // Nova may speak now.
            rebuild: rebuild | (hushed && !self.hushed()),
        }
    }

    /// The camera's own springs.
    fn follow(&mut self, sky: &Sky, look: &Look, dt: f32, snap: bool) -> bool {
        // Which planet the camera is at, or on its way to.
        if let Some(id) = look.focus
            && self.entered.as_deref() != Some(id)
        {
            self.meet_anchor = self.depth.x < 0.06;
            self.entered = Some(id.to_string());
            self.ring = Glide::default();
        }
        if self.pulled.is_none() {
            self.depth.to = match (look.focus, look.selected) {
                (None, _) => 0.,
                (Some(_), Some(NodeId::Project(_) | NodeId::Task(_))) => 2.,
                _ => 1.,
            };
        }
        // The open moon.
        let chosen = match look.selected {
            Some(NodeId::Project(id)) => Some(id.clone()),
            Some(NodeId::Task(id)) => sky.pebble(id).map(|(_, m, _)| m.project_id.clone()),
            _ => None,
        };
        let meet_aim = chosen.is_some() && self.depth.x < 1.05;
        if chosen.is_some() {
            self.chosen = chosen;
        }
        for (g, to) in self.stage.iter_mut().zip(look.stage) {
            g.to = to;
        }
        let entered = self.entered.as_deref().and_then(|id| sky.planet(id));
        let close = entered.map(|p| self.closeness(p, look));
        if let Some(p) = entered {
            let globe = self.globes.get(&p.profile_id);
            let angle = globe.map_or(p.angle, |g| g.angle.x);
            let orbit = globe.map_or(p.orbit, |g| g.orbit.x);
            let at = [orbit * angle.cos(), lift(p.r), orbit * angle.sin(), p.r];
            for (g, to) in self.anchor.iter_mut().zip(at) {
                g.to = to;
            }
            self.heading.turn_to(FRAC_PI_2 - angle + SHOULDER);
            for (g, to) in self.close.iter_mut().zip(close.unwrap_or([2., 0.47])) {
                g.to = to;
            }
            if std::mem::take(&mut self.meet_anchor) {
                self.anchor.iter_mut().for_each(Glide::snap);
                self.close.iter_mut().for_each(Glide::snap);
                self.heading.x = self.yaw.x;
                self.heading.turn_to(self.heading.to);
                self.heading.snap();
            }
        }
        // What asks for eyes while nobody moves the camera gets Nova's.
        let attends = look.attends.and_then(|id| sky.planet(id));
        let pointed = matches!(look.hover, Some(NodeId::Profile(_)));
        self.beam.to = match (attends, pointed) {
            (None, _) => 0.,
            (_, false) => 1.,
            // Pointed at, the light pours along its inlay.
            (_, true) => 2.6,
        };
        if let Some(p) = attends {
            if self.beam.x < 0.05 {
                self.beam_at = Glide::at(p.angle);
            }
            self.beam_at.turn_to(p.angle);
        }
        self.ripple.to = if look.thinking { 1. } else { 0. };

        let mut moving = false;
        if let Some(since) = self.loose {
            // A scroll says nothing when it ends: it ended if it rested.
            let rested = since + dt > LET_GO as f32;
            self.loose = (!rested).then_some(since + dt);
            if rested {
                self.yaw.to = self.unhidden(self.yaw.to);
            }
            moving = true;
        }
        let mut step = |g: &mut Glide, time: f32, rest: f32| {
            if snap {
                g.snap();
            }
            moving |= g.step(dt, time, rest);
        };
        if self.pulled.is_none() {
            step(&mut self.depth, FLIGHT, 0.0005);
        }
        step(&mut self.yaw, TURN, 0.0004);
        step(&mut self.heading, TURN, 0.0004);
        step(&mut self.ring, TURN, 0.0005);
        step(&mut self.tilt, SETTLE, 0.0004);
        for g in &mut self.sway {
            step(g, 0.9, 0.0003);
        }
        for g in &mut self.stage {
            step(g, 0.42, 0.2);
        }
        for g in &mut self.anchor {
            step(g, FLIGHT, 0.05);
        }
        for g in &mut self.aim {
            step(g, FLIGHT, 0.05);
        }
        for g in &mut self.close {
            step(g, FLIGHT, 0.001);
        }
        step(&mut self.swing, FLIGHT, 0.0005);
        step(&mut self.beam, SETTLE, 0.004);
        step(&mut self.beam_at, TURN, 0.002);
        step(&mut self.ripple, 0.6, 0.004);
        if meet_aim {
            self.meet_aim = true;
        }
        step(&mut self.flare, 0.5, 0.004);
        if self.ripple.x > 0.004 {
            self.phase += dt * 5.2;
            moving = true;
        }
        for spark in &mut self.sparks {
            spark.t += dt / if spark.back { 1.3 } else { 0.85 };
        }
        let (landed, flying) = std::mem::take(&mut self.sparks)
            .into_iter()
            .partition(|s| s.t >= 1. || snap);
        self.sparks = flying;
        let landed: Vec<Spark> = landed;
        for spark in landed {
            if spark.back {
                // Its spring was stepped already: it asks for its own frame.
                self.flare.v = 5.;
                moving = true;
            } else {
                self.hit(&spark.planet);
            }
        }
        moving | !self.sparks.is_empty()
    }

    /// The turn nearest `yaw` that leaves no planet behind the lantern, or
    /// hides the least of one.
    fn unhidden(&self, yaw: f32) -> f32 {
        let hidden = |yaw: f32| {
            self.globes
                .values()
                .filter(|g| g.show.to > 0.)
                .map(|g| {
                    let (sin, cos) = (yaw + g.angle.to).sin_cos();
                    if sin > -0.2 {
                        return 0.;
                    }
                    (LAMP_R * 1.3 + g.r.to + 6. - (g.orbit.to * cos).abs()).max(0.)
                })
                .fold(0., f32::max)
        };
        let mut best = (hidden(yaw), yaw);
        for step in 1..=40 {
            for side in [1., -1.] {
                if best.0 <= 0. {
                    return best.1;
                }
                let at = yaw + side * step as f32 * 0.015;
                let much = hidden(at);
                if much < best.0 - 0.5 {
                    best = (much, at);
                }
            }
        }
        best.1
    }

    /// The bodies' springs: who is here, where each belongs, how much of it
    /// shows.
    fn populate(&mut self, sky: &Sky, look: &Look, dt: f32, snap: bool) -> bool {
        let mut moving = false;
        let mut step = |g: &mut Glide, time: f32, rest: f32| {
            if snap {
                g.snap();
            }
            moving |= g.step(dt, time, rest);
        };
        // On a small stage the planets are drawn larger for their garden.
        let free = [
            look.size[0] - look.stage[0] - look.stage[2],
            look.size[1] - look.stage[1] - look.stage[3],
        ];
        let garden = sky.garden.max(200.);
        let tight = (free[0] / garden / 2.2).min(free[1] / garden / 1.25);
        let swell = mix(1., 1.45, ease(0.85, 0.45, tight));
        for (id, globe) in &mut self.globes {
            if sky.planet(id).is_none() {
                globe.show.to = 0.;
            }
        }
        for p in &sky.planets {
            let globe = self
                .globes
                .entry(p.profile_id.clone())
                .or_insert_with(|| Globe {
                    angle: Glide::at(p.angle),
                    orbit: Glide {
                        x: p.orbit + 90.,
                        v: 0.,
                        to: p.orbit,
                    },
                    r: Glide::at(p.r),
                    show: Glide::default(),
                    stays: Glide::at(1.),
                    seen: 0.,
                    open: Glide::default(),
                    hit: Glide::default(),
                    held: Glide::default(),
                });
            globe.angle.turn_to(p.angle);
            globe.orbit.to = p.orbit;
            globe.r.to = p.r * mix(swell, 1., self.depth.x.clamp(0., 1.));
            globe.show.to = if (look.hidden)(p) { 0. } else { 1. };
            globe.held.to = match look.hover {
                Some(NodeId::Profile(id)) if *id == p.profile_id => 1.,
                _ => 0.,
            };
            globe.open.to = if self.entered.as_deref() == Some(p.profile_id.as_str()) {
                self.depth.x.clamp(0., 1.)
            } else {
                0.
            };
        }
        for globe in self.globes.values_mut() {
            step(&mut globe.angle, 0.9, 0.0005);
            step(&mut globe.orbit, 0.9, 0.05);
            step(&mut globe.r, SETTLE, 0.02);
            step(&mut globe.show, SETTLE, 0.003);
            step(&mut globe.stays, 0.4, 0.003);
            step(&mut globe.open, 0.16, 0.001);
            step(&mut globe.hit, 0.45, 0.003);
            step(&mut globe.held, HOLD, 0.003);
        }
        self.globes
            .retain(|id, g| g.show.x > 0.003 || sky.planet(id).is_some());

        for moon in self.moons.values_mut() {
            moon.show.to = 0.;
        }
        let mut busy = false;
        for p in &sky.planets {
            // Only up close are a moon's pebbles set out: the rest of a large
            // garden's thousands need not be copied every frame.
            let near = self.entered.as_deref() == Some(p.profile_id.as_str())
                || self
                    .globes
                    .get(&p.profile_id)
                    .is_some_and(|g| g.open.x > 0.);
            for m in &p.moons {
                busy |= m.sign == Sign::Working;
                let sat = self
                    .moons
                    .entry(m.project_id.clone())
                    .or_insert_with(|| Satellite {
                        home: p.profile_id.clone(),
                        angle: Glide::at(m.angle),
                        ring: Glide::at(f32::from(m.ring)),
                        show: Glide::default(),
                        lit: Glide::default(),
                        chosen: Glide::default(),
                        held: Glide::default(),
                        sign: m.sign,
                        parked: m.parked,
                        away: m.away,
                        letters: m.letters,
                        pebbles: Vec::new(),
                    });
                sat.home.clone_from(&p.profile_id);
                sat.angle.turn_to(m.angle);
                sat.ring.to = f32::from(m.ring);
                // Settled, it goes home; just asked for, it waits for the
                // words to land.
                let waits = sat.show.x < 0.01
                    && self
                        .sparks
                        .iter()
                        .any(|x| !x.back && x.planet == p.profile_id);
                let leaves = look.leaving == Some(m.project_id.as_str());
                sat.show.to = if waits || leaves { 0. } else { 1. };
                sat.lit.to = if matches!(m.sign, Sign::Asks | Sign::Broken) {
                    1.
                } else {
                    0.
                };
                sat.held.to = match look.hover {
                    Some(NodeId::Project(id)) if *id == m.project_id => 1.,
                    _ => 0.,
                };
                sat.sign = m.sign;
                sat.parked = m.parked;
                sat.away = m.away;
                sat.letters = m.letters;
                if near {
                    sat.pebbles.clone_from(&m.pebbles);
                }
                sat.chosen.to = if self.chosen.as_deref() == Some(m.project_id.as_str()) {
                    (self.depth.x - 1.).clamp(0., 1.)
                } else {
                    0.
                };
            }
        }
        for sat in self.moons.values_mut() {
            step(&mut sat.angle, 0.8, 0.001);
            step(&mut sat.ring, 0.8, 0.002);
            step(&mut sat.show, 0.55, 0.003);
            step(&mut sat.lit, SETTLE, 0.004);
            step(&mut sat.chosen, 0.16, 0.001);
            step(&mut sat.held, HOLD, 0.003);
        }
        self.moons.retain(|_, m| m.show.x > 0.003 || m.show.to > 0.);
        if busy && look.ambient {
            self.drift = (self.drift + dt * 0.3).fract();
            self.flow = (self.flow + dt * 0.32).fract();
            self.spin = (self.spin + dt * 0.012).fract();
            moving = true;
        }
        moving
    }

    /// How near the camera goes to a planet, in page points per unit, and
    /// how far it tips over it: its moons fill the stage and their names
    /// have room beside them. The more there are, the more from above.
    fn closeness(&self, planet: &Planet, look: &Look) -> [f32; 2] {
        let free = [
            look.size[0] - look.stage[0] - look.stage[2],
            look.size[1] - look.stage[1] - look.stage[3],
        ];
        let count = planet.moons.len() as f32;
        let pitch = mix(0.47, 0.80, ease(6., 14., count));
        let mut k: f32 = 3.7;
        let mut reach = planet.r * 1.7;
        for m in &planet.moons {
            let ring = ring_at(planet.r, f32::from(m.ring), 1.);
            reach = reach.max(ring);
            let out = (ring * m.angle.sin().abs() + 14.).max(1.);
            // A short name still has a line under it that wants to be read.
            let name = m.letters.clamp(24, 32) as f32 * 7. + 14.;
            k = k.min((free[0] / 2. - name) / out);
        }
        let tall = (free[1] / 2. - 26.) / (reach * pitch.sin() * 1.16 + 14.);
        [
            k.max(free[0] * 0.2 / reach).min(tall).clamp(1.1, 3.7),
            pitch,
        ]
    }

    /// The camera between the three places it rests at.
    pub(super) fn pose(&mut self, sky: &Sky, look: &Look) -> Pose {
        let [l, t, r, b] = std::array::from_fn(|i| self.stage[i].x);
        let free = [
            (look.size[0] - l - r).max(200.),
            (look.size[1] - t - b).max(160.),
        ];
        let mid = [l + free[0] / 2., t + free[1] / 2.];
        let depth = self.depth.x;

        // The garden: tipped so that it fills the stage's own shape.
        let lean = (free[1] / free[0] * 0.98).clamp(0.40, 0.80).asin();
        let tilt = |base: f32| (base + self.tilt.x + self.sway[1].x).clamp(TILT[0], TILT[1]);
        let pitch = tilt(lean);
        let (distance, center) = fit(sky.garden.max(200.), pitch, free, mid);
        let garden = Pose {
            target: [0., 0., 0.],
            yaw: self.yaw.x + self.sway[0].x,
            pitch,
            // Waking, the garden comes the last of its way to the person.
            distance: distance
                * (1. - depth.min(0.) * 0.5)
                * mix(1.09, 1., self.wake.x)
                * (1. + 0.13 * self.dawn.map_or(0., |d| d.off())),
            focal: FOCAL,
            center,
        };
        if depth <= 0. {
            return garden;
        }

        // A planet: its moons fill the stage, their names beside them.
        let anchor: [f32; 4] = std::array::from_fn(|i| self.anchor[i].x);
        let (k, near_pitch) = (self.close[0].x, tilt(self.close[1].x));
        // Hopping from planet to planet the camera rises and comes down.
        let away =
            (self.anchor[0].to - self.anchor[0].x).hypot(self.anchor[2].to - self.anchor[2].x);
        let rise = 1. + (away / 300.).min(1.3) * (1. - (depth - 1.).abs()).max(0.);
        let entered = Pose {
            target: [anchor[0], anchor[1], anchor[2]],
            yaw: self.heading.x + self.sway[0].x * 2.,
            pitch: near_pitch,
            distance: FOCAL / k * rise,
            focal: FOCAL,
            center: [mid[0], mid[1] - 6.],
        };
        if depth <= 1. {
            return between(&garden, &entered, ease_in(depth.clamp(0., 1.)));
        }

        // A moon: its pebbles come out round it.
        let k2 = ((free[0] / 2. - 120.) / super::cast::PEBBLES_OUT).clamp(k * 1.1, 5.6);
        let chosen = self.chosen.clone().and_then(|id| {
            let home = &self.moons.get(&id)?.home;
            Some((self.moon_at(&id)?, self.globe_at(home)?.1))
        });
        if let Some((at, globe)) = chosen {
            for (g, to) in self.aim.iter_mut().zip(at) {
                g.to = to;
            }
            // It is seen from where its planet is beside it, a little behind,
            // and as much further behind as a narrow stage needs to hold it.
            let (ax, az) = (at[0] - anchor[0], at[2] - anchor[2]);
            let edge = |behind: f32| {
                let back = ax.hypot(az) * behind.sin() * near_pitch.cos();
                (ax.hypot(az) * behind.cos() + globe) * FOCAL / (FOCAL / k2 + back)
            };
            let mut behind = BEHIND;
            while behind < BEHIND_MOST && edge(behind) > free[0] / 2. - 14. {
                behind += 0.02;
            }
            let bears = az.atan2(ax) + self.heading.x;
            let turn = |to: f32| (to - bears + TAU / 2.).rem_euclid(TAU) - TAU / 2.;
            let (left, right) = (turn(TAU / 2. - behind), turn(behind));
            self.swing.to = if left.abs() <= right.abs() {
                left
            } else {
                right
            };
            if std::mem::take(&mut self.meet_aim) {
                self.aim.iter_mut().for_each(Glide::snap);
                self.swing.snap();
            }
        }
        let close = Pose {
            target: std::array::from_fn(|i| self.aim[i].x),
            yaw: entered.yaw + self.swing.x,
            pitch: near_pitch,
            distance: FOCAL / k2,
            focal: FOCAL,
            center: mid,
        };
        between(&entered, &close, (depth - 1.).clamp(0., 1.2))
    }

    /// Where a globe is now.
    pub(super) fn globe_at(&self, id: &str) -> Option<(V3, f32)> {
        let g = self.globes.get(id)?;
        let held = g.held.x * (1. - g.open.x.clamp(0., 1.));
        let r = g.r.x * (1. + g.hit.x * 0.12 + held * 0.05);
        Some((
            [
                g.orbit.x * g.angle.x.cos(),
                lift(g.r.x) + held * 9.,
                g.orbit.x * g.angle.x.sin(),
            ],
            r,
        ))
    }

    /// The bearing that faces the person.
    pub(super) fn faces(&self) -> f32 {
        let turn = (self.heading.x - self.yaw.x + TAU / 2.).rem_euclid(TAU) - TAU / 2.;
        FRAC_PI_2 - self.yaw.x - turn * ease_in(self.depth.x.clamp(0., 1.))
    }

    /// Whether the camera is on its way somewhere, by more than its last
    /// hair.
    pub fn flying(&self) -> bool {
        let far = |g: &Glide, by: f32| (g.to - g.x).abs() > by;
        let turns = [&self.depth, &self.yaw, &self.heading, &self.swing];
        self.pulled.is_some()
            || self.loose.is_some()
            || turns.into_iter().any(|g| far(g, 0.02))
            || self.anchor.iter().chain(&self.aim).any(|g| far(g, 2.))
    }

    /// Which side of what it goes round something at `angle` on its ring
    /// (0 right in front) comes to rest on: under 0 on the left. A name
    /// takes this side from the first frame of a flight. Were it to follow
    /// its body there, every name that crossed over would build the view.
    pub(super) fn rests_beside(&self, angle: f32) -> f32 {
        let swing = if self.depth.to > 1. {
            self.swing.to
        } else {
            0.
        };
        -(angle + swing).sin()
    }

    /// How wide the name of a moon may be that is `r` large, on a ring `ring`
    /// out at `angle`, once the camera rests at its planet: what is left
    /// between it and the stage's edge.
    pub(super) fn room_beside(&self, look: &Look, r: f32, ring: f32, angle: f32) -> f32 {
        let half = (look.size[0] - look.stage[0] - look.stage[2]) / 2.;
        let near = angle.cos() * ring * self.close[1].to.cos();
        let scale = FOCAL / (FOCAL / self.close[0].to.max(0.1) - near).max(1.);
        let free = half - (angle.sin().abs() * ring + r) * scale - 9.;
        // In steps: a hand that turns the ring builds the names seldom.
        ((free / 12.).floor() * 12.).clamp(96., NAME_W)
    }

    /// Where a moon is now: close round its planet at the overview, out on
    /// its ring at the planet's own height once that is entered.
    pub(super) fn moon_at(&self, id: &str) -> Option<V3> {
        let sat = self.moons.get(id)?;
        let globe = self.globes.get(&sat.home)?;
        let (at, _) = self.globe_at(&sat.home)?;
        let open = globe.open.x;
        // Leaving, it is drawn into its planet; arriving, it comes out of it.
        let out = ring_at(globe.r.x, sat.ring.x, open) * mix(0.1, 1., sat.show.x);
        // The ring stands to the person, 0 right in front: nothing ever
        // comes before the planet's name.
        let a = self.faces() + sat.angle.x + self.ring.x * open;
        Some([
            at[0] + out * a.cos(),
            mix(7., at[1], open),
            at[2] + out * a.sin(),
        ])
    }

    /// The visible planet nearest the person.
    fn foremost(&self, sky: &Sky, look: &Look, lens: &Lens) -> Option<String> {
        sky.planets
            .iter()
            .filter(|p| !(look.hidden)(p))
            .filter_map(|p| {
                let seen = lens.see(self.globe_at(&p.profile_id)?.0)?;
                let off = (seen.at[0] - look.size[0] / 2.).abs() / look.size[0].max(1.);
                Some((p, seen.scale - off * 0.9))
            })
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(p, _)| p.profile_id.clone())
    }

    /// The lantern's middle and radius.
    pub(super) fn lantern(&self) -> (V3, f32) {
        ([0., LAMP_Y, 0.], LAMP_R)
    }
}

/// How high over the floor a planet's middle is.
fn lift(r: f32) -> f32 {
    r + 7.
}

/// The radius of a planet's ring `ring` (0 inner, 1 outer): close in until
/// it is entered (`open`).
pub(super) fn ring_at(r: f32, ring: f32, open: f32) -> f32 {
    mix(r * 1.5 + 7. + ring * 6., r + 56. + ring * 46., open)
}

/// A pull starts slowly and never stops dead: the same curve both ways.
fn ease_in(t: f32) -> f32 {
    t * t * (3. - 2. * t) * 0.35 + t * 0.65
}

/// The camera `t` of the way from `a` to `b`: the distance shrinks by equal
/// factors and the target follows it, so what it flies to stays on one
/// straight line across the page and grows evenly.
fn between(a: &Pose, b: &Pose, t: f32) -> Pose {
    let distance = a.distance * (b.distance / a.distance).powf(t);
    let s = if (a.distance - b.distance).abs() > 1. {
        ((a.distance - distance) / (a.distance - b.distance)).clamp(-0.5, 1.5)
    } else {
        t
    };
    let turn = (b.yaw - a.yaw + TAU / 2.).rem_euclid(TAU) - TAU / 2.;
    Pose {
        target: mix3(a.target, b.target, s),
        yaw: a.yaw + turn * t,
        pitch: mix(a.pitch, b.pitch, t),
        distance,
        focal: a.focal,
        center: [
            mix(a.center[0], b.center[0], t),
            mix(a.center[1], b.center[1], t),
        ],
    }
}

/// How far back the camera stands to have the whole garden (and the names
/// under its nearest planets) inside `free`, and where its middle lands.
fn fit(garden: f32, pitch: f32, free: [f32; 2], mid: [f32; 2]) -> (f32, [f32; 2]) {
    // The garden is round, so its reach on the page has no bearing in it.
    let reach = |distance: f32| {
        let lens = Pose {
            target: [0.; 3],
            yaw: 0.,
            pitch,
            distance,
            focal: FOCAL,
            center: [0., 0.],
        }
        .lens();
        let mut b = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
        for i in 0..32 {
            let a = TAU * i as f32 / 32.;
            if let Some(s) = lens.see([garden * a.cos(), 26., garden * a.sin()]) {
                let r = 30. * s.scale;
                b = [
                    b[0].min(s.at[0] - r.max(46.)),
                    b[1].min(s.at[1] - r),
                    b[2].max(s.at[0] + r.max(46.)),
                    b[3].max(s.at[1] + r + 44.),
                ];
            }
        }
        b
    };
    let (mut near, mut far) = (garden * 1.7, garden * 14.);
    for _ in 0..16 {
        let d = (near + far) / 2.;
        let b = reach(d);
        if b[2] - b[0] <= free[0] && b[3] - b[1] <= free[1] {
            far = d;
        } else {
            near = d;
        }
    }
    let b = reach(far);
    (
        far,
        [mid[0] - (b[0] + b[2]) / 2., mid[1] - (b[1] + b[3]) / 2.],
    )
}
