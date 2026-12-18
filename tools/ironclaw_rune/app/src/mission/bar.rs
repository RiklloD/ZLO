//! The one composer: a floating card at the bottom centre of the map. Nova
//! is addressed here and speaks from here; there is no side column.
//!
//! - **Nova's glyph** at the left end says how things stand (idle, working,
//!   waiting on the person, urgent) without moving; a press, or `mod+n`,
//!   opens Nova's thread in a sheet.
//! - **The address chip** says where a send goes: Nova at the overview, a
//!   profile after `@`, a number key or a fly to it, the open task while its
//!   sheet shows.
//! - **A send always returns to the overview.** The sheet closes, the camera
//!   flies back out, and a dot travels from the bar to the profile, where a
//!   planning node appears.
//!
//! Everything addressed to the person stacks above the bar ([`dock`]): the
//! settle toast, Nova's proposed start, the decision cards.

use std::time::Duration;

use rune::{Color, El, Key, KeyEvent, Live, Spring, TextEdit, TextStyle, Tx, col, el, row, text};
use zlo_client::mission::{MapTaskState, MissionOrigin, MissionStartRequest};

use super::camera::HALF;
use super::live::{self, Request};
use super::model::NodeId;
use super::queue::{self, Weight};
use crate::state::State;

/// The bar's width, and the room it and its margin take at the bottom.
pub const BAR_W: f32 = 620.;
/// The least the bar leaves free on each side of the stage.
const BAR_MARGIN: f32 = 16.;
/// The bar's resting height, how far it floats above the page's bottom, and
/// the clear map kept above the topmost thing stacked on it.
const BAR_H: f32 = 48.;
const BAR_LIFT: f32 = 18.;
const STACK_CLEAR: f32 = 12.;
/// The toast's height with the gap under it.
const TOAST_ROOM: f32 = 40.;
pub const BAR_ROOM: f32 = 84.;
const GLYPH_D: f32 = 30.;
/// The send's travelling dot.
const TRAVEL: Spring = Spring::new(0.75, 0.0);
const TRAVEL_FADE: Spring = Spring::new(0.5, 0.0);
const TRAVEL_HOLD: Duration = Duration::from_millis(520);

/// Where a send goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Address {
    Nova,
    Profile { id: String, name: String },
    Task { thread_id: String, title: String },
}

impl Address {
    pub fn label(&self) -> String {
        match self {
            Self::Nova => "Nova".into(),
            Self::Profile { name, .. } => format!("@{name}"),
            Self::Task { title, .. } => title.clone(),
        }
    }
}

pub struct BarState {
    pub input: TextEdit,
    /// A profile picked with `@` or a number key; `None` follows the camera.
    pub picked: Option<String>,
    /// The travelling dot's offset from the bar and its opacity.
    travel: Live<[f32; 2]>,
    travel_alpha: Live<f32>,
}

impl Default for BarState {
    fn default() -> Self {
        Self {
            input: TextEdit::new(""),
            picked: None,
            travel: Live::new([0., 0.]),
            travel_alpha: Live::new(0.),
        }
    }
}

impl BarState {
    /// The person is writing: the decision cards fold to a count.
    pub fn typing(&self) -> bool {
        self.input.focused && !self.input.text.trim().is_empty()
    }
}

fn profile_name(s: &State, id: &str) -> Option<String> {
    s.mission
        .store
        .map
        .profiles
        .iter()
        .find(|p| p.profile_id == id)
        .map(|p| p.display_name.clone())
}

/// Who the bar is addressed to right now.
pub fn address(s: &State) -> Address {
    let m = &s.mission;
    if let Some(sheet) = &m.sheet {
        if sheet.nova {
            return Address::Nova;
        }
        if let Some(thread_id) = &sheet.thread {
            return Address::Task {
                thread_id: thread_id.clone(),
                title: sheet.title.clone(),
            };
        }
    }
    let profile = m.bar.picked.as_ref().or(m.focus.as_ref());
    match profile.and_then(|id| Some((id.clone(), profile_name(s, id)?))) {
        Some((id, name)) => Address::Profile { id, name },
        None => Address::Nova,
    }
}

/// The profiles an `@name` being typed could mean, best first.
fn at_matches(s: &State) -> Vec<(String, String)> {
    let Some(typed) = s.mission.bar.input.text.strip_prefix('@') else {
        return Vec::new();
    };
    let typed = typed.split_whitespace().next().unwrap_or("").to_lowercase();
    let mut hits: Vec<(String, String)> = s
        .mission
        .store
        .map
        .profiles
        .iter()
        .filter(|p| {
            p.display_name
                .to_lowercase()
                .replace(' ', "")
                .starts_with(&typed)
        })
        .map(|p| (p.profile_id.clone(), p.display_name.clone()))
        .collect();
    hits.truncate(6);
    hits
}

