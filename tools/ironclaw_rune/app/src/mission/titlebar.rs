//! Mission control's part of the titlebar: where the camera is (the crumbs
//! and the level), the presence pill, the count of what needs the person,
//! and the way back to the classic view.

use rune::{El, TextStyle, Tx, el, row, text};
use rune_kit::Kit;
use zlo_client::mission::MissionPresenceMode;

use super::camera::Level;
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
        Some(name) => (format!("Mission control / {name}"), leaf(s)),
        None => ("Mission control".into(), "All profiles".into()),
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
        MissionPresenceMode::Quiet => ("Quiet", "Quiet: amber dots on the map and nothing more"),
    }
}

fn next_presence(mode: MissionPresenceMode) -> MissionPresenceMode {
    match mode {
        MissionPresenceMode::Here => MissionPresenceMode::Away,
        MissionPresenceMode::Away => MissionPresenceMode::Quiet,
        MissionPresenceMode::Quiet => MissionPresenceMode::Here,
    }
}

/// A titlebar pill: a dot and a few words on the chip fill.
fn pill(s: &State, key: &str, dot: rune::Color, label: String, ink: rune::Color) -> El {
    let p = &s.palette;
    row()
        .key(key.to_string())
        .h(26.)
        .px(10.)
        .gap(7.)
        .center_y()
        .radius(13.)
        .border(1., dot.alpha(0.19))
        .fill(dot.alpha(0.085))
        .hover_fill(p.active)
        .press_scale(crate::design::motion::press())
        .child(
            el().size(7., 7.)
                .radius(3.5)
                .fill(dot)
                .shadow(0., 6., dot.alpha(0.4)),
        )
        .child(text(label).font(TextStyle::new(12.5, 500.)).color(ink))
}

/// The pills at the titlebar's right end.
pub fn titlebar_actions(s: &State, k: &Kit) -> Option<El> {
    let p = &s.palette;
    let m = &s.mission;
    let mut bar = row().key("mc-bar").gap(8.).center_y().pr(12.);

    // The level, quiet: it changes as the camera moves between distances.
    if m.focus.is_none() {
        bar = bar.child(
            text(m.camera.level.label())
                .key(format!("mc-level-{:?}", m.camera.level))
                .font(TextStyle::new(12., 400.))
                .color(p.text_faint)
                .transition(rune::Transition::opacity()),
        );
    } else if m.camera.level == Level::L3 && m.camera.viewport[0] >= super::INDEX_MIN_W {
        bar = bar.child(
            text("Esc closes the sheet")
                .key("mc-level-hint")
                .font(TextStyle::new(12., 400.))
                .color(p.text_faint),
        );
    }

    let needs = m.store.map.attention.len();
    if needs > 0 {
        let nudged = m.store.map.attention.iter().any(|a| a.nudged_at.is_some());
        let label = if needs == 1 {
            "1 needs you".to_string()
        } else {
            format!("{needs} need you")
        };
        let mut attention = pill(s, "mc-attention", p.warning, label.clone(), p.warning)
            .role("button")
            .label(format!("{label}. Go to the next one"))
            .help("Next thing that needs you  Space")
            .on_press(|s: &mut State, tx: &mut Tx| {
                super::next_attention(s, tx);
            });
        if nudged {
            // Left unseen past its wait: the pill stands out until it is seen.
            attention = attention.border(1., p.warning.alpha(0.7));
        }
        bar = bar.child(attention);
    }

    let mode = s.prefs.mission_presence;
    let (name, help) = presence_label(mode);
    let dot = match mode {
        MissionPresenceMode::Here => p.success,
        MissionPresenceMode::Away => p.text_muted,
        MissionPresenceMode::Quiet => p.text_faint,
    };
    bar = bar.child(
        pill(s, "mc-presence", dot, name.to_string(), p.text)
            .role("button")
            .label(format!("Presence: {name}"))
            .help(help)
            .on_press(|s: &mut State| {
                let next = next_presence(s.prefs.mission_presence);
                s.update_prefs(|p| p.mission_presence = next);
            }),
    );

    bar = bar.child(
        rune_kit::Button::new("Classic")
            .variant(rune_kit::ButtonVariant::Ghost)
            .control_size(rune_kit::ControlSize::Small)
            .help(zlo_client::mac_or!(
                "Back to the sidebar and chat  ⇧⌘U",
                "Back to the sidebar and chat  Ctrl+Shift+U"
            ))
            .on_press(super::classic)
            .build(k)
            .key("mc-classic"),
    );
    Some(bar)
}
