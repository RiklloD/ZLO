//! One number on its way somewhere: a critically damped spring stepped by
//! hand, exact for any step, so a dropped frame never changes where it goes.

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Glide {
    pub x: f32,
    pub v: f32,
    pub to: f32,
}

impl Glide {
    pub fn at(x: f32) -> Self {
        Self { x, v: 0., to: x }
    }

    pub fn snap(&mut self) {
        self.x = self.to;
        self.v = 0.;
    }

    /// Step `dt` seconds of a spring that covers most of its way in `time`.
    /// `rest` is the distance nobody can see. Returns whether it still moves.
    pub fn step(&mut self, dt: f32, time: f32, rest: f32) -> bool {
        let w = 4.6 / time.max(1e-3);
        let c = self.x - self.to;
        if c.abs() < rest && self.v.abs() < rest * w {
            let moved = self.x != self.to;
            self.snap();
            return moved;
        }
        let j = self.v + w * c;
        let e = (-w * dt).exp();
        self.x = self.to + (c + j * dt) * e;
        self.v = (self.v - w * j * dt) * e;
        true
    }

    /// Aim at angle `to` the short way round. Aimed there already, it stays
    /// as it is: worked out again from where it stands, the aim differs in
    /// its last digit every time, and a garden at rest would never rest.
    pub fn turn_to(&mut self, to: f32) {
        use std::f32::consts::{PI, TAU};
        let aim = self.x + (to - self.x + PI).rem_euclid(TAU) - PI;
        if (aim - self.to).abs() > 1e-5 {
            self.to = aim;
        }
    }
}

pub fn mix(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

pub fn mix3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    std::array::from_fn(|i| mix(a[i], b[i], t))
}

pub fn ease(lo: f32, hi: f32, x: f32) -> f32 {
    let t = ((x - lo) / (hi - lo)).clamp(0., 1.);
    t * t * (3. - 2. * t)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_glide_arrives_without_passing_its_mark() {
        let mut g = Glide::at(0.);
        g.to = 10.;
        let mut frames = 0;
        while g.step(1. / 120., 0.4, 0.001) {
            assert!(g.x <= 10.001, "it passed its mark: {}", g.x);
            frames += 1;
            assert!(frames < 400, "it never rests");
        }
        assert_eq!(g.x, 10.);
    }

    #[test]
    fn one_long_step_lands_where_many_short_ones_do() {
        let (mut a, mut b) = (Glide::at(0.), Glide::at(0.));
        a.to = 5.;
        b.to = 5.;
        for _ in 0..12 {
            a.step(0.01, 0.5, 0.);
        }
        b.step(0.12, 0.5, 0.);
        assert!((a.x - b.x).abs() < 0.001);
    }

    #[test]
    fn an_angle_takes_the_short_way() {
        let mut g = Glide::at(6.2);
        g.turn_to(0.1);
        assert!((g.to - 6.2).abs() < 0.3);
    }

    #[test]
    fn an_angle_aimed_at_over_and_over_comes_to_rest() {
        for i in 0..200 {
            let to = i as f32 * 0.0317;
            let mut g = Glide::at(1.9);
            for _ in 0..400 {
                g.turn_to(to);
                g.step(1. / 60., 0.7, 0.0004);
            }
            g.turn_to(to);
            assert!(!g.step(1. / 60., 0.7, 0.0004), "{to} still moves");
        }
    }
}
