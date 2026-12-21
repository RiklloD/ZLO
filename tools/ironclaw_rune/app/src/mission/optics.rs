//! Shared materials for every level of the map, the legend and panels.
use crate::design::{Palette, themes};
use rune::{Color, El, LineCap, Path, Shape, el};
use zlo_client::mission::MapTaskState;

/// Keep map signals consistent when a custom accent or editor preset is
/// selected. The window itself uses the person's chosen theme.
fn studio(p: &Palette) -> &'static themes::ThemeSeed {
    themes::find(if p.light {
        themes::DEFAULT_LIGHT_THEME
    } else {
        themes::DEFAULT_THEME
    })
}

pub fn ice(p: &Palette) -> Color {
    Color::srgb(studio(p).accent)
}
pub fn mint(p: &Palette) -> Color {
    Color::srgb(studio(p).success)
}
pub fn coral(p: &Palette) -> Color {
    Color::srgb(studio(p).danger)
}
/// Use stronger ochre (p.warning) for small type on paper.
pub fn amber(p: &Palette) -> Color {
    if p.light {
        Color::srgb(0xb8680a)
    } else {
        Color::srgb(studio(p).warning)
    }
}

pub fn state_ink(p: &Palette, state: MapTaskState) -> Color {
    match state {
        MapTaskState::NeedsYou => amber(p),
        MapTaskState::Working => ice(p),
        MapTaskState::NewResult => mint(p),
        MapTaskState::Broken => coral(p),
        MapTaskState::Queued | MapTaskState::Limited => line(p).alpha(0.80),
        MapTaskState::Done => line(p).alpha(0.62),
    }
}

pub fn line(p: &Palette) -> Color {
    Color::srgb(if p.light { 0x5a5e66 } else { 0xa9b0c0 })
}

pub fn ground(p: &Palette) -> Color {
    Color::srgb(studio(p).bg)
}

pub fn plate(p: &Palette) -> Color {
    Color::srgb(studio(p).card)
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
}
pub fn thread(p: &Palette, state: MapTaskState) -> Color {
    match state {
        MapTaskState::NeedsYou => amber(p).alpha(0.84),
        MapTaskState::Working => ice(p).alpha(if p.light { 0.81 } else { 0.77 }),
        MapTaskState::NewResult => mint(p).alpha(0.76),
        MapTaskState::Broken => coral(p).alpha(0.70),
        MapTaskState::Queued => line(p).alpha(if p.light { 0.3 } else { 0.2 }),
        _ => line(p).alpha(if p.light { 0.4 } else { 0.28 }),
    }
}
pub const TRUNK: f32 = 2.8;

pub fn branch_width(state: MapTaskState) -> f32 {
    match state {
        MapTaskState::NeedsYou => 1.8,
        MapTaskState::Working | MapTaskState::NewResult => 1.75,
        MapTaskState::Broken => 1.5,
        MapTaskState::Queued | MapTaskState::Limited | MapTaskState::Done => 0.9,
    }
}

/// Opaque across the entire plate, including where the map's links and
/// the moving tether pass underneath. A single machined edge at all sizes.
pub fn glass(e: El, p: &Palette) -> El {
    let shadow = Color::srgb(if p.light { 0x30291e } else { 0x070a10 });
    let base = Color::srgb(studio(p).shell);
    e.continuous_corners()
        .fill(base)
        .gradient(plate(p), plate(p).alpha(if p.light { 0.72 } else { 0.15 }))
        .border(1., line(p).alpha(if p.light { 0.26 } else { 0.30 }))
        .shadow(2., 4., shadow.alpha(if p.light { 0.07 } else { 0.26 }))
        .shadow(8., 22., shadow.alpha(if p.light { 0.09 } else { 0.30 }))
}

/// One drawing for the graph, attention target, legend and sheet. The
/// silhouettes must stay distinct even without colour at legend size.
pub fn task_mark(e: El, d: f32, p: &Palette, state: MapTaskState) -> El {
    let ink = state_ink(p, state);
    let paper = ground(p);
    let weight = (0.125 * d).max(1.35);
    let mark = e.size(d, d).radius(d / 2.).center();
    let dot = |size: f32| el().size(size, size).radius(size / 2.).fill(ink);
    match state {
        MapTaskState::NeedsYou => mark
            .fill(ink)
            .outline((d * 0.09).max(1.), d * 0.13, ink)
            .child(
                el().size((d * 0.17).max(2.), d * 0.53)
                    .radius(0.6)
                    .fill(paper),
            ),
        MapTaskState::NewResult => mark.fill(ink).child(
            el().size(d * 0.55, d * 0.55)
                .radius(d * 0.275)
                .border((d * 0.0875).max(1.), paper),
        ),
        MapTaskState::Working => mark.fill(paper).border(weight, ink).child(dot(d * 0.38)),
        MapTaskState::Broken => mark
            .fill(paper)
            .border(weight, ink)
            .child(cross(d * 0.36, ink)),
        MapTaskState::Queued | MapTaskState::Limited => {
            mark.fill(paper).border(1.35, ink).border_dash(2., 2.4)
        }
        MapTaskState::Done => mark.border(1., Color::TRANSPARENT).child(dot(d * 0.50)),
    }
}

/// The standby bar also fits the smaller hub used near a dense task fan.
pub fn standby(d: f32, p: &Palette) -> El {
    el().size(d * 0.48, (d * 0.115).max(1.6))
        .radius(0.75)
        .fill(line(p))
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
fn cross(d: f32, ink: Color) -> El {
    let weight = if d < 4. { 1.3 } else { 1.8 };
    let shape = Shape::new()
        .segment([0., 0.], [d, d], weight, LineCap::Butt, ink)
        .segment([d, 0.], [0., d], weight, LineCap::Butt, ink);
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
                weight + 2.,
                LineCap::Butt,
                ink.alpha(ink.a * 0.12),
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
                Color::srgb(0x11141c).alpha(0.85 * ink.a),
            );
    }
    shape
}

/// The count of live subagents is a short row of ticks above the ring.
pub fn satellites(count: u32, d: f32, ink: Color) -> El {
    let offset = d / 2. - 14.;
    el().size(28., 28.)
        .pin(Some(offset), Some(offset), None, None)
        .inert()
        .children((0..count).map(|i| {
            let x = 13. + (i as f32 - (count as f32 - 1.) / 2.) * 4.;
            el().pin(Some(x), Some(0.), None, None)
                .size(2., 3.)
                .radius(0.5)
                .fill(ink)
        }))
}
