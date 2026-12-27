//! Explicit machine consent. A synced planet alone can never opt in.
use super::{GardenPolicy, Path, PathBuf, Provider};
use crate::codex_cloud::config::{CloudConfigError, read_private};
use CloudConfigError::Invalid;
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Settings {
    pub account: String,
    pub garden: GardenPolicy,
    repositories: Vec<Mapping>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Mapping {
    root: PathBuf,
    project: Option<String>,
    reader: Option<String>,
    allow_repository_upload: Option<bool>,
}

#[derive(Clone)]
pub(super) enum Target {
    Claude { reader: PathBuf },
    Antigravity { project: String },
}

impl Settings {
    pub(super) fn read(provider: Provider, state: &Path) -> Result<Option<Self>, CloudConfigError> {
        let Some(settings) = read_private::<Self>(&state.join("config.json"))? else {
            return Ok(None);
        };
        if settings.account.len() != 64 || !settings.account.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(Invalid("pin the account printed by the worker check"));
        }
        if settings.garden.roots().next().is_none()
            || settings
                .garden
                .roots()
                .any(|root| settings.target(provider, state, root).is_none())
        {
            return Err(Invalid(
                "each profile needs exactly one valid repository and cloud destination",
            ));
        }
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
                if !canonical_repo(&reader)
                    || reader.starts_with(root)
                    || self
                        .repositories
                        .iter()
                        .any(|r| r.root.starts_with(&reader))
                {
                    return None;
                }
                Some(Target::Claude { reader })
            }
            (Provider::Antigravity, Some(project), None, None)
                if !project.is_empty()
                    && project.len() <= 48
                    && !project.starts_with('-')
                    && project.trim() == project
                    && project
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b" ._()-".contains(&b)) =>
            {
                Some(Target::Antigravity {
                    project: project.clone(),
                })
            }
            _ => None,
        }
    }
}

fn canonical_repo(path: &Path) -> bool {
    path.is_absolute()
        && path.canonicalize().is_ok_and(|p| p == path)
        && path
            .join(".git")
            .symlink_metadata()
            .is_ok_and(|m| m.is_dir())
}
