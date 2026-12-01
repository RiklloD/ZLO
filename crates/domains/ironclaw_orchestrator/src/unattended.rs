//! Turns nobody started by hand: an orchestrator schedule's queued prompt
//! going out; whatever a run nobody started asks for — the subagent it
//! delegates, the turn its `t3_thread send` starts (now, by restart, or
//! queued: `QueueItem::unattended`), the message it queues — whether the
//! engine marked that run or its host did (`CallContext::unattended`: a
//! trigger fire, an unbound run); and the engine's own follow-ups (a
//! delegated result, a handoff, auto-continue) of an unattended turn.
//!
//! The person may be away while these run, so hosts keep anything that would
//! run unasked in their presence (computer use reading their screen, or
//! driving it) away from them: the CLI bridge refuses computer use in such a
//! run, and the in-app capability surface treats it as unattended. Nothing
//! here asks or refuses; it only says which runs these are.
//!
//! The mark is set before the runtime is asked for the turn, so a run's first
//! tool call can never come before it; until the runtime names the run,
//! every run of the thread counts. Run marks are kept in memory: after a
//! backend restart a recovered turn counts as attended (see the
//! computer-use README's follow-ups); a queued item's mark is on its row.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use ironclaw_host_api::ids::ThreadId;

use crate::runtime::TurnOrigin;

#[derive(Debug, Clone, PartialEq, Eq)]
enum Mark {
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
            None => false,
            Some(Mark::Starting) => true,
            Some(Mark::Run(marked)) => run.is_none_or(|run| run == marked),
        })
    }

    /// Before the engine asks a runtime for a turn on `thread`: whether
    /// that turn is unattended — a schedule's, one an unattended run asked
    /// for (`sent_unattended`: a subagent it delegated, a message it sent or
    /// queued), or the engine's own follow-up of an unattended turn. An
    /// unattended one is marked until the returned guard learns its run.
    /// Any other turn lifts the thread's mark only once it has started
    /// ([`Starting::started`]): a start the runtime refuses or folds into
    /// the running turn leaves that turn's mark as it was.
    pub(crate) fn begin(
        self: &Arc<Self>,
        thread: &ThreadId,
        origin: TurnOrigin,
        sent_unattended: bool,
    ) -> Starting {
        let (unattended, previous) = self.with(|marks| {
            let unattended = sent_unattended
                || origin == TurnOrigin::Schedule
                || (marks.contains_key(thread) && origin.is_engine_scaffolding());
            let previous = if unattended {
                marks.insert(thread.clone(), Mark::Starting)
            } else {
                None
            };
            (unattended, previous)
        });
        Starting {
            runs: Arc::clone(self),
            thread: thread.clone(),
            unattended,
            previous,
            settled: false,
        }
    }
}

/// A turn start in flight. [`Self::started`] binds an unattended mark to the
/// run, or lifts the thread's mark for an attended one; dropped without it
/// (the runtime refused, failed, or folded the text into a turn already
/// running) the thread's mark is what it was before.
#[must_use]
pub(crate) struct Starting {
    runs: Arc<UnattendedRuns>,
    thread: ThreadId,
    unattended: bool,
    /// The thread's mark before an unattended start replaced it.
    previous: Option<Mark>,
    settled: bool,
}

impl Starting {
    /// The turn started as `run` (`None`: the runtime did not say, and every
    /// run of the thread keeps counting while it is unattended).
    pub(crate) fn started(mut self, run: Option<&str>) {
        self.settled = true;
        self.runs.with(|marks| match (self.unattended, run) {
            (true, Some(run)) => {
                marks.insert(self.thread.clone(), Mark::Run(run.to_string()));
            }
            (true, None) => {}
            (false, _) => {
                marks.remove(&self.thread);
            }
        });
    }
}

