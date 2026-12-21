//! The stage: the world layer with every profile on it, the orange diamonds,
//! and the pointer's ways of moving the camera (drag, wheel, pinch).

use std::sync::LazyLock;

use rune::{Cursor, Cx, El, ElementShader, Phase, ShaderSpec, TextStyle, Tx, col, el, row, text};
use rune_kit::Kit;
use zlo_client::mission::{AttentionItem, MapTaskState};

use super::camera::{HALF, Level, WORLD};
use super::layout::Placed;
use super::model::{self, NodeId};
use super::{
    ATTENTION_D, ATTENTION_HIT, CLICK_SLOP, INDEX_W, NEIGHBOUR_NAME_HALF, ambient, back, far,
    focus_profile, in_section, index, index_shown, ledger, lively, motion, near, nova, optics,
    panel_room, resized, sheet, show_section, stage_edges, strip_shown,
};
use super::{open_node, see, thread_of};
use crate::state::State;

/// How much a wheel delta of one point zooms (as an exponent): a 40 pt
/// notch is a sixth closer.
const WHEEL_ZOOM: f32 = 0.004;
/// Clear page kept round a stepped-back neighbour that shows, and the
/// room its name takes under its dial.
const NEIGHBOUR_AIR: f32 = 12.;
const NEIGHBOUR_NAME_ROOM: f32 = 34.;

/// Seconds for a working link's light to run from a task to its project.
const LINK_PERIOD: f64 = 2.2;

static ATMOSPHERE: LazyLock<ShaderSpec> =
    LazyLock::new(|| ShaderSpec::new(include_str!("shaders/atmosphere.wgsl")));

/// A matte soot / alabaster stage with delicate concentric lunar orbital rings
/// and static powder-coat grain. No clock: idle frames cost zero work.
fn atmosphere(s: &State) -> El {
    let p = &s.palette;
    let [vw, _] = s.mission.camera.viewport;
    let [left, right] = stage_edges(s);
    let centre = [((left + right) / 2. / vw.max(1.)).clamp(0., 1.), 0.52];
    let light = optics::label_ground(p);
    let bronze = optics::bronze(p);
    let ground = optics::ground(p);
    // Subtle radial warmth + grain always; flat concentric rings only in L2/L3.
    let base_r = if super::orbit::active(s) {
        1_000_000.
    } else {
        145.
    };
    el().key(if p.light {
        "mc-air-light"
    } else {
        "mc-air-dark"
    })
    .pin(Some(0.), Some(0.), Some(0.), Some(0.))
    .inert()
    .a11y_hidden()
    .fill(ground)
    .shader(
        ElementShader::new(&*ATMOSPHERE)
            .uniform_color(ground)
            .uniform_color(light)
            .uniform_color(bronze)
            .uniform_f32(base_r)
            .uniform_vec2(centre)
            .uniform_f32(if p.light { 1. } else { 0. }),
    )
}

/// Where an attention item's dot sits: on its task, else on its project,
/// its profile's "+ n more" or the core.
pub(super) fn attention_pos(placed: &Placed, item: &AttentionItem) -> Option<[f32; 2]> {
    let pp = placed
        .profiles
        .iter()
        .find(|p| p.profile_id == item.profile_id)?;
    let project = pp
        .projects
        .iter()
        .find(|pj| pj.project_id == item.root_thread_id);
    let task = project.and_then(|pj| {
        pj.tasks
            .iter()
            .find(|t| t.thread_id == item.thread_id)
            .map(|t| t.pos)
    });
    task.or(project.map(|pj| pj.pos)).or(Some(pp.center))
}

/// Drag handler for orbiting the 3D overview planet system.
pub(super) fn orbit_pan(s: &mut State, d: &rune::Drag, _tx: &mut Tx) -> bool {
    let far = d.dx.abs().max(d.dy.abs()) > CLICK_SLOP;
    let camera = &mut s.mission.camera;
    match d.phase {
        Phase::Down => {
            camera.begin_orbit_drag();
            false
        }
        Phase::Move => {
            if far || camera.panning {
                camera.drag_orbit_to(d.dx, d.dy);
            }
            false
        }
        Phase::Up => {
            let orbited = camera.end_drag();
            !orbited && !d.cancelled()
        }
    }
}

