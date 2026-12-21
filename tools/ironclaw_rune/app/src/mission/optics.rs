//! Shared visual tokens, matte surfaces, circular medallions, gauges and
//! curved filaments for Soot & Lime × Lunar Bronze across both map scales.
use crate::design::{Palette, themes};
use rune::{Color, El, LineCap, Shape, TextStyle, el};
use zlo_client::mission::MapTaskState;

pub const PANEL_RADIUS: f32 = 14.;
pub const CONTROL_RADIUS: f32 = 8.;
pub const TRUNK: f32 = 1.8;

pub fn label(size: f32) -> TextStyle {
    TextStyle::new(size, 500.).mono().tracking(0.025 * size)
}

/// Signal and structural pigments keep their meaning across editor themes.
fn studio(p: &Palette) -> &'static themes::ThemeSeed {
    themes::find(if p.light {
        themes::DEFAULT_LIGHT_THEME
    } else {
        themes::DEFAULT_THEME
    })
}

/// Pale lime (dark) / deep olive-lime (light): active UI, focus & waiting.
pub fn cobalt(p: &Palette) -> Color {
    Color::srgb(studio(p).accent)
}
/// Electric pale lime fill for primary action buttons on both schemes.
pub fn lime_fill() -> Color {
    Color::srgb(0xdafa9c)
}
pub fn on_lime_fill() -> Color {
    Color::srgb(0x111408)
}
/// Crisp platinum-white (dark) / deep carbon (light) for running work.
pub fn working(p: &Palette) -> Color {
    Color::srgb(if p.light { 0x20201e } else { 0xeceae5 })
}
/// Warm lunar bronze for structural rims, orbital hairlines & quote rules.
pub fn bronze(p: &Palette) -> Color {
    Color::srgb(if p.light { 0x8a6d56 } else { 0xa08672 })
}
/// Lunar ivory / warm white (dark) or deep slate-taupe (light) for
/// finished unread results — clearly "on track", never competing with red.
pub fn emerald(p: &Palette) -> Color {
    Color::srgb(studio(p).success)
}
/// Vivid muted red for broken/buggy/stopped work that needs debugging.
pub fn crimson(p: &Palette) -> Color {
    Color::srgb(studio(p).danger)
}
/// Pale lime (dark) / deep olive-lime (light) for attention / needs you.
pub fn orange(p: &Palette) -> Color {
    Color::srgb(studio(p).warning)
}
pub fn line(p: &Palette) -> Color {
    Color::srgb(if p.light { 0x766f65 } else { 0x7d756c })
}
pub fn rule(p: &Palette) -> Color {
    Color::srgb(if p.light { 0x141413 } else { 0xffffff }).alpha(0.10)
}
pub fn ground(p: &Palette) -> Color {
    Color::srgb(studio(p).bg)
}
/// Slightly lifted field behind the focused stage, used for text knockouts.
pub fn label_ground(p: &Palette) -> Color {
    Color::srgb(if p.light { 0xf6f5f1 } else { 0x131312 })
}
/// Dark obsidian-bronze medallion fill for profile cores.
pub fn core_fill(p: &Palette) -> Color {
    Color::srgb(if p.light { 0xf8f5ef } else { 0x1d1916 })
}
pub fn plate(p: &Palette) -> Color {
    Color::srgb(studio(p).card)
}
pub fn panel(e: El, p: &Palette) -> El {
    e.radius(PANEL_RADIUS)
        .fill(plate(p))
        .border(1., rule(p))
        .shadow(
            12.,
            0.,
            Color::BLACK.alpha(if p.light { 0.08 } else { 0.36 }),
        )
}

pub fn state_ink(p: &Palette, state: MapTaskState) -> Color {
    match state {
        MapTaskState::NeedsYou => orange(p),
        MapTaskState::Working => working(p),
        MapTaskState::NewResult => emerald(p),
        MapTaskState::Broken => crimson(p),
        MapTaskState::Queued | MapTaskState::Limited => line(p),
        MapTaskState::Done => line(p).alpha(0.75),
    }
}

