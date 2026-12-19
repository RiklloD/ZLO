//! Nova: the origin of the map. Not a box at the top of the stage but an
//! instrument set into it, fixed to the screen at the top centre, from
//! which every line of attention leaves.
//!
//! - **The optic** (a WGSL lens, `shaders/optic.wgsl`), 96 points across,
//!   burns with how things stand: dim when all is quiet, pearl-blue while
//!   agents work, amber when something waits. Its seven-bladed aperture
//!   turns toward the node Nova looks at. A press opens the command line;
//!   `mod+n` opens Nova's thread.
//! - **The readouts** sit round the optic like a bezel's figures: what
//!   runs and what is new on its left, what waits on its right, and under
//!   that, quietly, one line of what Nova hears.
//! - **The decision** is typeset under the optic at the largest size on the
//!   screen, with its buttons, and the sightline leaves the lens itself for
//!   the node it is about (`El::shape_between`, so it follows the camera
//!   with no commit).
//! - **The switch.** Stepping to another decision is one movement of about
//!   380 ms ([`retarget`]): the old line retracts into the lens, the
//!   aperture closes and turns, a bright edge runs down the new line and a
//!   reticle opens on its node while the map dims a breath. The camera
//!   stays still. At rest the line is still too.
//! - **The command line** is not there until it is wanted: a press on the
//!   optic, `/`, `@` or any typing opens it under the lens, a ruled line of
//!   the instrument and not a chat box.
//!
//! While a sheet or the ledger is read Nova is small: the optic and the
//! counts, nothing else.

use std::sync::LazyLock;
use std::time::{Duration, Instant};

use rune::{
    Color, Curve, Easing, El, ElementShader, LineCap, Live, Path, ShaderSpec, Shape, Spring,
    TextStyle, Transition, Tx, WakeKey, col, el, row, text,
};
use rune_kit::{Kit, RollingText};
use zlo_client::mission::MapTaskState;

use super::bar::{self, Address, Mood};
use super::camera::HALF;
use super::near::elapsed;
use super::queue::{self, Signal, Weight};
use super::{optics, stage};
use crate::state::State;

/// The optic's size at the overview, and small beside a sheet.
pub const OPTIC_D: f32 = 96.;
const OPTIC_SLIM: f32 = 36.;
/// The bezel round the optic: its ring of ticks, and where the readouts sit.
const BEZEL_D: f32 = 132.;
const READOUT_GAP: f32 = 14.;
/// The keep-clear zone Nova owns at the overview, and how far its optic
/// sits under the page's top.
pub const ZONE_W: f32 = 600.;
const TOP: f32 = 12.;
const SLIM_TOP: f32 = 8.;
/// Between the optic and what it holds up, and the clear map kept under.
const UNDER_OPTIC: f32 = 10.;
const ZONE_CLEAR: f32 = 14.;
const COMMAND_H: f32 = 44.;
const PICKS_H: f32 = 34.;
const TOAST_H: f32 = 30.;
/// The reticle round the node the sightline ends on.
const RETICLE_R: f32 = 17.;
/// One attention switch.
const AIM_TIME: f64 = 0.38;
const AIM_WAKE: WakeKey = WakeKey::new(0x6e6f_7661_6169_6d00);
/// How much the map dims at the middle of a switch.
const VEIL: f32 = 0.16;
/// Light arriving at the lens: at most one every so often.
const ARRIVE_EVERY: Duration = Duration::from_secs(4);
const ARRIVE_HOLD: Duration = Duration::from_millis(340);
/// The progress carrier slides this far over a switch.
const AIM_SPAN: f32 = 1000.;

static OPTIC: LazyLock<ShaderSpec> =
    LazyLock::new(|| ShaderSpec::new(include_str!("shaders/optic.wgsl")));

/// Where Nova looks, and the one movement that changes it.
pub struct Aim {
    /// The shader's look: direction (screen), how far the aperture turns
    /// toward it (0..1), how closed it is (0..1).
    look: Live<[f32; 4]>,
    /// The switch's progress for the sightline: `1 + t * AIM_SPAN` while a
    /// switch runs, 0 at rest.
    progress: Live<[f32; 2]>,
    veil: Live<f32>,
    /// Light arriving at the lens: a ring that closes in on it.
    arrive_scale: Live<f32>,
    arrive_alpha: Live<f32>,
    arrived: Option<Instant>,
    /// The switch that runs: when it began (on `Tx::clock`) and the look it
    /// began from.
    run: Option<(f64, [f32; 4])>,
    /// The world point Nova looked at before the switch.
    from: Option<[f32; 2]>,
}

impl Default for Aim {
    fn default() -> Self {
        Self {
            look: Live::new([0., 1., 0., 0.]),
            progress: Live::new([0., 0.]),
            veil: Live::new(0.),
            arrive_scale: Live::new(1.7),
            arrive_alpha: Live::new(0.),
            arrived: None,
            run: None,
            from: None,
        }
    }
}

