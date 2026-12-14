use std::path::{Path, PathBuf};

use ironclaw_host_api::ids::{TenantId, UserId};
use ironclaw_host_api::resource::LOCAL_DEFAULT_TENANT_ID;

use crate::RebornBuildError;
use crate::root::default_system_prompt::seed_default_system_prompt;

const DEFAULT_SYSTEM_PROMPT_PATH: &str = "system/prompts/default-system.md";
#[cfg(all(test, unix))]
pub(crate) use ironclaw_extension_host::bundled_skills::LEGACY_SKILLS_BACKFILL_MARKER;

/// Apply the legacy standalone skill-tree migration to the active runtime tenant.
pub(crate) fn backfill_legacy_user_skills(
    storage_root: &Path,
    tenant_id: &TenantId,
    owner_user_id: &UserId,
) -> Result<(), RebornBuildError> {
    let legacy_root = storage_root.join("skills");
    let scoped_root = storage_root
        .join("tenants")
        .join(tenant_id.as_str())
        .join("users")
        .join(owner_user_id.as_str())
        .join("skills");
    ironclaw_extension_host::bundled_skills::backfill_legacy_skill_tree(
        &legacy_root,
        &scoped_root,
    )?;
    Ok(())
}

/// Move host-disk user skills into the database-backed tree, which is the only tree skills are read
/// from now.
///
/// Two populations need this, and both are silent without it:
///
/// * The legacy backfill above writes to `storage_root/tenants/<t>/users/<u>/skills` on the HOST DISK.
///   Nothing reads that path any more, so a user upgrading with legacy skills would find them gone.
/// * Every skill an agent installed before this change also went to that disk path, because the
///   agent's in-run skill port wrote there while Settings → Skills listed the database — the mount
///   split that is nearai/ironclaw#7168. Those skills are real, the user created them, and an upgrade
///   must not silently drop them.
///
/// Copies rather than moves, so a downgrade is not destructive, and an existing database entry
/// always wins.
///
/// Runs once PER SKILL, gated on a marker under [`SKILL_DISK_IMPORT_MARKER_ROOT`]. "Existing entry
/// wins" is not enough on its own: the disk copy stays behind, so a skill the user REMOVED would be
/// absent at the next boot and get copied straight back. A marker makes this a migration rather than
/// a standing sync.
///
/// Keyed per skill, not once for the whole store. A single store-wide marker made the import a
/// one-time event, so a skill dropped into the store after the first boot was never copied across —
/// and since skills read only from the database, it stayed invisible permanently, the marker
/// outliving every restart. Per skill, one that appears later is picked up on the next boot while
/// migrated ones stay migrated.
///
/// Markers live under `/system/settings`, database-backed on every shape, so they travel with the
/// store rather than the boot directory.
const SKILL_DISK_IMPORT_MARKER_ROOT: &str = "/system/settings/skill-disk-import";

/// Record that one disk skill has been migrated. Never fatal: a missing marker costs one repeated
/// import attempt, which "existing entry wins" already absorbs; a failed boot costs the runtime.
async fn record_skill_disk_import(
    filesystem: &ironclaw_filesystem::CompositeRootFilesystem,
    marker: &ironclaw_host_api::path::VirtualPath,
) {
    use ironclaw_filesystem::RootFilesystem;
    if let Err(error) = RootFilesystem::write_file(filesystem, marker, b"1").await {
        tracing::debug!(
            %error,
            marker = marker.as_str(),
            "could not record a skill disk-import marker; the import will be retried next boot"
        );
    }
}

