//! Runtime mount views selected from the resolved filesystem configuration.

use std::{collections::HashSet, path::Path, sync::Arc};

use ironclaw_filesystem::{CompositeRootFilesystem, ScopedFilesystem};
use ironclaw_host_api::{
    error::HostApiError,
    ids::ThreadId,
    mount::{MountGrant, MountPermissions, MountView},
    path::{MountAlias, PROJECT_ALIAS, VirtualPath},
    resource::ResourceScope,
};
use ironclaw_host_runtime::{ProjectFolder, ProjectFolderLookup};
use ironclaw_memory::MemoryDocumentScope;

use ironclaw_assistant::orchestration::ProjectFolders;

// One owner for the workspace mount alias: `ironclaw_attachments` also uses it
// to decide which model-text references become egress attachments.
pub(crate) use ironclaw_attachments::WORKSPACE_ALIAS;

const WORKSPACE_TARGET: &str = "/projects/workspace";

const HOST_ALIAS: &str = "/host";
const HOST_TARGET: &str = "/projects/host";
const MEMORY_ALIAS: &str = "/memory";
const MEMORY_TARGET: &str = "/memory";

pub(crate) fn workspace_mount_view(
    permissions: MountPermissions,
    host_home_aliases: &[&Path],
) -> Result<MountView, HostApiError> {
    ambient_workspace_mount_view(permissions, &[], host_home_aliases)
}

/// Build the workspace mount view used by capability grants.
///
/// `workspace_aliases` is load-bearing for ambient host coding tools:
/// callers must pass it only under a policy that grants ambient host access. Other
/// profiles must pass an empty slice so raw host workspace paths stay denied.
pub(crate) fn ambient_workspace_mount_view(
    permissions: MountPermissions,
    workspace_aliases: &[&Path],
    host_home_aliases: &[&Path],
) -> Result<MountView, HostApiError> {
    let mut mounts = vec![grant(
        WORKSPACE_ALIAS,
        WORKSPACE_TARGET,
        permissions.clone(),
    )?];
    push_raw_alias_mounts(
        &mut mounts,
        workspace_aliases,
        WORKSPACE_TARGET,
        permissions.clone(),
        "workspace alias",
    )?;
    if !host_home_aliases.is_empty() {
        mounts.push(grant(HOST_ALIAS, HOST_TARGET, permissions.clone())?);
        push_raw_alias_mounts(
            &mut mounts,
            host_home_aliases,
            HOST_TARGET,
            permissions.clone(),
            "confirmed host-home alias",
        )?;
    }
    MountView::new(mounts)
}

/// The single decision about where skills live. Every skill mount view derives from this.
///
/// nearai/ironclaw#7168 was three views over two trees: the agent's in-run port and discovery
/// resolved `/skills` to host disk while Settings → Skills resolved it to the database. So an
/// install reported success, showed in `skill_list` for that turn, never appeared in Settings, and
/// could not be activated again. Anything built from this function agrees by construction.
///
/// `/system/skills` is alias-equals-target on purpose: the composite decides which world it lands
/// in, so the bundle is reachable whether it was seeded to a host disk (local-dev, single-tenant)
/// or into Postgres (multi-tenant, where no tenant disk exists), and neither reader nor writer has
/// to know which.
fn db_backed_skill_grants(
    scope: &ResourceScope,
    user_skill_permissions: MountPermissions,
) -> Result<Vec<MountGrant>, HostApiError> {
    Ok(vec![
        grant(
            "/skills",
            &format!(
                "/tenants/{}/users/{}/skills",
                scope.tenant_id.as_str(),
                scope.user_id.as_str()
            ),
            user_skill_permissions,
        )?,
        grant(
            "/system/skills",
            "/system/skills",
            MountPermissions::read_only(),
        )?,
    ])
}

/// Read-side skill mounts: discovery, listing, and activation.
///
/// Adds the tenant-shared root, which has no writer. Its target is `/tenants/<t>/shared/skills`,
/// matching where `invocation_mount_view` puts every other tenant-shared root; repeating the alias
/// inside the target instead pointed at a subtree nothing populates.
pub(crate) fn db_backed_skill_context_mount_view(
    scope: &ResourceScope,
) -> Result<MountView, HostApiError> {
    let mut grants = db_backed_skill_grants(scope, MountPermissions::read_only())?;
    grants.push(grant(
        "/tenant-shared/skills",
        &format!("/tenants/{}/shared/skills", scope.tenant_id.as_str()),
        MountPermissions::read_only(),
    )?);
    MountView::new(grants)
}

