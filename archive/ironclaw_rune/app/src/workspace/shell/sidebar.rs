//! What the frame's sidebar pane holds: the inbox (search, filters, its
//! virtual list) or the settings nav, the footer, and over the titlebar
//! band the window's name, with the sidebar/panel hairline at the pane's
//! edge.
//!
//! The inbox keeps its own list rather than rune-kit's `Sidebar`: that
//! container owns its scroll viewport (the inbox virtualises its own), and
//! its arrow keys press the
//! item they focus, which in a card would be a hover button (pin, snooze,
//! settle). The settings nav is a plain source list and uses `Sidebar`,
//! `SidebarSection` and `SidebarRow`.

use rune::{Color, Cursor, Cx, El, col, el, row};
use rune_kit::shell::{Sidebar, SidebarRow, SidebarSection};
use rune_kit::{ControlSize, Kit, TextInput};

use super::super::in_settings;
use super::super::inbox::view as inbox_view;
use super::super::settings_nav::{self, Hit};
use super::super::ui::{self, SEMIBOLD, SM, tw};
use super::frame::{BAND, CLUSTER_END, PAST_CLUSTER};
use crate::design::{self, Palette, kit};
use crate::icons;
use crate::state::{Page, State};

/// The sidebar/panel hairline's width.
const HAIRLINE: f32 = 1.;
/// How far the inbox and the settings nav drift as they swap.
const NAV_DRIFT: f32 = 8.;

/// The inbox ↔ settings swap: a fade with a short drift from `dx`, on the
/// style's slide, leaving faster.
fn swap(dx: f32) -> rune::Transition {
    rune::Transition::opacity()
        .combined(rune::Transition::offset(dx, 0.))
        .springs(rune::SpringPair::with_exit_ratio(
            design::motion::slide(),
            0.6,
        ))
}

/// The narrowest sidebar with room for the words "Mission control" beside
/// the window's name.
const WORDS_FIT: f32 = 284.;

/// The way back to Mission control, where its own titlebar says "Classic".
fn to_the_garden(s: &State, p: &Palette) -> El {
    let words = s.workspace.sidebar.width() >= WORDS_FIT;
    row()
        .key("to-mission-control")
        .h(28.)
        .px(if words { 9. } else { 6. })
        .center_y()
        .radius(design::panels::TOGGLE_RADIUS)
        .hover_fill(p.hover)
        .hover_group()
        .press_scale(design::motion::press())
        .role("button")
        .cursor(Cursor::Pointer)
        .label("Mission control")
        .help(zlo_client::mac_or!(
            "Every agent at a glance  ⇧⌘U",
            "Every agent at a glance  Ctrl+Shift+U"
        ))
        .on_press(|s: &mut State, tx: &mut rune::Tx| {
            tx.animated();
            crate::mission::toggle(s)
        })
        .child(if words {
            rune::text("Mission control")
                .font(rune::TextStyle::new(13., 500.).lh(18.))
                .color(p.text_muted)
                .group_color(p.text)
        } else {
            rune::icon(&icons::ORBIT, 16.)
                .color(p.text_muted)
                .group_color(p.text)
        })
}

/// The settings nav's side inset (`Sidebar::inset`).
const NAV_INSET: f32 = 8.;
/// The gap rune-kit's `SidebarSection` leaves between its header and rows.
const SECTION_GAP: f32 = 2.;

