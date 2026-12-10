//! A dock's tab rail: one slim row of its tabs. The tab in use spells its
//! name out and carries its count; the others rest as icons (with a small
//! count or a dot when they hold something) until the dock is wide enough
//! for every name. One raised highlight glides to the tab in use and
//! resizes on the way.
//!
//! One row whatever the width: the rail is chrome, and a narrow dock's
//! room belongs to its tab's own content.

use rune::{Cursor, El, Transition, el, icon, row, text};

use super::super::ui::{self, xs_med, xs_semi};
use super::super::{Dock, Tab, badge, bridge, dock_tab, side};
use crate::design::{motion, styles::Style};
use crate::state::State;

/// The rail's padding at each side of the dock, the gap between tabs and
/// their height: the highlight's place is worked out from them.
const RAIL_PAD: f32 = 8.;
const TAB_GAP: f32 = 2.;
const TAB_H: f32 = 28.;
/// The narrowest a named tab draws; a dock with this much room per tab
/// names them all.
const NAMED_MIN: f32 = 92.;
/// A resting tab: its icon, and a count when it has one.
const ICON_W: f32 = 34.;
/// The tab in use keeps its name down to this width; narrower, the rail
/// is icons only.
const ACTIVE_MIN: f32 = 84.;

/// One tab of a rail, whatever it opens.
enum Entry<'a> {
    Tool(Tab),
    Plugin(&'a zlo_client::plugins::Slot),
}

/// How a rail `inner` points wide lays out `n` tabs with tab `active` in
/// use: each tab's width, and whether it shows its name.
fn widths(inner: f32, n: usize, active: Option<usize>) -> Vec<(f32, bool)> {
    if n == 0 {
        return Vec::new();
    }
    let room = inner - TAB_GAP * (n - 1) as f32;
    let even = (room / n as f32).floor();
    // Room for every name.
    if even >= NAMED_MIN {
        return vec![(even, true); n];
    }
    // The tab in use takes what the icons leave.
    let lead = room - ICON_W * (n - 1) as f32;
    match active {
        Some(at) if lead >= ACTIVE_MIN => (0..n)
            .map(|ix| {
                if ix == at {
                    (lead.floor(), true)
                } else {
                    (ICON_W, false)
                }
            })
            .collect(),
        // Too many tabs for a name: icons, sharing the room.
        _ => vec![(even.max(24.), false); n],
    }
}

/// The rail at the top of each dock.
///
/// - `Dock::Work`: `Changes`, `Files`, `Outputs`, `History`, `Console`.
/// - `Dock::Side`: the side chat when one is open, then `Activity`,
///   `Browser`, `Agents`, `Routines`, `Machines`, then plugins' tabs.
pub(super) fn switcher(s: &State, dock: Dock, w: f32) -> El {
    let current = dock_tab(s, dock);
    let mut entries: Vec<Entry<'_>> = Vec::new();
    let mut chat_title = None;
    match dock {
        Dock::Work => entries.extend(Tab::WORK.iter().map(|t| Entry::Tool(*t))),
        Dock::Side => {
            if let Some(chat) = side(s).and_then(|x| x.chat.as_ref()) {
                chat_title =
                    bridge::title(s, &chat.thread_id).filter(|t| !t.is_empty() && t != "Side chat");
                entries.push(Entry::Tool(Tab::SideChat));
            }
            entries.extend(Tab::SIDE_TOOLS.iter().map(|t| Entry::Tool(*t)));
            entries.extend(
                s.plugins
                    .of(zlo_client::plugins::SlotKind::PanelTab)
                    .map(Entry::Plugin),
            );
        }
    }
    let shown_plugin = super::super::plugin_tab(s);
    let on = |entry: &Entry<'_>| match entry {
        Entry::Tool(tab) => *tab == current,
        Entry::Plugin(slot) => current == Tab::Plugin && shown_plugin == Some(*slot),
    };
    let active = entries.iter().position(on);
    let inner = (w - 2. * RAIL_PAD).max(0.);
    let widths = widths(inner, entries.len(), active);

    let mut rail = row()
        .key(format!("side-{}-tabs", dock.key()))
        .w_full()
        .h(TAB_H)
        .gap(TAB_GAP)
        .items_center();
    let mut x = 0.;
    let mut glide = None;
    for (ix, (entry, (width, named))) in entries.iter().zip(&widths).enumerate() {
        if Some(ix) == active {
            glide = Some((x, *width));
        }
        rail = rail.child(match entry {
            Entry::Tool(tab) => tab_pill(
                s,
                *tab,
                Some(ix) == active,
                *named,
                *width,
                chat_title.clone().filter(|_| *tab == Tab::SideChat),
            ),
            Entry::Plugin(slot) => plugin_pill(s, slot, Some(ix) == active, *named, *width),
        });
        x += width + TAB_GAP;
    }
    if let Some((x, width)) = glide {
        rail = rail.child(active_pill(s, dock, x, width));
    }
    el().w_full().px(RAIL_PAD).pt(2.).pb(6.).child(rail)
}

/// The raised highlight under the tab in use, one element per dock: a
/// switch glides it to the new tab on [`motion::pill`], changing width as
/// it goes (a dock resizing carries it with the tabs on the resize's
/// spring). It comes last in the rail (absolute, so the tabs keep their
/// places) and paints under them.
fn active_pill(s: &State, dock: Dock, x: f32, w: f32) -> El {
    let p = &s.palette;
    el().key(format!("side-{}-tab-glide", dock.key()))
        .absolute(x, 0.)
        .size(w, TAB_H)
        .radius(7.)
        .fill(if p.light {
            p.surface_card
        } else {
            p.surface_raised
        })
        .border(1., p.border_strong)
        .paint_order(-1)
        .a11y_hidden()
        .transition(Transition::none())
        .motion(motion::pill())
}

