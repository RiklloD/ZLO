//! Nova signs the left margin of a note, fixed to the free stage. Press
//! the optic to write or the signature to open the thread. With a panel
//! open the same two controls and the three counts fit on one line.
//!
//! Each page turn shifts the signal key and draws its sightline to a
//! new node. Rune resolves both ends from presented frames, including
//! during camera travel. Neither the optic nor the thread owns a clock.

use std::sync::LazyLock;
use std::time::{Duration, Instant};

use rune::{
    Color, El, ElementShader, LineCap, Live, ShaderSpec, Shape, Spring, TextStyle, Transition, Tx,
    WakeKey, col, el, row, text,
};
use rune_kit::{Kit, RollingText};
use zlo_client::mission::MapTaskState;

use super::bar::{self, Address, Mood};
use super::camera::HALF;
use super::queue::{self, Signal, Weight};
use super::{optics, stage};
use crate::state::State;

pub const OPTIC_D: f32 = 96.;
const SMALL: f32 = 34.;
const EDITOR_PAD: f32 = 8.;
pub const ZONE_W: f32 = 600.;
const TOP: f32 = 20.;
const SLIM_TOP: f32 = 14.;
/// The pane under the deck: how far it reaches past the deck's words, and
/// where its top edge is.
const PANE_PAD: f32 = 22.;
const PANE_TOP: f32 = 10.;
const PANE_CLEAR: f32 = 6.;
const SIGNATURE_H: f32 = 28.;
const SIGNATURE_GAP: f32 = 1.;
const HEADER: f32 = 32.;
/// Nova at rest: its ask line, the gap under it, and the line of offers.
const ASK_H: f32 = 38.;
const ASK_GAP: f32 = 8.;
const OFFER_H: f32 = 30.;
const NOTE_Y: f32 = TOP + HEADER + 17.;
const ZONE_CLEAR: f32 = 16.;
const TOAST_H: f32 = 30.;
const AIM_TIME: f64 = 0.38;
const AIM_WAKE: WakeKey = WakeKey::new(0x6e6f_7661_6169_6d00);
const ARRIVE_EVERY: Duration = Duration::from_secs(4);
static OPTIC: LazyLock<ShaderSpec> =
    LazyLock::new(|| ShaderSpec::new(include_str!("shaders/optic.wgsl")));

#[derive(Clone, Copy)]
struct Turn {
    start: f64,
    flex: f32,
    from: Option<[f32; 2]>,
    length: f32,
}

pub struct Aim {
    turn: Live<f32>,
    outgoing: Live<[f32; 2]>,
    retract: Live<[f32; 2]>,
    tip: Live<[f32; 2]>,
    lift: Live<[f32; 2]>,
    arrived: Option<Instant>,
    run: Option<Turn>,
}

impl Default for Aim {
    fn default() -> Self {
        Self {
            turn: Live::new(0.),
            outgoing: Live::new([0., 1.]),
            retract: Live::new([0., 0.]),
            tip: Live::new([0., 0.]),
            lift: Live::new([0., 0.]),
            arrived: None,
            run: None,
        }
    }
}

impl Aim {
    pub fn running(&self) -> bool {
        self.run.is_some()
    }

    fn finish(&mut self) {
        self.run = None;
        self.turn.set(0.);
        self.outgoing.set([0., 1.]);
        self.retract.set([0., 0.]);
        self.tip.set([0., 0.]);
    }
}

/// The mark occupies its own margin. The header, note and writing area
/// all use the other column's full measure.
struct Frame {
    left: f32,
    width: f32,
    margin: f32,
    slim: bool,
    quiet: bool,
    writing: bool,
}

impl Frame {
    fn tight(&self) -> bool {
        self.slim && self.width < 350.
    }

    fn measure(&self) -> f32 {
        self.width - self.margin
    }

    fn bay(&self) -> f32 {
        self.margin + PANE_PAD - 20.
    }

    fn diameter(&self) -> f32 {
        if self.quiet && !self.writing {
            80.
        } else {
            OPTIC_D.min(self.bay() - 14.)
        }
    }

    fn pane_height(&self, s: &State) -> f32 {
        reserved(s, self) - PANE_TOP - PANE_CLEAR
    }

    fn mark(&self, s: &State) -> [f32; 4] {
        if self.slim {
            return [self.left, SLIM_TOP, SMALL, SMALL];
        }
        let d = self.diameter();
        let x = self.left - PANE_PAD + (self.bay() - d) / 2.;
        // The optic and its signature share one centre, including when
        // a draft or a toast changes the height of the opposite column.
        let y = PANE_TOP + (self.pane_height(s) - d - SIGNATURE_GAP - SIGNATURE_H) / 2.;
        [x, y, d, d]
    }
}

fn frame(s: &State, right: f32) -> Frame {
    let left = super::index_room(s);
    let free = (s.mission.camera.viewport[0] - left - right).max(1.);
    // One line beside a panel, in a narrow stage, and on a short page,
    // where the note would leave the map a strip. While the person writes
    // the note has the room it needs all the same.
    let page_h = s.mission.camera.viewport[1];
    let short = page_h > 0. && page_h < super::DECK_MIN_H;
    let slim = queue::folded(s) || free < 500. || short;
    let width = if slim {
        (free - 16.).clamp(1., 430.)
    } else {
        (free - 2. * PANE_PAD - 16.).clamp(1., ZONE_W - 40.)
    };
    let margin = if slim {
        0.
    } else {
        (width * 0.23).clamp(98., 128.)
    };
    let quiet = s.mission.store.map.attention.is_empty() && s.mission.queue.confirm.is_none();
    Frame {
        left: left + (free - width) / 2.,
        width,
        margin,
        slim,
        quiet,
        writing: s.mission.bar.commanding(),
    }
}

