//! Engine operations over worktrees: create from a thread's folder, settle
//! when a child's task ends, status, and a user thread's own worktree.
//! Merge and removal live in `integrate.rs`, folder resolution and the
//! lifecycle exclusion in `lifecycle.rs`, setup hooks in `hooks.rs`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use ironclaw_host_api::ids::ThreadId;
use serde_json::{Value, json};

use super::git::Git;
use super::hooks::read_hooks;
use super::{
    CommitId, WorktreeBinding, WorktreeBranch, WorktreeHost, WorktreeState, is_placeholder_branch,
    repo_hash, slug, tail,
};
use crate::engine::{Engine, Result};
use crate::error::OrchestratorError;
use crate::model::{TaskId, ThreadRecord, now_ms};
use crate::runtime::TurnRuntime;

/// A checked source for a new worktree.
#[derive(Debug, Clone)]
pub(crate) struct WorktreePlan {
    source_dir: PathBuf,
    repo_root: PathBuf,
    base: CommitId,
}

impl WorktreePlan {
    /// A worktree of `repo_root` at `base` (a folder that came from another
    /// computer, `crate::peer_arrive`), not at a thread folder's HEAD.
    pub(crate) fn at(source_dir: PathBuf, repo_root: PathBuf, base: CommitId) -> Self {
        Self {
            source_dir,
            repo_root,
            base,
        }
    }
}

/// Dirty files listed in a view.
const DIRTY_LIST_MAX: usize = 50;

fn unavailable() -> OrchestratorError {
    OrchestratorError::request(
        "worktree_unavailable",
        "Worktree isolation is not available in this backend. Use isolation='shared'.",
    )
}

/// A runtime that cannot run turns in a thread's worktree.
pub(crate) fn runtime_refused(runtime: &dyn TurnRuntime) -> OrchestratorError {
    OrchestratorError::request(
        "worktree_unavailable",
        format!(
            "Runtime {} cannot run a thread in a worktree, so this thread (which works in one) \
             cannot use it. Pick a target that can (t3_capabilities).",
            runtime.id()
        ),
    )
}

