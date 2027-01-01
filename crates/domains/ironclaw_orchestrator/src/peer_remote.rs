//! The calling side's view of a task whose child runs on a linked computer
//! (`crate::peer`): what that child waits on the person for, its ids there,
//! a reply to a follow-up sent after the task ended here, and a folder that
//! could not travel.
//!
//! - **Waiting.** Each status poll carries the child's `awaiting` (an
//!   approval, a sign-in, a question). It is kept with the task here, so
//!   the task reads `waiting_for_input` and the parent's inbox row
//!   `NeedsInput` instead of a silent Background.
//! - **Late replies.** A `t3_thread send` to a child there whose task
//!   ended here re-arms the follower for a while; a new summary there (the
//!   other computer appends the reply to the task's result) comes back as
//!   a fresh result card, like a local child's late reply.
//! - **Folder.** A computer without a checkout of this thread's repository
//!   answers `workspace_unsupported`; the task is sent again without the
//!   folder and its result says so.

use ironclaw_host_api::ids::ThreadId;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::engine::{Engine, Result};
use crate::model::*;
use crate::peer::{POLL_MS, RemoteTaskRecord};
use crate::store::{Cols, Store, TaskPatch, s};
use libsql::Value as Sql;

/// How long a follow-up's reply is awaited after it was sent.
const FOLLOWUP_MS: Millis = 6 * 60 * 60 * 1000;
/// How the other computer starts a reply that came after the task ended
/// (`Engine::redeliver_late_reply`).
const LATE_REPLY_MARK: &str = "Reply from the child chat after the task ended";

/// The launch to send again when the other computer refused only the
/// folder (`workspace_unsupported`): the same task without it, the reason
/// kept for the result. `None` for any other answer.
pub(crate) fn without_workspace(launch: &Value, answer: &Value) -> Option<Value> {
    if answer["ok"] != Value::Bool(false) || answer["error"] != "workspace_unsupported" {
        return None;
    }
    let mut next = launch.clone();
    let map = next.as_object_mut()?;
    map.remove("workspace")?;
    let why = answer["message"]
        .as_str()
        .unwrap_or("it has no checkout of this repository");
    map.insert("workspace_dropped".into(), json!(clip(why, 500)));
    Some(next)
}

/// The landing note, with the reason the folder did not travel when it
/// did not.
pub(crate) fn with_dropped_folder(
    record: &RemoteTaskRecord,
    landing: Option<String>,
) -> Option<String> {
    let Some(why) = record.launch["workspace_dropped"].as_str() else {
        return landing;
    };
    let note = format!(
        "This thread's folder did not travel to {}: {why} Its changes there were not brought \
         back here.",
        record.environment_label
    );
    Some(match landing {
        Some(landing) => format!("{landing}\n\n{note}"),
        None => note,
    })
}

/// A short digest of the summary a remote status carries.
pub(crate) fn summary_hash(view: &Value) -> String {
    let summary = view["summary"].as_str().unwrap_or_default();
    hex::encode(&Sha256::digest(summary.as_bytes())[..12])
}

/// What a waiting child waits for, in words.
fn waiting_for(kind: &str) -> &'static str {
    match kind {
        "approval" => "approval",
        "auth" => "a sign-in",
        "question" => "an answer",
        _ => "input",
    }
}

impl Store {
    pub(crate) async fn set_remote_launch(&self, task: &TaskId, launch: &Value) -> Result<()> {
        self.exec(
            "UPDATE orch_remote_tasks SET launch = ?2, updated_at = ?3 WHERE task_id = ?1",
            vec![
                s(task.as_str()),
                s(serde_json::to_string(launch)?),
                Sql::Integer(now_ms()),
            ],
        )
        .await?;
        Ok(())
    }

    /// The remote summary the task was finalized with; a pending follow-up
    /// is answered by it.
    pub(crate) async fn set_remote_summary(&self, task: &TaskId, hash: &str) -> Result<()> {
        self.exec(
            "UPDATE orch_remote_tasks SET summary_hash = ?2, followup_until = NULL, \
             awaiting = NULL, updated_at = ?3 WHERE task_id = ?1",
            vec![s(task.as_str()), s(hash), Sql::Integer(now_ms())],
        )
        .await?;
        Ok(())
    }

    pub(crate) async fn set_remote_awaiting(
        &self,
        task: &TaskId,
        awaiting: Option<&str>,
    ) -> Result<()> {
        self.exec(
            "UPDATE orch_remote_tasks SET awaiting = ?2, updated_at = ?3 WHERE task_id = ?1",
            vec![
                s(task.as_str()),
                awaiting.map_or(Sql::Null, s),
                Sql::Integer(now_ms()),
            ],
        )
        .await?;
        Ok(())
    }

    async fn set_remote_followup(
        &self,
        task: &TaskId,
        until: Option<Millis>,
        next_poll_at: Millis,
    ) -> Result<()> {
        self.exec(
            "UPDATE orch_remote_tasks SET followup_until = ?2, next_poll_at = ?3, failures = 0, \
             updated_at = ?4 WHERE task_id = ?1",
            vec![
                s(task.as_str()),
                until.map_or(Sql::Null, Sql::Integer),
                Sql::Integer(next_poll_at),
                Sql::Integer(now_ms()),
            ],
        )
        .await?;
        Ok(())
    }

