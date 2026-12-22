use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
};

use ironclaw_filesystem::{FileType, FilesystemError, FilesystemOperation};
use ironclaw_host_api::path::ScopedPath;

use crate::{
    INSTALL_METADATA_FILE_NAME, InstalledSkillMetadata, MAX_INSTALL_METADATA_BYTES,
    normalize_safe_relative_path, validate_skill_name,
};

use super::{
    SKILL_FILE_NAME, SkillInstallSource, SkillManagementContext, SkillManagementError,
    SkillManagementErrorKind, SkillSource, USER_SKILLS_ROOT, filesystem_error,
    install_intent::{InstallIntent, InstallIntentPhase, bundle_digest, install_intent_exists},
    log_skill_filesystem_phase, scoped_sibling, skill_mutation_lock, skill_root_scoped_path,
    skill_scoped_path, stat_optional,
};

pub const MAX_INSTALL_BUNDLE_FILES: usize = 256;
pub const MAX_INSTALL_BUNDLE_FILE_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_INSTALL_BUNDLE_TOTAL_BYTES: usize = 20 * 1024 * 1024;
// A skill already here (written by its person, imported from disk, or
// synced from their other computer) is read whole within these bounds: wider
// than what an install takes from outside, so a large skill of the person's
// own can be kept, replaced and synced. Still bounded, so one skill cannot
// exhaust memory.
pub(super) const MAX_SKILL_SNAPSHOT_FILES: usize = 8_192;
const MAX_SKILL_SNAPSHOT_ENTRIES: usize = MAX_SKILL_SNAPSHOT_FILES * 4;
pub(super) const MAX_SKILL_SNAPSHOT_FILE_BYTES: usize = 64 * 1024 * 1024;
#[cfg(not(test))]
pub(super) const MAX_SKILL_SNAPSHOT_TOTAL_BYTES: usize = 256 * 1024 * 1024;
// Small enough for a test to go past without holding hundreds of MiB.
#[cfg(test)]
pub(super) const MAX_SKILL_SNAPSHOT_TOTAL_BYTES: usize = 24 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SkillInstallFile<'a> {
    pub relative_path: &'a str,
    pub contents: &'a [u8],
}

/// Validate and canonicalize a package-relative install destination.
pub fn normalize_install_bundle_relative_path(path: &str) -> Result<String, SkillManagementError> {
    normalize_install_relative_path(path)
}

pub(crate) struct SkillBundleSnapshot {
    files: Vec<OwnedSkillBundleFile>,
    source: SkillSource,
}

struct OwnedSkillBundleFile {
    relative_path: String,
    contents: Vec<u8>,
}

/// Takes a skill's bundle for keeping just before it is replaced or
/// removed.
#[async_trait::async_trait]
pub trait ReplacedBundleKeeper: Send + Sync {
    /// Keep `files`, the bundle of `skill_name` as it is now. `Err`: it
    /// could not be kept, and the skill then stays as it is.
    async fn keep(&self, skill_name: &str, files: &[(String, Vec<u8>)]) -> Result<(), String>;
}

impl SkillBundleSnapshot {
    /// Every file of the bundle, by its path inside the skill.
    pub(crate) fn into_files(self) -> Vec<(String, Vec<u8>)> {
        self.files
            .into_iter()
            .map(|file| (file.relative_path, file.contents))
            .collect()
    }

    /// A bundle from files carried from elsewhere. Paths are checked when it
    /// is restored; its source is read from its install metadata, as a
    /// capture does.
    pub(crate) fn from_files(files: Vec<(String, Vec<u8>)>) -> Self {
        let source = files
            .iter()
            .find(|(path, _)| path == INSTALL_METADATA_FILE_NAME)
            .map(|(_, contents)| install_metadata_source(SkillSource::User, contents))
            .unwrap_or(SkillSource::User);
        Self {
            files: files
                .into_iter()
                .map(|(relative_path, contents)| OwnedSkillBundleFile {
                    relative_path,
                    contents,
                })
                .collect(),
            source,
        }
    }
}

pub(crate) async fn capture_skill_bundle(
    context: &SkillManagementContext,
    skill_name: &str,
) -> Result<SkillBundleSnapshot, SkillManagementError> {
    if !validate_skill_name(skill_name) {
        return Err(SkillManagementError::new(
            SkillManagementErrorKind::InvalidInput,
        ));
    }
    let mutation_lock = skill_mutation_lock(skill_name);
    let _mutation_guard = mutation_lock.lock().await;
    capture_unlocked(context, skill_name).await
}