impl Engine {
    /// Turn on worktree isolation (first call wins).
    pub fn set_worktree_host(&self, host: WorktreeHost) {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "first call wins by contract; a later wiring is ignored"
        )]
        let _ = self.worktree_host.set(host);
    }

    pub(super) fn worktree_host(&self) -> Result<&WorktreeHost> {
        self.worktree_host.get().ok_or_else(unavailable)
    }

    /// Check that a worktree can be made for a thread on `runtime` from
    /// `source` (default: `from`'s working folder). Runs before any task
    /// or thread exists, so a refusal starts nothing.
    pub(crate) async fn worktree_preflight(
        &self,
        from: &ThreadRecord,
        source: Option<PathBuf>,
        runtime: &Arc<dyn TurnRuntime>,
    ) -> Result<WorktreePlan> {
        let host = self.worktree_host()?;
        if !runtime.supports_work_dir() {
            return Err(runtime_refused(runtime.as_ref()));
        }
        let source_dir = match source {
            Some(dir) => dir,
            None => self.thread_cwd(from).await?.ok_or_else(|| {
                OrchestratorError::request(
                    "not_a_git_repository",
                    "This thread has no working folder, so a worktree cannot be made from it. \
                     Use isolation='shared'.",
                )
            })?,
        };
        let git = Git::new(host.runner.as_ref());
        let repo_root = git.toplevel(&source_dir).await?;
        let base = git.head(&source_dir).await?;
        Ok(WorktreePlan {
            source_dir,
            repo_root,
            base,
        })
    }

    /// Make the worktree and bind it to `thread`. The source checkout's
    /// setup hooks are snapshotted and, once the person behind `parent`
    /// (else `thread`) approves that exact content, `on_create` runs.
    pub(crate) async fn create_worktree(
        &self,
        thread: &ThreadId,
        plan: &WorktreePlan,
        label: &str,
        parent: Option<ThreadId>,
        task: Option<TaskId>,
    ) -> Result<WorktreeBinding> {
        let host = self.worktree_host()?;
        let git = Git::new(host.runner.as_ref());
        let short: String = uuid::Uuid::new_v4()
            .simple()
            .to_string()
            .chars()
            .take(8)
            .collect();
        let name = format!("{}-{short}", slug(label));
        let branch = WorktreeBranch::new(format!("zlo/{name}"))?;
        let path = host.root.join(repo_hash(&plan.repo_root)).join(&name);
        if let Some(dir) = path.parent() {
            tokio::fs::create_dir_all(dir).await.map_err(|e| {
                OrchestratorError::request(
                    "worktree_unavailable",
                    format!("could not create the worktrees folder: {e}"),
                )
            })?;
        }
        // Read from the source checkout before the child can touch anything.
        let repo_id = git.repo_identity(&plan.repo_root).await?;
        let (hooks, unreadable) = match read_hooks(&plan.repo_root, &repo_id).await {
            Ok(hooks) => (hooks, None),
            Err(error) => (None, Some(error)),
        };
        git.worktree_add(&plan.repo_root, &branch, &path, &plan.base)
            .await?;
        let now = now_ms();
        let binding = WorktreeBinding {
            thread_id: thread.clone(),
            path,
            branch,
            base_commit: plan.base.clone(),
            repo_root: plan.repo_root.clone(),
            source_dir: plan.source_dir.clone(),
            parent_thread: parent.clone(),
            task_id: task,
            state: WorktreeState::Active,
            archive_ref: None,
            setup_log: None,
            hooks,
            id: 0,
            created_at: now,
            updated_at: now,
        };
        self.store.insert_worktree(&binding).await?;
        if let Some(error) = unreadable {
            self.store
                .append_worktree_log(thread, &format!("setup skipped: {error}"), now_ms())
                .await?;
        }
        if let Some(hooks) = &binding.hooks {
            let ask = parent.unwrap_or_else(|| thread.clone());
            if self.approve_hooks(&binding, hooks, &ask).await? && !hooks.on_create.is_empty() {
                self.run_hook(&binding, "on_create", hooks).await?;
            }
        }
        self.require_worktree(thread).await
    }

    pub(crate) async fn require_worktree(&self, thread: &ThreadId) -> Result<WorktreeBinding> {
        self.store.worktree(thread).await?.ok_or_else(|| {
            OrchestratorError::request("no_worktree", format!("Thread {thread} has no worktree."))
        })
    }

    /// What a child is told about its worktree, ahead of its brief.
    pub(crate) fn worktree_brief_note(binding: &WorktreeBinding) -> String {
        let setup = match &binding.setup_log {
            Some(log) => format!("\nProject setup:\n{}\n", tail(log, 2_000)),
            None => String::new(),
        };
        format!(
            "You work in your own git worktree: {path} on branch {branch}, made from commit {base} \
             of {repo}. It holds only committed work: the parent's uncommitted edits are not in it. \
             Other agents may be editing the parent's checkout at the same time, so stay inside \
             this folder and on this branch. Commit the work you want merged on this branch before \
             you finish: nothing is committed for you, and the parent merges only the branch.{setup}",
            path = binding.path.display(),
            branch = binding.branch,
            base = binding.base_commit.short(),
            repo = binding.repo_root.display(),
        )
    }

    /// A finished child's worktree: run its approved `on_settle`, then
    /// remove it with its branch when it holds no work and HEAD is still on
    /// that branch, else keep it for the parent. Returns a line for the
    /// parent's result; `None` without an active worktree. Never fails the
    /// task: a settle error keeps the worktree and says so. The one error
    /// is a settle that would have waited on `dispatch` inside a turn event
    /// callback (`lifecycle::is_deferred`): nothing changed, retry it later.
    pub(crate) async fn settle_worktree(&self, thread: &ThreadId) -> Result<Option<String>> {
        match self.try_settle_worktree(thread).await {
            Ok(note) => Ok(note),
            Err(error) if super::lifecycle::is_deferred(&error) => Err(error),
            Err(error) => {
                tracing::debug!(%error, %thread, "worktree settle failed; kept");
                Ok(Some(format!(
                    "Worktree kept (settle failed: {error}). t3_thread action=worktree_status thread={thread}."
                )))
            }
        }
    }

    async fn try_settle_worktree(&self, thread: &ThreadId) -> Result<Option<String>> {
        let Some(binding) = self.store.worktree(thread).await? else {
            return Ok(None);
        };
        if binding.state != WorktreeState::Active {
            return Ok(None);
        }
        // A thread still running in it (a cancel not yet enforced, a shared
        // grandchild) keeps the tree; so does another step holding it.
        let _op = match self.reserve_worktree(thread).await {
            Ok(op) => op,
            Err(error) if error.code() == "thread_busy" => return Ok(None),
            Err(error) => return Err(error),
        };
        let host = self.worktree_host()?;
        let git = Git::new(host.runner.as_ref());
        if let Some(hooks) = &binding.hooks
            && !hooks.on_settle.is_empty()
        {
            if self.hooks_still_trusted(&binding, hooks).await? {
                self.run_hook(&binding, "on_settle", hooks).await?;
            } else {
                self.store
                    .append_worktree_log(
                        thread,
                        "[on_settle] not run: the setup hooks were not approved.",
                        now_ms(),
                    )
                    .await?;
            }
        }
        let dirty = git.dirty_files(&binding.path).await?;
        let on_branch = on_branch(&git, &binding).await?;
        let ahead = git
            .count(
                &binding.repo_root,
                binding.base_commit.as_str(),
                binding.branch.as_str(),
            )
            .await?;
        let now = now_ms();
        if dirty.is_empty() && on_branch && ahead == 0 {
            git.worktree_remove(&binding.repo_root, &binding.path)
                .await?;
            git.branch_delete(&binding.repo_root, &binding.branch)
                .await?;
            self.store
                .set_worktree_state(
                    thread,
                    &[WorktreeState::Active],
                    WorktreeState::Removed,
                    None,
                    now,
                )
                .await?;
            return Ok(Some(format!(
                "Worktree: no changes, so its folder and branch {} were removed.",
                binding.branch
            )));
        }
        self.store
            .set_worktree_state(
                thread,
                &[WorktreeState::Active],
                WorktreeState::Kept,
                None,
                now,
            )
            .await?;
        let moved = if on_branch {
            String::new()
        } else {
            " Its HEAD is no longer on that branch: check worktree_status before merging.".into()
        };
        Ok(Some(format!(
            "Worktree kept: branch {branch} at {path} ({ahead} commit(s) since {base}, {dirty} \
             uncommitted file(s)).{moved} Review it, then t3_thread action=merge_worktree \
             thread={thread} to bring the branch into {source}, or action=remove_worktree.",
            branch = binding.branch,
            path = binding.path.display(),
            base = binding.base_commit.short(),
            dirty = dirty.len(),
            source = binding.source_dir.display(),
        )))
    }

    /// `t3_thread action=worktree_status`: the binding plus live git state.
    pub async fn worktree_status(&self, thread: &ThreadRecord) -> Result<Value> {
        let binding = self.require_worktree(&thread.thread_id).await?;
        self.worktree_view(&binding).await
    }

    /// The binding as a document, with branch, ahead/behind and dirty files
    /// read live when the folder still exists.
    pub async fn worktree_view(&self, b: &WorktreeBinding) -> Result<Value> {
        let mut view = json!({
            "threadId": b.thread_id.as_str(),
            "path": b.path, "branch": b.branch.as_str(), "baseCommit": b.base_commit.as_str(),
            "repoRoot": b.repo_root, "sourceDir": b.source_dir,
            "parentThreadId": b.parent_thread.as_ref().map(|t| t.as_str()),
            "taskId": b.task_id.as_ref().map(|t| t.as_str()),
            "state": b.state.as_str(), "archiveRef": b.archive_ref, "setupLog": b.setup_log,
            "createdAt": b.created_at, "updatedAt": b.updated_at,
        });
        let Ok(host) = self.worktree_host() else {
            return Ok(view);
        };
        let git = Git::new(host.runner.as_ref());
        let exists = b.state.has_folder() && folder_exists(&b.path).await;
        view["exists"] = json!(exists);
        if exists {
            let dirty = git.dirty_files(&b.path).await?;
            view["dirtyCount"] = json!(dirty.len());
            view["dirtyFiles"] = json!(dirty.iter().take(DIRTY_LIST_MAX).collect::<Vec<_>>());
            view["head"] = json!(git.rev(&b.path, "HEAD").await?.as_str());
            view["headRef"] = json!(git.symbolic_head(&b.path).await?);
            view["onBranch"] = json!(on_branch(&git, b).await?);
        }
        if git.branch_exists(&b.repo_root, &b.branch).await? {
            let branch = b.branch.as_str();
            view["aheadOfBase"] = json!(
                git.count(&b.repo_root, b.base_commit.as_str(), branch)
                    .await?
            );
            if let Ok(source) = git.rev(&b.source_dir, "HEAD").await {
                view["sourceHead"] = json!(source.as_str());
                view["ahead"] = json!(git.count(&b.repo_root, source.as_str(), branch).await?);
                view["behind"] = json!(git.count(&b.repo_root, branch, source.as_str()).await?);
            }
        }
        Ok(view)
    }

    /// Start a user thread in a new worktree of `source` (default: the
    /// thread's working folder), branched from the repository's newest
    /// default branch (`main`, [`Git::newest_default`]) rather than the checkout's current one, so every
    /// thread's branch is its own. The thread must not have one yet.
    pub async fn start_worktree(
        &self,
        thread: &ThreadRecord,
        source: Option<PathBuf>,
    ) -> Result<Value> {
        let binding = self.make_worktree(thread, source, None).await?;
        self.worktree_view(&binding).await
    }

    async fn make_worktree(
        &self,
        thread: &ThreadRecord,
        source: Option<PathBuf>,
        label: Option<&str>,
    ) -> Result<WorktreeBinding> {
        self.worktree_host()?;
        // Held across the check and the create: two starts cannot both pass.
        let _op = self.reserve_worktree(&thread.thread_id).await?;
        if self.thread_work_dir(&thread.thread_id).await?.is_some() {
            return Err(OrchestratorError::request(
                "worktree_exists",
                "This thread already works in a worktree.",
            ));
        }
        let runtime = self.runtime(&thread.runtime_id)?;
        let mut plan = self.worktree_preflight(thread, source, &runtime).await?;
        // A user thread starts clean on the default branch, whatever branch
        // the shared checkout is on; a delegated child (not here) keeps its
        // parent's HEAD so it sees the parent's commits.
        let git = Git::new(self.worktree_host()?.runner.as_ref());
        if let Some(commit) = git.newest_default(&plan.repo_root).await? {
            plan.base = commit;
        }
        let label = label
            .or(thread.title.as_deref())
            .unwrap_or(super::PLACEHOLDER_LABEL);
        self.create_worktree(&thread.thread_id, &plan, label, None, None)
            .await
    }

    /// Put a new project in a worktree of its own when `wanted` (`None`: when
    /// the setting says so). Answers its branch, named after `label`. `None`:
    /// it works in its profile's folder, because that is no repository, or
    /// its agent cannot work elsewhere, or git could not make one; a start
    /// never fails over it.
    pub async fn own_worktree(
        &self,
        thread: &ThreadRecord,
        wanted: Option<bool>,
        label: Option<&str>,
    ) -> Result<Option<WorktreeBranch>> {
        // Started before (the same start sent again): it is where it is.
        if let Some(binding) = self.store.worktree(&thread.thread_id).await?
            && binding.state.has_folder()
        {
            return Ok(Some(binding.branch));
        }
        let wanted = match wanted {
            Some(wanted) => wanted,
            None => self.store.settings().await?.own_worktrees,
        };
        let fresh = thread.turn_started_at.is_none() && thread.last_user_at.is_none();
        if !wanted
            || !fresh
            || self.worktree_host.get().is_none()
            || !self.runtime(&thread.runtime_id)?.supports_work_dir()
        {
            return Ok(None);
        }
        let folder = self.turn_profile(&thread.thread_id).await;
        let Some(folder) = folder.and_then(|p| p.folder) else {
            return Ok(None);
        };
        if !is_repository(&folder) {
            return Ok(None);
        }
        match self.make_worktree(thread, Some(folder), label).await {
            Ok(binding) => Ok(Some(binding.branch)),
            Err(error) => {
                tracing::warn!(%error, thread = %thread.thread_id, "no worktree of its own; the project works in its profile's folder");
                Ok(None)
            }
        }
    }

    /// Whether new work of `profile` in `folder` could have a worktree of its
    /// own, as far as its settings say.
    pub fn may_have_worktree(
        &self,
        profile: &crate::profiles::ProfileRecord,
        folder: &Path,
    ) -> bool {
        let named = profile.settings.default_provider.as_deref();
        let runtime = named
            .and_then(|provider| crate::model::RuntimeId::new(provider.trim()).ok()) // silent-ok: a provider no runtime is called after is one of the loop's own
            .and_then(|id| self.runtime(&id).ok());
        self.worktree_host.get().is_some()
            && runtime.is_some_and(|runtime| runtime.supports_work_dir())
            && is_repository(folder)
    }

    /// What the agent of a project in its own worktree is told each turn; a
    /// child has it in its brief.
    pub(crate) async fn own_worktree_note(&self, thread: &ThreadId) -> Option<String> {
        let binding = match self.store.worktree(thread).await {
            Ok(binding) => binding?,
            Err(error) => {
                tracing::debug!(%error, "worktree not read for the turn's note");
                return None; // silent-ok: additive context, the turn still runs
            }
        };
        if !binding.state.has_folder() || binding.task_id.is_some() {
            return None;
        }
        let setup = match &binding.setup_log {
            Some(log) => format!("\nProject setup:\n{}", tail(log, 2_000)),
            None => String::new(),
        };
        Some(format!(
            "## Your worktree\n\nYou work in a git worktree of your own: {path}, on branch \
             {branch}, made from the newest main of {repo}. Other agents work on other branches \
             of it. Stay in this folder. Commit your work here in small commits as you go: only \
             what is committed can be brought into main later, together with other finished \
             branches. Leave main alone and push nothing by yourself: when the work is finished \
             and checked, say so in your last message, and ZLO has it merged and pushed with \
             the others, one push at a time. Do it at once only when you are asked to. A \
             command that runs longer than your turn ends with it: wait for it, or let an \
             automation (`t3_schedule` with a `script`) look and wake you. Files git ignores (dependencies, build output, \
             local settings) are not here.{setup}",
            path = binding.path.display(),
            branch = binding.branch,
            repo = binding.repo_root.display(),
        ))
    }

    /// The projects (not their tasks) whose worktree branch has commits that
    /// are not in the default branch yet, with that branch.
    pub async fn unmerged_projects(&self) -> Result<Vec<(ThreadId, WorktreeBranch)>> {
        let mut bindings = self.store.live_worktrees().await?;
        bindings.retain(|b| b.task_id.is_none());
        let Some(host) = self.worktree_host.get().filter(|_| !bindings.is_empty()) else {
            return Ok(Vec::new());
        };
        let git = Git::new(host.runner.as_ref());
        let repos: std::collections::BTreeSet<PathBuf> =
            bindings.iter().map(|b| b.repo_root.clone()).collect();
        let mut open = std::collections::HashSet::new();
        for repo in repos {
            match git.unmerged_branches(&repo).await {
                Ok(branches) => {
                    let branches = branches.unwrap_or_default();
                    open.extend(branches.into_iter().map(|b| (repo.clone(), b)));
                }
                Err(error) => tracing::debug!(%error, "branches of a repository not read"),
            }
        }
        bindings.retain(|b| open.contains(&(b.repo_root.clone(), b.branch.as_str().to_string())));
        Ok(bindings
            .into_iter()
            .map(|b| (b.thread_id, b.branch))
            .collect())
    }
}

