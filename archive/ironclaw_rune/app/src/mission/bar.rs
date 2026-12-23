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

use super::live::{self, Place, Request};
use super::profile_name;
use crate::state::State;

/// Where a send goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Address {
    Nova,
    Profile {
        id: String,
        name: String,
    },
    Task {
        thread_id: String,
        title: String,
    },
    /// The question Nova holds up, answered in the person's own words.
    Answer {
        source_ref: String,
    },
}

/// Nova, picked outright, among the profiles' ids.
pub const NOVA: &str = "nova";

impl Address {
    pub fn label(&self) -> String {
        match self {
            Self::Nova => "Nova".into(),
            Self::Profile { name, .. } => format!("@{name}"),
            Self::Task { title, .. } => title.clone(),
            Self::Answer { .. } => "your answer".into(),
        }
    }
}

pub struct BarState {
    pub input: TextEdit,
    /// A profile picked with `@` or a number key; `None` follows the camera.
    pub picked: Option<String>,
    /// The person asked who else the words could go to.
    pub choosing: bool,
    /// The linked computer picked for what starts next; `None`: the one in
    /// use.
    pub place: live::Who,
    /// The person asked which other computer it could start on.
    pub placing: bool,
    /// Escape tucks away a non-empty draft until the next explicit edit.
    dismissed: bool,
    /// A draft put aside while a question is answered on the same line.
    aside: Option<String>,
}

impl Default for BarState {
    fn default() -> Self {
        Self {
            input: TextEdit::new(""),
            picked: None,
            choosing: false,
            place: None,
            placing: false,
            dismissed: false,
            aside: None,
        }
    }
}

impl BarState {
    /// The field keeps a draft visible after blur until explicitly dismissed.
    pub fn commanding(&self) -> bool {
        self.input.focused || (!self.input.text.is_empty() && !self.dismissed)
    }
}

/// Who the bar is addressed to right now.
pub fn address(s: &State) -> Address {
    let m = &s.mission;
    if let Some(item) = super::queue::writing(s) {
        return Address::Answer {
            source_ref: item.source_ref.clone(),
        };
    }
    if m.bar.picked.as_deref() == Some(NOVA) {
        return Address::Nova;
    }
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
    if let Some(sheet) = &m.sheet
        && let Some(thread_id) = &sheet.thread
    {
        return Address::Task {
            thread_id: thread_id.clone(),
            title: sheet.title.clone(),
        };
    }
    let profile = m.focus.as_ref();
    match profile.and_then(|id| Some((id.clone(), profile_name(s, id)?))) {
        Some((id, name)) => Address::Profile { id, name },
        None => Address::Nova,
    }
}

/// Nova and the profiles whose name starts with `typed`.
fn named(s: &State, typed: &str) -> Vec<(String, String)> {
    let typed = typed.to_lowercase();
    let profiles = s.mission.store.map.profiles.iter();
    std::iter::once((NOVA.to_string(), "Nova".to_string()))
        .chain(profiles.map(|p| (p.profile_id.clone(), p.display_name.clone())))
        .filter(|(_, name)| {
            name.to_lowercase()
                .replace(' ', "")
                .starts_with(typed.as_str())
        })
        .collect()
}

/// Whom an `@name` being typed could mean, best first.
fn at_matches(s: &State) -> Vec<(String, String)> {
    let Some(typed) = s.mission.bar.input.text.strip_prefix('@') else {
        return Vec::new();
    };
    named(s, typed.split_whitespace().next().unwrap_or(""))
}

/// Whom the words could go to, while the person picks: after `@`, or a
/// press on the name they go to now.
pub(super) fn matches(s: &State) -> Vec<(String, String)> {
    let bar = &s.mission.bar;
    if super::queue::writing(s).is_some() {
        Vec::new()
    } else if bar.choosing {
        named(s, "")
    } else if bar.input.focused {
        at_matches(s)
    } else {
        Vec::new()
    }
}

/// Offer everyone the words could go to (or put the offer away).
pub(super) fn choose(s: &mut State) {
    let bar = &mut s.mission.bar;
    bar.choosing = !bar.choosing;
    bar.placing = false;
    bar.input.focused = true;
}

