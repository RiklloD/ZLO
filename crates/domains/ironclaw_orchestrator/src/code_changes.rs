//! What a turn changed in the code it works on (`orch_code_changes`): how
//! many files and lines, and the change itself, so a person who comes back
//! sees what was done to their code and not only what was said of it.
//!
//! When a turn begins, the repository is remembered as it stands: its HEAD,
//! the working tree with what was not committed yet (`git stash create` on a
//! copy of the index, so the repository's own index and its lock are never
//! touched while the agent begins), and the new files that were there. When
//! the turn ends, what differs is written down as a patch. It is kept with
//! the turn, so it can still be read once the folder has gone on, the branch
//! was merged or the worktree is gone. Rows are never deleted; a change the person
//! takes back (`crate::code_undo`) stays, and says so.
//!
//! Commits that were only fetched, merged fast-forward or checked out during
//! the turn are not its work: the comparison then starts at the newest commit
//! that is older than the turn. Files that hold secrets are left out, and a
//! turn that shared its folder with another one says so.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex as StdMutex;

use ironclaw_host_api::ids::ThreadId;
use ironclaw_product_contracts::mission::CodeChange;
use ironclaw_product_contracts::thread_repo::GitPatchView;
use libsql::Value;
use tokio::sync::watch;

use crate::engine::Engine;
use crate::error::OrchestratorError;
use crate::model::{Millis, ThreadRecord};
use crate::repo::Repo;
use crate::store::{Cols, Store, s};
use crate::worktree::CommitId;

type Result<T> = std::result::Result<T, OrchestratorError>;

/// The most of one change that is kept to be read.
const PATCH_BYTES: usize = 1024 * 1024;
/// A turn that changed more files than this checked something out or
/// generated it: that is no change a person reads.
const FILES_MAX: u32 = 2_000;
/// How long a result waits for its change to be written down.
const SETTLED_WITHIN: std::time::Duration = std::time::Duration::from_secs(20);

pub(crate) const CODE_CHANGES_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS orch_code_changes (
  thread_id TEXT NOT NULL,
  run_id TEXT NOT NULL,
  files INTEGER NOT NULL,
  added INTEGER NOT NULL,
  removed INTEGER NOT NULL,
  mixed INTEGER NOT NULL,
  created_at INTEGER NOT NULL,
  cut INTEGER NOT NULL,
  patch TEXT NOT NULL,
  undone_at INTEGER,
  PRIMARY KEY (thread_id, run_id)
);
"#;

/// The repository as it stood when a turn began.
#[derive(Debug, Clone)]
pub(crate) struct Base {
    root: PathBuf,
    head: CommitId,
    /// What HEAD and the uncommitted changes were, as a commit.
    tree: CommitId,
    untracked: HashSet<String>,
    at: Millis,
    /// Another turn worked in the same folder meanwhile.
    mixed: bool,
}

enum Watched {
    /// Being remembered, for the turn with this number.
    Looking(u64),
    Known(Base),
}

/// The turns whose code is watched.
#[derive(Default)]
pub(crate) struct CodeWatch {
    count: u64,
    turns: HashMap<ThreadId, Watched>,
    /// Ends that are being written down; the sender is dropped when done.
    settling: HashMap<ThreadId, watch::Receiver<()>>,
}

pub(crate) type CodeWatches = StdMutex<CodeWatch>;