/// Write-side skill mounts: `skill_install`, `skill_update`, `skill_remove`.
///
/// Resolves `/skills` to the same target as [`db_backed_skill_context_mount_view`]:
/// divergence means a skill that exists and can never be found.
pub(crate) fn db_backed_skill_management_mount_view(
    scope: &ResourceScope,
) -> Result<MountView, HostApiError> {
    MountView::new(db_backed_skill_grants(
        scope,
        MountPermissions::read_write_list_delete(),
    )?)
}

pub(crate) fn memory_mount_view(permissions: MountPermissions) -> Result<MountView, HostApiError> {
    MountView::new(vec![grant(MEMORY_ALIAS, MEMORY_TARGET, permissions)?])
}

#[cfg(test)]
pub(crate) fn system_extensions_lifecycle_mount_view() -> Result<MountView, HostApiError> {
    MountView::new(vec![grant(
        "/system/extensions",
        "/system/extensions",
        MountPermissions::read_write_list_delete(),
    )?])
}

/// Read-only mount view backing the standalone WebUI filesystem viewer.
///
/// Spans every mount the read-only browser can navigate — the workspace
/// (project working files + landed attachments) and the persistent memory store
/// — over the same targets the agent's own tools resolve through, so the viewer
/// shows exactly what the agent sees. Read-only by construction: the viewer is a
/// navigation + preview/download surface, never a write path. The aliases here
/// are the contract the browse reader confines against; keep them aligned with
/// [`BROWSE_MEMORY_ALIAS`]/[`WORKSPACE_ALIAS`].
pub(crate) const BROWSE_MEMORY_ALIAS: &str = MEMORY_ALIAS;

/// Per-caller workspace mount view for agent read/write filesystem access.
/// Maps `WORKSPACE_ALIAS` to the caller's own subtree under
/// `/projects/workspace/tenants/{tenant}/users/{user}`, mirroring memory's
/// per-caller scoping, so agent tool/attachment writes land in the caller's
/// private subtree and the WebUI browser (which reads the same subtree) can
/// surface them. A missing subtree renders empty on read rather than falling
/// back to the shared root.
pub(crate) fn scoped_workspace_mount_view(
    scope: &ResourceScope,
    permissions: MountPermissions,
) -> Result<MountView, HostApiError> {
    MountView::new(vec![grant(
        WORKSPACE_ALIAS,
        &format!(
            "{WORKSPACE_TARGET}/tenants/{}/users/{}",
            scope.tenant_id.as_str(),
            scope.user_id.as_str()
        ),
        permissions,
    )?])
}

/// How a deployment keys the workspace mount, resolved once at composition
/// from [`crate::deployment::DeploymentConfig::workspace_scoped_per_caller`].
///
/// Every workspace *write* lane reads this one value — capability grant
/// minting, approval lease terms, the WebUI attachment handle, and the
/// channel-inbound attachment lander — so the agent and the WebUI browser can
/// never address different subtrees. Under [`Self::PerCaller`] there is no
/// shared view to reach for: the shared `/projects/workspace` root is simply
/// not representable.
#[derive(Clone, Debug)]
pub(crate) enum WorkspaceMountPolicy {
    /// One ambient workspace view for the whole deployment, including any raw
    /// host aliases the runtime policy granted. Local single-user coding
    /// profiles depend on those aliases, so this view is never scoped.
    Shared(MountView),
    /// Workspace mounts key the caller's own subtree under
    /// `/projects/workspace/tenants/{tenant}/users/{user}`. A conversation
    /// that works in a folder has that too, where the deployment knows them.
    PerCaller(Option<Arc<ProjectFolders>>),
}