/// Leave the tallest decision's room throughout a turn. The writing area
/// is bounded even for a long paste with the address picker still open.
pub fn room(s: &State, right: f32) -> f32 {
    reserved(s, &frame(s, right))
}

fn reserved(s: &State, f: &Frame) -> f32 {
    if f.slim && !f.writing {
        return slim_room();
    }
    let mut h = if f.slim {
        0.
    } else if f.quiet {
        (ASK_H + ASK_GAP + OFFER_H + 2.).max(f.diameter() - 4.)
    } else {
        queue::SPOT_HEIGHT
    };
    if f.writing {
        h = h.max(command_height() + if f.slim { 2. * EDITOR_PAD } else { 0. });
    }
    let toast = if s.mission.toast.is_some() {
        TOAST_H
    } else {
        0.
    };
    (if f.slim { slim_room() } else { NOTE_Y }) + h + toast + ZONE_CLEAR
}

fn slim_room() -> f32 {
    SLIM_TOP + SMALL + 10.
}

pub fn keep_clear(s: &State, right: f32) -> Option<[f32; 4]> {
    let f = frame(s, right);
    (!f.slim).then(|| [f.left - PANE_PAD, 0., f.width + 2. * PANE_PAD, reserved(s, &f)])
}

/// The lower edge of the badge, in the presented mark’s rectangle.
fn south_pole([x, y, w, h]: [f32; 4]) -> [f32; 2] {
    [x + w * 0.5, y + h * 0.903]
}

pub fn mouth(s: &State) -> [f32; 2] {
    south_pole(frame(s, 0.).mark(s))
}

fn edge(s: &State) -> Color {
    let p = &s.palette;
    match bar::mood(s) {
        Mood::Waiting | Mood::Urgent => optics::orange(p),
        Mood::Idle if s.mission.placed.profiles.iter().any(|pp| pp.broken > 0) => {
            optics::crimson(p)
        }
        Mood::Working => optics::working(p),
        Mood::Idle => optics::bronze(p),
    }
}

/// CPU warm-up fallback matching the 3D dotted sphere shader (`optic.wgsl`).
fn emblem(s: &State, key: &str, d: f32) -> El {
    let p = &s.palette;
    let recessed = if p.light {
        Color::srgb(0xefede7)
    } else {
        Color::srgb(0x111110)
    };
    let tint = edge(s);
    let energy = bar::mood(s).energy();
    let compact = if d <= SMALL { 1. } else { 0. };
    let count = if compact > 0.5 { 4 } else { 7 };
    let mut flat = Shape::new();
    let mid = d / 2.;
    let radius = d * 0.36;
    for iy in -count..=count {
        for ix in -count..=count {
            let (nx, ny) = (ix as f32 / count as f32, iy as f32 / count as f32);
            let r2 = nx * nx + ny * ny;
            if r2 > 0.92 {
                continue;
            }
            let nz = (1. - r2).max(0.).sqrt();
            let diff = (-0.55 * nx + 0.58 * -ny + 0.62 * nz).clamp(0., 1.);
            let dot_r = (0.045 + 0.11 * diff) * (radius / count as f32) * 3.0;
            let col = if diff > 0.45 {
                tint.alpha(0.55 + 0.45 * energy)
            } else {
                optics::bronze(p).alpha(0.32 + 0.4 * diff)
            };
            let cx = mid + nx * radius;
            let cy = mid + ny * radius;
            flat = flat.fill(optics::circle_pts([cx, cy], dot_r, 8), col);
        }
    }
    let aim = &s.mission.queue.aim;
    let bay = if d <= SMALL {
        el().key(key.to_string()).size(d, d)
    } else {
        el().key(key.to_string())
            .size(d, d)
            .radius(12.)
            .fill(recessed)
            .border(1., optics::bronze(p).alpha(if p.light { 0.28 } else { 0.34 }))
    };
    bay.inert().a11y_hidden().shape(flat).shader(
        ElementShader::new(&*OPTIC)
            .uniform_color(recessed)
            .uniform_color(tint)
            .live_f32(&aim.turn)
            .uniform_f32(energy)
            .uniform_f32(compact)
            .uniform_f32(if p.light { 1. } else { 0. }),
    )
}

fn write(s: &mut State, tx: &mut Tx) {
    tx.animated();
    bar::focus(s, "");
}

fn optic_button(s: &State, d: f32) -> El {
    let words = match bar::mood(s) {
        Mood::Idle => "Nova: nothing needs you",
        Mood::Working => "Nova: agents are working",
        Mood::Waiting => "Nova: something needs you",
        Mood::Urgent => "Nova: this has waited a while",
    };
    el().key("mc-nova")
        .matched("mc-nova-paper")
        .matched_motion(crate::design::motion::slide())
        .size(d, d)
        .live_offset(
            s.mission
                .queue
                .aim
                .lift
                .smooth(Spring::new(0.16, 0.))
                .rest(Spring::new(0.35, 0.12)),
        )
        .hover_scale(1.04)
        .press_scale(crate::design::motion::press())
        .role("button")
        .cursor(rune::Cursor::Pointer)
        .label(format!("{words}. Write to {}", bar::address(s).label()))
        .help("Write  /   ·   Choose a profile  @")
        .on_press(write)
        .center()
        .child(if d <= SMALL {
            // Keep the hit target and the three-point optical inset.
            tile(s, "mc-fold-tile", "mc-fold", d - 6.)
        } else {
            emblem(s, "mc-fold", d)
        })
}