/// Lines added and removed by the tracked part, from `--numstat -z`, and its
/// files. A binary file counts as a file without lines.
pub(crate) fn numstat(out: &str) -> (u32, u32, u32) {
    let (mut files, mut added, mut removed) = (0u32, 0u32, 0u32);
    let mut parts = out.split('\0');
    while let Some(entry) = parts.next() {
        let mut fields = entry.splitn(3, '\t');
        let (Some(plus), Some(minus), Some(path)) = (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        if path.is_empty() {
            // A rename: its two names follow.
            parts.next();
            parts.next();
        }
        files += 1;
        added = added.saturating_add(plus.parse().unwrap_or(0)); // silent-ok: "-" for a binary file
        removed = removed.saturating_add(minus.parse().unwrap_or(0)); // silent-ok: "-" for a binary file
    }
    (files, added, removed)
}

/// Lines of the new files in `patch`: patches against nothing only add.
fn lines_added(patch: &str) -> u32 {
    let mut in_hunk = false;
    let mut n = 0u32;
    for line in patch.lines() {
        if line.starts_with("diff --git ") {
            in_hunk = false;
        } else if line.starts_with("@@ ") {
            in_hunk = true;
        } else if in_hunk && line.starts_with('+') {
            n = n.saturating_add(1);
        }
    }
    n
}

impl Repo<'_> {
    /// The repository as it stands, for the turn that begins at `at`.
    async fn base(&self, at: Millis) -> Result<Base> {
        let head = self.head().await?;
        let tree = self.as_commit(&head).await?;
        let (untracked, over) = self.untracked().await?;
        if over {
            return Err(OrchestratorError::request(
                "too_many_files",
                "This repository has too many untracked files to watch.",
            ));
        }
        Ok(Base {
            root: self.root.clone(),
            head,
            tree,
            untracked,
            at,
            mixed: false,
        })
    }

    async fn head(&self) -> Result<CommitId> {
        let head = self.small(&["rev-parse", "--verify", "HEAD"]).await?;
        CommitId::new(head.trim())
    }

    /// The working tree as a commit, made on a copy of the index.
    async fn as_commit(&self, head: &CommitId) -> Result<CommitId> {
        let index = self.small(&["rev-parse", "--git-path", "index"]).await?;
        let index = self.root.join(index.trim());
        let copy = std::env::temp_dir().join(format!("zlo-watch-{}", uuid::Uuid::new_v4()));
        let to = copy.clone();
        let copied = tokio::task::spawn_blocking(move || copy_index(&index, &to)).await;
        let made = match copied {
            Ok(Ok(())) => {
                self.git
                    .capture_with_index(&self.root, Some(&copy), &["stash", "create"], 4 * 1024)
                    .await
            }
            Ok(Err(error)) => Err(OrchestratorError::Store(format!("copy the index: {error}"))),
            Err(error) => Err(OrchestratorError::Store(format!("copy the index: {error}"))),
        };
        if let Err(error) = tokio::fs::remove_file(&copy).await
            && error.kind() != std::io::ErrorKind::NotFound
        {
            tracing::debug!(%error, "scratch index not removed");
        }
        let made = made?;
        if !made.success() {
            return Err(OrchestratorError::request("git_failed", made.stderr));
        }
        let text = made.text();
        match text.trim() {
            // Nothing is uncommitted.
            "" => Ok(head.clone()),
            tree => CommitId::new(tree),
        }
    }

    /// Where the comparison for a turn that began at `base` starts.
    async fn since(&self, base: &Base) -> Result<CommitId> {
        let head = self.head().await?;
        if head == base.head {
            return Ok(base.tree.clone());
        }
        let line = self
            .small(&["rev-list", "-500", "--first-parent", "--timestamp", "HEAD"])
            .await?;
        let began = base.at.div_euclid(1000);
        for commit in line.lines() {
            let Some((time, id)) = commit.split_once(' ') else {
                continue;
            };
            if id == base.head.as_str() {
                break;
            }
            if time.parse::<i64>().is_ok_and(|time| time < began) {
                // Something else was checked out, or came from elsewhere.
                return CommitId::new(id);
            }
        }
        Ok(base.tree.clone())
    }

    /// What differs from `base` now; none when nothing does.
    async fn changed_since(&self, base: &Base) -> Result<Option<(CodeChange, GitPatchView)>> {
        let from = self.since(base).await?;
        let spec = |first: &[&str]| -> Vec<String> {
            let secrets = crate::peer_workspace::SECRET_EXCLUDES.iter();
            let all = first.iter().chain(&["--", "."]).chain(secrets);
            all.map(|arg| (*arg).to_string()).collect()
        };
        let read = |args: Vec<String>, max: usize| async move {
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            self.git.capture_ok(&self.root, &args, max).await
        };
        let diff = [
            "--no-optional-locks",
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "-M",
        ];
        let stat = [&diff[..], &["--numstat", "-z", from.as_str()]].concat();
        let stat = read(spec(&stat), PATCH_BYTES).await?;
        let (mut files, mut added, removed) = numstat(&stat.text());
        let others = ["ls-files", "--others", "--exclude-standard", "-z"];
        let now = read(spec(&others), PATCH_BYTES).await?;
        let mut new: Vec<String> = now
            .text()
            .split('\0')
            .filter(|p| !p.is_empty() && !base.untracked.contains(*p))
            .map(str::to_string)
            .collect();
        new.sort();
        let count = u32::try_from(new.len()).unwrap_or(u32::MAX);
        files = files.saturating_add(count);
        if files == 0 || files > FILES_MAX {
            return Ok(None);
        }
        let whole = [&diff[..], &[from.as_str()]].concat();
        let whole = read(spec(&whole), PATCH_BYTES).await?;
        let (mut patch, mut truncated) = crate::repo::patch_of(&whole);
        let room = PATCH_BYTES.saturating_sub(patch.len());
        let fresh = self.new_files_patch(&new, room).await?;
        added = added.saturating_add(lines_added(&fresh.patch));
        patch.push_str(&fresh.patch);
        truncated |= fresh.truncated;
        let change = CodeChange {
            files,
            added,
            removed,
            mixed: base.mixed,
            undone: false,
        };
        Ok(Some((change, GitPatchView { patch, truncated })))
    }
}

