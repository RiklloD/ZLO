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
//! The mark is set before the runtime is asked for the turn (a start, or a
//! steer that may become one), so a run's first tool call can never come
//! before it; until the runtime names the run (at once, or later from its
//! own task: [`UnattendedRuns::bind_starting`]), every run of the thread
//! counts. A run's mark stops counting when it ends
//! ([`UnattendedRuns::finished`]). Run marks are kept in memory: after a
//! backend restart a recovered turn counts as attended (see the
//! computer-use README's follow-ups); a queued item's mark is on its row.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use ironclaw_host_api::ids::ThreadId;

use crate::runtime::TurnOrigin;

/// The computer-use reads a schedule's turn declared
/// (`crate::schedule_reads`); empty for every other unattended turn.
pub type DeclaredReads = Arc<[String]>;

#[derive(Debug, Clone, PartialEq, Eq)]
enum Mark {
    /// An unattended turn is being started; its run is not known yet. A
    /// restart names the run it cancels, which the new turn never is.
    Starting {
        superseded: Option<String>,
        declared: DeclaredReads,
    },
    /// This run of the thread was started unattended.
    Run(String, DeclaredReads),
    /// The thread's last unattended run ended: no run counts any more, but
    /// the engine's own follow-ups of it (a delegated result, a handoff,
    /// auto-continue) still start unattended.
    Ended(String),
}