/// Knock the links out behind map typography using the stage ground.
pub fn haloed(words: El, p: &Palette) -> El {
    let g = label_ground(p);
    words
        .text_shadow(0., 0., 1.5, g)
        .text_shadow(0., 0., 3., g)
        .text_shadow(0., 0., 3., g)
}

pub fn thread(p: &Palette, state: MapTaskState) -> Color {
    let opacity = match state {
        MapTaskState::Done => 0.24,
        MapTaskState::Queued | MapTaskState::Limited => 0.30,
        MapTaskState::Working => 0.56,
        MapTaskState::NewResult => 0.58,
        MapTaskState::Broken => 0.82,
        MapTaskState::NeedsYou => 0.90,
    };
    state_ink(p, state).alpha(opacity)
}

pub fn branch_width(state: MapTaskState) -> f32 {
    match state {
        MapTaskState::Queued | MapTaskState::Limited | MapTaskState::Done => 1.0,
        MapTaskState::NeedsYou | MapTaskState::Broken => 1.85,
        _ => 1.35,
    }
}

/// Sample a full circle polygon centred at `c` with radius `r`.
pub fn circle_pts(c: [f32; 2], r: f32, steps: usize) -> Vec<[f32; 2]> {
    (0..steps)
        .map(|i| {
            let a = std::f32::consts::TAU * (i as f32) / (steps as f32);
            [c[0] + r * a.cos(), c[1] + r * a.sin()]
        })
        .collect()
}

/// Circular beacon backing/mark (replaces brutalist rotated diamond).
pub fn diamond(d: f32, ink: Color) -> El {
    el().size(d, d).radius(d / 2.).inert().fill(ink)
}

/// One circular sign per state, shared by the map, legend, sheet and rail.
pub fn task_mark(e: El, d: f32, p: &Palette, state: MapTaskState) -> El {
    let ink = state_ink(p, state);
    let paper = ground(p);
    let r = d / 2.;
    let weight = (0.13 * d).max(1.25);
    let mark = e.size(d, d).radius(r).center();
    let dot = |size: f32, col: Color| el().size(size, size).radius(size / 2.).fill(col);
    match state {
        MapTaskState::NeedsYou => {
            let halo = ink.alpha(if p.light { 0.22 } else { 0.26 });
            mark.fill(halo).child(dot(d * 0.72, ink))
        }
        MapTaskState::Working => mark
            .fill(paper)
            .border(weight, ink)
            .child(dot(d * 0.36, ink)),
        MapTaskState::NewResult => mark.fill(ink),
        MapTaskState::Broken => {
            let lo = d * 0.33;
            let hi = d - lo;
            mark.fill(paper).border(weight, ink).shape(
                Shape::new()
                    .segment([lo, lo], [hi, hi], weight * 0.85, LineCap::Round, ink)
                    .segment([hi, lo], [lo, hi], weight * 0.85, LineCap::Round, ink),
            )
        }
        MapTaskState::Queued | MapTaskState::Limited => mark
            .fill(paper)
            .border(1.25, ink)
            .border_dash(d / 4.2, d / 4.2),
        MapTaskState::Done => mark.child(dot(d * 0.48, ink)),
    }
}

/// Dead-centered recessed pause bars for circular idle project hubs.
pub fn standby(d: f32, p: &Palette) -> El {
    let bar_h = (d * 0.38).max(5.);
    let bar_w = (d * 0.11).max(1.8);
    let gap = (d * 0.12).max(2.);
    let ink = bronze(p).alpha(if p.light { 0.88 } else { 0.80 });
    rune::row()
        .gap(gap)
        .center()
        .inert()
        .child(el().size(bar_w, bar_h).radius(bar_w / 2.).fill(ink))
        .child(el().size(bar_w, bar_h).radius(bar_w / 2.).fill(ink))
}