/// Copy an index with its time: git trusts an entry by whether it is older
/// than the index that names it.
fn copy_index(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::copy(from, to)?;
    let changed = std::fs::metadata(from)?.modified()?;
    std::fs::File::options()
        .write(true)
        .open(to)?
        .set_modified(changed)
}

impl Engine {
    fn code_watch(&self) -> std::sync::MutexGuard<'_, CodeWatch> {
        self.code_watch
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// A turn of `thread` begins: remember the code it works on, beside it.
    pub(crate) fn watch_code(&self, thread: &ThreadRecord, at: Millis) {
        let Some(engine) = self.me.upgrade() else {
            return;
        };
        if self.worktree_host.get().is_none() {
            return;
        }
        let number = {
            let mut watch = self.code_watch();
            watch.count += 1;
            let number = watch.count;
            // One that runs on (a restart names its run again) keeps the
            // beginning it has.
            if watch.turns.contains_key(&thread.thread_id) {
                return;
            }
            let looking = Watched::Looking(number);
            watch.turns.insert(thread.thread_id.clone(), looking);
            number
        };
        let thread = thread.clone();
        tokio::spawn(async move {
            let base = async { engine.thread_repo(&thread).await?.base(at).await }.await;
            let mut watch = engine.code_watch();
            let still = matches!(
                watch.turns.get(&thread.thread_id),
                Some(Watched::Looking(n)) if *n == number
            );
            if !still {
                return; // It ended meanwhile.
            }
            match base {
                Ok(mut base) => {
                    for other in watch.turns.values_mut() {
                        if let Watched::Known(other) = other
                            && other.root == base.root
                        {
                            other.mixed = true;
                            base.mixed = true;
                        }
                    }
                    let known = Watched::Known(base);
                    watch.turns.insert(thread.thread_id.clone(), known);
                }
                Err(error) => {
                    // Most often: it works in no repository.
                    tracing::debug!(%error, thread_id = %thread.thread_id, "code not watched");
                    watch.turns.remove(&thread.thread_id);
                }
            }
        });
    }

