//! Which threads a start looks at for a title: one query tells, so a start
//! with nothing to do reads nothing else.

use super::*;
use crate::inbox::SavedTitle;
use crate::model::{TurnLogId, TurnLogRecord};
use crate::profiles::ProfileOwner;

#[tokio::test]
async fn only_threads_whose_latest_reply_has_no_title_are_due() {
    let h = harness().await;
    let store = h.engine.store();
    let owner = ProfileOwner::from(&scope());
    // Name, replies, title count (`None`: no title; `Some(None)`: a title
    // saved without a count), end of the last reply.
    let threads: [(&str, i64, Option<Option<i64>>, i64); 8] = [
        ("untitled", 1, None, 100),
        ("uncounted", 2, Some(None), 200),
        ("moved-on", 4, Some(Some(1)), 300),
        ("fresh", 3, Some(Some(1)), 400),
        // The model was asked at the first reply and gave nothing.
        ("asked", 1, Some(Some(-1)), 500),
        ("old", 1, None, 50),
        ("child", 1, None, 600),
        ("silent", 0, None, 0),
    ];
    for (name, replies, title, last) in threads {
        let id = tid(name);
        h.engine.ensure_thread(&id, &scope(), None).await.unwrap();
        for n in 0..replies {
            // A replayed journal frame logs the same run again.
            for _ in 0..2 {
                let turn = TurnLogRecord {
                    id: TurnLogId::generate(),
                    thread_id: id.clone(),
                    run_id: Some(format!("{name}-{n}")),
                    status: TurnEndStatus::Completed,
                    started_at: None,
                    ended_at: last,
                    usage: None,
                    error: None,
                };
                store.insert_turn_log(&turn).await.unwrap();
            }
        }
        if let Some(replies) = title {
            let title = SavedTitle {
                title: name.into(),
                replies,
            };
            let saved = store.inbox_set_title(&owner, &id, &title, None, 1).await;
            assert!(saved.unwrap());
        }
    }
    store
        .exec(
            "INSERT INTO orch_tasks (id, parent_thread, child_thread, root_thread, depth, title, \
             role, runtime_id, prompt, status, created_at) \
             VALUES ('k', 'untitled', 'child', 'untitled', 1, 't', 'worker', 'r', 'p', 'done', 1)",
            vec![],
        )
        .await
        .unwrap();
    let due = store.threads_due_a_title(100, 3).await.unwrap();
    let due: Vec<_> = due.iter().map(|id| id.as_str()).collect();
    assert_eq!(due, ["moved-on", "uncounted", "untitled"], "latest first");
}