/// The orange diamonds: real elements at every level, one per node that needs
/// the person, pinging while any of its items is unseen.
fn attention_dots(s: &State) -> Vec<El> {
    let p = &s.palette;
    let live = lively(s);
    // Up close only the focused profile's dots show: a neighbour's step
    // back with it, and do not ping.
    let m = &s.mission;
    let stepped_back = |profile_id: &str| {
        m.camera.level >= Level::L2 && m.focus.as_deref().is_some_and(|f| f != profile_id)
    };
    let mut placed: Vec<[f32; 2]> = Vec::new();
    let mut dots = Vec::new();
    for item in &s.mission.store.map.attention {
        let Some(pos) = attention_pos(&s.mission.placed, item) else {
            continue;
        };
        if placed.contains(&pos) {
            continue;
        }
        placed.push(pos);
        let unseen = s
            .mission
            .store
            .unseen()
            .any(|a| attention_pos(&s.mission.placed, a) == Some(pos));
        let key = format!("mc-attn-{}", item.source_ref);
        let source = item.source_ref.clone();
        let d = if m.camera.level >= Level::L2 {
            ATTENTION_D
        } else {
            13.
        };
        // The diamond in a wider box that takes the pointer: at
        // the overview it is the only thing to press on its node.
        let (hit, o) = (ATTENTION_HIT, (ATTENTION_HIT - d) / 2.);
        let mut dot = el()
            .key(key.clone())
            .pin(
                Some(HALF + pos[0] - hit / 2.),
                Some(HALF + pos[1] - hit / 2.),
                None,
                None,
            )
            .size(hit, hit)
            .screen_box(true);
        let ink = optics::orange(p);
        if stepped_back(&item.profile_id) {
            // A neighbour that stepped back is its dial: its beacons go with its tasks.
            dots.push(
                dot.inert()
                    .opacity(0.)
                    .opacity_motion(far::dim_motion())
                    .child(
                        el().key(format!("{key}-dot"))
                            .pin(Some(o), Some(o), None, None)
                            .size(d, d)
                            .radius(d / 2.)
                            .fill(ink),
                    ),
            );
            continue;
        }
        // Back the circular beacon with an opaque ground well so the
        // underlying task node never doubles behind it.
        dot = dot.child(optics::diamond(d + 4., optics::ground(p)).pin(
            Some(o - 2.),
            Some(o - 2.),
            None,
            None,
        ));
        if let Some(ping) = motion::ping(&key, d, ink, unseen && live) {
            dot = dot.child(ping.pin(Some(o), Some(o), None, None));
        }
        dots.push(
            dot.opacity(1.)
                .opacity_motion(far::dim_motion())
                .cursor(Cursor::Pointer)
                .press_scale(crate::design::motion::press())
                .role("button")
                .label(format!("Needs you: {}", item.question))
                // It sits over its node: hovering it inspects the node.
                .on_hover_change({
                    let node = if s.mission.store.task(&item.thread_id).is_some() {
                        NodeId::Task(item.thread_id.clone())
                    } else {
                        NodeId::Project(item.root_thread_id.clone())
                    };
                    move |s: &mut State, inside, tx: &mut Tx| near::hovered(s, &node, inside, tx)
                })
                // A drag that starts on it moves the map all the same.
                .click_slop(CLICK_SLOP)
                .on_drag(|s: &mut State, d: &mut rune::Drag, tx: &mut Tx| {
                    pan(s, d, tx);
                })
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    let item = s
                        .mission
                        .store
                        .map
                        .attention
                        .iter()
                        .find(|a| a.source_ref == source)
                        .cloned();
                    if let Some(item) = item {
                        go_to_attention(s, &item, tx);
                    }
                })
                .child(optics::task_mark(
                    el().key(format!("{key}-dot"))
                        .pin(Some(o), Some(o), None, None),
                    d,
                    p,
                    MapTaskState::NeedsYou,
                )),
        );
    }
    dots
}