fn tile(s: &State, key: &str, mark: &str, d: f32) -> El {
    let p = &s.palette;
    let recessed = if p.light {
        Color::srgb(0xefede7)
    } else {
        Color::srgb(0x111110)
    };
    el().key(key.to_string())
        .size(d, d)
        .radius(8.)
        .fill(recessed)
        .border(1., optics::bronze(p).alpha(if p.light { 0.34 } else { 0.42 }))
        .center()
        .inert()
        .a11y_hidden()
        .child(emblem(s, mark, d - if d >= 24. { 2. } else { 1. }))
}

pub(super) fn optic_mark(s: &State, d: f32) -> El {
    tile(s, "mc-nova-mark", "mc-nova-dies", d)
}

fn signature(s: &State, slim: bool) -> El {
    let p = &s.palette;
    row()
        .key("mc-nova-thread")
        .center()
        .h(SIGNATURE_H)
        .gap(4.)
        .hover_group()
        .press_scale(crate::design::motion::press())
        .role("button")
        .cursor(rune::Cursor::Pointer)
        .label("Open Nova’s thread")
        .help(zlo_client::mac_or!(
            "Nova’s thread  ⌘N",
            "Nova’s thread  Ctrl+N"
        ))
        .on_press(super::sheet::open_nova)
        .child(
            text("Nova")
                .font(
                    crate::design::display(if slim { 14.5 } else { 15.5 }).tracking(-0.2),
                )
                .color(p.text),
        )
        .child(
            text("↗")
                .font(TextStyle::new(11.5, 500.))
                .color(p.text_faint)
                .group_color(optics::cobalt(p)),
        )
}

/// What runs, what waits and what is new, across every profile.
struct Counts {
    running: usize,
    waiting: usize,
    fresh: usize,
}

fn counts(s: &State) -> Counts {
    let m = &s.mission;
    Counts {
        running: m.placed.profiles.iter().map(|p| p.working as usize).sum(),
        waiting: queue::stacks(s).len() + usize::from(m.queue.confirm.is_some()),
        fresh: m.placed.profiles.iter().map(|p| p.fresh as usize).sum(),
    }
}

fn numerals(size: f32, weight: f32) -> TextStyle {
    TextStyle::new(size, weight).mono()
}

/// One readout: a rolling figure and its unit on one line.
fn readout(s: &State, k: &Kit, key: &str, n: usize, unit: &str, lit: Color, f: &Frame) -> El {
    let slim = f.slim;
    let p = &s.palette;
    let ink = if n == 0 { p.text_muted } else { lit };
    let number = RollingText::new(format!("{key}-n"), n.to_string())
        .value(n as f64)
        .font(numerals(if slim { 14. } else { 22. }, 600.))
        .color(ink)
        .spring(crate::design::motion::roll())
        .build(k);
    let tight = f.tight();
    let group = if tight {
        col().items_center()
    } else {
        row().gap(if slim { 4. } else { 6. }).items_baseline()
    };
    group.key(key.to_string()).child(number).child(
        text(unit.to_uppercase())
            .font(optics::label(if tight {
                8.5
            } else if slim {
                10.
            } else {
                11.
            }))
            .color(p.text_muted),
    )
}

fn waiting_readout(s: &State, k: &Kit, n: usize, f: &Frame) -> El {
    readout(s, k, "mc-deck-waiting", n, "waiting", s.palette.warning, f)
        .role("button")
        .cursor(if n > 0 {
            rune::Cursor::Pointer
        } else {
            rune::Cursor::Default
        })
        .label(match n {
            0 => "Nothing waits for you".to_string(),
            1 => "1 thing waits for you. Go to it".to_string(),
            n => format!("{n} things wait for you. Go to the next one"),
        })
        .help("Next thing that needs you  Space")
        .press_scale(crate::design::motion::press())
        .on_press(|s: &mut State, tx: &mut Tx| {
            super::next_attention(s, tx);
        })
}

/// The three figures form one baseline, in the same order at either size.
fn readouts(s: &State, k: &Kit, f: &Frame) -> El {
    let p = &s.palette;
    let c = counts(s);
    let slim = f.slim;
    let tight = f.tight();
    let mut line = row()
        .key("mc-deck-readouts")
        .gap(if tight {
            4.
        } else if slim {
            14.
        } else if f.measure() < 400. {
            10.
        } else {
            20.
        })
        .center_y()
        .h(HEADER);
    if slim {
        // Fit the plate to the visible readouts. Its right inset includes
        // the transparent three points before the optic's edge.
        if !tight {
            line = line.pr(3.).child(
                optics::panel(el(), p)
                    .key("mc-slim-pane")
                    .pin(Some(-15.), Some(-5.), Some(-15.), Some(-5.))
                    .radius(4.)
                    .inert()
                    .a11y_hidden(),
            );
        }
        line = line
            .child(optic_button(s, if tight { 26. } else { SMALL }))
            .child(signature(s, true).ml(if tight { 0. } else { -6. }));
    }
    // A count is a way in: a press on what runs goes to it, a press on what
    // is new opens the next result, as the waiting count walks what waits.
    let way_in =
        |e: El, n: usize, label: &str, find: fn(&State) -> Option<super::model::NodeId>| {
            if n == 0 {
                return e;
            }
            e.role("button")
                .cursor(rune::Cursor::Pointer)
                .label(label.to_string())
                .press_scale(crate::design::motion::press())
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    if let Some(id) = find(s) {
                        tx.animated();
                        super::open_node(s, &id, tx);
                    }
                })
        };
    let running = readout(
        s,
        k,
        "mc-deck-running",
        c.running,
        "running",
        optics::working(p),
        f,
    );
    let fresh = readout(s, k, "mc-deck-new", c.fresh, "new", optics::emerald(p), f);
    let divider = || (!slim).then(|| el().w(1.).h(19.).fill(optics::rule(p)).inert());
    line.child(way_in(running, c.running, "Go to what runs", next_running))
        .children(divider())
        .child(way_in(fresh, c.fresh, "Read the next result", next_unread))
        .children(divider())
        .child(waiting_readout(s, k, c.waiting, f))
}