    /// The turn `run_id` of `thread` ended: write down what it changed,
    /// beside what follows from its end. [`Self::code_settled`] waits for it.
    pub(crate) fn settle_code(&self, thread: &ThreadRecord, run_id: String, at: Millis) {
        let Some(engine) = self.me.upgrade() else {
            return;
        };
        let done = {
            let mut watch = self.code_watch();
            let Some(Watched::Known(base)) = watch.turns.remove(&thread.thread_id) else {
                return;
            };
            let (done, waits) = watch::channel(());
            watch.settling.insert(thread.thread_id.clone(), waits);
            (done, base)
        };
        let thread = thread.clone();
        tokio::spawn(async move {
            let (done, base) = done;
            let kept = async {
                let repo = engine.thread_repo(&thread).await?;
                if repo.root != base.root {
                    return Ok(false); // It works somewhere else now.
                }
                let Some((change, patch)) = repo.changed_since(&base).await? else {
                    return Ok(false);
                };
                let store = &engine.store;
                store
                    .keep_change(&thread.thread_id, &run_id, change, &patch, at)
                    .await
            }
            .await;
            if let Err::<bool, OrchestratorError>(error) = kept {
                tracing::debug!(%error, thread_id = %thread.thread_id, "a turn's change not kept");
            }
            let mut watch = engine.code_watch();
            let mine = |waits: &watch::Receiver<()>| waits.same_channel(&done.subscribe());
            if watch.settling.get(&thread.thread_id).is_some_and(mine) {
                watch.settling.remove(&thread.thread_id);
            }
        });
    }

    /// Whether a turn is at work in the repository at `root`.
    pub(crate) fn is_worked_in(&self, root: &Path) -> bool {
        let watch = self.code_watch();
        let mut turns = watch.turns.values();
        turns.any(|turn| matches!(turn, Watched::Known(base) if base.root == root))
    }

    /// Wait until what the last turn of `thread` changed is written down,
    /// for no longer than a result can wait.
    pub async fn code_settled(&self, thread: &ThreadId) {
        let waits = self.code_watch().settling.get(thread).cloned();
        if let Some(mut waits) = waits {
            // Closed when it is done; nothing is ever sent.
            let done = async { while waits.changed().await.is_ok() {} };
            if tokio::time::timeout(SETTLED_WITHIN, done).await.is_err() {
                tracing::debug!(thread_id = %thread, "a result did not wait for its change");
            }
        }
    }
}

impl Store {
    /// Keep what the turn `run_id` of `thread` changed; the first one stays.
    pub async fn keep_change(
        &self,
        thread: &ThreadId,
        run_id: &str,
        change: CodeChange,
        patch: &GitPatchView,
        at: Millis,
    ) -> Result<bool> {
        let n = |n: u32| Value::Integer(i64::from(n));
        let written = self
            .exec(
                "INSERT OR IGNORE INTO orch_code_changes \
                 (thread_id, run_id, files, added, removed, mixed, created_at, cut, patch) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                vec![
                    s(thread.as_str()),
                    s(run_id),
                    n(change.files),
                    n(change.added),
                    n(change.removed),
                    n(u32::from(change.mixed)),
                    Value::Integer(at),
                    n(u32::from(patch.truncated)),
                    s(&patch.patch),
                ],
            )
            .await?;
        Ok(written > 0)
    }

    /// What the turn of `thread`'s latest result changed, to be read.
    pub(crate) async fn change_of_result(&self, thread: &ThreadId) -> Result<Option<GitPatchView>> {
        let Some(latest) = self.latest_outcome(thread).await? else {
            return Ok(None);
        };
        self.row(
            "SELECT patch, cut FROM orch_code_changes WHERE thread_id = ?1 AND run_id = ?2",
            vec![s(thread.as_str()), s(&latest.run_id)],
            |r| {
                let mut c = Cols::new(r);
                Ok(GitPatchView {
                    patch: c.text()?,
                    truncated: c.int()? != 0,
                })
            },
        )
        .await
    }
}

#[cfg(test)]
#[path = "code_changes_tests.rs"]
mod tests;
