//! Design system: one palette, layout numbers, fonts and the rune-kit `Kit`
//! built from them. Colours derive from one seed (`Palette::from_seed`), in
//! Rune's `Color`.
//!
//! The palette is resolved from `State::prefs` with [`resolve`] and kept in
//! `State::palette`; every view reads it from there. [`kit`] maps it onto
//! rune-kit's semantic tokens, so kit components (Button, Menu, Select,
//! TextInput, Markdown, ...) paint in the same colours as our own elements.

pub mod battery;
pub mod brands;
pub mod gallery;
pub mod kit;
pub mod look;
pub mod motion;
pub mod paint;
pub mod panels;
pub mod paper;
pub mod prefs;
pub mod space;
pub mod styles;
pub mod themes;
pub mod tune;
pub mod wallpaper;

use rune::Color;
use rune_kit::syntax::{Syntax, SyntaxTheme};
use rune_kit::{Kit, PaletteSeed};

// Layout numbers. Colors are paint; these drive layout and never depend on it.
pub const SIDEBAR_WIDTH: f32 = 296.;
/// Bounds for the dragged sidebar width.
pub const SIDEBAR_MIN_WIDTH: f32 = 220.;
pub const SIDEBAR_MAX_WIDTH: f32 = 520.;
pub const TITLEBAR_HEIGHT: f32 = rune_kit::shell::TOOLBAR_HEIGHT;
/// Room the macOS traffic lights take at the sidebar's top left. Linux
/// window managers draw their own title bar and buttons above the window,
/// so there only a margin is kept.
pub const TRAFFIC_LIGHTS_WIDTH: f32 = if cfg!(target_os = "macos") { 86. } else { 10. };
pub const STATUS_BAR_HEIGHT: f32 = 24.;
pub const SIDEBAR_CARD_MIN_HEIGHT: f32 = 72.;
pub const SIDEBAR_SLIM_HEIGHT: f32 = 42.;
pub const SIDEBAR_SEARCH_HEIGHT: f32 = 44.;
pub const SIDEBAR_TITLE_SIZE: f32 = 15.;
pub const SIDEBAR_META_SIZE: f32 = 13.;
pub const SIDEBAR_CONTROL: f32 = 32.;
// Shared shell radii. Mission Control has its own tighter panel scale.
pub const PANEL_RADIUS: f32 = 12.;
pub const CONTROL_RADIUS: f32 = 6.;
pub const ROW_RADIUS: f32 = 8.;
pub const BUBBLE_RADIUS: f32 = 16.;
/// The writing surface and sent messages, including Nova’s transcript.
pub const COMPOSER_RADIUS: f32 = 4.;
pub const ROW_HEIGHT: f32 = 34.;

pub const FONT_SANS: &str = "Space Grotesk";
pub const FONT_MONO: &str = "JetBrains Mono";
pub const FONT_DISPLAY: &str = FONT_SANS;

pub const fn display(size: f32) -> rune::TextStyle {
    rune::TextStyle::new(size, 700.)
        .family(rune::Family::Named(FONT_DISPLAY))
        .tracking(-0.032 * size)
}

/// Static weight instances from google/fonts (ofl/spacegrotesk and
/// ofl/jetbrainsmono). Display and UI share Space Grotesk.
pub const FONTS: &[&[u8]] = &[
    include_bytes!("../../assets/fonts/SpaceGrotesk-Regular.ttf"),
    include_bytes!("../../assets/fonts/SpaceGrotesk-Medium.ttf"),
    include_bytes!("../../assets/fonts/SpaceGrotesk-SemiBold.ttf"),
    include_bytes!("../../assets/fonts/SpaceGrotesk-Bold.ttf"),
    include_bytes!("../../assets/fonts/JetBrainsMono-Regular.ttf"),
    include_bytes!("../../assets/fonts/JetBrainsMono-Medium.ttf"),
    include_bytes!("../../assets/fonts/JetBrainsMono-SemiBold.ttf"),
];
/// `AppSpec::families`: (sans, mono).
pub const FAMILIES: (&str, &str) = (FONT_SANS, FONT_MONO);

/// Paint tokens, in `State::palette`.
#[derive(Clone, Copy, Debug)]
pub struct Palette {
    pub light: bool,
    /// A theme for a dark room (`ThemeSeed::night`).
    pub night: bool,
    /// Main content panel, the deepest plane.
    pub bg: Color,
    /// Shell and sidebar, one step up from `bg`.
    pub surface: Color,
    /// Opaque pills and chips.
    pub surface_raised: Color,
    pub surface_card: Color,
    pub surface_overlay: Color,
    pub hover: Color,
    pub active: Color,
    pub border: Color,
    pub border_strong: Color,
    pub text: Color,
    pub text_muted: Color,
    pub text_faint: Color,
    /// Label color on solid status fills (danger, warning, success).
    pub on_solid: Color,
    pub accent: Color,
    pub accent_strong: Color,
    pub accent_wash: Color,
    pub danger: Color,
    pub warning: Color,
    pub success: Color,
}