pub(crate) async fn import_host_disk_skills_into_database(
    storage_root: &Path,
    filesystem: &std::sync::Arc<ironclaw_filesystem::CompositeRootFilesystem>,
    active_tenant_id: &TenantId,
) -> Result<(), RebornBuildError> {
    use ironclaw_filesystem::RootFilesystem;
    use ironclaw_host_api::path::VirtualPath;

    let tenants_root = storage_root.join("tenants");
    let mut imported = 0usize;

    // Import the active tenant first, then consolidate any legacy `default` tenant
    // disk skills into the active tenant (without duplicating into `/tenants/default`).
    // Because both passes share the target's per-file marker under `active_tenant_id`,
    // a skill deleted from the active tenant is never resurrected by a stale `default`
    // copy on this host or another machine sharing the same database.
    let mut candidates = disk_skill_files_for_tenant(
        &tenants_root,
        active_tenant_id.as_str(),
        active_tenant_id.as_str(),
    );
    if active_tenant_id.as_str() != LOCAL_DEFAULT_TENANT_ID {
        candidates.extend(disk_skill_files_for_tenant(
            &tenants_root,
            LOCAL_DEFAULT_TENANT_ID,
            active_tenant_id.as_str(),
        ));
    }

    for (host_path, virtual_path) in candidates {
        let target = VirtualPath::new(&virtual_path)?;
        let marker = VirtualPath::new(format!("{SKILL_DISK_IMPORT_MARKER_ROOT}{virtual_path}"))?;
        // Already migrated. Re-reading the disk copy here resurrects a skill the user has deleted.
        if RootFilesystem::stat(filesystem.as_ref(), &marker)
            .await
            .is_ok()
        {
            continue;
        }
        // A database entry wins: it is either newer or the product of a previous import.
        if RootFilesystem::stat(filesystem.as_ref(), &target)
            .await
            .is_ok()
        {
            record_skill_disk_import(filesystem, &marker).await;
            continue;
        }
        let Ok(bytes) = std::fs::read(&host_path) else {
            continue;
        };
        if RootFilesystem::write_file(filesystem.as_ref(), &target, &bytes)
            .await
            .is_ok()
        {
            record_skill_disk_import(filesystem, &marker).await;
            imported += 1;
        }
    }

    // Consolidate any pre-fix DB-only skills previously written under `/tenants/default/...`
    // (for example via the old `LifecycleProductAction::SkillInstall` default-tenant bug)
    // into `/tenants/<active_tenant_id>/...`, gated by the same per-file target marker.
    if active_tenant_id.as_str() != LOCAL_DEFAULT_TENANT_ID {
        imported += consolidate_legacy_default_db_skills(filesystem, active_tenant_id).await?;
    }

    if imported > 0 {
        tracing::info!(
            imported,
            tenant = active_tenant_id.as_str(),
            "imported host-disk skills into the database-backed skill tree"
        );
    }
    Ok(())
}

