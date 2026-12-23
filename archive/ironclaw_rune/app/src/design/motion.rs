//! Motion catalog, adapted from Zeron's `motion.rs` (MIT): the timings and
//! curves every area animates on, as Rune curves and springs, plus the few
//! helpers Rune does not already have (the working-word vocabulary, elapsed-time labels, a
//! premultiplied colour mix).
//!
//! Reduced motion (the battery saver, `prefs.reduce_motion`) is one switch
//! for all of it: `look::apply_motion` sets `Cx::reduced_motion`, under which
//! travel snaps, loops hold their resting pose and colours take a short fade.

use rune::{Color, Curve, Easing, Haptic, ImpactStrength, Spring, SpringPair, Transition, Tx};

use super::tune;

// ---- Curves -------------------------------------------------------------

/// Tailwind's `transition-colors` curve.
pub const TAILWIND: Easing = Easing::cubic(0.4, 0., 0.2, 1.);

// ---- Zeron's transcript timings (crates/ui/src/transcript.rs, MIT) -------

/// The working glyph's wave period.
pub const GRADIENT_SPIN_MS: u64 = 750;
// ---- Springs for rows, pills and the composer dock ----------------------

/// A resorted row settling in its new place.
pub const ROW_RESORT: Spring = Spring::new(0.26, 0.0);
/// `El::matched` id both composers carry, so the new-thread composer flies to
/// the chat's dock on the first message and back. Put
/// `.matched(COMPOSER_MATCH).motion(dock())` on the hero and docked composer
/// cards; Rune animates frame, radius and fill between them.
pub const COMPOSER_MATCH: &str = "composer";

/// The composers' `El::matched` id in flight generation `generation`
/// (`WorkspaceState::dock_flight`): [`COMPOSER_MATCH`] plus the generation,
/// which a thread switch bumps so one docked composer never flies onto the
/// next at the same rect.
pub fn composer_match(generation: u64) -> String {
    format!("{COMPOSER_MATCH}:{generation}")
}

// ---- Press, hover and selection, as the tuning panel has them ------------
//
// Each reads its knob (`design::tune`, where the defaults live), so a value
// moved in the panel reaches every call site on the next view run.

/// How far a control shrinks while a press on it is held (`El::press_scale`),
/// as iOS and macOS buttons do. For buttons, chips, toggles, icon buttons:
/// `.on_press(..).press_scale(motion::press())`. Layout and hit testing keep
/// the resting size; Reduce Motion turns it off.
pub fn press() -> f32 {
    tune::get(&tune::PRESS)
}
/// [`press`] for large surfaces (cards, full-width rows), which read as
/// pressed at a smaller travel.
pub fn press_card() -> f32 {
    tune::get(&tune::PRESS_CARD)
}
/// The hover wash's fade (`Style::hover`), for helpers that only have a
/// palette: `.hover_motion(motion::hover(), motion::hover())`.
pub fn hover() -> Curve {
    Curve::tween(tune::get(&tune::HOVER), TAILWIND)
}
/// Sliding selections and toggled fills (`Style::slide`), for helpers that
/// only have a palette: `.motion(motion::slide())`.
pub fn slide() -> Spring {
    Spring::new(tune::get(&tune::SLIDE), 0.0)
}
/// A `rune_kit::RollingText` figure rolling to its new value without the
/// kit's overshoot: `RollingText::new(..).spring(motion::roll())`. Only for
/// figures that change on events (a count, a total), never on a clock.
pub fn roll() -> Spring {
    Spring::new(tune::get(&tune::ROLL), 0.0)
}
/// Segmented-control highlight slide: Zeron's 150 ms tab slide.
pub fn tab_slide() -> Spring {
    Spring::new(tune::get(&tune::TAB_SLIDE), 0.0)
}
/// A resorted row settling in its new place ([`ROW_RESORT`] is its default,
/// for `const` contexts).
pub fn row_resort() -> Spring {
    Spring::new(tune::get(&tune::ROW_RESORT), 0.0)
}
/// A selection pill moving between tabs or rows.
pub fn pill() -> Spring {
    Spring::new(tune::get(&tune::PILL), tune::get(&tune::PILL_BOUNCE))
}
/// The composer reaching its dock.
pub fn dock() -> Spring {
    Spring::new(tune::get(&tune::DOCK), tune::get(&tune::DOCK_BOUNCE))
}
/// Popovers and menus: a hair under critical, settles without a wobble.
pub fn pop_spring() -> Spring {
    Spring::new(tune::get(&tune::POP), tune::get(&tune::POP_BOUNCE))
}

// ---- Presence transitions ------

/// Popover and menu entrance: fades in and grows from a hair smaller while
/// travelling `from` points toward its resting place (negative starts above
/// it, for a menu dropping from its trigger; positive below, for one rising
/// over the composer; `0.` grows in place), on the style's pop spring (a
/// hair under critical, settles without a wobble). The exit runs on a
/// spring 60 % as long. Put it on the floating surface itself:
/// `card.transition(motion::pop(-6.))`. It plays only on commits an input
/// caused (Rune applies others at once).
pub fn pop(from: f32) -> Transition {
    Transition::opacity()
        .combined(Transition::scale(tune::get(&tune::POP_SCALE)))
        .combined(Transition::offset(0., from))
        .springs(SpringPair::with_exit_ratio(pop_spring(), 0.6))
}