    /// Tasks here whose child on `environment` is `remote` (its thread, or
    /// the task where the two are one).
    async fn remote_tasks_for(&self, environment: &str, remote: &str) -> Result<Vec<TaskId>> {
        let ids = self
            .rows(
                "SELECT task_id FROM orch_remote_tasks WHERE environment_id = ?1 \
                 AND (remote_thread_id = ?2 OR remote_task_id = ?2)",
                vec![s(environment), s(remote)],
                |r| Cols::new(r).text(),
            )
            .await?;
        ids.into_iter().map(TaskId::new).collect()
    }
}

impl Engine {
    /// Keep what the child there waits on with the task here.
    pub(crate) async fn record_remote_awaiting(
        &self,
        record: &RemoteTaskRecord,
        view: &Value,
    ) -> Result<()> {
        let awaiting = view["awaiting"].as_str().filter(|k| !k.trim().is_empty());
        if awaiting != record.awaiting.as_deref() {
            self.store
                .set_remote_awaiting(&record.task_id, awaiting)
                .await?;
        }
        Ok(())
    }

    /// Whether `remote` on `environment` is the child of a task from here.
    pub(crate) async fn has_remote_child(&self, environment: &str, remote: &str) -> Result<bool> {
        let tasks = self.store.remote_tasks_for(environment, remote).await?;
        Ok(!tasks.is_empty())
    }

    /// Whether `parent` here delegated the work the calling thread behind
    /// `key` ([`crate::peer::caller_key`]) does on another computer.
    pub(crate) async fn delegated_to(&self, parent: &ThreadId, key: &str) -> Result<bool> {
        for task in self.store.tasks_for_parent(parent, false).await? {
            if let Some(record) = self.store.remote_task(&task.id).await?
                && let Some(child) = &record.remote_thread_id
                && crate::peer::caller_key(&ThreadId::new(child)?) == key
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// A message went to `remote` (a thread on `environment`): arm the
    /// follow-up window regardless of whether the local task has finalized
    /// yet, so a send that races finalization never misses its reply.
    pub(crate) async fn mark_remote_followup(&self, environment: &str, remote: &str) -> Result<()> {
        let now = now_ms();
        for id in self.store.remote_tasks_for(environment, remote).await? {
            self.store
                .set_remote_followup(&id, Some(now + FOLLOWUP_MS), now + POLL_MS)
                .await?;
        }
        Ok(())
    }

    /// A status poll of a task that ended here: a new summary there is the
    /// follow-up's reply, delivered as a fresh result card.
    pub(crate) async fn follow_up_remote(
        &self,
        record: &RemoteTaskRecord,
        task: &TaskRecord,
        view: &Value,
    ) -> Result<()> {
        let hash = summary_hash(view);
        let summary = view["summary"].as_str().unwrap_or_default().trim();
        let new = !summary.is_empty()
            && match &record.summary_hash {
                Some(seen) => *seen != hash,
                // Finalized before the hash was kept (a cancel, an older
                // build): only the other computer's late-reply mark counts.
                None => summary.contains(LATE_REPLY_MARK),
            };
        let now = now_ms();
        if !new {
            let until = record.followup_until.filter(|u| *u > now);
            return self
                .store
                .set_remote_followup(&record.task_id, until, now + POLL_MS)
                .await;
        }
        // Record the hash first so a crash between writes never delivers the
        // same reply twice, and re-read `task` so we never overwrite a
        // delivery transition that happened during the poll.
        self.store
            .set_remote_summary(&record.task_id, &hash)
            .await?;
        let fresh = self.require_task(&task.id).await?;
        let reply = format!("{summary}\n\n(Ran on {}.)", record.environment_label);
        // Replies the parent has not read yet are kept, the new one appended.
        let result = match (&fresh.delivery, &fresh.result) {
            (Delivery::Pending, Some(earlier)) => format!("{earlier}\n\n---\n\n{reply}"),
            _ => reply,
        };
        self.store
            .move_task(
                &fresh.id,
                &[fresh.status],
                false,
                fresh.status,
                TaskPatch {
                    result: Some(Some(clip(&result, 60_000))),
                    delivery: Some(Delivery::Pending),
                    ..TaskPatch::default()
                },
            )
            .await?;
        Ok(())
    }

    /// Where a task here runs on another computer: its environment, its
    /// ids there (so the app can open the thread there), and what its
    /// child waits on. Nothing for a task that runs here.
    pub(crate) async fn remote_task_fields(&self, t: &TaskRecord, view: &mut Value) -> Result<()> {
        if t.child_thread.is_some() {
            return Ok(());
        }
        let Some(record) = self.store.remote_task(&t.id).await? else {
            return Ok(());
        };
        view["environment"] = json!(record.environment_label);
        view["environmentId"] = json!(record.environment_id);
        view["remoteTaskId"] = json!(record.remote_task_id);
        view["remoteThreadId"] = json!(record.remote_thread_id);
        if !t.status.is_terminal()
            && let Some(kind) = &record.awaiting
        {
            view["workState"] = json!("waiting_for_input");
            view["awaiting"] = json!(kind);
            view["awaitingMessage"] = json!(format!(
                "waiting for {} on {}",
                waiting_for(kind),
                record.environment_label
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_folder_refusal_sends_the_task_again_without_it() {
        let launch = json!({"task": "x", "workspace": {"path": "/r"}});
        let refused =
            json!({"ok": false, "error": "workspace_unsupported", "message": "no checkout"});
        let next = without_workspace(&launch, &refused).unwrap();
        assert!(next.get("workspace").is_none());
        assert_eq!(next["workspace_dropped"], "no checkout");
        // Sent again, it has no folder to refuse: never a loop.
        assert_eq!(without_workspace(&next, &refused), None);
        let other = json!({"ok": false, "error": "peer_refused"});
        assert_eq!(without_workspace(&launch, &other), None);
    }
}
