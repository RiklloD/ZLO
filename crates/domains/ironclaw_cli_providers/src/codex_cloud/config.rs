//! Which repositories may run on Codex Cloud, and for which profiles: one
//! host-owned file, never a repository, a profile or anything a model wrote.
//! The person's switch in the app writes it (`cloud_setup.rs`), or they do.
//! [`Live`] reads it again when it changed, so nothing has to restart.

use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use ironclaw_orchestrator::placement::GardenPolicy;
use nix::fcntl::OFlag;
use serde::{Deserialize, Serialize};

/// A config larger than this is not one.
const MAX_CONFIG_BYTES: u64 = 256 * 1024;

/// Why the lane stays off. No variant carries a path or file contents.
#[derive(Debug, thiserror::Error)]
pub enum CloudConfigError {
    #[error("the cloud config could not be read: {0}")]
    Unreadable(std::io::ErrorKind),
    #[error("the cloud config or its folder can be changed by other users")]
    NotPrivate,
    #[error("the cloud config is not valid: line {line}, column {column}")]
    Malformed { line: usize, column: usize },
    #[error("the cloud config is not usable: {0}")]
    Invalid(&'static str),
}

impl From<std::io::Error> for CloudConfigError {
    fn from(error: std::io::Error) -> Self {
        Self::Unreadable(error.kind())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Document {
    pub repositories: Vec<RepositoryEntry>,
    pub garden: GardenPolicy,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RepositoryEntry {
    pub root: PathBuf,
    pub environment_id: String,
}

/// One repository and the saved Cloud environment that holds it.
#[derive(Debug, Clone)]
struct Repository {
    /// Canonical.
    root: PathBuf,
    environment: String,
}

/// The checked config (see [`load_settings`]).
#[derive(Debug, Clone)]
pub struct CodexCloudSettings {
    repositories: Vec<Repository>,
    policy: Arc<GardenPolicy>,
}

impl CodexCloudSettings {
    pub(super) fn policy(&self) -> &Arc<GardenPolicy> {
        &self.policy
    }

    /// The repository rooted exactly at `folder`, as `(canonical root,
    /// environment)`: a subfolder, a worktree or a nested repository is not
    /// what was mapped.
    pub(super) fn environment_for(&self, folder: &Path) -> Option<(&Path, &str)> {
        let folder = std::fs::canonicalize(folder).ok()?; // silent-ok: a folder that is gone matches nothing
        self.repositories
            .iter()
            .find(|r| r.root == folder)
            .map(|r| (r.root.as_path(), r.environment.as_str()))
    }
}

/// Read the config at `path`. `Ok(None)` when there is none: the lane is
/// opt-in. Anything doubtful is an error, and the lane stays off.
pub fn load_settings(path: &Path) -> Result<Option<CodexCloudSettings>, CloudConfigError> {
    read_private::<Document>(path)?.map(check).transpose()
}

/// Shared by the CLI cloud lanes. Never follow a link or accept an
/// operator configuration writable by another account.
pub(crate) fn read_private<T: serde::de::DeserializeOwned>(
    path: &Path,
) -> Result<Option<T>, CloudConfigError> {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags((OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK).bits())
        .open(path);
    let file = match file {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let meta = file.metadata()?;
    if !meta.is_file() || meta.len() > MAX_CONFIG_BYTES {
        return Err(CloudConfigError::Invalid("not a small regular file"));
    }
    let folder = path
        .parent()
        .ok_or(CloudConfigError::Invalid("it has no folder"))?;
    if !private(&meta) || !private(&std::fs::metadata(folder)?) {
        return Err(CloudConfigError::NotPrivate);
    }
    let mut raw = Vec::new();
    file.take(MAX_CONFIG_BYTES).read_to_end(&mut raw)?;
    let document: T = serde_json::from_slice(&raw).map_err(|e| CloudConfigError::Malformed {
        line: e.line(),
        column: e.column(),
    })?;
    Ok(Some(document))
}

/// Replace the record at `path`, in the form [`read_private`] accepts.
pub(crate) async fn write_private(path: &Path, record: &impl Serialize) -> std::io::Result<()> {
    let mut body = serde_json::to_vec_pretty(record)?;
    body.push(b'\n');
    let next = path.with_extension(format!("json.{}", uuid::Uuid::new_v4().simple()));
    crate::session_import::files::write_private(&next, &body).await?;
    tokio::fs::rename(&next, path).await
}

/// What tells one state of the record from another without reading it: the
/// file and who may write it, and who may replace it in its folder.
type Stamp = (u64, i64, i64, u64, u32, u32);

type Reader<T> = Box<dyn Fn() -> Result<Option<T>, CloudConfigError> + Send + Sync>;

/// A record read again whenever it changed. One that is missing, doubtful or
/// for others to write counts as none: nothing goes to the cloud.
pub(crate) struct Live<T> {
    path: PathBuf,
    read: Reader<T>,
    seen: Mutex<Option<(Stamp, Option<Arc<T>>)>>,
}

impl<T> Live<T> {
    pub(crate) fn new(
        path: PathBuf,
        read: impl Fn() -> Result<Option<T>, CloudConfigError> + Send + Sync + 'static,
    ) -> Self {
        Self {
            path,
            read: Box::new(read),
            seen: Mutex::new(None),
        }
    }

    fn stamp(&self) -> Option<Stamp> {
        let file = std::fs::symlink_metadata(&self.path).ok()?; // silent-ok: no record, nothing allowed
        let folder = std::fs::metadata(self.path.parent()?).ok()?; // silent-ok: as above
        let (ino, at, nanos) = (file.ino(), file.ctime(), file.ctime_nsec());
        Some((ino, at, nanos, file.len(), folder.mode(), folder.uid()))
    }

    pub(crate) fn get(&self) -> Option<Arc<T>> {
        let stamp = self.stamp()?;
        let mut seen = self.seen.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((at, record)) = seen.as_ref()
            && *at == stamp
        {
            return record.clone();
        }
        let record = (self.read)().unwrap_or_else(|error| {
            tracing::debug!(%error, "cloud record not used");
            None
        });
        let record = record.map(Arc::new);
        *seen = Some((stamp, record.clone()));
        record
    }
}

/// Owned by the person running ZLO, and nobody else may write it.
fn private(meta: &std::fs::Metadata) -> bool {
    meta.uid() == nix::unistd::Uid::effective().as_raw() && meta.mode() & 0o022 == 0
}

fn check(document: Document) -> Result<CodexCloudSettings, CloudConfigError> {
    let mut repositories: Vec<Repository> = Vec::new();
    for entry in document.repositories {
        if !environment_id_ok(&entry.environment_id) {
            return Err(CloudConfigError::Invalid("an environment id is malformed"));
        }
        if !entry.root.is_absolute() {
            return Err(CloudConfigError::Invalid("a repository root is relative"));
        }
        // A repository that moved away takes its own planets off the lane,
        // not the others'.
        let Ok(root) = std::fs::canonicalize(&entry.root) else {
            continue;
        };
        if !root.join(".git").exists() {
            continue;
        }
        if repositories.iter().any(|r| r.root == root) {
            return Err(CloudConfigError::Invalid("a repository is mapped twice"));
        }
        repositories.push(Repository {
            root,
            environment: entry.environment_id,
        });
    }
    let mut policy = document.garden;
    policy.retain(|root| {
        let root = std::fs::canonicalize(root);
        root.is_ok_and(|root| repositories.iter().any(|r| r.root == root))
    });
    Ok(CodexCloudSettings {
        repositories,
        policy: Arc::new(policy),
    })
}

/// An id goes onto a command line: one plain word, never a flag.
pub(crate) fn environment_id_ok(id: &str) -> bool {
    id.len() <= 128
        && id.starts_with(|c: char| c.is_ascii_alphanumeric())
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
}
