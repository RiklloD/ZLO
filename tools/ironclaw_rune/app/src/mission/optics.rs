//! Shared map materials. All illumination follows the existing scene and
//! palette, with no clock or backdrop sampling.
use crate::design::Palette;
use rune::{Color, El, LineCap, Path, Shape};
use zlo_client::mission::MapTaskState;

pub fn ice(p: &Palette) -> Color {
    Color::srgb(if p.light { 0x305e95 } else { 0xa1d2ff })
}
pub fn mint(p: &Palette) -> Color {
    Color::srgb(if p.light { 0x00745e } else { 0x85f1cc })
}
pub fn thread(p: &Palette, state: MapTaskState) -> Color {
    match state {
        MapTaskState::NeedsYou => p.warning.alpha(0.72),
        MapTaskState::Working => ice(p).alpha(0.64),
        MapTaskState::NewResult => mint(p).alpha(0.62),
        MapTaskState::Queued => p.text.alpha(0.17),
        _ => p.text.alpha(0.24),
    }
}
/// Rune triangulates translucent paths on zoom. Sample the quadratic into
/// individual segment primitives to keep the cost bounded at every scale.
pub fn filament(mut shape: Shape, a: [f32; 2], b: [f32; 2], ink: Color) -> Shape {
    let [dx, dy] = [b[0] - a[0], b[1] - a[1]];
    let mut last = a;
    for i in 1..=6 {
        let t = i as f32 / 6.;
        let bow = 0.34 * t * (1. - t);
        let next = [a[0] + t * dx - bow * dy, a[1] + t * dy + bow * dx];
        if ink.a > 0.5 {
            shape = shape.segment(last, next, 3.6, LineCap::Butt, ink.alpha(0.09));
        }
        shape = shape.segment(last, next, 1.15, LineCap::Butt, ink);
        last = next;
    }
    shape
}

pub fn glass(e: El, p: &Palette) -> El {
    e.continuous_corners().fill(p.surface_overlay).gradient(
        if p.light {
            Color::WHITE.alpha(0.55)
        } else {
            ice(p).alpha(0.075)
        },
        ice(p).alpha(0.016),
    )
}
pub fn pearl(e: El, d: f32, ink: Color) -> El {
    e.fill(ink)
        .radial_gradient(
            [0.36, 0.26],
            d * 0.78,
            [
                (0., Color::WHITE.alpha(0.84)),
                (0.55, Color::WHITE.alpha(0.04)),
                (1., Color::BLACK.alpha(0.17)),
            ],
        )
        .shadow(0., d, ink.alpha(0.54))
}

/// [`filament`] along which light runs from `b` back to `a`: `phase` is
/// how far it has come (0 at `b`, 1 at `a`); `None` draws the plain
/// filament, a little finer than the far tier's.
pub fn filament_lit(
    mut shape: Shape,
    a: [f32; 2],
    b: [f32; 2],
    ink: Color,
    phase: Option<f32>,
) -> Shape {
    const STEPS: usize = 12;
    let [dx, dy] = [b[0] - a[0], b[1] - a[1]];
    let at = |t: f32| {
        let bow = 0.34 * t * (1. - t);
        [a[0] + t * dx - bow * dy, a[1] + t * dy + bow * dx]
    };
    let mut last = a;
    for i in 1..=STEPS {
        let t = i as f32 / STEPS as f32;
        let next = at(t);
        let mut c = ink;
        let mut width = 1.15;
        if let Some(head) = phase {
            // The light's head is at `1 - head` along a..b, its tail behind.
            let behind = (t - 0.5 / STEPS as f32) - (1. - head);
            if (0. ..0.3).contains(&behind) {
                let glow = 1. - behind / 0.3;
                c = ink.mix(Color::WHITE, 0.5 * glow).alpha(ink.a.max(glow));
                width += 1.1 * glow;
            }
        }
        if c.a > 0.5 {
            shape = shape.segment(last, next, width + 2.6, LineCap::Butt, c.alpha(0.09));
        }
        shape = shape.segment(last, next, width, LineCap::Butt, c);
        last = next;
    }
    shape
}

/// A short crown above the bead keeps the satellites clear of side labels.
pub fn satellites(count: u32, d: f32, ink: Color) -> El {
    let track = Shape::new().stroke_path(
        &Path::arc([14., 14.], 10., -2.6, -0.54),
        1.25,
        LineCap::Round,
        ink,
    );
    let offset = d / 2. - 14.;
    rune::el()
        .size(28., 28.)
        .pin(Some(offset), Some(offset), None, None)
        .inert()
        .shape(track)
        .children((0..count).map(|i| {
            let angle = -std::f32::consts::FRAC_PI_2 + (i as f32 - (count as f32 - 1.) / 2.) * 0.62;
            pearl(
                rune::el()
                    .pin(
                        Some(12. + 10. * angle.cos()),
                        Some(12. + 10. * angle.sin()),
                        None,
                        None,
                    )
                    .size(4., 4.)
                    .radius(2.),
                4.,
                ink,
            )
        }))
}
