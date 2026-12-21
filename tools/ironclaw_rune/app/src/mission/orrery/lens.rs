//! The camera of the orrery: one perspective lens over the garden's floor.
//!
//! World space: `y` is up, the floor is `y = 0`, Nova's lantern stands over
//! the origin. One world unit is one point at the lens's own distance. The
//! shader and the labels read the same lens, so a name never drifts off the
//! body it belongs to.

pub type V3 = [f32; 3];

pub fn dot(a: V3, b: V3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

pub fn sub(a: V3, b: V3) -> V3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

/// Where the lens stands and what it looks at.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pose {
    /// The world point the view turns about.
    pub target: V3,
    /// Around the garden, and down onto it, in radians.
    pub yaw: f32,
    pub pitch: f32,
    /// From the target to the eye.
    pub distance: f32,
    /// Points per unit at distance one: a long lens flattens, a short one
    /// exaggerates depth.
    pub focal: f32,
    /// Where on the page the target lands, in points.
    pub center: [f32; 2],
}

/// A pose with its axes worked out.
#[derive(Clone, Copy, Debug)]
pub struct Lens {
    pub eye: V3,
    pub right: V3,
    pub up: V3,
    pub ahead: V3,
    pub focal: f32,
    pub center: [f32; 2],
}

/// A world point as the page shows it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Seen {
    pub at: [f32; 2],
    /// Points per world unit there.
    pub scale: f32,
    /// How far ahead of the eye.
    pub depth: f32,
}

/// Nothing nearer than this to the eye is drawn.
const NEAR: f32 = 8.;

impl Pose {
    pub fn lens(&self) -> Lens {
        let (sy, cy) = self.yaw.sin_cos();
        let (sp, cp) = self.pitch.sin_cos();
        // Yaw 0 looks along -z: +z is towards the person.
        let ahead = [-sy * cp, -sp, -cy * cp];
        let right = [cy, 0., -sy];
        let up = [-sy * sp, cp, -cy * sp];
        let eye = [
            self.target[0] - ahead[0] * self.distance,
            self.target[1] - ahead[1] * self.distance,
            self.target[2] - ahead[2] * self.distance,
        ];
        Lens {
            eye,
            right,
            up,
            ahead,
            focal: self.focal,
            center: self.center,
        }
    }
}

impl Lens {
    pub fn see(&self, p: V3) -> Option<Seen> {
        let v = sub(p, self.eye);
        let depth = dot(v, self.ahead);
        if depth.is_nan() || depth < NEAR {
            return None;
        }
        let scale = self.focal / depth;
        Some(Seen {
            at: [
                self.center[0] + dot(v, self.right) * scale,
                self.center[1] - dot(v, self.up) * scale,
            ],
            scale,
            depth,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pose() -> Pose {
        Pose {
            target: [40., 0., -20.],
            yaw: 0.7,
            pitch: 0.6,
            distance: 1500.,
            focal: 1500.,
            center: [600., 400.],
        }
    }

    #[test]
    fn the_target_lands_on_its_centre_at_one_point_per_unit() {
        let lens = pose().lens();
        let seen = lens.see([40., 0., -20.]).expect("ahead of the eye");
        assert!((seen.at[0] - 600.).abs() < 0.01 && (seen.at[1] - 400.).abs() < 0.01);
        assert!((seen.scale - 1.).abs() < 1e-4);
    }

    #[test]
    fn nearer_is_larger_and_lower() {
        let lens = Pose { yaw: 0., ..pose() }.lens();
        let near = lens.see([40., 0., 380.]).expect("ahead");
        let far = lens.see([40., 0., -420.]).expect("ahead");
        assert!(near.scale > far.scale && near.at[1] > far.at[1]);
    }
}