impl Aim {
    /// A switch is under way.
    pub fn running(&self) -> bool {
        self.run.is_some()
    }
}

/// Where Nova sits in a stage a side panel takes `right` points of.
struct Frame {
    /// The middle of the free stage.
    cx: f32,
    /// The width of what it holds up.
    w: f32,
    /// The optic and the counts only: something else is being read, or the
    /// stage is too narrow for more.
    slim: bool,
}

fn frame(s: &State, right: f32) -> Frame {
    let left = super::index_room(s);
    let free = (s.mission.camera.viewport[0] - left - right).max(320.);
    let slim = queue::folded(s) || free < 500.;
    Frame {
        cx: left + free / 2.,
        w: (ZONE_W - 40.).min(free - 32.),
        slim,
    }
}

fn optic_d(f: &Frame) -> f32 {
    if f.slim { OPTIC_SLIM } else { OPTIC_D }
}

fn optic_top(f: &Frame) -> f32 {
    if f.slim { SLIM_TOP } else { TOP }
}

/// The optic's middle in page points.
fn optic_centre(f: &Frame) -> [f32; 2] {
    [f.cx, optic_top(f) + optic_d(f) / 2.]
}

/// What Nova holds up under the optic.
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

fn toast_height(s: &State) -> f32 {
    if s.mission.toast.is_some() {
        TOAST_H
    } else {
        0.
    }
}

/// The room Nova takes at the top of the stage, for the camera. The
/// decision counts as its tallest signal, so stepping through what waits
/// never moves the map.
pub fn room(s: &State, right: f32) -> f32 {
    let f = frame(s, right);
    if f.slim && !s.mission.bar.commanding() {
        return slim_room();
    }
    let under = if f.slim {
        0.
    } else {
        queue::signals(s)
            .iter()
            .map(|x| queue::spot_height(s, x, f.w))
            .fold(0., f32::max)
    };
    // A command line that is already open when the map is framed (a first
    // run starts in it) has its room too.
    let command = if s.mission.bar.commanding() {
        COMMAND_H
    } else {
        0.
    };
    optic_top(&f) + optic_d(&f) + UNDER_OPTIC + toast_height(s) + under.max(command) + ZONE_CLEAR
}

/// The room small Nova takes over a sheet that covers the map.
pub fn slim_room() -> f32 {
    SLIM_TOP + OPTIC_SLIM + 10.
}

/// The keep-clear zone Nova owns at the top centre of the stage, in page
/// points `[x, y, w, h]`: rings stay out of it at the overview. `None`
/// while Nova is small beside a panel.
pub fn keep_clear(s: &State, right: f32) -> Option<[f32; 4]> {
    let f = frame(s, right);
    (!f.slim).then(|| {
        let w = ZONE_W.min(f.w + 40.);
        [f.cx - w / 2., 0., w, room(s, right)]
    })
}

/// Where a send's pulse leaves Nova: the optic's lower edge, as it stands
/// with no panel beside it.
pub fn mouth(s: &State) -> [f32; 2] {
    let f = frame(s, 0.);
    let [x, y] = optic_centre(&f);
    [x, y + optic_d(&f) / 2.]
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

/// The lens's ground: a dark glass at night, a pearl by day.
fn optic_ground(s: &State, iris: Color) -> Color {
    let p = &s.palette;
    if p.light {
        Color::WHITE.mix(iris.alpha(1.), 0.05)
    } else {
        p.bg.mix(Color::BLACK, 0.5)
    }
}

/// The lens itself, `d` across, with its shader. Without a GPU shader it
/// is a plain lit disc of the same colour.
fn lens(s: &State, key: &str, d: f32) -> El {
    let p = &s.palette;
    let mood = bar::mood(s);
    let (iris, second) = lights(s, mood);
    let ground = optic_ground(s, iris);
    el().key(key.to_string())
        .size(d, d)
        .radius(d / 2.)
        .inert()
        .a11y_hidden()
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
                .uniform_f32(if p.light { 1. } else { 0. })
                .uniform_f32(0.)
                .live_vec4(&s.mission.queue.aim.look),
        )
}

