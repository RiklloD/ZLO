//! Words for a thread on a computer that is away. They wait here, over a
//! restart too, and go out in the order they were written as soon as that
//! computer answers. Each goes under the id it was first sent with: a
//! gateway takes an id once, so words whose reply got lost on the way do not
//! arrive twice. Until they are gone the person can take them back.

use std::hash::{Hash, Hasher};

use rune::{Cursor, El, Tx, col, row, text};
use serde::{Deserialize, Serialize};
use zlo_client::mission::MissionPresentDirective;

use super::live::{self, Request, Who};
use super::optics;
use crate::state::State;

/// One message that waits for its computer.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Held {
    /// The id it goes out under.
    pub id: String,
    /// The computer it is for.
    pub computer: String,
    pub thread: String,
    pub text: String,
}

fn change(s: &mut State, f: impl FnOnce(&mut Vec<Held>)) {
    if s.fixture {
        f(&mut s.prefs.mission_held);
    } else {
        s.update_prefs(|p| f(&mut p.mission_held));
    }
}

/// The computer `thread` is on, by name, when it is away and words for it
/// can wait here.
pub(super) fn waits_for(s: &State, thread: &str) -> Option<String> {
    let key = live::runs_on(s, thread)?;
    (!live::reaches(s, thread))
        .then(|| live::label(s, &key))
        .flatten()
}

/// How many messages wait for `computer`.
pub(super) fn count(s: &State, computer: &str) -> usize {
    let held = &s.prefs.mission_held;
    held.iter().filter(|h| h.computer == computer).count()
}

/// Keep `text` for `thread` until its computer is back. Kept already, it
/// stays where it is in line.
pub(super) fn keep(s: &mut State, id: String, thread: &str, text: String) {
    let Some(computer) = live::runs_on(s, thread) else {
        return;
    };
    if s.prefs.mission_held.iter().any(|h| h.id == id) {
        return;
    }
    let thread = thread.to_string();
    change(s, |held| {
        held.push(Held {
            id,
            computer,
            thread,
            text,
        })
    });
}

/// Words Nova was asked to leave for a project whose computer is away. Every
/// open app hears of them: the same id lets them arrive once.
pub(super) fn leave(s: &mut State, revision: u64, directive: &MissionPresentDirective) {
    let (Some(thread), Some(text)) = (&directive.thread_id, &directive.message) else {
        return;
    };
    let mut hasher = std::hash::DefaultHasher::new();
    (revision, thread, text).hash(&mut hasher);
    let id = format!("nova-{:016x}", hasher.finish());
    keep(s, id, thread, text.clone());
    // It came back in the meantime.
    if live::reaches(s, thread) {
        let who = live::runs_on(s, thread);
        go_out(s, &who);
    }
}

/// `who` answers: the first message that waits for it goes out, and the next
/// one when that arrived.
pub(super) fn go_out(s: &mut State, who: &Who) {
    let Some(computer) = who else {
        return;
    };
    if s.mission.held_going.is_some() {
        return;
    }
    let first = s
        .prefs
        .mission_held
        .iter()
        .find(|h| h.computer == *computer);
    let Some(first) = first.cloned() else {
        return;
    };
    s.mission.held_going = Some(first.id.clone());
    // Settled meanwhile, it is on no map: this says where it is.
    live::remember(s, who, vec![first.thread.clone()]);
    let request = Request::Message {
        id: first.id,
        thread_id: first.thread,
        text: first.text,
    };
    live::send(s, request);
}

/// What became of message `id`: with its computer (`arrived`), refused, or
/// still unanswered (`None`), when it waits on.
pub(super) fn went(s: &mut State, who: &Who, id: &str, arrived: Option<bool>) {
    if s.mission.held_going.as_deref() == Some(id) {
        s.mission.held_going = None;
    }
    if arrived.is_none() || !s.prefs.mission_held.iter().any(|h| h.id == id) {
        return;
    }
    change(s, |held| held.retain(|h| h.id != id));
    go_out(s, who);
}

/// "Take back": the words go back into the field they came from.
fn take_back(s: &mut State, id: &str, tx: &mut Tx) {
    if s.mission.held_going.as_deref() == Some(id) {
        return;
    }
    let Some(held) = s.prefs.mission_held.iter().find(|h| h.id == id).cloned() else {
        return;
    };
    tx.animated();
    change(s, |all| all.retain(|h| h.id != id));
    let field = &mut s.mission.reply;
    let words = match field.text.trim() {
        "" => held.text,
        written => format!("{}\n\n{written}", held.text),
    };
    field.replace_text(words);
    field.focused = true;
}

/// What waits for `thread`'s computer, on its sheet.
pub(super) fn view(s: &State, thread: &str) -> Option<El> {
    let p = &s.palette;
    let mine: Vec<&Held> = s
        .prefs
        .mission_held
        .iter()
        .filter(|h| h.thread == thread)
        .collect();
    let name = live::runs_on(s, thread).and_then(|key| live::label(s, &key));
    let name = name.unwrap_or_else(|| "its computer".into());
    let rows = mine.into_iter().map(|held| {
        let id = held.id.clone();
        let going = s.mission.held_going.as_deref() == Some(id.as_str());
        let line = if going {
            "On its way".to_string()
        } else {
            format!("Goes to {name} as soon as it is back")
        };
        let mut foot = row().w_full().gap(12.).center_y().child(
            text(line)
                .font(optics::small())
                .color(p.text_faint)
                .truncate()
                .grow(1.)
                .min_w(0.),
        );
        if !going {
            foot = foot.child(
                text("Take back")
                    .font(optics::small())
                    .color(p.text)
                    .key(format!("mc-held-back-{id}"))
                    .role("button")
                    .cursor(Cursor::Pointer)
                    .on_press(move |s: &mut State, tx: &mut Tx| take_back(s, &id, tx)),
            );
        }
        col()
            .key(format!("mc-held-{}", held.id))
            .w_full()
            .gap(6.)
            .transition(crate::design::motion::reveal())
            .child(
                text(held.text.clone())
                    .font(optics::reading())
                    .color(p.text)
                    .w_full()
                    .wrap_anywhere()
                    .max_lines(4),
            )
            .child(foot)
    });
    let rows: Vec<El> = rows.collect();
    (!rows.is_empty()).then(|| col().key("mc-held").w_full().gap(16.).children(rows))
}
