//! Store transactions: a statement's error is what the caller gets, even
//! when rolling back after it fails too.

use crate::tests::harness;

/// The statement fails after the transaction was already ended (a
/// `ROLLBACK` statement before it), so the rollback after it fails too:
/// the caller still gets the statement's own error, not the rollback's.
#[tokio::test]
async fn a_failed_statement_keeps_its_error_when_the_rollback_fails() {
    let h = harness().await;
    let store = h.engine.store();
    store
        .exec("CREATE TABLE t (v INTEGER)", vec![])
        .await
        .unwrap();
    let broken = || {
        vec![
            ("ROLLBACK".to_string(), vec![]),
            ("INSERT INTO no_such_table VALUES (1)".to_string(), vec![]),
        ]
    };
    let error = store
        .tx_when(("INSERT INTO t VALUES (1)".into(), vec![]), broken())
        .await
        .unwrap_err();
    assert!(error.to_string().contains("no_such_table"), "{error}");
    let error = store.tx(broken()).await.unwrap_err();
    assert!(error.to_string().contains("no_such_table"), "{error}");
}

mod end_turn {
    use serde_json::json;

    use crate::model::*;
    use crate::runtime::{TurnEndStatus, TurnEventSink, TurnOutcome};
    use crate::tests::{harness, scope, tid};

    fn completed() -> TurnOutcome {
        TurnOutcome::ended(TurnEndStatus::Completed, None)
    }

    /// The last of the three writes fails: none of them lands, so the turn
    /// is still running with its marker and the same end can be reported
    /// again (before, the log row alone made the run unstartable and the
    /// thread stayed running for good).
    #[tokio::test]
    async fn a_failed_turn_end_writes_nothing_and_can_be_reported_again() {
        let h = harness().await;
        let store = h.engine.store();
        let a = tid("a");
        h.engine.ensure_thread(&a, &scope(), None).await.unwrap();
        let detail = json!({"run_id": "r1"});
        assert!(
            store
                .start_turn(&a, Some("r1"), now_ms(), &h.engine.instance_id, &detail)
                .await
                .unwrap()
        );
        let marker = store.live_work().await.unwrap();
        store
            .exec(
                "CREATE TRIGGER fail_marker BEFORE DELETE ON orch_live_work \
                 BEGIN SELECT RAISE(ABORT, 'simulated failure'); END",
                vec![],
            )
            .await
            .unwrap();

        h.engine
            .turn_finished(&a, Some("r1".into()), completed(), now_ms())
            .await;
        assert!(store.turn_log(&a, 10).await.unwrap().is_empty());
        let thread = store.thread(&a).await.unwrap().unwrap();
        assert!(thread.is_running());
        assert_eq!(thread.active_run_id.as_deref(), Some("r1"));
        assert_eq!(store.live_work().await.unwrap(), marker);

        store
            .exec("DROP TRIGGER fail_marker", vec![])
            .await
            .unwrap();
        h.engine
            .turn_finished(&a, Some("r1".into()), completed(), now_ms())
            .await;
        assert_eq!(store.turn_log(&a, 10).await.unwrap().len(), 1);
        let thread = store.thread(&a).await.unwrap().unwrap();
        assert!(!thread.is_running());
        assert_eq!(thread.active_run_id, None);
        assert!(store.live_work().await.unwrap().is_empty());
    }

    /// Run r1's end arrives after r2 started: r2 keeps running with its
    /// marker (boot recovery would otherwise never find a crashed r2).
    #[tokio::test]
    async fn a_late_end_of_an_older_run_keeps_the_newer_runs_marker() {
        let h = harness().await;
        let store = h.engine.store();
        let a = tid("a");
        h.engine.ensure_thread(&a, &scope(), None).await.unwrap();
        for run in ["r1", "r2"] {
            let detail = json!({"run_id": run});
            assert!(
                store
                    .start_turn(&a, Some(run), now_ms(), &h.engine.instance_id, &detail)
                    .await
                    .unwrap()
            );
        }
        let marker = store.live_work().await.unwrap();
        assert_eq!(marker[0].detail["run_id"], "r2");

        h.engine
            .turn_finished(&a, Some("r1".into()), completed(), now_ms())
            .await;
        let log = store.turn_log(&a, 10).await.unwrap();
        assert_eq!(log.len(), 1, "the late end is still logged");
        assert_eq!(log[0].run_id.as_deref(), Some("r1"));
        let thread = store.thread(&a).await.unwrap().unwrap();
        assert!(thread.is_running());
        assert_eq!(thread.active_run_id.as_deref(), Some("r2"));
        assert_eq!(store.live_work().await.unwrap(), marker);

        h.engine
            .turn_finished(&a, Some("r2".into()), completed(), now_ms())
            .await;
        assert!(!store.thread(&a).await.unwrap().unwrap().is_running());
        assert!(store.live_work().await.unwrap().is_empty());
    }

    /// Markers that name no run (older rows, run-less turns) or hold an
    /// unreadable detail still go with their thread's end.
    #[tokio::test]
    async fn a_marker_without_a_run_goes_with_its_threads_end() {
        let h = harness().await;
        let store = h.engine.store();
        for (name, detail) in [("null", json!({"run_id": null})), ("none", json!({}))] {
            let thread = tid(name);
            h.engine
                .ensure_thread(&thread, &scope(), None)
                .await
                .unwrap();
            store
                .start_turn(&thread, Some("r1"), now_ms(), "any", &detail)
                .await
                .unwrap();
        }
        let broken = tid("broken");
        h.engine
            .ensure_thread(&broken, &scope(), None)
            .await
            .unwrap();
        store
            .set_turn_running(&broken, Some("r1"), now_ms())
            .await
            .unwrap();
        store
            .exec(
                "INSERT INTO orch_live_work VALUES ('broken', 'any', 'not json', 1)",
                vec![],
            )
            .await
            .unwrap();
        for name in ["null", "none", "broken"] {
            h.engine
                .turn_finished(&tid(name), Some("r1".into()), completed(), now_ms())
                .await;
            assert!(
                !store
                    .thread(&tid(name))
                    .await
                    .unwrap()
                    .unwrap()
                    .is_running()
            );
        }
        let left = store.live_work().await;
        let left = left.map(|rows| rows.len());
        assert!(matches!(left, Ok(0)), "{left:?}");
    }
}
