//! The page's flat vocabulary: surfaces, inks and the small round state marks.
use crate::design::{Palette, themes};
use rune::{Color, El, LineCap, Shape, TextStyle, el};
use zlo_client::mission::MapTaskState;

pub const PANEL_RADIUS: f32 = 14.;
pub const CONTROL_RADIUS: f32 = 8.;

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
