//! Nova's deck: the control instrument at the top of the stage. Nova is not
//! a chat box under the map; it is what watches the map, and the map is
//! what runs inside it.
//!
//! - **The optic** (a WGSL lens, `shaders/optic.wgsl`) burns with how
//!   things stand: dim when all is quiet, pearl-blue while agents work,
//!   amber when something waits. A press, or `mod+n`, opens Nova's thread.
//! - **The readouts** count what runs, what waits and what is new, and one
//!   line says what Nova is hearing right now from across the map.
//! - **The spotlight** holds up one thing that needs the person at a time,
//!   with its buttons, and a sightline runs from the deck to the node it is
//!   about (`El::shape_between`, so it follows the camera with no commit).
//! - **The command line** is not there until it is wanted: a press on the
//!   deck, `/`, `@` or any typing opens it in the deck itself.
//!
//! While a sheet or the ledger is read the deck is slim: the optic and the
//! counts, nothing else.

use std::sync::LazyLock;

use rune::{
    Color, El, ElementShader, LineCap, Path, ShaderSpec, Shape, TextStyle, Transition, Tx, col, el,
    row, text,
};
use rune_kit::{Kit, RollingText};
use zlo_client::mission::MapTaskState;

use super::bar::{self, Address, Mood};
use super::camera::HALF;
use super::motion::{self, FLOW_KEY};
use super::near::elapsed;
use super::queue::{self, Signal, Weight};
use super::{optics, stage};
use crate::state::State;

/// The deck's width on a wide stage, and slim beside a sheet.
pub const DECK_W: f32 = 620.;
const SLIM_W: f32 = 304.;
/// The least the deck leaves free on each side of the stage.
const DECK_MARGIN: f32 = 16.;
/// How far the deck floats under the page's top, and the clear map kept
/// under it.
const DECK_TOP: f32 = 10.;
const DECK_CLEAR: f32 = 18.;
const HEAD_H: f32 = 50.;
const HEAD_SLIM: f32 = 40.;
const COMMAND_H: f32 = 46.;
const PICKS_H: f32 = 38.;
const TOAST_H: f32 = 36.;
/// The reticle round the node the sightline ends on.
const RETICLE_R: f32 = 17.;
/// Seconds for the sightline's light to run from the deck to its node.
const SIGHT_PERIOD: f64 = 2.6;

static OPTIC: LazyLock<ShaderSpec> =
    LazyLock::new(|| ShaderSpec::new(include_str!("shaders/optic.wgsl")));

/// Where the deck sits in a stage a side panel takes `right` points of.
struct Frame {
    x: f32,
    w: f32,
    /// The optic and the counts only: something else is being read, or the
    /// stage is too narrow for more.
    slim: bool,
}

fn frame(s: &State, right: f32) -> Frame {
    let left = super::index_room(s);
    let free = (s.mission.camera.viewport[0] - left - right).max(320.);
    let slim = queue::folded(s) || free < 500.;
    let w = if slim { SLIM_W } else { DECK_W }.min(free - 2. * DECK_MARGIN);
    Frame {
        x: left + (free - w) / 2.,
        w,
        slim,
    }
}

/// What the deck shows under its head.
enum Body {
    None,
    Command { picks: bool },
    Spotlight(Vec<Signal>, usize),
}

fn body(s: &State, f: &Frame) -> Body {
    let m = &s.mission;
    if m.bar.commanding() {
        return Body::Command {
            picks: m.bar.input.focused && !bar::at_matches(s).is_empty(),
        };
    }
    if f.slim {
        return Body::None;
    }
    let signals = queue::signals(s);
    if signals.is_empty() {
        return Body::None;
    }
    let at = queue::spot(s, &signals);
    Body::Spotlight(signals, at)
}

fn head_height(f: &Frame) -> f32 {
    if f.slim { HEAD_SLIM } else { HEAD_H }
}

fn toast_height(s: &State) -> f32 {
    if s.mission.toast.is_some() {
        TOAST_H
    } else {
        0.
    }
}

