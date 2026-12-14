//! `crate::unattended`: which runs nobody started by hand.

use super::*;
use crate::engine::CallContext;

impl UnattendedRuns {
    /// [`Self::begin_declared`] declaring no reads.
    pub(crate) fn begin(
        self: &Arc<Self>,
        thread: &ThreadId,
        origin: TurnOrigin,
        sent_unattended: bool,
    ) -> Starting {
        self.begin_declared(thread, origin, sent_unattended, no_reads())
    }
}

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

/// An unattended run's restart of another thread's turn: refused into
/// a person's turn (nothing reaches the runtime, the mark stays). Into an
/// unattended turn the runtime names the restarted run later, so the
/// cancelled run's id is never what gets marked: until the report every
/// run of the thread counts; after it only the new one.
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
    h.rt.script_steers(&[SteerOutcome::Restarted]);
    let refused = h
        .engine
        .send(&fire_ctx(), &t, "again", SendMode::Restart)
        .await;
    assert_eq!(refused.unwrap_err().code(), "restart_refused");
    assert!(h.rt.steered_on(&t).is_empty() && !runs.run_unattended(&t, None));
    runs.begin(&t, TurnOrigin::Schedule, false)
        .started(Some("r0"));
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
        .steer_automatic(&parent, "the child's result", false)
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
                declared_reads: Vec::new(),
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

/// A backend restart keeps the marks: an engine reopened on the same
/// store counts a schedule's run as unattended before anything runs,
/// its recovered follow-up (auto-continue) starts unattended, and a
/// mark a person's turn lifted stays lifted.
#[tokio::test]
async fn marks_survive_a_backend_restart() {
    use crate::model::Author;
    use crate::tests::{harness, open_engine, scope};

    let h = harness().await;
    let first = open_engine(&h.db).await;
    first.register_runtime(h.rt.clone());
    let sched = thread("durable-schedule");
    let mine = thread("durable-person");
    let reads = ["computer_use.eng.get_app_state".to_string()];
    for (t, run) in [(&sched, "sched-run"), (&mine, "mine-run")] {
        first.ensure_thread(t, &scope(), None).await.unwrap();
        let text = "[Scheduled: Mail]\n\ncheck mail";
        let store = first.store();
        if t == &sched {
            store.queue_add_scheduled(t, text, &reads).await.unwrap();
        } else {
            store.queue_add(t, text, Author::Schedule).await.unwrap();
        }
        *h.rt.next_run.lock().unwrap() = Some(run.into());
        first.tick().await;
    }
    assert!(
        first
            .unattended_runs()
            .run_unattended(&sched, Some("sched-run"))
    );
    // The person took `mine` over after its schedule's turn.
    first
        .unattended
        .begin(&mine, TurnOrigin::UserPrompt, false)
        .started(Some("person-run"));
    first.save_unattended().await.unwrap();
    drop(first);

    let reopened = open_engine(&h.db).await;
    let runs = reopened.unattended_runs();
    assert!(
        runs.run_unattended(&sched, Some("sched-run")),
        "recovered run"
    );
    assert!(!runs.run_unattended(&sched, Some("other")));
    assert!(!runs.run_unattended(&mine, None), "lifted stays lifted");
    // The schedule's declared reads came back with its run's mark.
    assert_eq!(&*runs.declared_reads(&sched, Some("sched-run")), &reads);
    reopened
        .unattended
        .begin(&sched, TurnOrigin::AutoContinue, false)
        .started(Some("continued"));
    assert!(runs.run_unattended(&sched, Some("continued")));
    assert!(runs.declared_reads(&sched, None).is_empty(), "follow-ups");
    reopened.save_unattended().await.unwrap();

    // An older backend writes the mark alone: reads stored for an
    // earlier generation never count under its newer mark.
    let store = reopened.store();
    let stale = StoredReads::encode(1, &reads).unwrap();
    store
        .exec(
            "UPDATE orch_unattended SET mark = 'run', run_id = 'old-run', \
             generation = 2, declared_reads = ?2 WHERE thread_id = ?1",
            vec![s(sched.as_str()), stale],
        )
        .await
        .unwrap();
    let restored = UnattendedRuns::restore(store.unattended_marks().await.unwrap());
    assert!(restored.run_unattended(&sched, Some("old-run")));
    assert!(restored.declared_reads(&sched, Some("old-run")).is_empty());
    reopened
        .unattended
        .begin(&mine, TurnOrigin::AutoContinue, false)
        .started(Some("mine-continued"));
    assert!(!runs.run_unattended(&mine, None));
}

