//! The durable record that a skill's folder is being written.
//!
//! A bundle lands as several files, `SKILL.md` last, and a folder without a
//! `SKILL.md` is otherwise someone else's: it is refused, never written
//! into. A process that died between the first file and the manifest
//! therefore left a folder every later install refused for good. The intent
//! is what tells the two apart. It is written before the folder is created
//! or any file in it changes, and removed only once the bundle is whole and
//! what it replaced is gone, so a folder that has one beside it is an
//! unfinished write of ours and may be finished or taken down.
//!
//! It is a file beside the skill folders, `/skills/.<name>.install-intent.json`,
//! not inside one: it has to exist before the folder does, and inside it
//! would be captured, synced and staged as part of the bundle. No skill can
//! carry the name (skill names start with a letter or digit) and every
//! lister of the skills root passes over files and dot names.

use std::collections::BTreeMap;

use ironclaw_filesystem::FilesystemError;
use ironclaw_host_api::{approval::sha256_digest_token, path::ScopedPath};
use serde::{Deserialize, Serialize};

use crate::validate_skill_name;

use super::{
    SkillManagementContext, SkillManagementError, SkillManagementErrorKind, USER_SKILLS_ROOT,
    filesystem_error, log_skill_filesystem_phase,
};

const INSTALL_INTENT_FILE_SUFFIX: &str = ".install-intent.json";
const MAX_INSTALL_INTENT_BYTES: usize = 4096;

/// How far the write had come when the record was last put down.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum InstallIntentPhase {
    /// Files are being written; the new `SKILL.md` may not be there yet.
    WritingFiles,
    /// The new bundle is whole; files it no longer has are being removed.
    RemovingStale,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct InstallIntentRecord {
    skill_name: String,
    /// [`bundle_digest`] of the bundle being written.
    bundle_digest: String,
    phase: InstallIntentPhase,
    /// Milliseconds since the Unix epoch.
    started_at: u64,
}

/// An intent that is on disk for as long as this is held unfinished.
pub(super) struct InstallIntent {
    path: ScopedPath,
    record: InstallIntentRecord,
}

impl InstallIntent {
    /// Put the intent down. Nothing of the skill may be touched before this
    /// returns. One left by an earlier, interrupted write is overwritten.
    pub(super) async fn begin(
        context: &SkillManagementContext,
        skill_name: &str,
        bundle_digest: String,
    ) -> Result<Self, SkillManagementError> {
        let intent = Self {
            path: install_intent_path(skill_name)?,
            record: InstallIntentRecord {
                skill_name: skill_name.to_string(),
                bundle_digest,
                phase: InstallIntentPhase::WritingFiles,
                started_at: unix_millis_now(),
            },
        };
        intent.write(context).await?;
        Ok(intent)
    }

    pub(super) async fn advance(
        &mut self,
        context: &SkillManagementContext,
        phase: InstallIntentPhase,
    ) -> Result<(), SkillManagementError> {
        self.record.phase = phase;
        self.write(context).await
    }

    /// Take the intent away: the bundle is whole and nothing stale is left,
    /// or everything written was taken down again.
    pub(super) async fn finish(
        self,
        context: &SkillManagementContext,
    ) -> Result<(), SkillManagementError> {
        delete_intent(context, &self.record.skill_name, &self.path).await
    }

    async fn write(&self, context: &SkillManagementContext) -> Result<(), SkillManagementError> {
        let bytes = serde_json::to_vec_pretty(&self.record).map_err(|error| {
            SkillManagementError::with_reason(
                SkillManagementErrorKind::InvalidInput,
                format!("skill install intent could not be encoded: {error}"),
            )
        })?;
        log_skill_filesystem_phase("write_install_intent", &self.record.skill_name, &self.path);
        context
            .filesystem
            .write_file(&context.scope, &self.path, &bytes)
            .await
            .map_err(filesystem_error)
    }
}