impl Palette {
    /// Every token from a preset's eleven seed colors.
    pub fn from_seed(t: &themes::ThemeSeed) -> Self {
        let accent = rgb(t.accent);
        let accent_strong = scale_lightness(accent, 0.85);
        let text = rgb(t.text);
        let light = t.is_light();
        // Lines are ink on light paper and light on dark glass.
        let line = if light { Color::BLACK } else { Color::WHITE };
        Self {
            light,
            night: t.night(),
            bg: rgb(t.bg),
            surface: rgb(t.shell),
            surface_raised: rgb(t.raised),
            surface_card: rgb(t.card),
            surface_overlay: if light {
                rgb(t.card)
            } else {
                lift(rgb(t.card), 0.035)
            },
            hover: text.alpha(if light { 0.055 } else { 0.07 }),
            active: text.alpha(if light { 0.085 } else { 0.11 }),
            border: line.alpha(if light { 0.09 } else { 0.08 }),
            border_strong: line.alpha(if light { 0.16 } else { 0.14 }),
            text,
            text_muted: rgb(t.muted),
            text_faint: rgb(t.faint),
            on_solid: rgb(t.card),
            accent,
            accent_strong,
            accent_wash: accent_strong.alpha(if light { 0.12 } else { 0.18 }),
            danger: rgb(t.danger),
            warning: rgb(t.warning),
            success: rgb(t.success),
        }
    }

    /// Label color on an accent fill: dark ink on bright accents.
    pub fn on_accent(&self) -> Color {
        on_fill(self.accent)
    }
}

/// Whether the scheme resolves to dark, given the system appearance
/// (`Cx::system_dark`, or `Env::system_dark` in `poll`).
pub fn scheme_is_dark(prefs: &prefs::Prefs, system_dark: bool) -> bool {
    match prefs.scheme.as_str() {
        "light" => false,
        "system" => system_dark,
        _ => true,
    }
}

/// The palette the preferences ask for: the scheme's theme, then the accent
/// preset over it.
pub fn resolve(prefs: &prefs::Prefs, system_dark: bool) -> Palette {
    let dark = scheme_is_dark(prefs, system_dark);
    let seed = if dark {
        themes::find_for(&prefs.theme, false)
    } else {
        themes::find_for(&prefs.light_theme, true)
    };
    let mut p = Palette::from_seed(seed);
    if let Some((_, _, on_dark, on_light)) =
        themes::ACCENTS.iter().find(|(id, ..)| *id == prefs.accent)
    {
        p.accent = rgb(if p.light { *on_light } else { *on_dark });
        p.accent_strong = scale_lightness(p.accent, 0.85);
        p.accent_wash = p.accent_strong.alpha(if p.light { 0.12 } else { 0.18 });
    }
    p
}

/// rune-kit's tokens from our palette, so kit components match our own
/// elements. Build it once per view run (it is cheap) and pass `&Kit` down.
pub fn kit(p: &Palette) -> Kit {
    let mut k = Kit::from_palette(PaletteSeed {
        bg: p.bg,
        fg: p.text,
        accent: p.accent,
    });
    let c = &mut k.c;
    c.text_base = p.text;
    c.text_muted = p.text_muted;
    c.text_faint = p.text_faint;
    c.text_accent = p.accent;
    c.bg_accent = p.accent;
    // The primary action is monochrome: rune-kit's Submit and Contrast
    // buttons (and contrast icon buttons) are the text colour as a plate
    // with the panel's ink, as the composer's Send. The accent is kept for
    // state (focus, selection, a running turn), not for buttons.
    c.bg_contrast = p.text;
    c.bg_icon_button_contrast = p.text;
    c.text_contrast = p.bg;
    c.icon_contrast = p.bg;
    c.submit_fg = p.bg;
    c.submit_icon = p.bg;
    // A checked switch is an accent track under a text-coloured knob; where
    // the theme's accent is its text colour (the monochrome themes) the
    // knob takes the ink that reads on the accent instead.
    if contrast(p.text, p.accent) < 3. {
        c.knob_on = p.on_accent();
    }
    // A night theme's layers (code blocks, wells) are its own warm card
    // steps; rune-kit would tint them with the text's chroma and lift the
    // darkest to its floor.
    if p.night {
        c.layer_01 = p.surface_card;
        c.layer_02 = p.surface_raised;
        c.layer_03 = lift(p.surface_raised, 0.03);
        c.layer_04 = lift(p.surface_raised, 0.06);
    }
    k.radius.sm = CONTROL_RADIUS;
    // rune-kit's components (buttons, inputs, menus, selects) follow
    // Appearance → UI font size with the app's own text; code stays put.
    let ty = &mut k.ty;
    for style in [
        &mut ty.ui,
        &mut ty.ui_medium,
        &mut ty.ui_compact,
        &mut ty.small,
        &mut ty.small_medium,
        &mut ty.body,
        &mut ty.body_medium,
        &mut ty.text_small,
        &mut ty.text_small_medium,
        &mut ty.text_xsmall,
        &mut ty.text_xsmall_medium,
    ] {
        *style = styles::scaled(*style);
    }
    k
}

