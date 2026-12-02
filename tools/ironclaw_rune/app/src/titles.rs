//! Thread titles for every surface that names a conversation: notifications,
//! system alerts, Memory > threads. The sidebar inbox supplies them, automation
//! runs included; a thread it does not list (older than its page) is fetched
//! once, on demand.

use std::collections::{HashMap, HashSet, VecDeque};

use rune::Tx;
use zlo_client::inbox::InboxRow;

use crate::jobs;
use crate::state::State;

/// Titles kept at most: past this the oldest learnt go first (the inbox's
/// own rows are learnt again with each read; others are fetched again).
const KNOWN_MAX: usize = 4096;

#[derive(Default)]
pub struct Titles {
    known: HashMap<String, String>,
    /// `known`'s keys, oldest first, for the bound.
    order: VecDeque<String>,
    pending: HashSet<String>,
}

impl Titles {
    /// Record a title known some other way (fixtures, a thread just created).
    pub fn remember(&mut self, thread_id: impl Into<String>, title: impl Into<String>) {
        self.learn(thread_id.into(), title.into());
    }

    fn learn(&mut self, thread_id: String, title: String) {
        match self.known.get_mut(&thread_id) {
            Some(known) => *known = title,
            None => {
                self.order.push_back(thread_id.clone());
                self.known.insert(thread_id, title);
            }
        }
        while self.order.len() > KNOWN_MAX {
            if let Some(old) = self.order.pop_front() {
                self.known.remove(&old);
            }
        }
    }
}

pub fn get(s: &State, thread_id: &str) -> Option<String> {
    s.workspace.titles.known.get(thread_id).cloned()
}

/// Record the titles the inbox just returned.
pub fn set_rows(s: &mut State, rows: &[InboxRow]) {
    let titles = &mut s.workspace.titles;
    for row in rows {
        titles.learn(
            row.thread_id.clone(),
            crate::workspace::row_title(row).to_string(),
        );
    }
}

/// Fetch titles that are not known yet; the view re-runs when they land.
pub fn ensure(s: &mut State, thread_ids: impl IntoIterator<Item = String>) {
    for id in thread_ids {
        let titles = &mut s.workspace.titles;
        if !titles.known.contains_key(&id) && titles.pending.insert(id.clone()) {
            fetch(s, id, |_, _, _| {});
        }
    }
}

/// The title for one thread, fetched (and remembered) when not known yet,
/// handed to `done` on the UI thread. Falls back to "Conversation".
pub fn resolve(
    s: &mut State,
    thread_id: String,
    done: impl FnOnce(&mut State, String, &mut Tx) + Send + 'static,
) {
    if let Some(title) = get(s, &thread_id) {
        let handle = s.rt.handle.clone();
        handle.update(move |s, tx| done(s, title, tx));
        return;
    }
    s.workspace.titles.pending.insert(thread_id.clone());
    fetch(s, thread_id, done);
}

fn fetch(
    s: &State,
    thread_id: String,
    done: impl FnOnce(&mut State, String, &mut Tx) + Send + 'static,
) {
    let id = thread_id.clone();
    jobs::run(
        s,
        "titles",
        move |c| async move { c.thread_label(&id).await },
        move |s, label, tx| {
            let titles = &mut s.workspace.titles;
            titles.pending.remove(&thread_id);
            let title = match label {
                Ok(label) => {
                    titles.learn(thread_id, label.clone());
                    label
                }
                // silent-ok: the generic label stands in; the next view retries.
                Err(e) => {
                    tracing::debug!(thread = %thread_id, error = %e, "thread title fetch failed");
                    "Conversation".to_string()
                }
            };
            done(s, title, tx);
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles_are_bounded_oldest_first() {
        let mut t = Titles::default();
        for i in 0..KNOWN_MAX + 10 {
            t.remember(format!("t{i}"), "x");
        }
        assert_eq!(t.known.len(), KNOWN_MAX);
        assert!(!t.known.contains_key("t0"), "the oldest went first");
        assert!(t.known.contains_key(&format!("t{}", KNOWN_MAX + 9)));
        // Learning a known title again updates it in place.
        t.remember(format!("t{}", KNOWN_MAX + 9), "y");
        assert_eq!(t.known.len(), KNOWN_MAX);
        assert_eq!(t.order.len(), KNOWN_MAX);
    }
}