/// A drag that moves the map, wherever it starts: on empty map or on a
/// profile's ring. Lands on the camera's live values; only the first move
/// (the hand closes, the camera is now the person's) and the release
/// commit. Returns whether the gesture ended as a press instead.
pub(super) fn pan(s: &mut State, d: &rune::Drag, tx: &mut Tx) -> bool {
    let far = d.dx.abs().max(d.dy.abs()) > CLICK_SLOP;
    let camera = &mut s.mission.camera;
    match d.phase {
        Phase::Down => {
            camera.begin_drag();
            tx.live_only();
            false
        }
        Phase::Move => {
            // Once past the slop the map follows the pointer 1:1, back
            // inside it too.
            let began = (far || camera.panning) && camera.drag_to(d.dx, d.dy);
            if !began {
                tx.live_only();
            }
            false
        }
        Phase::Up => {
            let panned = camera.end_drag();
            if !panned && d.cancelled() {
                tx.live_only();
            }
            !panned && !d.cancelled()
        }
    }
}

/// A zoom about the pointer: the pinch, the wheel with `mod` held, and a
/// mouse wheel's notches (`eased`: each notch glides instead of jumping).
/// Lands on the camera's live values; only a level change commits.
fn zoomed(s: &mut State, x: f32, y: f32, factor: f32, eased: bool, tx: &mut Tx) {
    let was_touched = s.mission.camera.touched;
    let level = s.mission.camera.zoom_about(x, y, factor, eased);
    let level = match level {
        // A node stays open while the scale stays in the profile range.
        Level::L2 if s.mission.sheet.as_ref().is_some_and(|x| !x.nova) => Level::L3,
        level => level,
    };
    if level == s.mission.camera.level {
        // The first move by hand redraws once: names are no longer fitted
        // to where the camera was sent.
        if was_touched {
            tx.live_only();
        }
        return;
    }
    s.mission.camera.level = level;
    if level >= Level::L2 {
        // Zoomed in by hand: the profile under the pointer is the near one.
        let at = s.mission.camera.world_at(x, y);
        let nearest = s
            .mission
            .placed
            .profiles
            .iter()
            .min_by(|a, b| {
                let d = |c: [f32; 2]| (c[0] - at[0]).powi(2) + (c[1] - at[1]).powi(2);
                d(a.center).total_cmp(&d(b.center))
            })
            .map(|p| p.profile_id.clone());
        s.mission.focus = nearest;
    } else {
        s.mission.focus = None;
        s.mission.selected = None;
        s.mission.sheet = None;
        s.mission.drawer = None;
    }
}

/// Whether a stepped-back neighbour shows: only whole. Its dial and its
/// name clear the index, Nova's deck and the page's edges where the camera
/// was sent, and no panel is open (the stage beside one is the focused
/// profile's). Once the person moves the map by hand it is theirs: every
/// neighbour shows, wherever it is.
fn neighbour_shows(s: &State, pp: &super::layout::PlacedProfile) -> bool {
    let m = &s.mission;
    if m.camera.touched {
        return true;
    }
    if m.sheet.is_some() || m.ledger.is_some() {
        return false;
    }
    let [x, y] = m.camera.screen_of(pp.center);
    let r = far::CORE_SHAPE_R * super::shapes::REACH * m.camera.k() + 6.;
    let half = NEIGHBOUR_NAME_HALF.max(r);
    let [left, right] = stage_edges(s);
    let [_, vh] = m.camera.viewport;
    let inside = x - half >= left + NEIGHBOUR_AIR
        && x + half <= right - NEIGHBOUR_AIR
        && y - r >= NEIGHBOUR_AIR
        && y + r + NEIGHBOUR_NAME_ROOM <= vh - NEIGHBOUR_AIR;
    let under_nova = nova::keep_clear(s, panel_room(s))
        .is_some_and(|[nx, _, nw, nh]| x + half > nx && x - half < nx + nw && y - r < nh);
    // Nor on the focused profile's names, which run a label's width out of
    // its ring.
    let on_focus = m
        .focus
        .as_ref()
        .and_then(|id| m.placed.profiles.iter().find(|f| &f.profile_id == id))
        .is_some_and(|f| {
            let [fx, fy] = m.camera.screen_of(f.center);
            let reach = f.radius * m.camera.k();
            (x - fx).abs() < reach + near::LABEL_W + half
                && (y - fy).abs() < reach + NEIGHBOUR_NAME_ROOM + r
        });
    inside && !under_nova && !on_focus
}

