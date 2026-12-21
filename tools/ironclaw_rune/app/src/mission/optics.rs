//! What the page is made of besides the garden: one scale of type, the
//! signal inks, and the pane of smoked glass everything read at length lies
//! on. Every size, weight and line height of the page's chrome is one of the
//! seven below.

use crate::design::{Palette, themes};
use rune::{BackdropBlur, Color, El, Shadow, TextStyle, el};

/// A pane's corner, a control's on it, and a field's.
pub const PANEL_RADIUS: f32 = 18.;
pub const CONTROL_RADIUS: f32 = 9.;

/// The one name a pane is about.
pub fn title() -> TextStyle {
    TextStyle::new(25., 600.).lh(30.).tracking(-0.55)
}
/// A question, or the one thing being done right now.
pub fn lead() -> TextStyle {
    TextStyle::new(18., 600.).lh(25.).tracking(-0.26)
}
/// What is read at length.
pub fn reading() -> TextStyle {
    TextStyle::new(15., 400.).lh(23.).tracking(-0.05)
}
/// A name in a list.
pub fn name() -> TextStyle {
    TextStyle::new(14., 500.).lh(19.).tracking(-0.08)
}
/// What a name is, does or found: the line under it, a word to press.
pub fn line() -> TextStyle {
    TextStyle::new(13., 400.).lh(18.)
}
/// [`line`] for a word that is pressed.
pub fn word() -> TextStyle {
    TextStyle::new(13., 500.).lh(18.)
}
/// A time, a key, a heading over a group.
pub fn small() -> TextStyle {
    TextStyle::new(12., 400.).lh(16.).tracking(0.05)
}

/// The signal pigments keep their meaning across editor themes.
fn studio(p: &Palette) -> &'static themes::ThemeSeed {
    themes::find(if p.light {
        themes::DEFAULT_LIGHT_THEME
    } else {
        themes::DEFAULT_THEME
    })
}

/// Red: broken, and nothing else.
pub fn crimson(p: &Palette) -> Color {
    Color::srgb(studio(p).danger)
}
/// Pale lime (dark) / deep olive-lime (light): it waits on the person, and
/// nothing else.
pub fn orange(p: &Palette) -> Color {
    Color::srgb(studio(p).warning)
}
/// The plain wash of a control on glass, at rest and under the pointer.
pub fn wash(p: &Palette) -> Color {
    p.text.alpha(if p.light { 0.055 } else { 0.075 })
}
pub fn wash_hover(p: &Palette) -> Color {
    p.text.alpha(if p.light { 0.10 } else { 0.14 })
}

/// A pane laid over the garden: smoked glass at night, vellum by day. What
/// is behind it comes through as light and colour only, held down so the
/// type on it reads the same over bare sand and over the lantern. One lit
/// edge along the top, where the lamp catches it, and a deep soft shadow.
///
/// With frosted surfaces, transparency or the battery spared, it is plain.
pub fn glass(e: El, p: &Palette) -> El {
    let clear = crate::design::look::glassy();
    let ink = if p.light {
        p.bg.mix(Color::srgb(0xfffdf7), 0.65)
    } else {
        p.bg.mix(Color::srgb(0x1f1a14), 0.45)
    };
    let e = if clear {
        let (keep, blur) = if p.light {
            (0.80, BackdropBlur::new(30.).saturate(1.25))
        } else {
            // The lantern is the brightest thing in the room: the glass is
            // smoked before it is tinted.
            (0.52, BackdropBlur::new(34.).saturate(1.5).brightness(0.62))
        };
        e.fill(ink.alpha(keep)).backdrop_blur(blur)
    } else {
        e.fill(ink)
    };
    let (lit, dim) = if p.light {
        (Color::WHITE, Color::srgb(0x4a4238).alpha(0.16))
    } else {
        (
            Color::srgb(0xffe9cc).alpha(0.30),
            Color::srgb(0xffe9cc).alpha(0.05),
        )
    };
    let (deep, near) = if p.light {
        (
            Color::srgb(0x4a3b28).alpha(0.20),
            Color::srgb(0x4a3b28).alpha(0.10),
        )
    } else {
        (Color::BLACK.alpha(0.55), Color::BLACK.alpha(0.35))
    };
    e.border_gradient(1., lit, dim)
        .shadow(28., 70., deep)
        .box_shadow(Shadow {
            x: 0.,
            y: 2.,
            blur: 8.,
            spread: 0.,
            color: near,
            inset: false,
        })
}

/// A profile's planet as a ball `d` points across, lit from above like the
/// ones in the garden.
pub fn ball(tint: Color, d: f32) -> El {
    el().size(d, d)
        .radius(d / 2.)
        .inert()
        .a11y_hidden()
        .radial_gradient(
            [0.36, 0.24],
            d * 0.86,
            [
                (0., tint.mix(Color::WHITE, 0.34)),
                (0.30, tint),
                (1., tint.mix(Color::BLACK, 0.66)),
            ],
        )
}
