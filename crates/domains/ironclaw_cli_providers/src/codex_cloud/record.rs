//! What ZLO durably knows about a thread's Cloud session: whose it is, the
//! Cloud thread it resumes, and whether a run was sent whose end nobody
//! saw. Written before the CLI starts, so a crash at any later point still
//! reads as "sent" and nothing is sent twice.

use std::path::{Path, PathBuf};

use ironclaw_orchestrator::model::ThreadRecord;
use ironclaw_orchestrator::runtime::RuntimeError;
use serde::{Deserialize, Serialize};

use crate::session_import::files::write_private;

const VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SessionRecord {
    version: u32,
    thread_id: String,
    tenant_id: String,
    user_id: String,
    /// Digest of the ChatGPT account and person (`account.rs`).
    pub(super) account: String,
    pub(super) environment: String,
    pub(super) root: PathBuf,
    /// The model the Cloud thread was created with; Cloud keeps it.
    pub(super) model: Option<String>,
    /// The Cloud thread's UUID, once Codex named it.
    pub(super) cloud_thread: Option<String>,
    /// The ZLO run that was sent and has no confirmed end.
    pub(super) open_run: Option<String>,
}

impl SessionRecord {
    pub(super) fn new(
        thread: &ThreadRecord,
        account: String,
        environment: &str,
        root: &Path,
        model: Option<String>,
    ) -> Self {
        Self {
            version: VERSION,
            thread_id: thread.thread_id.as_str().to_string(),
            tenant_id: thread.scope.tenant_id.as_str().to_string(),
            user_id: thread.scope.user_id.as_str().to_string(),
            account,
            environment: environment.to_string(),
            root: root.to_path_buf(),
            model,
            cloud_thread: None,
            open_run: None,
        }
    }

    pub(super) fn belongs_to(&self, thread: &ThreadRecord) -> bool {
        self.version == VERSION
            && self.thread_id == thread.thread_id.as_str()
            && self.tenant_id == thread.scope.tenant_id.as_str()
            && self.user_id == thread.scope.user_id.as_str()
    }

    /// Nothing of it is on Cloud, as far as ZLO knows for certain.
    pub(super) fn unused(&self) -> bool {
        self.cloud_thread.is_none() && self.open_run.is_none()
    }
}

fn unavailable(error: &std::io::Error) -> RuntimeError {
    RuntimeError::Unavailable(format!("Codex Cloud session record: {}", error.kind()))
}

/// The session's record; one that cannot be read or understood is an error,
/// never "no session yet".
pub(super) async fn load(file: &Path) -> Result<Option<SessionRecord>, RuntimeError> {
    let raw = match tokio::fs::read(file).await {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(unavailable(&e)),
    };
    serde_json::from_slice(&raw).map(Some).map_err(|error| {
        tracing::debug!(
            line = error.line(),
            "codex cloud: session record unreadable"
        );
        RuntimeError::Unavailable("Codex Cloud session record is unreadable".into())
    })
}

/// Replace the record atomically; durable once this returns.
pub(super) async fn save(file: &Path, record: &SessionRecord) -> Result<(), RuntimeError> {
    let body = serde_json::to_vec(record)
        .map_err(|e| RuntimeError::Unavailable(format!("Codex Cloud session record: {e}")))?;
    let next = file.with_extension("json.next");
    async {
        write_private(&next, &body).await?;
        tokio::fs::rename(&next, file).await?;
        match file.parent() {
            Some(dir) => tokio::fs::File::open(dir).await?.sync_all().await,
            None => Ok(()),
        }
    }
    .await
    .map_err(|e| unavailable(&e))
}