/// Clear room between a section's heading and the rings under it.
pub(super) const SECTION_GAP: f32 = 8.;

pub fn view(s: &State, _cx: &mut Cx<State>, k: &Kit, _layer: &mut Vec<El>) -> El {
    let p = &s.palette;
    let m = &s.mission;
    let orbital = super::orbit::active(s);
    let level = m.camera.level;
    let near_level = level >= Level::L2;
    let mut children: Vec<El> = Vec::new();
    let [vw, vh] = m.camera.viewport;
    let panel = panel_room(s);
    let [clip_l, stage_r] = stage_edges(s);
    let clip_r = vw - stage_r;

    let stage = if orbital {
        let live = lively(s);
        let planets = super::orbit::planets(s);
        // Hide a back planet's text when a closer planet's body sits right over it.
        let mut planet_els: Vec<El> = vec![super::orbit::rings_layer(s)];
        for (idx, pl) in planets.iter().enumerate() {
            if let Some(pp) = m.placed.profiles.get(pl.index)
                && let Some(profile) = m.store.map.profiles.get(pp.index)
            {
                let occluded = planets[idx + 1..].iter().any(|front| {
                    let dx = (front.screen[0] - pl.screen[0]).abs();
                    let dy = (front.screen[1] - (pl.screen[1] + 24. * pl.scale)).abs();
                    dx < 66. * front.scale && dy < 44. * front.scale
                });
                planet_els.extend(far::planet(s, pp, profile, *pl, !occluded));
            }
        }
        // Attention beacons ride on their orbiting planets (real mc-attn-* elements).
        let mut seen_profiles = std::collections::HashSet::new();
        for item in &m.store.map.attention {
            if !seen_profiles.insert(item.profile_id.clone()) {
                continue;
            }
            let Some(pl) = planets
                .iter()
                .find(|pl| m.placed.profiles.get(pl.index).is_some_and(|p| p.profile_id == item.profile_id))
            else {
                continue;
            };
            let unseen = m
                .store
                .unseen()
                .any(|a| a.profile_id == item.profile_id);
            let key = format!("mc-attn-{}", item.source_ref);
            let source = item.source_ref.clone();
            let d = (11. * pl.scale).clamp(8., 15.);
            let hit = ATTENTION_HIT;
            let o = (hit - d) / 2.;
            let bx = pl.screen[0] + 18. * pl.scale;
            let by = pl.screen[1] - 18. * pl.scale;
            let ink = optics::orange(p);
            let mut dot = el()
                .key(key.clone())
                .pin(Some(bx - hit / 2.), Some(by - hit / 2.), None, None)
                .size(hit, hit)
                .cursor(Cursor::Pointer)
                .role("button")
                .label(format!("Needs you: {}", item.question))
                .child(optics::diamond(d + 4., optics::ground(p)).pin(
                    Some(o - 2.),
                    Some(o - 2.),
                    None,
                    None,
                ));
            if let Some(ping) = motion::ping(&key, d, ink, unseen && live) {
                dot = dot.child(ping.pin(Some(o), Some(o), None, None));
            }
            dot = dot
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    let item = s
                        .mission
                        .store
                        .map
                        .attention
                        .iter()
                        .find(|a| a.source_ref == source)
                        .cloned();
                    if let Some(item) = item {
                        go_to_attention(s, &item, tx);
                    }
                })
                .child(optics::task_mark(
                    el().key(format!("{key}-dot"))
                        .pin(Some(o), Some(o), None, None),
                    d,
                    p,
                    MapTaskState::NeedsYou,
                ));
            planet_els.push(dot);
        }
        planet_els.extend(near::flares(s));
        el().key("mc-stage")
            .pin(Some(clip_l), Some(0.), Some(clip_r), Some(0.))
            .clip_rounded(0.)
            .children(planet_els)
    } else {
        if m.placed.sections.len() > 1 {
            for section in &m.placed.sections {
                let Some(name) = &section.name else { continue };
                children.push(
                    col()
                        .key(format!("mc-section-{name}"))
                        .pin(
                            Some(HALF + section.center[0] - 150.),
                            Some(HALF + section.top - 40.),
                            None,
                            None,
                        )
                        .w(300.)
                        .h(40.)
                        .origin(0.5, 1.)
                        .pb(SECTION_GAP)
                        .justify_end()
                        .items_center()
                        .screen_box(true)
                        .inert()
                        .child(
                            text(name.to_uppercase())
                                .font(TextStyle::new(10.5, 500.).mono().tracking(1.4))
                                .color(optics::bronze(p).alpha(0.92)),
                        ),
                );
            }
        }
        let mut near: Vec<El> = Vec::new();
        for pp in &m.placed.profiles {
            let Some(profile) = m.store.map.profiles.get(pp.index) else {
                continue;
            };
            if !in_section(s, pp.index) {
                continue;
            }
            let focused = m.focus.as_deref() == Some(pp.profile_id.as_str());
            let dim = near_level && m.focus.is_some() && !focused;
            let look = far::Look {
                level,
                dim,
                hidden: dim && !neighbour_shows(s, pp),
                flying: dim && m.motion.journeying(),
                near: near::drawn(s, &pp.profile_id),
            };
            let mut drop = 0.;
            if look.near {
                (near, drop) = near::profile(s, pp, profile, &mut children);
            }
            children.extend(far::profile(s, pp, profile, look, drop));
        }
        if !near.is_empty() {
            children.push(
                motion::flow(LINK_PERIOD, ambient(s))
                    .pin(Some(HALF), Some(HALF), None, None)
                    .a11y_hidden(),
            );
        }
        children.extend(near);
        children.extend(near::flares(s));
        children.extend(attention_dots(s));
        children.extend(ledger::drawer(s));

        let world = m.camera.bind(
            el().key("mc-world")
                .pin(Some(0.), Some(0.), None, None)
                .size(WORLD, WORLD)
                .origin(0., 0.)
                .children(children),
        );
        el().key("mc-stage")
            .pin(Some(clip_l), Some(0.), Some(clip_r), Some(0.))
            .clip_rounded(0.)
            .child(
                el().key("mc-stage-page")
                    .pin(Some(-clip_l), Some(0.), None, None)
                    .size(vw.max(1.), vh.max(1.))
                    .child(world),
            )
    };
    let viewport = el()
        .key("mc-viewport")
        .pin(Some(0.), Some(0.), Some(0.), Some(0.))
        .clip_rounded(0.)
        .cursor(if m.camera.panning {
            Cursor::Grabbing
        } else {
            Cursor::Grab
        })
        .on_wheel(|s: &mut State, e: rune::WheelEvent, tx: &mut Tx| {
            let wheel = !e.precise || e.notch;
            if super::orbit::active(s) {
                if e.mods.cmd || e.mods.ctrl || wheel {
                    let by = if e.dy != 0. { e.dy } else { e.dx };
                    let before = s.mission.camera.orbit_zoom();
                    s.mission.camera.orbit_zoom_by((by * WHEEL_ZOOM).exp());
                    if by > 0. && before >= super::orbit::MAX_ZOOM - 0.02
                        && let Some(front) = super::orbit::frontmost_profile(s)
                    {
                        tx.animated();
                        focus_profile(s, &front, tx);
                    }
                } else {
                    s.mission
                        .camera
                        .orbit_by(-e.dx * 0.0052, -e.dy * 0.0036);
                }
                return true;
            }
            if e.mods.cmd || e.mods.ctrl || wheel {
                let by = if e.dy != 0. { e.dy } else { e.dx };
                zoomed(s, e.x, e.y, (by * WHEEL_ZOOM).exp(), wheel, tx);
            } else {
                let was_touched = s.mission.camera.touched;
                s.mission.camera.pan_by(e.dx, e.dy);
                if was_touched {
                    tx.live_only();
                }
            }
            true
        })
        .on_magnify(|s: &mut State, e: rune::MagnifyEvent, tx: &mut Tx| {
            if super::orbit::active(s) {
                s.mission.camera.orbit_zoom_by(1. + e.delta);
                return true;
            }
            zoomed(s, e.x, e.y, 1. + e.delta, false, tx);
            true
        })
        .on_drag(|s: &mut State, d: &mut rune::Drag, tx: &mut Tx| {
            if super::orbit::active(s) {
                let _ = orbit_pan(s, d, tx);
            } else if pan(s, d, tx) {
                back(s);
            }
        })
        .child(stage);
    let mut page = el()
        .key("mission")
        .w_full()
        .h_full()
        .fill(p.bg)
        .child(atmosphere(s))
        .on_layout(|s: &mut State, rect: [f32; 4]| resized(s, [rect[2], rect[3]]))
        // Words, symbols and the painted dial all occlude the tether.
        .children(sheet::tether(s))
        .child(viewport)
        .child(
            el().pin(Some(0.), Some(0.), Some(0.), None)
                .h(1.)
                .fill(optics::rule(p))
                .inert(),
        );
    if !s.prefs.status_bar_hidden {
        page = page.child(
            el().pin(Some(0.), None, Some(0.), Some(0.))
                .h(1.)
                .fill(optics::rule(p))
                .inert(),
        );
    }
    if index_shown(s) {
        page = page.child(index::view(s, INDEX_W));
    }
    if strip_shown(s) {
        page = page.child(section_strip(s));
    }
    if super::legend_shown(s) {
        page = page.child(legend(s));
    }
    // A side panel over the map: the sheet, else the ledger, tied to its
    // node by a tether under it.
    if let Some(side) = sheet::view(s, k).or_else(|| ledger::view(s)) {
        page = page.child(side);
    }
    // Nova's deck stays, whatever is open, centred in what the panel
    // leaves: its sightline, the deck, the pulse of a send.
    page.children(nova::view(s, k, panel))
}