/// Whether a write of this skill was begun and never finished.
///
/// A record that does not parse counts: it sits at a name only this module
/// writes, and the one way it gets cut short is this process dying while
/// writing it, which is the interruption it exists to record. A record that
/// parses and names another skill, or one too large to be ours, does not.
pub(super) async fn install_intent_exists(
    context: &SkillManagementContext,
    skill_name: &str,
) -> Result<bool, SkillManagementError> {
    let path = install_intent_path(skill_name)?;
    let bytes = match context
        .filesystem
        .read_bytes_bounded(&context.scope, &path, MAX_INSTALL_INTENT_BYTES)
        .await
    {
        Ok(Some(bytes)) => bytes,
        Ok(None) => {
            tracing::debug!(
                skill_name,
                scoped_path = %path,
                "skill install intent is larger than any this writes; not taken as ours"
            );
            return Ok(false);
        }
        Err(FilesystemError::NotFound { .. }) => return Ok(false),
        Err(error) => return Err(filesystem_error(error)),
    };
    match serde_json::from_slice::<InstallIntentRecord>(&bytes) {
        Ok(record) if record.skill_name == skill_name => {
            tracing::debug!(
                skill_name,
                bundle_digest = %record.bundle_digest,
                phase = ?record.phase,
                started_at = record.started_at,
                "skill install intent found: an earlier write did not finish"
            );
            Ok(true)
        }
        Ok(record) => {
            tracing::debug!(
                skill_name,
                recorded_skill_name = %record.skill_name,
                "skill install intent names another skill; not taken as ours"
            );
            Ok(false)
        }
        Err(error) => {
            tracing::debug!(
                skill_name,
                %error,
                "skill install intent was cut short while being written; taken as ours"
            );
            Ok(true)
        }
    }
}

/// Remove whatever intent is recorded for the skill; none is not an error.
pub(super) async fn clear_install_intent(
    context: &SkillManagementContext,
    skill_name: &str,
) -> Result<(), SkillManagementError> {
    delete_intent(context, skill_name, &install_intent_path(skill_name)?).await
}

/// One digest for a whole bundle, the same whatever order its files come in.
pub(super) fn bundle_digest<'a>(files: impl IntoIterator<Item = (&'a str, &'a [u8])>) -> String {
    let by_path: BTreeMap<&str, String> = files
        .into_iter()
        .map(|(path, contents)| (path, sha256_digest_token(contents)))
        .collect();
    // Bundle paths hold no control characters, so a line per file is
    // unambiguous.
    let mut listing = String::new();
    for (path, digest) in by_path {
        listing.push_str(path);
        listing.push('\n');
        listing.push_str(&digest);
        listing.push('\n');
    }
    sha256_digest_token(listing.as_bytes())
}

async fn delete_intent(
    context: &SkillManagementContext,
    skill_name: &str,
    path: &ScopedPath,
) -> Result<(), SkillManagementError> {
    log_skill_filesystem_phase("clear_install_intent", skill_name, path);
    match context.filesystem.delete(&context.scope, path).await {
        Ok(()) | Err(FilesystemError::NotFound { .. }) => Ok(()),
        Err(error) => Err(filesystem_error(error)),
    }
}

fn install_intent_path(skill_name: &str) -> Result<ScopedPath, SkillManagementError> {
    if !validate_skill_name(skill_name) {
        return Err(SkillManagementError::new(
            SkillManagementErrorKind::InvalidInput,
        ));
    }
    ScopedPath::new(format!(
        "{}/.{skill_name}{INSTALL_INTENT_FILE_SUFFIX}",
        USER_SKILLS_ROOT.trim_end_matches('/')
    ))
    .map_err(|error| {
        SkillManagementError::with_reason(
            SkillManagementErrorKind::InvalidInput,
            format!("invalid skill install intent path: {error}"),
        )
    })
}

fn unix_millis_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since_epoch| {
            u64::try_from(since_epoch.as_millis()).unwrap_or(u64::MAX)
        })
}