/// `folder` is the top of a git checkout, not a folder somewhere in one: a
/// worktree is always the whole repository.
fn is_repository(folder: &Path) -> bool {
    folder.join(".git").exists()
}

/// Suffixes tried after a taken branch name (`-2` … `-50`).
const BRANCH_NAME_TRIES: u32 = 50;

impl Engine {
    /// Give `thread`'s placeholder worktree branch (`zlo/thread-<hex>`, made
    /// before its first message) a real name, `zlo/<slug of name>`; a taken
    /// name gets `-2`, `-3`, …. t3code names its temporary worktree branches
    /// the same way, in the background, from the first message. The folder
    /// keeps its name: an agent may already be working in it. Answers the
    /// new branch, or `None` when there is no active worktree, its branch
    /// already has a real name, or `name` has nothing to name it by.
    pub async fn name_worktree_branch(
        &self,
        thread: &ThreadId,
        name: &str,
    ) -> Result<Option<WorktreeBranch>> {
        let host = self.worktree_host()?;
        if !name.chars().any(|c| c.is_ascii_alphanumeric()) {
            return Ok(None);
        }
        // Merge, settle, clean and remove hold the same slot. Not
        // `reserve_worktree`: the thread's first turn is running.
        let Some(_op) = self.hold_worktree_for_rename(thread)? else {
            return Ok(None);
        };
        let Some(binding) = self.store.worktree(thread).await? else {
            return Ok(None);
        };
        if binding.state != WorktreeState::Active || !is_placeholder_branch(binding.branch.as_str())
        {
            return Ok(None);
        }
        let git = Git::new(host.runner.as_ref());
        let base = slug(name);
        let mut free = None;
        for n in 1..=BRANCH_NAME_TRIES {
            let candidate = if n == 1 {
                WorktreeBranch::new(format!("zlo/{base}"))?
            } else {
                WorktreeBranch::new(format!("zlo/{base}-{n}"))?
            };
            if !git.branch_exists(&binding.repo_root, &candidate).await? {
                free = Some(candidate);
                break;
            }
        }
        let Some(next) = free else {
            return Ok(None);
        };
        git.branch_rename(&binding.repo_root, &binding.branch, &next)
            .await?;
        let recorded = self
            .store
            .set_worktree_branch(thread, &binding.branch, &next, now_ms())
            .await;
        if !matches!(recorded, Ok(true)) {
            // Keep git and the record in step: the old name goes back.
            if let Err(error) = git
                .branch_rename(&binding.repo_root, &next, &binding.branch)
                .await
            {
                tracing::debug!(%error, %thread, "worktree branch rename not undone");
            }
            return recorded.map(|_| None);
        }
        Ok(Some(next))
    }
}