/// Hands the whole bundle of `skill_name` to `keeper`. The caller holds the
/// skill's mutation lock.
pub(super) async fn keep_whole(
    context: &SkillManagementContext,
    skill_name: &str,
    keeper: &dyn ReplacedBundleKeeper,
) -> Result<(), SkillManagementError> {
    let files = capture_unlocked(context, skill_name).await?.into_files();
    keeper.keep(skill_name, &files).await.map_err(|why| {
        SkillManagementError::with_reason(
            SkillManagementErrorKind::Conflict,
            format!("the skill here could not be kept before removing it: {why}"),
        )
    })
}

/// [`capture_skill_bundle`] for a caller that already holds the skill's
/// mutation lock.
async fn capture_unlocked(
    context: &SkillManagementContext,
    skill_name: &str,
) -> Result<SkillBundleSnapshot, SkillManagementError> {
    let skill_dir = skill_root_scoped_path(USER_SKILLS_ROOT, skill_name)?;
    let mut files = Vec::new();
    let mut stack = vec![(skill_dir, String::new())];
    let mut entry_count = 0usize;
    let mut total_bytes = 0usize;

    while let Some((dir_path, relative_prefix)) = stack.pop() {
        let remaining_entries = MAX_SKILL_SNAPSHOT_ENTRIES
            .checked_sub(entry_count)
            .ok_or_else(|| SkillManagementError::new(SkillManagementErrorKind::Resource))?;
        if remaining_entries == 0 {
            return Err(SkillManagementError::new(
                SkillManagementErrorKind::Resource,
            ));
        }
        let entries = context
            .filesystem
            .list_dir_bounded(
                &context.scope,
                &dir_path,
                remaining_entries.saturating_add(1),
            )
            .await
            .map_err(filesystem_error)?;
        if entries.len() > remaining_entries {
            return Err(SkillManagementError::new(
                SkillManagementErrorKind::Resource,
            ));
        }
        entry_count = entry_count
            .checked_add(entries.len())
            .ok_or_else(|| SkillManagementError::new(SkillManagementErrorKind::Resource))?;

        for entry in entries {
            let relative_path = if relative_prefix.is_empty() {
                entry.name.clone()
            } else {
                format!("{relative_prefix}{}", entry.name)
            };
            let relative_path = normalize_snapshot_relative_path(&relative_path)?;
            let entry_path = scoped_child(&dir_path, &entry.name)?;
            match entry.file_type {
                FileType::File => {
                    if files.len() >= MAX_SKILL_SNAPSHOT_FILES {
                        return Err(SkillManagementError::new(
                            SkillManagementErrorKind::Resource,
                        ));
                    }
                    let contents = context
                        .filesystem
                        .read_bytes_bounded(
                            &context.scope,
                            &entry_path,
                            MAX_SKILL_SNAPSHOT_FILE_BYTES,
                        )
                        .await
                        .map_err(filesystem_error)?
                        .ok_or_else(|| {
                            SkillManagementError::new(SkillManagementErrorKind::Resource)
                        })?;
                    total_bytes = total_bytes.saturating_add(contents.len());
                    if total_bytes > MAX_SKILL_SNAPSHOT_TOTAL_BYTES {
                        return Err(SkillManagementError::new(
                            SkillManagementErrorKind::Resource,
                        ));
                    }
                    files.push(OwnedSkillBundleFile {
                        relative_path,
                        contents,
                    });
                }
                FileType::Directory => {
                    stack.push((entry_path, format!("{relative_path}/")));
                }
                FileType::Symlink | FileType::Other => {
                    return Err(SkillManagementError::new(
                        SkillManagementErrorKind::InvalidSkill,
                    ));
                }
            }
        }
    }

    if !files
        .iter()
        .any(|file| file.relative_path == SKILL_FILE_NAME)
    {
        return Err(SkillManagementError::new(
            SkillManagementErrorKind::NotFound,
        ));
    }
    files.sort_by(|left, right| left.relative_path.cmp(&right.relative_path));
    let source = files
        .iter()
        .find(|file| file.relative_path == INSTALL_METADATA_FILE_NAME)
        .map(|file| install_metadata_source(SkillSource::User, &file.contents))
        .unwrap_or(SkillSource::User);
    Ok(SkillBundleSnapshot { files, source })
}

