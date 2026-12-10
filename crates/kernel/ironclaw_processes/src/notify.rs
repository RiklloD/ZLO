//! Lightweight in-process change notifications keyed by [`ProcessId`].
//!
//! Waiters (`ProcessHost::await_result`, `ProcessHost::await_process`, and
//! `ProcessSubscription::next`) hold an `Arc<Notify>` for the process they are
//! watching while the registry holds only a `Weak<Notify>`, so idle memory
//! stays at zero when nobody is waiting.

use std::collections::HashMap;
use std::sync::{Arc, Mutex as StdMutex, Weak};

use ironclaw_host_api::ids::ProcessId;
use tokio::sync::Notify;

const PRUNE_THRESHOLD: usize = 64;

#[derive(Default)]
pub struct ProcessChangeNotifier {
    waiters: StdMutex<HashMap<ProcessId, Weak<Notify>>>,
}

impl ProcessChangeNotifier {
    pub fn new() -> Self {
        Self::default()
    }

    /// Subscribe to local change notifications for `process_id`.
    pub fn subscribe(&self, process_id: ProcessId) -> Arc<Notify> {
        let mut map = self
            .waiters
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(existing) = map.get(&process_id).and_then(Weak::upgrade) {
            return existing;
        }
        if map.len() >= PRUNE_THRESHOLD {
            map.retain(|_, weak| weak.strong_count() > 0);
        }
        let notify = Arc::new(Notify::new());
        map.insert(process_id, Arc::downgrade(&notify));
        notify
    }

    /// Wake all local waiters subscribed to `process_id`.
    pub fn notify(&self, process_id: ProcessId) {
        let target = {
            let mut map = self
                .waiters
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match map.get(&process_id).and_then(Weak::upgrade) {
                Some(notify) => Some(notify),
                None => {
                    map.remove(&process_id);
                    None
                }
            }
        };
        if let Some(notify) = target {
            notify.notify_waiters();
        }
    }

    /// Wake all local waiters for any process in `process_ids`.
    pub fn notify_many(&self, process_ids: impl IntoIterator<Item = ProcessId>) {
        let mut targets = Vec::new();
        {
            let mut map = self
                .waiters
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if map.is_empty() {
                return;
            }
            for process_id in process_ids {
                match map.get(&process_id).and_then(Weak::upgrade) {
                    Some(notify) => targets.push(notify),
                    None => {
                        map.remove(&process_id);
                    }
                }
            }
        }
        for notify in targets {
            notify.notify_waiters();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use ironclaw_host_api::ids::ProcessId;

    use super::ProcessChangeNotifier;

    #[tokio::test]
    async fn notify_wakes_registered_waiter_immediately_and_prunes_on_drop() {
        let notifier = ProcessChangeNotifier::new();
        let pid = ProcessId::new();
        let handle = notifier.subscribe(pid);
        {
            let waiter = handle.notified();
            tokio::pin!(waiter);
            waiter.as_mut().enable();

            notifier.notify(pid);
            tokio::time::timeout(Duration::from_millis(50), waiter)
                .await
                .expect("waiter must wake immediately");
        }

        drop(handle);
        notifier.notify(pid);
        let map = notifier
            .waiters
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        assert!(!map.contains_key(&pid), "dead weak entry should be pruned");
    }
}
