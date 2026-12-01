//! Turns nobody started by hand: an orchestrator schedule's queued prompt
//! going out, a subagent delegated by such a turn, and the engine's own
//! follow-ups (a delegated result, a handoff, auto-continue) of either.
//!
//! The person may be away while these run, so hosts keep anything that would
//! run unasked in their presence (computer use reading their screen, or
//! driving it) away from them: the CLI bridge refuses computer use in such a
//! run, and the in-app capability surface treats it as unattended. Nothing
//! here asks or refuses; it only says which runs these are.
//!
//! The mark is set before the runtime is asked for the turn, so a run's first
//! tool call can never come before it; until the runtime names the run,
//! every run of the thread counts. Kept in memory: after a backend restart a
//! recovered turn counts as attended (see the computer-use README's
//! follow-ups).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use ironclaw_host_api::ids::ThreadId;

use crate::runtime::TurnOrigin;

#[derive(Debug, Clone, PartialEq, Eq)]
enum Mark {
    /// The next turn the engine starts on the thread is unattended (a
    /// subagent an unattended run delegated).
    Inherit,
    /// An unattended turn is being started; its run is not known yet.
    Starting,
    /// This run of the thread was started unattended.
    Run(String),
}

/// Which threads' runs nobody started by hand, shared by the engine with the
/// hosts that consult it ([`crate::engine::Engine::unattended_runs`]).
#[derive(Debug, Default)]
pub struct UnattendedRuns {
    marks: Mutex<HashMap<ThreadId, Mark>>,
}

impl UnattendedRuns {
    fn with<R>(&self, f: impl FnOnce(&mut HashMap<ThreadId, Mark>) -> R) -> R {
        // A poisoned map only follows a panic elsewhere; its marks are intact.
        let mut marks = self
            .marks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        f(&mut marks)
    }

    /// Whether `run` of `thread` was started with nobody present. `None`
    /// (the run is not known) counts any unattended run of the thread.
    pub fn run_unattended(&self, thread: &ThreadId, run: Option<&str>) -> bool {
        self.with(|marks| match marks.get(thread) {
            None | Some(Mark::Inherit) => false,
            Some(Mark::Starting) => true,
            Some(Mark::Run(marked)) => run.is_none_or(|run| run == marked),
        })
    }

    /// The next turn the engine starts on `thread` is unattended.
    pub(crate) fn inherit(&self, thread: &ThreadId) {
        self.with(|marks| marks.insert(thread.clone(), Mark::Inherit));
    }

    /// Before the engine asks a runtime for a turn on `thread`: whether
    /// that turn is unattended — a schedule's, one inherited, or the
    /// engine's own follow-up of an unattended turn — marked until the
    /// returned guard learns its run. Any other turn clears the thread.
    pub(crate) fn begin(self: &Arc<Self>, thread: &ThreadId, origin: TurnOrigin) -> Starting {
        let unattended = self.with(|marks| {
            let unattended = match marks.get(thread) {
                _ if origin == TurnOrigin::Schedule => true,
                Some(Mark::Inherit) => true,
                Some(Mark::Starting | Mark::Run(_)) => origin.is_engine_scaffolding(),
                None => false,
            };
            if unattended {
                marks.insert(thread.clone(), Mark::Starting);
            } else {
                marks.remove(thread);
            }
            unattended
        });
        Starting {
            runs: Arc::clone(self),
            thread: thread.clone(),
            unattended,
            settled: false,
        }
    }
}

/// A turn start in flight. [`Self::started`] binds an unattended mark to the
/// run; dropped without it (the runtime refused, failed, or folded the text
/// into a turn someone else started) the mark is lifted.
#[must_use]
pub(crate) struct Starting {
    runs: Arc<UnattendedRuns>,
    thread: ThreadId,
    unattended: bool,
    settled: bool,
}

