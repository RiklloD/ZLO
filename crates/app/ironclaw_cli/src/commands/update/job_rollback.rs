//! Keep the previous Linux app files or standalone executable until restart
//! succeeds. The macOS installer owns its bundle transaction separately.
use super::{
    InstallKind, LINUX_BACKEND, LINUX_WINDOW_ASSETS, Restarted, STAGED_WINDOW, UpdatePaths,
    WINDOWS_COMMAND, canonical_backend, files_under, process_exe, window_backend_pid,
};
use anyhow::Context as _;
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

pub(super) fn replace(
    kind: &InstallKind,
    stage: &Path,
    swap: impl FnOnce() -> anyhow::Result<Restarted>,
) -> anyhow::Result<Restarted> {
    let (root, files) = match kind {
        InstallKind::Zlo { .. } => return swap(),
        InstallKind::Binary { target } => (
            target.parent().context("Missing install directory")?,
            BTreeSet::from([PathBuf::from(
                target.file_name().context("Missing executable name")?,
            )]),
        ),
        InstallKind::LinuxApp { dir } => {
            let mut names: BTreeSet<_> = files_under(&stage.join(STAGED_WINDOW))?
                .into_iter()
                .collect();
            names.insert(LINUX_BACKEND.into());
            if cfg!(windows) && dir.join(WINDOWS_COMMAND).is_file() {
                names.insert(WINDOWS_COMMAND.into());
            }
            let assets = dir.join(LINUX_WINDOW_ASSETS);
            if assets.is_dir() {
                names.extend(
                    files_under(&assets)?
                        .into_iter()
                        .map(|name| Path::new(LINUX_WINDOW_ASSETS).join(name)),
                );
            }
            (dir.as_path(), names)
        }
    };
    let saved = tempfile::Builder::new()
        .prefix(".zlo-rollback-")
        .tempdir_in(root)?;
    let mut undo = Vec::new();
    for name in files {
        let file = root.join(&name);
        for part in name.ancestors().filter(|part| !part.as_os_str().is_empty()) {
            anyhow::ensure!(
                !root.join(part).is_symlink(),
                "Refusing to replace a symlink in {}",
                file.display()
            );
        }
        let backup = if file.try_exists()? {
            anyhow::ensure!(file.is_file(), "Not an installed file: {}", file.display());
            let copy = saved.path().join(undo.len().to_string());
            // Use independent copies. A hard link would keep the old Linux
            // executable named, breaking the window's deleted-inode detector.
            fs::copy(&file, &copy).with_context(|| format!("Back up {}", file.display()))?;
            Some(copy)
        } else {
            None
        };
        undo.push((file, backup));
    }
    let error = match swap() {
        Ok(done) => return Ok(done),
        Err(e) => e,
    };
    let mut failures = Vec::new();
    for (file, backup) in undo.into_iter().rev() {
        let result = match backup {
            Some(copy) => ironclaw_host_os::file::replace(&copy, &file),
            None => match fs::remove_file(&file) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                result => result,
            },
        };
        if let Err(e) = result {
            failures.push(format!("{}: {e}", file.display()));
        }
    }
    if !failures.is_empty() {
        anyhow::bail!(
            "Update failed ({error:#}). Rollback incomplete at {}: {}",
            saved.keep().display(),
            failures.join(", ")
        );
    }
    Err(error.context("Update failed. Previous version restored"))
}

pub(super) fn verify(
    kind: &InstallKind,
    paths: &UpdatePaths,
    restarted: Restarted,
) -> anyhow::Result<()> {
    use crate::commands::service::{ServicePlatform, ServiceState};
    if !matches!(restarted, Restarted::ByWindow | Restarted::Service) {
        return Ok(());
    }
    let mut previous = None;
    for _ in 0..30 {
        std::thread::sleep(Duration::from_secs(1));
        let current = match (kind, restarted) {
            (InstallKind::LinuxApp { dir }, Restarted::ByWindow) => {
                let target = canonical_backend(dir);
                window_backend_pid(&paths.desktop_backend_pid_file(), &target, process_exe).filter(
                    |pid| {
                        process_exe(*pid)
                            .as_deref()
                            .is_some_and(|exe| super::same_program(exe, &target))
                    },
                )
            }
            (_, Restarted::Service) => {
                (ServicePlatform::detect()?.current_state()? == ServiceState::Running).then_some(0)
            }
            _ => None,
        };
        if current.is_some() && current == previous {
            return Ok(());
        }
        previous = current;
    }
    anyhow::bail!("Updated backend did not stay running")
}
