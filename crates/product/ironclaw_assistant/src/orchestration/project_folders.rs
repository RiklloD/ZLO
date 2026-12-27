//! The folder a conversation works in, for agents on an API model.
//!
//! A profile may have a working folder: a project on this computer, which its
//! coding-agent CLIs run in. An agent on ZLO's own loop had only the shared
//! workspace, and could not reach the project its profile is about. Its
//! conversation's folder is now mounted at `/project` beside `/workspace`:
//! the file tools have it there, and a command that names no folder starts in
//! it. What the agent may do is decided as before, by its profile's approval
//! mode; only where its tools reach is wider, by the one folder the person
//! chose (or the worktree the conversation was given).
//!
//! It exists only where the agent's shell runs on this computer anyway
//! (single-user, local). A folder that holds ZLO's own data, or lies in it,
//! is never mounted: tokens, secrets and the database are no project.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, PoisonError, RwLock, Weak};

use ironclaw_filesystem::DiskFilesystem;
use ironclaw_host_api::ids::ThreadId;
use ironclaw_host_api::path::{HostPath, VirtualPath};
use ironclaw_host_api::resource::ResourceScope;
use ironclaw_orchestrator::engine::Engine;
use sha2::{Digest, Sha256};

use super::profiles::ProfileHome;

/// Where the folders are in the virtual namespace, each by a name of its own.
const FOLDERS: &str = "/projects/folders";

/// The folder of one conversation, as its commands are told of it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkingFolder {
    /// Canonical, on this computer.
    pub path: PathBuf,
    /// Whose commits a command there makes, which git would read from the
    /// home folder commands do not have.
    pub env: HashMap<String, String>,
}

/// Finds, mounts and remembers those folders.
pub struct ProjectFolders {
    engine: Weak<Engine>,
    home: ProfileHome,
    disk: Arc<DiskFilesystem>,
    /// ZLO's own folders, canonical.
    kept_out: Vec<PathBuf>,
    /// The folder each conversation had when its last run began.
    threads: RwLock<HashMap<ThreadId, WorkingFolder>>,
}

impl std::fmt::Debug for ProjectFolders {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProjectFolders").finish_non_exhaustive()
    }
}

/// `path` as it is on disk, if an agent may work in it.
fn project_at(path: &Path, kept_out: &[PathBuf]) -> Option<PathBuf> {
    let folder = ironclaw_host_os::file::real_path(path).ok()?; // silent-ok: a folder that is gone is no project
    let ours = |own: &PathBuf| folder.starts_with(own) || own.starts_with(&folder);
    let usable = folder.is_dir() && folder.parent().is_some() && !kept_out.iter().any(ours);
    if !usable {
        tracing::debug!("a working folder is not one an agent on an API model may work in");
    }
    usable.then_some(folder)
}

/// The virtual folder that stands for `folder`.
fn target_of(folder: &Path) -> String {
    let name = Sha256::digest(folder.as_os_str().as_encoded_bytes());
    let name: String = name[..12].iter().map(|b| format!("{b:02x}")).collect();
    format!("{FOLDERS}/{name}")
}

impl ProjectFolders {
    /// `own` are ZLO's own folders, which no conversation works in.
    pub fn new(
        engine: &Arc<Engine>,
        home: ProfileHome,
        disk: Arc<DiskFilesystem>,
        own: &[PathBuf],
    ) -> Self {
        let own = own
            .iter()
            .filter_map(|p| ironclaw_host_os::file::real_path(p).ok()); // silent-ok: what is not there holds nothing
        Self {
            engine: Arc::downgrade(engine),
            home,
            disk,
            kept_out: own.collect(),
            threads: RwLock::new(HashMap::new()),
        }
    }

    /// The virtual folder of the conversation `scope` names, mounted; its
    /// commands start there from now on. None when it has none.
    pub async fn mounted(&self, scope: &ResourceScope) -> Option<String> {
        let thread = scope.thread_id.as_ref()?;
        let found = self.look(thread).await;
        let mut threads = self.threads.write().unwrap_or_else(PoisonError::into_inner);
        let Some((project, target)) = found else {
            threads.remove(thread);
            return None;
        };
        threads.insert(thread.clone(), project);
        Some(target)
    }

    /// The folder `thread` works in, canonical: what a run of it has at
    /// `/project`.
    pub async fn folder(&self, thread: &ThreadId) -> Option<PathBuf> {
        let given = self.given(self.engine.upgrade()?, thread).await?;
        let kept_out = self.kept_out.clone();
        let looked = tokio::task::spawn_blocking(move || project_at(&given, &kept_out)).await;
        looked.ok().flatten() // silent-ok: logged there, or the runtime is going down
    }

    async fn given(&self, engine: Arc<Engine>, thread: &ThreadId) -> Option<PathBuf> {
        let chosen = |profile: &_| self.home.chosen_folder(profile);
        match engine.given_folder(thread, chosen).await {
            Ok(given) => given,
            Err(error) => {
                tracing::debug!(%error, thread_id = %thread, "its project folder was not found");
                None
            }
        }
    }

    async fn look(&self, thread: &ThreadId) -> Option<(WorkingFolder, String)> {
        let engine = self.engine.upgrade()?;
        let given = self.given(Arc::clone(&engine), thread).await?;
        let (disk, kept_out) = (Arc::clone(&self.disk), self.kept_out.clone());
        let mounted = tokio::task::spawn_blocking(move || {
            let folder = project_at(&given, &kept_out)?;
            let target = target_of(&folder);
            let root = VirtualPath::new(target.clone()).ok()?; // silent-ok: built from a constant and hex digits
            match disk.mount_folder(root, HostPath::from_path_buf(folder.clone())) {
                Ok(()) => Some((folder, target)),
                Err(error) => {
                    tracing::debug!(%error, "a project folder was not mounted");
                    None
                }
            }
        })
        .await;
        let (path, target) = mounted.ok().flatten()?; // silent-ok: logged above, or the runtime is going down
        let env = engine.git_identity(&path).await;
        Some((WorkingFolder { path, env }, target))
    }

    /// The folder the conversation of `scope` had when it was last
    /// [`mounted`](Self::mounted).
    pub fn current(&self, scope: &ResourceScope) -> Option<WorkingFolder> {
        let threads = self.threads.read().unwrap_or_else(PoisonError::into_inner);
        threads.get(scope.thread_id.as_ref()?).cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zlos_own_data_is_no_project() {
        let dir = tempfile::tempdir().unwrap();
        let root = ironclaw_host_os::file::real_path(dir.path()).unwrap();
        for at in ["home/.zlo/local-dev", "home/project", "other"] {
            std::fs::create_dir_all(root.join(at)).unwrap();
        }
        let own = [root.join("home/.zlo")];
        let at = |path: &str| project_at(&root.join(path), &own);
        assert_eq!(at("home/project"), Some(root.join("home/project")));
        assert_eq!(at("other"), Some(root.join("other")));
        for refused in ["home", "home/.zlo", "home/.zlo/local-dev", "gone"] {
            assert_eq!(at(refused), None, "{refused}");
        }
        assert_eq!(project_at(Path::new("/"), &own), None);
        // By way of a link it is what the link leads to.
        ironclaw_host_os::file::link_dir(&root.join("home/.zlo"), &root.join("way")).unwrap();
        assert_eq!(at("way"), None);
        assert_eq!(target_of(Path::new("/a")), target_of(Path::new("/a")));
        assert_ne!(target_of(Path::new("/a")), target_of(Path::new("/b")));
    }
}
