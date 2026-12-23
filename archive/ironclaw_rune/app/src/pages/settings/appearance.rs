//! Settings → Appearance, laid out after Zeron's page
//! (`crates/ui/src/settings/appearance.rs`, MIT), one decision per row: the
//! color scheme, a theme for each side of it, an accent, then the new-chat
//! wallpaper and its effect, motion and layout. All client-side preferences
//! (`design::prefs`), applied live through `State::update_prefs`.

use rune::{Color, Cursor, El, FileDialogOptions, Tx, col, el, row};
use rune_kit::{Kit, Select, SelectAppearance};

use crate::design::look;
use crate::design::prefs::Wallpaper;
use crate::design::{Palette, motion, rgb, themes};
use crate::icons;
use crate::pages::common::{glyph, group_header, label, rows_card, setting_row, switch};
use crate::state::State;

const CARD_HEIGHT: f32 = 148.;
const CARD_RADIUS: f32 = 6.;
/// The gap between the scheme cards.
const CARD_GAP: f32 = 16.;
/// An accent swatch's size and the gap between swatches.
const SWATCH: f32 = 30.;
const SWATCH_GAP: f32 = 8.;

/// The schemes in card order, with the pref value each sets.
const SCHEMES: [&str; 3] = ["system", "light", "dark"];

/// A small painting of the app in palette `p`: sidebar, a selected row, a
/// message, some answer lines and the composer pill.
///
/// Every part is keyed, so a theme or accent pick (`motion::color_morph`)
/// morphs each one to its new colour in place rather than the painting
/// being rebuilt.
fn preview(p: Palette) -> El {
    let line = |key: &'static str, w: f32, c: Color| el().key(key).h(4.).w(w).radius(2.).fill(c);
    row()
        .key("preview")
        .w_full()
        .h_full()
        .fill(p.surface)
        .child(
            col()
                .key("preview-sidebar")
                .w(54.)
                .h_full()
                .padding(7.)
                .gap(6.)
                .child(row().key("lights").gap(3.).pb(2.).children(
                    [0xff5f57u32, 0xfebc2e, 0x28c840].map(|c| {
                        el().key(format!("light-{c:x}"))
                            .size(5., 5.)
                            .radius(2.5)
                            .fill(rgb(c))
                    }),
                ))
                .child(line("side-1", 30., p.text_faint))
                .child(
                    row()
                        .key("side-active")
                        .padding(3.)
                        .radius(4.)
                        .fill(p.active)
                        .child(line("side-active-line", 28., p.text)),
                )
                .child(line("side-2", 24., p.text_faint))
                .child(line("side-3", 32., p.text_faint)),
        )
        .child(
            col()
                .key("preview-chat")
                .grow(1.0)
                .min_w(0.)
                .h_full()
                .my(5.)
                .mr(5.)
                .radius(4.)
                .fill(p.bg)
                .padding(8.)
                .gap(6.)
                .child(
                    row().key("message").w_full().justify_end().child(
                        row()
                            .key("bubble")
                            .px(6.)
                            .py(4.)
                            .radius(6.)
                            .fill(p.text.alpha(0.08))
                            .child(line("bubble-line", 40., p.text_muted)),
                    ),
                )
                .child(line("answer-1", 90., p.text_muted))
                .child(line("answer-2", 70., p.text_muted))
                .child(line("answer-accent", 46., p.accent))
                .child(el().key("answer-gap").grow(1.0))
                .child(
                    row()
                        .key("composer")
                        .h(18.)
                        .px(6.)
                        .center_y()
                        .radius(8.)
                        .border(1., p.border_strong)
                        .child(line("composer-line", 36., p.text_faint))
                        .child(el().key("composer-gap").grow(1.0))
                        .child(el().key("send").size(10., 10.).radius(5.).fill(p.text)),
                ),
        )
}