impl Drop for Starting {
    fn drop(&mut self) {
        if self.unattended && !self.settled {
            let previous = self.previous.take();
            self.runs.with(|marks| {
                if marks.get(&self.thread) == Some(&Mark::Starting) {
                    match previous {
                        Some(mark) => marks.insert(self.thread.clone(), mark),
                        None => marks.remove(&self.thread),
                    };
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::CallContext;

    fn thread(raw: &str) -> ThreadId {
        ThreadId::new(raw).unwrap()
    }

    #[test]
    fn a_schedule_turn_is_unattended_from_before_it_starts_to_its_run() {
        let runs = Arc::new(UnattendedRuns::default());
        let t = thread("scheduled");
        let starting = runs.begin(&t, TurnOrigin::Schedule, false);
        assert!(runs.run_unattended(&t, None), "before the run is known");
        assert!(runs.run_unattended(&t, Some("any")), "every run counts");
        starting.started(Some("r1"));
        assert!(runs.run_unattended(&t, Some("r1")));
        assert!(!runs.run_unattended(&t, Some("r2")), "another run is not");

        // The engine's own follow-up stays unattended; a person's turn clears.
        runs.begin(&t, TurnOrigin::ResultDelivery, false)
            .started(Some("r2"));
        assert!(runs.run_unattended(&t, Some("r2")));
        runs.begin(&t, TurnOrigin::UserPrompt, false)
            .started(Some("r3"));
        assert!(!runs.run_unattended(&t, Some("r3")));
        assert!(!runs.run_unattended(&t, None));
    }

    #[test]
    fn a_refused_start_lifts_the_mark_and_a_sent_one_marks_only_its_turn() {
        let runs = Arc::new(UnattendedRuns::default());
        let t = thread("refused");
        drop(runs.begin(&t, TurnOrigin::Schedule, false));
        assert!(!runs.run_unattended(&t, None));

        // A subagent (or a message) an unattended run started.
        let child = thread("child");
        runs.begin(&child, TurnOrigin::DelegatedBrief, true)
            .started(Some("c1"));
        assert!(runs.run_unattended(&child, Some("c1")));
        runs.begin(&child, TurnOrigin::AgentSend, false)
            .started(Some("c2"));
        assert!(!runs.run_unattended(&child, Some("c2")));
    }

    /// A start the runtime answers Busy, or folds into the running turn,
    /// never costs the running unattended turn its mark: neither a
    /// person's (attended) start nor another unattended one.
    #[test]
    fn a_busy_or_steered_start_keeps_the_running_turns_mark() {
        let runs = Arc::new(UnattendedRuns::default());
        let t = thread("busy");
        runs.begin(&t, TurnOrigin::Schedule, false)
            .started(Some("sched"));

        let attended = runs.begin(&t, TurnOrigin::UserPrompt, false);
        assert!(
            runs.run_unattended(&t, Some("sched")),
            "marked while the person's start is in flight"
        );
        drop(attended); // Busy, or steered into the schedule's run
        assert!(runs.run_unattended(&t, Some("sched")));

        drop(runs.begin(&t, TurnOrigin::AgentSend, true));
        assert!(runs.run_unattended(&t, Some("sched")));
        assert!(!runs.run_unattended(&t, Some("other")));

        // Once the person's turn starts, the thread is theirs.
        runs.begin(&t, TurnOrigin::UserPrompt, false)
            .started(Some("mine"));
        assert!(!runs.run_unattended(&t, None));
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

        // A trigger fire on the in-app loop: marked by its host only
        // (`CallContext::unattended`); its subagent is marked by the engine,
        // which is what the CLI bridge reads for a Claude or Codex child.
        let fire = thread("unattended-engine-fire");
        h.engine.ensure_thread(&fire, &scope(), None).await.unwrap();
        let fire_ctx = CallContext {
            unattended: true,
            run_id: Some("fire-run".into()),
            ..crate::tests::ctx("unattended-engine-fire")
        };
        let task = h
            .engine
            .delegate(
                &fire_ctx,
                serde_json::from_value(serde_json::json!({"task": "look around"})).unwrap(),
            )
            .await
            .unwrap();
        let fire_child = ThreadId::new(task["childThreadId"].as_str().unwrap()).unwrap();
        assert!(runs.run_unattended(&fire_child, None));
        let (_, attended_child) = delegate_from(&h, "unattended-engine-person", "look").await;
        assert!(!runs.run_unattended(&attended_child, None));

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

    /// A run the host marked (a trigger fire: `CallContext::unattended`)
    /// or the engine marked (a schedule's turn) sends into another thread:
    /// the turn that starts there is unattended, started now or drained
    /// later from the queue (the mark is stored on the queue row and read
    /// back by a fresh engine); a person's run sending the same way starts
    /// an attended one.
    #[tokio::test]
    async fn sends_and_queued_messages_of_an_unattended_run_start_unattended_turns() {
        use crate::model::{Author, SendMode};
        use crate::tests::{ctx, harness, open_engine, scope};

        let h = harness().await;
        let runs = h.engine.unattended_runs();
        let ensure = |raw: &'static str| {
            let engine = std::sync::Arc::clone(&h.engine);
            async move {
                let t = thread(raw);
                engine.ensure_thread(&t, &scope(), None).await.unwrap();
                t
            }
        };
        let fire = ctx("send-fire");
        let fire = CallContext {
            unattended: true,
            ..fire
        };
        let person = ctx("send-person");
        ensure("send-fire").await;
        ensure("send-person").await;

        // Sent now.
        let to_fire = ensure("send-target-fire").await;
        *h.rt.next_run.lock().unwrap() = Some("sent-run".into());
        let sent = h
            .engine
            .send(&fire, &to_fire, "look at Mail", SendMode::Auto)
            .await
            .unwrap();
        assert_eq!(sent["delivery"], "started", "{sent}");
        assert!(runs.run_unattended(&to_fire, Some("sent-run")));
        let to_person = ensure("send-target-person").await;
        h.engine
            .send(&person, &to_person, "look", SendMode::Auto)
            .await
            .unwrap();
        assert_eq!(h.rt.starts_on(&to_person).len(), 1);
        assert!(!runs.run_unattended(&to_person, None));

        // Queued (a queue send and `t3_queue add`), drained on the tick.
        let queued = ensure("send-target-queued").await;
        h.engine
            .send(&fire, &queued, "queued look", SendMode::Queue)
            .await
            .unwrap();
        let added = ensure("send-target-added").await;
        let out = h
            .engine
            .call_tool(
                "t3_queue",
                &fire,
                &serde_json::json!({"action": "add", "thread": added.as_str(), "text": "added look"}),
            )
            .await;
        assert_eq!(out["ok"], true, "{out}");
        let mine = ensure("send-target-mine").await;
        h.engine
            .queue_add(&mine, "my own words", Author::User)
            .await
            .unwrap();
        let reopened = open_engine(&h.db).await;
        for (t, marked) in [(&queued, true), (&added, true), (&mine, false)] {
            let items = reopened.store().queue(t, false).await.unwrap();
            assert_eq!(items.len(), 1);
            assert_eq!(items[0].unattended, marked, "stored mark of {t}");
        }
        h.engine.tick().await;
        for (t, marked) in [(&queued, true), (&added, true), (&mine, false)] {
            assert_eq!(h.rt.starts_on(t).len(), 1, "{t} drained");
            assert_eq!(runs.run_unattended(t, None), marked, "drained turn of {t}");
        }

        // A schedule's run the engine marked sends without the host's mark.
        let home = ensure("send-schedule-home").await;
        h.engine
            .store()
            .queue_add(&home, "[Scheduled: Mail]\n\nsend it on", Author::Schedule)
            .await
            .unwrap();
        *h.rt.next_run.lock().unwrap() = Some("sched-send".into());
        h.engine.tick().await;
        let scheduled = CallContext {
            run_id: Some("sched-send".into()),
            ..ctx("send-schedule-home")
        };
        let from_schedule = ensure("send-target-schedule").await;
        h.engine
            .send(&scheduled, &from_schedule, "look", SendMode::Auto)
            .await
            .unwrap();
        assert!(runs.run_unattended(&from_schedule, None));
    }

    /// An unattended run's restart of another thread's turn: the restarted
    /// turn (the runtime starts it from the steer) is marked; a refused
    /// restart leaves the thread's mark alone.
    #[tokio::test]
    async fn an_unattended_restart_marks_the_restarted_turn() {
        use crate::model::SendMode;
        use crate::runtime::SteerOutcome;
        use crate::tests::{ctx, harness, scope};

        let h = harness().await;
        let runs = h.engine.unattended_runs();
        let t = thread("restart-target");
        h.engine.ensure_thread(&t, &scope(), None).await.unwrap();
        h.engine
            .ensure_thread(&thread("restart-fire"), &scope(), None)
            .await
            .unwrap();
        h.engine
            .store()
            .set_turn_running(&t, Some("r0"), crate::model::now_ms())
            .await
            .unwrap();
        let fire = CallContext {
            unattended: true,
            ..ctx("restart-fire")
        };
        h.rt.script_steers(&[SteerOutcome::Rejected]);
        h.engine
            .send(&fire, &t, "again", SendMode::Restart)
            .await
            .unwrap();
        assert!(!runs.run_unattended(&t, None), "nothing restarted");
        h.rt.script_steers(&[SteerOutcome::Restarted]);
        h.engine
            .send(&fire, &t, "again", SendMode::Restart)
            .await
            .unwrap();
        assert!(runs.run_unattended(&t, None));
    }
}