/// The room the deck takes at the top of the stage, for the camera. The
/// spotlight counts as its tallest signal, so stepping through what waits
/// never moves the map.
pub fn room(s: &State, right: f32) -> f32 {
    let f = frame(s, right);
    let under = if f.slim {
        0.
    } else {
        queue::signals(s)
            .iter()
            .map(|x| 1. + queue::spot_height(s, x, f.w))
            .fold(0., f32::max)
    };
    // A command line that is already open when the map is framed (a first
    // run starts in it) has its room too.
    let command = if s.mission.bar.commanding() {
        1. + COMMAND_H
    } else {
        0.
    };
    DECK_TOP + head_height(&f) + toast_height(s) + under.max(command) + DECK_CLEAR
}

/// The room the slim deck takes over a sheet that covers the map.
pub fn slim_room() -> f32 {
    DECK_TOP + HEAD_SLIM + 8.
}

/// Where a send's pulse leaves the deck: the middle of its lower edge, as
/// the deck stands with no panel beside it.
pub fn mouth(s: &State) -> [f32; 2] {
    let f = frame(s, 0.);
    [f.x + f.w / 2., DECK_TOP + head_height(&f)]
}

/// The colours a mood burns with: the iris, and the second light inside it.
fn lights(s: &State, mood: Mood) -> (Color, Color) {
    let p = &s.palette;
    match mood {
        Mood::Idle => (p.text.alpha(0.55), p.text.alpha(0.4)),
        Mood::Working => (optics::ice(p), optics::mint(p)),
        Mood::Waiting | Mood::Urgent => (p.warning, optics::ice(p)),
    }
}

/// The lens's ground: a dark glass at night, a pearl by day (on porcelain
/// the light is the glass, not what burns in it).
fn optic_ground(s: &State, iris: Color) -> Color {
    let p = &s.palette;
    if p.light {
        Color::WHITE.mix(iris.alpha(1.), 0.07)
    } else {
        p.bg.mix(Color::BLACK, 0.4)
    }
}

/// Nova's optic, `d` points across: the lens that says how things stand.
/// Without a GPU shader it is a plain lit disc of the same colour.
fn optic(s: &State, d: f32) -> El {
    let p = &s.palette;
    let mood = bar::mood(s);
    let (iris, second) = lights(s, mood);
    let ground = optic_ground(s, iris);
    let words = match mood {
        Mood::Idle => "Nova: nothing needs you",
        Mood::Working => "Nova: agents are working",
        Mood::Waiting => "Nova: something needs you",
        Mood::Urgent => "Nova: this has waited a while",
    };
    let lens = el()
        .key("mc-optic")
        .pin(Some(0.), Some(0.), None, None)
        .size(d, d)
        .radius(d / 2.)
        .inert()
        .fill(ground)
        .radial_gradient(
            [0.5, 0.5],
            d / 2.,
            [(0., iris), (0.3, iris.alpha(0.3)), (1., iris.alpha(0.05))],
        )
        .shader(
            ElementShader::new(&*OPTIC)
                .uniform_color(iris.alpha(1.))
                .uniform_color(second.alpha(1.))
                .uniform_color(ground)
                .live_f32(s.mission.motion.clock())
                .uniform_f32(mood.energy())
                .uniform_f32(if p.light { 1. } else { 0. }),
        );
    el().key("mc-nova")
        .size(d, d)
        .radius(d / 2.)
        .fill(ground)
        .border(1., iris.alpha(if p.light { 0.28 } else { 0.35 }))
        .shadow(
            if p.light { 1. } else { 0. },
            if p.light { 6. } else { 10. } + 10. * mood.energy(),
            iris.alpha(if p.light { 0.1 } else { 0.12 } + 0.3 * mood.energy()),
        )
        .press_scale(crate::design::motion::press())
        .role("button")
        .label(format!("{words}. Open Nova"))
        .help(zlo_client::mac_or!("Open Nova  ⌘N", "Open Nova  Ctrl+N"))
        .on_press(|s: &mut State, tx: &mut Tx| super::sheet::open_nova(s, tx))
        .child(lens)
}