/// Zeron's option card: the preview is the control, a quiet accent edge
/// marks the choice and the caption sits underneath. The edge is drawn by
/// [`scheme_ring`], one ring that glides between the cards.
fn option_card(
    p: &Palette,
    id: &'static str,
    icon: &'static rune::Icon,
    caption: &'static str,
    selected: bool,
    body: El,
    on_press: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    let ink = if selected { p.accent } else { p.text_muted };
    col()
        .key(id)
        .role("radio")
        .checked(selected)
        .label(caption)
        .focusable(true)
        .grow(1.0)
        .min_w(0.)
        .items_center()
        .gap(8.)
        .cursor(Cursor::Pointer)
        .on_press(on_press)
        .press_scale(motion::press_card())
        .child(
            col()
                .key("card")
                .h(CARD_HEIGHT)
                .w_full()
                .radius(CARD_RADIUS)
                .clip_rounded(CARD_RADIUS)
                .border(1., p.border)
                .child(body),
        )
        .child(
            row()
                .gap(6.)
                .center_y()
                .child(glyph(icon, 16., ink))
                .child(label(caption, 13., if selected { 500. } else { 400. }, ink)),
        )
}

/// Zeron's select: a button naming the choice, opening a menu of the
/// options under it. `id` is this select's slot in `appearance_menu`.
/// `options` are (value, label); `pick` gets the value.
fn select(
    s: &State,
    k: &Kit,
    layer: &mut Vec<El>,
    id: &'static str,
    current: &str,
    options: Vec<(String, String)>,
    pick: fn(&mut State, &str, &mut Tx),
) -> El {
    let labels: Vec<String> = options.iter().map(|(_, l)| l.clone()).collect();
    let current_label = options
        .iter()
        .find(|(v, _)| v == current)
        .map(|(_, l)| l.clone())
        .unwrap_or_else(|| current.to_string());
    let open = s.pages.settings.appearance_menu == Some(id);
    Select::new(format!("select-{id}"), &labels)
        .width(180.)
        // The menu lines up with its field, wide enough for "Catppuccin Mocha".
        .menu_width(180.)
        .appearance(SelectAppearance::Field)
        .current(Some(&current_label))
        .label(id)
        .open(open)
        .on_toggle(move |s: &mut State| {
            let menu = &mut s.pages.settings.appearance_menu;
            *menu = if *menu == Some(id) { None } else { Some(id) };
        })
        .on_close(|s: &mut State| s.pages.settings.appearance_menu = None)
        .on_choose(move |s: &mut State, chosen: &str, tx: &mut Tx| {
            s.pages.settings.appearance_menu = None;
            if let Some((value, _)) = options.iter().find(|(_, l)| l == chosen) {
                pick(s, value, tx);
            }
        })
        .build(k, layer)
}

/// Switch preset: the light or dark slot, by the theme's own brightness.
fn set_theme(s: &mut State, id: &str, tx: &mut Tx) {
    motion::color_morph(tx);
    let id = id.to_string();
    let light = themes::find(&id).is_light();
    s.update_prefs(|p| {
        if light {
            p.light_theme = id;
        } else {
            p.theme = id;
        }
    });
    look::reload(s);
}

fn set_wallpaper(s: &mut State, choice: Wallpaper) {
    s.update_prefs(|p| p.wallpaper = choice);
    look::reload_picked(s);
}

