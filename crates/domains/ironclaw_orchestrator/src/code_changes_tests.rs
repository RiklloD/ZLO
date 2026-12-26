//! What a turn changed, over real temporary repositories: driven by the
//! turn's own start and end, read as a client reads it.

use std::time::Duration;

use ironclaw_product_contracts::mission::OutcomeSource;
use ironclaw_product_contracts::thread_repo::{GitDiffScope, ThreadGitAction, ThreadGitRead};

use super::*;
use crate::model::now_ms;
use crate::outcomes::OutcomeRecord;
use crate::repo_tests::{Fixture, GIT, fixture, sh};
use crate::runtime::{TurnEventSink, TurnOutcome};
use crate::tests::scope;

/// A turn begins, and what it works on is remembered.
async fn begins(f: &Fixture, thread: &ThreadRecord, run: &str) {
    let id = &thread.thread_id;
    let now = now_ms();
    f.engine.turn_started(id, Some(run.into()), now).await;
    for _ in 0..500 {
        let looking = matches!(
            f.engine.code_watch().turns.get(id),
            Some(Watched::Looking(_))
        );
        if !looking {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("still looking at the repository");
}

/// It ends, and its result is told: what it changed, as the map has it.
async fn ends(f: &Fixture, thread: &ThreadRecord, run: &str) -> Option<CodeChange> {
    let id = &thread.thread_id;
    let done = TurnOutcome::completed(Some("Done.".into()));
    let at = now_ms();
    f.engine.turn_finished(id, Some(run.into()), done, at).await;
    f.engine.code_settled(id).await;
    let line = OutcomeRecord {
        thread_id: id.clone(),
        run_id: run.into(),
        text: "Done.".into(),
        source: OutcomeSource::Excerpt,
        created_at: at,
        made: None,
        changed: None,
        next: Vec::new(),
    };
    assert!(f.engine.store().record_outcome(&line).await.unwrap());
    let latest = f.engine.store().latest_outcome(id).await.unwrap();
    latest.unwrap().changed
}

async fn patch(f: &Fixture, thread: &ThreadRecord) -> GitPatchView {
    let read = ThreadGitRead::Diff {
        scope: GitDiffScope::Result,
        path: None,
    };
    serde_json::from_value(f.engine.thread_git(thread, read).await.unwrap()).unwrap()
}

fn put(f: &Fixture, name: &str, text: &str) {
    let path = f.repo.join(name);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn change(files: u32, added: u32, removed: u32) -> Option<CodeChange> {
    Some(CodeChange {
        files,
        added,
        removed,
        mixed: false,
        undone: false,
    })
}

/// Its commits, its uncommitted edits and its new files count; what lay
/// about uncommitted before it, and what holds secrets, does not.
#[tokio::test]
async fn a_result_says_what_its_turn_changed_and_no_more() {
    let f = fixture(false).await;
    put(&f, "b.txt", "1\n2\n3\n");
    sh(&f.repo, &format!("git add -A && {GIT} commit -q -m second"));
    put(&f, "a.txt", "the person was at this\n");
    put(&f, "old notes.txt", "not committed\n");
    let index = f.repo.join(".git/index");
    let before = std::fs::read(&index).unwrap();

    begins(&f, &f.thread, "r1").await;
    assert_eq!(
        std::fs::read(&index).unwrap(),
        before,
        "its index is its own"
    );
    assert!(!f.repo.join(".git/index.lock").exists());
    put(&f, "b.txt", "1\ntwo\n3\n");
    sh(
        &f.repo,
        &format!("git add b.txt && {GIT} commit -q -m mine"),
    );
    put(&f, "b.txt", "1\ntwo\n3\n4\n");
    put(&f, "new.txt", "++ a line that looks like a header\nx\n");
    put(&f, ".env", "TOKEN=1\n");
    assert_eq!(ends(&f, &f.thread, "r1").await, change(2, 4, 1));

    let read = patch(&f, &f.thread).await;
    assert!(!read.truncated);
    assert!(read.patch.contains("+two") && read.patch.contains("+x"));
    for others in ["the person", "old notes", "TOKEN"] {
        assert!(!read.patch.contains(others), "{others}: {}", read.patch);
    }

    // It is kept with the result: the folder may be gone.
    std::fs::remove_dir_all(&f.repo).unwrap();
    assert_eq!(patch(&f, &f.thread).await, read);

    // A later turn that changed nothing has nothing to show.
    std::fs::create_dir_all(&f.repo).unwrap();
    begins(&f, &f.thread, "r2").await;
    assert_eq!(ends(&f, &f.thread, "r2").await, None);
    assert_eq!(patch(&f, &f.thread).await, GitPatchView::default());
}

async fn undo(
    f: &Fixture,
    thread: &ThreadRecord,
    again: bool,
) -> std::result::Result<String, String> {
    let action = ThreadGitAction::UndoResult { again };
    let done = f.engine.thread_git_change(thread, action).await;
    let done = done.map_err(|error| error.code().to_string())?;
    Ok(done["note"].as_str().unwrap_or_default().to_string())
}

/// The person takes a change back in one press, committed or not, and puts
/// it back. What they did themselves stays, and the agent hears of it.
#[tokio::test]
async fn what_a_result_changed_is_taken_back_and_put_back() {
    let f = fixture(false).await;
    let read = |name: &str| std::fs::read_to_string(f.repo.join(name)).ok();
    let id = f.thread.thread_id.clone();
    let told = async || f.engine.take_next_message_context(&id).await.unwrap();
    put(&f, "b.txt", "1\n2\n3\n");
    put(&f, "gone.txt", "it was here\n");
    sh(&f.repo, &format!("git add -A && {GIT} commit -q -m second"));
    assert_eq!(
        undo(&f, &f.thread, false).await,
        Err("nothing_changed".into())
    );

    begins(&f, &f.thread, "r1").await;
    put(&f, "b.txt", "1\ntwo\n3\n");
    sh(
        &f.repo,
        &format!("git rm -q gone.txt && {GIT} commit -q -am mine"),
    );
    put(&f, "docs/new.txt", "x");
    let latest = async || f.engine.store().latest_outcome(&id).await.unwrap().unwrap();
    let was = ends(&f, &f.thread, "r1").await.unwrap();
    assert!(!was.undone);
    // The person went on elsewhere.
    put(&f, "a.txt", "the person was at this\n");
    assert_eq!(undo(&f, &f.thread, true).await, Err("already_so".into()));
    assert_eq!(
        undo(&f, &f.thread, false).await.unwrap(),
        "3 files are as before."
    );
    assert_eq!(read("b.txt").as_deref(), Some("1\n2\n3\n"));
    assert_eq!(read("gone.txt").as_deref(), Some("it was here\n"));
    assert_eq!(read("docs/new.txt"), None);
    assert_eq!(read("a.txt").as_deref(), Some("the person was at this\n"));
    assert!(latest().await.changed.unwrap().undone);
    assert_eq!(undo(&f, &f.thread, false).await, Err("already_so".into()));

    // It is put back before the agent heard a word of it: nothing to say.
    assert_eq!(
        undo(&f, &f.thread, true).await.unwrap(),
        "3 files are changed again."
    );
    assert_eq!(read("b.txt").as_deref(), Some("1\ntwo\n3\n"));
    assert_eq!(
        (read("gone.txt"), read("docs/new.txt")),
        (None, Some("x".into()))
    );
    assert!(!latest().await.changed.unwrap().undone);
    assert_eq!(told().await, None);

    undo(&f, &f.thread, false).await.unwrap();
    let note = told().await.unwrap();
    assert!(
        note.contains("took back what your last result changed"),
        "{note}"
    );
    let sent = format!("{note}{}Numbers, please.", crate::handoff::HANDOFF_SEP);
    let shown = crate::handoff::strip_context(&sent);
    assert_eq!(shown, Some("Numbers, please."), "not shown as their words");
    undo(&f, &f.thread, true).await.unwrap();
    assert!(told().await.unwrap().contains("put back"));
}

/// Where it does not fit any more, nothing is touched: not half of it, and
/// not under the hands of an agent.
#[tokio::test]
async fn a_change_that_was_built_on_is_not_taken_back() {
    let f = fixture(false).await;
    put(&f, "b.txt", "1\n2\n3\n");
    sh(&f.repo, &format!("git add -A && {GIT} commit -q -m second"));
    begins(&f, &f.thread, "r1").await;
    put(&f, "b.txt", "1\ntwo\n3\n");
    put(&f, "new.txt", "x\n");
    ends(&f, &f.thread, "r1").await;

    begins(&f, &f.thread, "r2").await;
    assert_eq!(undo(&f, &f.thread, false).await, Err("folder_busy".into()));
    let done = TurnOutcome::completed(None);
    let at = now_ms();
    f.engine
        .turn_finished(&f.thread.thread_id, Some("r2".into()), done, at)
        .await;
    f.engine.code_settled(&f.thread.thread_id).await;

    put(&f, "b.txt", "1\nzwei\n3\n");
    assert_eq!(
        undo(&f, &f.thread, false).await,
        Err("changed_since".into())
    );
    assert!(f.repo.join("new.txt").exists(), "all of it, or nothing");
    assert_eq!(
        std::fs::read_to_string(f.repo.join("b.txt")).unwrap(),
        "1\nzwei\n3\n"
    );
    let latest = f
        .engine
        .store()
        .latest_outcome(&f.thread.thread_id)
        .await
        .unwrap();
    assert!(!latest.unwrap().changed.unwrap().undone);
}

/// Work that was only brought in is not the turn's: a pull, or another
/// branch it went to.
#[tokio::test]
async fn what_was_only_brought_in_is_not_its_work() {
    let f = fixture(false).await;
    let old = "GIT_COMMITTER_DATE='2024-01-01T10:00:00Z' GIT_AUTHOR_DATE='2024-01-01T10:00:00Z'";
    sh(&f.repo, "git checkout -q -b theirs");
    put(&f, "theirs.txt", "a\nb\nc\n");
    sh(
        &f.repo,
        &format!("git add -A && {old} {GIT} commit -q -m theirs"),
    );
    sh(&f.repo, "git checkout -q main");

    begins(&f, &f.thread, "r1").await;
    sh(&f.repo, "git merge -q --ff-only theirs");
    put(&f, "a.txt", "one\nmore\n");
    sh(&f.repo, &format!("{GIT} commit -q -am mine"));
    assert_eq!(ends(&f, &f.thread, "r1").await, change(1, 1, 0));
    assert!(!patch(&f, &f.thread).await.patch.contains("theirs.txt"));

    begins(&f, &f.thread, "r2").await;
    sh(&f.repo, "git checkout -q theirs");
    assert_eq!(ends(&f, &f.thread, "r2").await, None);
}

/// Two at work in one folder: each result says it may not be all its own.
#[tokio::test]
async fn a_shared_folder_is_said() {
    let f = fixture(false).await;
    let other = ThreadId::new("other").unwrap();
    let other = f
        .engine
        .ensure_thread(&other, &scope(), None)
        .await
        .unwrap();
    begins(&f, &f.thread, "r1").await;
    begins(&f, &other, "r2").await;
    put(&f, "a.txt", "two\n");
    let mixed = Some(CodeChange {
        files: 1,
        added: 1,
        removed: 1,
        mixed: true,
        undone: false,
    });
    assert_eq!(ends(&f, &f.thread, "r1").await, mixed);
    assert_eq!(ends(&f, &other, "r2").await, mixed);

    // Alone again.
    begins(&f, &f.thread, "r3").await;
    put(&f, "a.txt", "three\n");
    assert_eq!(ends(&f, &f.thread, "r3").await, change(1, 1, 1));
}

#[test]
fn counts_are_read_from_git() {
    let out = "3\t1\tsrc/a.rs\x00-\t-\tlogo.png\x002\t0\t\x00old name\x00new name\x00";
    assert_eq!(numstat(out), (3, 5, 1));
    assert_eq!(numstat(""), (0, 0, 0));
}