/// What a node's look says, in one quiet line under the focused profile:
/// the six states a task is drawn in, each beside its own mark.
fn legend(s: &State) -> El {
    use zlo_client::mission::MapTaskState as T;
    let p = &s.palette;
    const D: f32 = 12.;
    let mark = |state| optics::task_mark(el(), D, p, state);
    let items = [
        (T::NeedsYou, "Needs you"),
        (T::Working, "Running"),
        (T::NewResult, "New result"),
        (T::Queued, "Queued"),
        (T::Broken, "Stopped"),
        (T::Done, "Done"),
    ];
    let [left, right] = stage_edges(s);
    row()
        .key("mc-legend")
        .pin(
            Some(left),
            None,
            Some((s.mission.camera.viewport[0] - right).max(0.)),
            Some(12.),
        )
        .h(22.)
        .center()
        .gap(20.)
        .inert()
        .a11y_hidden()
        .children(items.into_iter().map(|(state, words)| {
            row().gap(7.).center_y().child(mark(state)).child(
                text(words)
                    .font(TextStyle::new(11.5, 500.))
                    .color(p.text_muted),
            )
        }))
}

/// `All · Home · Study · Work`: narrows a crowded map to one section.
fn section_strip(s: &State) -> El {
    let p = &s.palette;
    let m = &s.mission;
    let mut names: Vec<Option<String>> = vec![None];
    names.extend(
        m.placed
            .sections
            .iter()
            .filter_map(|x| x.name.clone())
            .map(Some),
    );
    let chips = names.into_iter().map(|name| {
        let on = m.section == name;
        let label = name.clone().unwrap_or_else(|| "All".into());
        let count = match &name {
            None => m.store.map.profiles.len(),
            Some(n) => m
                .store
                .map
                .profiles
                .iter()
                .filter(|x| x.section.as_ref() == Some(n))
                .count(),
        };
        row()
            .key(format!("mc-section-chip-{label}"))
            .h(24.)
            .px(12.)
            .gap(6.)
            .center_y()
            .radius(optics::CONTROL_RADIUS - 2.)
            .fill(if on {
                optics::lime_fill()
            } else {
                rune::Color::TRANSPARENT
            })
            .hover_fill(if on {
                optics::lime_fill()
            } else {
                p.hover
            })
            .press_scale(crate::design::motion::press())
            .role("button")
            .cursor(rune::Cursor::Pointer)
            .label(format!("Show {label}: {count} profiles"))
            .on_press(move |s: &mut State, tx: &mut Tx| {
                tx.animated();
                show_section(s, name.clone());
            })
            .child(text(label).font(TextStyle::new(12., 600.)).color(if on {
                optics::on_lime_fill()
            } else {
                p.text_muted
            }))
            .child(
                text(count.to_string())
                    .font(TextStyle::new(11., 500.).mono())
                    .color(if on {
                        optics::on_lime_fill().alpha(0.75)
                    } else {
                        p.text_faint
                    }),
            )
    });
    // Centred on the stage: between the index and an open side panel.
    let [left, right] = stage_edges(s);
    row()
        .key("mc-sections")
        .pin(
            Some(left),
            Some(nova::room(s, panel_room(s)) + 2.),
            Some((m.camera.viewport[0] - right).max(0.)),
            None,
        )
        .h(30.)
        .center()
        .child(
            // A compact bank of section switches.
            optics::panel(row(), p)
                .gap(2.)
                .padding(2.)
                .radius(optics::CONTROL_RADIUS)
                .role("group")
                .label("Sections")
                .children(chips),
        )
}