/// Address the bar to a profile (from `@`, or a chip).
pub fn pick(s: &mut State, profile_id: &str) {
    let rest = s.mission.bar.input.text.strip_prefix('@').map(|t| {
        t.split_once(char::is_whitespace)
            .map_or("", |(_, rest)| rest)
            .to_string()
    });
    if let Some(rest) = rest {
        s.mission.bar.input.replace_text(rest);
    }
    s.mission.bar.picked = Some(profile_id.to_string());
    s.mission.bar.input.focused = true;
}

/// The field changed: `@name ` followed by a space picks that profile.
fn input_changed(s: &mut State) {
    let text = s.mission.bar.input.text.clone();
    if !text.starts_with('@') || !text.contains(char::is_whitespace) {
        return;
    }
    if let Some((id, _)) = at_matches(s).into_iter().next() {
        pick(s, &id);
    }
}

/// Put the keys in the bar, with `typed` as its first characters.
pub fn focus(s: &mut State, typed: &str) {
    let input = &mut s.mission.bar.input;
    input.focused = true;
    if !typed.is_empty() {
        input.insert(typed);
    }
}

/// Keys while the bar has them: `Esc` hands them back to the map.
fn on_input_key(s: &mut State, ev: &KeyEvent, _: &mut Tx) -> bool {
    match ev.key {
        Key::Escape => {
            let bar = &mut s.mission.bar;
            bar.input.focused = false;
            if bar.input.text.is_empty() {
                bar.picked = None;
            }
            true
        }
        // Backspace in an empty field lets the picked profile go.
        Key::Backspace if s.mission.bar.input.text.is_empty() => {
            s.mission.bar.picked.take().is_some()
        }
        _ => false,
    }
}

/// Send what the bar holds to whom it is addressed, then return to the
/// overview: any sheet closes and the camera flies back out.
pub fn submit(s: &mut State, tx: &mut Tx) {
    // `@name` alone: Enter picks the profile.
    if s.mission.bar.input.text.starts_with('@')
        && let Some((id, _)) = at_matches(s).into_iter().next()
    {
        pick(s, &id);
        if s.mission.bar.input.text.trim().is_empty() {
            return;
        }
    }
    let words = s.mission.bar.input.text.trim().to_string();
    if words.is_empty() {
        return;
    }
    tx.animated();
    let to = address(s);
    s.mission.bar.input.replace_text("");
    s.mission.bar.input.focused = false;
    s.mission.bar.picked = None;
    let target = match &to {
        Address::Nova => None,
        Address::Profile { id, .. } => Some(id.clone()),
        Address::Task { thread_id, .. } => s
            .mission
            .store
            .locate(thread_id)
            .map(|(profile, _)| profile.profile_id.clone()),
    };
    match to {
        Address::Nova => live::send(s, Request::NovaMessage(words)),
        Address::Profile { id, .. } => {
            super::began(s, &id, &words, tx);
            live::send(
                s,
                Request::Start(MissionStartRequest {
                    profile_id: id,
                    goal: Some(words.clone()),
                    prompt: words,
                    origin: MissionOrigin::Person,
                    confirmed: true,
                }),
            );
        }
        Address::Task { thread_id, .. } => {
            // Its chat is the sheet's: the message takes the chat's own
            // path (a steer while a turn runs, queued or a new turn if not).
            let open = s.chat.as_ref().is_some_and(|c| c.thread_id == thread_id);
            #[cfg(test)]
            s.mission.live.sent.push(Request::Message {
                thread_id: thread_id.clone(),
                text: words.clone(),
            });
            if open && !s.fixture {
                crate::chat::send_text(s, words, Vec::new(), Vec::new(), None, tx);
            } else if !cfg!(test) {
                live::send(
                    s,
                    Request::Message {
                        thread_id,
                        text: words,
                    },
                );
            }
        }
    }
    super::close_panels(s);
    super::overview(s);
    travel(s, target.as_deref());
}