/// What every tab of a rail shares: a keyboard-reachable button `width`
/// wide whose width springs when the tab in use changes.
fn pill(s: &State, key: String, label: &str, active: bool, width: f32) -> El {
    let p = &s.palette;
    let st = Style::of(&s.prefs);
    let pill = row()
        .key(key)
        .role("button")
        .label(label.to_string())
        .help(label.to_string())
        .focusable(true)
        .focus_ring(2., 2.5, crate::design::kit(p).c.border_focus)
        .w(width)
        .h(TAB_H)
        .px(7.)
        .gap(5.)
        .items_center()
        .justify_center()
        .radius(7.)
        .clip_rounded(7.)
        .cursor(Cursor::Pointer)
        .hover_group()
        .hover_motion(st.hover, st.hover)
        .motion(motion::pill());
    // The raised highlight is the rail's gliding `active_pill`.
    if active { pill } else { pill.hover(p.hover) }
}

/// A tab's name, when it shows.
fn name(s: &State, label: String, active: bool) -> El {
    let p = &s.palette;
    text(label)
        .key("name")
        .font(if active { xs_semi() } else { xs_med() })
        .color(if active { p.text } else { p.text_muted })
        .group_color(p.text)
        .truncate()
        .shrink()
        .min_w(0.)
        .transition(motion::fade())
}

/// A plugin's `panel.tab` slot in the right dock's rail: the same shape
/// and states as [`tab_pill`], named by the slot's own title.
fn plugin_pill(
    s: &State,
    slot: &zlo_client::plugins::Slot,
    active: bool,
    named: bool,
    width: f32,
) -> El {
    let p = &s.palette;
    let (ext, id) = (slot.extension_id.clone(), slot.slot_id.clone());
    let mut pill = pill(
        s,
        format!("side-tab-plugin-{ext}-{id}"),
        &slot.title,
        active,
        width,
    )
    .child(
        icon(crate::icons::by_name(slot.icon.as_deref()), 14.5)
            .color(if active { p.accent } else { p.text_muted })
            .group_color(if active { p.accent } else { p.text }),
    );
    if named {
        pill = pill.child(name(s, slot.title.clone(), active));
    }
    pill.on_press(move |s: &mut State| super::super::show_plugin(s, &ext, &id))
}

/// One of the app's own tabs in a rail. Named, it shows icon, name and its
/// count; resting as an icon, a small count or a dot says it holds
/// something.
fn tab_pill(
    s: &State,
    tab: Tab,
    active: bool,
    named: bool,
    width: f32,
    subtitle: Option<String>,
) -> El {
    let p = &s.palette;
    let count = super::super::tab_count(s, tab);
    let has_badge = badge(s, tab);
    let mut pill = pill(
        s,
        format!("side-tab-{}", tab.id()),
        tab.label(),
        active,
        width,
    )
    .child(
        icon(tab.icon(), 14.5)
            .color(if active { p.accent } else { p.text_muted })
            .group_color(if active { p.accent } else { p.text }),
    );
    if named {
        let label = match subtitle {
            Some(sub) => format!("{} · {sub}", tab.label()),
            None => tab.label().to_string(),
        };
        pill = pill.child(name(s, label, active));
        if let Some(n) = count {
            pill = pill.child(ui::count_pill(s, n, active, has_badge));
        } else if has_badge {
            pill = pill.child(ui::dot(p.accent, 6.));
        }
    } else if has_badge {
        // Something lives there or wants a look: a dot at the icon's corner.
        pill = pill.child(
            el().key("dot")
                .absolute(width / 2. + 4., 5.)
                .size(5., 5.)
                .radius(2.5)
                .fill(p.accent)
                .a11y_hidden(),
        );
    } else if let Some(n) = count {
        pill = pill.child(
            text(if n > 99 {
                "99+".to_string()
            } else {
                n.to_string()
            })
            .key("count")
            .font(ui::tiny())
            .color(p.text_faint)
            .group_color(p.text_muted),
        );
    }
    pill.on_press(move |s: &mut State| super::super::show(s, tab))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wide_rail_names_every_tab() {
        let w = widths(560., 5, Some(2));
        assert!(w.iter().all(|(width, named)| *named && *width >= NAMED_MIN));
        assert!(w.windows(2).all(|p| p[0].0 == p[1].0), "and evenly");
    }

    #[test]
    fn a_narrow_rail_names_only_the_tab_in_use() {
        let w = widths(244., 5, Some(2));
        assert_eq!(w.iter().filter(|(_, named)| *named).count(), 1);
        assert!(w[2].1 && w[2].0 >= ACTIVE_MIN);
        assert!(w[0].0 == ICON_W && !w[0].1);
        let total: f32 = w.iter().map(|(width, _)| width).sum::<f32>() + TAB_GAP * 4.;
        assert!(total <= 244., "it fits its dock: {total}");
    }

    #[test]
    fn a_crowded_rail_is_icons_only_and_still_fits() {
        // The side chat and two plugins beside the five tools, at 260 pt.
        let w = widths(244., 8, Some(0));
        assert!(w.iter().all(|(_, named)| !named));
        let total: f32 = w.iter().map(|(width, _)| width).sum::<f32>() + TAB_GAP * 7.;
        assert!(total <= 244.5, "it fits its dock: {total}");
        assert!(widths(244., 0, None).is_empty());
    }
}