/// A banner, error or notice line arriving in a column: wipes open from its
/// top edge and fades, leaving faster. `line.transition(motion::reveal())`;
/// key the line at the call site when its siblings come and go.
pub fn reveal() -> Transition {
    Transition::reveal(rune::Edge::Top)
        .combined(Transition::opacity())
        .springs(SpringPair::with_exit_ratio(
            Spring::new(tune::get(&tune::BANNER), 0.0),
            0.7,
        ))
}

/// A quiet in-place fade for content swapping with a placeholder (a
/// spinner giving way to its list, an empty line): in on the style's
/// slide, out faster. `el.transition(motion::fade())`.
pub fn fade() -> Transition {
    Transition::opacity().springs(SpringPair::with_exit_ratio(slide(), 0.6))
}

/// A small glyph popping in and out (a `⌘1` keycap while ⌘ is held, a
/// check replacing a copy icon, a star): fades and grows from 80 %, out
/// faster. `badge.transition(motion::glyph_pop())`.
pub fn glyph_pop() -> Transition {
    Transition::scale(0.8)
        .allow_small_scale()
        .springs(SpringPair::new(
            Spring::new(0.14, 0.0),
            Spring::new(0.09, 0.0),
        ))
}

/// The spring a theme, scheme or accent change morphs every colour on.
pub const COLOR_MORPH: Spring = rune::tok::motion::CALM;

/// Make the commit in `tx` morph every colour in the window (a light ↔ dark
/// switch, a theme or accent pick) instead of flashing to the new palette:
/// call it in the handler that changes the palette,
/// `motion::color_morph(tx); s.palette = ..`. It also asks for an animated
/// commit, so it works from native menu items and `jobs` callbacks too.
/// Reduce Motion shortens it to a brief fade (Rune's rule for colours).
pub fn color_morph(tx: &mut Tx) {
    tx.animated();
    tx.color_motion(COLOR_MORPH);
}

// ---- Haptics ------------------------------------------------------------

/// A trackpad tick for a value that moved one step under the hand: a
/// segment picked, a slider crossing a stop. Rune drops repeats inside
/// 30 ms and the system's own haptics setting decides whether it is felt;
/// off macOS it does nothing.
pub fn tick(tx: &mut Tx) {
    tx.haptic(Haptic::Selection);
}

/// A trackpad bump for something that landed or lined up: a dragged thread
/// reaching a place it can drop, a pane's edge meeting its limit, a drop.
pub fn snap(tx: &mut Tx) {
    tx.haptic(Haptic::Impact(ImpactStrength::Light));
}

// ---- The working glyph and vocabulary -----------------------------------

/// Gradient-spin cell opacity at local phase `t`: full at the cycle start,
/// down to `dim` by 45 %, resting there until 92 %, then back to full.
pub fn gspin_opacity(t: f32, dim: f32) -> f32 {
    let t = t.rem_euclid(1.);
    if t < 0.45 {
        lerp(1., dim, t / 0.45)
    } else if t < 0.92 {
        dim
    } else {
        lerp(dim, 1., (t - 0.92) / 0.08)
    }
}

/// [`gspin_opacity`] at dim 0.1 as `rune::Cycle` stops.
pub const GSPIN_STOPS: &[(f32, f32)] = &[(0., 1.), (0.45, 0.1), (0.92, 0.1), (1., 1.)];

pub fn lerp(from: f32, to: f32, t: f32) -> f32 {
    from + (to - from) * t
}

/// Blend two colours the way a browser transitions them: premultiplied
/// alpha, so a wash fading in from transparent brightens without passing
/// through grey. For static blends in a view (a hover-mixed ink); animated
/// colours are Rune's job.
pub fn mix(from: Color, to: Color, t: f32) -> Color {
    let t = t.clamp(0., 1.);
    if t <= 0. {
        return from;
    }
    if t >= 1. {
        return to;
    }
    let a = lerp(from.a, to.a, t);
    if a <= f32::EPSILON {
        return to.alpha(0.);
    }
    let ch = |f: f32, g: f32| lerp(f * from.a, g * to.a, t) / a;
    Color {
        r: ch(from.r, to.r),
        g: ch(from.g, to.g),
        b: ch(from.b, to.b),
        a,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gspin_stops_match_the_curve() {
        for &(t, v) in GSPIN_STOPS {
            assert!((gspin_opacity(t.min(0.9999), 0.1) - v).abs() < 0.02 || t == 1.);
        }
    }

    #[test]
    fn a_wash_fading_in_keeps_its_colour() {
        let w = Color::WHITE;
        let m = mix(w.alpha(0.), w, 0.5);
        assert!((m.r - 1.).abs() < 1e-5 && (m.a - 0.5).abs() < 1e-5);
    }
}
