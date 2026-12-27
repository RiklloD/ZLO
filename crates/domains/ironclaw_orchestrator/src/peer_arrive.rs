//! The receiving side of a remote delegation's folder and files.
//!
//! A `t3_delegate` from a linked computer may carry the caller's folder
//! (`workspace`, built by `crate::peer_workspace`: its pushed base commit
//! plus one binary patch of what is only there) and the composer's files
//! (`attachments`). Neither is ever dropped silently:
//!
//! - **Folder.** A checkout here that holds the base commit (the link
//!   parent's folder, or any repository a worktree was made from) gets a
//!   new worktree at that commit with the patch applied, and the child
//!   works there. The tree it started from is remembered
//!   (`orch_peer_workspaces`), so `t3_task action="changes"` sends back
//!   exactly what the child changed and the task's status says there is
//!   `work`. No such checkout (or no worktrees here): the delegation is
//!   refused with `workspace_unsupported`, and the caller sends it again
//!   without the folder, saying so (`crate::peer_remote`).
//! - **Files.** Staged in a folder of their own and handed to the child's
//!   first turn, their paths named in its brief.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use base64::Engine as _;
use ironclaw_host_api::ids::ThreadId;
use libsql::Value as Sql;
use serde_json::{Value, json};

use crate::engine::{Engine, Result};
use crate::error::OrchestratorError;
use crate::model::*;
use crate::peer_workspace::{PATCH_MAX, SECRET_EXCLUDES, patch_files};
use crate::runtime::TurnRuntime;
use crate::store::{Cols, Store, s};
use crate::worktree::git::Git;
use crate::worktree::{CommitId, WorktreePlan};

/// Most bytes of attached files (base64) one delegation carries.
const ATTACHMENTS_MAX: usize = crate::peer_offload::OFFLOAD_FILES_MAX;
/// Files one delegation carries at most.
const ATTACHMENT_COUNT_MAX: usize = 32;

/// A folder that arrived with a delegation, ready to become the child's
/// worktree.
#[derive(Debug, Clone)]
pub(crate) struct Arrival {
    pub(crate) plan: WorktreePlan,
    /// What was only on the other computer (`git diff --binary` from the
    /// base); empty when nothing was.
    pub(crate) patch: Vec<u8>,
    /// The other computer's label, for the brief.
    pub(crate) from: String,
}

fn unsupported(why: impl Into<String>) -> OrchestratorError {
    OrchestratorError::request("workspace_unsupported", why.into())
}

/// A file name safe to write in a folder of its own: its last path part,
/// without leading dots or control characters.
fn safe_name(raw: &str, index: usize) -> String {
    let last = raw
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>();
    let trimmed = last.trim().trim_start_matches('.');
    if trimmed.is_empty() {
        format!("attachment-{}", index + 1)
    } else {
        clip(trimmed, 120)
    }
}

impl Store {
    async fn put_peer_start_tree(&self, thread: &ThreadId, tree: &str) -> Result<()> {
        self.exec(
            "INSERT INTO orch_peer_workspaces (thread_id, start_tree, created_at) \
             VALUES (?1, ?2, ?3) ON CONFLICT(thread_id) DO UPDATE SET start_tree = excluded.start_tree",
            vec![s(thread.as_str()), s(tree), Sql::Integer(now_ms())],
        )
        .await?;
        Ok(())
    }

    async fn peer_start_tree(&self, thread: &ThreadId) -> Result<Option<String>> {
        self.row(
            "SELECT start_tree FROM orch_peer_workspaces WHERE thread_id = ?1",
            vec![s(thread.as_str())],
            |r| Cols::new(r).text(),
        )
        .await
    }

    /// Repositories worktrees were made from here: where a folder from
    /// another computer may find its base.
    async fn known_repo_roots(&self) -> Result<Vec<PathBuf>> {
        let roots = self
            .rows(
                "SELECT DISTINCT repo_root FROM orch_worktrees",
                vec![],
                |r| Cols::new(r).text(),
            )
            .await?;
        Ok(roots.into_iter().map(PathBuf::from).collect())
    }
}

