//! The reasoning effort each thread's running turn was started at. A turn the
//! person redirects starts over with their words alone, and goes on at the
//! same one.

use std::collections::HashMap;
use std::sync::Mutex;

use ironclaw_host_api::ids::ThreadId;

#[derive(Default)]
pub(crate) struct LastEfforts(Mutex<HashMap<ThreadId, String>>);

impl LastEfforts {
    pub(crate) fn keep(&self, thread: &ThreadId, effort: Option<&str>) {
        if let Ok(mut all) = self.0.lock() {
            match effort {
                Some(effort) => all.insert(thread.clone(), effort.to_string()),
                None => all.remove(thread),
            };
        }
    }

    pub(crate) fn of(&self, thread: &ThreadId) -> Option<String> {
        let all = self.0.lock().ok()?; // silent-ok: a poisoned map only follows a panic elsewhere
        all.get(thread).cloned()
    }
}
