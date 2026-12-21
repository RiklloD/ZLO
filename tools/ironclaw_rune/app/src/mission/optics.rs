//! Shared print, surfaces, station signs and routes for both map scales.
use crate::design::{Palette, themes};
use rune::{Color, El, LineCap, Shape, TextStyle, el};
use zlo_client::mission::MapTaskState;

pub const PANEL_RADIUS: f32 = 5.;
pub const CONTROL_RADIUS: f32 = 3.;
pub const TRUNK: f32 = 3.;

pub fn label(size: f32) -> TextStyle {
    TextStyle::new(size, 600.).mono().tracking(0.055 * size)
}

/// The signals keep their meaning across editor themes and accent overrides.
fn studio(p: &Palette) -> &'static themes::ThemeSeed {
    themes::find(if p.light {
        themes::DEFAULT_LIGHT_THEME
    } else {
        themes::DEFAULT_THEME
    })
}

pub fn cobalt(p: &Palette) -> Color {
    Color::srgb(studio(p).accent)
}
pub fn emerald(p: &Palette) -> Color {
    Color::srgb(studio(p).success)
}
pub fn crimson(p: &Palette) -> Color {
    Color::srgb(studio(p).danger)
}
pub fn orange(p: &Palette) -> Color {
    Color::srgb(if p.light { 0xd94100 } else { 0xff5c1a })
}
pub fn line(p: &Palette) -> Color {
    Color::srgb(if p.light { 0x6a6a63 } else { 0x8f8e86 })
}
pub fn rule(p: &Palette) -> Color {
    Color::srgb(if p.light { 0xd2d1ca } else { 0x3a3a35 })
}
pub fn ground(p: &Palette) -> Color {
    Color::srgb(studio(p).bg)
}
/// Match the drawing field close to its centre, where labels knock out
/// the routes underneath them.
pub fn label_ground(p: &Palette) -> Color {
    Color::srgb(if p.light { 0xeeeee9 } else { 0x131312 })
}

pub fn plate(p: &Palette) -> Color {
    Color::srgb(studio(p).card)
}
pub fn panel(e: El, p: &Palette) -> El {
    e.radius(PANEL_RADIUS)
        .fill(if p.light {
            plate(p)
        } else {
            Color::srgb(studio(p).shell)
        })
        .border(1., rule(p))
        .shadow(
            2.,
            0.,
            Color::BLACK.alpha(if p.light { 0.10 } else { 0.55 }),
        )
}

pub fn state_ink(p: &Palette, state: MapTaskState) -> Color {
    match state {
        MapTaskState::NeedsYou => orange(p),
        MapTaskState::Working => cobalt(p),
        MapTaskState::NewResult => emerald(p),
        MapTaskState::Broken => crimson(p),
        MapTaskState::Queued | MapTaskState::Limited => line(p),
        MapTaskState::Done => line(p).alpha(0.8),
    }
}

/// Knock the links out behind the letters.
pub fn haloed(words: El, p: &Palette) -> El {
    let g = label_ground(p);
    words
        .text_shadow(0., 0., 1., g)
        .text_shadow(0., 0., 2., g)
        .text_shadow(0., 0., 2., g)
}

pub fn thread(p: &Palette, state: MapTaskState) -> Color {
    let opacity = match state {
        MapTaskState::Done => 0.46,
        MapTaskState::Queued | MapTaskState::Limited => 0.58,
        _ => 0.96,
    };
    state_ink(p, state).alpha(opacity)
}

pub fn branch_width(state: MapTaskState) -> f32 {
    match state {
        MapTaskState::Queued | MapTaskState::Limited | MapTaskState::Done => 1.,
        _ => 1.8,
    }
}

/// The decision diamond has the same footprint as the other signs.
pub fn diamond(d: f32, ink: Color) -> El {
    let c = d / 2.;
    el().size(d, d)
        .inert()
        .shape(Shape::new().fill([[c, 0.], [d, c], [c, d], [0., c]], ink))
}

