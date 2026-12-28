//! A remote task's work, brought back into the folder it left from.
//!
//! A delegation to a linked environment may carry this thread's folder
//! (`crate::peer_workspace`). When the task there completes and says it has
//! work (`work` in its status), the follower reads that work as one binary
//! patch (`t3_task action="changes"`) and applies it here with local git:
//! the working tree only, never the index, never a commit, and only when
//! the whole patch applies (`git apply --check`). Orchestration git never
//! reaches the network, so the patch travels over the link like the folder
//! did. Best effort: whatever goes wrong leaves the folder untouched and
//! the task's result says where the work is instead.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use base64::Engine as _;
use ironclaw_product_contracts::peer::{PeerLinkService, PeerToolRequest};
use serde_json::{Value, json};

use crate::engine::Engine;
use crate::model::TaskRecord;
use crate::peer::RemoteTaskRecord;
use crate::peer_workspace::{PATCH_MAX, patch_files};
use crate::worktree::git::Git;

/// What became of a remote task's work here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Landed {
    /// Applied to the working tree of `dir`.
    Applied { dir: PathBuf, files: usize },
    /// Left alone: `why` in plain words.
    Skipped { why: String },
}

/// Where the work is when it did not land: the branch the other
/// environment pushed, when it said one.
fn elsewhere(view: &Value) -> String {
    match (view["branch"].as_str(), view["repo"].as_str()) {
        (Some(branch), Some(repo)) => {
            format!(" It is on branch `{branch}` of {repo} (git fetch origin {branch}).")
        }
        (Some(branch), None) => format!(" It is on branch `{branch}`."),
        _ => String::new(),
    }
}

impl Landed {
    /// The lines added to the task's result.
    pub(crate) fn note(&self, label: &str, view: &Value) -> String {
        match self {
            Self::Applied { dir, files } => format!(
                "The changes made on {label} ({files} file{}) are now in {} as uncommitted \
                 changes. Review them with git diff.",
                if *files == 1 { "" } else { "s" },
                dir.display()
            ),
            Self::Skipped { why } => format!(
                "The changes made on {label} were not applied to this folder: {why}.{}",
                elsewhere(view)
            ),
        }
    }
}

/// Apply `patch` (a `git diff --binary`) to the working tree of `dir`, all
/// of it or nothing.
pub(crate) async fn apply_patch(git: Git<'_>, dir: &Path, patch: &[u8]) -> Landed {
    let files = patch_files(patch);
    if files == 0 {
        return Landed::Skipped {
            why: "the patch is empty".into(),
        };
    }
    let file = std::env::temp_dir().join(format!("zlo-peer-land-{}.patch", uuid::Uuid::new_v4()));
    if let Err(error) = std::fs::write(&file, patch) {
        return Landed::Skipped {
            why: format!("the patch could not be written here ({error})"),
        };
    }
    let path = file.to_string_lossy().into_owned();
    let outcome = async {
        let args = ["apply", "--check", "--binary", "--whitespace=nowarn", &path];
        match git.raw(dir, &args).await {
            Ok(out) if out.success() => {}
            Ok(out) => {
                return Landed::Skipped {
                    why: format!(
                        "the folder changed since the task was sent ({})",
                        crate::model::clip(first_line(&out.output), 200)
                    ),
                };
            }
            Err(error) => {
                return Landed::Skipped {
                    why: format!("git could not run here ({error})"),
                };
            }
        }
        let args = ["apply", "--binary", "--whitespace=nowarn", &path];
        match git.raw(dir, &args).await {
            Ok(out) if out.success() => Landed::Applied {
                dir: dir.to_path_buf(),
                files,
            },
            Ok(out) => Landed::Skipped {
                why: format!(
                    "git apply failed ({})",
                    crate::model::clip(first_line(&out.output), 200)
                ),
            },
            Err(error) => Landed::Skipped {
                why: format!("git could not run here ({error})"),
            },
        }
    }
    .await;
    if let Err(error) = std::fs::remove_file(&file) {
        tracing::debug!(%error, "peer landing: patch file not removed");
    }
    outcome
}

fn first_line(text: &str) -> &str {
    text.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("no message")
}

/// The folder a launch left from (`workspace.path`), when it carried one.
fn launch_folder(launch: &Value) -> Option<PathBuf> {
    let ws = launch.get("workspace")?;
    // Nothing travelled (no pushed base, or the patch was too large): the
    // other side did not start from this folder's state.
    if !ws["omitted"].is_null() {
        return None;
    }
    ws["path"]
        .as_str()
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
}