/// Put `snapshot` in place of the skill of that name, or create it.
///
/// Nothing is removed before the new bundle is whole: every path is checked
/// first (a file changing into a folder, or back, is refused), the new files are written over the old ones (`SKILL.md` last), and
/// only then are files the new bundle no longer has deleted. An interrupted
/// replacement therefore leaves a skill that still loads, and running it
/// again finishes it.
///
/// The whole write stands under an install intent (see
/// [`super::install_intent`]), put down before the folder is created or a
/// file changes and taken away once nothing stale is left. A first write
/// that was cut short leaves a folder with no `SKILL.md`; with the intent
/// beside it that folder is taken down and written afresh, and without it
/// the folder is someone else's and is refused as before.
pub(crate) async fn replace_skill_bundle(
    context: &SkillManagementContext,
    skill_name: &str,
    snapshot: SkillBundleSnapshot,
    keeper: Option<&dyn ReplacedBundleKeeper>,
) -> Result<(), SkillManagementError> {
    if !validate_skill_name(skill_name) {
        return Err(SkillManagementError::new(
            SkillManagementErrorKind::InvalidInput,
        ));
    }
    let mut incoming = Vec::with_capacity(snapshot.files.len());
    for file in &snapshot.files {
        let relative_path = normalize_snapshot_relative_path(&file.relative_path)?;
        let scoped = skill_bundle_file_scoped_path(skill_name, &relative_path)?;
        incoming.push((relative_path, scoped, &file.contents));
    }
    if !incoming.iter().any(|(path, _, _)| path == SKILL_FILE_NAME) {
        return Err(SkillManagementError::new(
            SkillManagementErrorKind::InvalidSkill,
        ));
    }
    // A bundle that names a path twice, or names one both as a file and as
    // a folder of others, can only fail partway.
    for (at, (path, _, _)) in incoming.iter().enumerate() {
        let clash = incoming
            .iter()
            .enumerate()
            .any(|(other_at, (other, _, _))| {
                other_at != at
                    && (other == path
                        || other
                            .strip_prefix(path.as_str())
                            .is_some_and(|rest| rest.starts_with('/')))
            });
        if clash {
            return Err(SkillManagementError::with_reason(
                SkillManagementErrorKind::InvalidSkill,
                format!("`{path}` appears twice, or as a file and as a folder"),
            ));
        }
    }
    // The manifest goes last: until it is written the old one still names
    // a skill whose other files are a superset of what it needs.
    incoming.sort_by_key(|(path, _, _)| (path == SKILL_FILE_NAME, path.clone()));

    let mutation_lock = skill_mutation_lock(skill_name);
    let _mutation_guard = mutation_lock.lock().await;
    let skill_dir = skill_root_scoped_path(USER_SKILLS_ROOT, skill_name)?;
    let interrupted = install_intent_exists(context, skill_name).await?;
    let mut unfinished_first_write = false;
    let previous = match capture_unlocked(context, skill_name).await {
        Ok(bundle) => bundle.files,
        // No skill of that name. A folder there all the same is ours only
        // when an intent says a write of it never finished; otherwise it is
        // foreign, not captured, and not written into.
        Err(error) if error.kind() == SkillManagementErrorKind::NotFound => {
            if stat_optional(context, &skill_dir).await?.is_some() {
                if !interrupted {
                    return Err(SkillManagementError::with_reason(
                        SkillManagementErrorKind::Conflict,
                        "a folder of that name is here without a skill in it".to_string(),
                    ));
                }
                unfinished_first_write = true;
            }
            Vec::new()
        }
        Err(error) => return Err(error),
    };
    // The bundle about to be replaced is handed over for keeping, under
    // the same lock as the replacement: what is kept is what is replaced.
    let differs = previous.len() != incoming.len()
        || previous.iter().any(|old| {
            !incoming
                .iter()
                .any(|(path, _, contents)| *path == old.relative_path && **contents == old.contents)
        });
    if let (Some(keeper), true, false) = (keeper, differs, previous.is_empty()) {
        let held: Vec<(String, Vec<u8>)> = previous
            .iter()
            .map(|file| (file.relative_path.clone(), file.contents.clone()))
            .collect();
        keeper.keep(skill_name, &held).await.map_err(|why| {
            SkillManagementError::with_reason(
                SkillManagementErrorKind::Conflict,
                format!("the skill here could not be kept before replacing it: {why}"),
            )
        })?;
    }
    // A file that would become a folder, or a folder a file, cannot be
    // replaced in place on every store (a folder's own record outlives its
    // files), and removing first would leave no skill if the write then
    // failed. Refused before anything is touched; the skill in place stays.
    let nested = |outer: &str, inner: &str| {
        inner
            .strip_prefix(outer)
            .is_some_and(|rest| rest.starts_with('/'))
    };
    if let Some(old) = previous.iter().find(|old| {
        incoming.iter().any(|(path, _, _)| {
            nested(&old.relative_path, path) || nested(path, &old.relative_path)
        })
    }) {
        return Err(SkillManagementError::with_reason(
            SkillManagementErrorKind::Conflict,
            format!(
                "`{}` is a file on one side and a folder on the other; remove the skill here to take the new one",
                old.relative_path
            ),
        ));
    }
    // The same, asked of the store itself: a folder with nothing in it is
    // not in the capture above, and is as much in the way. Not asked of an
    // unfinished first write: that folder is taken down whole below.
    for (relative_path, file_path, _) in incoming.iter().filter(|_| !unfinished_first_write) {
        let in_the_way = || {
            SkillManagementError::with_reason(
                SkillManagementErrorKind::Conflict,
                format!(
                    "`{relative_path}` crosses a file and a folder; remove the skill here to take the new one"
                ),
            )
        };
        if stat_optional(context, file_path)
            .await?
            .is_some_and(|stat| stat.file_type != FileType::File)
        {
            return Err(in_the_way());
        }
        let mut above = scoped_parent(file_path)?;
        while let Some(folder) = above {
            if folder.as_str() == skill_dir.as_str() {
                break;
            }
            if stat_optional(context, &folder)
                .await?
                .is_some_and(|stat| stat.file_type != FileType::Directory)
            {
                return Err(in_the_way());
            }
            above = scoped_parent(&folder)?;
        }
    }
    // From here the folder changes. The intent goes down first and comes
    // away last; a failure in between leaves it for the next write to find.
    let digest = bundle_digest(
        incoming
            .iter()
            .map(|(path, _, contents)| (path.as_str(), contents.as_slice())),
    );
    let mut intent = InstallIntent::begin(context, skill_name, digest).await?;
    if unfinished_first_write {
        cleanup_partial_install(context, skill_name, &skill_dir).await?;
    }
    create_dir_all(context, skill_name, "replace_create_dir_all", &skill_dir).await?;
    for (_, file_path, contents) in &incoming {
        if let Some(parent) = scoped_parent(file_path)? {
            create_dir_all(context, skill_name, "replace_create_parent", &parent).await?;
        }
        log_skill_filesystem_phase("replace_write_file", skill_name, file_path);
        context
            .filesystem
            .write_file(&context.scope, file_path, contents)
            .await
            .map_err(filesystem_error)?;
    }
    let stale: Vec<&OwnedSkillBundleFile> = previous
        .iter()
        .filter(|old| {
            !incoming
                .iter()
                .any(|(path, _, _)| *path == old.relative_path)
        })
        .collect();
    if !stale.is_empty() {
        intent
            .advance(context, InstallIntentPhase::RemovingStale)
            .await?;
    }
    for old in stale {
        let file_path = skill_bundle_file_scoped_path(skill_name, &old.relative_path)?;
        log_skill_filesystem_phase("replace_delete_stale", skill_name, &file_path);
        context
            .filesystem
            .delete(&context.scope, &file_path)
            .await
            .map_err(filesystem_error)?;
    }
    intent.finish(context).await
}

