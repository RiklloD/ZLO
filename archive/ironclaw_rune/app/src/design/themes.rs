//! Theme presets: IronClaw's own pair plus a short, curated list of
//! Zeron's built-in themes (MIT, see `THIRD_PARTY_NOTICES.md`) and popular
//! editor palettes, nine flat themes taken from a set of textured
//! gradients, and Lamplight, a warm late-night theme. The editor ones keep
//! the sidebar a step darker than the content. The dark gradient themes
//! and Lamplight share a single plane.
//! [`super::Palette::from_seed`] derives every other token from these eleven
//! colors.

pub struct ThemeSeed {
    pub id: &'static str,
    pub name: &'static str,
    pub bg: u32,
    pub shell: u32,
    pub raised: u32,
    pub card: u32,
    pub text: u32,
    pub muted: u32,
    pub faint: u32,
    pub accent: u32,
    pub danger: u32,
    pub warning: u32,
    pub success: u32,
}

pub const DEFAULT_THEME: &str = "ironclaw";
pub const DEFAULT_LIGHT_THEME: &str = "ironclaw-light";

macro_rules! seeds {
    ($($id:literal $name:literal $bg:literal $shell:literal $raised:literal $card:literal
       $text:literal $muted:literal $faint:literal $accent:literal $danger:literal
       $warning:literal $success:literal;)*) => {
        pub const THEMES: &[ThemeSeed] = &[$(ThemeSeed {
            id: $id, name: $name, bg: $bg, shell: $shell, raised: $raised, card: $card,
            text: $text, muted: $muted, faint: $faint, accent: $accent, danger: $danger,
            warning: $warning, success: $success,
        }),*];
    };
}