/// The accent row: the theme's own accent, then Zeron's seven presets.
fn accent_swatches(s: &State) -> El {
    let p = &s.palette;
    let prefs = &s.prefs;
    let light = p.light;
    let theme_accent = Palette::from_seed(if light {
        themes::find_for(&prefs.light_theme, true)
    } else {
        themes::find_for(&prefs.theme, false)
    })
    .accent;
    let choices = std::iter::once(("", "Theme default", theme_accent)).chain(
        themes::ACCENTS
            .iter()
            .map(|(id, name, d, l)| (*id, *name, rgb(if light { *l } else { *d }))),
    );
    let picked = std::iter::once("")
        .chain(themes::ACCENTS.iter().map(|(id, ..)| *id))
        .position(|id| id == prefs.accent);
    let swatches = row()
        .key("accents")
        .role("radiogroup")
        .label("Accent color")
        .gap(SWATCH_GAP)
        .children(choices.map(|(id, name, color)| {
            let on = prefs.accent == id;
            let id_owned = id.to_string();
            el().key(format!(
                "accent-{}",
                if id.is_empty() { "theme" } else { id }
            ))
            .role("radio")
            .checked(on)
            .label(name)
            .focusable(true)
            .size(SWATCH, SWATCH)
            .radius(SWATCH / 2.)
            .padding(3.)
            // The ring is `accent_ring`'s; the swatch keeps the room for it.
            .border(2., Color::TRANSPARENT)
            .hover(p.text.alpha(0.06))
            .help(name)
            .cursor(Cursor::Pointer)
            .press_scale(motion::press())
            .on_press(move |s: &mut State, tx: &mut Tx| {
                motion::color_morph(tx);
                let id = id_owned.clone();
                s.update_prefs(|p| p.accent = id);
            })
            .child(el().w_full().h_full().radius(12.).fill(color))
        }));
    match picked {
        Some(ix) => swatches.child(accent_ring(p, ix)),
        None => swatches,
    }
}

/// The ring around the picked accent: one element that glides from swatch
/// to swatch (`motion::pill`) instead of the old ring vanishing and a new
/// one appearing. Positioned from the swatches' fixed size, not `matched`,
/// which would fly it above the open menus.
fn accent_ring(p: &Palette, ix: usize) -> El {
    el().key("accent-ring")
        .absolute(ix as f32 * (SWATCH + SWATCH_GAP), 0.)
        .size(SWATCH, SWATCH)
        .radius(SWATCH / 2.)
        .border(2., p.text.alpha(0.85))
        .inert()
        .a11y_hidden()
        .motion(motion::pill())
}

/// The accent edge on the picked scheme card, gliding between the cards
/// (`motion::pill`). The cards share the row equally, `CARD_GAP` apart, so
/// over a frame `CARD_GAP` wider than the row each card's slot is a third
/// of it: the lead spacer's share sets where the ring sits.
fn scheme_ring(p: &Palette, ix: usize) -> El {
    let third = 1. / SCHEMES.len() as f32;
    row()
        .key("scheme-ring-frame")
        .pin(Some(0.), Some(0.), Some(-CARD_GAP), None)
        .h(CARD_HEIGHT)
        .inert()
        .a11y_hidden()
        .child(
            el().key("scheme-ring-lead")
                .h_full()
                .w_frac(ix as f32 * third)
                .motion(motion::pill()),
        )
        .child(
            el().key("scheme-ring-slot")
                .h_full()
                .w_frac(third)
                .pr(CARD_GAP)
                .child(
                    el().key("scheme-ring")
                        .w_full()
                        .h_full()
                        .radius(CARD_RADIUS)
                        .border(1., p.accent)
                        .motion(motion::pill()),
                ),
        )
}

/// Ask for a picture (or a folder of them) and use it as the wallpaper.
fn pick_picture(folder: bool, tx: &mut Tx) {
    let options = FileDialogOptions {
        title: if folder {
            "Use this folder"
        } else {
            "Use as wallpaper"
        }
        .into(),
        ..Default::default()
    };
    let done = move |s: &mut State, result: rune::FileDialogResult, tx: &mut Tx| match result {
        // The person's own pick: the old wallpaper fades out under the new.
        Ok(Some(path)) => {
            tx.animated();
            set_wallpaper(
                s,
                if folder {
                    Wallpaper::Folder { path }
                } else {
                    Wallpaper::Image { path }
                },
            )
        }
        Ok(None) => {}
        Err(e) => tracing::warn!(error = %e, "wallpaper picker failed"),
    };
    if folder {
        tx.open_folder(options, done);
    } else {
        tx.open_file(
            options.filter("Pictures", &["png", "jpg", "jpeg", "webp", "heic", "gif"]),
            done,
        );
    }
}

fn opts(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(v, l)| (v.to_string(), l.to_string()))
        .collect()
}