/// Where what is written would start, when there is a choice.
pub(super) fn place(s: &State) -> Option<Place> {
    let Address::Profile { id, .. } = address(s) else {
        return None;
    };
    let mut all = live::places(s, &id);
    let picked = all.iter().position(|x| x.who == s.mission.bar.place);
    (!all.is_empty()).then(|| all.swap_remove(picked.unwrap_or(0)))
}

/// The computers it could start on, while the person picks one.
pub(super) fn places(s: &State) -> Vec<Place> {
    match address(s) {
        Address::Profile { id, .. } if s.mission.bar.placing => live::places(s, &id),
        _ => Vec::new(),
    }
}

/// Offer the computers it could start on (or put the offer away).
pub(super) fn choose_place(s: &mut State) {
    let bar = &mut s.mission.bar;
    bar.placing = !bar.placing;
    bar.choosing = false;
    bar.input.focused = true;
}

/// It starts on `who`.
pub(super) fn pick_place(s: &mut State, who: live::Who) {
    let bar = &mut s.mission.bar;
    bar.place = who;
    bar.placing = false;
    bar.input.focused = true;
}

/// Put `words` for `profile_id` back on the line, to start on `who`.
pub(super) fn take_up(s: &mut State, profile_id: &str, who: live::Who, words: String) {
    pick(s, profile_id);
    s.mission.bar.place = who;
    let input = &mut s.mission.bar.input;
    let words = match input.text.trim() {
        "" => words,
        written => format!("{words}\n\n{written}"),
    };
    input.replace_text(words);
}

/// Address the bar to a profile or Nova (from `@`, a press on its planet).
pub fn pick(s: &mut State, profile_id: &str) {
    let rest = s.mission.bar.input.text.strip_prefix('@').map(|t| {
        t.split_once(char::is_whitespace)
            .map_or("", |(_, rest)| rest)
            .to_string()
    });
    if let Some(rest) = rest {
        s.mission.bar.input.replace_text(rest);
    }
    let bar = &mut s.mission.bar;
    bar.picked = Some(profile_id.to_string());
    bar.choosing = false;
    bar.dismissed = false;
    bar.input.focused = true;
}