/// The sent words travel: one dot from the bar to the profile they went to.
fn travel(s: &mut State, profile_id: Option<&str>) {
    if !super::lively(s) || s.fixture {
        return;
    }
    let m = &s.mission;
    let Some(center) = profile_id.and_then(|id| {
        m.placed
            .profiles
            .iter()
            .find(|p| p.profile_id == id)
            .map(|p| p.center)
    }) else {
        return;
    };
    // Where the profile lands once the camera is back at the overview.
    let [x, y] = m.camera.screen_of(center);
    let [_, h] = m.camera.viewport;
    let (left, width) = stage(s, 0.);
    let from = [left + width / 2., h - BAR_ROOM + 10.];
    m.bar
        .travel
        .pulse([x - from[0], y - from[1]], [0., 0.], TRAVEL_HOLD);
    m.bar.travel_alpha.pulse(0.95, 0., TRAVEL_HOLD);
}

/// How Nova stands, drawn as its glyph.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mood {
    Idle,
    Working,
    Waiting,
    Urgent,
}

pub fn mood(s: &State) -> Mood {
    let map = &s.mission.store.map;
    if map
        .attention
        .iter()
        .any(|a| a.nudged_at.is_some() && a.seen_at.is_none())
    {
        Mood::Urgent
    } else if !map.attention.is_empty() || s.mission.queue.confirm.is_some() {
        Mood::Waiting
    } else if map.profiles.iter().any(|p| {
        p.projects.iter().any(|x| {
            x.working_since.is_some() || x.tasks.iter().any(|t| t.state == MapTaskState::Working)
        })
    }) {
        Mood::Working
    } else {
        Mood::Idle
    }
}

/// Nova's glyph: a ring whose inside says how things stand. It does not
/// move; an idle map draws nothing.
fn glyph(s: &State) -> El {
    let p = &s.palette;
    let mood = mood(s);
    let (ring, core, core_d, words): (Color, Color, f32, &str) = match mood {
        Mood::Idle => (
            p.text.alpha(0.35),
            p.text.alpha(0.5),
            6.,
            "Nova: nothing needs you",
        ),
        Mood::Working => (p.text.alpha(0.8), p.text, 10., "Nova: agents are working"),
        Mood::Waiting => (
            p.warning.alpha(0.8),
            p.warning,
            10.,
            "Nova: something needs you",
        ),
        Mood::Urgent => (p.warning, p.warning, 16., "Nova: this has waited a while"),
    };
    let mut inner = el().size(core_d, core_d).radius(core_d / 2.).fill(core);
    if mood == Mood::Working {
        // A ring inside the ring: coordinating.
        inner = el()
            .size(14., 14.)
            .radius(7.)
            .border(1.5, p.text.alpha(0.7))
            .center()
            .child(el().size(4., 4.).radius(2.).fill(core));
    }
    el().key("mc-nova")
        .size(GLYPH_D, GLYPH_D)
        .radius(GLYPH_D / 2.)
        .border(1.5, ring)
        .hover_border(p.text)
        .press_scale(crate::design::motion::press())
        .center()
        .role("button")
        .label(format!("{words}. Open Nova"))
        .help(zlo_client::mac_or!("Open Nova  ⌘N", "Open Nova  Ctrl+N"))
        .on_press(|s: &mut State, tx: &mut Tx| super::sheet::open_nova(s, tx))
        .child(inner)
}

/// The settle toast: what just left the map, and the way to put it back.
fn toast(s: &State, toast: &super::Toast) -> El {
    let p = &s.palette;
    let mut line = row()
        .key("mc-toast")
        .h(32.)
        .pl(12.)
        .pr(6.)
        .gap(10.)
        .center_y()
        .radius(10.)
        .fill(p.surface_overlay)
        .border(1., p.border_strong)
        .transition(crate::design::motion::pop(6.))
        .child(
            text(toast.text.clone())
                .font(TextStyle::new(12.5, 500.))
                .color(p.text)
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
    } else {
        line = line.pr(12.);
    }
    line
}