pub fn view(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    let p = &s.palette;
    let prefs = &s.prefs;
    let dark_now = !p.light;
    let dark_palette = Palette::from_seed(themes::find_for(&prefs.theme, false));
    let light_palette = Palette::from_seed(themes::find_for(&prefs.light_theme, true));

    let scheme = |id: &'static str,
                  value: &'static str,
                  icon: &'static rune::Icon,
                  caption: &'static str,
                  body: El| {
        option_card(
            p,
            id,
            icon,
            caption,
            prefs.scheme == value,
            body,
            move |s: &mut State, tx: &mut Tx| {
                motion::color_morph(tx);
                s.update_prefs(|p| p.scheme = value.into());
            },
        )
    };
    let system_body = row()
        .w_full()
        .h_full()
        .child(
            col()
                .w_frac(0.5)
                .h_full()
                .clip_rounded(0.)
                .child(preview(light_palette)),
        )
        .child(
            col()
                .w_frac(0.5)
                .h_full()
                .clip_rounded(0.)
                .child(preview(dark_palette)),
        );
    let mut cards = row()
        .key("scheme-cards")
        .role("radiogroup")
        .label("Color scheme")
        .w_full()
        .items_start()
        .gap(CARD_GAP)
        .child(scheme(
            "scheme-system",
            "system",
            &icons::SETTINGS_2,
            "System",
            system_body,
        ))
        .child(scheme(
            "scheme-light",
            "light",
            &icons::SUN,
            "Light",
            preview(light_palette),
        ))
        .child(scheme(
            "scheme-dark",
            "dark",
            &icons::MOON,
            "Dark",
            preview(dark_palette),
        ));
    if let Some(ix) = SCHEMES.iter().position(|v| *v == prefs.scheme) {
        cards = cards.child(scheme_ring(p, ix));
    }

    let themes_of = |light: bool| {
        themes::THEMES
            .iter()
            .filter(|t| t.is_light() == light)
            .map(|t| (t.id.to_string(), t.name.to_string()))
            .collect::<Vec<_>>()
    };
    let light_select = select(
        s,
        k,
        layer,
        "light-theme",
        themes::find_for(&prefs.light_theme, true).id,
        themes_of(true),
        set_theme,
    );
    let dark_select = select(
        s,
        k,
        layer,
        "dark-theme",
        themes::find_for(&prefs.theme, false).id,
        themes_of(false),
        set_theme,
    );
    let color_rows = rows_card(
        p,
        [
            setting_row(
                p,
                "Light theme",
                Some("Used when the scheme is light."),
                light_select,
            ),
            setting_row(
                p,
                "Dark theme",
                Some("Used when the scheme is dark."),
                dark_select,
            ),
            setting_row(
                p,
                "Accent color",
                Some("Focus, selection and live state; buttons stay monochrome."),
                accent_swatches(s),
            ),
        ],
    );

    let wallpaper_value = match &prefs.wallpaper {
        Wallpaper::None => "none".to_string(),
        Wallpaper::Aurora => "auto".to_string(),
        Wallpaper::Scene { name } => name.clone(),
        Wallpaper::Image { .. } => "image".to_string(),
        Wallpaper::Folder { .. } => "folder".to_string(),
    };
    let mut wallpaper_options = vec![("auto".to_string(), "Painted sky".to_string())];
    wallpaper_options.extend(opts(&crate::design::paint::SCENES));
    wallpaper_options.extend(opts(&[
        ("image", "Picture…"),
        ("folder", "Folder…"),
        ("none", "None"),
    ]));
    let wallpaper_detail = match &prefs.wallpaper {
        Wallpaper::Image { path } | Wallpaper::Folder { path } => path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default(),
        Wallpaper::Scene { name } if name != "auto" => {
            "Painted in the app, sized to the window.".into()
        }
        Wallpaper::None => "A plain, flat panel.".into(),
        _ => "Sky in light mode, Dusk in dark mode.".into(),
    };
    let wallpaper_select = select(
        s,
        k,
        layer,
        "wallpaper",
        &wallpaper_value,
        wallpaper_options,
        |s, v, tx| match v {
            "none" => set_wallpaper(s, Wallpaper::None),
            "image" => pick_picture(false, tx),
            "folder" => pick_picture(true, tx),
            name => set_wallpaper(s, Wallpaper::Scene { name: name.into() }),
        },
    );
    let effect_select = select(
        s,
        k,
        layer,
        "wallpaper-effect",
        &prefs.wallpaper_effect,
        opts(&crate::design::paint::EFFECTS),
        |s, v, _| {
            let v = v.to_string();
            s.update_prefs(|p| p.wallpaper_effect = v);
            look::reload_picked(s);
        },
    );
    // shalldie's vscode-background settings: where, how strong, how it
    // fits, how often a folder moves on.
    let area_select = select(
        s,
        k,
        layer,
        "wallpaper-area",
        &prefs.wallpaper_area,
        opts(&[
            ("window", "Whole window"),
            ("conversation", "Conversation"),
            ("sidebar", "Sidebar"),
            ("pane", "Right pane"),
        ]),
        |s, v, _| {
            let v = v.to_string();
            s.update_prefs(|p| p.wallpaper_area = v);
        },
    );
    let opacity_select = select(
        s,
        k,
        layer,
        "wallpaper-opacity",
        &format!("{}", (prefs.wallpaper_opacity * 100.).round() as u32),
        [5, 10, 15, 20, 25, 30, 40, 50, 60]
            .into_iter()
            .map(|n| (n.to_string(), format!("{n} %")))
            .collect(),
        |s, v, _| {
            let n = v.parse::<f32>().unwrap_or(20.) / 100.;
            s.update_prefs(|p| p.wallpaper_opacity = n);
        },
    );
    let fit_select = select(
        s,
        k,
        layer,
        "wallpaper-fit",
        &prefs.wallpaper_fit,
        opts(&[("cover", "Fill"), ("contain", "Fit")]),
        |s, v, _| {
            let v = v.to_string();
            s.update_prefs(|p| p.wallpaper_fit = v);
            look::reload_picked(s);
        },
    );
    let folder = matches!(prefs.wallpaper, Wallpaper::Folder { .. });
    let interval_select = folder.then(|| {
        select(
            s,
            k,
            layer,
            "wallpaper-interval",
            &prefs.wallpaper_interval.to_string(),
            opts(&[
                ("0", "New chat"),
                ("1", "1 min"),
                ("5", "5 min"),
                ("15", "15 min"),
                ("60", "1 hour"),
            ]),
            |s, v, _| {
                let n = v.parse().unwrap_or(0);
                s.update_prefs(|p| p.wallpaper_interval = n);
                look::reload(s);
            },
        )
    });
    let paper_select = select(
        s,
        k,
        layer,
        "paper-texture",
        &prefs.paper,
        opts(&[("auto", "Auto"), ("on", "On"), ("off", "Off")]),
        |s, v, _| {
            let v = v.to_string();
            s.update_prefs(|p| p.paper = v);
        },
    );
    // Rune sets a window's transparency when it opens it, so turning this
    // on shows from the next launch (`design::styles`); off applies at once.
    let translucent_on = prefs.translucent;
    let translucent = switch(
        k,
        prefs.translucent,
        false,
        "Translucent window",
        move |s: &mut State| s.update_prefs(|p| p.translucent = !translucent_on),
    );
    let frosted_on = prefs.frosted_menus;
    let frosted = switch(
        k,
        frosted_on,
        false,
        "Frosted menus",
        move |s: &mut State| s.update_prefs(|p| p.frosted_menus = !frosted_on),
    );
    let material_rows = rows_card(
        p,
        [
            setting_row(p, "Wallpaper", Some(&wallpaper_detail), wallpaper_select),
            setting_row(
                p,
                "Effect",
                Some("Redraws the wallpaper as dots, print or a screen."),
                effect_select,
            ),
            setting_row(
                p,
                "Show on",
                Some("The part of the window the wallpaper lies over."),
                area_select,
            ),
            setting_row(
                p,
                "Opacity",
                Some("Lower keeps text sharper."),
                opacity_select,
            ),
            setting_row(
                p,
                "Size",
                Some("Fill crops the picture to the area, Fit shows all of it."),
                fit_select,
            ),
        ]
        .into_iter()
        .chain(interval_select.map(|select| {
            setting_row(
                p,
                "Next picture",
                Some("When the folder moves on to another picture."),
                select,
            )
        }))
        .chain([setting_row(
            p,
            "Paper texture",
            Some("A matte grain over the window, like paper. Auto shows it with Lamplight."),
            paper_select,
        )])
        // Only macOS blurs what is behind the window.
        .chain(s.has_mac_parts().then(|| {
            setting_row(
                p,
                "Translucent window",
                Some(translucent_detail(prefs)),
                translucent,
            )
        }))
        .chain([setting_row(
            p,
            "Frosted menus",
            Some("Menus and popovers show a blur of what is under them."),
            frosted,
        )]),
    );

    let motion_select = select(
        s,
        k,
        layer,
        "reduce-motion",
        &prefs.reduce_motion,
        opts(&[("system", "System"), ("on", "On"), ("off", "Off")]),
        |s, v, _| {
            let v = v.to_string();
            s.update_prefs(|p| p.reduce_motion = v);
        },
    );
    let motion_rows = rows_card(
        p,
        [setting_row(
            p,
            "Reduce motion",
            Some(
                "On holds every animation still. System lets the battery saver pause motion when idle.",
            ),
            motion_select,
        )],
    );

    let size_now = if prefs.ui_font_size > 0. {
        prefs.ui_font_size
    } else {
        crate::design::styles::Style::of(&s.prefs).font_size
    };
    let size_select = select(
        s,
        k,
        layer,
        "ui-size",
        &format!("{}", size_now as u32),
        [12, 13, 14, 15, 16, 17, 18, 20]
            .into_iter()
            .map(|n| (n.to_string(), format!("{n} px")))
            .collect(),
        |s, v, _| {
            let n: f32 = v.parse().unwrap_or(0.);
            s.update_prefs(|p| p.ui_font_size = n);
        },
    );
    let width_select = select(
        s,
        k,
        layer,
        "width",
        &format!("{}", prefs.conversation_width as u32),
        opts(&[
            ("680", "Narrow"),
            ("800", "Default"),
            ("920", "Wide"),
            ("1080", "Widest"),
        ]),
        |s, v, _| {
            let n: f32 = v.parse().unwrap_or(800.);
            s.update_prefs(|p| p.conversation_width = n);
        },
    );
    let layout_rows = rows_card(
        p,
        [
            setting_row(
                p,
                "Interface size",
                Some("Menus and conversations."),
                size_select,
            ),
            setting_row(
                p,
                "Conversation width",
                Some("How wide the reading column runs."),
                width_select,
            ),
            setting_row(
                p,
                "Status bar",
                Some("Connection, model and token use along the bottom of the window."),
                switch(
                    k,
                    !prefs.status_bar_hidden,
                    false,
                    "Show the status bar",
                    |s: &mut State| s.update_prefs(|p| p.status_bar_hidden = !p.status_bar_hidden),
                )
                .key("status-bar"),
            ),
        ],
    );

    col()
        .w_full()
        .child(group_header(
            p,
            "Color scheme",
            Some(if dark_now {
                "Showing the dark theme."
            } else {
                "Showing the light theme."
            }),
        ))
        .child(cards)
        .child(el().h(16.))
        .child(color_rows)
        .child(group_header(p, "Wallpaper and window", None))
        .child(material_rows)
        .child(group_header(p, "Motion", None))
        .child(motion_rows)
        .child(group_header(p, "Text and layout", None))
        .child(layout_rows)
}

/// The Translucent window row's detail, plus a relaunch note
/// while the pref is on and the open window is still opaque.
fn translucent_detail(prefs: &crate::design::prefs::Prefs) -> &'static str {
    if crate::design::styles::translucency_pending(prefs) {
        "The desktop shows through the sidebar, blurred by macOS. Takes effect when ZLO next opens."
    } else {
        "The desktop shows through the sidebar, blurred by macOS."
    }
}
