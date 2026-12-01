//! A delegated child's turn finishing while another start holds `dispatch`:
//! its worktree settle never waits inside the turn event callback, is owed
//! durably (`orch_child_settles`), and is paid later exactly once — by its
//! own task, by the tick, or by the next engine on the same database.

use std::time::Duration;

use super::*;

const USAGE: TurnUsage = TurnUsage {
    input_tokens: 100,
    output_tokens: 10,
    cache_read_tokens: 0,
    cache_creation_tokens: 0,
    context_window: None,
};

fn done_with_usage(text: &str) -> TurnOutcome {
    TurnOutcome {
        usage: Some(USAGE),
        ..TurnOutcome::completed(Some(text.into()))
    }
}

impl Repo {
    /// Start a parent turn whose `start_turn` reports `child`'s turn
    /// finished with `outcome` before answering (like IronClaw's loop,
    /// whose start waits for the observers that call the turn event sink).
    async fn finish_inside_a_start(&self, child: &ThreadId, outcome: TurnOutcome) {
        *self.rt.finish_inside_start.lock().unwrap() =
            Some((Arc::downgrade(&self.engine), child.clone(), outcome));
        let parent = ThreadId::new("parent").unwrap();
        let started = tokio::time::timeout(
            Duration::from_secs(5),
            self.engine
                .deliver(&parent, "go on".into(), TurnOrigin::UserPrompt, false),
        )
        .await
        .expect("the turn event sink waited on dispatch inside a start (deadlock)");
        assert!(started.unwrap(), "the parent's turn started");
        assert!(self.rt.finish_inside_start.lock().unwrap().is_none());
    }

