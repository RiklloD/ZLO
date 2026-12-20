//! Mission control's part of the titlebar: where the camera is (the
//! crumbs), and at its right end a few quiet words: the way back to the
//! framed view once the camera has been moved, the person's presence, and
//! the classic view. No pills and no colour: what needs the person is
//! Nova's to say.

use rune::{El, TextStyle, Tx, el, row, text};
use rune_kit::Kit;
use zlo_client::mission::MissionPresenceMode;

use super::sheet::scale;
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
        Some(name) => (format!("Mission control  /  {name}"), leaf(s)),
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
        .radius(7.)
        .continuous_corners()
        .hover_fill(super::optics::brass(p).alpha(0.13))
        .press_scale(crate::design::motion::press())
        .role("button")
        .cursor(rune::Cursor::Pointer);
    if let Some(caption) = caption {
        line = line.child(
            text(caption.to_string())
                .font(TextStyle::new(scale::SECONDARY, 400.))
                .color(p.text_faint),
        );
    }
    line.child(
        text(label.to_string())
            .font(TextStyle::new(scale::BODY, 600.))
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
        word(s, "mc-presence", Some("You are"), &name.to_lowercase())
            .label(format!("Presence: {name}"))
            .help(help)
            .on_press(|s: &mut State| {
                let next = next_presence(s.prefs.mission_presence);
                s.update_prefs(|p| p.mission_presence = next);
            }),
    );

    bar = bar
        .child(
            el().w(1.)
                .h(13.)
                .mx(3.)
                .inert()
                .fill(super::optics::brass(&s.palette).alpha(0.32)),
        )
        .child(
            word(s, "mc-classic", None, "Classic")
                .label("Classic view")
                .help(zlo_client::mac_or!(
                    "Back to the sidebar and chat  ⇧⌘U",
                    "Back to the sidebar and chat  Ctrl+Shift+U"
                ))
                .on_press(|s: &mut State| super::classic(s)),
        );
    Some(bar)
}
