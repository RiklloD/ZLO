//! What is meant for a computer that is away: words for a thread there, or a
//! new project to start on it. It waits here, over a restart too, and goes
//! out in the order it was written as soon as that computer answers. Each
//! goes under the id it was first sent with: a gateway takes an id once, so
//! what lost its reply on the way does not happen twice. Until it is gone
//! the person can take it back.

use std::hash::{Hash, Hasher};

use rune::{Cursor, El, Tx, col, row, text};
use serde::{Deserialize, Serialize};
use zlo_client::mission::{MissionOrigin, MissionPresentDirective, MissionStartRequest};

use super::desk::parts;
use super::live::{self, Request, Who};
use super::{bar, optics, pane};
use crate::state::State;

/// One thing that waits for its computer.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Held {
    /// The id it goes out under.
    pub id: String,
    /// The computer it is for.
    pub computer: String,
    /// The thread the words are for; empty for a start.
    #[serde(default)]
    pub thread: String,
    /// The message, or what the new project is told.
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<HeldStart>,
}

/// A new project that waits.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HeldStart {
    pub profile_id: String,
    pub goal: String,
    pub origin: MissionOrigin,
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

/// How many messages, and how many new projects, wait for `computer`.
pub(super) fn count(s: &State, computer: &str) -> (usize, usize) {
    let held = s.prefs.mission_held.iter();
    let here = held.filter(|h| h.computer == computer);
    here.fold((0, 0), |(words, starts), h| match h.start {
        None => (words + 1, starts),
        Some(_) => (words, starts + 1),
    })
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
            start: None,
        })
    });
}

/// Keep `start` until `computer` is back. Kept already, it stays where it is
/// in line.
pub(super) fn keep_start(s: &mut State, computer: String, start: &MissionStartRequest) {
    let id = start.client_action_id.clone();
    let id = id.unwrap_or_else(zlo_client::client_action_id);
    if s.prefs.mission_held.iter().any(|h| h.id == id) {
        return;
    }
    let held = Held {
        id,
        computer,
        thread: String::new(),
        text: start.prompt.clone(),
        start: Some(HeldStart {
            profile_id: start.profile_id.clone(),
            goal: start.goal.clone().unwrap_or_else(|| start.prompt.clone()),
            origin: start.origin,
        }),
    };
    change(s, |all| all.push(held));
}

/// A project Nova was asked to start on a computer that is away.
pub(super) fn leave_start(
    s: &mut State,
    revision: u64,
    directive: &MissionPresentDirective,
    tx: &mut Tx,
) {
    let Some(start) = directive.pending_start.clone() else {
        return;
    };
    let Some(computer) = start.computer else {
        return;
    };
    // The agents reach it over a link of their own; this app does not.
    if live::label(s, &computer).is_none() {
        let what = start.goal.unwrap_or(start.prompt);
        let words = format!("“{what}” could not wait here: this app has no link to that computer.");
        super::notice(s, words, tx);
        return;
    }
    let mut hasher = std::hash::DefaultHasher::new();
    (revision, &start.profile_id, &start.prompt).hash(&mut hasher);
    let request = MissionStartRequest {
        profile_id: start.profile_id,
        prompt: start.prompt,
        goal: start.goal,
        origin: MissionOrigin::Nova,
        confirmed: true,
        client_action_id: Some(format!("nova-{:016x}", hasher.finish())),
    };
    keep_start(s, computer.clone(), &request);
    // It came back in the meantime.
    if live::answers(s, &computer) {
        go_out(s, &Some(computer));
    }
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
    let request = match first.start {
        Some(start) => {
            super::began(s, &start.profile_id, &start.goal);
            Request::Start {
                on: who.clone(),
                start: MissionStartRequest {
                    profile_id: start.profile_id,
                    prompt: first.text,
                    goal: Some(start.goal),
                    origin: start.origin,
                    confirmed: true,
                    client_action_id: Some(first.id),
                },
            }
        }
        None => {
            // Settled meanwhile, it is on no map: this says where it is.
            live::remember(s, who, vec![first.thread.clone()]);
            Request::Message {
                id: first.id,
                thread_id: first.thread,
                text: first.text,
            }
        }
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

/// "Take back": the words go back where they can be changed and sent again.
fn take_back(s: &mut State, id: &str, tx: &mut Tx) {
    if s.mission.held_going.as_deref() == Some(id) {
        return;
    }
    let Some(held) = s.prefs.mission_held.iter().find(|h| h.id == id).cloned() else {
        return;
    };
    tx.animated();
    change(s, |all| all.retain(|h| h.id != id));
    if let Some(start) = held.start {
        bar::take_up(s, &start.profile_id, Some(held.computer), held.text);
        return;
    }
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

/// The new projects that wait for their computer, in Activity.
pub(super) fn starts(s: &State) -> Option<El> {
    let p = &s.palette;
    let rows = s.prefs.mission_held.iter().filter_map(|held| {
        let start = held.start.as_ref()?;
        let id = held.id.clone();
        let going = s.mission.held_going.as_deref() == Some(id.as_str());
        let name = live::label(s, &held.computer);
        let name = name.unwrap_or_else(|| "its computer".into());
        let profile = super::profile_name(s, &start.profile_id);
        let when = if going {
            "Starting now".to_string()
        } else {
            format!("When {name} is back")
        };
        let under = [profile, Some(when)].into_iter().flatten();
        let back = (!going).then(|| {
            text("Take back")
                .font(optics::small())
                .color(p.text_muted)
                .nowrap()
                .key(format!("mc-later-back-{id}"))
                .role("button")
                .cursor(Cursor::Pointer)
                .on_press(move |s: &mut State, tx: &mut Tx| take_back(s, &id, tx))
        });
        Some(
            row()
                .key(format!("mc-later-{}", held.id))
                .w_full()
                .px(parts::HANG)
                .py(7.)
                .gap(parts::GAP)
                .items_start()
                .transition(crate::design::motion::reveal())
                .child(parts::sign(pane::ball(s, &start.profile_id, 14.), 14.))
                .child(
                    col()
                        .grow(1.)
                        .min_w(0.)
                        .gap(1.)
                        .child(
                            row()
                                .w_full()
                                .gap(10.)
                                .child(parts::name(start.goal.clone(), p.text))
                                .children(back),
                        )
                        .child(parts::under(under.map(|x| (x, p.text_muted)).collect())),
                ),
        )
    });
    let rows: Vec<El> = rows.collect();
    (!rows.is_empty()).then(|| {
        col()
            .key("mc-later")
            .w_full()
            .gap(3.)
            .role("group")
            .label("Starts later")
            .child(parts::heading("Starts later", p.text_faint))
            .child(parts::rows(rows))
    })
}
