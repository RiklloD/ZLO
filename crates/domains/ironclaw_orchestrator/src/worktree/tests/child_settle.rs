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