    async fn wait_status(&self, id: &str, status: TaskStatus) -> TaskRecord {
        for _ in 0..500 {
            let task = self.task(id).await;
            if task.status == status {
                return task;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        self.task(id).await
    }

    /// Another engine on the same database, as after a restart.
    async fn reopen(&self) -> Arc<Engine> {
        let db = Arc::new(
            libsql::Builder::new_local(self.dir.path().join("o.db"))
                .build()
                .await
                .unwrap(),
        );
        let runtime = Arc::new(ironclaw_libsql_runtime::LibSqlRuntime::new(db).unwrap());
        let engine = Engine::open(Store::new(runtime), RuntimeId::new("fake").unwrap())
            .await
            .unwrap();
        engine.register_runtime(self.rt.clone());
        engine.register_runtime(Arc::new(PlainRuntime));
        engine.set_worktree_host(WorktreeHost {
            runner: self.runner.clone(),
            root: self.root.clone(),
            approver: self.approver.clone(),
        });
        engine
    }
}

/// The settle is deferred until the start lets go, still reserves the
/// worktree exactly once, and counts the turn's usage once (the deferral
/// wrote nothing before it gave up).
#[tokio::test]
async fn a_child_finishing_inside_another_start_settles_its_worktree_later() {
    let r = repo(true).await;
    let view = r.delegate("look only").await;
    let child = child_of(&view);
    let binding = r.engine.store().worktree(&child).await.unwrap().unwrap();
    r.finish_inside_a_start(&child, done_with_usage("done"))
        .await;

    let id = view["taskId"].as_str().unwrap().to_string();
    let task = r.wait_status(&id, TaskStatus::Completed).await;
    assert_eq!(task.status, TaskStatus::Completed);
    assert!(task.result.unwrap().contains("no changes"));
    assert_eq!(task.usage, Some(USAGE), "the turn's usage counted once");
    let after = r.engine.store().worktree(&child).await.unwrap().unwrap();
    assert_eq!(after.state, WorktreeState::Removed);
    assert!(!binding.path.exists());
    // The settle gave its reservation back, and owes nothing.
    let op = r.engine.reserve_worktree(&child).await;
    assert!(op.is_ok(), "{:?}", op.err());
    drop(op);
    assert!(!r.engine.store().child_settle_owed(&child).await.unwrap());
}

/// A deferred settle whose retry never ran (the process quit first) is
/// owed in the database: the next engine's tick pays it.
#[tokio::test]
async fn an_owed_settle_is_paid_by_the_next_engine() {
    let r = repo(true).await;
    let view = r.delegate("look only").await;
    let child = child_of(&view);
    let id = view["taskId"].as_str().unwrap().to_string();
    // This process's retry is already "running" and dies with it.
    r.engine
        .child_settle_drains
        .lock()
        .unwrap()
        .insert(child.clone());
    r.finish_inside_a_start(&child, done_with_usage("done"))
        .await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!r.task(&id).await.status.is_terminal());
    assert!(r.engine.store().child_settle_owed(&child).await.unwrap());

    let again = r.reopen().await;
    again.tick().await;
    let task = r.task(&id).await;
    assert_eq!(task.status, TaskStatus::Completed, "{task:?}");
    assert!(task.result.unwrap().contains("no changes"));
    assert_eq!(task.usage, Some(USAGE));
    let after = again.store().worktree(&child).await.unwrap().unwrap();
    assert_eq!(after.state, WorktreeState::Removed);
    assert!(!again.store().child_settle_owed(&child).await.unwrap());
    // Paid once: another pass changes nothing.
    again.tick().await;
    assert_eq!(r.task(&id).await.usage, Some(USAGE));
}

/// A child that runs again before its owed settle is paid keeps the settle
/// owed until that turn ends; both ends then settle in order: the first
/// turn finishes the task and its worktree, the second is a late reply.
#[tokio::test]
async fn an_owed_settle_waits_for_the_childs_next_turn_and_keeps_order() {
    let r = repo(true).await;
    let view = r.delegate("look only").await;
    let child = child_of(&view);
    let id = view["taskId"].as_str().unwrap().to_string();
    r.engine
        .child_settle_drains
        .lock()
        .unwrap()
        .insert(child.clone());
    r.finish_inside_a_start(&child, TurnOutcome::completed(Some("first".into())))
        .await;
    r.engine.child_settle_drains.lock().unwrap().clear();
    r.engine
        .store()
        .set_turn_running(&child, Some("second-run"), now_ms())
        .await
        .unwrap();
    r.engine.tick().await;
    assert!(
        !r.task(&id).await.status.is_terminal(),
        "a running child keeps its settle owed"
    );
    let kept = r.engine.store().worktree(&child).await.unwrap().unwrap();
    assert_eq!(kept.state, WorktreeState::Active);

    r.engine
        .turn_finished(
            &child,
            Some("second-run".into()),
            TurnOutcome::completed(Some("second".into())),
            now_ms(),
        )
        .await;
    let mut result = String::new();
    for _ in 0..500 {
        result = r.task(&id).await.result.unwrap_or_default();
        if result.contains("second") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(r.task(&id).await.status, TaskStatus::Completed);
    let first = result.find("first").expect("the first turn's result");
    let second = result.find("second").expect("the second turn's late reply");
    assert!(first < second, "{result}");
    assert!(result.contains("no changes"), "{result}");
    let after = r.engine.store().worktree(&child).await.unwrap().unwrap();
    assert_eq!(after.state, WorktreeState::Removed);
}

/// Records which threads' turns the engine reported completed.
#[derive(Default)]
struct Completions(Mutex<Vec<ThreadId>>);

impl crate::engine::TurnCompletedListener for Completions {
    fn turn_completed(&self, thread: &ThreadRecord) {
        self.0.lock().unwrap().push(thread.thread_id.clone());
    }
    fn busy(&self, _thread: &ThreadId) -> bool {
        false
    }
}

/// A store error at a child's turn end (here the owed-settle table is
/// gone: the owed check and the owe both fail) never loses the settle: the
/// owed check falls through to the direct settle, the deferred one is
/// retried from memory, and the turn's other steps (listeners) still run.
#[tokio::test]
async fn a_store_error_at_a_childs_turn_end_still_settles_it() {
    let r = repo(true).await;
    let view = r.delegate("look only").await;
    let child = child_of(&view);
    let id = view["taskId"].as_str().unwrap().to_string();
    let seen = Arc::new(Completions::default());
    r.engine.add_turn_listener(seen.clone());
    r.engine
        .store()
        .exec("DROP TABLE orch_child_settles", vec![])
        .await
        .unwrap();
    r.finish_inside_a_start(&child, done_with_usage("done"))
        .await;
    assert!(
        seen.0.lock().unwrap().contains(&child),
        "the turn-completed listeners still ran"
    );
    let task = r.wait_status(&id, TaskStatus::Completed).await;
    assert_eq!(task.status, TaskStatus::Completed, "{task:?}");
    assert_eq!(task.usage, Some(USAGE), "counted once");
    let after = r.engine.store().worktree(&child).await.unwrap().unwrap();
    assert_eq!(after.state, WorktreeState::Removed);
}

/// An owed settle whose record cannot be read is marked paid with a note
/// and fails its task, so the child's later turn ends do not queue behind
/// it forever.
#[tokio::test]
async fn an_unreadable_owed_settle_fails_its_task_and_unblocks_the_child() {
    let r = repo(true).await;
    let view = r.delegate("look only").await;
    let child = child_of(&view);
    let id = view["taskId"].as_str().unwrap().to_string();
    r.engine
        .store()
        .exec(
            "INSERT INTO orch_child_settles (thread_id, run_id, outcome, usage_armed, \
             restart_pending, owed_at) VALUES (?1, NULL, 'not json', 0, 0, 0)",
            vec![crate::store::s(child.as_str())],
        )
        .await
        .unwrap();
    // The child's turn ends behind the unreadable row.
    r.engine
        .turn_finished(
            &child,
            None,
            TurnOutcome::completed(Some("later".into())),
            now_ms(),
        )
        .await;
    r.engine.tick().await;
    let task = r.wait_status(&id, TaskStatus::Failed).await;
    assert_eq!(task.status, TaskStatus::Failed, "{task:?}");
    assert!(
        task.error
            .as_deref()
            .is_some_and(|e| e.contains("settle record unreadable")),
        "{task:?}"
    );
    assert!(!r.engine.store().child_settle_owed(&child).await.unwrap());
    let notes = r
        .engine
        .store()
        .rows(
            "SELECT note FROM orch_child_settles WHERE paid_at IS NOT NULL",
            vec![],
            |row| crate::store::Cols::new(row).otext(),
        )
        .await
        .unwrap();
    assert!(
        notes.iter().flatten().any(|n| n.contains("unreadable")),
        "{notes:?}"
    );
}

/// The first turn's settle is owed, the child runs again and the app quits
/// mid-turn (an `Interrupted` hold). The next engine pays the owed settle
/// from the outcome recorded at that first turn's end, not from the hold
/// it finds: the task completes with the first turn's result.
#[tokio::test]
async fn an_owed_settle_paid_after_a_quit_keeps_its_completed_outcome() {
    let r = repo(true).await;
    let view = r.delegate("look only").await;
    let child = child_of(&view);
    let id = view["taskId"].as_str().unwrap().to_string();
    r.engine
        .child_settle_drains
        .lock()
        .unwrap()
        .insert(child.clone());
    r.finish_inside_a_start(&child, TurnOutcome::completed(Some("first".into())))
        .await;
    r.engine
        .store()
        .set_hold(&child, Some(HoldReason::Interrupted))
        .await
        .unwrap();

    let again = r.reopen().await;
    again.tick().await;
    let task = r.task(&id).await;
    assert_eq!(task.status, TaskStatus::Completed, "{task:?}");
    assert!(task.result.unwrap_or_default().contains("first"));
    assert!(!again.store().child_settle_owed(&child).await.unwrap());
}

/// Rename a table away and back, to make every statement on it fail for a
/// while (a store that is briefly unavailable).
async fn rename(r: &Repo, from: &str, to: &str) {
    r.engine
        .store()
        .exec(&format!("ALTER TABLE {from} RENAME TO {to}"), vec![])
        .await
        .unwrap();
}

/// The tasks table is briefly unreadable at a child's turn end: the direct
/// settle fails and is retried from memory, and a retry that cannot read
/// the task either retries again with back-off rather than giving up. Once
/// the store is back the task completes, its usage counted once.
#[tokio::test]
async fn a_settle_failing_on_a_store_error_is_retried_until_it_lands() {
    let r = repo(true).await;
    let view = r.delegate("look only").await;
    let child = child_of(&view);
    let id = view["taskId"].as_str().unwrap().to_string();
    rename(&r, "orch_tasks", "orch_tasks_away").await;
    r.engine
        .turn_finished(&child, None, done_with_usage("done"), now_ms())
        .await;
    // The first retry runs at once and fails too.
    tokio::time::sleep(Duration::from_millis(80)).await;
    rename(&r, "orch_tasks_away", "orch_tasks").await;
    let task = r.wait_status(&id, TaskStatus::Completed).await;
    assert_eq!(task.status, TaskStatus::Completed, "{task:?}");
    assert_eq!(task.usage, Some(USAGE), "counted once");
}

/// Turn N's settle is owed; turn N+1 ends while the owed check cannot be
/// read (the owed table answers no query, but still takes rows). N+1 is
/// owed behind N, not settled ahead of it: once the store is back, N
/// completes the task and N+1 arrives after it as a late reply.
#[tokio::test]
async fn an_unreadable_owed_check_defers_the_settle_and_keeps_order() {
    let r = repo(true).await;
    let view = r.delegate("look only").await;
    let child = child_of(&view);
    let id = view["taskId"].as_str().unwrap().to_string();
    r.engine
        .child_settle_drains
        .lock()
        .unwrap()
        .insert(child.clone());
    r.finish_inside_a_start(&child, done_with_usage("first"))
        .await;
    let store = r.engine.store();
    rename(&r, "orch_child_settles", "settles_away").await;
    for statement in [
        "CREATE VIEW orch_child_settles AS SELECT id, thread_id, run_id, outcome, usage_armed, \
         restart_pending, owed_at FROM settles_away",
        "CREATE TRIGGER owe_into_away INSTEAD OF INSERT ON orch_child_settles BEGIN \
         INSERT INTO settles_away (thread_id, run_id, outcome, usage_armed, restart_pending, \
         owed_at) VALUES (NEW.thread_id, NEW.run_id, NEW.outcome, NEW.usage_armed, \
         NEW.restart_pending, NEW.owed_at); END",
    ] {
        store.exec(statement, vec![]).await.unwrap();
    }
    assert!(store.child_settle_owed(&child).await.is_err());
    r.engine
        .turn_finished(
            &child,
            Some("second-run".into()),
            TurnOutcome::completed(Some("second".into())),
            now_ms(),
        )
        .await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        !r.task(&id).await.status.is_terminal(),
        "N+1 never settles ahead of the owed N"
    );

    store
        .exec("DROP VIEW orch_child_settles", vec![])
        .await
        .unwrap();
    rename(&r, "settles_away", "orch_child_settles").await;
    r.engine.child_settle_drains.lock().unwrap().clear();
    r.engine.tick().await;
    let mut result = String::new();
    for _ in 0..500 {
        result = r.task(&id).await.result.unwrap_or_default();
        if result.contains("second") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let task = r.task(&id).await;
    assert_eq!(task.status, TaskStatus::Completed, "{task:?}");
    let first = result.find("first").expect("the first turn's result");
    let second = result.find("second").expect("the second turn's late reply");
    assert!(first < second, "{result}");
    assert_eq!(task.usage, Some(USAGE), "N's usage, once");
}

/// An owed settle paid after the task already ended (a cancel enforced
/// while it was owed) still adds its turn's usage: the terminal write did
/// not carry it.
#[tokio::test]
async fn an_owed_settle_paid_after_the_task_ended_still_counts_its_usage() {
    let r = repo(true).await;
    let view = r.delegate("look only").await;
    let child = child_of(&view);
    let id = view["taskId"].as_str().unwrap().to_string();
    r.engine
        .child_settle_drains
        .lock()
        .unwrap()
        .insert(child.clone());
    r.finish_inside_a_start(&child, done_with_usage("done"))
        .await;
    let task_id = TaskId::new(&id).unwrap();
    r.engine
        .cancel_task(&ctx("parent"), &task_id, "enough")
        .await
        .unwrap();
    assert!(
        r.task(&id).await.status.is_terminal(),
        "the cancel ended it"
    );
    assert_eq!(r.task(&id).await.usage, None);

    r.engine.child_settle_drains.lock().unwrap().clear();
    r.engine.tick().await;
    assert!(!r.engine.store().child_settle_owed(&child).await.unwrap());
    assert_eq!(r.task(&id).await.usage, Some(USAGE), "counted once");
    r.engine.tick().await;
    assert_eq!(r.task(&id).await.usage, Some(USAGE), "paid once");
}

/// The hold cannot be read at a child's turn end: the turn end still
/// settles the child's task (as not resumed) instead of stopping there.
#[tokio::test]
async fn an_unreadable_hold_at_a_turn_end_still_settles_the_child() {
    let r = repo(true).await;
    let view = r.delegate("look only").await;
    let child = child_of(&view);
    let id = view["taskId"].as_str().unwrap().to_string();
    rename(&r, "orch_holds", "holds_away").await;
    r.engine
        .turn_finished(&child, None, done_with_usage("done"), now_ms())
        .await;
    rename(&r, "holds_away", "orch_holds").await;
    let task = r.wait_status(&id, TaskStatus::Completed).await;
    assert_eq!(task.status, TaskStatus::Completed, "{task:?}");
}

/// A drain that finds another drain of the child running, or the child
/// running again, is a deferral: the tick's back-off never grows for it.
#[tokio::test]
async fn a_busy_drain_is_a_deferral_not_a_failure() {
    use crate::child_settle::Drained;
    use crate::wake_backoff::WakePath;

    let r = repo(true).await;
    let view = r.delegate("look only").await;
    let child = child_of(&view);
    r.engine
        .child_settle_drains
        .lock()
        .unwrap()
        .insert(child.clone());
    r.finish_inside_a_start(&child, done_with_usage("done"))
        .await;
    assert_eq!(
        r.engine.drain_child_settles(&child).await.unwrap(),
        Drained::Busy
    );
    for _ in 0..3 {
        r.engine.tick().await;
        assert!(
            r.engine.wake_backoff.ready(&child, WakePath::ChildSettle),
            "a busy drain never backs the child off"
        );
    }
    r.engine.child_settle_drains.lock().unwrap().clear();
    assert_eq!(
        r.engine.drain_child_settles(&child).await.unwrap(),
        Drained::Clear
    );
}

#[path = "child_settle_once.rs"]
mod once;
