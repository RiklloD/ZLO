//! The opening, once at launch: Nova's lantern is lit in the dark, and when
//! there is a garden its light goes out over the sand. Each planet is there
//! as the light gets to it. Everything is worked out from two clocks, so a
//! slow start only leaves the lantern burning alone a little longer.

use std::f32::consts::TAU;

use super::glide::{ease, mix};

/// The lantern has caught before its light goes anywhere.
const CAUGHT: f32 = 0.6;
/// It burns steadily, and with no garden yet nothing moves.
const STEADY: f32 = 1.;
/// From under the lantern to past the last planet.
const TRAVEL: f32 = 1.6;
/// A planet the light has reached takes this long to stand there.
const COMES: f32 = 0.6;
/// The planets of one orbit come round, not all at once.
const ROUND: f32 = 0.3;
/// The pool under a lantern that burns alone.
const POOL: f32 = 170.;
/// A flame catching: it flares, all but goes out, and holds.
const FLAME: [(f32, f32); 7] = [
    (0., 0.),
    (0.06, 0.5),
    (0.13, 0.16),
    (0.21, 0.66),
    (0.29, 0.44),
    (0.5, 0.92),
    (STEADY, 1.),
];

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Dawn {
    /// Seconds since the lantern was lit, and since its light set out.
    lit: f32,
    out: Option<f32>,
}

impl Dawn {
    /// Step it by `dt`. Returns whether it still moves.
    pub(super) fn step(&mut self, dt: f32, garden: bool) -> bool {
        self.lit += dt;
        match &mut self.out {
            Some(out) => *out += dt,
            None if garden && self.lit >= CAUGHT => self.out = Some(0.),
            None => {}
        }
        self.out.is_some() || garden || self.lit < STEADY
    }

    /// Without the way there: the lantern burns, and a garden stands.
    pub(super) fn hurry(&mut self) {
        self.lit = self.lit.max(STEADY);
        if self.out.is_some() {
            self.out = Some(f32::MAX);
        }
    }

    pub(super) fn over(&self) -> bool {
        self.out.is_some_and(|t| t > TRAVEL + ROUND + COMES + 0.2)
    }

    /// Nova has nothing to say before most of it stands.
    pub(super) fn hushed(&self) -> bool {
        self.out.is_none_or(|t| t < TRAVEL * 0.8)
    }

    /// How strongly the lantern burns.
    pub(super) fn power(&self) -> f32 {
        let at = FLAME.windows(2).find(|w| self.lit < w[1].0);
        at.map_or(1., |w| mix(w[0].1, w[1].1, ease(w[0].0, w[1].0, self.lit)))
    }

    /// How far the camera still has to come, 1 to 0.
    pub(super) fn off(&self) -> f32 {
        1. - ease(0., TRAVEL + COMES, self.out.unwrap_or(0.))
    }

    /// How far from under the lantern its light has got, in a garden that
    /// goes out to `garden`.
    pub(super) fn front(&self, garden: f32) -> f32 {
        let pool = POOL * ease(0., CAUGHT, self.lit);
        let share = (self.out.unwrap_or(0.) / TRAVEL).max(0.);
        mix(pool, garden * 2.2, share.powf(EASE_OUT))
    }

    /// How much of a planet `orbit` out is there, and its size against its
    /// own: it swells a little past it and settles.
    pub(super) fn came(&self, orbit: f32, bearing: f32, garden: f32) -> (f32, f32) {
        let Some(out) = self.out else {
            return (0., 0.);
        };
        let share = ((orbit - POOL) / (garden * 2.2 - POOL)).clamp(0., 1.);
        let met = TRAVEL * share.powf(1. / EASE_OUT) + ROUND * (bearing / TAU).rem_euclid(1.);
        let t = out - met;
        if t <= 0. {
            return (0., 0.);
        }
        let swell = 1. - (-7.5 * t).exp() * ((7. * t).cos() + 0.7 * (7. * t).sin());
        (ease(0., COMES * 0.6, t), swell)
    }
}

/// The light starts slowly and goes faster the farther it gets.
const EASE_OUT: f32 = 1.3;

#[cfg(test)]
mod tests {
    use super::*;

    const GARDEN: f32 = 420.;

    fn after(seconds: f32, garden: bool) -> Dawn {
        let mut d = Dawn::default();
        for _ in 0..(seconds * 120.) as usize {
            d.step(1. / 120., garden);
        }
        d
    }

    #[test]
    fn the_lantern_burns_alone_until_there_is_a_garden_and_costs_no_frames() {
        let mut d = after(1.2, false);
        assert_eq!(d.power(), 1.);
        assert!(!d.step(1. / 120., false), "nothing moves while it waits");
        assert!(d.hushed() && !d.over());
        assert_eq!(d.came(120., 0., GARDEN), (0., 0.));
        assert!(d.step(1. / 120., true), "a garden came: it goes on");
    }

    #[test]
    fn the_light_reaches_the_near_planets_first_and_all_of_them() {
        let near_first = after(CAUGHT + 0.75, true);
        let (near, far) = (
            near_first.came(200., 0., GARDEN).0,
            near_first.came(GARDEN, 0., GARDEN).0,
        );
        assert!(near > far, "{near} {far}");
        let d = after(4., true);
        assert!(d.over() && !d.hushed());
        for bearing in 0..8 {
            let (there, size) = d.came(GARDEN * 1.1, bearing as f32, GARDEN);
            assert_eq!(there, 1.);
            assert!((size - 1.).abs() < 0.02, "{size}");
        }
        assert!(d.front(GARDEN) > GARDEN * 2.);
        assert_eq!(d.off(), 0.);
    }
}