seeds! {
    // Soot & Lunar Bronze (dark) and Alabaster & Bronze (light).
    // Signal hierarchy: red = broken/buggy, pale lime = waiting on you,
    // whitish/platinum = on track (running, unread results, idle).
    // Structural lunar bronze stays on orbital rings, dials, and quote rules.
    "ironclaw" "ZLO" 0x0f0f0f 0x161615 0x242321 0x1a1a19 0xf2f2f0 0x9e9a94 0x75706a 0xdafa9c 0xe86f5b 0xdafa9c 0xded8d0;
    "ironclaw-light" "ZLO Light" 0xf5f4f0 0xefede7 0xe3e0d8 0xfcfbf8 0x141413 0x524f49 0x6f6a61 0x3d5c06 0xb03025 0x3d5c06 0x504a43;
    // Dark, from Zeron (MIT) and each project's published palette.
    "zeron-dark" "Zeron Dark" 0x111113 0x080808 0x2c2c30 0x18181b 0xe8e8ea 0xa9a9ae 0x85858a 0x8b7cf6 0xf87171 0xfacc15 0x34d399;
    "catppuccin-mocha" "Catppuccin Mocha" 0x1e1e2e 0x181825 0x313244 0x242436 0xcdd6f4 0xa6adc8 0x9399b2 0xcba6f7 0xf38ba8 0xf9e2af 0xa6e3a1;
    "tokyo-night" "Tokyo Night" 0x1a1b26 0x16161e 0x292e42 0x1f2335 0xc0caf5 0x9aa5ce 0x7f87ad 0x7aa2f7 0xf7768e 0xe0af68 0x9ece6a;
    "rose-pine" "Rosé Pine" 0x191724 0x14121d 0x26233a 0x1f1d2e 0xe0def4 0x908caa 0x6e6a86 0xc4a7e7 0xeb6f92 0xf6c177 0x9ccfd8;
    "kanagawa-wave" "Kanagawa Wave" 0x1f1f28 0x16161d 0x363646 0x2a2a37 0xdcd7ba 0xc8c093 0x727169 0x7e9cd8 0xe46876 0xe6c384 0x98bb6c;
    "nord" "Nord" 0x2e3440 0x292e39 0x434c5e 0x3b4252 0xd8dee9 0xaeb6c4 0x7f899b 0x88c0d0 0xbf616a 0xebcb8b 0xa3be8c;
    // Textured gradients (Damir Sokolovsky's set), one theme per gradient,
    // flat: the gradient's stops become the planes, never a painted
    // gradient. Dark ones are one plane, as IronClaw's own: panel and
    // sidebar are the darkest stop, cards and chips step up in OKLab
    // lightness toward the next stop so they keep its hue. Text, accent and
    // the muted line are stops where those read (muted at least 4.5:1,
    // faint 3:1 on the panel); otherwise they are mixed in OKLab from the
    // stops, never a colour from outside the gradient. Monochrome ones
    // (Cedar Smoke, Moon Haze) take their brightest stop as the accent.
    // Status colours are toned to each palette.
    //
    // Cedar Smoke: #1E1A17 #3A312A #685B50 #A09487 #CFC6BA.
    "cedar-smoke" "Cedar Smoke" 0x1e1a17 0x1e1a17 0x312a24 0x26211c 0xcfc6ba 0xa09487 0x746b61 0xcfc6ba 0xd9826f 0xd6b06c 0xa3b78c;
    // Moon Haze: #3A404E #A19D98 #E2D8C7 #747883 #232836; cream on night.
    "moon-haze" "Moon Haze" 0x232836 0x232836 0x343a48 0x2a2f3e 0xe2d8c7 0xa19d98 0x747984 0xe2d8c7 0xe38c8c 0xe2bf8a 0xa3c4a4;
    // Lantern Dusk: #28344F #65637A #C1AC9A #BDA6A3 #8E939E; the lantern's
    // beige is the accent, the grey stop lifted is the muted line.
    "lantern-dusk" "Lantern Dusk" 0x28344f 0x28344f 0x3f465f 0x323b56 0xe6ddd6 0xa4a8b3 0x7f8694 0xc1ac9a 0xeb8e8b 0xe6bd7e 0xa2c6a8;
    // Tottori Dunes: #1A2B4A #476285 #B2B4AF #CCA371 #A9733F; sand on sea.
    "tottori-dunes" "Tottori Dunes" 0x1a2b4a 0x1a2b4a 0x293e5e 0x203353 0xd8d9d6 0xb2b4af 0x6e7e92 0xcca371 0xec8576 0xe8bf5e 0x94c79f;
    // Autumn Ridge: #24160F #5D2E1C #A45631 #D38D5C #EAC08C; copper accent,
    // the gold stop is the warning.
    "autumn-ridge" "Autumn Ridge" 0x24160f 0x24160f 0x392519 0x2d1d14 0xf6e3cc 0xb39169 0x82664a 0xd38d5c 0xef7e6c 0xeac08c 0xafc58b;
    // Red Horizon: #0C0B0C #7A2621 #D7585E #EEB0BD #C2C6CD; silver text,
    // the red kept for the accent alone.
    "red-horizon" "Red Horizon" 0x0c0b0c 0x0c0b0c 0x1e1a1a 0x141112 0xc2c6cd 0x92959a 0x626467 0xd7585e 0xff7f63 0xf2c36d 0x8fd1a1;
    // Lamplight: a late-night theme for a dark room, after e-ink and
    // HyperOS's paper reading mode. Every colour leans warm (blue is the
    // lowest channel in each), as amber light keeps the eye dark-adapted.
    // The panel is a soft warm charcoal, not black: light text on black
    // haloes, worst for astigmatic eyes, and a lit room's worth of black
    // makes the pupil swing between panel and text. The text is dimmed
    // parchment at about 9.5:1 (WCAG AAA is 7:1; ZLO's own is about 19:1)
    // and the accent and status colours are low in chroma. Its syntax
    // colours are warm too, and it lays the paper grain over the window
    // unless Appearance turns that off (`ThemeSeed::night`).
    "lamplight" "Lamplight" 0x191512 0x191512 0x2c2620 0x211c18 0xc9baa0 0x9a8b76 0x76695a 0xc99b66 0xd98f7a 0xcdae6e 0xa6b083;
    // Light.
    "zeron-light" "Zeron Light" 0xffffff 0xf3f3f5 0xededf0 0xffffff 0x303035 0x62626a 0x797981 0x5b43e8 0xdc2626 0xa16207 0x15803d;
    "catppuccin-latte" "Catppuccin Latte" 0xeff1f5 0xe6e9ef 0xdce0e8 0xf7f8fa 0x4c4f69 0x5c5f77 0x6c6f85 0x8839ef 0xd20f39 0xdf8e1d 0x40a02b;
    "rose-pine-dawn" "Rosé Pine Dawn" 0xfaf4ed 0xf2e9e1 0xdfdad9 0xfffaf3 0x575279 0x797593 0x9893a5 0x907aa9 0xb4637a 0xea9d34 0x56949f;
    "github-light" "GitHub Light" 0xffffff 0xf6f8fa 0xd0d7de 0xffffff 0x1f2328 0x656d76 0x818b98 0x0969da 0xcf222e 0x9a6700 0x1a7f37;
    "flexoki-light" "Flexoki Light" 0xfffcf0 0xf2f0e5 0xe6e4d9 0xfffef8 0x100f0f 0x6f6e69 0x878580 0x24837b 0xaf3029 0xad8301 0x66800b;
    // Textured gradients, light: the palest stop is the sidebar, the panel
    // and cards are it lifted toward white, chips step toward the next stop
    // and the ink is the darkest stop, as IronClaw Light's paper.
    //
    // Moss Light: #DFE3D3 #A6B79C #5D765D #223225 #090D0A; moss accent.
    "moss-light" "Moss Light" 0xf0f2eb 0xdfe3d3 0xd0d7c4 0xf9f9f6 0x090d0a 0x586458 0x70856f 0x5d765d 0xa94135 0x885a00 0x357038;
    // Fuji Morning: #F4EAE2 #ECC8B8 #C0B7BE #7989A7 #3E5079; peach chips,
    // indigo accent, its wash lands on the lilac stop.
    "fuji-morning" "Fuji Morning" 0xfaf6f2 0xf4eae2 0xf0dace 0xfdfbf9 0x1f293e 0x536488 0x7987a3 0x3e5079 0xb5443d 0x945f05 0x397652;
    // Snow Country: #D6DADF #C7CDD4 #9BA2AC #59606B #252A32; monochrome,
    // the ink is the accent.
    "snow-country" "Snow Country" 0xeceef1 0xd6dadf 0xc7cdd4 0xf7f8f9 0x252a32 0x585f6a 0x767b84 0x252a32 0xb03027 0x845500 0x236b3f;
}