pub(crate) async fn restore_skill_bundle(
    context: &SkillManagementContext,
    skill_name: &str,
    snapshot: SkillBundleSnapshot,
) -> Result<SkillSource, SkillManagementError> {
    if !validate_skill_name(skill_name) {
        return Err(SkillManagementError::new(
            SkillManagementErrorKind::InvalidInput,
        ));
    }
    let mutation_lock = skill_mutation_lock(skill_name);
    let _mutation_guard = mutation_lock.lock().await;
    let skill_dir = skill_root_scoped_path(USER_SKILLS_ROOT, skill_name)?;
    let unfinished_first_write =
        claim_destination_for_first_write(context, skill_name, &skill_dir).await?;
    let digest = bundle_digest(
        snapshot
            .files
            .iter()
            .map(|file| (file.relative_path.as_str(), file.contents.as_slice())),
    );
    let intent = InstallIntent::begin(context, skill_name, digest).await?;

    let result: Result<(), SkillManagementError> = async {
        if unfinished_first_write {
            cleanup_partial_install(context, skill_name, &skill_dir).await?;
        }
        create_dir_all(context, skill_name, "restore_create_dir_all", &skill_dir).await?;
        let mut manifest_file = None;
        for file in &snapshot.files {
            let relative_path = normalize_snapshot_relative_path(&file.relative_path)?;
            if relative_path == SKILL_FILE_NAME {
                manifest_file = Some((relative_path, file));
                continue;
            }
            let file_path = skill_bundle_file_scoped_path(skill_name, &relative_path)?;
            if let Some(parent) = scoped_parent(&file_path)? {
                create_dir_all(context, skill_name, "restore_create_parent", &parent).await?;
            }
            log_skill_filesystem_phase("restore_write_file", skill_name, &file_path);
            context
                .filesystem
                .write_file(&context.scope, &file_path, &file.contents)
                .await
                .map_err(filesystem_error)?;
        }
        if let Some((relative_path, file)) = manifest_file {
            let file_path = skill_bundle_file_scoped_path(skill_name, &relative_path)?;
            log_skill_filesystem_phase("restore_write_file", skill_name, &file_path);
            context
                .filesystem
                .write_file(&context.scope, &file_path, &file.contents)
                .await
                .map_err(filesystem_error)?;
        }
        Ok(())
    }
    .await;

    if let Err(error) = result {
        if let Err(cleanup_error) = cleanup_partial_install(context, skill_name, &skill_dir).await {
            let original_kind = error.kind();
            return Err(SkillManagementError::with_reason(
                original_kind,
                format!(
                    "skill bundle restore failed with {error:?}; partial cleanup also failed with {cleanup_error:?}"
                ),
            ));
        }
        finish_intent_after_failed_write(context, skill_name, intent).await;
        return Err(error);
    }
    intent.finish(context).await?;
    Ok(snapshot.source)
}

