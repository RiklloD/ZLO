//! Mission control's part of the titlebar: where the camera is, and at the
//! right end how the person is reached, the way to the normal view and the
//! two panels. It is type on the garden itself: nothing is boxed and nothing
//! is coloured, and the ground deepens a little behind it so it stays legible
//! when the lantern passes under.

use rune::{Color, Cursor, El, Icon, Tx, el, row, text};
use rune_kit::Kit;
use zlo_client::mission::MissionPresenceMode;

use super::model::NodeId;
use super::stage::BAND;
use super::{optics, pane};
use crate::design::panels;
use crate::icons;
use crate::state::State;

/// Below this width the sections leave the titlebar to the crumbs.
const SECTIONS_ROOM: f32 = 980.;

/// Type over the garden, held off whatever is behind it.
fn over(s: &State, words: El) -> El {
    if s.palette.light {
        words.text_shadow(0., 0., 6., s.palette.bg.alpha(0.9))
    } else {
        words.text_shadow(0., 1., 5., Color::BLACK.alpha(0.6))
    }
}

/// One step of the way back: pressable, but for the last, which is here.
fn step(s: &State, key: String, label: String, go: Option<fn(&mut State, &mut Tx)>) -> El {
    let p = &s.palette;
    let here = go.is_none();
    let words = text(label.clone())
        .font(optics::word())
        .color(if here { p.text } else { p.text_muted })
        .group_color(p.text)
        .max_w(260.)
        .truncate();
    let mut e = row()
        .key(key)
        .h(28.)
        .px(4.)
        .min_w(0.)
        .shrink()
        .center_y()
        .hover_group()
        .child(over(s, words));
    if let Some(go) = go {
        e = e
            .role("button")
            .label(format!("Back to {label}"))
            .cursor(Cursor::Pointer)
            .no_window_drag()
            .on_press(move |s: &mut State, tx: &mut Tx| {
                tx.animated();
                go(s, tx);
            });
    }
    e
}

/// Where the camera is: "Mission control / Field Notes", and the project
/// when one of its tasks is open. What is open is named on its own sheet.
fn crumbs(s: &State) -> El {
    let m = &s.mission;
    let profile = m
        .focus
        .as_ref()
        .and_then(|id| Some((id, super::profile_name(s, id)?)));
    let project = m.selected.as_ref().and_then(|id| match id {
        NodeId::Task(id) => Some(m.store.locate(id)?.1.title.clone()),
        _ => None,
    });
    let slash = |n: usize| {
        text("/")
            .key(format!("mc-crumb-slash-{n}"))
            .font(optics::line())
            .color(s.palette.text_faint)
            .inert()
    };
    let home: fn(&mut State, &mut Tx) = |s, _| super::overview(s);
    let mut line = row()
        .key("mc-crumbs")
        .min_w(0.)
        .shrink()
        .gap(3.)
        .center_y()
        .child(step(
            s,
            "mc-crumb-home".into(),
            "Mission control".into(),
            profile.is_some().then_some(home),
        ));
    if let Some((id, name)) = profile {
        let planet: fn(&mut State, &mut Tx) = |s, _| super::close_panels(s);
        line = line.child(slash(0)).child(step(
            s,
            format!("mc-crumb-profile-{id}"),
            name,
            m.selected.is_some().then_some(planet),
        ));
        if let Some(title) = project {
            let up: fn(&mut State, &mut Tx) = |s, tx| {
                let Some(NodeId::Task(id)) = s.mission.selected.clone() else {
                    return;
                };
                let project = s.mission.store.locate(&id);
                if let Some(id) = project.map(|(_, p)| p.project_id.clone()) {
                    super::open_project(s, &id, tx);
                }
            };
            line = line
                .child(slash(1))
                .child(step(s, "mc-crumb-project".into(), title, Some(up)));
        }
    }
    line
}

/// The page's own titlebar. It lies over the garden, which goes up under
/// it to the window's edge; what is left bare moves the window.
pub(super) fn band(s: &State, _k: &Kit) -> El {
    let p = &s.palette;
    let from = if s.workspace.sidebar.is_open() {
        12.
    } else {
        crate::workspace::shell::CRUMBS_FROM - 4.
    };
    let ground = if p.light {
        p.bg
    } else {
        p.bg.mix(Color::BLACK, 0.4)
    };
    row()
        .key("mc-band")
        .pin(Some(0.), Some(-BAND), Some(0.), None)
        .h(BAND)
        .pl(from)
        .gap(16.)
        .center_y()
        .window_drag()
        .motion(panels::reveal())
        .child(
            el().key("mc-band-ground")
                .pin(Some(0.), Some(0.), Some(0.), None)
                .h(BAND + 34.)
                .inert()
                .a11y_hidden()
                .linear_gradient(
                    std::f32::consts::PI,
                    [
                        (0., ground.alpha(0.86)),
                        (0.42, ground.alpha(0.68)),
                        (1., ground.alpha(0.)),
                    ],
                ),
        )
        .child(crumbs(s))
        .child(
            row()
                .key("mc-sections")
                .center_y()
                .no_window_drag()
                .children(sections(s)),
        )
        .child(el().grow(1.))
        .child(actions(s))
}

