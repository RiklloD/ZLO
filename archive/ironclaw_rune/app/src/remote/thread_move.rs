//! "Continue on <computer>": a thread sent from the computer it is on to
//! another connected one, and opened there.
//!
//! The app is the carrier (`zlo_client::orchestration::thread_move`), as
//! for configuration sync: it reads the thread from its computer and posts
//! it to the other over the connections it already holds. The target makes
//! one thread per source thread however often it is sent; the source keeps
//! every row and marks the thread moved (the sidebar then hides it; search
//! still finds it; its composer says where it continues instead of
//! sending, with "Open on <computer>", which follows the thread to its
//! live copy however many trips it took, `live_copy`). A moved thread is
//! not offered "Continue on" again. A failed send is a toast (`workspace::shell::thread_move`). What moves and what does not is the backend's
//! (`ironclaw_orchestrator::thread_moves`): the conversation, title,
//! profile, model, attachments and session files travel, and a repository
//! folder's git state (branch, commit, unpushed changes) is set up there in
//! a worktree when that computer has a checkout of it; running work and
//! sign-ins stay. The carrier (`move_thread`) checks the target's sign-ins
//! first and notes a provider signed out there, and tells the source when a
//! send stops part way so the thread is free there again.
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
    /// The last send that failed, until the person closes its toast or
    /// sends again.
    pub failed: Option<Failure>,
}

/// A send that failed: shown as a toast wherever the person is looking,
/// and under the thread's "Continue on" choices.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    /// The computer the thread is on, and the thread there.
    pub from: String,
    pub thread: String,
    /// The thread's title, when the sidebar knows it.
    pub title: Option<String>,
    /// The computer it was going to, by key and name.
    pub to: String,
    pub to_label: String,
    pub why: String,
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

/// Why the thread cannot be sent now (it is working, waiting on the
/// person, or its subagents are), or `None`. The backend refuses the same
/// threads, and a thread with queued messages, with its own sentence.
pub fn blocker(row: Option<&InboxRow>) -> Option<&'static str> {
    match row?.status {
        Some(InboxStatus::Working) => Some("Available once this turn ends"),
        Some(InboxStatus::NeedsInput) => Some("Available once you answer it"),
        Some(InboxStatus::Background) => Some("Available once its subagents finish"),
        _ => None,
    }
}

/// Why `thread` on the focused computer takes no message: it was sent to
/// another computer and continues there. Its rows stay here to read; its
/// composer is closed and "Open on" that computer opens the live copy
/// ([`open_live`]). The backend refuses the same sends (`thread_moved`).
pub fn moved_away(s: &State, thread: &str) -> Option<String> {
    let to = s.workspace.inbox.row(thread)?.moved_to.as_ref()?;
    Some(continues_on(&to.label))
}

/// The line a moved thread shows in place of its composer and on a send
/// the backend refused.
pub fn continues_on(label: &str) -> String {
    format!("This thread continues on {label}. Open it there, or start a new thread here.")
}

/// Most `moved_to` links "Open on" follows (A→B→A→… stops here).
const MAX_HOPS: usize = 8;

/// The live copy of a moved thread: the computer it is on now and the
/// thread there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveCopy {
    pub key: String,
    pub label: String,
    pub thread: String,
}

/// Where `thread` on `computer` continues: its `moved_to` followed across
/// the connected computers whose sidebars are known, at most [`MAX_HOPS`]
/// links; the furthest copy found when a computer is not known or the
/// links run on. `None` when the thread did not move.
pub fn live_copy(s: &State, computer: &str, thread: &str) -> Option<LiveCopy> {
    let local_env_id = s
        .remote
        .descriptor
        .as_ref()
        .map(|d| d.environment_id.as_str());
    let ui_key = |env_id: &str| {
        if local_env_id == Some(env_id) {
            zlo_client::environments::THIS_MAC.to_string()
        } else {
            env_id.to_string()
        }
    };
    let to = |row: &InboxRow| {
        row.moved_to.as_ref().map(|m| LiveCopy {
            key: ui_key(&m.environment_id),
            label: m.label.clone(),
            thread: m.thread_id.clone(),
        })
    };
    let find = |key: &str, thread: &str| {
        crate::workspace::inbox::merged::find_row(
            s,
            &crate::workspace::inbox::merged::RowId::new(key, thread),
        )
    };
    let mut at = to(find(computer, thread)?)?;
    let mut seen = vec![(computer.to_string(), thread.to_string())];
    for _ in 1..MAX_HOPS {
        // Links that run in a circle (stale rows) stop where they close.
        if seen.contains(&(at.key.clone(), at.thread.clone())) {
            break;
        }
        seen.push((at.key.clone(), at.thread.clone()));
        match find(&at.key, &at.thread).and_then(to) {
            Some(next) => at = next,
            None => break,
        }
    }
    Some(at)
}