fn header(s: &State, k: &Kit, f: &Frame) -> El {
    let p = &s.palette;
    let mut line = row()
        .key("mc-nova-header")
        .w(f.measure())
        .h(HEADER)
        .center_y()
        .child(readouts(s, k, f))
        .child(el().grow(1.));
    // At rest the ask line is the way in; "Write" stands here only while a
    // decision holds the note.
    let signals = queue::signals(s);
    let held = signals.get(queue::spot(s, &signals)).is_some();
    if !f.writing && held {
        line = line.child(
            row()
                .key("mc-nova-write")
                .gap(7.)
                .center_y()
                .h(28.)
                .hover_group()
                .role("button")
                .cursor(rune::Cursor::Pointer)
                .label("Write a command")
                .on_press(write)
                .press_scale(crate::design::motion::press())
                .child(
                    text(if s.mission.bar.input.text.is_empty() {
                        "Write"
                    } else {
                        "Draft"
                    })
                    .font(TextStyle::new(12., 500.))
                    .color(p.text_muted)
                    .group_color(p.text),
                )
                .child(keycap(s, "/")),
        );
    }
    col()
        .key("mc-nova-masthead")
        .transition_motion(crate::design::motion::slide(), rune::Anim::INSTANT)
        .pin(Some(f.left + f.margin), Some(TOP), None, None)
        .child(line)
}

/// What Nova offers to do next while nothing waits on the person.
#[derive(Clone)]
enum Offer {
    /// Open the next result nobody has read.
    Read(super::model::NodeId),
    /// Go to the work that runs now.
    Watch(super::model::NodeId),
    /// Settle a profile's read, finished projects.
    Settle(String),
}

/// The profiles, the focused one first: what Nova points at is nearest
/// where the person already is.
fn nearest_first(s: &State) -> Vec<&zlo_client::mission::MapProfile> {
    let focus = s.mission.focus.as_deref();
    let mut profiles: Vec<_> = s.mission.store.map.profiles.iter().collect();
    profiles.sort_by_key(|p| Some(p.profile_id.as_str()) != focus);
    profiles
}

/// The next result nobody has read: a task's, else a project's own.
fn next_unread(s: &State) -> Option<super::model::NodeId> {
    use super::model::NodeId;
    nearest_first(s).into_iter().find_map(|profile| {
        profile.projects.iter().find_map(|project| {
            project
                .tasks
                .iter()
                .find(|t| t.state == MapTaskState::NewResult)
                .map(|t| NodeId::Task(t.thread_id.clone()))
                .or_else(|| {
                    (project.state == zlo_client::mission::MapProjectState::CompleteUnread)
                        .then(|| NodeId::Project(project.project_id.clone()))
                })
        })
    })
}

/// A task that runs now.
fn next_running(s: &State) -> Option<super::model::NodeId> {
    nearest_first(s).into_iter().find_map(|profile| {
        profile.projects.iter().find_map(|project| {
            project
                .tasks
                .iter()
                .find(|t| t.state == MapTaskState::Working)
                .map(|t| super::model::NodeId::Task(t.thread_id.clone()))
        })
    })
}

/// Nova's offers, most useful first: what came back, what can be put away,
/// what runs. The focused profile's come before the rest of the map's.
fn offers(s: &State) -> Vec<(String, Offer)> {
    let m = &s.mission;
    let mut out = Vec::new();
    if let Some(id) = next_unread(s) {
        out.push(("Read the next result".to_string(), Offer::Read(id)));
    }
    if let Some(profile_id) = m.focus.as_deref() {
        let n = m.store.settleable(profile_id).len();
        if n > 0 {
            let label = if n == 1 {
                "Settle 1 read project".to_string()
            } else {
                format!("Settle {n} read projects")
            };
            out.push((label, Offer::Settle(profile_id.to_string())));
        }
    }
    if let Some(id) = next_running(s) {
        out.push(("See what runs".to_string(), Offer::Watch(id)));
    }
    out.truncate(2);
    out
}