/// An older write never replaces a newer one (two writers racing, or
/// another engine sharing the store).
#[tokio::test]
async fn an_older_mark_write_never_wins() {
    use crate::tests::harness;
    let h = harness().await;
    let t = thread("durable-order");
    let write = |mark: Option<Mark>, generation| MarkWrite {
        thread: t.clone(),
        mark,
        generation,
    };
    let store = h.engine.store();
    store.put_unattended_mark(&write(None, 20)).await.unwrap();
    store
        .put_unattended_mark(&write(Some(Mark::Run("old".into(), no_reads())), 10))
        .await
        .unwrap();
    let rows = store.unattended_marks().await.unwrap();
    let row = rows.iter().find(|r| r.thread == t).unwrap();
    assert_eq!((row.mark.clone(), row.generation), (None, 20));
    let restored = UnattendedRuns::restore(rows);
    assert!(!restored.run_unattended(&t, None));
    assert_eq!(
        Mark::from_row("unknown", None, no_reads()),
        Some(Mark::Unbound)
    );
}

/// A write that fails is owed again, but never over a newer change made
/// while it was in flight; nothing owed is lost.
#[test]
fn a_failed_write_is_owed_again_and_the_newer_mark_wins() {
    let runs = Arc::new(UnattendedRuns::default());
    let t = thread("owed");
    let other = thread("owed-other");
    runs.begin(&t, TurnOrigin::Schedule, false)
        .started(Some("r1"));
    runs.begin(&other, TurnOrigin::Schedule, false)
        .started(Some("o1"));
    let mut first = runs.take_dirty();
    first.sort_by(|a, b| a.thread.as_str().cmp(b.thread.as_str()));
    assert_eq!(first.len(), 2);
    assert_eq!(first[0].mark, Some(Mark::Run("r1".into(), no_reads())));
    assert!(runs.take_dirty().is_empty(), "handed to the writer");

    // A person's turn lifts `t` while the writes are in flight; both fail.
    runs.begin(&t, TurnOrigin::UserPrompt, false)
        .started(Some("r2"));
    for write in &first {
        runs.owe_again(write);
    }
    let mut second = runs.take_dirty();
    second.sort_by(|a, b| a.thread.as_str().cmp(b.thread.as_str()));
    assert_eq!(second.len(), 2, "nothing lost");
    assert_eq!(second[0].thread, t);
    assert_eq!(second[0].mark, None, "the newer mark wins");
    assert!(second[0].generation > first[0].generation);
    assert_eq!(second[1], first[1], "the other is owed as it was");

    // Failed again with nothing newer: owed again, unchanged.
    for write in &second {
        runs.owe_again(write);
    }
    let mut third = runs.take_dirty();
    third.sort_by(|a, b| a.thread.as_str().cmp(b.thread.as_str()));
    assert_eq!(third, second);
}

