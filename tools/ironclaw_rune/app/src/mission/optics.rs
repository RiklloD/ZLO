//! Shared map materials: the one place the map's colours come from (all
//! four tiers and panels read these). All illumination follows the scene
//! and palette, with no clock or backdrop sampling.
//! Indigo enamel at night, parchment by day. Brass is for graduations
//! and rims. The stronger saffron is reserved for decisions.
use crate::design::Palette;
use rune::{Color, El, LineCap, Path, Shape};
use zlo_client::mission::MapTaskState;

/// Work that runs: azure.
pub fn ice(p: &Palette) -> Color {
    Color::srgb(if p.light { 0x2558b8 } else { 0x7cb0ff })
}
/// A fresh result.
pub fn mint(p: &Palette) -> Color {
    Color::srgb(if p.light { 0x157356 } else { 0x6fdcb8 })
}
/// Work that stopped on an error. Its own colour, so amber stays "needs
/// you" and nothing else.
pub fn coral(p: &Palette) -> Color {
    Color::srgb(if p.light { 0xb53d2e } else { 0xec7a6b })
}
/// A lighter core inside the dark gold rim on vellum. Text uses the
/// higher-contrast outer colour on both sides.
pub fn saffron(p: &Palette) -> Color {
    if p.light {
        Color::srgb(0xf5ad36)
    } else {
        p.warning
    }
}

/// The colour a task's state is drawn in, wherever the map says it.
pub fn state_ink(p: &Palette, state: MapTaskState) -> Color {
    match state {
        MapTaskState::NeedsYou => p.warning,
        MapTaskState::Working => ice(p),
        MapTaskState::NewResult => mint(p),
        MapTaskState::Broken => coral(p),
        MapTaskState::Queued | MapTaskState::Limited => line(p).alpha(0.72),
        MapTaskState::Done => brass(p).alpha(0.62),
    }
}
/// Moonstone at night and warm graphite on vellum.
pub fn line(p: &Palette) -> Color {
    Color::srgb(if p.light { 0x4a433b } else { 0xc9c2d6 })
}
pub fn brass(p: &Palette) -> Color {
    Color::srgb(if p.light { 0x81542b } else { 0xe9cb9f })
}

pub fn ground(p: &Palette) -> Color {
    Color::srgb(if p.light { 0xf4eee2 } else { 0x101523 })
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
        MapTaskState::Broken => coral(p).alpha(0.60),
        MapTaskState::Queued => line(p).alpha(if p.light { 0.3 } else { 0.2 }),
        _ => line(p).alpha(if p.light { 0.4 } else { 0.28 }),
    }
}
pub const TRUNK: f32 = 2.8;

pub fn branch_width(state: MapTaskState) -> f32 {
    match state {
        MapTaskState::NeedsYou => 1.9,
        MapTaskState::Working | MapTaskState::NewResult => 1.75,
        MapTaskState::Broken => 1.45,
        MapTaskState::Queued | MapTaskState::Limited | MapTaskState::Done => 1.,
    }
}

/// The one material every panel over the map is made of (the index,
/// Nova's pane, a sheet, a drawer, a card, a strip): a plate of dark glass
/// lit from its top edge, standing off the ground on a deep soft shadow.
/// A caller sets its radius, and may override the rim or the shadow.
pub fn glass(e: El, p: &Palette) -> El {
    let enamel = Color::srgb(if p.light { 0xfff8e9 } else { 0x141b2d });
    let gleam = Color::srgb(if p.light { 0xffffff } else { 0xb8bcf4 });
    let shadow = Color::srgb(if p.light { 0x5b341d } else { 0x04081a });
    e.continuous_corners()
        .fill(enamel.alpha(0.97))
        .gradient(
            gleam.alpha(if p.light { 0.45 } else { 0.105 }),
            brass(p).alpha(if p.light { 0.045 } else { 0.012 }),
        )
        .border_gradient(1., brass(p).alpha(0.43), line(p).alpha(0.16))
        .outline(1., -3., brass(p).alpha(0.105))
        .shadow(3., 8., shadow.alpha(if p.light { 0.09 } else { 0.28 }))
        .shadow(14., 36., shadow.alpha(if p.light { 0.13 } else { 0.48 }))
}