impl ThemeSeed {
    /// A theme made for a dark room: warm syntax colours and the paper
    /// grain by default (Appearance → Paper texture → Auto).
    pub fn night(&self) -> bool {
        self.id == "lamplight"
    }

    pub fn is_light(&self) -> bool {
        // Relative luminance of the background, coarse but enough to sort.
        let (r, g, b) = (self.bg >> 16 & 0xff, self.bg >> 8 & 0xff, self.bg & 0xff);
        (r * 299 + g * 587 + b * 114) / 1000 > 128
    }
}

/// Zeron's accent presets: (id, name, on dark, on light).
pub const ACCENTS: [(&str, &str, u32, u32); 7] = [
    ("zeron", "Violet", 0x8b7cf6, 0x5b43e8),
    ("orange", "Orange", 0xfb923c, 0xc2410c),
    ("amber", "Amber", 0xfbbf24, 0xa16207),
    ("green", "Green", 0x4ade80, 0x15803d),
    ("cyan", "Cyan", 0x22d3ee, 0x0e7490),
    ("blue", "Blue", 0x60a5fa, 0x2563eb),
    ("pink", "Pink", 0xf472b6, 0xbe185d),
];

pub fn find(id: &str) -> &'static ThemeSeed {
    THEMES.iter().find(|t| t.id == id).unwrap_or(&THEMES[0])
}