/// One bad row never stops the engine opening: a row whose mark or
/// generation does not read counts every run of its thread (fail
/// closed) until a person's started turn lifts it, and that lift is
/// stored over the bad row; a row naming no thread is skipped.
#[tokio::test]
async fn a_bad_mark_row_never_stops_the_engine_opening() {
    use crate::tests::{harness, open_engine};

    let h = harness().await;
    let store = h.engine.store();
    for (raw, mark, run, generation) in [
        ("bad-generation", "run", "r1", "'not a number'"),
        ("bad/thread", "run", "r1", "5"),
        ("", "run", "r1", "6"),
        ("good-row", "run", "g1", "7"),
    ] {
        store
            .exec(
                &format!(
                    "INSERT INTO orch_unattended (thread_id, mark, run_id, generation, updated_at) \
                     VALUES (?1, ?2, ?3, {generation}, 0)"
                ),
                vec![s(raw), s(mark), s(run)],
            )
            .await
            .unwrap();
    }
    let bad = thread("bad-generation");
    let reopened = open_engine(&h.db).await;
    let runs = reopened.unattended_runs();
    assert!(runs.run_unattended(&bad, Some("any")), "every run counts");
    assert!(runs.run_unattended(&thread("good-row"), Some("g1")));
    // ...yet none is surely unattended: an unattended caller may not
    // restart the turn running there (it may be the person's), and the
    // next run named never binds the bad row.
    assert!(!runs.run_surely_unattended(&bad, Some("r1")));
    reopened.register_runtime(h.rt.clone());
    reopened
        .ensure_thread(&bad, &crate::tests::scope(), None)
        .await
        .unwrap();
    reopened
        .ensure_thread(&thread("restart-fire"), &crate::tests::scope(), None)
        .await
        .unwrap();
    reopened
        .store()
        .set_turn_running(&bad, Some("r1"), crate::model::now_ms())
        .await
        .unwrap();
    h.rt.script_steers(&[crate::runtime::SteerOutcome::Restarted]);
    let refused = reopened
        .send(&fire_ctx(), &bad, "again", crate::model::SendMode::Restart)
        .await;
    assert_eq!(refused.unwrap_err().code(), "restart_refused");
    assert!(h.rt.steered_on(&bad).is_empty());
    reopened.unattended.bind_starting(&bad, "r2");
    assert!(
        reopened
            .unattended_runs()
            .declared_reads(&bad, Some("r2"))
            .is_empty()
    );
    assert!(
        !reopened
            .unattended_runs()
            .run_surely_unattended(&bad, Some("r2"))
    );

    reopened
        .unattended
        .begin(&bad, TurnOrigin::UserPrompt, false)
        .started(Some("person"));
    reopened.save_unattended().await.unwrap();
    let again = open_engine(&h.db).await;
    assert!(
        !again.unattended_runs().run_unattended(&bad, None),
        "the person's lift replaced the bad row"
    );
}

/// A start the runtime refuses puts the thread's mark back and stores
/// that at once: a crash right after never leaves the refused start's
/// `Starting` mark in the store.
#[tokio::test]
async fn a_refused_start_stores_the_mark_put_back() {
    use crate::model::Author;
    use crate::tests::{harness, open_engine, scope};

    let h = harness().await;
    let t = thread("refused-durable");
    h.engine.ensure_thread(&t, &scope(), None).await.unwrap();
    h.rt.unknown.lock().unwrap().push(t.clone());
    h.engine
        .store()
        .queue_add(&t, "[Scheduled: Mail]\n\ncheck mail", Author::Schedule)
        .await
        .unwrap();
    h.engine.tick().await;
    assert!(h.rt.starts_on(&t).is_empty(), "refused");
    // No later tick: what a crash now would leave.
    let reopened = open_engine(&h.db).await;
    assert!(!reopened.unattended_runs().run_unattended(&t, None));
}

/// Only the starting thread's own mark write can stop its start: when
/// it fails nothing reaches the runtime (the queued item waits for the
/// tick); another thread's failing write is retried on the tick and
/// never blocks an attended or unattended start elsewhere.
#[tokio::test]
async fn only_the_starting_threads_own_mark_write_fails_its_start() {
    use crate::model::Author;
    use crate::tests::{harness, open_engine, scope};

    let h = harness().await;
    let store = h.engine.store();
    let runs = h.engine.unattended_runs();
    for event in ["INSERT", "UPDATE"] {
        store
            .exec(
                &format!(
                    "CREATE TRIGGER refuse_mark_{event} BEFORE {event} ON orch_unattended \
                     WHEN NEW.thread_id IN ('fail-own', 'fail-other') \
                     BEGIN SELECT RAISE(ABORT, 'refused'); END"
                ),
                vec![],
            )
            .await
            .unwrap();
    }
    let own = thread("fail-own");
    let other = thread("fail-other");
    let attended = thread("ok-attended");
    let scheduled = thread("ok-scheduled");
    for t in [&own, &other, &attended, &scheduled] {
        h.engine.ensure_thread(t, &scope(), None).await.unwrap();
    }
    // An owed write the store refuses.
    h.engine
        .unattended
        .begin(&other, TurnOrigin::Schedule, false)
        .started(Some("o1"));

    store
        .queue_add(&own, "[Scheduled: Mail]\n\ncheck mail", Author::Schedule)
        .await
        .unwrap();
    h.engine.tick().await;
    assert!(h.rt.starts_on(&own).is_empty(), "its mark was not stored");
    assert!(!runs.run_unattended(&own, None), "the mark was put back");
    assert_eq!(store.queue(&own, false).await.unwrap().len(), 1);

    store
        .queue_add(&attended, "my own words", Author::User)
        .await
        .unwrap();
    store
        .queue_add(&scheduled, "[Scheduled: Mail]\n\ncheck", Author::Schedule)
        .await
        .unwrap();
    h.engine.tick().await;
    assert_eq!(h.rt.starts_on(&attended).len(), 1, "attended start");
    assert_eq!(h.rt.starts_on(&scheduled).len(), 1, "unattended start");
    assert!(runs.run_unattended(&scheduled, None));

    // The store takes writes again: the tick writes what is owed.
    for event in ["INSERT", "UPDATE"] {
        store
            .exec(&format!("DROP TRIGGER refuse_mark_{event}"), vec![])
            .await
            .unwrap();
    }
    h.engine.wake_backoff.clear(&own); // the failed start backed off
    h.engine.tick().await;
    assert_eq!(h.rt.starts_on(&own).len(), 1, "drained once stored");
    let reopened = open_engine(&h.db).await;
    let stored = reopened.unattended_runs();
    assert!(stored.run_unattended(&other, Some("o1")), "the owed write");
    assert!(stored.run_unattended(&own, None));
    assert!(stored.run_unattended(&scheduled, None));
}