impl Mark {
    fn is_starting(&self) -> bool {
        matches!(self, Mark::Starting { .. })
    }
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
            None | Some(Mark::Ended(_)) => false,
            Some(Mark::Starting { .. }) => true,
            Some(Mark::Run(marked, _)) => run.is_none_or(|run| run == marked),
        })
    }

    /// The computer-use reads `run` of `thread` may use with nobody present:
    /// what its schedule declared, when it is that schedule's unattended
    /// turn; empty for any other run. Matched like [`Self::run_unattended`].
    pub fn declared_reads(&self, thread: &ThreadId, run: Option<&str>) -> DeclaredReads {
        self.with(|marks| match marks.get(thread) {
            Some(Mark::Starting { declared, .. }) => Arc::clone(declared),
            Some(Mark::Run(marked, declared)) if run.is_none_or(|run| run == marked) => {
                Arc::clone(declared)
            }
            _ => Arc::from([]),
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
        self.begin_declared(thread, origin, sent_unattended, Arc::from([]))
    }

    /// [`Self::begin`] for a schedule's turn carrying the reads its
    /// schedule declared (kept only when the turn is unattended).
    pub(crate) fn begin_declared(
        self: &Arc<Self>,
        thread: &ThreadId,
        origin: TurnOrigin,
        sent_unattended: bool,
        declared: DeclaredReads,
    ) -> Starting {
        let (unattended, previous) = self.with(|marks| {
            let unattended = sent_unattended
                || origin == TurnOrigin::Schedule
                || (marks.contains_key(thread) && origin.is_engine_scaffolding());
            let previous = if unattended {
                marks.insert(
                    thread.clone(),
                    Mark::Starting {
                        superseded: None,
                        declared: Arc::clone(&declared),
                    },
                )
            } else {
                None
            };
            (unattended, previous)
        });
        Starting {
            runs: Arc::clone(self),
            thread: thread.clone(),
            unattended,
            declared,
            previous,
            settled: false,
        }
    }

    /// The runtime reported `run` of `thread` started: an unattended start
    /// still waiting for its run (a restart, or a runtime that names runs
    /// only from its own task) is bound to it, unless `run` is the turn
    /// that restart cancelled.
    pub(crate) fn bind_starting(&self, thread: &ThreadId, run: &str) {
        self.with(|marks| {
            if let Some(Mark::Starting {
                superseded,
                declared,
            }) = marks.get(thread)
                && superseded.as_deref() != Some(run)
            {
                let declared = Arc::clone(declared);
                marks.insert(thread.clone(), Mark::Run(run.to_string(), declared));
            }
        });
    }

    /// `run` of `thread` ended: its mark no longer counts for any run (an
    /// unattended start already waiting for a newer run keeps its mark).
    pub(crate) fn finished(&self, thread: &ThreadId, run: Option<&str>) {
        let Some(run) = run else { return };
        self.with(|marks| {
            if matches!(marks.get(thread), Some(Mark::Run(marked, _)) if marked == run) {
                marks.insert(thread.clone(), Mark::Ended(run.to_string()));
            }
        });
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
    declared: DeclaredReads,
    /// The thread's mark before an unattended start replaced it.
    previous: Option<Mark>,
    settled: bool,
}

impl Starting {
    /// The turn started as `run` (`None`: the runtime did not say, and every
    /// run of the thread keeps counting while it is unattended, until the
    /// runtime reports it: [`UnattendedRuns::bind_starting`]).
    pub(crate) fn started(mut self, run: Option<&str>) {
        self.settled = true;
        self.runs.with(|marks| match (self.unattended, run) {
            (true, Some(run)) => {
                let declared = Arc::clone(&self.declared);
                marks.insert(self.thread.clone(), Mark::Run(run.to_string(), declared));
            }
            (true, None) => {}
            (false, _) => {
                marks.remove(&self.thread);
            }
        });
    }

    /// This start is a steer into the running turn `run`: should it
    /// restart that turn, `run` is the one turn the new mark never binds to.
    pub(crate) fn superseding(self, run: Option<&str>) -> Self {
        if self.unattended {
            self.runs.with(|marks| {
                if marks.get(&self.thread).is_some_and(Mark::is_starting) {
                    marks.insert(
                        self.thread.clone(),
                        Mark::Starting {
                            superseded: run.map(str::to_string),
                            declared: Arc::clone(&self.declared),
                        },
                    );
                }
            });
        }
        self
    }

    /// The steer restarted the running turn (or became a new turn after it
    /// ended). The new run is reported later, from the runtime's own task,
    /// so an unattended one stays marked for every run of the thread until
    /// [`UnattendedRuns::bind_starting`] names it. An attended one leaves
    /// the marks as they were: the cancelled run's mark ends with it, and a
    /// pending unattended start keeps counting (that can only cost the new
    /// turn computer use, never leak it).
    pub(crate) fn restarted(mut self) {
        self.settled = true;
    }
}

impl Drop for Starting {
    fn drop(&mut self) {
        if self.unattended && !self.settled {
            let previous = self.previous.take();
            self.runs.with(|marks| {
                if marks.get(&self.thread).is_some_and(Mark::is_starting) {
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

    /// A thread running `run`, marked unattended as a schedule's turn.
    async fn running_unattended(h: &crate::tests::Harness, raw: &str, run: &str) -> ThreadId {
        use crate::tests::scope;
        let t = thread(raw);
        h.engine.ensure_thread(&t, &scope(), None).await.unwrap();
        h.engine
            .store()
            .set_turn_running(&t, Some(run), crate::model::now_ms())
            .await
            .unwrap();
        h.engine
            .unattended_runs()
            .begin(&t, TurnOrigin::Schedule, false)
            .started(Some(run));
        t
    }

    fn fire_ctx() -> CallContext {
        CallContext {
            unattended: true,
            ..crate::tests::ctx("restart-fire")
        }
    }

    /// An unattended run's restart of another thread's turn: the runtime
    /// names the restarted run later, from its own task, so the cancelled
    /// run's id (still the thread's active run when the restart returns) is
    /// never what gets marked. Until the report every run of the thread
    /// counts; after it only the new one. A refused restart leaves the
    /// thread's mark alone.
    #[tokio::test]
    async fn an_unattended_restart_marks_the_restarted_turn() {
        use crate::model::SendMode;
        use crate::runtime::{SteerOutcome, TurnEventSink as _};
        use crate::tests::{harness, scope};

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
        h.rt.script_steers(&[SteerOutcome::Rejected]);
        h.engine
            .send(&fire_ctx(), &t, "again", SendMode::Restart)
            .await
            .unwrap();
        assert!(!runs.run_unattended(&t, None), "nothing restarted");

        h.rt.script_steers(&[SteerOutcome::Restarted]);
        h.engine
            .send(&fire_ctx(), &t, "again", SendMode::Restart)
            .await
            .unwrap();
        assert!(
            runs.run_unattended(&t, Some("r1")),
            "every run counts until the runtime names the new one"
        );
        // A late report of the cancelled run never takes the mark.
        h.engine
            .turn_started(&t, Some("r0".into()), crate::model::now_ms())
            .await;
        h.engine
            .turn_started(&t, Some("r1".into()), crate::model::now_ms())
            .await;
        assert!(runs.run_unattended(&t, Some("r1")));
        assert!(!runs.run_unattended(&t, Some("r0")), "the cancelled run");
    }

    /// A plain steer the runtime turns into a new turn (the running one
    /// ended mid-steer) is a start like any other: one an unattended run
    /// sent, and automatic input into an unattended run, mark the new run;
    /// a steer that joins the running turn leaves its mark as it was.
    #[tokio::test]
    async fn steers_that_become_new_turns_are_marked() {
        use crate::model::SendMode;
        use crate::runtime::{SteerOutcome, TurnEventSink as _};
        use crate::tests::{FakeRuntime, harness_with, scope};

        let h = harness_with(FakeRuntime {
            gentle: true,
            ..FakeRuntime::default()
        })
        .await;
        let runs = h.engine.unattended_runs();
        h.engine
            .ensure_thread(&thread("restart-fire"), &scope(), None)
            .await
            .unwrap();

        let t = running_unattended(&h, "steer-target", "s0").await;
        h.engine
            .send(&fire_ctx(), &t, "joins", SendMode::Auto)
            .await
            .unwrap();
        assert_eq!(h.rt.steered_on(&t), vec!["joins"]);
        assert!(runs.run_unattended(&t, Some("s0")), "steered: as it was");
        assert!(!runs.run_unattended(&t, Some("other")));

        h.rt.script_steers(&[SteerOutcome::Restarted]);
        let sent = h
            .engine
            .send(&fire_ctx(), &t, "becomes a turn", SendMode::Auto)
            .await
            .unwrap();
        assert_eq!(sent["delivery"], "restarted", "{sent}");
        h.engine
            .turn_started(&t, Some("s1".into()), crate::model::now_ms())
            .await;
        assert!(runs.run_unattended(&t, Some("s1")), "the new run");
        assert!(!runs.run_unattended(&t, Some("s0")));

        // A delegated result steered into an unattended parent.
        let parent = running_unattended(&h, "steer-parent", "p0").await;
        h.rt.script_steers(&[SteerOutcome::Restarted]);
        h.engine
            .steer_automatic(&parent, "the child's result")
            .await
            .unwrap();
        h.engine
            .turn_started(&parent, Some("p1".into()), crate::model::now_ms())
            .await;
        assert!(runs.run_unattended(&parent, Some("p1")));
        assert!(!runs.run_unattended(&parent, Some("p0")));
    }

    /// An unattended run's message never joins a turn a person is running:
    /// it waits in the queue (still marked) and runs as its own unattended
    /// turn once the person's turn ends.
    #[tokio::test]
    async fn an_unattended_send_waits_for_a_persons_turn() {
        use crate::model::SendMode;
        use crate::tests::{finish, harness, scope};

        let h = harness().await;
        let runs = h.engine.unattended_runs();
        h.engine
            .ensure_thread(&thread("restart-fire"), &scope(), None)
            .await
            .unwrap();
        let t = thread("person-running");
        h.engine.ensure_thread(&t, &scope(), None).await.unwrap();
        h.engine
            .store()
            .set_turn_running(&t, Some("mine"), crate::model::now_ms())
            .await
            .unwrap();

        let sent = h
            .engine
            .send(&fire_ctx(), &t, "look at Mail", SendMode::Auto)
            .await
            .unwrap();
        assert_eq!(sent["delivery"], "queued", "{sent}");
        assert!(h.rt.steered_on(&t).is_empty(), "never steered");
        assert!(!runs.run_unattended(&t, Some("mine")));
        let items = h.engine.store().queue(&t, false).await.unwrap();
        assert_eq!(items.len(), 1);
        assert!(items[0].unattended);

        // An explicit steer is refused, as on a runtime that cannot steer.
        let steer = h
            .engine
            .send(&fire_ctx(), &t, "steer it", SendMode::Steer)
            .await
            .unwrap();
        assert_eq!(steer["status"], "rejected", "{steer}");
        assert!(h.rt.steered_on(&t).is_empty());

        finish(&h.engine, &t, crate::runtime::TurnOutcome::completed(None)).await;
        *h.rt.next_run.lock().unwrap() = Some("drained".into());
        h.engine.tick().await;
        assert_eq!(h.rt.starts_on(&t), vec!["look at Mail"]);
        assert!(runs.run_unattended(&t, Some("drained")));
    }

    /// A finished unattended run's mark no longer makes a run-less caller
    /// count; the engine's own follow-up of it still starts unattended, and
    /// a start already waiting for a newer run keeps its mark.
    #[tokio::test]
    async fn a_finished_run_no_longer_counts() {
        use crate::model::Author;
        use crate::tests::{finish, harness, scope};

        let h = harness().await;
        let runs = h.engine.unattended_runs();
        let t = thread("finished-schedule");
        h.engine.ensure_thread(&t, &scope(), None).await.unwrap();
        h.engine
            .store()
            .queue_add(&t, "[Scheduled: Mail]\n\ncheck mail", Author::Schedule)
            .await
            .unwrap();
        *h.rt.next_run.lock().unwrap() = Some("sched".into());
        h.engine.tick().await;
        assert!(runs.run_unattended(&t, None));
        finish(&h.engine, &t, crate::runtime::TurnOutcome::completed(None)).await;
        assert!(!runs.run_unattended(&t, None), "an old run's mark");
        assert!(!runs.run_unattended(&t, Some("later")));

        runs.begin(&t, TurnOrigin::ResultDelivery, false)
            .started(Some("follow-up"));
        assert!(runs.run_unattended(&t, Some("follow-up")));

        // A restart waiting for its run outlives the cancelled run's end.
        let starting = runs
            .begin(&t, TurnOrigin::AgentSend, true)
            .superseding(Some("follow-up"));
        starting.restarted();
        runs.finished(&t, Some("follow-up"));
        assert!(runs.run_unattended(&t, None));
        runs.bind_starting(&t, "next");
        assert!(runs.run_unattended(&t, Some("next")));
    }

    /// A steer an unattended run sent that comes back to the queue after
    /// its delivery row is gone comes back unattended.
    #[tokio::test]
    async fn a_recovered_steer_keeps_its_mark() {
        use crate::model::{Author, SteerState};
        use crate::runtime::SteerId;
        use crate::steers::SteerRecord;
        use crate::tests::{harness, scope};

        let h = harness().await;
        let t = thread("recovered-steer");
        h.engine.ensure_thread(&t, &scope(), None).await.unwrap();
        for (raw, unattended) in [("unattended", true), ("attended", false)] {
            let id = SteerId::generate();
            let now = crate::model::now_ms();
            h.engine
                .store()
                .insert_steer(&SteerRecord {
                    id: id.clone(),
                    thread_id: t.clone(),
                    run_id: Some(format!("gone-{raw}")),
                    text: raw.into(),
                    created_by: Author::Agent,
                    state: SteerState::Pending,
                    queue_id: None,
                    sent_at: now,
                    updated_at: now,
                    unattended,
                })
                .await
                .unwrap();
            h.engine.store().recover_steer(&t, &id).await.unwrap();
        }
        let items = h.engine.store().queue(&t, false).await.unwrap();
        let marks: Vec<(String, bool)> = items
            .iter()
            .map(|q| (q.text.clone(), q.unattended))
            .collect();
        assert_eq!(
            marks,
            vec![("unattended".into(), true), ("attended".into(), false)]
        );
    }
}