/// The theme for one side of the scheme. An id from the old, longer list
/// (or one of the wrong brightness) falls back to IronClaw's own, so old
/// preference files migrate on their own.
pub fn find_for(id: &str, light: bool) -> &'static ThemeSeed {
    THEMES
        .iter()
        .find(|t| t.id == id && t.is_light() == light)
        .unwrap_or_else(|| {
            find(if light {
                DEFAULT_LIGHT_THEME
            } else {
                DEFAULT_THEME
            })
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// WCAG contrast ratio of two `0xRRGGBB` colours.
    fn contrast(a: u32, b: u32) -> f32 {
        let luminance = |c: u32| {
            let ch = |v: u32| {
                let v = v as f32 / 255.;
                if v <= 0.04045 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * ch(c >> 16 & 0xff) + 0.7152 * ch(c >> 8 & 0xff) + 0.0722 * ch(c & 0xff)
        };
        let (x, y) = (luminance(a), luminance(b));
        (x.max(y) + 0.05) / (x.min(y) + 0.05)
    }

    const DARK: [&str; 7] = [
        DEFAULT_THEME,
        "cedar-smoke",
        "moon-haze",
        "lantern-dusk",
        "tottori-dunes",
        "autumn-ridge",
        "red-horizon",
    ];
    const LIGHT: [&str; 4] = [
        DEFAULT_LIGHT_THEME,
        "moss-light",
        "fuji-morning",
        "snow-country",
    ];

    #[test]
    fn gradient_themes_sit_on_their_side_and_stay_readable() {
        for (ids, light) in [(&DARK[..], false), (&LIGHT[..], true)] {
            for id in ids {
                let t = find_for(id, light);
                assert_eq!(
                    t.id,
                    *id,
                    "{id} must be offered as a {} theme",
                    if light { "light" } else { "dark" }
                );
                assert!(contrast(t.bg, t.text) >= 9., "{id}: body text");
                assert!(contrast(t.bg, t.accent) >= 3., "{id}: accent");
                // Every surface text sits on: the panel, the sidebar, cards.
                for (surface, name) in [(t.bg, "panel"), (t.shell, "sidebar"), (t.card, "card")] {
                    assert!(contrast(surface, t.text) >= 7., "{id}: text on {name}");
                    assert!(contrast(surface, t.muted) >= 4.5, "{id}: muted on {name}");
                    assert!(contrast(surface, t.faint) >= 3., "{id}: faint on {name}");
                    for status in [t.danger, t.warning, t.success] {
                        assert!(
                            contrast(surface, status) >= 4.5,
                            "{id}: status {status:06x} on {name}"
                        );
                    }
                }
                // Labels on accent fills (unread count) and the checked
                // switch's knob over its accent track (`design::kit`).
                let p = super::super::Palette::from_seed(t);
                assert!(
                    super::super::contrast(p.accent, p.on_accent()) >= 4.5,
                    "{id}: label on accent"
                );
                let kit = super::super::kit(&p);
                assert!(
                    super::super::contrast(kit.c.bg_accent, kit.c.knob_on) >= 3.,
                    "{id}: checked switch knob"
                );
                if light {
                    let off = super::super::contrast(kit.c.knob, p.bg);
                    assert!(off < 2., "{id}: a dark knob on a switch that is off");
                }
            }
        }
    }

    #[test]
    fn lamplight_is_warm_and_soft() {
        let t = find_for("lamplight", false);
        assert_eq!(t.id, "lamplight");
        assert!(t.night());
        // Comfortably readable, well short of white on black.
        let body = contrast(t.bg, t.text);
        assert!((8. ..=10.5).contains(&body), "body text at {body:.1}:1");
        // Not black: the panel sits a step above it.
        assert!(contrast(t.bg, 0x000000) >= 1.15, "panel too close to black");
        for c in [
            t.bg, t.shell, t.raised, t.card, t.text, t.muted, t.faint, t.accent, t.danger,
            t.warning, t.success,
        ] {
            let (r, g, b) = (c >> 16 & 0xff, c >> 8 & 0xff, c & 0xff);
            assert!(b < r && b < g, "{c:06x} leans blue");
        }
        for (surface, name) in [(t.bg, "panel"), (t.card, "card")] {
            assert!(contrast(surface, t.text) >= 7., "text on {name}");
            assert!(contrast(surface, t.muted) >= 4.5, "muted on {name}");
            assert!(contrast(surface, t.faint) >= 3., "faint on {name}");
            for status in [t.accent, t.danger, t.warning, t.success] {
                assert!(contrast(surface, status) >= 4.5, "{status:06x} on {name}");
            }
        }
        let p = super::super::Palette::from_seed(t);
        assert!(super::super::contrast(p.accent, p.on_accent()) >= 4.5);
        // Warm syntax: no token colour leans blue either.
        let syntax = super::super::syntax_colors(&p).expect("night themes colour syntax");
        for (kind, c) in syntax {
            assert!(c.b <= c.r && c.b <= c.g, "{kind:?} leans blue");
            assert!(
                super::super::contrast(p.surface_card, c) >= 4.5,
                "{kind:?} on card"
            );
        }
        let plain = super::super::Palette::from_seed(find("ironclaw"));
        assert!(super::super::syntax_colors(&plain).is_none());
    }

    #[test]
    fn theme_ids_are_unique() {
        let mut ids: Vec<_> = THEMES.iter().map(|t| t.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), THEMES.len());
    }
}
