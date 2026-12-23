//! The app's look beyond colour: the wallpaper, the battery saver,
//! motion preferences and the provider logo cache, in one slot,
//! `State::look`. Widgets live in `design::kit`, geometry and materials in
//! `design::styles`, timings in `design::motion`, panel chrome in
//! `design::panels`, logos in `design::brands`.
//!
//! # Public API
//!
//! Lifecycle (wired in `main.rs`):
//! - `start(s)` once from `App::init`: logo cache, folder rotation timer.
//! - `poll(s, tx) -> bool` from the app's poll: battery saver idle/wake,
//!   repaint when the palette's brightness changed.
//! - `on_focus(s, focused, tx)` from `App::on_focus`.
//! - `apply_motion(s, cx)` at the top of every view run: sets
//!   `Cx::reduced_motion` from `prefs.reduce_motion`, the OS setting and the
//!   battery saver. `motion_reduced()` reads it back for the rest of the
//!   run.
//!
//! For the workspace shell:
//! - `wallpaper_layer(s, area) -> Option<El>` and
//!   `wallpaper_layer_rounded(s, area, radius) -> Option<El>`: call it for each
//!   of `"window"`, `"conversation"`, `"sidebar"`, `"pane"` and add the result
//!   as the LAST child of that area's container (it is pinned to the
//!   container's edges, inert, and lies over the content at the chosen
//!   opacity). Only the area `prefs.wallpaper_area` names gets one.
//! - `paper_layer(s) -> Option<El>`: the paper texture, the window's last
//!   child (over the wallpaper), when Appearance → Paper texture shows it.
//! - `reshuffle(s)` when a new chat opens (a wallpaper folder moves on).
//! - `saving(s) -> bool`: pollers skip their tick while the saver is engaged.
//!
//! For the Appearance page:
//! - `reload(s)` after any wallpaper/theme preference change.
//! - `wallpaper::{AREAS, enabled}`, `paint::{SCENES, EFFECTS}` for the pickers.
//!
//! Fixtures: `fixture_wallpaper(s, size)` paints synchronously.

use rune::{Cx, El, Tx};

use super::battery::{self, BatterySaver};
use super::brands::Logos;
use super::wallpaper::{self, WallpaperState};
use crate::state::State;

#[derive(Default)]
pub struct LookState {
    pub wallpaper: WallpaperState,
    pub battery: BatterySaver,
    pub logos: Logos,
    pub paper: super::paper::PaperState,
    /// A headless fixture's preview in place of the workspace (`gallery`).
    pub preview: Option<super::gallery::Preview>,
}

/// Once, from `App::init`, before the first frame.
pub fn start(s: &mut State) {
    let handle = s.rt.handle.clone();
    s.look
        .logos
        .start(std::sync::Arc::new(move || handle.wake()));
    wallpaper::rotate(s);
}

/// From the app's poll. Returns whether visible state changed.
pub fn poll(s: &mut State, tx: &mut Tx) -> bool {
    let changed = s.look.battery.poll(tx);
    if wallpaper::stale_for(s) {
        // The repaint lands on its own; nothing visible changes yet.
        wallpaper::reload(s);
    }
    changed
}

/// The window gained or lost focus (`App::on_focus`).
pub fn on_focus(s: &mut State, focused: bool, _tx: &mut Tx) {
    s.look.battery.set_active(focused);
}

thread_local! {
    /// This view run's reduced motion, as [`apply_motion`] set it.
    static MOTION_REDUCED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static MOTION_UNWANTED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// This view run's scroll thumb inks (rest, under the pointer) and
    /// whether the palette is light, as [`apply_motion`] set them.
    /// Whether this view run frosts its floating surfaces (`Prefs::frosted_menus`).
    static FROSTED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Whether this view run lays clear glass ([`glassy`]).
    static GLASSY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static SCROLL_INK: std::cell::Cell<(rune::Color, rune::Color, bool)> =
        const { std::cell::Cell::new((rune::Color::WHITE, rune::Color::WHITE, false)) };
}