/// The small diamond cut into a panel rule.
pub fn lozenge(p: &Palette) -> El {
    let cut = Path::new().polygon([[3., 0.], [6., 3.], [3., 6.], [0., 3.]]);
    rune::el()
        .size(6., 6.)
        .inert()
        .shape(Shape::new().fill_path(&cut, brass(p).alpha(0.86)))
}

/// A cut in the enamel catches the light at its centre. At legend size
/// the same four points are still distinct without a second tiny outline.
pub enum Jewel {
    Saffron,
    Jade,
}

pub fn jewel(e: El, d: f32, p: &Palette, stone: Jewel) -> El {
    let (rim, pigment, glint) = match stone {
        Jewel::Saffron => (saffron(p), Color::srgb(0xbc5709), Color::srgb(0xfff4c9)),
        Jewel::Jade => (
            Color::srgb(0x75f0ce),
            Color::srgb(0x047560),
            Color::srgb(0xd5fff2),
        ),
    };
    let edge = if p.light { pigment } else { rim };
    let cut = Path::new().polygon(
        [
            [0.5, 0.12],
            [0.60, 0.40],
            [0.85, 0.5],
            [0.60, 0.60],
            [0.5, 0.88],
            [0.40, 0.60],
            [0.15, 0.5],
            [0.40, 0.40],
        ]
        .map(|[x, y]| [x * d, y * d]),
    );
    e.fill(pigment)
        .gradient(rim.alpha(0.70), rim.alpha(0.08))
        .border(1.25, edge)
        .shape(Shape::new().fill_path(&cut, glint))
        .shadow(0., d * 0.8, edge.alpha(0.32))
}

/// A plain inset pin for the sun, running lights and small satellites.
pub fn pin(e: El, d: f32, ink: Color) -> El {
    e.fill(ink)
        .gradient(Color::WHITE.alpha(0.24), Color::BLACK.alpha(0.08))
        .shadow(0., d * 0.6, ink.alpha(0.3))
}

/// A ring round a hub that says how its work stands: one arc per state,
/// as long as that state's share, clockwise from the top. `d` is the
/// ring's diameter; `parts` are (count, colour), in the order drawn.
pub fn gauge(d: f32, parts: &[(usize, Color)], track: Color) -> El {
    const WIDTH: f32 = 3.;
    let total: usize = parts.iter().map(|(n, _)| n).sum();
    let c = [d / 2., d / 2.];
    let r = d / 2. - WIDTH / 2.;
    let shown = parts.iter().filter(|(n, _)| *n > 0).count();
    // Arcs keep a gap between them; one state alone closes the ring.
    let gap = if shown > 1 { 0.29 } else { 0. };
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
    let weight = if d < 4. { 1.3 } else { 1.8 };
    let shape = Shape::new()
        .segment([0., 0.], [d, d], weight, LineCap::Round, ink)
        .segment([d, 0.], [0., d], weight, LineCap::Round, ink);
    rune::el().size(d, d).inert().shape(shape)
}

/// Short chords bound the zoom cost of a translucent path. Close up, the
/// heavier trunks get a wash under the stroke and a socket at the hub.
pub fn strand(
    mut shape: Shape,
    a: [f32; 2],
    b: [f32; 2],
    ink: Color,
    weight: f32,
    near: bool,
) -> Shape {
    let steps = if near { 12 } else { 6 };
    let [dx, dy] = [b[0] - a[0], b[1] - a[1]];
    let mut last = a;
    let mut socket = None;
    for i in 1..=steps {
        let t = i as f32 / steps as f32;
        let bow = 0.34 * t * (1. - t);
        let next = [a[0] + t * dx - bow * dy, a[1] + t * dy + bow * dx];
        if near && weight == TRUNK {
            shape = shape.segment(
                last,
                next,
                weight + 4.,
                LineCap::Butt,
                ink.alpha(ink.a * 0.16),
            );
        }
        shape = shape.segment(last, next, weight, LineCap::Butt, ink);
        if near && weight == TRUNK && i == steps - 2 {
            socket = Some(next);
        }
        last = next;
    }
    // Cover the join of both chords with the socket's recessed pin.
    if let Some([x, y]) = socket {
        shape = shape
            .rounded_rect([x - 1.15, y - 1.15, 2.3, 2.3], 1.15, ink)
            .rounded_rect(
                [x - 0.60, y - 0.60, 1.2, 1.2],
                0.60,
                Color::srgb(0x121726).alpha(0.85 * ink.a),
            );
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
            pin(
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
