//! Taking back what a result changed in the code, and putting it back again.
//!
//! The change kept with the result (`crate::code_changes`) is applied to the
//! thread's folder in reverse, by git, as a whole or not at all: where the
//! files were changed again since, nothing is touched and the person is told
//! so. Commits stay as they are; only the files go back. That it was taken
//! back is written down with the change, and the thread's agent is told with
//! the next message, or it would go on from files that are not there.

use std::io::Write as _;

use ironclaw_host_api::ids::ThreadId;
use libsql::Value;

use crate::engine::Engine;
use crate::error::OrchestratorError;
use crate::model::{
    Author, ThreadRecord, TransferDelivery, TransferId, TransferKind, TransferRecord,
    TransferStatus, TransferStrategy, now_ms,
};
use crate::repo::Repo;
use crate::store::{Store, s};

type Result<T> = std::result::Result<T, OrchestratorError>;

// Written like every context the engine puts before a person's words
// (`crate::handoff::strip_context`), so nobody is shown it as theirs.
const UNDONE_NOTE: &str = "Context handoff (what the person did since).\nThe person took back what \
     your last result changed in the code. The files are as they were before it. Do not put it back \
     unless they ask.\n\n[End of context handoff]";
const AGAIN_NOTE: &str = "Context handoff (what the person did since).\nThe person put back what \
     your last result changed in the code, after taking it back. The files are as you left them.\
     \n\n[End of context handoff]";

impl Repo<'_> {
    /// Apply `patch` to the files, backwards if `reverse`: all of it, or
    /// nothing. Whether it fitted.
    async fn apply(&self, patch: &str, reverse: bool) -> Result<bool> {
        let patch = patch.to_string();
        let written = tokio::task::spawn_blocking(move || {
            let mut file = tempfile::NamedTempFile::new()?;
            file.write_all(patch.as_bytes())?;
            file.flush().map(|()| file)
        });
        let kept = |error: String| OrchestratorError::Store(format!("write the change: {error}"));
        let file = written.await.map_err(|error| kept(error.to_string()))?;
        let file = file.map_err(|error| kept(error.to_string()))?;
        let path = file.path().to_string_lossy();
        let mut args = vec!["apply", "--whitespace=nowarn"];
        if reverse {
            args.push("--reverse");
        }
        args.push(&path);
        let out = self.git.capture(&self.root, &args, 4 * 1024).await?;
        if !out.success() {
            tracing::debug!(stderr = %out.stderr, "a change does not fit the files any more");
        }
        Ok(out.success())
    }
}

impl Engine {
    /// Take back what the latest result of `thread` changed in `repo`, or put
    /// it back `again`. What is said of it.
    pub(crate) async fn undo_result(
        &self,
        thread: &ThreadRecord,
        repo: &Repo<'_>,
        again: bool,
    ) -> Result<String> {
        let id = &thread.thread_id;
        let refuse = |code: &'static str, message: &str| {
            Err(OrchestratorError::request(code, message.to_string()))
        };
        let latest = self.store().latest_outcome(id).await?;
        let kept = self.store().change_of_result(id).await?;
        let latest = latest.and_then(|o| Some((o.run_id, o.changed?)));
        let (Some((run_id, change)), Some(patch)) = (latest, kept) else {
            return refuse("nothing_changed", "Its last result changed no code.");
        };
        if change.undone != again {
            let already = if again {
                "It was not taken back."
            } else {
                "It was taken back already."
            };
            return refuse("already_so", already);
        }
        if patch.truncated {
            return refuse(
                "too_large",
                "The change is too large to be taken back here. Ask the agent to do it.",
            );
        }
        if self.is_worked_in(&repo.root) {
            return refuse(
                "folder_busy",
                "An agent is working in that folder. Try again once it is done.",
            );
        }
        if !repo.apply(&patch.patch, !again).await? {
            return refuse(
                "changed_since",
                "The files were changed again since, so nothing was touched. Say what should be \
                 different instead.",
            );
        }
        self.store().set_undone(id, &run_id, !again).await?;
        self.tell_of_undo(id, again).await?;
        let (files, verb) = match change.files {
            1 => ("1 file".to_string(), "is"),
            n => (format!("{n} files"), "are"),
        };
        Ok(if again {
            format!("{files} {verb} changed again.")
        } else {
            format!("{files} {verb} as before.")
        })
    }

    /// The agent hears of it with the next message. One that never heard of
    /// the undoing need not hear that it was undone in turn.
    async fn tell_of_undo(&self, id: &ThreadId, again: bool) -> Result<()> {
        let about = [UNDONE_NOTE, AGAIN_NOTE];
        for note in self.store().pending_next_message(id).await? {
            let ours = note.handoff.as_deref().is_some_and(|n| about.contains(&n));
            if ours && self.store().consume_transfer(&note.id).await? {
                return Ok(());
            }
        }
        let note = if again { AGAIN_NOTE } else { UNDONE_NOTE };
        self.store()
            .insert_transfer(&TransferRecord {
                id: TransferId::generate(),
                kind: TransferKind::RestartNote,
                source_thread: id.clone(),
                target_thread: Some(id.clone()),
                source_point: None,
                base_point: None,
                strategy: TransferStrategy::Note,
                status: TransferStatus::Pending,
                delivery: TransferDelivery::NextMessage,
                handoff: Some(note.to_string()),
                created_by: Author::User,
                created_at: now_ms(),
                consumed_at: None,
                unattended: false,
            })
            .await
    }
}

impl Store {
    async fn set_undone(&self, thread: &ThreadId, run_id: &str, undone: bool) -> Result<()> {
        let at = if undone {
            Value::Integer(now_ms())
        } else {
            Value::Null
        };
        self.exec(
            "UPDATE orch_code_changes SET undone_at = ?3 WHERE thread_id = ?1 AND run_id = ?2",
            vec![s(thread.as_str()), s(run_id), at],
        )
        .await?;
        Ok(())
    }

    /// Add the column to a table from before a change could be taken back.
    pub(crate) async fn upgrade_code_changes_schema(&self) -> Result<()> {
        self.add_column_once("orch_code_changes", "undone_at", "INTEGER")
            .await
    }
}