/// Nova at rest: a line to ask it on, always there; what it has to say;
/// and what it offers to do next. The line looks like a field and opens
/// the real one, so talking to Nova never hides behind a key.
fn resting(s: &State, width: f32) -> El {
    let p = &s.palette;
    let ask = row()
        .key("mc-nova-write")
        .w(width)
        .h(ASK_H)
        .px(14.)
        .gap(10.)
        .center_y()
        .radius(optics::CONTROL_RADIUS)
        .fill(optics::ground(p))
        .border(1., optics::rule(p))
        .hover_border(optics::bronze(p).alpha(0.55))
        .hover_fill(p.text.alpha(0.05))
        .press_scale(crate::design::motion::press())
        .role("button")
        .cursor(rune::Cursor::Pointer)
        .label("Ask Nova")
        .on_press(write)
        .child(
            text(if !s.mission.bar.input.text.is_empty() {
                "Go on with your draft"
            } else {
                match bar::address(s) {
                    Address::Nova => "Ask Nova, or type @ to choose a profile",
                    Address::Profile { .. } => "Give this profile a goal, or ask Nova",
                    Address::Task { .. } => "Message this task",
                }
            })
            .font(TextStyle::new(14., 400.))
            .color(p.text_muted)
            .truncate(),
        )
        .child(el().grow(1.))
        .child(keycap(s, "/"));
    let mut line = row().w(width).h(OFFER_H).gap(8.).center_y().child(
        text(hearing(s))
            .key("mc-deck-hearing")
            .transition(Transition::none())
            .font(TextStyle::new(12.5, 500.))
            .color(p.text_muted)
            .truncate(),
    );
    line = line.child(el().grow(1.));
    for (i, (label, offer)) in offers(s).into_iter().enumerate() {
        let weight = if i == 0 {
            Weight::Primary
        } else {
            Weight::Quiet
        };
        line = line.child(
            queue::button(s, format!("mc-nova-offer-{i}"), &label, weight).on_press(
                move |s: &mut State, tx: &mut Tx| {
                    tx.animated();
                    match &offer {
                        Offer::Read(id) | Offer::Watch(id) => super::open_node(s, id, tx),
                        Offer::Settle(profile) => super::settle_all_read(s, profile, tx),
                    }
                },
            ),
        );
    }
    col().w(width).gap(ASK_GAP).mt(2.).child(ask).child(line)
}

/// With no decision to read, show what the most recent agent is doing.
fn hearing(s: &State) -> String {
    let map = &s.mission.store.map;
    let freshest = map
        .profiles
        .iter()
        .flat_map(|profile| {
            profile.projects.iter().flat_map(move |project| {
                project
                    .tasks
                    .iter()
                    .filter(|t| t.state == MapTaskState::Working)
                    .map(move |t| (profile, t))
            })
        })
        .max_by_key(|(_, t)| (t.live_verb.is_some(), t.activity_seq));
    if let Some((profile, task)) = freshest {
        let verb = task.live_verb.clone().unwrap_or_else(|| task.title.clone());
        return format!("{} · {verb}", profile.display_name);
    }
    if map.profiles.is_empty() {
        return "Waiting for the first profile".into();
    }
    // Nothing runs and nothing asks; what came back still waits to be read.
    let unread = map
        .profiles
        .iter()
        .flat_map(|profile| &profile.projects)
        .map(|project| {
            let tasks = project
                .tasks
                .iter()
                .filter(|t| t.state == MapTaskState::NewResult)
                .count();
            tasks
                + usize::from(project.state == zlo_client::mission::MapProjectState::CompleteUnread)
        })
        .sum::<usize>();
    match unread {
        0 => "All quiet".into(),
        1 => "1 result to read".into(),
        n => format!("{n} results to read"),
    }
}

/// A keycap, as the index draws its numbers.
pub(super) fn keycap(s: &State, glyph: &str) -> El {
    let p = &s.palette;
    el().h(18.)
        .min_w(18.)
        .px(5.)
        .center()
        .radius(5.)
        .fill(optics::ground(p))
        .border(1., optics::rule(p))
        .child(
            text(glyph.to_string())
                .font(TextStyle::new(10.5, 500.).mono())
                .color(p.text_muted),
        )
}

/// The settle toast: what just left the map, and the way to put it back.
fn toast(s: &State, toast: &super::Toast) -> El {
    let p = &s.palette;
    let mut line = row()
        .key("mc-toast")
        .h(TOAST_H)
        .gap(10.)
        .center_y()
        .transition(Transition::opacity())
        .child(
            text(toast.text.clone())
                .font(TextStyle::new(12.5, 400.))
                .color(p.text_muted)
                .truncate(),
        );
    if toast.undo {
        line = line.child(
            queue::button(
                s,
                "mc-toast-undo".into(),
                zlo_client::mac_or!("Undo  ⌘Z", "Undo  Ctrl+Z"),
                Weight::Quiet,
            )
            .on_press(|s: &mut State, tx: &mut Tx| {
                super::undo_settle(s, tx);
            }),
        );
    }
    line
}

const WRITE_PT: f32 = 16.;
const PICK_H: f32 = 26.;

fn command_height() -> f32 {
    // Reserve either four lines or two plus the picker. This stays
    // constant while typing and so does the camera.
    let line = crate::workspace::ui::plain_area_line(WRITE_PT);
    46. + (4. * line).max(2. * line + 2. * PICK_H)
}