/// One scratch-index snapshot of `dir`'s working tree (tracked and
/// untracked files, secrets left out): `write-tree`'s id, or the binary
/// diff from `since` to it.
async fn snapshot(git: &Git<'_>, dir: &Path, since: Option<&str>) -> Result<Vec<u8>> {
    let index = std::env::temp_dir().join(format!("zlo-peer-arrive-{}", uuid::Uuid::new_v4()));
    let result = async {
        let step = |out: crate::worktree::git::Captured, what: &str| {
            if out.success() {
                Ok(out)
            } else {
                Err(unsupported(format!(
                    "git {what} failed here: {}",
                    out.stderr
                )))
            }
        };
        step(
            git.capture_with_index(dir, Some(&index), &["read-tree", "HEAD"], 64 * 1024)
                .await?,
            "read-tree",
        )?;
        let mut add = vec!["add", "-A", "--", "."];
        add.extend(SECRET_EXCLUDES);
        step(
            git.capture_with_index(dir, Some(&index), &add, 64 * 1024)
                .await?,
            "add",
        )?;
        let out = match since {
            None => step(
                git.capture_with_index(dir, Some(&index), &["write-tree"], 4 * 1024)
                    .await?,
                "write-tree",
            )?,
            Some(tree) => {
                let out = git
                    .capture_with_index(
                        dir,
                        Some(&index),
                        &["diff", "--cached", "--binary", tree],
                        PATCH_MAX + 1,
                    )
                    .await?;
                if out.truncated {
                    return Ok(out.stdout);
                }
                step(out, "diff")?
            }
        };
        Ok(out.stdout)
    }
    .await;
    if let Err(error) = std::fs::remove_file(&index)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        tracing::debug!(%error, "peer arrival: scratch index not removed");
    }
    result
}

impl Engine {
    /// Where a folder that came with a delegation lands here. `None` when
    /// nothing travelled (the other computer left it out). Refuses with
    /// `workspace_unsupported` when this computer cannot hold it.
    ///
    /// Below Full access, only the link parent's own folder is searched so
    /// an Operate link cannot probe or open arbitrary repositories on this
    /// computer by naming a commit id.
    pub(crate) async fn arriving_workspace(
        &self,
        parent: &ThreadRecord,
        runtime: &Arc<dyn TurnRuntime>,
        workspace: &Value,
        origin: &crate::peer::LinkOrigin,
    ) -> Result<Option<Arrival>> {
        if !workspace.is_object() {
            return Err(OrchestratorError::invalid("workspace must be an object"));
        }
        // Left out there (too large, nothing pushed): nothing to start from.
        if !workspace["omitted"].is_null() {
            return Ok(None);
        }
        let Some(base) = workspace["base_commit"].as_str().filter(|b| !b.is_empty()) else {
            return Ok(None);
        };
        let base = CommitId::new(base).map_err(|e| {
            OrchestratorError::invalid(format!("workspace.base_commit is not a commit id: {e}"))
        })?;
        let patch = match workspace["patch"].as_str().filter(|p| !p.is_empty()) {
            Some(encoded) if encoded.len() > PATCH_MAX * 2 => {
                return Err(OrchestratorError::invalid("workspace.patch is too large"));
            }
            Some(encoded) => {
                let decoded = base64::engine::general_purpose::STANDARD
                    .decode(encoded)
                    .map_err(|e| {
                        OrchestratorError::invalid(format!("workspace.patch is not base64: {e}"))
                    })?;
                if decoded.len() > PATCH_MAX {
                    return Err(OrchestratorError::invalid("workspace.patch is too large"));
                }
                decoded
            }
            None => Vec::new(),
        };
        let Some(host) = self.worktree_host.get() else {
            return Err(unsupported(
                "this computer has no git worktrees, so the folder cannot be set up here.",
            ));
        };
        if !runtime.supports_work_dir() {
            return Err(unsupported(format!(
                "the agent picked here ({}) cannot work in a folder of its own.",
                runtime.id()
            )));
        }
        let git = Git::new(host.runner.as_ref());
        let mut candidates = Vec::new();
        if let Some(dir) = self.thread_cwd(parent).await? {
            candidates.push(dir);
        }
        if origin.access == ironclaw_product_contracts::environment_access::PeerLinkAccess::Full {
            candidates.extend(self.store.known_repo_roots().await?);
        }
        let wanted = format!("{}^{{commit}}", base.as_str());
        for dir in candidates {
            if !dir.is_dir() {
                continue;
            }
            let Ok(root) = git.toplevel(&dir).await else {
                continue;
            };
            match git.raw(&root, &["cat-file", "-e", &wanted]).await {
                Ok(out) if out.success() => {
                    return Ok(Some(Arrival {
                        plan: WorktreePlan::at(root.clone(), root, base),
                        patch,
                        from: origin.label.clone(),
                    }));
                }
                Ok(_) => {}
                Err(error) => tracing::debug!(%error, "peer arrival: git unavailable"),
            }
        }
        let origin_repo = workspace["origin"].as_str().unwrap_or("its repository");
        Err(unsupported(format!(
            "no checkout of {origin_repo} with commit {} is on this computer.",
            base.short()
        )))
    }

