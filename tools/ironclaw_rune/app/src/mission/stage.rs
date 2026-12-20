//! The stage: the world layer with every profile on it, the amber dots,
//! and the pointer's ways of moving the camera (drag, wheel, pinch).

use std::sync::LazyLock;

use rune::{Cursor, Cx, El, ElementShader, Phase, ShaderSpec, TextStyle, Tx, col, el, row, text};
use rune_kit::Kit;
use zlo_client::mission::AttentionItem;

use super::camera::{HALF, Level, WORLD};
use super::layout::Placed;
use super::model::{self, NodeId};
use super::{
    ATTENTION_D, ATTENTION_HIT, CLICK_SLOP, INDEX_W, NEIGHBOUR_NAME_HALF, ambient, back, bar, far,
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

/// The map's ground: one WGSL pass (`shaders/atmosphere.wgsl`) that lights
/// the field from the middle of the stage, lays the coordinate lattice and
/// dithers it all, so no gradient bands. It leans a little towards amber
/// while something waits. Static: it has no clock. Without a GPU shader
/// the same light is a plain radial gradient.
fn atmosphere(s: &State) -> El {
    let p = &s.palette;
    let [vw, vh] = s.mission.camera.viewport;
    let [left, right] = stage_edges(s);
    let centre = [((left + right) / 2. / vw.max(1.)).clamp(0., 1.), 0.47];
    // The lamp is neutral: colour on the map is signal, never the ground.
    let ice = optics::line(p);
    let waiting = matches!(bar::mood(s), bar::Mood::Waiting | bar::Mood::Urgent);
    let light = if p.light {
        // A lamp over alabaster: the middle of the table is lit, and warm.
        let lamp = rune::Color::srgb(0xfffdf9);
        if waiting {
            lamp.mix(p.warning, 0.05)
        } else {
            lamp
        }
    } else if waiting {
        ice.mix(p.warning, 0.22)
    } else {
        ice
    };
    let strength = if p.light { 0.85 } else { 0.1 };
    let ink = if p.light {
        rune::Color::srgb(0x355270)
    } else {
        rune::Color::srgb(0xc9d0da)
    };
    el().key(if p.light {
        "mc-air-light"
    } else {
        "mc-air-dark"
    })
    .pin(Some(0.), Some(0.), Some(0.), Some(0.))
    .inert()
    .a11y_hidden()
    .fill(p.bg)
    .radial_gradient(
        centre,
        [vw * 0.62, vh * 0.8],
        [(0., light.alpha(strength * 0.8)), (1., light.alpha(0.))],
    )
    .shader(
        ElementShader::new(&*ATMOSPHERE)
            .uniform_color(p.bg)
            .uniform_color(light.alpha(1.))
            .uniform_color(ink)
            .uniform_f32(strength)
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

/// The amber dots: real elements at every level, one per node that needs
/// the person, pinging while any of its items is unseen.
fn attention_dots(s: &State) -> Vec<El> {
    let p = &s.palette;
    let live = lively(s);
    // Up close only the focused profile's dots glow: a neighbour's step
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
        let d = ATTENTION_D;
        // The dot in the middle of a wider box that takes the pointer: at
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
        let ink = p.warning;
        if stepped_back(&item.profile_id) {
            // A neighbour that stepped back is its dial, in amber while
            // something of it waits: its dots go with its tasks.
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
        dot = dot.child(
            el().pin(Some(o - 4.), Some(o - 4.), None, None)
                .size(d + 8., d + 8.)
                .radius(d)
                .inert()
                .border(1., ink.alpha(0.64))
                .fill(ink.alpha(0.14))
                .shadow(0., 16., ink.alpha(0.55)),
        );
        if let Some(ping) = motion::ping(&key, d, p.warning, unseen && live) {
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
                .child(
                    el().key(format!("{key}-dot"))
                        .pin(Some(o), Some(o), None, None)
                        .size(d, d)
                        .radius(d / 2.)
                        .fill(ink)
                        .radial_gradient(
                            [0.38, 0.32],
                            d * 0.68,
                            [(0., rune::Color::WHITE.alpha(0.8)), (0.78, ink.alpha(0.))],
                        ),
                ),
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
    let level = m.camera.level;
    let near_level = level >= Level::L2;
    let mut children: Vec<El> = Vec::new();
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
                    // A quiet word over its group, at the caption size.
                    .child(
                        text(name.clone())
                            .font(TextStyle::new(11.5, 400.))
                            .color(p.text_muted),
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
            // Up close, and while the camera flies back out of it.
            near: near::drawn(s, &pp.profile_id),
        };
        let mut drop = 0.;
        if look.near {
            (near, drop) = near::profile(s, pp, profile);
        }
        children.extend(far::profile(s, pp, profile, look, drop));
    }
    // The focused profile's elements over every painted profile, the amber
    // dots over everything. The carrier of the light its working links run
    // with is their sibling.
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
    // The map draws only where nothing lies over it: right of the index,
    // left of an open sheet or ledger. The camera's points stay the page's.
    let [vw, vh] = m.camera.viewport;
    let panel = panel_room(s);
    let [clip_l, stage_r] = stage_edges(s);
    let clip_r = vw - stage_r;
    let stage = el()
        .key("mc-stage")
        .pin(Some(clip_l), Some(0.), Some(clip_r), Some(0.))
        .clip_rounded(0.)
        .child(
            el().key("mc-stage-page")
                .pin(Some(-clip_l), Some(0.), None, None)
                .size(vw.max(1.), vh.max(1.))
                .child(world),
        );
    let viewport = el()
        .key("mc-viewport")
        .pin(Some(0.), Some(0.), Some(0.), Some(0.))
        .clip_rounded(0.)
        // The open hand over the map, closed while it is held.
        .cursor(if m.camera.panning {
            Cursor::Grabbing
        } else {
            Cursor::Grab
        })
        .on_wheel(|s: &mut State, e: rune::WheelEvent, tx: &mut Tx| {
            // A mouse wheel turns in notches and has one axis: it zooms
            // about the pointer, as `mod` + scroll always does. Two fingers
            // on a trackpad (point-precise) pan; a pinch magnifies.
            let wheel = !e.precise || e.notch;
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
            zoomed(s, e.x, e.y, 1. + e.delta, false, tx);
            true
        })
        .on_drag(|s: &mut State, d: &mut rune::Drag, tx: &mut Tx| {
            // A press on empty map backs out one level.
            if pan(s, d, tx) {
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
        .child(viewport);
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
    page = page.children(sheet::tether(s));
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
    const D: f32 = 9.;
    let mark = |state: T| {
        let ink = optics::state_ink(p, state);
        let dot = el().size(D, D).radius(D / 2.).center();
        match state {
            T::NeedsYou | T::NewResult => optics::pearl(dot, D, ink),
            T::Working => dot.border(1.5, ink),
            T::Broken => dot.border(1.25, ink).child(optics::cross(3., ink)),
            T::Queued | T::Limited => dot.border(1.25, ink).border_dash(2., 2.),
            T::Done => dot.child(el().size(5., 5.).radius(2.5).fill(p.text.alpha(0.36))),
        }
    };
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
        .gap(18.)
        .inert()
        .a11y_hidden()
        .children(items.into_iter().map(|(state, words)| {
            row().gap(7.).center_y().child(mark(state)).child(
                text(words)
                    .font(TextStyle::new(11., 500.))
                    .color(p.text_faint),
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
            .px(10.)
            .gap(6.)
            .center_y()
            .radius(12.)
            .fill(if on {
                p.text.alpha(0.085)
            } else {
                rune::Color::TRANSPARENT
            })
            .hover_fill(p.hover)
            .press_scale(crate::design::motion::press())
            .role("button")
            .cursor(rune::Cursor::Pointer)
            .label(format!("Show {label}: {count} profiles"))
            .on_press(move |s: &mut State, tx: &mut Tx| {
                tx.animated();
                show_section(s, name.clone());
            })
            .child(text(label).font(TextStyle::new(12., 500.)).color(if on {
                p.text
            } else {
                p.text_muted
            }))
            .child(
                text(count.to_string())
                    .font(TextStyle::new(11., 400.).features("'tnum' 1"))
                    .color(p.text_faint),
            )
    });
    // Centred on the stage: between the index and an open side panel.
    let [left, right] = stage_edges(s);
    row()
        .key("mc-sections")
        .pin(
            Some(left),
            Some(nova::room(s, panel_room(s)) - 2.),
            Some((m.camera.viewport[0] - right).max(0.)),
            None,
        )
        .h(30.)
        .center()
        .child(
            // The deck's own glass and rim, a size down.
            optics::glass(row(), p)
                .gap(2.)
                .padding(2.)
                .radius(15.)
                .border_gradient(1., p.text.alpha(0.2), p.border)
                .shadow(
                    6.,
                    18.,
                    rune::Color::BLACK.alpha(if p.light { 0.05 } else { 0.3 }),
                )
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