/// Writing takes over the same column as the question. Keep the recipient
/// visible above the text, even when a long draft scrolls.
fn command(s: &State, width: f32) -> El {
    const KEY_W: f32 = 28.;
    const KEY_GAP: f32 = 10.;
    let p = &s.palette;
    let m = &s.mission;
    let to = bar::address(s);
    let hint = match &to {
        Address::Nova if width < 350. => "Ask Nova",
        Address::Nova => "Ask Nova, or type @ to choose a profile",
        Address::Profile { .. } => "Give this profile a goal",
        Address::Task { .. } => "Message this task",
    };
    let hits = if m.bar.input.focused {
        bar::at_matches(s)
    } else {
        Vec::new()
    };
    let field = crate::workspace::ui::grow_box(
        crate::workspace::ui::plain_area(&m.bar.input, WRITE_PT, hint, p)
            .key("mc-bar-input")
            .label("Message")
            .on_edit(|s: &mut State| &mut s.mission.bar.input)
            .on_input_change(|s: &mut State, _: &mut Tx| bar::input_changed(s))
            .on_key(bar::on_input_key)
            .on_submit(bar::submit),
        crate::workspace::ui::plain_area_line(WRITE_PT),
        1,
        if hits.is_empty() { 4 } else { 2 },
    );
    let ready = !m.bar.input.text.trim().is_empty();
    let mut block = col()
        .key("mc-deck-command")
        .preserve_focus_on_press(true)
        .w(width)
        // The answer and the draft share this measure. Never paint one
        // behind the other when writing starts or ends.
        .transition_motion(crate::design::motion::slide(), rune::Anim::INSTANT)
        .role("group")
        .label(format!("Message {}", to.label()))
        .child(
            row()
                .w_full()
                .h(24.)
                .center_y()
                .gap(6.)
                .child(text("TO").font(optics::label(11.)).color(p.text_muted))
                .child(
                    text(to.label())
                        .key("mc-bar-to")
                        .grow(1.)
                        .min_w(0.)
                        .truncate()
                        .font(TextStyle::new(13., 550.))
                        .color(p.text),
                )
                .child(
                    el().size(KEY_W, 24.)
                        .center()
                        .hover_group()
                        .key("mc-nova-dismiss")
                        .role("button")
                        .cursor(rune::Cursor::Pointer)
                        .label("Back to the map")
                        .help("Return to the map and keep your draft")
                        .on_press(|s: &mut State, tx: &mut Tx| {
                            tx.animated();
                            bar::dismiss(s);
                        })
                        .child(keycap(s, "esc").w(KEY_W)),
                ),
        )
        .child(
            row()
                .w_full()
                .mt(7.)
                .center_y()
                .gap(KEY_GAP)
                .child(el().grow(1.).min_w(0.).child(field))
                .child(
                    el().key("mc-bar-submit")
                        .size(KEY_W, KEY_W)
                        .radius(optics::CONTROL_RADIUS)
                        .fill(if ready {
                            optics::lime_fill()
                        } else {
                            p.hover
                        })
                        .center()
                        .role("button")
                        .cursor(rune::Cursor::Pointer)
                        .label("Send")
                        .help("Send  ↵")
                        .hover_group()
                        .on_press(bar::submit)
                        .press_scale(crate::design::motion::press())
                        .child(
                            text("↵")
                                .font(TextStyle::new(16., 600.))
                                .color(if ready {
                                    optics::on_lime_fill()
                                } else {
                                    p.text_faint
                                })
                                .group_color(if ready {
                                    optics::on_lime_fill()
                                } else {
                                    p.text
                                }),
                        ),
                ),
        )
        .child(
            el().key("mc-bar-rule")
                .mt(4.)
                .h(1.)
                .w((width - KEY_W - KEY_GAP).max(1.))
                .fill(optics::cobalt(p)),
        );
    if !hits.is_empty() {
        // Two rows of three, including when a display name is very long.
        let mut picker = col().key("mc-bar-pick").w_full().mt(4.);
        for chunk in hits.chunks(3) {
            picker = picker.child(row().w_full().h(PICK_H).children(chunk.iter().map(
                |(id, name)| {
                    let id = id.clone();
                    row()
                        .key(format!("mc-pick-{id}"))
                        .w(width / 3.)
                        .h(PICK_H)
                        .px(4.)
                        .center_y()
                        .hover_fill(p.hover)
                        .role("button")
                        .cursor(rune::Cursor::Pointer)
                        .label(format!("Choose {name}"))
                        .help(name.clone())
                        .on_press(move |s: &mut State| bar::pick(s, &id))
                        .child(
                            text(format!("@{name}"))
                                .font(TextStyle::new(12., 500.))
                                .color(p.text_muted)
                                .truncate(),
                        )
                },
            )));
        }
        block = block.child(picker);
    }
    block
}

/// The world point the sightline ends on for `signal`, and its colour.
fn sight(s: &State, signal: &Signal) -> Option<([f32; 2], Color)> {
    let p = &s.palette;
    let placed = &s.mission.placed;
    match signal {
        Signal::Decision(stack) => Some((stage::attention_pos(placed, stack.first()?)?, p.warning)),
        Signal::Start(confirm) => placed
            .profiles
            .iter()
            .find(|pp| pp.profile_id == confirm.start.profile_id)
            .map(|pp| (pp.center, optics::cobalt(p))),
    }
}

/// The world point Nova looks at now, if any: the spotlighted signal's.
pub(super) fn looking_at(s: &State) -> Option<[f32; 2]> {
    let signals = queue::signals(s);
    let at = queue::spot(s, &signals);
    signals.get(at).and_then(|x| sight(s, x)).map(|(w, _)| w)
}

fn ease(x: f32) -> f32 {
    let x = x.clamp(0., 1.);
    x * x * (3. - 2. * x)
}

/// One interruptible turn. The old thread retracts while the optic lifts.
/// The signal key shifts as the route changes.
pub(super) fn retarget(s: &mut State, from: Option<[f32; 2]>, tx: &mut Tx) {
    if looking_at(s) == from && !s.mission.queue.aim.running() {
        return;
    }
    if !super::lively(s) {
        s.mission.queue.aim.finish();
        return;
    }
    let aim = &mut s.mission.queue.aim;
    let start = tx.clock();
    let length = aim.outgoing.get()[1];
    aim.run = Some(Turn {
        start,
        flex: aim.turn.get(),
        from,
        length,
    });
    aim.retract.set([0., length]);
    aim.outgoing.set([0., 0.]);
    aim.tip.set([0., 0.]);
    tx.wake_at_key(AIM_WAKE, start);
}

