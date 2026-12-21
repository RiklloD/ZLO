//! Mission control's part of the titlebar: where the camera is (the
//! crumbs), and at its right end a few quiet words: the way back to the
//! framed view once the camera has been moved, the person's presence, and
//! the classic view. No pills and no colour: what needs the person is
//! Nova's to say.

use rune::{El, TextStyle, Tx, el, row, text};
use rune_kit::Kit;
use zlo_client::mission::MissionPresenceMode;

use super::optics;
use crate::state::State;

/// The breadcrumb: "Mission control / All profiles", or the focused profile
/// and the open node.
pub fn crumbs(s: &State) -> (String, String) {
    let m = &s.mission;
    let profile = m.focus.as_ref().and_then(|id| {
        m.store
            .map
            .profiles
            .iter()
            .find(|p| &p.profile_id == id)
            .map(|p| p.display_name.clone())
    });
    match profile {
        // Two spaces a side: the same rhythm as the slash the titlebar
        // itself sets between a parent and its leaf.
        Some(name) => (format!("MISSION CONTROL  /  {name}"), leaf(s)),
        None => ("MISSION CONTROL".into(), "All profiles".into()),
    }
}

/// The open node's name, else the level's.
fn leaf(s: &State) -> String {
    let m = &s.mission;
    let open = m.selected.as_ref().and_then(|id| match id {
        super::NodeId::Project(project_id) => m.store.project(project_id).map(|p| p.title.clone()),
        super::NodeId::Task(thread_id) => m.store.task(thread_id).map(|t| t.title.clone()),
        _ => None,
    });
    open.unwrap_or_else(|| m.camera.level.label().into())
}

fn presence_label(mode: MissionPresenceMode) -> (&'static str, &'static str) {
    match mode {
        MissionPresenceMode::Here => ("Here", "You are here: a nudge, then a notification"),
        MissionPresenceMode::Away => ("Away", "You are away: what needs you goes to your phone"),
        MissionPresenceMode::Quiet => (
            "Quiet",
            "Quiet: lime beacons on the map and nothing more",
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

/// One quiet word of the titlebar: type, no chip. It takes the full ink
/// under the pointer.
fn word(s: &State, key: &str, caption: Option<&str>, label: &str) -> El {
    let p = &s.palette;
    let mut line = row()
        .key(key.to_string())
        .h(22.)
        .px(7.)
        .gap(5.)
        .center_y()
        .radius(optics::CONTROL_RADIUS)
        .hover_fill(p.hover)
        .press_scale(crate::design::motion::press())
        .role("button")
        .cursor(rune::Cursor::Pointer);
    if let Some(caption) = caption {
        line = line.child(
            text(caption)
                .font(TextStyle::new(11.5, 400.))
                .color(p.text_faint),
        );
    }
    line.child(
        text(label)
            .font(TextStyle::new(11.5, 550.))
            .color(p.text),
    )
}

/// The titlebar's right end: a few quiet words. What needs the person is
/// Nova's to say (its deck counts it), so nothing here is coloured.
pub fn titlebar_actions(s: &State, _k: &Kit) -> Option<El> {
    let m = &s.mission;
    let mut bar = row().key("mc-titlebar").gap(4.).center_y().pr(8.);

    // Only once the person has moved the camera themselves.
    if m.camera.touched {
        bar = bar.child(
            word(s, "mc-reset", None, "Reset view")
                .label("Reset the view")
                .help("Back to where the map was framed  0")
                .on_press(|s: &mut State, tx: &mut Tx| {
                    tx.animated();
                    super::refit(s, false);
                }),
        );
    }

    let mode = s.prefs.mission_presence;
    let (name, help) = presence_label(mode);
    bar = bar.child(
        word(s, "mc-presence", Some("You are"), name)
            .label(format!("Presence: {name}"))
            .help(help)
            .on_press(|s: &mut State| {
                let next = next_presence(s.prefs.mission_presence);
                s.update_prefs(|p| p.mission_presence = next);
            }),
    );

    // Toggle capsule matching normal view: workspace (ledger) + right sidebar (Nova/sheet).
    let work_open = m.ledger.is_some();
    let side_open = m.sheet.is_some();
    let p = &s.palette;
    let work_toggle = crate::design::panels::toggle_with(
        s,
        "mc-work-toggle",
        if work_open {
            "Hide ledger"
        } else {
            "Show ledger"
        },
        crate::design::panels::work_glyph(
            "mc-work-toggle-glyph",
            work_open,
            crate::design::panels::GLYPH_PX,
            if work_open { p.text } else { p.text_muted },
        )
        .group_color(p.text),
    )
    .on_press(|s: &mut State, tx: &mut Tx| {
        tx.animated();
        if s.mission.ledger.is_some() {
            s.mission.ledger = None;
            super::refit(s, false);
        } else {
            let target = s.mission.focus.clone().or_else(|| {
                s.mission
                    .placed
                    .profiles
                    .first()
                    .map(|pp| pp.profile_id.clone())
            });
            if let Some(pid) = target {
                super::ledger::open(s, &pid, tx);
            }
        }
    });
    let side_toggle = crate::design::panels::toggle_with(
        s,
        "mc-side-toggle",
        if side_open {
            "Hide right sidebar"
        } else {
            "Show Nova sidebar"
        },
        crate::design::panels::glyph(
            "mc-side-toggle-glyph",
            side_open,
            true,
            crate::design::panels::GLYPH_PX,
            if side_open { p.text } else { p.text_muted },
        )
        .group_color(p.text),
    )
    .on_press(|s: &mut State, tx: &mut Tx| {
        tx.animated();
        if s.mission.sheet.is_some() {
            super::sheet::close(s);
            super::refit(s, false);
        } else {
            super::sheet::open_nova(s, tx);
        }
    });
    let capsule_bg = if p.light {
        rune::Color::BLACK.alpha(0.04)
    } else {
        rune::Color::WHITE.alpha(0.05)
    };
    let active = |btn: El, on: bool| {
        if on {
            btn.fill(if p.light { p.surface_card } else { p.active })
                .border(1., p.border_strong)
        } else {
            btn
        }
    };
    let toggles = row()
        .key("mc-titlebar-toggles")
        .h(crate::design::panels::TOGGLE_SIZE + 6.)
        .px(4.)
        .gap(2.)
        .items_center()
        .radius(10.)
        .fill(capsule_bg)
        .border(1., p.border)
        .no_window_drag()
        .child(active(work_toggle, work_open))
        .child(active(side_toggle, side_open));

    bar = bar
        .child(
            el().w(1.)
                .h(13.)
                .mx(3.)
                .inert()
                .fill(optics::rule(&s.palette)),
        )
        .child(
            word(s, "mc-classic", None, "Classic")
                .label("Classic view")
                .help(zlo_client::mac_or!(
                    "Back to the sidebar and chat  ⇧⌘U",
                    "Back to the sidebar and chat  Ctrl+Shift+U"
                ))
                .on_press(|s: &mut State| super::classic(s)),
        )
        .child(el().w(4.))
        .child(toggles);
    Some(bar)
}
