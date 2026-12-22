//! A thread on a linked computer, read where the person is. This computer
//! holds no chat of it, so its sheet asks that computer for the thread's
//! last turns and shows them as it shows its own; what is written there goes
//! to that computer. The map says when there may be more to read.

use std::collections::HashMap;
use std::rc::Rc;

use zlo_client::ClientError;
use zlo_client::transcript::{Row, Transcript};
use zlo_client::wire::{SubmitAck, TimelinePage};

use super::live;
use crate::state::State;

/// The thread the open sheet shows, as its own computer tells it.
#[derive(Default)]
struct Told {
    thread: String,
    transcript: Transcript,
    rows: Vec<Rc<Row>>,
    /// Reads, numbered as asked, and the newest one taken.
    asked: u64,
    taken: u64,
    failed: bool,
    /// Words on their way to it.
    said: Option<u64>,
}

impl Told {
    fn fold(&mut self) {
        self.rows = self.transcript.rows().into_iter().map(Rc::new).collect();
    }
}

#[derive(Default)]
pub struct Afar {
    told: Option<Told>,
    /// What was written to a thread there and not sent.
    drafts: HashMap<String, String>,
}

/// The open sheet's thread, when it is read from afar.
fn thread(s: &State) -> Option<&str> {
    let open = s.mission.sheet.as_ref()?.thread.as_deref()?;
    (told(s)?.thread == open).then_some(open)
}

fn told(s: &State) -> Option<&Told> {
    s.mission.afar.told.as_ref()
}

/// Its last turns, as far as they are here.
pub(super) fn rows(s: &State) -> &[Rc<Row>] {
    match thread(s) {
        Some(_) => told(s).map_or(&[], |t| &t.rows),
        None => &[],
    }
}

/// Its words are on their way.
pub(super) fn reading(s: &State) -> bool {
    thread(s).is_some() && told(s).is_some_and(|t| t.taken == 0 && !t.failed)
}

/// Its computer has told what there is.
pub(super) fn read_once(s: &State) -> bool {
    thread(s).is_some() && told(s).is_some_and(|t| t.taken > 0)
}

/// Whether words can be sent to it now.
pub(super) fn reachable(s: &State) -> bool {
    thread(s).is_some_and(|id| live::reaches(s, id))
}

/// The sheet opened on `thread_id`, which runs on a linked computer.
pub(super) fn open(s: &mut State, thread_id: &str) {
    s.mission.afar.told = Some(Told {
        thread: thread_id.to_string(),
        ..Told::default()
    });
    read(s);
}

/// Read the open one again: it opened, or its computer's map came anew and
/// it may have said more.
pub(super) fn read(s: &mut State) {
    let Some(id) = thread(s).map(str::to_string) else {
        return;
    };
    let there = live::reaches(s, &id);
    let Some(told) = s.mission.afar.told.as_mut() else {
        return;
    };
    if !there {
        told.failed = told.taken == 0;
        return;
    }
    told.asked += 1;
    let asked = told.asked;
    live::read_thread(s, id, asked);
}

/// Read number `asked` of `thread_id` came back. `true` when the page shows
/// something else now.
pub(super) fn landed(
    s: &mut State,
    thread_id: &str,
    asked: u64,
    result: Result<TimelinePage, ClientError>,
) -> bool {
    let Some(told) = s.mission.afar.told.as_mut() else {
        return false;
    };
    if told.thread != thread_id || asked <= told.taken {
        return false;
    }
    match result {
        Ok(page) => {
            told.taken = asked;
            told.failed = false;
            told.transcript.set_timeline(page);
            told.fold();
        }
        // It holds no conversation there: there is nothing to read.
        Err(e) if e.is_not_found() => told.taken = asked,
        // What was read before stays.
        Err(e) => {
            tracing::debug!(error = %e, "a linked computer's thread was not read");
            told.failed = told.taken == 0;
        }
    }
    true
}

/// Send `words` to it. They stand in the sheet at once.
pub(super) fn say(s: &mut State, words: String) {
    let Some(thread_id) = thread(s).map(str::to_string) else {
        return;
    };
    s.mission.afar.drafts.remove(&thread_id);
    let id = zlo_client::client_action_id();
    if !live::reaches(s, &thread_id) {
        return super::held::keep(s, id, &thread_id, words);
    }
    if let Some(told) = s.mission.afar.told.as_mut() {
        told.said = Some(told.transcript.push_pending_user(&words, &[]));
        told.fold();
    }
    let text = words;
    let request = live::Request::Message {
        id,
        thread_id,
        text,
    };
    live::send(s, request);
}

/// Its computer took the words, or did not: then they stand there no more
/// (the notice offers to send them again).
pub(super) fn sent(s: &mut State, thread_id: &str, ack: Option<&SubmitAck>) {
    let Some(told) = s.mission.afar.told.as_mut() else {
        return;
    };
    if told.thread != thread_id {
        return;
    }
    if let Some(id) = told.said.take() {
        match ack {
            Some(ack) => {
                let steer = ack.steer_id.clone();
                told.transcript.set_pending_steer_id(id, steer);
                told.transcript.ack_pending_user(id);
            }
            None => told.transcript.drop_pending_user(id),
        }
        told.fold();
    }
}

/// What was left written to it last time.
pub(super) fn draft(s: &State) -> Option<String> {
    s.mission.afar.drafts.get(thread(s)?).cloned()
}

/// Keep what is written to it and not sent.
pub(super) fn keep_draft(s: &mut State) {
    let Some(id) = thread(s).map(str::to_string) else {
        return;
    };
    let words = s.mission.reply.text.to_string();
    if words.trim().is_empty() {
        s.mission.afar.drafts.remove(&id);
    } else {
        s.mission.afar.drafts.insert(id, words);
    }
}