/// `Space`: go to the next thing that needs the person, oldest first, round
/// and round. Its profile fills the stage and its node opens.
pub fn next_attention(s: &mut State, tx: &mut Tx) -> bool {
    // One stop per stack: three approvals of the same tool in one project
    // are one thing to look at.
    let items = &s.mission.store.map.attention;
    let stacks = model::stacks(items);
    if stacks.is_empty() {
        return false;
    }
    let after = s
        .mission
        .walked
        .as_ref()
        .and_then(|last| {
            stacks
                .iter()
                .position(|stack| stack.items.iter().any(|i| &items[*i].source_ref == last))
        })
        .map_or(0, |i| (i + 1) % stacks.len());
    let Some(item) = stacks[after].items.first().map(|i| items[*i].clone()) else {
        return false;
    };
    go_to_attention(s, &item, tx);
    true
}

/// Open the node an attention item sits on. It becomes the decision `Enter`
/// answers (where the rules allow a default at all).
pub(super) fn go_to_attention(s: &mut State, item: &AttentionItem, tx: &mut Tx) {
    tx.animated();
    let id = if s.mission.store.task(&item.thread_id).is_some() {
        NodeId::Task(item.thread_id.clone())
    } else {
        NodeId::Project(item.root_thread_id.clone())
    };
    if thread_of(s, &id).is_some() && s.mission.store.locate(&item.root_thread_id).is_some() {
        open_node(s, &id, tx);
    } else {
        focus_profile(s, &item.profile_id, tx);
    }
    s.mission.walked = Some(item.source_ref.clone());
    // Nova looks where the person went.
    super::queue::spot_on(s, &item.source_ref);
    let now = s.mission.now_ms();
    see(s, &item.source_ref, now);
}