impl Starting {
    /// The turn started as `run` (`None`: the runtime did not say, and every
    /// run of the thread keeps counting).
    pub(crate) fn started(mut self, run: Option<&str>) {
        self.settled = true;
        if let (true, Some(run)) = (self.unattended, run) {
            self.runs.with(|marks| {
                marks.insert(self.thread.clone(), Mark::Run(run.to_string()));
            });
        }
    }
}

impl Drop for Starting {
    fn drop(&mut self) {
        if self.unattended && !self.settled {
            self.runs.with(|marks| {
                if marks.get(&self.thread) == Some(&Mark::Starting) {
                    marks.remove(&self.thread);
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn thread(raw: &str) -> ThreadId {
        ThreadId::new(raw).unwrap()
    }

    #[test]
    fn a_schedule_turn_is_unattended_from_before_it_starts_to_its_run() {
        let runs = Arc::new(UnattendedRuns::default());
        let t = thread("scheduled");
        let starting = runs.begin(&t, TurnOrigin::Schedule);
        assert!(runs.run_unattended(&t, None), "before the run is known");
        assert!(runs.run_unattended(&t, Some("any")), "every run counts");
        starting.started(Some("r1"));
        assert!(runs.run_unattended(&t, Some("r1")));
        assert!(!runs.run_unattended(&t, Some("r2")), "another run is not");

        // The engine's own follow-up stays unattended; a person's turn clears.
        runs.begin(&t, TurnOrigin::ResultDelivery)
            .started(Some("r2"));
        assert!(runs.run_unattended(&t, Some("r2")));
        runs.begin(&t, TurnOrigin::UserPrompt).started(Some("r3"));
        assert!(!runs.run_unattended(&t, Some("r3")));
        assert!(!runs.run_unattended(&t, None));
    }

    #[test]
    fn a_refused_start_lifts_the_mark_and_an_inherited_one_is_used_once() {
        let runs = Arc::new(UnattendedRuns::default());
        let t = thread("refused");
        drop(runs.begin(&t, TurnOrigin::Schedule));
        assert!(!runs.run_unattended(&t, None));

        let child = thread("child");
        runs.inherit(&child);
        assert!(!runs.run_unattended(&child, None), "not started yet");
        runs.begin(&child, TurnOrigin::DelegatedBrief)
            .started(Some("c1"));
        assert!(runs.run_unattended(&child, Some("c1")));
        runs.begin(&child, TurnOrigin::AgentSend)
            .started(Some("c2"));
        assert!(!runs.run_unattended(&child, Some("c2")));
    }

    /// Through the engine: a schedule's queued prompt drains as an
    /// unattended run, and the subagent that run delegates is one too; a
    /// person's own queued message is not.
    #[tokio::test]
    async fn a_drained_schedule_turn_and_its_subagent_are_unattended() {
        use crate::model::Author;
        use crate::tests::{delegate_from, harness, scope};

        let h = harness().await;
        let runs = h.engine.unattended_runs();
        let a = thread("unattended-engine-a");
        h.engine.ensure_thread(&a, &scope(), None).await.unwrap();
        h.engine
            .store()
            .queue_add(&a, "[Scheduled: Mail]\n\ncheck mail", Author::Schedule)
            .await
            .unwrap();
        *h.rt.next_run.lock().unwrap() = Some("sched-run".into());
        h.engine.tick().await;
        assert_eq!(h.rt.starts_on(&a).len(), 1, "the schedule's turn started");
        assert!(runs.run_unattended(&a, Some("sched-run")));
        assert!(!runs.run_unattended(&a, Some("other-run")));

        let (_, child) = delegate_from(&h, a.as_str(), "look around").await;
        assert_eq!(h.rt.starts_on(&child).len(), 1, "the subagent started");
        assert!(runs.run_unattended(&child, None));

        let b = thread("unattended-engine-b");
        h.engine.ensure_thread(&b, &scope(), None).await.unwrap();
        h.engine
            .store()
            .queue_add(&b, "my own words", Author::User)
            .await
            .unwrap();
        h.engine.tick().await;
        assert_eq!(h.rt.starts_on(&b).len(), 1);
        assert!(!runs.run_unattended(&b, None));
    }
}
