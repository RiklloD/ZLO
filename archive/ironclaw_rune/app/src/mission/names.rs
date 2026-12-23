//! The names in the garden and what pressing a body does. Each body the
//! person can reach is a round button that rides on it, and a name that
//! hangs beside it; both are placed by the rig every frame, so none of this
//! is built again while the camera moves.

use rune::{
    Align, Cursor, El, PointerPress, PopupItem, PopupMenu, TextStyle, Tx, col, el, row, text,
};
use zlo_client::mission::{MapProjectState, MapTaskState};

use super::model::NodeId;
use super::orrery::{DISC, NAME_W, PEBBLE_W, Tag};
use super::sky::{Moon, Planet, Sign};
use super::{stage, words};
use crate::state::State;

/// What the pointer is over.
fn hovered(s: &mut State, id: &NodeId, inside: bool, tx: &mut Tx) {
    if inside {
        s.mission.hover = Some(id.clone());
    } else if s.mission.hover.as_ref() == Some(id) {
        s.mission.hover = None;
    }
    // In flight the bodies pass under a pointer that rests: the view hears
    // of it once, when the camera is there.
    if s.mission.rig.flying() {
        s.mission.hand.passing = true;
        tx.live_only();
    }
    tx.wake_after(std::time::Duration::ZERO);
}

/// A press on a body or its name.
pub(super) fn press(s: &mut State, id: &NodeId, tx: &mut Tx) {
    tx.animated();
    // While the person writes, a planet is first who the words are for.
    if super::nova::pressed(s, id) {
        return;
    }
    s.mission.cursor = Some(id.clone());
    match id {
        NodeId::Profile(profile_id) => {
            if s.mission.focus.as_deref() != Some(profile_id.as_str()) {
                super::close_panels(s);
                super::focus_profile(s, profile_id);
            } else if s.mission.selected.is_some() || s.mission.sheet.is_some() {
                super::close_panels(s);
            } else {
                // Its own history is what is left to look at up close.
                super::ledger::open(s, Some(profile_id), tx);
            }
        }
        other => super::open_node(s, other, tx),
    }
}

/// The hands every reachable thing answers to: press, hover, the menu, and
/// a drag that turns the garden wherever it starts.
fn handed(e: El, id: &NodeId, label: String) -> El {
    let (on_press, on_hover, on_menu) = (id.clone(), id.clone(), id.clone());
    e.cursor(Cursor::Pointer)
        .role("button")
        .label(label)
        .click_slop(stage::SLOP)
        .on_drag(|s: &mut State, d: &mut rune::Drag, tx: &mut Tx| {
            stage::dragged(s, d, tx);
        })
        .on_hover_change(move |s: &mut State, inside, tx: &mut Tx| {
            hovered(s, &on_hover, inside, tx);
        })
        .on_secondary_press(move |s: &mut State, at: PointerPress, tx: &mut Tx| {
            context_menu(s, &on_menu, at, tx);
        })
        .on_press(move |s: &mut State, tx: &mut Tx| press(s, &on_press, tx))
}

fn disc(id: &NodeId, tag: &Tag, label: String) -> El {
    handed(
        el().key(id.key())
            .pin(Some(0.), Some(0.), None, None)
            .size(DISC, DISC)
            .radius(DISC / 2.)
            .live_offset(&tag.disc)
            .live_scale(&tag.disc_k),
        id,
        label,
    )
}

/// A name's box, placed and faded by the rig.
fn placed(id: &NodeId, tag: &Tag, align: Align, words: El) -> El {
    let across = match align {
        Align::End => 1.,
        Align::Start => 0.,
        _ => 0.5,
    };
    let column = col()
        .key(format!("mc-name-{}", id.key()))
        .pin(Some(0.), Some(0.), None, None)
        .w(NAME_W)
        .origin(across, 0.)
        .live_offset(&tag.name)
        .live_scale(&tag.name_k)
        .live_opacity(&tag.ink);
    match align {
        Align::End => column.items_end(),
        Align::Start => column.items_start(),
        _ => column.items_center(),
    }
    .child(words)
}

fn line(s: &State, words: String, size: f32, weight: f32, ink: rune::Color) -> El {
    // Raked sand and brass run under the names: each letter keeps a little
    // of the plain floor round it.
    let floor = s.palette.bg;
    text(words)
        .font(TextStyle::new(size, weight))
        .color(ink)
        .text_shadow(0., 0., 3., floor.alpha(0.9))
        .text_shadow(0., 0., 12., floor.alpha(0.8))
        .max_w(NAME_W)
        .truncate()
}

fn planet(s: &State, p: &Planet, out: &mut Vec<El>) {
    let id = NodeId::Profile(p.profile_id.clone());
    let m = &s.mission;
    let (Some(tag), Some(profile)) = (m.rig.tag(&id), m.store.map.profiles.get(p.index)) else {
        return;
    };
    let ink = &s.palette;
    // Built anew when the room for it changes.
    tag.side();
    let most = tag.room();
    let status = words::status(p.tally, profile);
    let spoken: Vec<&str> = status.iter().map(|(w, _)| w.as_str()).collect();
    let label = format!("{}, {}", profile.display_name, spoken.join(", "));
    // A quiet planet has nothing to add to its name.
    let mut said = row().gap(5.);
    for (i, (words, sign)) in words::under(p.tally, profile).iter().enumerate() {
        if i > 0 {
            said = said.child(line(s, "·".into(), 11.5, 400., ink.text_faint));
        }
        said = said.child(line(
            s,
            words.clone(),
            11.5,
            450.,
            words::sign_ink(ink, *sign),
        ));
    }
    out.push(disc(&id, tag, label.clone()));
    out.push(placed(
        &id,
        tag,
        Align::Center,
        handed(col().key("words").items_center().gap(1.), &id, label)
            .a11y_hidden()
            .child(line(s, profile.display_name.clone(), 14., 600., ink.text).max_w(most))
            .child(said),
    ));
}