/// Syntax colours for a night theme: rune-kit's token kinds kept apart by
/// hue, but every hue warm (clay, apricot, amber, khaki, sage) at one soft
/// lightness and low chroma, so code reads like the prose around it. `None`
/// for other themes, which keep rune-kit's own.
pub fn syntax_colors(p: &Palette) -> Option<Vec<(Syntax, Color)>> {
    if !p.night {
        return None;
    }
    let l = p.text.to_oklab()[0] - 0.07;
    let paint = |h: f32| rune::oklch(l, 0.065, h);
    Some(vec![
        (Syntax::Keyword, paint(32.)),
        (Syntax::String, paint(118.)),
        (Syntax::Number, paint(72.)),
        (Syntax::Type, paint(95.)),
        (Syntax::Function, paint(55.)),
        (Syntax::Property, paint(42.)),
        (Syntax::Heading, paint(32.)),
        (Syntax::Link, paint(72.)),
        (Syntax::Regex, paint(105.)),
        (Syntax::Attribute, paint(62.)),
        (Syntax::Inserted, p.success),
        (Syntax::Deleted, p.danger),
    ])
}

/// rune-kit's syntax theme with the palette's night colours over it.
pub fn syntax_theme(p: &Palette, k: &Kit) -> SyntaxTheme {
    let mut theme = SyntaxTheme::from_kit(k);
    for (kind, c) in syntax_colors(p).into_iter().flatten() {
        theme = theme.with(kind, c);
    }
    theme
}

/// `0xRRGGBB` as a Rune colour.
pub fn rgb(rgb: u32) -> Color {
    rune::color::hex(&format!("#{rgb:06x}")).unwrap_or(Color::BLACK)
}

/// Lighter by `by` of OKLab lightness (0..1).
pub fn lift(c: Color, by: f32) -> Color {
    let [l, a, b, alpha] = c.to_oklab();
    Color::from_oklab([(l + by).min(1.), a, b, alpha])
}

/// OKLab lightness times `k`.
pub fn scale_lightness(c: Color, k: f32) -> Color {
    let [l, a, b, alpha] = c.to_oklab();
    Color::from_oklab([l * k, a, b, alpha])
}

/// WCAG contrast ratio of two opaque colours.
pub fn contrast(a: Color, b: Color) -> f32 {
    let (a, b) = (a.luminance(), b.luminance());
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// Dark ink or white on a fill, whichever reads better on it.
pub fn on_fill(fill: Color) -> Color {
    let ink = rgb(0x0f0f10);
    if contrast(fill, ink) >= contrast(fill, Color::WHITE) {
        ink
    } else {
        Color::WHITE
    }
}

#[test]
fn bundled_typefaces_shape_without_fallback() {
    use rune::{Family, TextStyle, text::TextSystem};

    let mut system = TextSystem::new(FONTS, FAMILIES);
    assert_eq!(display(16.).family, Family::Named("Space Grotesk"));
    assert_eq!(display(16.).weight, 700.);
    let title = system.layout_rich("Nova 0123456789", &[], display(16.), 1., None);
    let mut runs = title.lines().flat_map(|line| line.runs());
    let first = runs.next().expect("display title shaped");
    assert!(first.font().data.as_ref() == FONTS[3]);
    let mut faces = FONTS.iter();
    for (family, name, weights) in [
        (Family::Sans, "Space Grotesk", &[400, 500, 600, 700][..]),
        (Family::Mono, "JetBrains Mono", &[400, 500, 600][..]),
    ] {
        assert_eq!(system.resolved_family(family).as_deref(), Some(name));
        for &weight in weights {
            let style = TextStyle::new(16., weight as f32).family(family);
            let layout = system.layout_rich("Nova 0123456789", &[], style, 1., None);
            let expected = *faces.next().expect("every style has its own bundled face");
            for run in layout.lines().flat_map(|line| line.runs()) {
                assert!(run.font().data.as_ref() == expected, "{name} {weight}");
            }
        }
    }
}