/// Whether a first write of the skill may go ahead, and if so whether an
/// unfinished one is in the way (`true`: its folder is ours to take down).
///
/// Nothing at the destination: go ahead. A folder with no `SKILL.md` and an
/// install intent beside it: an earlier write of ours that never finished.
/// Any other folder, a whole skill or a foreign one, is a conflict.
pub(super) async fn claim_destination_for_first_write(
    context: &SkillManagementContext,
    skill_name: &str,
    skill_dir: &ScopedPath,
) -> Result<bool, SkillManagementError> {
    log_skill_filesystem_phase("stat_existing_dir", skill_name, skill_dir);
    if stat_optional(context, skill_dir).await?.is_none() {
        return Ok(false);
    }
    let skill_path = skill_scoped_path(USER_SKILLS_ROOT, skill_name, SKILL_FILE_NAME)?;
    if stat_optional(context, &skill_path).await?.is_none()
        && install_intent_exists(context, skill_name).await?
    {
        tracing::debug!(
            skill_name,
            scoped_path = %skill_dir,
            "skill folder is an unfinished write of ours; it will be written afresh"
        );
        return Ok(true);
    }
    tracing::debug!(
        skill_name,
        scoped_path = %skill_dir,
        "skill write refused: a folder of that name is already here"
    );
    Err(SkillManagementError::new(
        SkillManagementErrorKind::Conflict,
    ))
}

/// Take the intent away after a failed write whose partial folder is
/// already gone. Should that fail too, the write's own error is the one to
/// report: an intent with no folder beside it claims nothing, and the next
/// write of the skill overwrites it.
async fn finish_intent_after_failed_write(
    context: &SkillManagementContext,
    skill_name: &str,
    intent: InstallIntent,
) {
    if let Err(error) = intent.finish(context).await {
        tracing::debug!(
            skill_name,
            ?error,
            "skill install intent could not be removed after a failed write"
        );
    }
}

pub(super) async fn publish_skill_install(
    context: &SkillManagementContext,
    skill_name: &str,
    normalized_content: &str,
    files: &[SkillInstallFile<'_>],
    source: SkillInstallSource,
    source_url: Option<&str>,
    unfinished_first_write: bool,
) -> Result<(), SkillManagementError> {
    let skill_dir = skill_root_scoped_path(USER_SKILLS_ROOT, skill_name)?;
    let skill_path = skill_scoped_path(USER_SKILLS_ROOT, skill_name, SKILL_FILE_NAME)?;
    let digest = bundle_digest(
        expected_install_files(normalized_content, files, source, source_url)?
            .iter()
            .map(|(path, contents)| (path.as_str(), contents.as_ref())),
    );
    // Down before the folder exists, away once `SKILL.md` has landed.
    let intent = InstallIntent::begin(context, skill_name, digest).await?;

    let result = async {
        if unfinished_first_write {
            cleanup_partial_install(context, skill_name, &skill_dir).await?;
        }
        create_dir_all(context, skill_name, "create_dir_all", &skill_dir).await?;
        for file in files {
            let relative_path = normalize_install_relative_path(file.relative_path)?;
            let file_path = skill_bundle_file_scoped_path(skill_name, &relative_path)?;
            if let Some(parent) = scoped_parent(&file_path)? {
                create_dir_all(context, skill_name, "create_bundle_parent", &parent).await?;
            }
            log_skill_filesystem_phase("write_bundle_file", skill_name, &file_path);
            context
                .filesystem
                .write_file(&context.scope, &file_path, file.contents)
                .await
                .map_err(|error| {
                    log_skill_filesystem_phase("write_bundle_file_failed", skill_name, &file_path);
                    filesystem_error(error)
                })?;
        }
        if source == SkillInstallSource::InstalledUrl {
            let metadata_path =
                skill_bundle_file_scoped_path(skill_name, INSTALL_METADATA_FILE_NAME)?;
            let metadata = install_metadata_bytes(source_url)?;
            log_skill_filesystem_phase("write_install_metadata", skill_name, &metadata_path);
            context
                .filesystem
                .write_file(&context.scope, &metadata_path, &metadata)
                .await
                .map_err(|error| {
                    log_skill_filesystem_phase(
                        "write_install_metadata_failed",
                        skill_name,
                        &metadata_path,
                    );
                    filesystem_error(error)
                })?;
        }
        log_skill_filesystem_phase("write_file", skill_name, &skill_path);
        context
            .filesystem
            .write_file(&context.scope, &skill_path, normalized_content.as_bytes())
            .await
            .map_err(|error| {
                log_skill_filesystem_phase("write_file_failed", skill_name, &skill_path);
                filesystem_error(error)
            })?;
        Ok(())
    }
    .await;

    if let Err(error) = result {
        // Should the partial folder not come down, the intent stays beside
        // it, and the next install finishes the job instead of refusing it.
        cleanup_partial_install(context, skill_name, &skill_dir).await?;
        finish_intent_after_failed_write(context, skill_name, intent).await;
        return Err(error);
    }
    intent.finish(context).await
}

pub(super) async fn existing_skill_install_matches(
    context: &SkillManagementContext,
    skill_name: &str,
    normalized_content: &str,
    files: &[SkillInstallFile<'_>],
    source: SkillInstallSource,
    source_url: Option<&str>,
) -> Result<bool, SkillManagementError> {
    let skill_dir = skill_root_scoped_path(USER_SKILLS_ROOT, skill_name)?;
    let expected_files = expected_install_files(normalized_content, files, source, source_url)?;
    existing_files_match_expected(context, &skill_dir, expected_files).await
}

fn expected_install_files<'a>(
    normalized_content: &'a str,
    files: &'a [SkillInstallFile<'a>],
    source: SkillInstallSource,
    source_url: Option<&str>,
) -> Result<BTreeMap<String, Cow<'a, [u8]>>, SkillManagementError> {
    let mut expected = BTreeMap::from([(
        SKILL_FILE_NAME.to_string(),
        Cow::Borrowed(normalized_content.as_bytes()),
    )]);
    if source == SkillInstallSource::InstalledUrl {
        expected.insert(
            INSTALL_METADATA_FILE_NAME.to_string(),
            Cow::Owned(install_metadata_bytes(source_url)?),
        );
    }
    for file in files {
        let relative_path = normalize_install_relative_path(file.relative_path)?;
        expected.insert(relative_path, Cow::Borrowed(file.contents));
    }
    Ok(expected)
}

