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