/// One sign per state, shared by the map, legend, sheet and counters.
pub fn task_mark(e: El, d: f32, p: &Palette, state: MapTaskState) -> El {
    let ink = state_ink(p, state);
    let paper = ground(p);
    let weight = (0.14 * d).max(1.25);
    let mark = e.size(d, d).center();
    let square = |size: f32| el().size(size, size).fill(ink);
    match state {
        MapTaskState::NeedsYou => mark.child(diamond(d, ink)),
        MapTaskState::Working => mark.fill(paper).border(weight, ink).child(square(d * 0.42)),
        MapTaskState::NewResult => mark
            .fill(ink)
            .child(el().size(d * 0.38, d * 0.38).fill(paper)),
        MapTaskState::Broken => {
            let lo = d * 0.29;
            let hi = d - lo;
            mark.fill(paper).border(weight, ink).shape(
                Shape::new()
                    .segment([lo, lo], [hi, hi], weight * 0.85, LineCap::Butt, ink)
                    .segment([hi, lo], [lo, hi], weight * 0.85, LineCap::Butt, ink),
            )
        }
        MapTaskState::Queued | MapTaskState::Limited => mark
            .fill(paper)
            .border(1.4, ink)
            .border_dash(d / 4., d / 4.),
        MapTaskState::Done => mark.child(square(d * 0.48)),
    }
}

pub fn standby(d: f32, p: &Palette) -> El {
    el().size(d * 0.5, (d * 0.125).max(2.)).fill(line(p))
}

/// State shares wrap the four sides of a square. Trace through each corner
/// between the endpoints, including for a single state spanning all sides.
pub fn gauge(d: f32, parts: &[(usize, Color)], track: Color) -> El {
    let total = parts.iter().map(|(n, _)| n).sum::<usize>().max(1);
    let mut shape = Shape::new();
    let mut at = 0.;
    let point = |t: f32| {
        let x = 1.5 + t.fract() * (d - 3.);
        match t as usize % 4 {
            0 => [x, 1.5],
            1 => [d - 1.5, x],
            2 => [d - x, d - 1.5],
            _ => [1.5, d - x],
        }
    };
    for (n, ink) in parts.iter().filter(|(n, _)| *n > 0) {
        let span = 4. * *n as f32 / total as f32;
        let gap = if span < 4. {
            0.028_f32.min(span / 5.)
        } else {
            0.
        };
        let (a, b) = (at + gap, at + span - gap);
        let mut path = vec![point(a)];
        for i in (a.floor() as usize + 1)..b.ceil() as usize {
            path.push(point(i as f32));
        }
        path.push(point(b));
        let closed = span == 4.;
        if closed {
            path.pop();
        }
        shape = shape.stroke_with(path, closed, 3., LineCap::Butt, *ink);
        at += span;
    }
    el().size(d, d)
        .radius(2.)
        .border(3., track)
        .clip_rounded(2.)
        .inert()
        .shape(shape)
}

/// An axial departure, a 45-degree transfer and an axial arrival. The
/// route stays inside its endpoints' bounds, even mid-flight. Drop empty
/// legs so a horizontal, vertical or diagonal link is just one stroke.
pub fn filament(a: [f32; 2], b: [f32; 2]) -> Vec<[f32; 2]> {
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    if a == b {
        return vec![a];
    }
    if dx == 0. || dy == 0. || dx.abs() == dy.abs() {
        return vec![a, b];
    }
    let diagonal = dx.abs().min(dy.abs());
    let axial = [dx - dx.signum() * diagonal, dy - dy.signum() * diagonal];
    let mut points = vec![
        a,
        [a[0] + axial[0] * 0.4, a[1] + axial[1] * 0.4],
        [b[0] - axial[0] * 0.6, b[1] - axial[1] * 0.6],
        b,
    ];
    points.dedup_by(|u, v| (u[0] - v[0]).abs() + (u[1] - v[1]).abs() < 0.001);
    points
}

pub fn strand(
    shape: Shape,
    a: [f32; 2],
    b: [f32; 2],
    ink: Color,
    weight: f32,
) -> Shape {
    // The camera holds strokes at screen weight. A filled square at a
    // bend would zoom with the world, protruding beyond both legs.
    shape.stroke_with(filament(a, b), false, weight, LineCap::Butt, ink)
}

#[test]
fn routes_stay_octilinear_through_all_quadrants() {
    let a = [7.5, -12.25];
    for dx in [-50., -10., 0., 10., 50.] {
        for dy in [-50., -10., 0., 10., 50.] {
            let b = [a[0] + dx, a[1] + dy];
            let route = filament(a, b);
            assert_eq!(route.first(), Some(&a));
            assert_eq!(route.last(), Some(&b));
            if dx == 0. || dy == 0. || dx.abs() == dy.abs() {
                assert!(route.len() <= 2, "straight routes have no bends");
            }
            for pair in route.windows(2) {
                let x = (pair[0][0] - pair[1][0]).abs();
                let y = (pair[0][1] - pair[1][1]).abs();
                assert!(x + y > 0. && (x == 0. || y == 0. || (x - y).abs() < 0.001));
            }
        }
    }
}

/// Subagent ticks sit above the station.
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