pub(super) fn step_aim(s: &mut State, tx: &mut Tx) -> bool {
    let Some(Turn {
        start,
        flex,
        length,
        ..
    }) = s.mission.queue.aim.run
    else {
        return false;
    };
    let now = tx.clock();
    let t = ((now - start) / AIM_TIME).clamp(0., 1.) as f32;
    let lively = super::lively(s);
    let aim = &mut s.mission.queue.aim;
    if t >= 1. || !lively {
        aim.finish();
        return true;
    }
    let up = ease(t / 0.36);
    let down = ease((t - 0.36) / 0.64);
    aim.turn.set((flex + (1. - flex) * up) * (1. - down));
    aim.retract.set([0., length * (1. - ease(t / 0.4))]);
    let lead = ease((t - 0.23) / 0.65);
    aim.outgoing.set([0., lead]);
    aim.tip.set([ease((t - 0.31) / 0.69), lead]);
    tx.wake_at_key(AIM_WAKE, now + 1. / 120.);
    false
}

/// Reports lift the optic once. A burst of reports reads as one arrival.
pub(super) fn arrive(s: &mut State) {
    if !super::ambient(s) {
        return;
    }
    let now = Instant::now();
    let aim = &mut s.mission.queue.aim;
    if aim
        .arrived
        .is_some_and(|at| now.saturating_duration_since(at) < ARRIVE_EVERY)
    {
        return;
    }
    aim.arrived = Some(now);
    aim.lift
        .pulse([0., -4.], [0., 0.], Duration::from_millis(115));
}

/// The decision lead runs below the deck and any section switches.
fn thread_path(
    mark: [f32; 4],
    words: [f32; 4],
    node: [f32; 4],
    strip_bottom: f32,
) -> Vec<[f32; 2]> {
    let start = south_pole(mark);
    let end = [node[0] + node[2] / 2., node[1] + node[3] / 2. - 12.];
    let floor = (words[1] + words[3] + 15.).max(strip_bottom);
    if end[1] < start[1] + 12. || (end[0] > words[0] - 8. && end[1] < floor) {
        return Vec::new();
    }
    let bend = [start[0], floor.min(end[1]).max(start[1])];
    let mut path = vec![start];
    if strip_bottom > 0. && end[1] > strip_bottom {
        // Run the bus below the switches, above the section titles.
        let y = strip_bottom - 24.;
        let turn = (end[0] - start[0]).clamp(-8., 8.);
        path.extend([
            [start[0], y - turn.abs()],
            [start[0] + turn, y],
            [end[0], y],
            end,
        ]);
    } else {
        path.extend(optics::filament(bend, end));
    }
    path
}

/// Each stroke follows presented rectangles, including on a pan without
/// a commit. Rune trims along the actual path length, keeping the turn's
/// speed independent of the distance to a node and the number of samples.
fn sightline_layers(s: &State, world: [f32; 2], ink: Color) -> Vec<El> {
    let m = &s.mission;
    let aim = &m.queue.aim;
    let strip_bottom = if super::strip_shown(s) {
        room(s, super::panel_room(s)) + super::STRIP_ROOM
    } else {
        0.
    };
    let twin = |key: &str, w: [f32; 2]| {
        m.camera.bind_twin(
            el().key(key.to_string())
                .pin(Some(0.), Some(0.), None, None)
                .size(2. * (HALF + w[0]), 2. * (HALF + w[1]))
                .origin(0., 0.)
                .inert()
                .a11y_hidden(),
        )
    };
    let stroke = |key: &str, target: &str, width: f32, colour: Color| {
        el().key(key.to_string())
            .pin(Some(0.), Some(0.), Some(0.), Some(0.))
            .inert()
            .a11y_hidden()
            .transition(Transition::none())
            .shape_between(
                ["mc-nova".into(), "mc-deck".into(), target.to_string()],
                move |frames, shape| {
                    let Some([mark, words, node]) = frames else {
                        return shape;
                    };
                    shape.stroke_with(
                        thread_path(mark, words, node, strip_bottom),
                        false,
                        width,
                        LineCap::Butt,
                        colour,
                    )
                },
            )
    };
    let line = ink.alpha(if s.palette.light { 0.56 } else { 0.52 });
    let mut out = vec![
        twin("mc-anchor", world),
        stroke("mc-sight", "mc-anchor", 1.15, line).live_trim(&aim.outgoing),
    ];
    if let Some(turn) = &aim.run {
        if let Some(old) = turn.from {
            out.push(twin("mc-eye-from", old));
            out.push(stroke("mc-sight-old", "mc-eye-from", 1.15, line).live_trim(&aim.retract));
        }
        let tip = ink.mix(s.palette.text, 0.32);
        out.push(stroke("mc-sight-tip", "mc-anchor", 2.25, tip).live_trim(&aim.tip));
    }
    out
}

/// Screen-space sightline tracking an orbiting planet in the 3D overview.
fn sightline_screen(s: &State, screen: [f32; 2], ink: Color) -> Vec<El> {
    let m = &s.mission;
    let aim = &m.queue.aim;
    let strip_bottom = if super::strip_shown(s) {
        room(s, super::panel_room(s)) + super::STRIP_ROOM
    } else {
        0.
    };
    let anchor = el()
        .key("mc-anchor")
        .pin(Some(screen[0] - 1.), Some(screen[1] - 1.), None, None)
        .size(2., 2.)
        .inert()
        .a11y_hidden();
    let line = ink.alpha(if s.palette.light { 0.48 } else { 0.45 });
    let stroke = |key: &str, width: f32, colour: Color| {
        el().key(key.to_string())
            .pin(Some(0.), Some(0.), Some(0.), Some(0.))
            .inert()
            .a11y_hidden()
            .transition(Transition::none())
            .shape_between(
                ["mc-nova".into(), "mc-deck".into(), "mc-anchor".into()],
                move |frames, shape| {
                    let Some([mark, words, node]) = frames else {
                        return shape;
                    };
                    shape.stroke_with(
                        thread_path(mark, words, node, strip_bottom),
                        false,
                        width,
                        LineCap::Round,
                        colour,
                    )
                },
            )
    };
    let mut out = vec![anchor, stroke("mc-sight", 1.15, line).live_trim(&aim.outgoing)];
    if aim.run.is_some() {
        out.push(
            el().key("mc-eye-from")
                .pin(Some(screen[0] - 1.), Some(screen[1] - 1.), None, None)
                .size(2., 2.)
                .inert()
                .a11y_hidden(),
        );
        let tip = ink.mix(s.palette.text, 0.32);
        out.push(stroke("mc-sight-tip", 2.25, tip).live_trim(&aim.tip));
    }
    out
}