    /// Put the arrived changes in the child's new worktree `dir` and
    /// remember the tree it starts from.
    pub(crate) async fn seed_arrival(
        &self,
        child: &ThreadId,
        dir: &Path,
        arrival: &Arrival,
    ) -> Result<()> {
        let host = self
            .worktree_host
            .get()
            .ok_or_else(|| unsupported("this computer has no git worktrees."))?;
        let git = Git::new(host.runner.as_ref());
        if patch_files(&arrival.patch) > 0 {
            let file = self
                .peer_attachments_root()
                .join(format!("patch-{}.patch", uuid::Uuid::new_v4()));
            if let Some(parent_dir) = file.parent() {
                create_private_dir(parent_dir).await.map_err(|e| {
                    unsupported(format!("the folder's changes could not be written: {e}"))
                })?;
            }
            write_private_file(&file, &arrival.patch)
                .await
                .map_err(|e| {
                    unsupported(format!("the folder's changes could not be written: {e}"))
                })?;
            let path = file.to_string_lossy().into_owned();
            let applied = git
                .raw(dir, &["apply", "--binary", "--whitespace=nowarn", &path])
                .await;
            if let Err(error) = tokio::fs::remove_file(&file).await {
                tracing::debug!(%error, "peer arrival: patch file not removed");
            }
            let out = applied?;
            if !out.success() {
                return Err(unsupported(format!(
                    "the folder's changes do not apply here: {}",
                    clip(out.output.trim(), 300)
                )));
            }
        }
        let tree = String::from_utf8_lossy(&snapshot(&git, dir, None).await?)
            .trim()
            .to_string();
        if tree.is_empty() || !tree.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(unsupported(
                "git did not record the folder's starting state.",
            ));
        }
        self.store.put_peer_start_tree(child, &tree).await
    }

    /// What a child that started from an arrived folder changed since: one
    /// binary patch, or `None` for a child that started from none.
    async fn arrived_changes(&self, child: &ThreadId) -> Result<Option<Vec<u8>>> {
        let Some(tree) = self.store.peer_start_tree(child).await? else {
            return Ok(None);
        };
        let Some(dir) = self.thread_work_dir(child).await? else {
            return Err(OrchestratorError::request(
                "workspace_gone",
                "The folder the task worked in is gone here.",
            ));
        };
        let host = self
            .worktree_host
            .get()
            .ok_or_else(|| unsupported("this computer has no git worktrees."))?;
        snapshot(&Git::new(host.runner.as_ref()), &dir, Some(&tree))
            .await
            .map(Some)
    }

    /// `t3_task action="changes"`: what the task's child changed in the
    /// folder that came with it, base64.
    pub(crate) async fn task_changes(&self, task: &TaskRecord) -> Result<Value> {
        let none = || {
            OrchestratorError::invalid(
                "That task did not start from a folder sent from another computer.",
            )
        };
        let child = task.child_thread.as_ref().ok_or_else(none)?;
        let patch = self.arrived_changes(child).await?.ok_or_else(none)?;
        let files = patch_files(&patch);
        if patch.len() > PATCH_MAX {
            return Ok(json!({"taskId": task.id.as_str(), "files": files, "omitted": "too_large"}));
        }
        Ok(json!({
            "taskId": task.id.as_str(),
            "files": files,
            "bytes": patch.len(),
            "patch": base64::engine::general_purpose::STANDARD.encode(&patch),
        }))
    }

    /// A completed task's `work`: what its child changed in an arrived
    /// folder, so the other computer reads it back (`crate::peer_land`).
    pub(crate) async fn arrived_work(&self, task: &TaskRecord) -> Option<Value> {
        if task.status != TaskStatus::Completed {
            return None;
        }
        let child = task.child_thread.as_ref()?;
        match self.arrived_changes(child).await {
            Ok(Some(patch)) if patch.len() > PATCH_MAX => {
                Some(json!({"files": patch_files(&patch), "omitted": "too_large"}))
            }
            Ok(Some(patch)) => Some(json!({"files": patch_files(&patch), "bytes": patch.len()})),
            Ok(None) => None,
            Err(error) => {
                tracing::debug!(%error, task = %task.id, "arrived work unreadable");
                None
            }
        }
    }

    /// Private root folder for staged peer attachments and transient patches:
    /// sits beside `worktrees` under ZLO's app-data home (or `$ZLO_HOME` /
    /// `$HOME/.zlo`), never in the world-readable `/tmp`.
    fn peer_attachments_root(&self) -> PathBuf {
        if let Some(host) = self.worktree_host.get()
            && let Some(home) = host.root.parent()
        {
            return home.join("peer-attachments");
        }
        if let Some(home) = std::env::var_os("ZLO_HOME").filter(|v| !v.is_empty()) {
            return PathBuf::from(home).join("peer-attachments");
        }
        if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
            return PathBuf::from(home).join(".zlo").join("peer-attachments");
        }
        std::env::temp_dir().join("zlo-peer-attachments")
    }

    /// Remove staged attachments for a peer task (e.g. when `start_child`
    /// fails after staging or when the task finishes).
    pub(crate) async fn cleanup_staged_attachments(&self, task: &TaskId) {
        let dir = self.peer_attachments_root().join(task.as_str());
        if let Err(error) = tokio::fs::remove_dir_all(&dir).await
            && error.kind() != std::io::ErrorKind::NotFound
        {
            tracing::debug!(%error, path = %dir.display(), "peer attachments not cleaned up");
        }
    }

    /// Stage the files that came with a delegation: each in a private 0700
    /// folder of this task's own under ZLO's home, with `create_new` (0600).
    pub(crate) async fn stage_attachments(
        &self,
        task: &TaskId,
        raw: &Value,
    ) -> Result<Vec<PathBuf>> {
        let items = match raw {
            Value::Null => return Ok(Vec::new()),
            Value::Array(items) => items,
            _ => return Err(OrchestratorError::invalid("attachments must be a list")),
        };
        if items.len() > ATTACHMENT_COUNT_MAX {
            return Err(OrchestratorError::invalid(format!(
                "at most {ATTACHMENT_COUNT_MAX} attachments travel with a task"
            )));
        }
        let total: usize = items
            .iter()
            .filter_map(|i| i["data"].as_str())
            .map(str::len)
            .sum();
        if total > ATTACHMENTS_MAX {
            return Err(OrchestratorError::invalid(format!(
                "the attachments are too large ({} MB together at most)",
                ATTACHMENTS_MAX / (1024 * 1024)
            )));
        }
        let mut decoded = Vec::with_capacity(items.len());
        for (index, item) in items.iter().enumerate() {
            let name = item["name"]
                .as_str()
                .or_else(|| item["filename"].as_str())
                .unwrap_or_default();
            let Some(data) = item["data"].as_str() else {
                return Err(OrchestratorError::invalid(format!(
                    "attachment {} has no data: only files sent with their contents travel",
                    index + 1
                )));
            };
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(data)
                .map_err(|e| {
                    OrchestratorError::invalid(format!(
                        "attachment {} is not base64: {e}",
                        index + 1
                    ))
                })?;
            decoded.push((safe_name(name, index), bytes));
        }
        if decoded.is_empty() {
            return Ok(Vec::new());
        }
        let dir = self.peer_attachments_root().join(task.as_str());
        create_private_dir(&dir).await.map_err(|e| {
            OrchestratorError::request(
                "attachments_unavailable",
                format!("the attachments could not be saved here: {e}"),
            )
        })?;
        let mut paths = Vec::with_capacity(decoded.len());
        let mut seen_lower = std::collections::HashSet::with_capacity(decoded.len());
        for (name, bytes) in decoded {
            let mut candidate = name.clone();
            let mut n = 1;
            while !seen_lower.insert(candidate.to_ascii_lowercase()) {
                n += 1;
                candidate = format!("{n}-{name}");
            }
            let path = dir.join(&candidate);
            write_private_file(&path, &bytes).await.map_err(|e| {
                OrchestratorError::request(
                    "attachments_unavailable",
                    format!("the attachments could not be saved here: {e}"),
                )
            })?;
            paths.push(path);
        }
        Ok(paths)
    }
}

async fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    tokio::fs::create_dir_all(dir).await?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tokio::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).await?;
    }
    Ok(())
}

async fn write_private_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use tokio::io::AsyncWriteExt;
    let mut opts = tokio::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        opts.mode(0o600);
    }
    let mut file = opts.open(path).await?;
    file.write_all(bytes).await?;
    file.flush().await
}

/// The brief's note on what came with the task from another computer.
pub(crate) fn arrival_note(arrival: Option<&Arrival>, files: &[PathBuf]) -> Option<String> {
    let mut lines = Vec::new();
    if let Some(arrival) = arrival {
        lines.push(format!(
            "This folder is the one the task was sent from on {}: its committed state plus its \
             uncommitted changes, which are uncommitted here too. When you finish, what you \
             change here (committed or not) is applied back to that folder, so leave only the \
             work that should go back.",
            arrival.from
        ));
    }
    if !files.is_empty() {
        let list: Vec<String> = files.iter().map(|p| format!("- {}", p.display())).collect();
        lines.push(format!(
            "Files sent with the task (saved on this computer):\n{}",
            list.join("\n")
        ));
    }
    (!lines.is_empty()).then(|| lines.join("\n\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attachment_names_stay_in_their_folder() {
        assert_eq!(safe_name("../../etc/passwd", 0), "passwd");
        assert_eq!(safe_name("C:\\x\\notes.txt", 0), "notes.txt");
        assert_eq!(safe_name("..", 2), "attachment-3");
        assert_eq!(safe_name(".env", 0), "env");
    }

    #[tokio::test]
    async fn stage_attachments_dedups_case_insensitively_and_stays_private() {
        use base64::Engine as _;
        let h = crate::tests::harness().await;
        let engine = &h.engine;
        let task = TaskId::generate();
        let data = base64::engine::general_purpose::STANDARD.encode(b"hello");
        let raw = serde_json::json!([
            { "name": "Notes.txt", "data": data },
            { "name": "notes.txt", "data": data },
        ]);
        let paths = engine
            .stage_attachments(&task, &raw)
            .await
            .expect("stage attachments");
        assert_eq!(paths.len(), 2);
        assert_ne!(
            paths[0]
                .file_name()
                .and_then(|s| s.to_str())
                .map(str::to_ascii_lowercase),
            paths[1]
                .file_name()
                .and_then(|s| s.to_str())
                .map(str::to_ascii_lowercase),
            "case-insensitive collision must be disambiguated for macOS"
        );
        engine.cleanup_staged_attachments(&task).await;
        assert!(!paths[0].exists(), "cleanup must remove staged files");
    }
}
