//! The driver's admission and teardown, through the runtime.

use std::sync::Arc;

use ironclaw_host_api::ids::ThreadId;

use super::{CodexConfig, CodexRuntime};
use crate::slot::PrepGate;
use crate::slot::test_support::{Recorder, marker_host, stop_before_launch};

fn runtime(dir: &std::path::Path, recorder: &Arc<Recorder>) -> (CodexRuntime, std::path::PathBuf) {
    let (binary, marker) = marker_host(dir);
    let config = CodexConfig {
        runtime_id: "codex".into(),
        display_name: "Codex CLI".into(),
        binary,
        work_dir: dir.join("work"),
        state_dir: dir.join("state"),
        login_file: dir.join("auth.json"),
        reasoning_effort: None,
    };
    let rt = CodexRuntime::new(config, recorder.sink(), None).unwrap();
    (rt, marker)
}

/// A Stop that lands while the turn prepares (no app-server yet) ends it
/// `Cancelled`, and `codex app-server` is never launched.
#[tokio::test]
async fn stop_while_the_turn_prepares_never_launches_the_server() {
    let dir = tempfile::tempdir().unwrap();
    let recorder = Arc::new(Recorder::default());
    let (mut rt, marker) = runtime(dir.path(), &recorder);
    let gate = Arc::new(PrepGate::default());
    rt.prep_gate = Some(Arc::clone(&gate));
    stop_before_launch(Arc::new(rt), gate, recorder, &marker).await;
}

/// One holder per session, and only a compaction yields: a turn or a review
/// keeps the session against every newcomer, while a compaction (asked for
/// now, or idle) is stopped and waited for by the next turn or action.
#[tokio::test]
async fn a_turn_keeps_the_session_and_a_compaction_yields_it() {
    let dir = tempfile::tempdir().unwrap();
    let recorder = Arc::new(Recorder::default());
    let (rt, _marker) = runtime(dir.path(), &recorder);
    let rt = Arc::new(rt);
    let thread = ThreadId::new("t").unwrap();

    // A turn still preparing (nothing published) already holds the session.
    let turn = rt.admit(&thread, false).await.unwrap();
    assert!(rt.admit(&thread, false).await.is_none(), "second turn");
    assert!(rt.admit(&thread, true).await.is_none(), "compaction");
    drop(turn);

    // A running compaction: it ends when preempted, then frees the session.
    let claim = rt.admit(&thread, true).await.unwrap();
    assert!(
        rt.turn(&thread, |_| ()).is_none(),
        "a compaction is no turn"
    );
    let (id, mut cancelled, done) = rt.compactor.begin(&thread);
    let compaction = tokio::spawn({
        let (rt, thread) = (Arc::clone(&rt), thread.clone());
        async move {
            cancelled.wait_for(|c| *c).await.unwrap();
            drop(claim);
            rt.compactor.finish(&thread, id);
            done.send(true).unwrap();
        }
    });
    let turn = rt.admit(&thread, false).await;
    assert!(turn.is_some(), "the compaction did not yield");
    compaction.await.unwrap();
    assert!(rt.admit(&thread, true).await.is_none(), "the turn yielded");
}
