//! What the person says, and to whom (`nova.rs` draws it).
//!
//! - **The address** says where a send goes: Nova at the overview, a
//!   profile after `@` or once its planet is entered, the open task while its
//!   sheet shows.
//! - **A send always returns to the overview.** The sheet closes, the camera
//!   flies back out, and the words fly as a light from Nova to the planet,
//!   where a new moon comes out.

use rune::{Key, KeyEvent, TextEdit, Tx};
use zlo_client::mission::{MissionOrigin, MissionStartRequest};

use super::live::{self, Request};
use crate::state::State;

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
}

impl Default for BarState {
    fn default() -> Self {
        Self {
            input: TextEdit::new(""),
            picked: None,
            dismissed: false,
        }
    }
}

impl BarState {
    /// The field keeps a draft visible after blur until explicitly dismissed.
    pub fn commanding(&self) -> bool {
        self.input.focused || (!self.input.text.is_empty() && !self.dismissed)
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
    s.mission.bar.dismissed = false;
    let input = &mut s.mission.bar.input;
    input.focused = true;
    if !typed.is_empty() {
        input.insert(typed);
    }
}

pub(super) fn dismiss(s: &mut State) {
    let bar = &mut s.mission.bar;
    bar.input.focused = false;
    bar.dismissed = true;
    if bar.input.text.is_empty() {
        bar.picked = None;
    }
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
            super::began(s, &id, &words);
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
    super::overview(s);
    // The words fly to the planet they are for.
    if let Some(profile_id) = target
        && super::ambient(s)
    {
        s.mission.rig.spark(&profile_id);
    }
}