async fn existing_files_match_expected(
    context: &SkillManagementContext,
    skill_dir: &ScopedPath,
    mut expected_files: BTreeMap<String, Cow<'_, [u8]>>,
) -> Result<bool, SkillManagementError> {
    let expected_dirs = expected_directory_prefixes(expected_files.keys());
    let expected_entry_count = expected_files.len().saturating_add(expected_dirs.len());
    let mut stack = vec![(skill_dir.clone(), String::new())];
    while let Some((dir_path, relative_prefix)) = stack.pop() {
        let entries = context
            .filesystem
            .list_dir_bounded(
                &context.scope,
                &dir_path,
                expected_entry_count.saturating_add(1),
            )
            .await
            .map_err(filesystem_error)?;
        if entries.len() > expected_entry_count {
            return Ok(false);
        }
        for entry in entries {
            let relative_path = if relative_prefix.is_empty() {
                entry.name.clone()
            } else {
                format!("{relative_prefix}{}", entry.name)
            };
            match entry.file_type {
                FileType::File => {
                    let Some(expected_contents) = expected_files.remove(&relative_path) else {
                        return Ok(false);
                    };
                    let file_path = scoped_child(&dir_path, &entry.name)?;
                    let Some(existing_contents) =
                        read_existing_file_bytes(context, &file_path, expected_contents.len())
                            .await?
                    else {
                        return Ok(false);
                    };
                    if existing_contents != expected_contents.as_ref() {
                        return Ok(false);
                    }
                }
                FileType::Directory => {
                    if !expected_dirs.contains(&relative_path) {
                        return Ok(false);
                    }
                    stack.push((
                        scoped_child(&dir_path, &entry.name)?,
                        format!("{relative_path}/"),
                    ));
                }
                FileType::Symlink | FileType::Other => return Ok(false),
            }
        }
    }
    Ok(expected_files.is_empty())
}

fn expected_directory_prefixes<'a>(
    paths: impl IntoIterator<Item = &'a String>,
) -> BTreeSet<String> {
    let mut dirs = BTreeSet::new();
    for path in paths {
        let mut current = path.as_str();
        while let Some((parent, _)) = current.rsplit_once('/') {
            dirs.insert(parent.to_string());
            current = parent;
        }
    }
    dirs
}