/// The optic as a mark, `d` across, for where Nova is named and not
/// pressed: the same lens, its own keys.
pub(super) fn optic_mark(s: &State, d: f32) -> El {
    let p = &s.palette;
    let mood = bar::mood(s);
    let (iris, second) = lights(s, mood);
    let ground = optic_ground(s, iris);
    el().key("mc-nova-mark")
        .size(d, d)
        .radius(d / 2.)
        .fill(ground)
        .border(1., iris.alpha(0.3))
        .inert()
        .a11y_hidden()
        .radial_gradient(
            [0.5, 0.5],
            d / 2.,
            [(0., iris), (0.3, iris.alpha(0.3)), (1., iris.alpha(0.05))],
        )
        .shader(
            ElementShader::new(&*OPTIC)
                .uniform_color(iris.alpha(1.))
                .uniform_color(second.alpha(1.))
                .uniform_color(ground)
                .live_f32(s.mission.motion.clock())
                .uniform_f32(mood.energy())
                .uniform_f32(if p.light { 1. } else { 0. }),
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
    TextStyle::new(size, weight).features("'tnum' 1")
}

/// One readout: a rolling number over (or, slim, beside) its unit.
fn readout(s: &State, k: &Kit, key: &str, n: usize, unit: &str, lit: Color, slim: bool) -> El {
    let p = &s.palette;
    let ink = if n == 0 { p.text_faint } else { lit };
    let number = RollingText::new(format!("{key}-n"), n.to_string())
        .font(numerals(if slim { 13. } else { 17. }, 600.))
        .color(ink)
        .spring(crate::design::motion::roll())
        .build(k);
    if slim {
        row()
            .key(key.to_string())
            .gap(4.)
            .center_y()
            .child(number)
            .child(
                text(unit.to_string())
                    .font(TextStyle::new(11.5, 400.))
                    .color(p.text_faint),
            )
    } else {
        col()
            .key(key.to_string())
            .w(56.)
            .items_center()
            .gap(1.)
            .child(number)
            .child(
                text(unit.to_uppercase())
                    .font(TextStyle::new(9., 600.).tracking(0.5))
                    .color(p.text_faint),
            )
    }
}

fn readouts(s: &State, k: &Kit, slim: bool) -> El {
    let p = &s.palette;
    let c = counts(s);
    let waiting = readout(
        s,
        k,
        "mc-deck-waiting",
        c.waiting,
        "waiting",
        p.warning,
        slim,
    )
    .role("button")
    .label(match c.waiting {
        0 => "Nothing waits for you".to_string(),
        1 => "1 thing waits for you. Go to it".to_string(),
        n => format!("{n} things wait for you. Go to the next one"),
    })
    .help("Next thing that needs you  Space")
    .press_scale(crate::design::motion::press())
    .on_press(|s: &mut State, tx: &mut Tx| {
        super::next_attention(s, tx);
    });
    row()
        .key("mc-deck-readouts")
        .gap(if slim { 14. } else { 0. })
        .center_y()
        .child(readout(
            s,
            k,
            "mc-deck-running",
            c.running,
            "running",
            p.text,
            slim,
        ))
        .child(waiting)
        .child(readout(
            s,
            k,
            "mc-deck-new",
            c.fresh,
            "new",
            optics::mint(p),
            slim,
        ))
}

/// What Nova is hearing right now, in one line: what has waited too long,
/// else the freshest thing any agent is doing, else how things stand.
fn hearing(s: &State) -> (String, Color) {
    let p = &s.palette;
    let m = &s.mission;
    let map = &m.store.map;
    let name = |profile_id: &str| {
        map.profiles
            .iter()
            .find(|x| x.profile_id == profile_id)
            .map_or("", |x| x.display_name.as_str())
    };
    if let Some(late) = map
        .attention
        .iter()
        .filter(|a| a.nudged_at.is_some() && a.seen_at.is_none())
        .min_by_key(|a| a.raised_at)
    {
        return (
            format!(
                "{} has waited {} for you",
                name(&late.profile_id),
                elapsed(late.raised_at, m.now_ms())
            ),
            p.warning,
        );
    }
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
        return (format!("{} · {verb}", profile.display_name), p.text);
    }
    match counts(s).waiting {
        0 if map.profiles.is_empty() => ("Waiting for the first profile".into(), p.text_muted),
        0 => ("All quiet".into(), p.text_muted),
        1 => ("One decision waits for you".into(), p.text),
        n => (format!("{n} decisions wait for you"), p.text),
    }
}