impl WorkspaceMountPolicy {
    /// The deployment's single workspace scoping decision, turned into the
    /// policy every write lane reads.
    ///
    /// One constructor so the `PerCaller` / `Shared` branch cannot drift
    /// between assembly sites: a deployment that scopes per caller must never
    /// end up with an ambient shared view on one lane and a scoped view on
    /// another. `workspace_aliases` / `host_home_aliases` are the raw host
    /// aliases only ambient-access profiles may carry; a per-caller deployment
    /// gets no ambient view at all, so they are ignored on that branch.
    pub(crate) fn resolve(
        scoped_per_caller: bool,
        workspace_aliases: &[&Path],
        host_home_aliases: &[&Path],
    ) -> Result<Self, HostApiError> {
        if scoped_per_caller {
            return Ok(Self::PerCaller(None));
        }
        Ok(Self::Shared(ambient_workspace_mount_view(
            MountPermissions::read_write(),
            workspace_aliases,
            host_home_aliases,
        )?))
    }

    /// The workspace view used to mint capability grants and approval lease
    /// terms for a run/gate resolved to `scope`.
    ///
    /// The per-caller permissions match the ambient grant view's
    /// (`read_write`), so turning scoping on narrows *where* a grant points,
    /// never what it may do.
    pub(crate) fn capability_grant_view(
        &self,
        scope: &ResourceScope,
    ) -> Result<MountView, HostApiError> {
        match self {
            Self::Shared(view) => Ok(view.clone()),
            Self::PerCaller(_) => {
                scoped_workspace_mount_view(scope, MountPermissions::read_write())
            }
        }
    }

    /// [`Self::capability_grant_view`] and the folder the conversation of
    /// `scope` works in, as a run or a gate of it has them.
    pub(crate) async fn run_view(&self, scope: &ResourceScope) -> Result<MountView, HostApiError> {
        let view = self.capability_grant_view(scope)?;
        let Self::PerCaller(Some(projects)) = self else {
            return Ok(view);
        };
        let Some(target) = projects.mounted(scope).await else {
            return Ok(view);
        };
        let mut mounts = view.mounts;
        mounts.push(grant(
            PROJECT_ALIAS,
            &target,
            MountPermissions::read_write(),
        )?);
        MountView::new(mounts)
    }

    /// The same, with the folders its conversations work in.
    pub(crate) fn with_projects(self, projects: Arc<ProjectFolders>) -> Self {
        match self {
            Self::PerCaller(_) => Self::PerCaller(Some(projects)),
            shared => shared,
        }
    }
}

/// The read-write workspace handle every write lane that lands *bytes* uses:
/// the WebUI attachment/upload seam, the channel-inbound attachment lander, and
/// the C-ATTACH test seam.
///
/// Single owner of this recipe, so the handles cannot drift. Deliberately not
/// the read-only `workspace_filesystem` handle, which backs setup-marker reads
/// and fails closed with `PermissionDenied` on write.
pub(crate) fn read_write_workspace_filesystem(
    extension_filesystem: &Arc<CompositeRootFilesystem>,
    policy: &WorkspaceMountPolicy,
) -> Option<Arc<ScopedFilesystem<CompositeRootFilesystem>>> {
    let permissions = MountPermissions::read_write_list_delete();
    match policy {
        // Per-caller: the resolver runs on every call, so each authenticated
        // caller keys its own `tenants/{tenant}/users/{user}` subtree and the
        // shared `/projects/workspace` root is never exposed for writes.
        WorkspaceMountPolicy::PerCaller(_) => Some(Arc::new(ScopedFilesystem::new(
            Arc::clone(extension_filesystem),
            move |scope| scoped_workspace_mount_view(scope, permissions.clone()),
        ))),
        WorkspaceMountPolicy::Shared(_) => Some(Arc::new(ScopedFilesystem::with_fixed_view(
            Arc::clone(extension_filesystem),
            // silent-ok: the alias-free workspace mount view is built from
            // compile-time constants with no caller input, so the only failure
            // mode is a malformed constant that every other call site would
            // reject at startup. `None` here disables the write lane rather
            // than serving an unscoped one.
            workspace_mount_view(permissions, &[]).ok()?,
        ))),
    }
}

pub(crate) fn scoped_browse_mount_view(scope: &ResourceScope) -> Result<MountView, HostApiError> {
    let memory_target = scoped_memory_target(scope)?;
    MountView::new(vec![
        grant(
            WORKSPACE_ALIAS,
            WORKSPACE_TARGET,
            MountPermissions::read_only(),
        )?,
        grant(
            MEMORY_ALIAS,
            memory_target.as_str(),
            MountPermissions::read_only(),
        )?,
    ])
}

