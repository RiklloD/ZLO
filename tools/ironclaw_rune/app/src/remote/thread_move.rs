//! "Continue on <computer>": a thread sent from the computer it is on to
//! another connected one, and opened there.
//!
//! The app is the carrier (`zlo_client::orchestration::thread_move`), as
//! for configuration sync: it reads the thread from its computer and posts
//! it to the other over the connections it already holds. The target makes
//! one thread per source thread however often it is sent; the source keeps
//! every row and marks the thread moved (the sidebar then hides it; search
//! still finds it). What moves and what does not is the backend's
//! (`ironclaw_orchestrator::thread_moves`): the conversation, title,
//! profile, model and small attachments travel; folders, worktrees, running
//! work and sign-ins stay.
//!
//! The action is offered for connected computers only and is off while the
//! thread works. After the send the thread opens on the target (a warm
//! handover, `peers::focus_thread`).

use zlo_client::ClientError;
use zlo_client::inbox::{InboxRow, InboxStatus};
use zlo_client::orchestration::thread_move::{MoveEnd, Moved, move_thread};

use super::peers;
use crate::state::State;

/// One send in flight.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Sending {
    from: String,
    thread: String,
    to: String,
    run: u64,
}

/// `State::remote.thread_move`.
#[derive(Default)]
pub struct ThreadMoveState {
    sending: Option<Sending>,
    next_run: u64,
    /// The last send that failed: (computer key, thread id, why).
    pub failed: Option<(String, String, String)>,
}

/// A computer a thread can continue on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub key: String,
    pub label: String,
}

/// The connected computers other than `from`, in menu order.
pub fn targets(s: &State, from: &str) -> Vec<Target> {
    peers::usable(s)
        .into_iter()
        .filter(|c| c.ready && c.key != from)
        .map(|c| Target {
            key: c.key,
            label: c.label,
        })
        .collect()
}

/// Why the thread cannot be sent now (it is working), or `None`.
pub fn blocker(row: Option<&InboxRow>) -> Option<&'static str> {
    match row?.status {
        Some(InboxStatus::Working) => Some("Available once this turn ends"),
        Some(InboxStatus::Background) => Some("Available once its subagents finish"),
        _ => None,
    }
}

/// A send of `thread` (on `from`) is in flight.
pub fn sending(s: &State, from: &str, thread: &str) -> bool {
    s.remote
        .thread_move
        .sending
        .as_ref()
        .is_some_and(|x| x.from == from && x.thread == thread)
}

fn label_of(s: &State, key: &str) -> String {
    peers::usable(s)
        .into_iter()
        .find(|c| c.key == key)
        .map_or_else(|| key.to_string(), |c| c.label)
}

/// Send `thread` from the computer `from` to the computer `to`, then open
/// it there. One send at a time.
pub fn send(s: &mut State, from: &str, thread: &str, to: &str) {
    if s.remote.thread_move.sending.is_some() {
        return;
    }
    let connections = super::config_sync::connections(s);
    let backend = |key: &str| {
        connections
            .iter()
            .find(|(k, _, _)| k == key)
            .map(|(_, _, b)| b.clone())
    };
    let (Some(source), Some(target)) = (backend(from), backend(to)) else {
        failed(
            s,
            from,
            thread,
            "That computer is not connected now.".into(),
        );
        return;
    };
    let state = &mut s.remote.thread_move;
    state.next_run += 1;
    let run = state.next_run;
    state.failed = None;
    state.sending = Some(Sending {
        from: from.to_string(),
        thread: thread.to_string(),
        to: to.to_string(),
        run,
    });
    let from_end = MoveEnd {
        environment_id: from.to_string(),
        label: label_of(s, from),
    };
    let to_end = MoveEnd {
        environment_id: to.to_string(),
        label: label_of(s, to),
    };
    let delivery = s.rt.delivery();
    let from_client = source.client().clone();
    let thread = thread.to_string();
    // Only clients travel: no backend is dropped off the UI thread.
    target.spawn(move |to_client| async move {
        let result = move_thread(&from_client, &to_client, &thread, &from_end, &to_end).await;
        delivery.deliver(move |s, tx| {
            let taken = finished(s, run, result);
            if taken {
                // The answer to the person's pick arrives with motion.
                tx.animated();
            }
            taken
        });
    });
}

fn finished(s: &mut State, run: u64, result: Result<Moved, ClientError>) -> bool {
    crate::energy::hit(crate::energy::C::UpdateJob);
    let state = &mut s.remote.thread_move;
    if state.sending.as_ref().is_none_or(|x| x.run != run) {
        return false;
    }
    let Some(sent) = state.sending.take() else {
        return false;
    };
    match result {
        Ok(moved) => {
            crate::workspace::inbox::refresh(s);
            peers::refresh(s);
            peers::focus_thread(s, &sent.to, moved.thread_id);
        }
        Err(error) => {
            tracing::debug!(%error, "thread move failed");
            let why = match error {
                ClientError::Refused { message, .. } => message,
                other => format!("The thread could not be sent: {other}"),
            };
            failed(s, &sent.from, &sent.thread, why);
        }
    }
    true
}

/// Say why a send failed, on the thread's chat when it is open.
fn failed(s: &mut State, from: &str, thread: &str, why: String) {
    if from == s.onboarding.computer.key()
        && let Some(c) = crate::chat::chat_for(s, thread)
    {
        c.error = Some(why.clone());
    }
    s.remote.thread_move.failed = Some((from.to_string(), thread.to_string(), why));
}

#[cfg(test)]
#[path = "thread_move_tests.rs"]
mod tests;