/// A keycap, as the index draws its numbers.
pub(super) fn keycap(s: &State, glyph: &str) -> El {
    let p = &s.palette;
    el().h(18.)
        .min_w(18.)
        .px(4.)
        .center()
        .radius(5.5)
        .fill(p.text.alpha(0.045))
        .border_gradient(1., p.text.alpha(0.16), p.text.alpha(0.08))
        .child(
            text(glyph.to_string())
                .font(TextStyle::new(10.5, 500.))
                .color(p.text_muted),
        )
}

/// A line that is there in the middle and gone at its ends.
fn fading(ink: Color) -> El {
    el().h(1.).linear_gradient(
        std::f32::consts::FRAC_PI_2,
        [
            (0., ink.alpha(0.)),
            (0.14, ink),
            (0.86, ink),
            (1., ink.alpha(0.)),
        ],
    )
}

/// The rule between the deck's head and what it holds up.
fn hairline(s: &State) -> El {
    fading(s.palette.text.alpha(0.085)).w_full()
}

/// The deck's head: the optic, what Nova hears, the readouts.
fn head(s: &State, k: &Kit, f: &Frame) -> El {
    let p = &s.palette;
    let line = row()
        .key("mc-deck-head")
        .w_full()
        .h(head_height(f))
        .center_y()
        .role("button")
        .label("Ask Nova, or @ a profile to start a project")
        .on_press(|s: &mut State| s.mission.bar.input.focused = true);
    if f.slim {
        return line
            .pl(6.)
            .pr(15.)
            .gap(12.)
            .hover_fill(p.text.alpha(0.03))
            .child(optic(s, 28.))
            .child(el().grow(1.))
            .child(readouts(s, k, true));
    }
    let (heard, ink) = hearing(s);
    line.pl(9.)
        .pr(12.)
        .gap(11.)
        .child(optic(s, 32.))
        .child(
            col()
                .grow(1.)
                .min_w(0.)
                .gap(1.)
                .child(
                    text("NOVA")
                        .font(TextStyle::new(9., 600.).tracking(0.7))
                        .color(p.text_faint),
                )
                .child(
                    text(heard)
                        .key("mc-deck-hearing")
                        .font(TextStyle::new(13., 500.))
                        .color(ink)
                        .truncate(),
                ),
        )
        .child(readouts(s, k, false))
        .child(el().w(2.))
        .child(
            keycap(s, "/")
                .key("mc-deck-key")
                .help("Type to ask Nova, @ for a profile"),
        )
}