/// The field changed: `@name ` followed by a space picks that profile.
pub(super) fn input_changed(s: &mut State) {
    s.mission.bar.choosing = false;
    s.mission.bar.placing = false;
    let text = s.mission.bar.input.text.clone();
    // An answer goes to its question, whatever it starts with.
    if super::queue::writing(s).is_some() {
        return;
    }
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

/// Make room on the line for an answer: the draft waits until it is given.
pub(super) fn put_aside(s: &mut State) {
    let bar = &mut s.mission.bar;
    if bar.aside.is_none() && !bar.input.text.is_empty() {
        bar.aside = Some(bar.input.text.clone());
        bar.input.replace_text("");
    }
}

/// The line goes away with what is on it, unless an answer is being written
/// there: something else has a line of its own now.
pub(super) fn rest(s: &mut State) {
    if s.mission.queue.writing.is_none() {
        s.mission.bar.input.focused = false;
        s.mission.bar.choosing = false;
        s.mission.bar.dismissed = true;
    }
}

/// The answer was given or given up: the draft is back, tucked away.
fn take_back(s: &mut State) {
    let bar = &mut s.mission.bar;
    let draft = bar.aside.take().unwrap_or_default();
    bar.input.replace_text(draft);
    bar.input.focused = false;
    bar.dismissed = true;
}

/// `source_ref` was answered or withdrawn some other way while an answer to
/// it was being written. What was typed stays as a draft, put away: it has
/// nowhere to go by itself. `true` when there were such words.
pub(super) fn let_go(s: &mut State, source_ref: &str) -> bool {
    if s.mission.queue.writing.as_deref() != Some(source_ref) {
        return false;
    }
    s.mission.queue.writing = None;
    let typed = s.mission.bar.input.text.trim().to_string();
    take_back(s);
    if typed.is_empty() {
        return false;
    }
    let draft = s.mission.bar.input.text.to_string();
    let both = if draft.is_empty() {
        typed
    } else {
        format!("{draft}\n{typed}")
    };
    s.mission.bar.input.replace_text(both);
    true
}

/// Put the answer being written away, and get back the draft it stood in
/// for: the line is wanted for something else.
pub(super) fn put_answer_away(s: &mut State) {
    if s.mission.queue.writing.take().is_some() {
        take_back(s);
    }
}

/// Hand the keys back: the line closes (a draft stays in it), and with it
/// the conversation, or the answer being written.
pub(super) fn dismiss(s: &mut State) {
    super::talk::close(s);
    if s.mission.queue.writing.is_some() {
        put_answer_away(s);
        return;
    }
    let bar = &mut s.mission.bar;
    bar.input.focused = false;
    bar.choosing = false;
    bar.placing = false;
    bar.dismissed = true;
    if bar.input.text.is_empty() {
        bar.picked = None;
        bar.place = None;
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
    // `@name` alone: Enter picks whom it names.
    if super::queue::writing(s).is_none()
        && s.mission.bar.input.text.starts_with('@')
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
    let place = place(s);
    if let Address::Answer { source_ref } = &to {
        super::asking::written(s, source_ref, words, tx);
        take_back(s);
        return;
    }
    s.mission.bar.choosing = false;
    s.mission.bar.placing = false;
    s.mission.bar.input.replace_text("");
    if to == Address::Nova {
        // The line stays open under the conversation, ready for more.
        s.mission.bar.picked = None;
        super::overview(s);
        super::talk::say(s, words, tx);
        focus(s, "");
        return;
    }
    s.mission.bar.input.focused = false;
    s.mission.bar.picked = None;
    s.mission.bar.place = None;
    let target = match &to {
        Address::Nova | Address::Answer { .. } => None,
        Address::Profile { id, .. } => Some(id.clone()),
        Address::Task { thread_id, .. } => s
            .mission
            .store
            .locate(thread_id)
            .map(|(profile, _)| profile.profile_id.clone()),
    };
    match to {
        Address::Nova | Address::Answer { .. } => {}
        Address::Profile { id, name } => {
            let start = MissionStartRequest {
                profile_id: id,
                goal: Some(words.clone()),
                prompt: words,
                origin: MissionOrigin::Person,
                confirmed: true,
                client_action_id: Some(zlo_client::client_action_id()),
            };
            if let Some(Place {
                who: Some(computer),
                label,
                away: true,
            }) = &place
            {
                super::held::keep_start(s, computer.clone(), &start);
                super::say(
                    s,
                    format!("{name} starts on it as soon as {label} is back."),
                    tx,
                );
                super::overview(s);
                return;
            }
            super::began(s, &start.profile_id, &start.prompt);
            let there = place.as_ref().filter(|x| x.who.is_some());
            let there = there.map_or(String::new(), |x| format!(", on {}", x.label));
            super::say(s, format!("{name} is starting on it{there}."), tx);
            let on = place.and_then(|x| x.who);
            live::send(s, Request::Start { on, start });
        }
        Address::Task { thread_id, title } => {
            let id = zlo_client::client_action_id();
            if let Some(name) = super::held::waits_for(s, &thread_id) {
                super::held::keep(s, id, &thread_id, words);
                super::say(s, format!("{title} hears it when {name} is back."), tx);
                return;
            }
            super::say(s, format!("{title} has your words."), tx);
            // Its chat is the sheet's: the message takes the chat's own
            // path (a steer while a turn runs, queued or a new turn if not).
            let open = s.chat.as_ref().is_some_and(|c| c.thread_id == thread_id);
            #[cfg(test)]
            s.mission.live.sent.push(Request::Message {
                id: String::new(),
                thread_id: thread_id.clone(),
                text: words.clone(),
            });
            if open && !s.fixture {
                crate::chat::send_text(s, words, Vec::new(), Vec::new(), None, tx);
            } else if !cfg!(test) {
                live::send(
                    s,
                    Request::Message {
                        id,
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