/// The offset of `page`'s row in the settings nav's list, from the list's
/// top: each section is a kit header then its rows, `SECTION_GAP` apart.
fn nav_pill_top(groups: &[(&'static str, Vec<Hit>)], page: Page) -> Option<f32> {
    let row = design::ROW_HEIGHT + SECTION_GAP;
    let mut top = 0.;
    for (_, group) in groups {
        top += rune_kit::shell::ROW_HEIGHT;
        if let Some(ix) = group.iter().position(|h| h.item.0 == page) {
            return Some(top + SECTION_GAP + ix as f32 * row);
        }
        top += group.len() as f32 * row;
    }
    None
}

pub(super) fn sidebar(
    s: &State,
    p: &Palette,
    cx: &mut Cx<State>,
    k: &Kit,
    layer: &mut Vec<El>,
) -> El {
    let settings = in_settings(s);
    let column = col()
        .key("sidebar-column")
        .w_full()
        .h_full()
        .min_h(0.0)
        .pr(HAIRLINE)
        // Inbox ↔ Settings crossfade, each drifting in a few points from its
        // own side (settings from the right, the inbox from the left).
        .child(if settings {
            settings_nav(s, k).transition(swap(NAV_DRIFT))
        } else {
            inbox_view::view(s, cx, k, layer).transition(swap(-NAV_DRIFT))
        })
        .children((!settings).then(|| peer_status(s, p)).flatten())
        .children((!settings).then(|| footer(s, p)));
    // Over the frame's titlebar band: the window's name past the cluster;
    // the band's empty space drags the window.
    let title = row()
        .key("sidebar-title")
        .pin(Some(0.), Some(-BAND), Some(0.), None)
        .h(BAND)
        .pl(CLUSTER_END + PAST_CLUSTER)
        .pr(8.)
        .center_y()
        .window_drag()
        .child(tw(
            if settings { "Settings" } else { "ZLO" },
            SM,
            SEMIBOLD,
            p.text,
        ))
        .children((!settings).then(|| el().grow(1.)))
        .children((!settings).then(|| to_the_garden(s, p)));
    let mut pane = el().key("sidebar").w_full().h_full();
    let surface = el()
        .key("sidebar-surface")
        .pin(Some(0.), Some(-BAND), Some(0.), Some(0.))
        .inert();
    pane = pane.child(if s.workspace.sidebar.is_open() {
        // Docked over a translucent window, the shell's fill alone lets
        // through far more of the blurred desktop than the panel's stacked
        // fills, and the sidebar read lighter than the panel. This reads a
        // step darker: the shell's (darker) surface at the panel's opacity.
        // Opaque, this is the shell's own fill again.
        let st = design::styles::Style::of(&s.prefs);
        surface.fill(p.surface.alpha(st.panel_alpha))
    } else {
        // Closed, the pane's contents only show peeking over the panel (or
        // sliding back out of a peek): they float on the shell's own surface.
        surface
            .fill(p.surface)
            .shadow(0., 16., Color::BLACK.alpha(0.3))
    });
    let mut pane = pane.child(column).child(title);
    if let Some(over) = crate::design::look::wallpaper_layer(s, "sidebar") {
        pane = pane.child(
            el().pin(Some(0.), Some(-BAND), Some(0.), Some(0.))
                .inert()
                .child(over),
        );
    }
    // The sidebar/panel hairline, the window's height; accent while resizing.
    pane.child(
        el().key("sidebar-hairline")
            .pin(None, Some(-BAND), Some(0.), Some(0.))
            .w(HAIRLINE)
            .inert()
            .fill(if s.workspace.sidebar.is_resizing() {
                p.accent.alpha(0.6)
            } else {
                p.border
            }),
    )
}

/// Quiet one-line status at the sidebar's foot for any peer that is
/// connecting, asleep or failed; opens Settings → Computers.
fn peer_status(s: &State, p: &Palette) -> Option<El> {
    let label = super::super::inbox::merged::peer_status_line(s)?;
    Some(
        row()
            .key("sidebar-peer-status")
            .role("button")
            .label(label.clone())
            .w_full()
            .px(12.)
            .py(5.)
            .center_y()
            .cursor(Cursor::Pointer)
            .hover(ui::hover_wash(p))
            .hover_group()
            .hover_motion(design::motion::hover(), design::motion::hover())
            .on_press(|s: &mut State| super::super::show(s, Page::Computers))
            .child(
                ui::side_t(label, design::SIDEBAR_META_SIZE, p.text_muted)
                    .group_color(p.text)
                    .truncate(),
            ),
    )
}

/// Zeron's footer: the update button on the left (t3code's sidebar update
/// pill), icon buttons on the right at 32 px.
fn footer(s: &State, p: &Palette) -> El {
    let unread = s.workspace.unread;
    let foot = |key: &'static str, i: &'static rune::Icon, label: &'static str| {
        // The composer's round-button wash, so both hovers read the same.
        row()
            .key(key)
            .role("button")
            .label(label)
            .help(label)
            .size(design::SIDEBAR_CONTROL, design::SIDEBAR_CONTROL)
            .radius(design::SIDEBAR_CONTROL / 2.)
            .center()
            .cursor(Cursor::Pointer)
            .hover(if p.light {
                Color::BLACK.alpha(0.08)
            } else {
                Color::WHITE.alpha(0.10)
            })
            .hover_motion(design::motion::hover(), design::motion::hover())
            .press_scale(design::motion::press())
            .child(ui::glyph(i, 16., p.text_muted))
    };
    let mut bell = el().child(
        foot("open-notifications", &icons::BELL, "Notifications")
            .on_press(|s: &mut State| super::super::show(s, Page::Notifications)),
    );
    if unread > 0 {
        // It pops in when the sidebar (or a read the person made) brings
        // it; one a poll brings lands, as Rune lands what no input caused.
        bell = bell.child(
            el().key("unread-dot")
                .transition(design::motion::glyph_pop())
                .pin(None, Some(5.), Some(5.), None)
                .size(7., 7.)
                .radius(3.5)
                .fill(p.accent),
        );
    }
    row()
        .key("sidebar-footer")
        .w_full()
        .padding(8.)
        .gap(4.)
        .center_y()
        // The update button takes the free width: a capsule grows into it.
        .child(
            row()
                .grow(1.0)
                .min_w(0.)
                .center_y()
                .child(super::update_button::button(s, p)),
        )
        .child(bell)
        .child(
            foot("open-usage", &icons::CHART_PIE, "Usage")
                .on_press(|s: &mut State| super::super::show(s, Page::Usage)),
        )
        .child(
            foot("open-settings", &icons::SETTINGS, "Settings")
                .on_press(|s: &mut State| super::super::show(s, Page::Settings)),
        )
}

/// The settings pages as a source list: a search field, a section per
/// group, a row per page (its glyph in the accent while open, Notifications
/// with its unread count), Back to the threads under it. Up and Down step
/// through the pages. Typing in the search keeps only the pages that hold a
/// match, each found setting named under its page; Return opens the first.
fn settings_nav(s: &State, k: &Kit) -> El {
    let p = &s.palette;
    let unread = s.workspace.unread;
    let query = s.workspace.settings_search.text.trim().to_string();
    let searching = !query.is_empty();
    let groups = settings_nav::search(s, &query);
    // The selection is one pill gliding behind the rows (arrowing through
    // the pages slides it) rather than each row's own fill. A search's
    // rows vary in height, so there each row keeps its own fill.
    let pill = (!searching)
        .then(|| nav_pill_top(&groups, s.page))
        .flatten()
        .and_then(|top| {
            kit::slide_pill_sized(s, "nav-pill", Some(top), design::ROW_HEIGHT).map(|pill| {
                pill.pin(Some(NAV_INSET), Some(top), Some(NAV_INSET), None)
                    .radius(k.radius.md)
            })
        });
    let first = groups
        .first()
        .and_then(|(_, hits)| hits.first())
        .map(|h| (h.item.0, h.setting));
    let search = TextInput::new(&s.workspace.settings_search)
        .width(None)
        .placeholder("Search settings")
        .plain()
        .leading_icon(&icons::SEARCH)
        .leading_icon_size(16.)
        .text_style(ui::sidebar_style(design::SIDEBAR_TITLE_SIZE, ui::REGULAR))
        .on_edit(|s: &mut State| &mut s.workspace.settings_search)
        .on_key(move |s: &mut State, ev: &rune::KeyEvent, tx| {
            // The field's own Esc would only blur it: clear the search
            // first, and the next Esc closes settings.
            if ev.key == rune::Key::Escape && !s.workspace.settings_search.text.is_empty() {
                s.workspace.settings_search = rune::TextEdit::default();
                return true;
            }
            if ev.key == rune::Key::Enter
                && let Some((page, setting)) = first
            {
                settings_nav::open(s, page, setting, tx);
                return true;
            }
            false
        })
        .build(k);
    let mut nav = Sidebar::new()
        .label("Settings")
        .inset(NAV_INSET)
        .row_gap(0.)
        .header(
            row()
                .key("settings-search")
                .w_full()
                .h(36.)
                .px(4.)
                .center_y()
                .child(el().grow(1.0).min_w(0.0).child(search)),
        );
    if let Some(pill) = pill {
        nav = nav.child(pill);
    }
    if groups.is_empty() {
        nav = nav.child(
            el().key("settings-search-none").px(8.).py(8.).child(
                tw(
                    format!("No setting matches \u{201c}{query}\u{201d}."),
                    SM,
                    ui::REGULAR,
                    p.text_muted,
                )
                .wrap(),
            ),
        );
    }
    for (heading, group) in groups.into_iter() {
        let rows = group.into_iter().map(|hit| {
            let (page, icon, label) = hit.item;
            let on = s.page == page;
            let mut r = SidebarRow::new(label)
                .avatar(ui::glyph(
                    icon,
                    16.,
                    if on { p.accent } else { p.text_muted },
                ))
                .height(design::ROW_HEIGHT)
                .title_style(rune::TextStyle::new(design::styles::rem(SM), ui::REGULAR))
                .selected(on)
                .on_select(move |s: &mut State, tx| settings_nav::open(s, page, hit.setting, tx));
            if let Some(setting) = hit.setting {
                r = r.subtitle(setting).height(44.);
            }
            if page == Page::Notifications && unread > 0 {
                r = r.trailing(
                    row()
                        .key("unread-count")
                        .transition(design::motion::glyph_pop())
                        .h(18.)
                        .px(6.)
                        .radius(9.)
                        .center()
                        .fill(p.accent)
                        .child(tw(unread.to_string(), 11., SEMIBOLD, p.on_accent())),
                );
            }
            let built = r.build(k).key(format!("nav-{label}"));
            if on && !searching {
                built.fill(Color::TRANSPARENT)
            } else {
                built
            }
        });
        nav = nav.section(
            SidebarSection::new(heading)
                .key(format!("nav-group-{heading}"))
                .rows(rows.collect::<Vec<_>>()),
        );
    }
    let back = rune_kit::Button::new("Back")
        .variant(rune_kit::ButtonVariant::Ghost)
        .control_size(ControlSize::Small)
        .icon(&icons::ARROW_LEFT)
        .on_press(super::super::back_to_threads)
        .build(k);
    el().key("settings-nav")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .child(nav.footer(row().child(back)).build(k))
}