/// A moon or a pebble: its name and one line, on the side the rig chose.
fn beside(
    s: &State,
    id: NodeId,
    title: String,
    sub: Option<String>,
    sign: Sign,
    out: &mut Vec<El>,
) {
    let Some(tag) = s.mission.rig.tag(&id) else {
        return;
    };
    let p = &s.palette;
    let pebble = matches!(id, NodeId::Task(_));
    let label = match &sub {
        Some(sub) => format!("{title}, {sub}"),
        None => title.clone(),
    };
    let left = tag.side();
    let align = if left { Align::End } else { Align::Start };
    let words = handed(col().key("words"), &id, label.clone()).a11y_hidden();
    let words = if left {
        words.items_end()
    } else {
        words.items_start()
    };
    let quiet = sign == Sign::Still;
    let most = if pebble { PEBBLE_W } else { tag.room() };
    let words = words
        .max_w(most)
        .child(line(
            s,
            title,
            if pebble { 12.5 } else { 13.5 },
            550.,
            if quiet { p.text_muted } else { p.text },
        ))
        .children(sub.map(|sub| {
            let ink = match sign {
                Sign::News => p.text_muted,
                other => words::sign_ink(p, other),
            };
            line(s, sub, 11.5, 400., ink)
        }));
    out.push(disc(&id, tag, label));
    out.push(placed(&id, tag, align, words));
}

fn moon(s: &State, p: &Planet, moon: &Moon, out: &mut Vec<El>) {
    let m = &s.mission;
    let Some(project) = m.store.project(&moon.project_id) else {
        return;
    };
    let _ = p;
    let now = m.now_ms();
    let map = &m.store.map;
    beside(
        s,
        NodeId::Project(moon.project_id.clone()),
        project.title.clone(),
        words::project_line(map, project, moon.sign, now),
        moon.sign,
        out,
    );
    for pebble in &moon.pebbles {
        let Some(task) = m.store.task(&pebble.thread_id) else {
            continue;
        };
        beside(
            s,
            NodeId::Task(pebble.thread_id.clone()),
            task.title.clone(),
            words::task_line(map, task, now),
            pebble.sign,
            out,
        );
    }
}

/// Everything in the garden that has a name or takes a press.
pub(super) fn view(s: &State) -> Vec<El> {
    let m = &s.mission;
    let mut out = Vec::new();
    for p in &m.sky.planets {
        if super::in_section(s, p.index) {
            planet(s, p, &mut out);
        }
    }
    let entered = m.focus.as_deref().or(m.rig.entered());
    for p in &m.sky.planets {
        let here = entered == Some(p.profile_id.as_str());
        // At a planet the others have stepped back, and their moons.
        if !here && (m.focus.is_some() || !super::in_section(s, p.index)) {
            continue;
        }
        for x in &p.moons {
            if here {
                moon(s, p, x, &mut out);
            } else {
                afar(s, x, &mut out);
            }
        }
    }
    out
}

/// A moon seen from the whole garden: what glows there can be pressed, and
/// says what it is while the pointer is on it.
fn afar(s: &State, x: &Moon, out: &mut Vec<El>) {
    let m = &s.mission;
    let id = NodeId::Project(x.project_id.clone());
    let (Some(tag), Some(project)) = (m.rig.tag(&id), m.store.project(&x.project_id)) else {
        return;
    };
    let line = words::project_line(&m.store.map, project, x.sign, m.now_ms());
    // Left, its name goes as it came.
    if m.hover.as_ref() == Some(&id) || tag.ink.get() > 0.02 {
        beside(s, id, project.title.clone(), line, x.sign, out);
        return;
    }
    let label = match line {
        Some(line) => format!("{}, {line}", project.title),
        None => project.title.clone(),
    };
    out.push(disc(&id, tag, label));
}

/// Mark read, Settle, Keep and Open thread, for a project or one of its tasks.
fn context_menu(s: &mut State, id: &NodeId, at: PointerPress, tx: &mut Tx) {
    let thread = match id {
        NodeId::Project(project_id) => s
            .mission
            .store
            .project(project_id)
            .map(|p| p.lead_thread_id.clone()),
        NodeId::Task(thread_id) => Some(thread_id.clone()),
        _ => None,
    };
    let Some(thread) = thread else { return };
    let Some(project_id) = s
        .mission
        .store
        .locate(&thread)
        .map(|(_, project)| project.project_id.clone())
    else {
        return;
    };
    let project = s.mission.store.project(&project_id);
    let keep = project.is_some_and(|p| p.keep);
    let unread = project.is_some_and(|p| {
        p.state == MapProjectState::CompleteUnread
            || p.tasks.iter().any(|t| t.state == MapTaskState::NewResult)
    });
    let menu = PopupMenu::new()
        .item(PopupItem::new("open", "Open full thread"))
        .separator()
        .item(PopupItem::new("read", "Mark read").enabled(unread))
        .item(PopupItem::new("settle", "Settle").enabled(s.mission.store.can_settle(&project_id)))
        .item(PopupItem::new(
            "keep",
            if keep {
                "Stop keeping"
            } else {
                "Keep in the garden"
            },
        ));
    tx.popup_menu(menu, at, move |s: &mut State, picked, tx| match picked {
        Some("open") => super::open_thread(s, &thread),
        Some("read") => super::mark_read(s, &project_id),
        Some("settle") => {
            tx.animated();
            super::settle(s, &project_id, tx)
        }
        Some("keep") => super::toggle_keep(s, &project_id),
        _ => {}
    });
}