/// Smooth circular segmented perimeter gauge around project hubs.
pub fn gauge(d: f32, parts: &[(usize, Color)], track: Color) -> El {
    let total = parts.iter().map(|(n, _)| n).sum::<usize>().max(1);
    let r = (d - 2.4) / 2.;
    let mid = d / 2.;
    let mut shape = Shape::new().stroke_with(
        circle_pts([mid, mid], r, 48),
        true,
        2.2,
        LineCap::Round,
        track,
    );
    let active: Vec<_> = parts.iter().filter(|(n, _)| *n > 0).collect();
    let multi = active.len() > 1;
    let gap = if multi { 0.12 } else { 0. };
    let mut at = -std::f32::consts::FRAC_PI_2;
    for (n, ink) in active {
        let span = std::f32::consts::TAU * (*n as f32) / (total as f32);
        let start = at + gap / 2.;
        let end = at + span - gap / 2.;
        if end > start {
            if !multi && span >= std::f32::consts::TAU - 0.01 {
                shape = shape.stroke_with(
                    circle_pts([mid, mid], r, 48),
                    true,
                    2.2,
                    LineCap::Round,
                    *ink,
                );
            } else {
                let steps = (((end - start) / std::f32::consts::TAU) * 48.).ceil() as usize;
                let steps = steps.max(4);
                let pts: Vec<[f32; 2]> = (0..=steps)
                    .map(|i| {
                        let a = start + (end - start) * (i as f32) / (steps as f32);
                        [mid + r * a.cos(), mid + r * a.sin()]
                    })
                    .collect();
                shape = shape.stroke_with(pts, false, 2.2, LineCap::Round, *ink);
            }
        }
        at += span;
    }
    el().size(d, d)
        .radius(d / 2.)
        .inert()
        .shape(shape)
}

/// Smooth organic quadratic Bezier filament from `a` to `b`.
/// Gently bows perpendicular to the chord without jarring subway elbows.
pub fn filament(a: [f32; 2], b: [f32; 2]) -> Vec<[f32; 2]> {
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let len = dx.hypot(dy);
    if len < 0.001 {
        return vec![a];
    }
    if len < 4. {
        return vec![a, b];
    }
    let bend = (len * 0.14).clamp(4., 32.);
    let sign = if dx * dy >= 0. { 1. } else { -1. };
    let nx = -dy / len * bend * sign;
    let ny = dx / len * bend * sign;
    let ctrl = [(a[0] + b[0]) * 0.5 + nx, (a[1] + b[1]) * 0.5 + ny];
    let steps = (len / 14.).clamp(10., 28.) as usize;
    (0..=steps)
        .map(|i| {
            let t = i as f32 / steps as f32;
            let u = 1. - t;
            [
                u * u * a[0] + 2. * u * t * ctrl[0] + t * t * b[0],
                u * u * a[1] + 2. * u * t * ctrl[1] + t * t * b[1],
            ]
        })
        .collect()
}

pub fn strand(shape: Shape, a: [f32; 2], b: [f32; 2], ink: Color, weight: f32) -> Shape {
    shape.stroke_with(filament(a, b), false, weight, LineCap::Round, ink)
}

#[test]
fn routes_curve_smoothly_between_endpoints() {
    let a = [7.5, -12.25];
    for dx in [-80., -18., 0., 18., 80.] {
        for dy in [-80., -18., 0., 18., 80.] {
            if dx == 0. && dy == 0. {
                continue;
            }
            let b = [a[0] + dx, a[1] + dy];
            let route = filament(a, b);
            assert_eq!(route.first(), Some(&a));
            assert_eq!(route.last(), Some(&b));
            assert!(route.len() >= 10);
            for pair in route.windows(2) {
                assert!((pair[0][0] - pair[1][0]).hypot(pair[0][1] - pair[1][1]) > 0.);
            }
        }
    }
}

/// Delicate circular subagent dots orbiting above the project/task node.
pub fn satellites(count: u32, d: f32, ink: Color) -> El {
    let offset = d / 2. - 14.;
    el().size(28., 28.)
        .pin(Some(offset), Some(offset - 3.), None, None)
        .inert()
        .children((0..count).map(|i| {
            let x = 12.5 + (i as f32 - (count as f32 - 1.) / 2.) * 5.;
            el().pin(Some(x), Some(0.), None, None)
                .size(3., 3.)
                .radius(1.5)
                .fill(ink)
        }))
}