pub(super) fn validate_install_bundle_files(
    files: &[SkillInstallFile<'_>],
) -> Result<(), SkillManagementError> {
    if files.len() > MAX_INSTALL_BUNDLE_FILES {
        return Err(SkillManagementError::new(
            SkillManagementErrorKind::Resource,
        ));
    }
    let mut total_bytes = 0usize;
    let mut destinations = BTreeSet::from([
        SKILL_FILE_NAME.to_string(),
        INSTALL_METADATA_FILE_NAME.to_string(),
    ]);
    for file in files {
        if file.contents.len() > MAX_INSTALL_BUNDLE_FILE_BYTES {
            return Err(SkillManagementError::new(
                SkillManagementErrorKind::Resource,
            ));
        }
        total_bytes = total_bytes
            .checked_add(file.contents.len())
            .ok_or_else(|| SkillManagementError::new(SkillManagementErrorKind::Resource))?;
        if total_bytes > MAX_INSTALL_BUNDLE_TOTAL_BYTES {
            return Err(SkillManagementError::new(
                SkillManagementErrorKind::Resource,
            ));
        }
        let destination = normalize_install_relative_path(file.relative_path)?;
        if destinations.iter().any(|existing| {
            existing == &destination
                || existing
                    .strip_prefix(&destination)
                    .is_some_and(|suffix| suffix.starts_with('/'))
                || destination
                    .strip_prefix(existing)
                    .is_some_and(|suffix| suffix.starts_with('/'))
        }) {
            return Err(SkillManagementError::with_reason(
                SkillManagementErrorKind::InvalidInput,
                "skill install bundle contains colliding destination paths",
            ));
        }
        destinations.insert(destination);
    }
    Ok(())
}

pub(super) fn installed_skill_source(source: SkillInstallSource) -> SkillSource {
    match source {
        SkillInstallSource::User => SkillSource::User,
        SkillInstallSource::InstalledUrl => SkillSource::Installed,
    }
}

pub(super) fn install_metadata_source(default_source: SkillSource, bytes: &[u8]) -> SkillSource {
    if default_source == SkillSource::User
        && InstalledSkillMetadata::sidecar_bytes_mark_installed(bytes)
    {
        SkillSource::Installed
    } else {
        default_source
    }
}

pub(super) async fn read_install_metadata_bytes(
    context: &SkillManagementContext,
    skill_path: &ScopedPath,
) -> Result<Option<Vec<u8>>, SkillManagementError> {
    let Some(metadata_path) = scoped_sibling(skill_path, INSTALL_METADATA_FILE_NAME)? else {
        return Ok(None);
    };
    match context
        .filesystem
        .read_bytes_bounded(&context.scope, &metadata_path, MAX_INSTALL_METADATA_BYTES)
        .await
    {
        Ok(Some(bytes)) => Ok(Some(bytes)),
        Ok(None) => {
            tracing::warn!(
                scoped_path = %metadata_path,
                max_bytes = MAX_INSTALL_METADATA_BYTES,
                "skill install metadata sidecar exceeded bounded read limit; treating as installed"
            );
            Ok(Some(Vec::new()))
        }
        Err(FilesystemError::NotFound { .. }) => Ok(None),
        Err(error) => Err(filesystem_error(error)),
    }
}

fn install_metadata_bytes(source_url: Option<&str>) -> Result<Vec<u8>, SkillManagementError> {
    let bytes = InstalledSkillMetadata::installed_url(source_url)
        .to_pretty_json()
        .map_err(|_| SkillManagementError::new(SkillManagementErrorKind::InvalidInput))?;
    if bytes.len() > MAX_INSTALL_METADATA_BYTES {
        return Err(SkillManagementError::new(
            SkillManagementErrorKind::Resource,
        ));
    }
    Ok(bytes)
}

fn skill_bundle_file_scoped_path(
    skill_name: &str,
    relative_path: &str,
) -> Result<ScopedPath, SkillManagementError> {
    ScopedPath::new(format!(
        "{}/{}/{}",
        USER_SKILLS_ROOT.trim_end_matches('/'),
        skill_name,
        relative_path
    ))
    .map_err(|_| SkillManagementError::new(SkillManagementErrorKind::InvalidInput))
}

fn normalize_install_relative_path(path: &str) -> Result<String, SkillManagementError> {
    let normalized = normalize_snapshot_relative_path(path)?;
    if path.contains("://")
        || normalized == SKILL_FILE_NAME
        || normalized == INSTALL_METADATA_FILE_NAME
    {
        return Err(SkillManagementError::new(
            SkillManagementErrorKind::InvalidInput,
        ));
    }
    Ok(normalized)
}

fn normalize_snapshot_relative_path(path: &str) -> Result<String, SkillManagementError> {
    if path.is_empty()
        || path.starts_with('/')
        || path.contains('\\')
        || path.contains('\0')
        || path.chars().any(char::is_control)
    {
        return Err(SkillManagementError::new(
            SkillManagementErrorKind::InvalidInput,
        ));
    }

    let normalized = normalize_safe_relative_path(std::path::Path::new(path))
        .map_err(|_| SkillManagementError::new(SkillManagementErrorKind::InvalidInput))?;
    normalized
        .to_str()
        .map(str::to_string)
        .ok_or_else(|| SkillManagementError::new(SkillManagementErrorKind::InvalidInput))
}

fn scoped_parent(path: &ScopedPath) -> Result<Option<ScopedPath>, SkillManagementError> {
    let Some((parent, _)) = path.as_str().rsplit_once('/') else {
        return Ok(None);
    };
    if parent.is_empty() || parent == USER_SKILLS_ROOT {
        return Ok(None);
    }
    ScopedPath::new(parent.to_string())
        .map(Some)
        .map_err(|_| SkillManagementError::new(SkillManagementErrorKind::InvalidInput))
}

fn scoped_child(parent: &ScopedPath, name: &str) -> Result<ScopedPath, SkillManagementError> {
    if name.contains('/') || name.contains('\\') || name.chars().any(char::is_control) {
        return Err(SkillManagementError::new(
            SkillManagementErrorKind::InvalidInput,
        ));
    }
    ScopedPath::new(format!("{}/{name}", parent.as_str().trim_end_matches('/')))
        .map_err(|_| SkillManagementError::new(SkillManagementErrorKind::InvalidInput))
}

async fn create_dir_all(
    context: &SkillManagementContext,
    skill_name: &str,
    phase: &'static str,
    path: &ScopedPath,
) -> Result<(), SkillManagementError> {
    log_skill_filesystem_phase(phase, skill_name, path);
    context
        .filesystem
        .create_dir_all(&context.scope, path)
        .await
        .or_else(|error| match error {
            FilesystemError::Unsupported {
                operation: FilesystemOperation::CreateDirAll,
                ..
            } => {
                log_skill_filesystem_phase("create_dir_all_unsupported", skill_name, path);
                Ok(())
            }
            other => Err(other),
        })
        .map_err(|error| {
            log_skill_filesystem_phase("create_dir_all_failed", skill_name, path);
            filesystem_error(error)
        })
}

async fn cleanup_partial_install(
    context: &SkillManagementContext,
    skill_name: &str,
    skill_dir: &ScopedPath,
) -> Result<(), SkillManagementError> {
    log_skill_filesystem_phase("cleanup_partial_install", skill_name, skill_dir);
    if let Err(error) = context.filesystem.delete(&context.scope, skill_dir).await {
        tracing::debug!(
            skill_name,
            scoped_path = %skill_dir,
            error = ?error,
            "skill install failed to clean up partial bundle"
        );
        return Err(filesystem_error(error));
    }
    Ok(())
}

async fn read_existing_file_bytes(
    context: &SkillManagementContext,
    path: &ScopedPath,
    expected_len: usize,
) -> Result<Option<Vec<u8>>, SkillManagementError> {
    match context
        .filesystem
        .read_bytes_bounded(&context.scope, path, expected_len.saturating_add(1))
        .await
    {
        Ok(Some(bytes)) if bytes.len() == expected_len => Ok(Some(bytes)),
        Ok(Some(_)) | Ok(None) | Err(FilesystemError::NotFound { .. }) => Ok(None),
        Err(error) => Err(filesystem_error(error)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_install_relative_path_rejects_injection_vectors() {
        for path in [
            r"nested\file.txt",
            "nested/\0file.txt",
            "nested/\nfile.txt",
            "https://example.com/file.txt",
            SKILL_FILE_NAME,
            INSTALL_METADATA_FILE_NAME,
        ] {
            assert!(normalize_install_bundle_relative_path(path).is_err());
        }
    }

    #[test]
    fn install_bundle_rejects_duplicate_normalized_destinations() {
        let files = [
            SkillInstallFile {
                relative_path: "scripts/run.py",
                contents: b"first",
            },
            SkillInstallFile {
                relative_path: "scripts/./run.py",
                contents: b"second",
            },
        ];

        assert!(
            validate_install_bundle_files(&files).is_err(),
            "two source paths that normalize to one destination must fail before writes"
        );
    }

    #[test]
    fn normalize_snapshot_path_preserves_reserved_files_without_allowing_escape() {
        assert_eq!(
            normalize_snapshot_relative_path(SKILL_FILE_NAME).expect("skill path"),
            SKILL_FILE_NAME
        );
        assert_eq!(
            normalize_snapshot_relative_path(INSTALL_METADATA_FILE_NAME).expect("metadata path"),
            INSTALL_METADATA_FILE_NAME
        );
        for path in ["/absolute", "../escape", r"nested\escape", "nested/\nfile"] {
            assert!(normalize_snapshot_relative_path(path).is_err());
        }
    }
}
