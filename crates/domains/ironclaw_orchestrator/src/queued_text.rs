//! A person's queued messages as they go out.
//!
//! A typed message has its `@`-mentions expanded by the host when it is
//! sent; a queued one waits as typed. Where a queued item leaves the queue
//! (drain, Send now, promote, a deferred steer) the engine asks the host's
//! [`QueuedMessageText`] for the text to deliver, so it reaches the runtime
//! as a typed message would.

use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use ironclaw_host_api::ids::ThreadId;

use crate::engine::Engine;
use crate::model::{Author, ThreadRecord};

/// What a person's queued message is delivered as. A typed message has its
/// `@`-mentions expanded when it is sent; a queued one waits as typed, and
/// the host expands it here, as it goes out (drain, Send now, steer). Text
/// that already carries its expansion comes back unchanged.
#[async_trait]
pub trait QueuedMessageText: Send + Sync {
    /// `work_dir` is the thread's own worktree, when it has one.
    async fn delivery_text(
        &self,
        thread: &ThreadRecord,
        work_dir: Option<&Path>,
        text: &str,
    ) -> String;
}

impl Engine {
    /// Expand a person's queued messages as they go out (first call wins).
    pub fn set_queued_message_text(&self, source: Arc<dyn QueuedMessageText>) {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "first call wins by contract; a later wiring is ignored"
        )]
        let _ = self.queued_text.set(source);
    }

    /// The text queued item `text` goes out as: a person's own words pass
    /// through the host's [`QueuedMessageText`], others go as written.
    pub(crate) async fn queued_delivery_text(
        &self,
        thread_id: &ThreadId,
        text: &str,
        author: Author,
    ) -> String {
        let Some(source) = self.queued_text.get().filter(|_| author == Author::User) else {
            return text.to_string();
        };
        match self.store.thread(thread_id).await {
            Ok(Some(thread)) => {
                let work_dir = match self.thread_work_dir(thread_id).await {
                    Ok(dir) => dir,
                    Err(error) => {
                        tracing::debug!(%error, "queued message: worktree unreadable");
                        None
                    }
                };
                source
                    .delivery_text(&thread, work_dir.as_deref(), text)
                    .await
            }
            Ok(None) => text.to_string(),
            Err(error) => {
                tracing::debug!(%error, "queued message sent as written: thread unreadable");
                text.to_string()
            }
        }
    }
}