/// The bar itself.
fn bar(s: &State, width: f32) -> El {
    let p = &s.palette;
    let m = &s.mission;
    let to = address(s);
    let hint = match &to {
        Address::Nova => "Ask Nova, or @ a profile to start a project…".to_string(),
        Address::Profile { name, .. } => format!("Give {name} a goal…"),
        Address::Task { .. } => "Message this task…".to_string(),
    };
    let chip = row()
        .key("mc-bar-to")
        .h(24.)
        .px(9.)
        .center_y()
        .radius(7.)
        .fill(p.surface_raised)
        .max_w(180.)
        .child(
            text(to.label())
                .font(TextStyle::new(12., 600.))
                .color(match to {
                    Address::Nova => p.text_muted,
                    _ => p.text,
                })
                .truncate(),
        );
    let field = crate::workspace::ui::grow_box(
        crate::workspace::ui::plain_area(&m.bar.input, 14., &hint, p)
            .key("mc-bar-input")
            .label("Message")
            .on_edit(|s: &mut State| &mut s.mission.bar.input)
            .on_input_change(|s: &mut State, _: &mut Tx| input_changed(s))
            .on_key(on_input_key)
            .on_submit(submit),
        crate::workspace::ui::plain_area_line(14.),
        1,
        4,
    );
    row()
        .key("mc-bar")
        .w(width)
        .min_h(BAR_H)
        .py(8.)
        .pl(9.)
        .pr(12.)
        .gap(10.)
        .center_y()
        .radius(16.)
        .continuous_corners()
        .fill(p.surface_overlay)
        .border(
            1.,
            if m.bar.input.focused {
                p.text.alpha(0.4)
            } else {
                p.border_strong
            },
        )
        .shadow(
            12.,
            32.,
            Color::BLACK.alpha(if p.light { 0.1 } else { 0.4 }),
        )
        .role("group")
        .label(format!("Message {}", to.label()))
        .on_press(|s: &mut State| s.mission.bar.input.focused = true)
        .child(glyph(s))
        .child(chip)
        .child(el().grow(1.).min_w(0.).child(field))
}

/// The stage the bar is centred in: what the index and a side panel taking
/// `right` leave of the page. `(its left edge, its width)`.
fn stage(s: &State, right: f32) -> (f32, f32) {
    let left = super::index_room(s);
    (
        left,
        (s.mission.camera.viewport[0] - left - right).max(320.),
    )
}

/// The bar's width in a stage `free` points wide: as wide as it likes on a
/// wide window, the stage less a margin on a narrow one or beside a sheet.
fn stack_width(free: f32) -> f32 {
    BAR_W.min(free - 2. * BAR_MARGIN)
}

/// A decision card's width under a bar `width` wide.
fn card_width(width: f32) -> f32 {
    queue::CARD_W.min(width)
}

/// The room the bar and everything stacked above it take at the bottom of
/// the stage, for the camera: the bar, the decision cards, Nova's proposed
/// start and the toast. `right` is the room a side panel takes.
pub fn room(s: &State, right: f32) -> f32 {
    let width = card_width(stack_width(stage(s, right).1));
    let toast = if s.mission.toast.is_some() {
        TOAST_ROOM
    } else {
        0.
    };
    BAR_H + BAR_LIFT + STACK_CLEAR + queue::room(s, width) + toast
}

/// Everything at the bottom centre, top to bottom: the `@` picker, the
/// toast, what needs the person, the bar. `right` is the room a sheet takes.
pub fn dock(s: &State, right: f32) -> El {
    let p = &s.palette;
    let m = &s.mission;
    let (left, free) = stage(s, right);
    let width = stack_width(free);
    let mut stack = col().w(width).items_center().gap(8.);
    for card in queue::view(s, m.bar.typing(), card_width(width)) {
        stack = stack.child(card);
    }
    if let Some(t) = &m.toast {
        stack = stack.child(toast(s, t));
    }
    let hits = at_matches(s);
    if m.bar.input.focused && !hits.is_empty() {
        stack = stack.child(
            row()
                .key("mc-bar-pick")
                .gap(6.)
                .children(hits.into_iter().map(|(id, name)| {
                    queue::button(
                        s,
                        format!("mc-pick-{id}"),
                        &format!("@{name}"),
                        Weight::Plain,
                    )
                    .on_press(move |s: &mut State| pick(s, &id))
                })),
        );
    }
    stack = stack.child(bar(s, width));
    // The travelling dot rides over the map from the bar's top edge.
    let dot = el()
        .key("mc-travel")
        .pin(None, None, None, Some(BAR_ROOM - 14.))
        .size(6., 6.)
        .radius(3.)
        .fill(p.text)
        .inert()
        .live_offset(m.bar.travel.smooth(TRAVEL).rest_with(rune::Anim::INSTANT))
        .live_opacity(m.bar.travel_alpha.smooth(TRAVEL_FADE));
    col()
        .key("mc-dock")
        .pin(Some(left), None, Some(right), Some(0.))
        .pb(BAR_LIFT)
        .items_center()
        .justify_end()
        .child(dot)
        .child(stack)
}

/// A node's place on screen once the camera rests (for the sheet's origin).
pub fn screen_of(s: &State, id: &NodeId) -> Option<[f32; 2]> {
    let m = &s.mission;
    let pos = m.placed.profiles.iter().find_map(|pp| match id {
        NodeId::Profile(profile_id) => (&pp.profile_id == profile_id).then_some(pp.center),
        other => super::card::position(pp, other),
    })?;
    let _ = HALF;
    Some(m.camera.screen_of(pos))
}
