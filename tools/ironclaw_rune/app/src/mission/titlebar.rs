//! Mission control's part of the titlebar: where the camera is (the
//! crumbs), and at its right end a few quiet words: the way back to the
//! framed view once the camera has been moved, the person's presence, and
//! the classic view. No pills and no colour: what needs the person is
//! Nova's to say.

use rune::{El, TextStyle, Tx, el, row, text};
use rune_kit::Kit;
use zlo_client::mission::MissionPresenceMode;

use super::optics;
use super::stage::BAND;
use crate::state::State;

/// One step of the way back: pressable, but for the last, which is here.
fn step(s: &State, key: String, label: String, go: Option<fn(&mut State, &mut Tx)>) -> El {
    let p = &s.palette;
    let here = go.is_none();
    let mut e = row()
        .key(key)
        .h(24.)
        .px(4.)
        .min_w(0.)
        .center_y()
        .hover_group()
        .child(
            text(label.clone())
                .font(TextStyle::new(13., if here { 500. } else { 450. }))
                .color(if here { p.text } else { p.text_muted })
                .group_color(p.text)
                .max_w(320.)
                .truncate(),
        );
    if let Some(go) = go {
        e = e
            .role("button")
            .label(format!("Back to {label}"))
            .cursor(rune::Cursor::Pointer)
            .no_window_drag()
            .on_press(move |s: &mut State, tx: &mut Tx| {
                tx.animated();
                go(s, tx);
            });
    }
    e
}

/// Where the camera is: "Mission control / Field Notes / Rubric". Each step
/// but the last goes back there.
fn crumbs(s: &State) -> El {
    let m = &s.mission;
    let profile = m.focus.as_ref().and_then(|id| {
        let of = |p: &&zlo_client::mission::MapProfile| &p.profile_id == id;
        m.store
            .map
            .profiles
            .iter()
            .find(of)
            .map(|p| p.display_name.clone())
    });
    let open = m.selected.as_ref().and_then(|id| match id {
        super::NodeId::Project(id) => m.store.project(id).map(|p| p.title.clone()),
        super::NodeId::Task(id) => m.store.task(id).map(|t| t.title.clone()),
        _ => None,
    });
    let slash = |n: usize| {
        text("/")
            .key(format!("mc-crumb-slash-{n}"))
            .font(TextStyle::new(13., 400.))
            .color(s.palette.text_faint)
            .inert()
    };
    let home: fn(&mut State, &mut Tx) = |s, _| super::overview(s);
    let mut line = row()
        .key("mc-crumbs")
        .min_w(0.)
        .gap(2.)
        .center_y()
        .child(step(
            s,
            "mc-crumb-home".into(),
            "Mission control".into(),
            profile.is_some().then_some(home),
        ));
    if let Some(name) = profile {
        let planet: fn(&mut State, &mut Tx) = |s, _| super::close_panels(s);
        line = line.child(slash(0)).child(step(
            s,
            format!("mc-crumb-profile-{name}"),
            name,
            open.is_some().then_some(planet),
        ));
        if let Some(title) = open {
            line =
                line.child(slash(1))
                    .child(step(s, format!("mc-crumb-open-{title}"), title, None));
        }
    }
    line
}

/// The page's own titlebar. It lies over the garden, which goes up under
/// it to the window's edge; what is left bare moves the window.
pub(super) fn band(s: &State, k: &Kit) -> El {
    let from = if s.workspace.sidebar.is_open() {
        8.
    } else {
        crate::workspace::shell::CRUMBS_FROM - 4.
    };
    row()
        .key("mc-band")
        .pin(Some(0.), Some(-BAND), Some(0.), None)
        .h(BAND)
        .pl(from)
        .gap(14.)
        .center_y()
        .window_drag()
        .motion(crate::design::panels::reveal())
        .child(crumbs(s))
        .child(
            row()
                .key("mc-sections")
                .gap(0.)
                .center_y()
                .no_window_drag()
                .children(sections(s)),
        )
        .child(el().grow(1.))
        .child(actions(s, k))
}

fn presence_label(mode: MissionPresenceMode) -> (&'static str, &'static str) {
    match mode {
        MissionPresenceMode::Here => ("Here", "You are here: a nudge, then a notification"),
        MissionPresenceMode::Away => ("Away", "You are away: what needs you goes to your phone"),
        MissionPresenceMode::Quiet => ("Quiet", "Quiet: lime beacons on the map and nothing more"),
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
    line.child(text(label).font(TextStyle::new(11.5, 550.)).color(p.text))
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
    if m.focus.is_some() || m.store.map.profiles.len() <= super::SECTIONS_FROM || names.len() < 2 {
        return Vec::new();
    }
    let p = &s.palette;
    std::iter::once(None)
        .chain(names.into_iter().cloned().map(Some))
        .map(|name| {
            let on = m.section == name;
            let label = name.clone().unwrap_or_else(|| "All".into());
            row()
                .key(format!("mc-section-{label}"))
                .h(22.)
                .px(7.)
                .center_y()
                .hover_group()
                .role("button")
                .cursor(rune::Cursor::Pointer)
                .label(format!("Show {label}"))
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    tx.animated();
                    super::show_section(s, name.clone());
                })
                .child(
                    text(label)
                        .font(TextStyle::new(12.5, if on { 600. } else { 450. }))
                        .color(if on { p.text } else { p.text_faint })
                        .group_color(p.text),
                )
        })
        .collect()
}

/// The titlebar's right end: a few quiet words. What needs the person is
/// Nova's to say, so nothing here is coloured.
fn actions(s: &State, _k: &Kit) -> El {
    let m = &s.mission;
    let mut bar = row()
        .key("mc-titlebar")
        .gap(4.)
        .center_y()
        .pr(8.)
        .no_window_drag();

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
        } else {
            let target = s
                .mission
                .focus
                .clone()
                .or_else(|| s.mission.sky.planets.first().map(|p| p.profile_id.clone()));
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
    bar
}