impl Engine {
    /// Bring a completed remote task's work into the folder it left from.
    /// `None` when there is nothing to say: the task reported no work, or
    /// its launch carried no folder.
    pub(crate) async fn land_remote_work(
        &self,
        peers: &Arc<dyn PeerLinkService>,
        record: &RemoteTaskRecord,
        task: &TaskRecord,
        view: &Value,
    ) -> Option<String> {
        let work = view.get("work").filter(|w| w.is_object())?;
        if work["files"].as_u64().unwrap_or(0) == 0 {
            return None;
        }
        let request = PeerToolRequest {
            input: Value::Null,
            mode_limit: self.caller_mode(&task.parent_thread).await,
            caller_key: crate::peer::caller_key(&task.parent_thread),
            origin_label: String::new(),
            unattended: Some(record.unattended),
            devices: None,
        };
        // A link set to ask first: the work waits for the person's word.
        if work["apply"] == "ask" {
            return Some(format!(
                "The changes made on {} ({} file{}) are ready but not applied: this link asks \
                 first. Apply them to this folder with t3_task action=\"land\" task_id=\"{}\".{}",
                record.environment_label,
                work["files"],
                if work["files"] == 1 { "" } else { "s" },
                task.id.as_str(),
                elsewhere(view),
            ));
        }
        let landed = self.land(peers, record, request, work).await;
        Some(landed.note(&record.environment_label, view))
    }

    /// `t3_task action="land"`: apply a finished remote task's work to the
    /// folder it left from, now (a link that asks first, or a landing that
    /// was skipped and whose folder has been put right since).
    pub(crate) async fn land_task(&self, task: &TaskRecord) -> crate::engine::Result<Value> {
        let record = self.store().remote_task(&task.id).await?.ok_or_else(|| {
            crate::error::OrchestratorError::invalid(
                "That task ran on this machine: its work is already in its folder.",
            )
        })?;
        if task.status != crate::model::TaskStatus::Completed {
            return Err(crate::error::OrchestratorError::invalid(
                "Only a completed task has work to apply.",
            ));
        }
        let peers = self.peers()?.clone();
        let request = PeerToolRequest {
            input: Value::Null,
            mode_limit: self.caller_mode(&task.parent_thread).await,
            caller_key: crate::peer::caller_key(&task.parent_thread),
            origin_label: String::new(),
            unattended: Some(record.unattended),
            devices: None,
        };
        let landed = self.land(&peers, &record, request, &json!({})).await;
        let applied = matches!(landed, Landed::Applied { .. });
        Ok(json!({
            "taskId": task.id.as_str(),
            "landed": applied,
            "message": landed.note(&record.environment_label, &Value::Null),
        }))
    }

    async fn land(
        &self,
        peers: &Arc<dyn PeerLinkService>,
        record: &RemoteTaskRecord,
        request: PeerToolRequest,
        work: &Value,
    ) -> Landed {
        let skipped = |why: &str| Landed::Skipped { why: why.into() };
        let Some(dir) = launch_folder(&record.launch) else {
            return skipped("the task did not start from this thread's folder");
        };
        let Some(host) = self.worktree_host.get() else {
            return skipped("git is not available on this machine");
        };
        if !dir.is_dir() {
            return skipped("the folder it was sent from is gone");
        }
        if work["omitted"].as_str().is_some() {
            return skipped("they are too large to send back");
        }
        let Some(remote_task) = record.remote_task_id.as_deref() else {
            return skipped("the task was never started there");
        };
        let request = PeerToolRequest {
            input: json!({"action": "changes", "task_id": remote_task}),
            ..request
        };
        let answer = match peers
            .call_tool(&record.environment_id, "t3_task", request)
            .await
        {
            Ok(answer) => answer,
            Err(error) => {
                return Landed::Skipped {
                    why: format!("they could not be read back ({error})"),
                };
            }
        };
        let Some(encoded) = answer["patch"].as_str() else {
            return skipped("the other machine did not send them");
        };
        // Base64 of at most twice what leaves here; more is not a patch a
        // person can review.
        if encoded.len() > PATCH_MAX * 3 {
            return skipped("they are too large to apply");
        }
        let Ok(patch) = base64::engine::general_purpose::STANDARD.decode(encoded) else {
            return skipped("the patch that came back is not readable");
        };
        let fut = apply_patch(Git::new(host.runner.as_ref()), &dir, &patch);
        match tokio::time::timeout(std::time::Duration::from_secs(120), fut).await {
            Ok(landed) => landed,
            Err(_) => skipped("git took too long"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_launch_without_a_travelled_folder_has_nowhere_to_land() {
        assert_eq!(launch_folder(&json!({"task": "x"})), None);
        assert_eq!(
            launch_folder(&json!({"workspace": {"path": "/r", "omitted": "too_large"}})),
            None
        );
        assert_eq!(
            launch_folder(&json!({"workspace": {"path": "/r", "omitted": null}})),
            Some(PathBuf::from("/r"))
        );
    }

    #[test]
    fn notes_say_where_the_work_is() {
        let view = json!({"branch": "verpin/fix-ab12", "repo": "o/r"});
        let applied = Landed::Applied {
            dir: PathBuf::from("/r"),
            files: 1,
        };
        let note = applied.note("Verpin cloud", &view);
        assert!(note.contains("1 file)") && note.contains("/r"), "{note}");
        let skipped = Landed::Skipped {
            why: "the folder changed since the task was sent (a.txt)".into(),
        };
        let note = skipped.note("Verpin cloud", &view);
        assert!(
            note.contains("not applied") && note.contains("git fetch origin verpin/fix-ab12"),
            "{note}"
        );
    }
}