/// "Open on <computer>": the live copy of a moved thread, opened there.
pub fn open_live(s: &mut State, computer: &str, thread: &str) {
    if let Some(live) = live_copy(s, computer, thread) {
        peers::focus_thread(s, &live.key, live.thread);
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
    if let Some(busy) = s.remote.thread_move.sending.clone() {
        if !(busy.from == from && busy.thread == thread) {
            failed(
                s,
                from,
                thread,
                to,
                "Another thread is on its way to another computer. Send this one once it lands."
                    .into(),
            );
        }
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
            to,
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
    let canonical_id = |key: &str| -> String {
        if key == zlo_client::environments::THIS_MAC
            && let Some(desc) = s.remote.descriptor.as_ref()
        {
            return desc.environment_id.clone();
        }
        key.to_string()
    };
    let from_end = MoveEnd {
        environment_id: canonical_id(from),
        label: label_of(s, from),
    };
    let to_end = MoveEnd {
        environment_id: canonical_id(to),
        label: label_of(s, to),
    };
    let sync_allowed = !super::config_sync::is_running(s, from)
        && !super::config_sync::is_running(s, to)
        && super::config_sync::enabled(s, from)
        && super::config_sync::enabled(s, to);
    let delivery = s.rt.delivery();
    let from_client = source.client().clone();
    let thread = thread.to_string();
    // Only clients travel: no backend is dropped off the UI thread.
    target.spawn(move |to_client| async move {
        if sync_allowed {
            // Best-effort bounded pre-sync of profiles and skills so a moved
            // thread lands with its real profile and skills even if periodic
            // sync hasn't run yet, without stalling on a slow link.
            use zlo_client::config_sync::{ConfigSyncDomain, SyncMemo, sync_once};
            let excluded: std::collections::BTreeSet<_> = ConfigSyncDomain::ALL
                .iter()
                .copied()
                .filter(|d| !matches!(d, ConfigSyncDomain::Profiles | ConfigSyncDomain::Skills))
                .collect();
            let never_stop = std::sync::atomic::AtomicBool::new(false);
            // silent-ok: older peers, timeouts, or transient sync errors still let the move proceed.
            let _ = tokio::time::timeout(
                std::time::Duration::from_secs(10),
                sync_once(
                    &from_client,
                    &to_client,
                    &excluded,
                    SyncMemo::default(),
                    &never_stop,
                    true,
                ),
            )
            .await;
        }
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
            failed(s, &sent.from, &sent.thread, &sent.to, why);
        }
    }
    true
}

/// Keep why a send failed: the toast (`workspace::shell::thread_move`)
/// shows it wherever the person is, whichever computer and thread it was.
pub(crate) fn failed(s: &mut State, from: &str, thread: &str, to: &str, why: String) {
    let title = crate::workspace::inbox::merged::find_row(
        s,
        &crate::workspace::inbox::merged::RowId::new(from, thread),
    )
    .map(|row| crate::workspace::inbox::title_of(row).to_string());
    s.remote.thread_move.failed = Some(Failure {
        from: from.to_string(),
        thread: thread.to_string(),
        title,
        to: to.to_string(),
        to_label: label_of(s, to),
        why,
    });
}

/// The person closed the failure toast.
pub fn dismiss(s: &mut State) {
    s.remote.thread_move.failed = None;
}

/// "Try again" on the failure toast: the same send.
pub fn retry(s: &mut State) {
    if let Some(f) = s.remote.thread_move.failed.clone() {
        send(s, &f.from, &f.thread, &f.to);
    }
}

#[cfg(test)]
#[path = "thread_move_tests.rs"]
mod tests;
