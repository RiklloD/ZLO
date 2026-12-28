//! Explicit machine consent. A synced planet alone can never opt in. The
//! person's switch in the app writes it (`cloud_setup.rs`), or they do.
use super::{Arc, GardenPolicy, Path, PathBuf, Provider};
use crate::codex_cloud::config::{CloudConfigError, read_private};
use CloudConfigError::Invalid;
use serde::{Deserialize, Serialize};

/// The record as it is on disk.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Record {
    pub account: String,
    pub garden: GardenPolicy,
    pub repositories: Vec<Mapping>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Mapping {
    pub root: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reader: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_repository_upload: Option<bool>,
}

/// What the lane runs by: the record's planets whose repository and
/// destination hold.
pub(crate) struct Settings {
    pub account: String,
    pub garden: Arc<GardenPolicy>,
    repositories: Vec<Mapping>,
}

#[derive(Clone)]
pub(super) enum Target {
    Claude { reader: PathBuf },
    Antigravity { project: String },
}

impl Settings {
    pub(crate) fn read(provider: Provider, state: &Path) -> Result<Option<Self>, CloudConfigError> {
        let Some(record) = read_private::<Record>(&state.join("config.json"))? else {
            return Ok(None);
        };
        if record.account.len() != 64 || !record.account.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(Invalid("pin the account printed by the worker check"));
        }
        let mut settings = Self {
            account: record.account,
            garden: Arc::new(GardenPolicy::clone(&record.garden)),
            repositories: record.repositories,
        };
        // A repository that moved away takes its own planet off the lane,
        // not the others.
        let mut garden = record.garden;
        garden.retain(|root| settings.target(provider, state, root).is_some());
        settings.garden = Arc::new(garden);
        Ok(Some(settings))
    }

    pub(super) fn target(&self, provider: Provider, state: &Path, root: &Path) -> Option<Target> {
        let mut entries = self.repositories.iter().filter(|r| r.root == root);
        let entry = entries.next()?;
        if entries.next().is_some() || !canonical_repo(root) {
            return None;
        }
        match (
            provider,
            entry.project.as_ref(),
            entry.reader.as_ref(),
            entry.allow_repository_upload,
        ) {
            (Provider::Claude, None, Some(name), Some(true))
                if name.len() <= 64
                    && !name.is_empty()
                    && name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')) =>
            {
                let reader = state.join("readers").join(name);
                // Teleport is allowed to switch branches here, nowhere else.
                // `reader.rs` makes it before a run that finds it missing.
                if reader.starts_with(root)
                    || self
                        .repositories
                        .iter()
                        .any(|r| r.root.starts_with(&reader))
                {
                    return None;
                }
                Some(Target::Claude { reader })
            }
            (Provider::Antigravity, Some(project), None, None) if project_ok(project) => {
                Some(Target::Antigravity {
                    project: project.clone(),
                })
            }
            _ => None,
        }
    }
}

/// A remote project's name goes onto a command line and is looked for on
/// the screen.
pub(crate) fn project_ok(project: &str) -> bool {
    !project.is_empty()
        && project.len() <= 48
        && !project.starts_with('-')
        && project.trim() == project
        && project
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b" ._()-".contains(&b))
}

pub(crate) fn canonical_repo(path: &Path) -> bool {
    path.is_absolute()
        && path.canonicalize().is_ok_and(|p| p == path)
        && path
            .join(".git")
            .symlink_metadata()
            .is_ok_and(|m| m.is_dir())
}