/// The send's pulse: three lights that leave the optic.
fn travel(s: &State) -> Vec<El> {
    let p = &s.palette;
    let [x, y] = mouth(s);
    let ink = optics::lime_fill();
    (0..3)
        .map(|n| {
            let d = 7. - 1.5 * n as f32;
            let dot = el()
                .key(format!("mc-travel-light-{n}"))
                .size(d, d)
                .radius(d / 2.)
                .fill(Color::WHITE.mix(ink, 0.25 + 0.2 * n as f32))
                .border(1., optics::ground(p))
                .inert();
            s.mission
                .bar
                .bind_travel(n, dot)
                .key(format!("mc-travel-{n}"))
                .pin(Some(x - d / 2.), Some(y - d / 2.), None, None)
                .size(d, d)
        })
        .collect()
}

/// The mark, the note and the invisible camera anchors are page siblings.
/// Rune's connector reads their presented positions without a view rebuild.
pub fn view(s: &State, k: &Kit, right: f32) -> Vec<El> {
    let m = &s.mission;
    let f = frame(s, right);
    let mut out = Vec::new();

    if f.slim {
        // The folded line and the note have different origins. Only
        // the optic and question travel between them. Reusing the note’s
        // key here would slide the counts straight through the sheet.
        let mut slim = col()
            .key("mc-nova-compact")
            .transition_motion(crate::design::motion::slide(), rune::Anim::INSTANT)
            .enter_delay(if super::lively(s) { 0.08 } else { 0. })
            .w(f.width)
            .items_center()
            .pin(Some(f.left), Some(SLIM_TOP), None, None)
            .role("group")
            .label("Nova")
            .child(readouts(s, k, &f));
        if f.writing {
            // Give the editor its own surface when the deck folds away.
            let inset = if f.tight() { 8. } else { 16. };
            slim = slim.child(el().h(12.)).child(
                optics::panel(col(), &s.palette)
                    .w(f.width)
                    .px(inset)
                    .py(EDITOR_PAD)
                    .radius(optics::PANEL_RADIUS)
                    .child(command(s, (f.width - 2. * inset).max(1.))),
            );
        }
        out.push(slim);
    } else {
        let mut note = col()
            .key("mc-deck")
            .transition_motion(crate::design::motion::slide(), rune::Anim::INSTANT)
            .enter_delay(if super::lively(s) { 0.08 } else { 0. })
            .pin(Some(f.left + f.margin), Some(NOTE_Y), None, None)
            .w(f.measure())
            .items_start()
            .role("group")
            .label("Nova");
        if let Some(t) = &m.toast {
            note = note.child(toast(s, t));
        }
        if f.writing {
            note = note.child(command(s, f.measure()));
        } else {
            let signals = queue::signals(s);
            let at = queue::spot(s, &signals);
            if let Some(signal) = signals.get(at) {
                // Up close the node has its own name and beacon.
                if m.camera.level < super::camera::Level::L2
                    && super::in_view(s, signal.profile_id())
                    && m.focus
                        .as_deref()
                        .is_none_or(|id| id == signal.profile_id())
                    && let Some((world, ink)) = sight(s, signal)
                {
                    if super::orbit::active(s) {
                        if let Some(screen) = super::orbit::screen_of_profile(s, signal.profile_id()) {
                            out.extend(sightline_screen(s, screen, ink));
                        }
                    } else {
                        out.extend(sightline_layers(s, world, ink));
                    }
                }
                note = note.children(queue::spotlight(s, &signals, at, f.measure()));
            } else {
                note = note.child(resting(s, f.measure()));
            }
        }
        // Unified calm matte console: subtle hairline separating Nova's
        // recessed dotted-sphere bay from the header, note, and command line.
        let p = &s.palette;
        let h = f.pane_height(s);
        let split = f.bay();
        out.push(
            optics::panel(el(), p)
                .key("mc-deck-pane")
                .pin(Some(f.left - PANE_PAD), Some(PANE_TOP), None, None)
                .w(f.width + 2. * PANE_PAD)
                .h(h)
                .clip_rounded(optics::PANEL_RADIUS)
                .child(
                    el().pin(Some(split), Some(1.), Some(1.), None)
                        .h(TOP + HEADER + 7. - PANE_TOP)
                        .border_sides([0., 0., 1., 0.], optics::rule(p)),
                )
                .child(
                    el().pin(Some(split), Some(14.), None, Some(14.))
                        .w(1.)
                        .fill(optics::rule(p)),
                )
                .inert()
                .a11y_hidden(),
        );
        let [x, y, d, _] = f.mark(s);
        out.push(header(s, k, &f));
        out.push(
            signature(s, false)
                .w(d)
                .pin(Some(x), Some(y + d + SIGNATURE_GAP), None, None),
        );
        out.push(optic_button(s, d).pin(Some(x), Some(y), None, None));
        out.push(note);
    }
    out.extend(travel(s));
    out
}