impl Engine {
    /// Remove `thread`'s worktree and its branch when it holds no work: no
    /// uncommitted or ignored files, HEAD still on its branch, no commits
    /// since its base, no shared child working in it. Anything else (or a
    /// thread busy in it) keeps it. Returns `{"cleaned": bool, "reason"?}`;
    /// no active worktree is a no-op.
    pub async fn clean_worktree(&self, thread: &ThreadRecord) -> Result<Value> {
        let kept = |reason: &str| Ok(json!({"cleaned": false, "reason": reason}));
        // Reserved before the binding is read, so no other step replaces it
        // between the read and the state change.
        let _op = match self.reserve_worktree(&thread.thread_id).await {
            Ok(op) => op,
            Err(error) if error.code() == "thread_busy" => return kept("thread busy"),
            Err(error) => return Err(error),
        };
        let Some(binding) = self.store.worktree(&thread.thread_id).await? else {
            return kept("no worktree");
        };
        if binding.state != WorktreeState::Active {
            return kept("no active worktree");
        }
        // An idle shared child keeps working there and has no folder to
        // fall back to.
        if !self.store.worktree_sharers(binding.id).await?.is_empty() {
            return kept("shared with a child thread");
        }
        let host = self.worktree_host()?;
        let git = Git::new(host.runner.as_ref());
        let exists = folder_exists(&binding.path).await;
        if exists {
            if !git.dirty_files(&binding.path).await?.is_empty() {
                return kept("uncommitted changes");
            }
            if !git.ignored_files(&binding.path).await?.is_empty() {
                return kept("ignored files");
            }
            if !on_branch(&git, &binding).await? {
                return kept("HEAD left its branch");
            }
        }
        if git
            .branch_exists(&binding.repo_root, &binding.branch)
            .await?
        {
            let ahead = git
                .count(
                    &binding.repo_root,
                    binding.base_commit.as_str(),
                    binding.branch.as_str(),
                )
                .await?;
            if ahead > 0 {
                return kept("has commits");
            }
        }
        if exists {
            git.worktree_remove(&binding.repo_root, &binding.path)
                .await?;
        }
        if git
            .branch_exists(&binding.repo_root, &binding.branch)
            .await?
        {
            git.branch_delete(&binding.repo_root, &binding.branch)
                .await?;
        }
        self.store
            .set_worktree_state(
                &thread.thread_id,
                &[WorktreeState::Active],
                WorktreeState::Removed,
                None,
                now_ms(),
            )
            .await?;
        Ok(json!({"cleaned": true, "branch": binding.branch.as_str()}))
    }
}

/// The worktree's HEAD is still its recorded branch (not detached, not
/// switched to another branch).
pub(super) async fn on_branch(git: &Git<'_>, b: &WorktreeBinding) -> Result<bool> {
    Ok(git.symbolic_head(&b.path).await?.as_deref() == Some(&format!("refs/heads/{}", b.branch)))
}

pub(super) async fn folder_exists(path: &Path) -> bool {
    tokio::fs::try_exists(path).await.unwrap_or(false) // silent-ok: an unreadable folder is treated as gone; git reports the rest
}
