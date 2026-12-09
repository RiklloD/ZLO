//! A native fork: the new thread resumes a copy of its source's session, so
//! the CLI replays the same prompt prefix instead of a rewritten digest.

use ironclaw_host_api::ids::ThreadId;
use ironclaw_orchestrator::model::ThreadRecord;
use ironclaw_orchestrator::runtime::{CreateThread, CreatedThread, RuntimeError};

use super::{ClaudeCliRuntime, imports_dir, transcript};

impl ClaudeCliRuntime {
    pub(super) async fn fork_session(
        &self,
        source: &ThreadRecord,
        request: CreateThread,
    ) -> Result<CreatedThread, RuntimeError> {
        let source_session = source
            .native_session_id
            .as_deref()
            .ok_or(RuntimeError::Unsupported("source has no claude session"))?;
        let source_path =
            self.find_transcript(source_session)
                .await
                .ok_or(RuntimeError::Unsupported(
                    "source transcript not on disk yet",
                ))?;
        let thread_id = ThreadId::new(uuid::Uuid::new_v4().to_string())
            .map_err(|e| RuntimeError::Rejected(e.to_string()))?;
        let fork_session_id = uuid::Uuid::new_v4().to_string();
        let dest_path = source_path.with_file_name(format!("{fork_session_id}.jsonl"));
        if !transcript::clone_for_fork(&source_path, &dest_path, &fork_session_id).await? {
            return Err(RuntimeError::Unsupported(
                "source transcript has no messages yet",
            ));
        }
        // Carry an imported workspace record along so `--resume` finds the
        // forked transcript in the exact same directory.
        let src_import = imports_dir(&self.config.work_dir).join(format!("{source_session}.json"));
        let dst_import = imports_dir(&self.config.work_dir).join(format!("{fork_session_id}.json"));
        if let Err(e) = tokio::fs::copy(&src_import, &dst_import).await
            && e.kind() != std::io::ErrorKind::NotFound
        {
            tracing::debug!(error = %e.kind(), "claude fork: import record copy skipped");
        }
        if let Ok(mut dirs) = self.work_dirs.lock()
            && let Some(dir) = dirs.get(&source.thread_id).cloned()
        {
            dirs.insert(thread_id.clone(), dir);
        }
        Ok(CreatedThread {
            thread_id,
            native_session_id: Some(fork_session_id),
            provider: Some(self.config.runtime_id.clone()),
            model: request.model,
        })
    }
}
