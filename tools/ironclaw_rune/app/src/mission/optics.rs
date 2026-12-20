//! Shared map materials: the one place the map's colours come from (all
//! four tiers and panels read these). All illumination follows the scene
//! and palette, with no clock or backdrop sampling.
//!
//! Dark is a neutral graphite ground with silver linework; light is
//! graphite linework on a warm, pale surface. Colour is signal, and only
//! signal: azure is work that runs, green is what came back, amber
//! (`p.warning`) is what needs the person, coral is what stopped. Whatever
//! rests is silver.
use crate::design::Palette;
use rune::{Color, El, LineCap, Path, Shape};
use zlo_client::mission::MapTaskState;

/// Work that runs: azure.
pub fn ice(p: &Palette) -> Color {
    Color::srgb(if p.light { 0x1f62c4 } else { 0x78b6ff })
}
/// A fresh result.
pub fn mint(p: &Palette) -> Color {
    Color::srgb(if p.light { 0x0a7a55 } else { 0x5fe3a9 })
}
/// Work that stopped on an error. Its own colour, so amber stays "needs
/// you" and nothing else.
pub fn coral(p: &Palette) -> Color {
    Color::srgb(if p.light { 0xb93a26 } else { 0xff7a66 })
}
/// The colour a task's state is drawn in, wherever the map says it.
pub fn state_ink(p: &Palette, state: MapTaskState) -> Color {
    match state {
        MapTaskState::NeedsYou => p.warning,
        MapTaskState::Working => ice(p),
        MapTaskState::NewResult => mint(p),
        MapTaskState::Broken => coral(p),
        MapTaskState::Queued | MapTaskState::Limited => line(p).alpha(0.5),
        MapTaskState::Done => line(p).alpha(0.3),
    }
}
/// The map's geometry: ivory at night, graphite by day.
pub fn line(p: &Palette) -> Color {
    Color::srgb(if p.light { 0x24262b } else { 0xe4e7ec })
}
/// The ground under the map, as the atmosphere shader lays it: what a dot
/// knocks out to so it reads as a hole in the linework.
pub fn ground(p: &Palette) -> Color {
    if p.light {
        p.bg.mix(Color::srgb(0xf6f2ea), 0.7)
    } else {
        p.bg.mix(Color::srgb(0x08090a), 0.6)
    }
}
/// Words on the map, with the ground's own colour close round each glyph:
/// a link or a ring that passes behind them goes under the words instead
/// of striking them through, and no box shows.
pub fn haloed(words: El, p: &Palette) -> El {
    let g = ground(p);
    words
        .text_shadow(0., 0., 1.5, g)
        .text_shadow(0., 0., 2.5, g)
        .text_shadow(0., 0., 2.5, g)
        .text_shadow(0., 0., 4., g)
        .text_shadow(0., 0., 7., g)
}
pub fn thread(p: &Palette, state: MapTaskState) -> Color {
    match state {
        MapTaskState::NeedsYou => p.warning.alpha(0.78),
        MapTaskState::Working => ice(p).alpha(if p.light { 0.78 } else { 0.66 }),
        MapTaskState::NewResult => mint(p).alpha(0.68),
        MapTaskState::Broken => coral(p).alpha(0.46),
        MapTaskState::Queued => line(p).alpha(if p.light { 0.3 } else { 0.2 }),
        _ => line(p).alpha(if p.light { 0.4 } else { 0.28 }),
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
        shape = shape.segment(last, next, 1.1, LineCap::Butt, ink);
        last = next;
    }
    shape
}

/// The one material every panel over the map is made of (the index,
/// Nova's pane, a sheet, a drawer, a card, a strip): a plate of dark glass
/// lit from its top edge, standing off the ground on a deep soft shadow.
/// A caller sets its radius, and may override the rim or the shadow.
pub fn glass(e: El, p: &Palette) -> El {
    e.continuous_corners()
        .fill(p.surface_overlay)
        .gradient(
            Color::WHITE.alpha(if p.light { 0.55 } else { 0.07 }),
            Color::WHITE.alpha(if p.light { 0.1 } else { 0.012 }),
        )
        .border_gradient(1., line(p).alpha(0.2), line(p).alpha(0.05))
        .shadow(
            12.,
            40.,
            Color::BLACK.alpha(if p.light { 0.07 } else { 0.42 }),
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
        .shadow(0., d * 0.6, ink.alpha(0.3))
}

/// A ring round a hub that says how its work stands: one arc per state,
/// as long as that state's share, clockwise from the top. `d` is the
/// ring's diameter; `parts` are (count, colour), in the order drawn.
pub fn gauge(d: f32, parts: &[(usize, Color)], track: Color) -> El {
    const WIDTH: f32 = 2.2;
    let total: usize = parts.iter().map(|(n, _)| n).sum();
    let c = [d / 2., d / 2.];
    let r = d / 2. - WIDTH / 2.;
    let shown = parts.iter().filter(|(n, _)| *n > 0).count();
    // Arcs keep a gap between them; one state alone closes the ring.
    let gap = if shown > 1 { 0.2 } else { 0. };
    let mut shape = Shape::new();
    let mut at = -std::f32::consts::FRAC_PI_2;
    for (n, ink) in parts.iter().filter(|(n, _)| *n > 0) {
        let sweep = std::f32::consts::TAU * *n as f32 / total.max(1) as f32;
        let (a0, a1) = (at + gap / 2., at + (sweep - gap / 2.).max(gap / 2. + 0.02));
        shape = shape.stroke_path(&Path::arc(c, r, a0, a1), WIDTH, LineCap::Round, *ink);
        at += sweep;
    }
    rune::el()
        .size(d, d)
        .radius(d / 2.)
        .border(WIDTH, track)
        .inert()
        .shape(shape)
}

/// The small cross of work that stopped, `d` across.
pub fn cross(d: f32, ink: Color) -> El {
    let shape = Shape::new()
        .segment([0., 0.], [d, d], 1.5, LineCap::Round, ink)
        .segment([d, 0.], [0., d], 1.5, LineCap::Round, ink);
    rune::el().size(d, d).inert().shape(shape)
}

/// [`filament`] along which light runs from `b` back to `a`: `phase` is
/// how far it has come (0 at `b`, 1 at `a`); `None` draws the plain
/// filament, a little finer than the far tier's.
pub fn filament_lit(
    shape: Shape,
    a: [f32; 2],
    b: [f32; 2],
    ink: Color,
    phase: Option<f32>,
) -> Shape {
    strand(shape, a, b, ink, phase, 1.3)
}

/// [`filament_lit`] at a stroke of `weight` points: a trunk is heavier than
/// the twigs that leave it.
pub fn strand(
    mut shape: Shape,
    a: [f32; 2],
    b: [f32; 2],
    ink: Color,
    phase: Option<f32>,
    weight: f32,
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
        let mut width = weight;
        if let Some(head) = phase {
            // The light's head is at `1 - head` along a..b, its tail behind.
            let behind = (t - 0.5 / STEPS as f32) - (1. - head);
            if (0. ..0.3).contains(&behind) {
                let glow = 1. - behind / 0.3;
                c = ink.mix(Color::WHITE, 0.5 * glow).alpha(ink.a.max(glow));
                width += 1.1 * glow;
            }
        }
        // Only the travelling light keeps a soft edge; a resting line is
        // crisp.
        if phase.is_some() && width > weight {
            shape = shape.segment(last, next, width + 2.2, LineCap::Butt, c.alpha(0.08));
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