/// A context handoff an unattended run made (`t3_thread merge_back`)
/// is delivered as an unattended turn on the target, whether it starts
/// a turn there or restarts the running one, and keeps its mark on the
/// stored transfer; a person's own merge stays attended.
#[tokio::test]
async fn an_unattended_runs_handoff_starts_an_unattended_turn() {
    use crate::model::Author;
    use crate::runtime::{HistoryRole, SteerOutcome, TurnEventSink as _};
    use crate::tests::{FakeRuntime, ctx, finish, harness_with, msg, open_engine, scope};

    let h = harness_with(FakeRuntime {
        gentle: true,
        ..FakeRuntime::default()
    })
    .await;
    let runs = h.engine.unattended_runs();
    let fork = thread("handoff-fork");
    h.engine.ensure_thread(&fork, &scope(), None).await.unwrap();
    h.rt.history.lock().unwrap().insert(
        fork.clone(),
        vec![
            msg(HistoryRole::User, "look at Mail"),
            msg(HistoryRole::Assistant, "three new messages"),
        ],
    );
    let fork_row = h.engine.store().thread(&fork).await.unwrap().unwrap();
    let fire = CallContext {
        unattended: true,
        ..ctx("handoff-fork")
    };
    let merge = |target: ThreadId, from: CallContext, by: Author| {
        let engine = std::sync::Arc::clone(&h.engine);
        let fork_row = fork_row.clone();
        async move {
            engine.ensure_thread(&target, &scope(), None).await.unwrap();
            let out = engine
                .merge_back(&from, &fork_row, Some(&target), None, None, by)
                .await
                .unwrap();
            crate::model::TransferId::new(out["transferId"].as_str().unwrap()).unwrap()
        }
    };

    // Started as its own turn on an idle target.
    let idle = thread("handoff-idle");
    let sent = merge(idle.clone(), fire.clone(), Author::Agent).await;
    *h.rt.next_run.lock().unwrap() = Some("handoff-run".into());
    h.engine.tick().await;
    assert_eq!(h.rt.starts_on(&idle).len(), 1, "delivered");
    assert!(runs.run_unattended(&idle, Some("handoff-run")));
    let stored = open_engine(&h.db)
        .await
        .store()
        .transfer(&sent)
        .await
        .unwrap();
    assert!(stored.unwrap().unattended, "the mark is on the transfer");

    // Never joins a person's running turn: it waits for its end, then
    // starts as an unattended turn.
    let busy = thread("handoff-busy");
    h.engine.ensure_thread(&busy, &scope(), None).await.unwrap();
    h.engine
        .store()
        .set_turn_running(&busy, Some("b0"), crate::model::now_ms())
        .await
        .unwrap();
    merge(busy.clone(), fire.clone(), Author::Agent).await;
    h.engine.tick().await;
    assert!(h.rt.steered_on(&busy).is_empty(), "never steered");
    finish(
        &h.engine,
        &busy,
        crate::runtime::TurnOutcome::completed(None),
    )
    .await;
    *h.rt.next_run.lock().unwrap() = Some("b1".into());
    h.engine.tick().await;
    assert_eq!(h.rt.starts_on(&busy).len(), 1);
    assert!(runs.run_unattended(&busy, Some("b1")));

    // Taken by restarting an unattended running turn: the new run is
    // marked, and the handoff goes out once.
    let running = running_unattended(&h, "handoff-running", "u0").await;
    merge(running.clone(), fire.clone(), Author::Agent).await;
    h.rt.script_steers(&[SteerOutcome::Restarted]);
    h.engine.tick().await;
    assert_eq!(h.rt.steered_on(&running).len(), 1);
    h.engine
        .turn_started(&running, Some("u1".into()), crate::model::now_ms())
        .await;
    assert!(runs.run_unattended(&running, Some("u1")));
    finish(
        &h.engine,
        &running,
        crate::runtime::TurnOutcome::completed(None),
    )
    .await;
    h.engine.tick().await;
    assert!(h.rt.starts_on(&running).is_empty(), "delivered once");

    // A person's merge, and an agent's in an attended run, stay attended.
    for (raw, by) in [
        ("handoff-person", Author::User),
        ("handoff-agent", Author::Agent),
    ] {
        let target = thread(raw);
        let x = merge(target.clone(), ctx("handoff-fork"), by).await;
        h.engine.tick().await;
        assert_eq!(h.rt.starts_on(&target).len(), 1, "{raw} delivered");
        assert!(!runs.run_unattended(&target, None), "{raw}");
        let stored = h.engine.store().transfer(&x).await.unwrap().unwrap();
        assert!(!stored.unattended);
    }
    // An unattended run's own merge, made from a person's ctx route.
    let by_person = thread("handoff-person-unattended-ctx");
    merge(by_person.clone(), fire, Author::User).await;
    h.engine.tick().await;
    assert!(!runs.run_unattended(&by_person, None));
}