/// A floating surface's fill: `fill` on `el`, or, with Appearance → Frosted
/// menus on, most of it over a blur of what lies under the surface, so a
/// menu or popover reads as a sheet above the page rather than a hole in
/// it. How much shows and how far it blurs are tuned in `design::tune`.
pub fn frost(el: El, fill: rune::Color) -> El {
    if !FROSTED.with(std::cell::Cell::get) {
        return el.fill(fill);
    }
    let alpha = super::tune::get(&super::tune::FROST_FILL);
    el.fill(fill.alpha(fill.a * alpha))
        .backdrop_blur(super::tune::get(&super::tune::FROST_BLUR))
}

/// Whether a surface may let what is behind it through as a blur: Frosted
/// menus is on and the system does not ask for less transparency. The
/// battery saver has no say: a still page draws no frames, and glass that
/// went solid after thirty quiet seconds would flash at whoever is reading.
pub fn glassy() -> bool {
    GLASSY.with(std::cell::Cell::get)
}

/// A thin scroll bar over `viewport` (a keyed `El::scroll` column), in the
/// palette's ink: rune-kit's bar, which follows the system's "Show scroll
/// bars" setting (with a trackpad it shows only while the list scrolls), is
/// dragged by its thumb and never rebuilds the view. Call it last, on the
/// finished viewport; the wrapper takes the viewport's sizing.
#[track_caller]
pub fn scroll_bar(viewport: El) -> El {
    use rune_kit::ScrollBar;
    let (rest, hover, light) = SCROLL_INK.with(std::cell::Cell::get);
    viewport.scroll_bar_styled(
        rune_kit::ScrollBarStyle::neutral(!light)
            .thumb(rest)
            .thumb_hover(hover),
    )
}

/// Set this commit's reduced motion. Call it at the top of every view run
/// (Rune's override holds for one commit only).
pub fn apply_motion(s: &State, cx: &mut Cx<State>) {
    let reduced = battery::reduced(&s.prefs, &s.look.battery, cx.system_reduced_motion());
    MOTION_REDUCED.with(|m| m.set(reduced));
    let unwanted = battery::unwanted(&s.prefs, cx.system_reduced_motion());
    MOTION_UNWANTED.with(|m| m.set(unwanted));
    FROSTED.with(|f| f.set(s.prefs.frosted_menus));
    GLASSY.with(|g| {
        g.set(s.prefs.frosted_menus && !cx.system_reduced_transparency());
    });
    let p = &s.palette;
    SCROLL_INK.with(|i| i.set((p.text.alpha(0.24), p.text.alpha(0.44), p.light)));
    cx.reduced_motion(reduced);
}

/// Whether this view run reduces motion: the preference, the OS setting it
/// may follow, or the battery saver ([`apply_motion`] sets it first).
pub fn motion_reduced() -> bool {
    MOTION_REDUCED.with(std::cell::Cell::get)
}

/// Whether the person asked for no motion, here or in the system's settings:
/// [`motion_reduced`] without the battery saver.
pub fn motion_unwanted() -> bool {
    MOTION_UNWANTED.with(std::cell::Cell::get)
}

/// The battery saver is engaged (window in the background or idle for
/// 30 s). Pollers skip their tick while this holds.
pub fn saving(s: &State) -> bool {
    s.look.battery.saving()
}

/// Repaint the wallpaper after a preference or the palette changed.
pub fn reload(s: &mut State) {
    wallpaper::reload(s);
}

/// [`reload`] for a picture, effect or fit the person just picked: the new
/// picture crossfades in.
pub fn reload_picked(s: &mut State) {
    wallpaper::reload_picked(s);
}

/// A new chat opened: a wallpaper folder moves on to another picture.
pub fn reshuffle(s: &mut State) {
    wallpaper::reshuffle(s);
}

/// The wallpaper over `area`, when the preferences put it there. See the
/// module docs for where it goes.
pub fn wallpaper_layer(s: &State, area: &str) -> Option<El> {
    wallpaper::layer(s, area)
}

/// The paper texture over the window, when it shows (`design::paper`).
pub fn paper_layer(s: &State) -> Option<El> {
    super::paper::layer(s)
}

/// Paint the wallpaper at `size` points now (headless fixtures drop async
/// replies, so the normal background paint never lands there).
pub fn fixture_wallpaper(s: &mut State, size: (u32, u32)) {
    wallpaper::paint_blocking(s, size);
}