/// Nova's optic, `d` across: the lens that says how things stand. A press
/// opens the command line.
fn optic(s: &State, d: f32) -> El {
    let p = &s.palette;
    let mood = bar::mood(s);
    let (iris, _) = lights(s, mood);
    let words = match mood {
        Mood::Idle => "Nova: nothing needs you",
        Mood::Working => "Nova: agents are working",
        Mood::Waiting => "Nova: something needs you",
        Mood::Urgent => "Nova: this has waited a while",
    };
    let e = mood.energy();
    el().key("mc-nova")
        .size(d, d)
        .radius(d / 2.)
        .fill(optic_ground(s, iris))
        .shadow(
            if p.light { 2. } else { 0. },
            if p.light { 10. } else { 14. } + 6. * e,
            if p.light {
                Color::BLACK.alpha(0.12)
            } else {
                iris.alpha(0.05 + 0.09 * e)
            },
        )
        .press_scale(crate::design::motion::press())
        .role("button")
        .label(format!("{words}. Ask Nova"))
        .help(zlo_client::mac_or!(
            "Ask Nova  /   ·   Nova's thread  ⌘N",
            "Ask Nova  /   ·   Nova's thread  Ctrl+N"
        ))
        .on_press(|s: &mut State, tx: &mut Tx| {
            tx.animated();
            bar::focus(s, "");
        })
        .child(lens(s, "mc-optic", d))
}

/// The optic as a mark, `d` across, for where Nova is named and not
/// pressed: the same lens, its own keys.
pub(super) fn optic_mark(s: &State, d: f32) -> El {
    el().key("mc-nova-mark")
        .size(d, d)
        .inert()
        .a11y_hidden()
        .child(lens(s, "mc-nova-mark-lens", d))
}

