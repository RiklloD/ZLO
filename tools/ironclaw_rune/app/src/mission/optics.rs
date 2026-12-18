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

pub fn field(light: bool) -> El {
    let ink = if light {
        Color::srgb(0x355270)
    } else {
        Color::srgb(0xb6ceef)
    };
    rune::el()
        .key(if light {
            "mc-field-light"
        } else {
            "mc-field-dark"
        })
        .pin(Some(0.), Some(0.), Some(0.), Some(0.))
        .inert()
        .shape_with(move |[w, h], _| {
            let mut shape = Shape::new();
            for i in 0..(w / 64.).ceil() as usize {
                for j in 0..(h / 64.).ceil() as usize {
                    let x = 32. + i as f32 * 64.;
                    let y = 32. + j as f32 * 64.;
                    shape =
                        shape.segment([x, y], [x + 0.2, y], 1.45, LineCap::Round, ink.alpha(0.16));
                }
            }
            shape
        })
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
