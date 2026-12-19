//! What the person says to the map, and to whom: the words Nova's deck takes
//! (`nova.rs` draws it; there is no composer bar and no side column).
//!
//! - **The address** says where a send goes: Nova at the overview, a
//!   profile after `@`, a number key or a fly to it, the open task while its
//!   sheet shows.
//! - **A send always returns to the overview.** The sheet closes, the camera
//!   flies back out, and a pulse of light travels from the deck to the
//!   profile, where a planning node appears.

use std::time::Duration;

use rune::{Key, KeyEvent, Live, Spring, TextEdit, Tx};
use zlo_client::mission::{MapTaskState, MissionOrigin, MissionStartRequest};

use super::live::{self, Request};
use crate::state::State;

/// The send's pulse: three lights, each a little behind the last. Sideways
/// they move on one spring and downwards on a slower one, so the path bows.
const TRAVEL_X: [Spring; 3] = [
    Spring::new(0.50, 0.0),
    Spring::new(0.58, 0.0),
    Spring::new(0.66, 0.0),
];
const TRAVEL_Y: [Spring; 3] = [
    Spring::new(0.78, 0.0),
    Spring::new(0.86, 0.0),
    Spring::new(0.94, 0.0),
];
const TRAVEL_FADE: Spring = Spring::new(0.5, 0.0);
const TRAVEL_HOLD: Duration = Duration::from_millis(560);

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
    /// Escape tucks away a non-empty draft until the next explicit edit.
    dismissed: bool,
    /// The travelling pulse's offset from the deck, sideways and downwards
    /// apart, and its opacity.
    travel_x: Live<[f32; 2]>,
    travel_y: Live<[f32; 2]>,
    travel_alpha: Live<f32>,
}

impl Default for BarState {
    fn default() -> Self {
        Self {
            input: TextEdit::new(""),
            picked: None,
            dismissed: false,
            travel_x: Live::new([0., 0.]),
            travel_y: Live::new([0., 0.]),
            travel_alpha: Live::new(0.),
        }
    }
}

impl BarState {
    /// The field keeps a draft visible after blur until explicitly dismissed.
    pub fn commanding(&self) -> bool {
        self.input.focused || (!self.input.text.is_empty() && !self.dismissed)
    }

    /// The three lights of the send's pulse, head first: `dot` is drawn
    /// where the pulse leaves the deck.
    pub fn bind_travel(&self, n: usize, dot: rune::El) -> rune::El {
        let n = n.min(2);
        rune::el()
            .inert()
            .live_offset(
                self.travel_x
                    .smooth(TRAVEL_X[n])
                    .rest_with(rune::Anim::INSTANT),
            )
            .child(
                dot.live_offset(
                    self.travel_y
                        .smooth(TRAVEL_Y[n])
                        .rest_with(rune::Anim::INSTANT),
                )
                .live_opacity(self.travel_alpha.smooth(TRAVEL_FADE)),
            )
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
    // A profile picked with `@` is said outright: it wins over the open
    // sheet. Backspace in the empty field lets it go, back to the sheet.
    if let Some((id, name)) = m
        .bar
        .picked
        .as_ref()
        .and_then(|id| Some((id.clone(), profile_name(s, id)?)))
    {
        return Address::Profile { id, name };
    }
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
    let profile = m.focus.as_ref();
    match profile.and_then(|id| Some((id.clone(), profile_name(s, id)?))) {
        Some((id, name)) => Address::Profile { id, name },
        None => Address::Nova,
    }
}

/// The profiles an `@name` being typed could mean, best first.
pub(super) fn at_matches(s: &State) -> Vec<(String, String)> {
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
pub(super) fn input_changed(s: &mut State) {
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
    let opening = !s.mission.bar.commanding();
    s.mission.bar.dismissed = false;
    let input = &mut s.mission.bar.input;
    input.focused = true;
    if !typed.is_empty() {
        input.insert(typed);
    }
    if opening {
        reframe_editor(s);
    }
}

/// Only a quiet or folded Nova needs extra space to write.
fn reframe_editor(s: &mut State) {
    if super::queue::folded(s)
        || (s.mission.store.map.attention.is_empty() && s.mission.queue.confirm.is_none())
    {
        super::reframe(s);
    }
}

pub(super) fn dismiss(s: &mut State) {
    let bar = &mut s.mission.bar;
    bar.input.focused = false;
    bar.dismissed = true;
    if bar.input.text.is_empty() {
        bar.picked = None;
    }
    reframe_editor(s);
}

/// Keys while the bar has them: `Esc` hands them back to the map.
pub(super) fn on_input_key(s: &mut State, ev: &KeyEvent, _: &mut Tx) -> bool {
    match ev.key {
        Key::Escape => {
            dismiss(s);
            true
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

/// The sent words travel: a pulse of light from the deck to the profile
/// they went to.
fn travel(s: &mut State, profile_id: Option<&str>) {
    if !super::ambient(s) {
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
    let from = super::nova::mouth(s);
    m.bar
        .travel_x
        .pulse([x - from[0], 0.], [0., 0.], TRAVEL_HOLD);
    m.bar
        .travel_y
        .pulse([0., y - from[1]], [0., 0.], TRAVEL_HOLD);
    m.bar.travel_alpha.pulse(1., 0., TRAVEL_HOLD);
}

/// Activity reflected in the fold’s edge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mood {
    Idle,
    Working,
    Waiting,
    Urgent,
}

impl Mood {
    /// Prominence of the coloured edge, 0 to 1.
    pub fn energy(self) -> f32 {
        match self {
            Self::Idle => 0.,
            Self::Working => 0.55,
            Self::Waiting => 0.8,
            Self::Urgent => 1.,
        }
    }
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