/// The bezel round the optic: a fine ring of ticks, longer at the
/// quarters, that sets the lens into the stage like an instrument's face.
fn bezel(s: &State, centre: [f32; 2]) -> El {
    let p = &s.palette;
    let ink = if p.light {
        p.text.alpha(0.32)
    } else {
        p.text.alpha(0.2)
    };
    let d = BEZEL_D;
    el().key("mc-nova-bezel")
        .pin(
            Some(centre[0] - d / 2.),
            Some(centre[1] - d / 2.),
            None,
            None,
        )
        .size(d, d)
        .inert()
        .a11y_hidden()
        .shape_with(move |[w, h], _| {
            let c = [w / 2., h / 2.];
            let r = w.min(h) / 2. - 1.;
            let mut shape = Shape::new();
            for i in 0..72 {
                let a = i as f32 / 72. * std::f32::consts::TAU;
                let quarter = i % 18 == 0;
                let five = i % 6 == 0;
                let len = if quarter {
                    7.
                } else if five {
                    4.
                } else {
                    2.
                };
                let (sin, cos) = a.sin_cos();
                let from = [c[0] + cos * r, c[1] + sin * r];
                let to = [c[0] + cos * (r - len), c[1] + sin * (r - len)];
                let alpha = if quarter {
                    1.
                } else if five {
                    0.7
                } else {
                    0.4
                };
                shape = shape.segment(from, to, 1., LineCap::Butt, ink.alpha(ink.a * alpha));
            }
            shape.stroke_path(
                &Path::arc(c, r - 10., 0., std::f32::consts::TAU),
                0.75,
                LineCap::Butt,
                ink.alpha(ink.a * 0.45),
            )
        })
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

/// One readout: a rolling figure and its unit on one line.
fn readout(s: &State, k: &Kit, key: &str, n: usize, unit: &str, lit: Color, slim: bool) -> El {
    let p = &s.palette;
    let ink = if n == 0 { p.text_faint } else { lit };
    let number = RollingText::new(format!("{key}-n"), n.to_string())
        .font(numerals(if slim { 13. } else { 20. }, 500.))
        .color(ink)
        .spring(crate::design::motion::roll())
        .build(k);
    row()
        .key(key.to_string())
        .gap(if slim { 4. } else { 6. })
        .items_baseline()
        .child(number)
        .child(
            text(unit.to_string())
                .font(TextStyle::new(if slim { 11.5 } else { 10.5 }, 400.))
                .color(p.text_faint),
        )
}

fn waiting_readout(s: &State, k: &Kit, n: usize, slim: bool) -> El {
    readout(
        s,
        k,
        "mc-deck-waiting",
        n,
        "waiting",
        s.palette.warning,
        slim,
    )
    .role("button")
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

/// The readouts round the optic, as page-level siblings: running and new
/// on its left, waiting and what Nova hears on its right.
fn readouts(s: &State, k: &Kit, centre: [f32; 2]) -> [El; 2] {
    let p = &s.palette;
    let c = counts(s);
    let reach = BEZEL_D / 2. + READOUT_GAP;
    let side_w = (ZONE_W / 2. - reach).max(120.);
    let (heard, ink) = hearing(s);
    let left = col()
        .key("mc-deck-readouts")
        .pin(
            Some(centre[0] - reach - side_w),
            Some(centre[1] - 27.),
            None,
            None,
        )
        .w(side_w)
        .h(54.)
        .items_end()
        .gap(2.)
        .child(readout(
            s,
            k,
            "mc-deck-running",
            c.running,
            "running",
            p.text,
            false,
        ))
        .child(readout(
            s,
            k,
            "mc-deck-new",
            c.fresh,
            "new",
            optics::mint(p),
            false,
        ));
    let right = col()
        .key("mc-deck-readouts-right")
        .pin(Some(centre[0] + reach), Some(centre[1] - 27.), None, None)
        .w(side_w)
        .h(54.)
        .items_start()
        .gap(4.)
        .child(waiting_readout(s, k, c.waiting, false))
        .child(
            text(heard)
                .key("mc-deck-hearing")
                .font(TextStyle::new(11.5, 400.))
                .color(ink)
                .truncate(),
        );
    [left, right]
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
                "{} has waited {}",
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
        return (format!("{} · {verb}", profile.display_name), p.text_muted);
    }
    match counts(s).waiting {
        0 if map.profiles.is_empty() => ("Waiting for the first profile".into(), p.text_faint),
        0 => ("All quiet".into(), p.text_faint),
        _ => ("Listening".into(), p.text_faint),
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
            (0.2, ink),
            (0.8, ink),
            (1., ink.alpha(0.)),
        ],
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

/// The command line: a ruled line of the instrument under the lens, whom
/// the words go to on its left.
fn command(s: &State, picks: bool, width: f32) -> El {
    let p = &s.palette;
    let m = &s.mission;
    let to = bar::address(s);
    let hint = match &to {
        Address::Nova => "Ask Nova, or @ a profile to start a project".to_string(),
        Address::Profile { name, .. } => format!("Give {name} a goal"),
        Address::Task { .. } => "Message this task".to_string(),
    };
    let direct = !matches!(to, Address::Nova);
    let (iris, _) = lights(s, bar::mood(s));
    let rule = if direct {
        optics::ice(p)
    } else {
        iris.alpha(1.)
    };
    let field = crate::workspace::ui::grow_box(
        crate::workspace::ui::plain_area(&m.bar.input, 15., &hint, p)
            .key("mc-bar-input")
            .label("Message")
            .on_edit(|s: &mut State| &mut s.mission.bar.input)
            .on_input_change(|s: &mut State, _: &mut Tx| bar::input_changed(s))
            .on_key(bar::on_input_key)
            .on_submit(bar::submit),
        crate::workspace::ui::plain_area_line(15.),
        1,
        4,
    );
    let mut block = col()
        .key("mc-deck-command")
        .w(width)
        .transition(Transition::opacity())
        .role("group")
        .label(format!("Message {}", to.label()))
        .child(
            row()
                .w_full()
                .min_h(COMMAND_H - 2.)
                .py(8.)
                .px(4.)
                .gap(12.)
                .center_y()
                .child(
                    text(format!("{} ›", to.label()))
                        .key("mc-bar-to")
                        .font(TextStyle::new(12.5, 500.))
                        .color(if direct { optics::ice(p) } else { p.text_muted })
                        .truncate()
                        .max_w(180.),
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
        )
        .child(
            fading(rule.alpha(if p.light { 0.55 } else { 0.45 }))
                .key("mc-bar-rule")
                .w_full(),
        );
    if picks {
        block = block.child(
            row()
                .key("mc-bar-pick")
                .w_full()
                .h(PICKS_H)
                .pt(8.)
                .gap(6.)
                .center()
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

/// The world point Nova looks at now, if any: the spotlighted signal's.
pub(super) fn looking_at(s: &State) -> Option<[f32; 2]> {
    let signals = queue::signals(s);
    let at = queue::spot(s, &signals);
    signals.get(at).and_then(|x| sight(s, x)).map(|(w, _)| w)
}

/// The look the optic rests at: turned toward the node in view, open.
fn rest_look(s: &State) -> [f32; 4] {
    let f = frame(s, super::panel_room(s));
    let Some(world) = looking_at(s) else {
        return [0., 1., 0., 0.];
    };
    let [x, y] = s.mission.camera.screen_of(world);
    let [cx, cy] = optic_centre(&f);
    let (dx, dy) = (x - cx, y - cy);
    let len = (dx * dx + dy * dy).sqrt();
    if len < 1. {
        return [0., 1., 0., 0.];
    }
    let [ex, ey] = exit_dir([dx / len, dy / len]);
    [ex, ey, 1., 0.]
}

/// The way the sightline leaves the lens for a node in direction `n`: out
/// to the side the node is on and a little down, so it clears the words
/// under the optic before it comes down to the map.
fn exit_dir(n: [f32; 2]) -> [f32; 2] {
    let side = if n[0] < 0. { -1. } else { 1. };
    let v = [n[0] * 0.5 + side * 0.32, n[1] * 0.5 + 0.38];
    let len = (v[0] * v[0] + v[1] * v[1]).sqrt().max(0.001);
    [v[0] / len, v[1] / len]
}

fn ease(x: f32) -> f32 {
    let x = x.clamp(0., 1.);
    x * x * (3. - 2. * x)
}

fn ease_out(x: f32) -> f32 {
    let x = x.clamp(0., 1.);
    1. - (1. - x) * (1. - x) * (1. - x)
}

/// The look `t` of the way through a switch from `from` to `to`: the
/// aperture closes, turns and opens again on the new node.
fn look_at(from: [f32; 4], to: [f32; 4], t: f32) -> [f32; 4] {
    let turn = ease((t - 0.12) / 0.5);
    // Turn round the circle, not through the middle.
    let a0 = from[1].atan2(from[0]);
    let mut a1 = to[1].atan2(to[0]);
    let tau = std::f32::consts::TAU;
    while a1 - a0 > std::f32::consts::PI {
        a1 -= tau;
    }
    while a0 - a1 > std::f32::consts::PI {
        a1 += tau;
    }
    let a = a0 + (a1 - a0) * turn;
    let closed = if t < 0.3 {
        ease(t / 0.3)
    } else {
        1. - ease((t - 0.5) / 0.5)
    };
    let turned = from[2] + (to[2] - from[2]) * turn;
    [a.cos(), a.sin(), turned, closed.max(0.)]
}

/// Nova looks somewhere new (the spotlight stepped, or what it looked at
/// was answered): one movement, interruptible, from where it looked
/// (`from`, a world point) to what the spotlight holds now.
pub(super) fn retarget(s: &mut State, from: Option<[f32; 2]>, tx: &mut Tx) {
    let to = looking_at(s);
    let aim = &s.mission.queue.aim;
    if to == from && !aim.running() {
        return;
    }
    if !super::lively(s) {
        let rest = rest_look(s);
        let aim = &mut s.mission.queue.aim;
        aim.run = None;
        aim.from = None;
        aim.look.set(rest);
        aim.progress.set([0., 0.]);
        aim.veil.set(0.);
        return;
    }
    let aim = &mut s.mission.queue.aim;
    let start = tx.clock();
    aim.run = Some((start, aim.look.get()));
    aim.from = from;
    aim.progress.set([1., 0.]);
    tx.wake_at_key(AIM_WAKE, start);
}

/// Step a running switch (from `poll`): the look, the line's progress and
/// the veil, with no commit. Returns whether the view must be built again
/// (the switch landed and its old line goes).
pub(super) fn step_aim(s: &mut State, tx: &mut Tx) -> bool {
    let Some((start, from)) = s.mission.queue.aim.run else {
        return false;
    };
    let now = tx.clock();
    let t = ((now - start) / AIM_TIME).clamp(0., 1.) as f32;
    let to = rest_look(s);
    let lively = super::lively(s);
    let aim = &mut s.mission.queue.aim;
    if t >= 1. || !lively {
        aim.run = None;
        aim.from = None;
        aim.look.set(to);
        aim.progress.set([0., 0.]);
        aim.veil.set(0.);
        return true;
    }
    aim.look.set(look_at(from, to, t));
    aim.progress.set([1. + t * AIM_SPAN, 0.]);
    aim.veil.set(VEIL * (std::f32::consts::PI * t).sin());
    tx.wake_at_key(AIM_WAKE, now + 1. / 120.);
    false
}

/// Something reported back: light arrives at the lens, once. A finite
/// event, and at most one every few seconds.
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
    aim.arrive_scale.pulse(0.86, 1.7, ARRIVE_HOLD);
    aim.arrive_alpha.pulse(0.85, 0., Duration::from_millis(120));
}

/// The ring of arriving light over the optic.
fn arrival(s: &State, centre: [f32; 2], d: f32) -> El {
    let (iris, _) = lights(s, bar::mood(s));
    let aim = &s.mission.queue.aim;
    el().key("mc-nova-arrive")
        .pin(
            Some(centre[0] - d / 2.),
            Some(centre[1] - d / 2.),
            None,
            None,
        )
        .size(d, d)
        .radius(d / 2.)
        .border(1.5, Color::WHITE.mix(iris.alpha(1.), 0.4))
        .inert()
        .a11y_hidden()
        .live_scale(
            aim.arrive_scale
                .smooth_with(Curve::tween(0.34, Easing::EASE_IN))
                .rest_with(rune::Anim::INSTANT),
        )
        .live_opacity(
            aim.arrive_alpha
                .smooth(Spring::new(0.14, 0.))
                .rest(Spring::new(0.3, 0.)),
        )
}

fn bezier(a: [f32; 2], c1: [f32; 2], c2: [f32; 2], b: [f32; 2], t: f32) -> [f32; 2] {
    let u = 1. - t;
    let (w0, w1, w2, w3) = (u * u * u, 3. * u * u * t, 3. * u * t * t, t * t * t);
    [
        w0 * a[0] + w1 * c1[0] + w2 * c2[0] + w3 * b[0],
        w0 * a[1] + w1 * c1[1] + w2 * c2[1] + w3 * b[1],
    ]
}

/// Points along a sightline, lens first.
type Route = Vec<[f32; 2]>;

/// Points a route is drawn through, per curve.
const ROUTE_STEPS: usize = 24;

fn sample(mut out: Route, a: [f32; 2], c1: [f32; 2], c2: [f32; 2], b: [f32; 2]) -> Route {
    for i in 1..=ROUTE_STEPS {
        out.push(bezier(a, c1, c2, b, i as f32 / ROUTE_STEPS as f32));
    }
    out
}

/// The sightline from the lens to a node, laid like a cable: out of the
/// lens to the node's side ([`exit_dir`]), round the edge of the words
/// under the optic (`words`, their box) and down into the node.
fn curve(lens: [f32; 4], words: [f32; 4], eye: [f32; 2]) -> Option<Route> {
    let c = [lens[0] + lens[2] / 2., lens[1] + lens[3] / 2.];
    let r = lens[2] / 2.;
    let (dx, dy) = (eye[0] - c[0], eye[1] - c[1]);
    let len = (dx * dx + dy * dy).sqrt();
    if len < r + RETICLE_R + 12. {
        return None;
    }
    let n = [dx / len, dy / len];
    let e = exit_dir(n);
    let side = if e[0] < 0. { -1. } else { 1. };
    let from = [c[0] + e[0] * (r + 1.), c[1] + e[1] * (r + 1.)];
    let end = [
        eye[0] - n[0] * (RETICLE_R + 4.),
        eye[1] - n[1] * (RETICLE_R + 4.),
    ];
    let edge = if side < 0. {
        words[0] - 6.
    } else {
        words[0] + words[2] + 6.
    };
    let top = words[1];
    let mut route = vec![from];
    if words[3] < 1. || end[1] < top || (end[0] - edge) * side > 0. && end[1] < top + 60. {
        // Nothing under the optic to go round, or the node is beside it.
        let span = len - r;
        let c1 = [from[0] + e[0] * span * 0.38, from[1] + e[1] * span * 0.38];
        let c2 = [end[0], end[1] - span * 0.3];
        return Some(sample(route, from, c1, c2, end));
    }
    // Round the corner of the words, then down into the node.
    let corner = [edge, top + 34.];
    route = sample(
        route,
        from,
        [from[0] + side * 46., top - 8.],
        [edge, top - 8.],
        corner,
    );
    let fall = (end[1] - corner[1]).max(10.);
    Some(sample(
        route,
        corner,
        [corner[0], corner[1] + fall * 0.55],
        [end[0] - (end[0] - corner[0]) * 0.5, end[1] - fall * 0.1],
        end,
    ))
}

/// The four arcs and four ticks of the reticle round `eye`: `open` 0 is
/// wide and turned, 1 is set.
fn reticle(mut shape: Shape, eye: [f32; 2], open: f32, ink: Color) -> Shape {
    let e = ease_out(open);
    let r = RETICLE_R * (1.9 - 0.9 * e);
    let turn = (1. - e) * 0.7;
    let alpha = 0.3 + 0.62 * e;
    for quarter in 0..4 {
        let mid = quarter as f32 * std::f32::consts::FRAC_PI_2 + std::f32::consts::FRAC_PI_4 + turn;
        shape = shape.stroke_path(
            &Path::arc(eye, r, mid - 0.42, mid + 0.42),
            1.4,
            LineCap::Round,
            ink.alpha(alpha),
        );
        let a = quarter as f32 * std::f32::consts::FRAC_PI_2 + turn;
        let (sin, cos) = a.sin_cos();
        shape = shape.segment(
            [eye[0] + cos * (r - 3.), eye[1] + sin * (r - 3.)],
            [eye[0] + cos * (r + 4.), eye[1] + sin * (r + 4.)],
            1.,
            LineCap::Round,
            ink.alpha(alpha * 0.8),
        );
    }
    if open < 1. {
        // The flare as it sets.
        let flare = (1. - e) * ease(open / 0.3);
        shape = shape.stroke_path(
            &Path::arc(eye, RETICLE_R * (1. + 0.7 * e), 0., std::f32::consts::TAU),
            1.,
            LineCap::Butt,
            Color::WHITE.mix(ink, 0.3).alpha(0.5 * flare),
        );
    }
    shape
}

/// Paint the curve from `from_u` to `to_u` of its length: quiet in the
/// middle, firmer where it leaves the lens and where it comes into its
/// node, with a bright leading edge at `head` if one runs.
fn stroke(
    mut shape: Shape,
    route: &[[f32; 2]],
    sight: &Sight,
    to_u: f32,
    head: Option<f32>,
    fade: f32,
) -> Shape {
    let Sight {
        ink,
        clear_y,
        words,
    } = *sight;
    let steps = route.len().saturating_sub(1).max(1);
    let lerp =
        |a: [f32; 2], b: [f32; 2], t: f32| [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t];
    for i in 1..route.len() {
        let u0 = (i - 1) as f32 / steps as f32;
        let u = i as f32 / steps as f32;
        if u0 >= to_u {
            break;
        }
        let last = route[i - 1];
        let next = if u > to_u {
            lerp(last, route[i], (to_u - u0) * steps as f32)
        } else {
            route[i]
        };
        let mid = (u0 + u) / 2.;
        let leave = 0.42 * (1. - ease(mid / 0.25));
        let arrive = 0.5 * ease((mid - 0.66) / 0.34);
        let clear = ease((last[1] - clear_y) / 14.).max(if clear_y <= 0. { 1. } else { 0. })
            * (1. - covered(words, last));
        let mut alpha = (0.28 + leave + arrive) * fade * clear;
        let mut width = 1. + 0.35 * ease((mid - 0.66) / 0.34);
        let mut col = ink;
        if let Some(h) = head {
            let behind = h - mid;
            if (0. ..0.14).contains(&behind) {
                let glow = 1. - behind / 0.14;
                alpha = alpha.max(glow * clear);
                width += 1.6 * glow;
                col = ink.mix(Color::WHITE, 0.6 * glow);
                shape = shape.segment(
                    last,
                    next,
                    width + 6.,
                    LineCap::Round,
                    col.alpha(0.16 * glow * clear),
                );
            }
        }
        if alpha > 0.004 {
            if alpha > 0.3 {
                shape = shape.segment(
                    last,
                    next,
                    width + 3.,
                    LineCap::Butt,
                    col.alpha(alpha * 0.12),
                );
            }
            shape = shape.segment(last, next, width, LineCap::Round, col.alpha(alpha));
        }
    }
    shape
}

/// What every stroke of the sightline shares: its colour, the line above
/// which it fades (Nova's own room), and the decision's words, which it
/// passes behind.
#[derive(Clone, Copy)]
struct Sight {
    ink: Color,
    clear_y: f32,
    words: [f32; 4],
}

/// How far `at` is inside the words' box (1 well inside, 0 clear of it).
fn covered(words: [f32; 4], at: [f32; 2]) -> f32 {
    let out_x = (words[0] - at[0]).max(at[0] - words[0] - words[2]);
    let out_y = (words[1] - at[1]).max(at[1] - words[1] - words[3]);
    1. - ease(out_x.max(out_y) / 10. + 1.)
}

/// The progress carrier's phase: `None` at rest, else 0..1.
fn aim_phase(carrier: [f32; 4], home: f32) -> Option<f32> {
    let x = carrier[0] - home;
    (x >= 0.5).then(|| ((x - 1.) / AIM_SPAN).clamp(0., 1.))
}

/// Nova's sightline and what it hangs on, as page-level siblings: the
/// canvas, the eyes (unseen elements the camera moves exactly as it moves
/// the map, so their middles are the nodes' places on screen: where Nova
/// looks and where it looked) and the switch's progress carrier.
fn sightline_layers(s: &State, world: [f32; 2], ink: Color) -> [El; 4] {
    let m = &s.mission;
    // Up close the node is right there under its own name, and a line
    // across the profile would run through its labels: the reticle alone
    // says where Nova looks.
    let line = m.camera.level < super::camera::Level::L2;
    // The section strip sits right under Nova: the line starts past it.
    let clear_y = if super::strip_shown(s) {
        room(s, super::panel_room(s)) + super::STRIP_ROOM - 4.
    } else {
        0.
    };
    let from_world = m.queue.aim.from.filter(|_| m.queue.aim.running());
    let had_from = from_world.is_some();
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
    let eye = twin("mc-eye", world);
    let eye_from = twin("mc-eye-from", from_world.unwrap_or(world));
    let carrier = el()
        .key("mc-aim")
        .pin(Some(0.), Some(0.), None, None)
        .size(1., 1.)
        .inert()
        .a11y_hidden()
        .live_offset(&m.queue.aim.progress);
    let canvas = el()
        .key("mc-sight")
        .pin(Some(0.), Some(0.), Some(0.), Some(0.))
        .inert()
        .a11y_hidden()
        .transition(Transition::opacity())
        .shape_between(
            [
                "mc-nova".to_string(),
                "mc-eye".to_string(),
                "mc-eye-from".to_string(),
                "mc-aim".to_string(),
                "mc-deck".to_string(),
            ],
            move |frames, mut shape| {
                let Some([lens, eye, from, aim, words]) = frames else {
                    return shape;
                };
                let centre = |r: [f32; 4]| [r[0] + r[2] / 2., r[1] + r[3] / 2.];
                let to = centre(eye);
                let sight = Sight {
                    ink,
                    clear_y,
                    words,
                };
                let t = aim_phase(aim, 0.);
                match t {
                    None => {
                        if line && let Some(c) = curve(lens, words, to) {
                            shape = stroke(shape, &c, &sight, 1., None, 1.);
                        }
                        reticle(shape, to, 1., ink)
                    }
                    Some(t) => {
                        // The old line retracts into the lens.
                        let back = ease(t / 0.42);
                        if line
                            && had_from
                            && back < 1.
                            && let Some(c) = curve(lens, words, centre(from))
                        {
                            shape = stroke(shape, &c, &sight, 1. - back, None, 1. - back);
                        }
                        // A bright edge runs down the new one.
                        let grow = ease_out((t - 0.24) / 0.56);
                        if line
                            && grow > 0.
                            && let Some(c) = curve(lens, words, to)
                        {
                            let head = (grow < 1.).then_some(grow);
                            let tail = ease((t - 0.8) / 0.2);
                            shape =
                                stroke(shape, &c, &sight, grow, head.or(Some(1. + tail * 0.2)), 1.);
                        }
                        // And the reticle opens on its node.
                        let open = (t - 0.62) / 0.38;
                        if open > 0. {
                            shape = reticle(shape, to, open.min(1.), ink);
                        }
                        shape
                    }
                }
            },
        );
    [canvas, eye, eye_from, carrier]
}

/// The send's pulse: three lights that leave the optic.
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

/// The veil a switch lays over the map for a moment: everything but the
/// line and its node loses a little contrast.
fn veil(s: &State) -> El {
    let p = &s.palette;
    let [left, right] = super::stage_edges(s);
    el().key("mc-aim-veil")
        .pin(Some(left), Some(0.), None, Some(0.))
        .w((right - left).max(0.))
        .fill(p.bg)
        .inert()
        .a11y_hidden()
        .live_opacity(&s.mission.queue.aim.veil)
}

/// Small Nova beside a sheet or the ledger: the optic and the counts.
fn slim(s: &State, k: &Kit, f: &Frame) -> El {
    let p = &s.palette;
    let c = counts(s);
    let d = OPTIC_SLIM;
    let w = 300.;
    row()
        .key("mc-deck")
        .pin(Some(f.cx - w / 2.), Some(SLIM_TOP), None, None)
        .w(w)
        .h(d)
        .gap(14.)
        .center()
        .role("group")
        .label("Nova")
        .child(optic(s, d))
        .child(readout(
            s,
            k,
            "mc-deck-running",
            c.running,
            "running",
            p.text,
            true,
        ))
        .child(waiting_readout(s, k, c.waiting, true))
        .child(readout(
            s,
            k,
            "mc-deck-new",
            c.fresh,
            "new",
            optics::mint(p),
            true,
        ))
}

/// Nova and everything that hangs on it, as page-level siblings, back to
/// front. `right` is the room a side panel takes.
pub fn view(s: &State, k: &Kit, right: f32) -> Vec<El> {
    let m = &s.mission;
    let f = frame(s, right);
    let what = body(s, &f);
    if !m.queue.aim.running() {
        // At rest the aperture looks where the line goes; this keeps it
        // true after the camera moved. Equal values wake nothing.
        m.queue.aim.look.set(rest_look(s));
    }
    let mut out = vec![veil(s)];
    if f.slim && !matches!(what, Body::Command { .. }) {
        out.push(slim(s, k, &f));
        out.extend(travel(s));
        return out;
    }
    let d = optic_d(&f);
    let centre = optic_centre(&f);
    if let Body::Spotlight(signals, at) = &what {
        // Up close Nova looks only inside the profile that fills the
        // stage: a line to a neighbour would run off it.
        let near = |id: &str| m.focus.as_deref().is_none_or(|f| f == id);
        if let Some((world, ink)) = signals.get(*at).and_then(|x| sight(s, x))
            && super::in_view(s, signals[*at].profile_id())
            && near(signals[*at].profile_id())
        {
            out.extend(sightline_layers(s, world, ink));
        }
    }
    if !f.slim {
        out.push(bezel(s, centre));
        out.extend(readouts(s, k, centre));
    }
    out.push(optic(s, d).pin(
        Some(centre[0] - d / 2.),
        Some(centre[1] - d / 2.),
        None,
        None,
    ));
    out.push(arrival(s, centre, d));

    let mut under = col()
        .key("mc-deck")
        .pin(
            Some(f.cx - f.w / 2.),
            Some(optic_top(&f) + d + UNDER_OPTIC),
            None,
            None,
        )
        .w(f.w)
        .items_center()
        .role("group")
        .label("Nova");
    if let Some(t) = &m.toast {
        under = under.child(toast(s, t));
    }
    match &what {
        Body::None => {}
        Body::Command { picks } => under = under.child(command(s, *picks, f.w.min(520.))),
        Body::Spotlight(signals, at) => {
            under = under.children(queue::spotlight(s, signals, *at, f.w));
        }
    }
    out.push(under);
    out.extend(travel(s));
    out
}