async fn consolidate_legacy_default_db_skills(
    filesystem: &std::sync::Arc<ironclaw_filesystem::CompositeRootFilesystem>,
    active_tenant_id: &TenantId,
) -> Result<usize, RebornBuildError> {
    use ironclaw_filesystem::{FileType, RootFilesystem};
    use ironclaw_host_api::path::VirtualPath;

    let legacy_users_root = VirtualPath::new(format!("/tenants/{LOCAL_DEFAULT_TENANT_ID}/users"))?;
    let Ok(users) = RootFilesystem::list_dir(filesystem.as_ref(), &legacy_users_root).await else {
        return Ok(0);
    };

    let mut imported = 0usize;
    for user in users {
        if user.file_type != FileType::Directory {
            continue;
        }
        let user_id = user.name;
        let source_skills_root =
            format!("/tenants/{LOCAL_DEFAULT_TENANT_ID}/users/{user_id}/skills");
        let Ok(source_root_path) = VirtualPath::new(&source_skills_root) else {
            continue;
        };
        let mut stack = vec![source_root_path];
        while let Some(dir) = stack.pop() {
            let Ok(entries) = RootFilesystem::list_dir(filesystem.as_ref(), &dir).await else {
                continue;
            };
            for entry in entries {
                if entry.name.starts_with('.') {
                    continue;
                }
                let child_raw = format!("{}/{}", dir.as_str(), entry.name);
                let Ok(child_path) = VirtualPath::new(&child_raw) else {
                    continue;
                };
                match entry.file_type {
                    FileType::Directory => stack.push(child_path),
                    FileType::File => {
                        let Some(relative) = child_raw
                            .strip_prefix(&source_skills_root)
                            .and_then(|rest| rest.strip_prefix('/'))
                        else {
                            continue;
                        };
                        let target_raw = format!(
                            "/tenants/{}/users/{user_id}/skills/{relative}",
                            active_tenant_id.as_str()
                        );
                        let Ok(target) = VirtualPath::new(&target_raw) else {
                            continue;
                        };
                        let Ok(marker) = VirtualPath::new(format!(
                            "{SKILL_DISK_IMPORT_MARKER_ROOT}{target_raw}"
                        )) else {
                            continue;
                        };
                        if RootFilesystem::stat(filesystem.as_ref(), &marker)
                            .await
                            .is_ok()
                        {
                            continue;
                        }
                        if RootFilesystem::stat(filesystem.as_ref(), &target)
                            .await
                            .is_ok()
                        {
                            record_skill_disk_import(filesystem, &marker).await;
                            continue;
                        }
                        let Ok(bytes) =
                            RootFilesystem::read_file(filesystem.as_ref(), &child_path).await
                        else {
                            continue;
                        };
                        if RootFilesystem::write_file(filesystem.as_ref(), &target, &bytes)
                            .await
                            .is_ok()
                        {
                            record_skill_disk_import(filesystem, &marker).await;
                            imported += 1;
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    Ok(imported)
}

/// Every regular file under `tenants/<source_tenant>/users/<user>/skills/**`,
/// paired with its target database path under `<target_tenant>`.
///
/// Walks only that shape, skips symlinks and top-level dot-files (such as
/// `.legacy-skills-backfilled`), so nothing else under `tenants/` is copied
/// into the skill tree and symlink loops cannot hang startup.
fn disk_skill_files_for_tenant(
    tenants_root: &Path,
    source_tenant_id: &str,
    target_tenant_id: &str,
) -> Vec<(PathBuf, String)> {
    let mut found = Vec::new();
    let users_root = tenants_root.join(source_tenant_id).join("users");
    let Ok(users) = std::fs::read_dir(&users_root) else {
        return found;
    };
    for user in users.flatten() {
        let Ok(meta) = user.path().symlink_metadata() else {
            continue;
        };
        if !meta.is_dir() {
            continue;
        }
        let user_id = user.file_name().to_string_lossy().to_string();
        let skills_root = user.path().join("skills");
        let Ok(skills_meta) = skills_root.symlink_metadata() else {
            continue;
        };
        if !skills_meta.is_dir() {
            continue;
        }
        collect_files_under(&skills_root, &skills_root, &mut |relative, host_path| {
            found.push((
                host_path.to_path_buf(),
                format!("/tenants/{target_tenant_id}/users/{user_id}/skills/{relative}"),
            ));
        });
    }
    found
}

fn collect_files_under(base: &Path, dir: &Path, visit: &mut impl FnMut(String, &Path)) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = path.symlink_metadata() else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            collect_files_under(base, &path, visit);
        } else if meta.is_file()
            && let Ok(relative) = path.strip_prefix(base)
        {
            if relative
                .components()
                .next()
                .is_some_and(|first| first.as_os_str().to_string_lossy().starts_with('.'))
            {
                continue;
            }
            // Forward slashes: this becomes a VirtualPath, not a host path.
            let relative = relative
                .components()
                .map(|component| component.as_os_str().to_string_lossy().to_string())
                .collect::<Vec<_>>()
                .join("/");
            visit(relative, &path);
        }
    }
}

/// Initializes standalone host content after storage roots are prepared.
pub(crate) async fn bootstrap_standalone_host(
    storage_root: &Path,
    tenant_id: &TenantId,
    owner_user_id: &UserId,
) -> Result<PathBuf, RebornBuildError> {
    let backfill_root = storage_root.to_path_buf();
    let backfill_tenant_id = tenant_id.clone();
    let backfill_owner_user_id = owner_user_id.clone();
    tokio::task::spawn_blocking(move || {
        backfill_legacy_user_skills(&backfill_root, &backfill_tenant_id, &backfill_owner_user_id)
    })
    .await
    .map_err(|error| RebornBuildError::InvalidConfig {
        reason: format!("legacy skill backfill task failed: {error}"),
    })??;

    let default_system_prompt_path = storage_root.join(DEFAULT_SYSTEM_PROMPT_PATH);
    seed_default_system_prompt(storage_root, &default_system_prompt_path).map_err(|error| {
        RebornBuildError::InvalidConfig {
            reason: error.to_string(),
        }
    })?;
    ironclaw_extension_host::bundled_skills::ensure_bundled_reborn_skills_installed(storage_root)
        .await?;

    Ok(default_system_prompt_path)
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;

    use ironclaw_filesystem::{InMemoryBackend, RootFilesystem};
    use ironclaw_host_api::ids::TenantId;
    use ironclaw_host_api::path::VirtualPath;

    use super::import_host_disk_skills_into_database;

    const TENANT: &str = "import-tenant";
    const USER: &str = "import-user";

    fn active_tenant() -> TenantId {
        TenantId::new(TENANT).expect("tenant id")
    }

    fn virtual_skill_path(name: &str) -> VirtualPath {
        VirtualPath::new(format!(
            "/tenants/{TENANT}/users/{USER}/skills/{name}/SKILL.md"
        ))
        .expect("virtual skill path")
    }

    fn seed_skill_on_disk_for_tenant(storage_root: &Path, tenant: &str, name: &str) {
        let dir = storage_root
            .join("tenants")
            .join(tenant)
            .join("users")
            .join(USER)
            .join("skills")
            .join(name);
        std::fs::create_dir_all(&dir).expect("skill dir");
        std::fs::write(
            dir.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: {name}\n---\n\nbody\n"),
        )
        .expect("skill body");
    }

    fn seed_skill_on_disk(storage_root: &Path, name: &str) {
        seed_skill_on_disk_for_tenant(storage_root, TENANT, name);
    }

    fn database_filesystem() -> Arc<ironclaw_filesystem::CompositeRootFilesystem> {
        crate::filesystem_assembly::production_database_root_filesystem(
            Arc::new(InMemoryBackend::new()),
            "skill-disk-import-test",
        )
        .expect("database root filesystem builds")
    }

    /// A skill dropped into the store AFTER the first boot must still be imported.
    ///
    /// The import was gated on one marker for the whole store, so it ran exactly once ever. Since
    /// skills now read only from the database, anything that appeared on disk later was never
    /// copied across and stayed invisible — permanently, because the marker survives restarts.
    #[tokio::test]
    async fn a_skill_appearing_on_disk_after_the_first_import_is_still_imported() {
        let storage = tempfile::tempdir().expect("temp storage root");
        let filesystem = database_filesystem();
        let tenant = active_tenant();

        seed_skill_on_disk(storage.path(), "first");
        import_host_disk_skills_into_database(storage.path(), &filesystem, &tenant)
            .await
            .expect("first import runs");

        seed_skill_on_disk(storage.path(), "second");
        import_host_disk_skills_into_database(storage.path(), &filesystem, &tenant)
            .await
            .expect("second import runs");

        assert!(
            RootFilesystem::stat(filesystem.as_ref(), &virtual_skill_path("second"))
                .await
                .is_ok(),
            "a skill added to the store after the first import must be imported on the next boot; \
             leaving it on disk makes it unreachable, because skills are read only from the database"
        );
    }

    /// ...but re-running the import must NOT undo a deletion.
    ///
    /// This is the reason the marker existed. The disk copy stays behind when a user removes a
    /// skill through the product, so an import that only checks "is it already in the database?"
    /// copies it straight back. Per-skill markers keep the migration one-shot PER SKILL, which is
    /// what lets the test above pass without resurrecting anything.
    #[tokio::test]
    async fn an_imported_skill_deleted_from_the_database_is_not_resurrected() {
        let storage = tempfile::tempdir().expect("temp storage root");
        let filesystem = database_filesystem();
        let tenant = active_tenant();

        seed_skill_on_disk(storage.path(), "removed-later");
        import_host_disk_skills_into_database(storage.path(), &filesystem, &tenant)
            .await
            .expect("first import runs");

        let path = virtual_skill_path("removed-later");
        RootFilesystem::delete(filesystem.as_ref(), &path)
            .await
            .expect("user deletes the skill through the product");

        import_host_disk_skills_into_database(storage.path(), &filesystem, &tenant)
            .await
            .expect("second import runs");

        assert!(
            RootFilesystem::stat(filesystem.as_ref(), &path)
                .await
                .is_err(),
            "a skill the user deleted must stay deleted; the disk copy outlives the deletion, so an \
             import that re-reads it resurrects a skill the user removed"
        );
    }

    /// Legacy `tenants/default` disk skills are consolidated into the active tenant
    /// without duplicating `/tenants/default` in the database, and a second host with
    /// a stale `tenants/default` copy cannot resurrect a deleted skill.
    #[tokio::test]
    async fn legacy_default_disk_skills_consolidate_into_active_tenant_without_duplicating_or_resurrecting()
     {
        let machine_a = tempfile::tempdir().expect("machine a");
        let machine_b = tempfile::tempdir().expect("machine b");
        let filesystem = database_filesystem();
        let tenant = active_tenant();

        seed_skill_on_disk_for_tenant(machine_a.path(), "default", "legacy-only");
        import_host_disk_skills_into_database(machine_a.path(), &filesystem, &tenant)
            .await
            .expect("machine a import runs");

        let target = virtual_skill_path("legacy-only");
        let default_db_path = VirtualPath::new(format!(
            "/tenants/default/users/{USER}/skills/legacy-only/SKILL.md"
        ))
        .expect("default db path");
        assert!(
            RootFilesystem::stat(filesystem.as_ref(), &target)
                .await
                .is_ok(),
            "legacy default-tenant skill must consolidate into the active tenant"
        );
        assert!(
            RootFilesystem::stat(filesystem.as_ref(), &default_db_path)
                .await
                .is_err(),
            "import must not create a duplicate /tenants/default entry in the database"
        );

        RootFilesystem::delete(filesystem.as_ref(), &target)
            .await
            .expect("user deletes skill on machine a");

        // Machine B shares the database and still has a stale legacy `tenants/default` copy on disk.
        seed_skill_on_disk_for_tenant(machine_b.path(), "default", "legacy-only");
        import_host_disk_skills_into_database(machine_b.path(), &filesystem, &tenant)
            .await
            .expect("machine b import runs");

        assert!(
            RootFilesystem::stat(filesystem.as_ref(), &target)
                .await
                .is_err(),
            "a second machine with a stale tenants/default copy must not resurrect a deleted skill"
        );
    }

    #[tokio::test]
    async fn legacy_default_db_skills_consolidate_into_active_tenant_without_overwriting() {
        let storage = tempfile::tempdir().expect("storage");
        let filesystem = database_filesystem();
        let tenant = active_tenant();

        let default_only = VirtualPath::new(format!(
            "/tenants/default/users/{USER}/skills/db-legacy/SKILL.md"
        ))
        .expect("default db path");
        RootFilesystem::write_file(filesystem.as_ref(), &default_only, b"from-default")
            .await
            .expect("seed default db skill");

        import_host_disk_skills_into_database(storage.path(), &filesystem, &tenant)
            .await
            .expect("consolidate default db skill");

        let migrated =
            RootFilesystem::read_file(filesystem.as_ref(), &virtual_skill_path("db-legacy"))
                .await
                .expect("consolidated skill readable in active tenant");
        assert_eq!(migrated, b"from-default");
    }
}