/// The settle toast, a line of the deck: what just left the map, and the
/// way to put it back.
fn toast(s: &State, toast: &super::Toast) -> El {
    let p = &s.palette;
    let mut line = row()
        .key("mc-toast")
        .w_full()
        .h(TOAST_H)
        .pl(18.)
        .pr(8.)
        .gap(10.)
        .center_y()
        .border_sides([1., 0., 0., 0.], p.text.alpha(0.07))
        .transition(Transition::opacity())
        .child(
            el().grow(1.).min_w(0.).child(
                text(toast.text.clone())
                    .font(TextStyle::new(12.5, 500.))
                    .color(p.text)
                    .truncate(),
            ),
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

/// The command line: whom the words go to, and the words.
fn command(s: &State, picks: bool) -> El {
    let p = &s.palette;
    let m = &s.mission;
    let to = bar::address(s);
    let hint = match &to {
        Address::Nova => "Ask Nova, or @ a profile to start a project".to_string(),
        Address::Profile { name, .. } => format!("Give {name} a goal"),
        Address::Task { .. } => "Message this task".to_string(),
    };
    let direct = !matches!(to, Address::Nova);
    let to_ink = if direct { optics::ice(p) } else { p.text };
    let field = crate::workspace::ui::grow_box(
        crate::workspace::ui::plain_area(&m.bar.input, 14., &hint, p)
            .key("mc-bar-input")
            .label("Message")
            .on_edit(|s: &mut State| &mut s.mission.bar.input)
            .on_input_change(|s: &mut State, _: &mut Tx| bar::input_changed(s))
            .on_key(bar::on_input_key)
            .on_submit(bar::submit),
        crate::workspace::ui::plain_area_line(14.),
        1,
        4,
    );
    let mut block = col()
        .key("mc-deck-command")
        .w_full()
        .transition(Transition::opacity())
        .role("group")
        .label(format!("Message {}", to.label()))
        .child(
            row()
                .w_full()
                .min_h(COMMAND_H)
                .py(9.)
                .pl(12.)
                .pr(12.)
                .gap(10.)
                .center_y()
                .child(
                    // Whom the words go to, as a chip: Nova's is quiet, a
                    // profile's or a task's carries the ice of work.
                    row()
                        .key("mc-bar-to")
                        .h(24.)
                        .max_w(190.)
                        .px(9.)
                        .center_y()
                        .radius(8.)
                        .continuous_corners()
                        .fill(to_ink.alpha(if direct { 0.12 } else { 0.06 }))
                        .border(1., to_ink.alpha(if direct { 0.26 } else { 0.1 }))
                        .child(
                            text(to.label())
                                .font(TextStyle::new(12., 600.))
                                .color(if direct { p.text } else { p.text_muted })
                                .truncate(),
                        ),
                )
                .child(el().grow(1.).min_w(0.).child(field))
                .child(
                    row()
                        .gap(4.)
                        .center_y()
                        .a11y_hidden()
                        .child(keycap(s, "↵"))
                        .child(keycap(s, "esc")),
                ),
        );
    if picks {
        block = block.child(
            row()
                .key("mc-bar-pick")
                .w_full()
                .h(PICKS_H)
                .pl(12.)
                .pb(8.)
                .gap(6.)
                .center_y()
                .children(bar::at_matches(s).into_iter().map(|(id, name)| {
                    queue::button(
                        s,
                        format!("mc-pick-{id}"),
                        &format!("@{name}"),
                        Weight::Plain,
                    )
                    .on_press(move |s: &mut State| bar::pick(s, &id))
                })),
        );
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
            .map(|pp| (pp.center, optics::ice(p))),
    }
}

fn bezier(a: [f32; 2], c1: [f32; 2], c2: [f32; 2], b: [f32; 2], t: f32) -> [f32; 2] {
    let u = 1. - t;
    let (w0, w1, w2, w3) = (u * u * u, 3. * u * u * t, 3. * u * t * t, t * t * t);
    [
        w0 * a[0] + w1 * c1[0] + w2 * c2[0] + w3 * b[0],
        w0 * a[1] + w1 * c1[1] + w2 * c2[1] + w3 * b[1],
    ]
}

/// Paint the sightline from the deck's lower edge to the eye's point: a
/// line of light that thickens out of the deck, bows into its node and ends
/// in a reticle round it. `phase` is where the running light is, if any.
fn sightline(
    mut shape: Shape,
    deck: [f32; 4],
    eye: [f32; 2],
    phase: Option<f32>,
    ink: Color,
    line: bool,
    skip: f32,
) -> Shape {
    let bottom = deck[1] + deck[3];
    // The reticle: four arcs round the node.
    let lit = phase.map_or(0., |t| ((t - 0.86) / 0.14).clamp(0., 1.));
    for quarter in 0..4 {
        let a = quarter as f32 * std::f32::consts::FRAC_PI_2 + 0.38;
        shape = shape.stroke_path(
            &Path::arc(eye, RETICLE_R, a, a + 0.8),
            1.25 + 0.5 * lit,
            LineCap::Round,
            ink.alpha(0.62 + 0.3 * lit),
        );
    }
    let end = [eye[0], eye[1] - RETICLE_R - 4.];
    if !line || end[1] < bottom + skip + 14. {
        // The node is under the deck (or above it): the reticle says where.
        return shape;
    }
    // It leaves the deck between its middle and the point over the node,
    // so it bows instead of dropping like a plumb line.
    let lean = eye[0] + (deck[0] + deck[2] / 2. - eye[0]) * 0.45;
    let from = [
        lean.clamp(deck[0] + 34., deck[0] + deck[2] - 34.),
        bottom + 1.,
    ];
    let fall = end[1] - from[1];
    let c1 = [from[0], from[1] + fall * 0.58];
    let c2 = [end[0], end[1] - fall * 0.52];
    const STEPS: usize = 36;
    let ease = |x: f32| {
        let x = x.clamp(0., 1.);
        x * x * (3. - 2. * x)
    };
    let mut last = from;
    for i in 1..=STEPS {
        let t = i as f32 / STEPS as f32;
        let next = bezier(from, c1, c2, end, t);
        let mid = t - 0.5 / STEPS as f32;
        // A breath of it leaves the deck, it all but goes out across the
        // map (whatever it passes over is not its business), and it comes
        // up to a line as it bows into its node.
        let leave = 0.11 * (1. - ease(mid / 0.22));
        let arrive = 0.5 * ease((mid - 0.56) / 0.44);
        // Nothing of it is drawn over what sits right under the deck.
        let clear = ease((last[1] - bottom - skip) / 14.);
        let mut alpha = (0.045 + leave + arrive) * clear;
        let mut width = 0.9 + 0.2 * ease((mid - 0.56) / 0.44);
        let mut c = ink;
        if let Some(head) = phase {
            let behind = head - mid;
            if (0. ..0.2).contains(&behind) {
                // The running light is as shy as the line it runs on.
                let glow = (1. - behind / 0.2) * (0.35 + 0.65 * ease(mid / 0.7)) * clear;
                alpha = alpha.max(glow);
                width += 1.1 * glow;
                c = ink.mix(Color::WHITE, 0.45 * glow);
            }
        }
        if alpha > 0.004 {
            if alpha > 0.2 {
                shape = shape.segment(last, next, width + 3., LineCap::Butt, c.alpha(alpha * 0.1));
            }
            shape = shape.segment(last, next, width, LineCap::Round, c.alpha(alpha));
        }
        last = next;
    }
    shape
}

/// Nova's sightline and what it hangs on, as page-level siblings of the
/// deck: the canvas, the eye (an unseen element the camera moves exactly as
/// it moves the map, so its middle is always the node's place on screen)
/// and the flow's carrier.
fn sightline_layers(s: &State, world: [f32; 2], ink: Color) -> [El; 3] {
    let m = &s.mission;
    // Up close the node is right there under its own name, and a line
    // across the profile would run through its labels: the reticle alone
    // says where Nova looks.
    let line = m.camera.level < super::camera::Level::L2;
    // The section strip sits right under the deck: the line starts past it.
    let skip = if super::strip_shown(s) {
        super::STRIP_ROOM
    } else {
        0.
    };
    // Its box runs from the world's corner to twice the node's place, so
    // its middle is the node; scaled about that corner like the world.
    let eye = m.camera.bind_twin(
        el().key("mc-eye")
            .pin(Some(0.), Some(0.), None, None)
            .size(2. * (HALF + world[0]), 2. * (HALF + world[1]))
            .origin(0., 0.)
            .inert()
            .a11y_hidden(),
    );
    let flow = motion::flow(SIGHT_PERIOD, super::ambient(s))
        .pin(Some(0.), Some(0.), None, None)
        .a11y_hidden();
    let canvas = el()
        .key("mc-sight")
        .pin(Some(0.), Some(0.), Some(0.), Some(0.))
        .inert()
        .a11y_hidden()
        .transition(Transition::opacity())
        .shape_between(
            [
                "mc-deck".to_string(),
                "mc-eye".to_string(),
                FLOW_KEY.to_string(),
            ],
            move |frames, shape| {
                let Some([deck, eye, flow]) = frames else {
                    return shape;
                };
                let at = [eye[0] + eye[2] / 2., eye[1] + eye[3] / 2.];
                sightline(
                    shape,
                    deck,
                    at,
                    motion::flow_phase(flow, 0.),
                    ink,
                    line,
                    skip,
                )
            },
        );
    [canvas, eye, flow]
}

/// The send's pulse: three lights that leave the deck's mouth.
fn travel(s: &State) -> Vec<El> {
    let p = &s.palette;
    let [x, y] = mouth(s);
    let ink = optics::ice(p);
    (0..3)
        .map(|n| {
            let d = 7. - 1.5 * n as f32;
            let dot = el()
                .key(format!("mc-travel-light-{n}"))
                .size(d, d)
                .radius(d / 2.)
                .fill(Color::WHITE.mix(ink, 0.25 + 0.2 * n as f32))
                .shadow(0., 12., ink.alpha(0.8))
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

/// The deck and everything that hangs on it, as page-level siblings, back
/// to front. `right` is the room a side panel takes.
pub fn view(s: &State, k: &Kit, right: f32) -> Vec<El> {
    let p = &s.palette;
    let m = &s.mission;
    let f = frame(s, right);
    let what = body(s, &f);
    let mood = bar::mood(s);
    let (iris, _) = lights(s, mood);

    let mut out = Vec::new();
    let mut deck = col().child(head(s, k, &f));
    if let Some(t) = &m.toast {
        deck = deck.child(toast(s, t));
    }
    let has_body = !matches!(what, Body::None) || m.toast.is_some();
    match &what {
        Body::None => {}
        Body::Command { picks } => {
            deck = deck.child(hairline(s)).child(command(s, *picks));
        }
        Body::Spotlight(signals, at) => {
            // Up close Nova looks only inside the profile that fills the
            // stage: a line to a neighbour would run off it.
            let near = |id: &str| m.focus.as_deref().is_none_or(|f| f == id);
            if let Some((world, ink)) = signals.get(*at).and_then(|x| sight(s, x))
                && super::in_view(s, signals[*at].profile_id())
                && near(signals[*at].profile_id())
            {
                out.extend(sightline_layers(s, world, ink));
            }
            deck = deck
                .child(hairline(s))
                .children(queue::spotlight(s, signals, *at, f.w));
        }
    }
    let radius = if has_body { 22. } else { head_height(&f) / 2. };
    let lit = match (mood == Mood::Idle, p.light) {
        (true, _) => 0.2,
        (false, true) => 0.22,
        (false, false) => 0.34,
    };
    // One point of light along the top edge, gone before the corners: the
    // deck is a machined thing with a lamp over it.
    let specular = fading(Color::WHITE.alpha(if p.light { 0.9 } else { 0.13 }))
        .key("mc-deck-specular")
        .pin(Some(radius), Some(1.), Some(radius), None)
        .inert()
        .a11y_hidden();
    let deck = deck.child(specular);
    out.push(
        optics::glass(deck, p)
            .key("mc-deck")
            .pin(Some(f.x), Some(DECK_TOP), None, None)
            .w(f.w)
            .radius(radius)
            .clip_rounded(radius)
            .border_gradient(1., p.text.mix(iris.alpha(1.), 0.5).alpha(lit), p.border)
            .shadow(
                if has_body { 14. } else { 8. },
                if has_body { 38. } else { 22. },
                Color::BLACK.alpha(if p.light { 0.1 } else { 0.46 }),
            )
            .role("group")
            .label("Nova"),
    );
    out.extend(travel(s));
    out
}
