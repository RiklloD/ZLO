//! When a steer counts as read. agy answers a steer's `session/prompt` at
//! the end of its reply (1.6 only once the background work is done too), so
//! the answer alone would show a steer as waiting long after the model acted
//! on it. The session log shows it sooner: agy logs the steer as user input
//! when it takes it, and the next finished model step has read it (t3code
//! a73e5fe6e7, 7ac23fa7e6).

use std::sync::{Arc, Mutex, Weak};

use ironclaw_host_api::ids::ThreadId;
use ironclaw_orchestrator::model::now_ms;
use ironclaw_orchestrator::runtime::{SteerId, SteerReadState, TurnEventSink};

use super::PromptFuture;
use super::outcome::SessionLog;
use super::steer::Reply;
use crate::rpc::RpcError;

/// Who hears that a person's steer was read.
#[derive(Clone)]
pub(super) struct ReadReport {
    pub(super) sink: Weak<dyn TurnEventSink>,
    pub(super) thread_id: ThreadId,
    pub(super) run_id: String,
    pub(super) steer_id: String,
}

impl ReadReport {
    async fn send(self) {
        if let Some(sink) = self.sink.upgrade()
            && let Ok(steer_id) = SteerId::new(self.steer_id)
        {
            sink.steer_updated(
                &self.thread_id,
                &self.run_id,
                &steer_id,
                SteerReadState::Read,
                now_ms(),
            )
            .await;
        }
    }
}

/// Note what is known of a steer; `true` when this is the first proof that
/// it was read. What was read stays read, whatever its prompt answers later.
fn note(reply: &Mutex<Reply>, now: Reply) -> bool {
    let mut state = reply
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if *state == Reply::Answered {
        return false;
    }
    *state = now;
    now == Reply::Answered
}

/// A steer's prompt that notes its answer in the ledger: answered, refused
/// (an error answer), or gone (the connection ended first). The first proof
/// that a person's steer was read is reported at once.
pub(super) fn noted(
    pending: PromptFuture,
    reply: Option<Arc<Mutex<Reply>>>,
    report: Option<ReadReport>,
) -> PromptFuture {
    Box::pin(async move {
        let answer = pending.await;
        let now = match &answer {
            Ok(_) => Reply::Answered,
            Err(RpcError::Remote { .. }) => Reply::Refused,
            Err(_) => Reply::Gone,
        };
        if reply.is_some_and(|reply| note(&reply, now))
            && let Some(report) = report
        {
            report.send().await;
        }
        answer
    })
}

/// The steers of a turn whose reading is still to be seen in the log.
#[derive(Default)]
pub(super) struct Unread(Vec<(String, Arc<Mutex<Reply>>, Option<ReadReport>)>);

impl Unread {
    pub(super) fn sent(
        &mut self,
        text: &str,
        reply: Option<Arc<Mutex<Reply>>>,
        report: Option<ReadReport>,
    ) {
        self.0
            .extend(reply.map(|reply| (text.to_string(), reply, report)));
    }

    /// A model step ended: report every steer the log shows it had read.
    pub(super) async fn look(&mut self, log: Option<&mut SessionLog>) {
        let Some(log) = log else {
            return;
        };
        let mut waiting = Vec::new();
        for (text, reply, report) in std::mem::take(&mut self.0) {
            if !log.was_read(&text).await {
                waiting.push((text, reply, report));
            } else if note(&reply, Reply::Answered)
                && let Some(report) = report
            {
                report.send().await;
            }
        }
        self.0 = waiting;
    }
}