/// How the person is reached, as the sign on its button and in words.
fn presence(mode: MissionPresenceMode) -> (&'static Icon, &'static str) {
    match mode {
        MissionPresenceMode::Here => (
            &icons::BELL,
            "You are here: Nova nudges you, then notifies this computer",
        ),
        MissionPresenceMode::Away => (
            &icons::SMARTPHONE,
            "You are away: what waits on you goes to your phone",
        ),
        MissionPresenceMode::Quiet => (
            &icons::MOON,
            "Quiet: what waits on you only shows in the garden",
        ),
    }
}

fn next_presence(mode: MissionPresenceMode) -> MissionPresenceMode {
    match mode {
        MissionPresenceMode::Here => MissionPresenceMode::Away,
        MissionPresenceMode::Away => MissionPresenceMode::Quiet,
        MissionPresenceMode::Quiet => MissionPresenceMode::Here,
    }
}

/// `All  Dev  Uni`: narrows a crowded garden to one section.
fn sections(s: &State) -> Vec<El> {
    let m = &s.mission;
    let mut names: Vec<&String> = m
        .store
        .map
        .profiles
        .iter()
        .filter_map(|p| p.section.as_ref())
        .collect();
    names.sort();
    names.dedup();
    if m.focus.is_some()
        || m.store.map.profiles.len() <= super::SECTIONS_FROM
        || names.len() < 2
        || m.size[0] < SECTIONS_ROOM
    {
        return Vec::new();
    }
    let p = &s.palette;
    std::iter::once(None)
        .chain(names.into_iter().cloned().map(Some))
        .map(|name| {
            let on = m.section == name;
            let label = name.clone().unwrap_or_else(|| "All".into());
            let words = text(label.clone())
                .font(optics::word())
                .color(if on { p.text } else { p.text_faint })
                .group_color(p.text)
                .max_w(140.)
                .truncate();
            row()
                .key(format!("mc-section-{label}"))
                .h(28.)
                .px(8.)
                .center_y()
                .hover_group()
                .role("button")
                .cursor(Cursor::Pointer)
                .label(format!("Show {label}"))
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    tx.animated();
                    super::show_section(s, name.clone());
                })
                .child(over(s, words))
        })
        .collect()
}

/// One of the panels' toggles, as the normal view draws them.
fn toggle(s: &State, key: &str, label: &str, on: bool, ledger: bool) -> El {
    let p = &s.palette;
    let ink = if on { p.text } else { p.text_muted };
    let glyph = format!("{key}-glyph");
    let glyph = if ledger {
        panels::work_glyph(&glyph, on, panels::GLYPH_PX, ink)
    } else {
        panels::glyph(&glyph, on, true, panels::GLYPH_PX, ink)
    };
    panels::toggle_with(s, key, label, glyph.group_color(p.text))
}

fn actions(s: &State) -> El {
    let p = &s.palette;
    let m = &s.mission;
    let (sign, help) = presence(s.prefs.mission_presence);
    let reached = panels::toggle_with(
        s,
        "mc-presence",
        help,
        rune::icon(sign, 16.)
            .color(p.text_muted)
            .group_color(p.text),
    )
    .on_press(|s: &mut State| {
        let next = next_presence(s.prefs.mission_presence);
        s.update_prefs(|p| p.mission_presence = next);
    });
    let classic = row()
        .key("mc-classic")
        .h(28.)
        .px(9.)
        .center_y()
        .radius(panels::TOGGLE_RADIUS)
        .hover_fill(optics::wash(p))
        .hover_group()
        .press_scale(crate::design::motion::press())
        .role("button")
        .cursor(Cursor::Pointer)
        .label("Classic view")
        .help(zlo_client::mac_or!(
            "Back to the sidebar and chat  ⇧⌘U",
            "Back to the sidebar and chat  Ctrl+Shift+U"
        ))
        .on_press(|s: &mut State| super::classic(s))
        .child(over(
            s,
            text("Classic")
                .font(optics::word())
                .color(p.text_muted)
                .group_color(p.text),
        ));
    let ledger = pane::history(s);
    let label = if ledger {
        zlo_client::mac_or!("Hide history  ⌘J", "Hide history  Ctrl+J")
    } else {
        zlo_client::mac_or!("Show history  ⌘J", "Show history  Ctrl+J")
    };
    let work = (!m.store.map.profiles.is_empty()).then(|| {
        toggle(s, "mc-work-toggle", label, ledger, true).on_press(|s: &mut State, tx: &mut Tx| {
            tx.animated();
            pane::toggle_history(s);
        })
    });
    let side = pane::open(s) && !ledger;
    let label = if side {
        zlo_client::mac_or!("Hide right panel  ⌥⌘B", "Hide right panel")
    } else {
        zlo_client::mac_or!("Show what is going on  ⌥⌘B", "Show what is going on")
    };
    row()
        .key("mc-titlebar")
        .gap(2.)
        .center_y()
        .pr(12.)
        .no_window_drag()
        .child(classic)
        .child(reached)
        .children(work)
        .child(toggle(s, "mc-side-toggle", label, side, false).on_press(
            |s: &mut State, tx: &mut Tx| {
                tx.animated();
                pane::toggle_side(s);
            },
        ))
}
