//! The owner's installed skills read straight from the skill store, so the
//! orchestrator can mirror each profile's set for CLI agents.
//!
//! Moved out of `ironclaw_composition` (`runtime/cli_skills.rs`): it is the
//! store-backed implementation of this module's [`UserSkillFiles`] port.

use std::collections::HashSet;
use std::sync::Arc;

use async_trait::async_trait;
use ironclaw_filesystem::{FileType, RootFilesystem, ScopedFilesystem};
use ironclaw_host_api::path::ScopedPath;
use ironclaw_host_api::resource::ResourceScope;

use super::{SkillFiles, UserSkillFiles};

/// Same root the first-party skill extension reads user skills from.
const USER_SKILLS_ROOT: &str = "/skills";
const MAX_SKILLS: usize = 512;
const MAX_FILES_PER_SKILL: usize = 64;
const MAX_DEPTH: usize = 4;
const MAX_TOTAL_BYTES: usize = 32 * 1024 * 1024;

pub struct StoreUserSkillFiles<F>
where
    F: RootFilesystem + 'static,
{
    filesystem: Arc<ScopedFilesystem<F>>,
    owner: ResourceScope,
    max_total_bytes: usize,
}

impl<F> StoreUserSkillFiles<F>
where
    F: RootFilesystem + 'static,
{
    pub fn new(filesystem: Arc<ScopedFilesystem<F>>, owner: ResourceScope) -> Self {
        Self {
            filesystem,
            owner,
            max_total_bytes: MAX_TOTAL_BYTES,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_max_total_bytes(mut self, max_total_bytes: usize) -> Self {
        self.max_total_bytes = max_total_bytes;
        self
    }

    fn path(raw: &str) -> Result<ScopedPath, String> {
        ScopedPath::new(raw).map_err(|e| e.to_string())
    }

    /// Every file under `dir`, as paths relative to `base`. Dot-files
    /// (install metadata) stay behind. Returns `Ok(false)` if adding this
    /// skill would exceed `remaining`, so an oversized skill is skipped
    /// instead of breaking every CLI turn.
    async fn files(
        &self,
        base: &str,
        dir: &str,
        depth: usize,
        out: &mut Vec<(String, Vec<u8>)>,
        remaining: &mut usize,
    ) -> Result<bool, String> {
        let entries = self
            .filesystem
            .list_dir(&self.owner, &Self::path(dir)?)
            .await
            .map_err(|e| e.to_string())?;
        for entry in entries {
            if entry.name.starts_with('.') || out.len() >= MAX_FILES_PER_SKILL {
                continue;
            }
            let child = format!("{dir}/{}", entry.name);
            match entry.file_type {
                FileType::Directory if depth < MAX_DEPTH => {
                    if !Box::pin(self.files(base, &child, depth + 1, out, remaining)).await? {
                        return Ok(false);
                    }
                }
                FileType::File => {
                    let bytes = self
                        .filesystem
                        .read_bytes(&self.owner, &Self::path(&child)?)
                        .await
                        .map_err(|e| e.to_string())?;
                    if bytes.len() > *remaining {
                        return Ok(false);
                    }
                    *remaining -= bytes.len();
                    let relative = child
                        .strip_prefix(base)
                        .unwrap_or(&child)
                        .trim_start_matches('/');
                    out.push((relative.to_string(), bytes));
                }
                _ => {}
            }
        }
        Ok(true)
    }

    async fn read_skills(&self, hidden: &HashSet<String>) -> Result<Vec<SkillFiles>, String> {
        let mut entries = self
            .filesystem
            .list_dir(&self.owner, &Self::path(USER_SKILLS_ROOT)?)
            .await
            .map_err(|e| e.to_string())?;
        // Deterministic ordering across storage backends and machines.
        entries.sort_by(|left, right| left.name.cmp(&right.name));
        let mut budget = self.max_total_bytes;
        let mut skills = Vec::new();
        for entry in entries.into_iter().take(MAX_SKILLS) {
            if entry.file_type != FileType::Directory
                || entry.name.starts_with('.')
                || hidden.contains(&entry.name)
            {
                continue;
            }
            let base = format!("{USER_SKILLS_ROOT}/{}", entry.name);
            let mut files = Vec::new();
            let mut skill_remaining = budget;
            if !self
                .files(&base, &base, 0, &mut files, &mut skill_remaining)
                .await?
            {
                tracing::warn!(
                    skill = %entry.name,
                    remaining_bytes = budget,
                    "skipping oversized skill in CLI profile mirror; remaining skills stay available"
                );
                continue;
            }
            // A folder without SKILL.md is not a skill.
            if files.iter().any(|(path, _)| path == "SKILL.md") {
                budget = skill_remaining;
                skills.push(SkillFiles {
                    name: entry.name,
                    files,
                });
            }
        }
        Ok(skills)
    }
}

#[async_trait]
impl<F> UserSkillFiles for StoreUserSkillFiles<F>
where
    F: RootFilesystem + 'static,
{
    async fn user_skills(&self) -> Result<Vec<SkillFiles>, String> {
        self.read_skills(&HashSet::new()).await
    }

    async fn visible_user_skills(
        &self,
        hidden: &HashSet<String>,
    ) -> Result<Vec<SkillFiles>, String> {
        self.read_skills(hidden).await
    }
}

#[cfg(test)]
#[path = "store_skill_files_tests.rs"]
mod tests;