/// A person restarts a thread while an unattended restart there still
/// waits for its run: the next run named may be the person's, so the
/// pending start never binds to it nor hands it the fire's reads. Every
/// run still counts as unattended for what it may do (fail closed), but no
/// unattended caller may restart it: it may be the person's.
#[tokio::test]
async fn a_persons_restart_supersedes_a_pending_unattended_start() {
    use crate::model::SendMode;
    use crate::runtime::{SteerOutcome, TurnEventSink as _};
    use crate::tests::{ctx, harness, scope};

    let h = harness().await;
    let runs = h.engine.unattended_runs();
    let t = running_unattended(&h, "superseded-by-person", "r0").await;
    h.engine
        .ensure_thread(&thread("restart-fire"), &scope(), None)
        .await
        .unwrap();
    h.engine
        .ensure_thread(&thread("person"), &scope(), None)
        .await
        .unwrap();
    // A fire's restart (with reads) is waiting for its run.
    let reads: DeclaredReads = Arc::from(["cu.read_screen".to_string()]);
    h.engine
        .unattended
        .begin_declared(&t, TurnOrigin::Schedule, false, Arc::clone(&reads))
        .superseding(Some("r0"))
        .restarted();
    assert_eq!(runs.declared_reads(&t, Some("r1")), reads);

    // The person restarts it before the runtime names that run.
    h.rt.script_steers(&[SteerOutcome::Restarted]);
    let out = h
        .engine
        .send(&ctx("person"), &t, "mine", SendMode::Restart)
        .await
        .unwrap();
    assert_eq!(out["delivery"], "restarted", "{out}");
    h.engine
        .turn_started(&t, Some("person-run".into()), crate::model::now_ms())
        .await;
    assert!(
        runs.declared_reads(&t, Some("person-run")).is_empty(),
        "the fire's reads never reach the person's run"
    );
    assert!(
        !runs.run_surely_unattended(&t, Some("person-run")),
        "never bound to the person's run"
    );
    assert!(
        runs.run_unattended(&t, Some("person-run")),
        "what the run may do still fails closed"
    );
    h.engine
        .store()
        .set_turn_running(&t, Some("person-run"), crate::model::now_ms())
        .await
        .unwrap();
    h.rt.script_steers(&[SteerOutcome::Restarted]);
    let refused = h
        .engine
        .send(&fire_ctx(), &t, "again", SendMode::Restart)
        .await;
    assert_eq!(refused.unwrap_err().code(), "restart_refused");

    // The person's next started turn lifts the mark.
    runs.begin(&t, TurnOrigin::UserPrompt, false)
        .started(Some("person-2"));
    assert!(!runs.run_unattended(&t, None));
}