fn scoped_memory_target(scope: &ResourceScope) -> Result<VirtualPath, HostApiError> {
    MemoryDocumentScope::new_with_agent(
        scope.tenant_id.as_str(),
        scope.user_id.as_str(),
        scope.agent_id.as_ref().map(|id| id.as_str()),
        scope.project_id.as_ref().map(|id| id.as_str()),
    )?
    .virtual_prefix()
}

fn grant(
    alias: &str,
    target: &str,
    permissions: MountPermissions,
) -> Result<MountGrant, HostApiError> {
    Ok(MountGrant::new(
        MountAlias::new(alias)?,
        VirtualPath::new(target)?,
        permissions,
    ))
}

fn push_raw_alias_mounts(
    mounts: &mut Vec<MountGrant>,
    aliases: &[&Path],
    target: &str,
    permissions: MountPermissions,
    label: &str,
) -> Result<(), HostApiError> {
    let mut seen_aliases = mounts
        .iter()
        .map(|mount| mount.alias.as_str().to_string())
        .collect::<HashSet<_>>();
    for alias in aliases {
        let Some(alias) = alias.to_str() else {
            return Err(HostApiError::InvalidPath {
                value: format!("<non-utf8-{label}>"),
                reason: format!("{label} must be valid UTF-8"),
            });
        };
        // A mount is named as on Unix, which `C:\Users\ana` is not. The file
        // tools read a path from there the same way.
        let raw_alias = match ironclaw_host_os::shell::spelling(alias) {
            Some(alias) if cfg!(windows) => MountAlias::new(alias)?,
            _ => MountAlias::new(alias.to_string())?,
        };
        if !seen_aliases.insert(raw_alias.as_str().to_string()) {
            continue;
        }
        mounts.push(MountGrant::new(
            raw_alias,
            VirtualPath::new(target)?,
            permissions.clone(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One owner backs every lane that lands workspace *bytes*: the WebUI
    /// attachment handle (`RebornRuntime::webui_workspace_filesystem`), the
    /// production channel-inbound lander in `channel_host_source`, and the
    /// C-ATTACH test seam. Pin that its two branches address different roots,
    /// so no lane can be wired to a shared root while its sibling is scoped.
    #[test]
    fn read_write_workspace_handle_follows_the_deployment_policy() {
        use ironclaw_host_api::{
            ids::{InvocationId, TenantId, UserId},
            path::ScopedPath,
        };

        let scope = ResourceScope {
            tenant_id: TenantId::new("acme").expect("tenant id"),
            user_id: UserId::new("alice").expect("user id"),
            agent_id: None,
            project_id: None,
            mission_id: None,
            thread_id: None,
            invocation_id: InvocationId::new(),
        };
        let path = ScopedPath::new("/workspace/landed.txt").expect("scoped path");
        let backend = Arc::new(CompositeRootFilesystem::default());

        let per_caller =
            read_write_workspace_filesystem(&backend, &WorkspaceMountPolicy::PerCaller(None))
                .expect("per-caller handle builds");
        let shared = read_write_workspace_filesystem(
            &backend,
            &WorkspaceMountPolicy::Shared(
                workspace_mount_view(MountPermissions::read_write(), &[])
                    .expect("shared view builds"),
            ),
        )
        .expect("shared handle builds");

        assert_eq!(
            per_caller
                .resolve(&scope, &path)
                .expect("per-caller resolve")
                .as_str(),
            "/projects/workspace/tenants/acme/users/alice/landed.txt"
        );
        assert_eq!(
            shared
                .resolve(&scope, &path)
                .expect("shared resolve")
                .as_str(),
            "/projects/workspace/landed.txt"
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_folders_are_mounted_as_the_shell_names_them() {
        let mounts = ambient_workspace_mount_view(
            MountPermissions::read_write(),
            &[Path::new(r"C:\Users\alice\project")],
            &[Path::new(r"C:\Users\alice")],
        )
        .expect("mount view builds");
        let target = |alias: &str| {
            let mount = mounts.mounts.iter().find(|m| m.alias.as_str() == alias);
            mount.map(|m| m.target.as_str().to_string())
        };
        assert_eq!(
            target("/c/Users/alice/project").as_deref(),
            Some(WORKSPACE_TARGET)
        );
        assert_eq!(target("/c/Users/alice").as_deref(), Some(HOST_TARGET));
    }

    #[cfg(unix)]
    #[test]
    fn ambient_workspace_mount_rejects_invalid_workspace_alias() {
        let err = ambient_workspace_mount_view(
            MountPermissions::read_write(),
            &[Path::new(r"C:\Users\alice\project")],
            &[],
        )
        .expect_err("invalid workspace alias should fail loudly");

        assert!(
            err.to_string().contains("backslashes are not allowed"),
            "unexpected error: {err}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn workspace_mount_rejects_host_home_alias_that_is_not_mount_shaped() {
        let err = workspace_mount_view(
            MountPermissions::read_write(),
            &[Path::new(r"C:\Users\alice")],
        )
        .expect_err("invalid raw alias should fail loudly");

        assert!(
            err.to_string().contains("backslashes are not allowed"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn ambient_workspace_mount_deduplicates_workspace_alias_against_canonical_workspace() {
        let mounts = ambient_workspace_mount_view(
            MountPermissions::read_write(),
            &[Path::new(WORKSPACE_ALIAS)],
            &[],
        )
        .expect("mount view builds");

        assert_eq!(
            mounts
                .mounts
                .iter()
                .filter(|mount| mount.alias.as_str() == WORKSPACE_ALIAS)
                .count(),
            1
        );
    }

    #[test]
    fn workspace_mount_deduplicates_normalized_host_home_aliases() {
        let mounts = workspace_mount_view(
            MountPermissions::read_write(),
            &[
                Path::new("/Users/alice"),
                Path::new("/Users/alice/"),
                Path::new("/Users/alice/."),
            ],
        )
        .expect("mount view builds");

        assert_eq!(
            mounts
                .mounts
                .iter()
                .filter(|mount| mount.alias.as_str() == "/Users/alice")
                .count(),
            1
        );
    }

    #[test]
    fn ambient_workspace_mount_includes_raw_workspace_alias() {
        let mounts = ambient_workspace_mount_view(
            MountPermissions::read_write(),
            &[Path::new("/Users/alice/project")],
            &[Path::new("/Users/alice")],
        )
        .expect("mount view builds");

        let mount_for = |alias: &str| {
            mounts
                .mounts
                .iter()
                .find(|mount| mount.alias.as_str() == alias)
                .unwrap_or_else(|| panic!("missing mount alias {alias}"))
        };
        assert_eq!(
            mount_for("/Users/alice/project").target.as_str(),
            WORKSPACE_TARGET
        );
        assert_eq!(mount_for("/Users/alice").target.as_str(), HOST_TARGET);
    }
}

/// The host folder `/workspace` names for a caller, resolved through the
/// deployment's [`WorkspaceMountPolicy`] — the same view the workspace file
/// routes read through — and the host folder the disk mounts at
/// `/projects/workspace`. One resolution for both sides, so a file the
/// Files tree lists at `/workspace/a.rs` is the file a mention of that path
/// reads.
pub(crate) struct HostWorkspaceFolders {
    pub(crate) policy: WorkspaceMountPolicy,
    pub(crate) workspace_root: std::path::PathBuf,
}

impl HostWorkspaceFolders {
    fn resolve(&self, scope: &ResourceScope) -> Result<std::path::PathBuf, HostApiError> {
        let view = self.policy.capability_grant_view(scope)?;
        let target = view.resolve(&ironclaw_host_api::path::ScopedPath::new(WORKSPACE_ALIAS)?)?;
        let rest = Path::new(target.as_str())
            .strip_prefix(WORKSPACE_TARGET)
            .map_err(|error| HostApiError::InvalidPath {
                value: target.as_str().to_string(),
                reason: format!("workspace alias resolves outside the workspace mount: {error}"),
            })?;
        Ok(self.workspace_root.join(rest))
    }
}

#[async_trait::async_trait]
impl ironclaw_assistant::orchestration::WorkspaceFolders for HostWorkspaceFolders {
    fn host_folder(
        &self,
        caller: &ironclaw_product_contracts::surface::ProductSurfaceCaller,
    ) -> Option<std::path::PathBuf> {
        let scope = ResourceScope {
            tenant_id: caller.tenant_id.clone(),
            user_id: caller.user_id.clone(),
            agent_id: caller.agent_id.clone(),
            project_id: caller.project_id.clone(),
            mission_id: None,
            thread_id: None,
            invocation_id: ironclaw_host_api::ids::InvocationId::new(),
        };
        match self.resolve(&scope) {
            Ok(folder) => Some(folder),
            Err(error) => {
                tracing::debug!(%error, "workspace folder unresolved");
                None
            }
        }
    }

    async fn project_folder(&self, thread: &ThreadId) -> Option<std::path::PathBuf> {
        match &self.policy {
            WorkspaceMountPolicy::PerCaller(Some(projects)) => projects.folder(thread).await,
            _ => None,
        }
    }
}

/// The folders as the process port asks for them.
#[derive(Debug)]
pub(crate) struct CommandFolders(pub(crate) Arc<ProjectFolders>);

impl ProjectFolderLookup for CommandFolders {
    fn project_folder(&self, scope: &ResourceScope) -> Option<ProjectFolder> {
        let folder = self.0.current(scope)?;
        Some(ProjectFolder {
            path: folder.path,
            env: folder.env,
        })
    }
}

#[cfg(test)]
mod workspace_folder_tests {
    use super::*;
    use ironclaw_assistant::orchestration::WorkspaceFolders as _;
    use ironclaw_host_api::ids::{TenantId, UserId};
    use ironclaw_product_contracts::surface::ProductSurfaceCaller;

    fn caller() -> ProductSurfaceCaller {
        ProductSurfaceCaller::new(
            TenantId::new("t1").unwrap(),
            UserId::new("alice").unwrap(),
            None,
            None,
        )
    }

    #[test]
    fn the_workspace_alias_names_the_mounted_folder_shared_or_per_caller() {
        let root = std::path::PathBuf::from("/srv/ironclaw/workspace");
        let shared = HostWorkspaceFolders {
            policy: WorkspaceMountPolicy::resolve(false, &[], &[]).unwrap(),
            workspace_root: root.clone(),
        };
        assert_eq!(shared.host_folder(&caller()), Some(root.clone()));
        let per_caller = HostWorkspaceFolders {
            policy: WorkspaceMountPolicy::resolve(true, &[], &[]).unwrap(),
            workspace_root: root.clone(),
        };
        assert_eq!(
            per_caller.host_folder(&caller()),
            Some(root.join("tenants/t1/users/alice"))
        );
    }
}

#[cfg(test)]
mod project_folder_tests {
    use std::collections::HashMap;
    use std::path::Path;

    use ironclaw_assistant::orchestration::ProfileHome;
    use ironclaw_filesystem::DiskFilesystem;
    use ironclaw_host_api::ids::ThreadId;
    use ironclaw_host_api::path::{HostPath, VirtualPath};
    use ironclaw_orchestrator::engine::Engine;

    use super::*;

    /// The whole way: a conversation of a profile with a folder has it at
    /// `/project`, for its file tools and for its commands, beside the
    /// workspace, and one of a profile without has the workspace alone.
    #[tokio::test]
    async fn an_agent_works_in_the_folder_of_its_profile() {
        use ironclaw_assistant::orchestration::WorkspaceFolders as _;
        use ironclaw_filesystem::ScopedFilesystem;
        use ironclaw_host_api::ids::{InvocationId, TenantId, UserId};
        use ironclaw_host_api::path::ScopedPath;
        use ironclaw_host_api::process::CommandExecutionRequest;
        use ironclaw_host_runtime::{HostProcessPort, RuntimeProcessPort};
        use ironclaw_product_contracts::profiles::ProfileSettings;

        let dir = tempfile::tempdir().unwrap();
        let root = ironclaw_host_os::file::real_path(dir.path()).unwrap();
        let (home, storage) = (root.join("home"), root.join("home/.zlo"));
        let project = home.join("garden");
        for at in [&storage.join("workspace"), &project.join("src")] {
            std::fs::create_dir_all(at).unwrap();
        }
        std::fs::write(project.join("src/water.py"), "LITRES = 4\n").unwrap();
        let db = libsql::Builder::new_local(root.join("o.db"));
        let db = Arc::new(db.build().await.unwrap());
        let runtime = Arc::new(ironclaw_libsql_runtime::LibSqlRuntime::new(db).unwrap());
        let engine = Engine::open_libsql(runtime, "ironclaw").await.unwrap();

        let owner = ironclaw_orchestrator::model::ThreadScope {
            tenant_id: TenantId::new("t1").unwrap(),
            user_id: UserId::new("robin").unwrap(),
            agent_id: None,
            project_id: None,
        };
        let scope = |thread: &str| ResourceScope {
            tenant_id: owner.tenant_id.clone(),
            user_id: owner.user_id.clone(),
            agent_id: None,
            project_id: None,
            mission_id: None,
            thread_id: Some(ThreadId::new(thread).unwrap()),
            invocation_id: InvocationId::new(),
        };
        for (thread, folder) in [("coder", Some("~/garden")), ("writer", None)] {
            let id = ThreadId::new(thread).unwrap();
            engine.ensure_thread(&id, &owner, None).await.unwrap();
            let settings = ProfileSettings {
                display_name: thread.into(),
                working_folder: folder.map(str::to_string),
                ..ProfileSettings::default()
            };
            let of = ironclaw_orchestrator::profiles::ProfileOwner::from(&owner);
            let store = engine.store();
            let profile = ironclaw_orchestrator::model::ProfileId::new(thread).unwrap();
            let profile = store
                .create_profile(&of, &profile, &settings)
                .await
                .unwrap();
            assert!(
                store
                    .set_thread_profile(&id, &profile.profile_id)
                    .await
                    .unwrap()
            );
        }

        let mut disk = DiskFilesystem::new();
        let mount = |disk: &mut DiskFilesystem, at: &str, folder: &Path| {
            let folder = HostPath::from_path_buf(folder.to_path_buf());
            disk.mount_local(VirtualPath::new(at).unwrap(), folder)
                .unwrap();
        };
        mount(&mut disk, "/projects", &storage);
        mount(&mut disk, "/projects/workspace", &storage.join("workspace"));
        let disk = Arc::new(disk);
        let projects = Arc::new(ProjectFolders::new(
            &engine,
            ProfileHome::new(home.clone()),
            Arc::clone(&disk),
            std::slice::from_ref(&storage),
        ));
        let policy = crate::runtime_mounts::WorkspaceMountPolicy::PerCaller(None)
            .with_projects(Arc::clone(&projects));
        let port = HostProcessPort::new()
            .with_workdir_alias("/workspace", storage.join("workspace"))
            .with_workspace_scoped_per_caller(true)
            .with_project_folders(Arc::new(CommandFolders(projects)));
        let run = |thread: &str, command: &str| CommandExecutionRequest {
            scope: scope(thread),
            mounts: None,
            command: command.into(),
            workdir: None,
            timeout_secs: Some(10),
            extra_env: HashMap::new(),
        };

        // What the rest of ZLO is told of it is the same folder.
        let folders = crate::runtime_mounts::HostWorkspaceFolders {
            policy: policy.clone(),
            workspace_root: storage.join("workspace"),
        };
        for (thread, folder) in [("coder", Some(project.clone())), ("writer", None)] {
            let thread = ThreadId::new(thread).unwrap();
            assert_eq!(folders.project_folder(&thread).await, folder);
        }

        let view = policy.run_view(&scope("coder")).await.unwrap();
        let files = ScopedFilesystem::with_fixed_view(Arc::clone(&disk), view);
        let water = ScopedPath::new("/project/src/water.py").unwrap();
        let read = files.read_file(&scope("coder"), &water).await;
        assert_eq!(read.unwrap(), b"LITRES = 4\n");
        let out = port.run_command(run(
            "coder",
            "pwd; echo more >> src/water.py; cat src/water.py",
        ));
        assert_eq!(out.await.unwrap().output, "/project\nLITRES = 4\nmore\n");

        let view = policy.run_view(&scope("writer")).await.unwrap();
        assert_eq!(view.mounts.len(), 1, "{view:?}");
        let out = port.run_command(run("writer", "pwd")).await;
        assert_eq!(out.unwrap().output, "/workspace\n");
    }
}
