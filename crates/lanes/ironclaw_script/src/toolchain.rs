//! Finds the Blood compiler and the Clang it links with.
//!
//! The pinned folders `tools/ironclaw_blood/bootstrap.sh` owns come first.
//! `~/.local/blood/blood` comes late on purpose: on a computer where agents
//! build a lot it is a wrapper that queues every build behind the others.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use ironclaw_host_api::script::ScriptError;
use ironclaw_host_os::program::file_name;
use tokio::process::Command;
use tokio::sync::Mutex;

const VERSION_TIMEOUT: Duration = Duration::from_secs(15);
/// Names a compiler outright; nothing else is tried when it is set.
const BLOOD_ENV: &str = "ZLO_BLOOD";
/// The versions ZLO is built and tried with, best first.
const PREFERRED: [&str; 2] = ["blood-0.0.23", "blood-0.0.19"];
const HOW_TO_INSTALL: &str = "run `tools/ironclaw_blood/bootstrap.sh --install` (on Windows `bootstrap.ps1 -Install`) from ZLO's source folder, or set ZLO_BLOOD to a `blood` compiler";

/// A compiler that answered, with what a build needs of its surroundings.
#[derive(Debug, Clone)]
pub(crate) struct Toolchain {
    pub(crate) blood: PathBuf,
    /// What `blood --version` said: part of every cache key.
    pub(crate) version: String,
    /// `PATH` for the compiler: Clang's folder, then ours.
    pub(crate) path: OsString,
}

/// Remembers the compiler once it was found; looks again while it was not.
#[derive(Default)]
pub(crate) struct ToolchainFinder {
    found: Mutex<Option<Toolchain>>,
}

impl ToolchainFinder {
    pub(crate) async fn get(&self) -> Result<Toolchain, ScriptError> {
        let mut found = self.found.lock().await;
        if let Some(toolchain) = found.as_ref()
            && toolchain.blood.is_file()
        {
            return Ok(toolchain.clone());
        }
        *found = None;
        let toolchain = find().await?;
        tracing::debug!(blood = %toolchain.blood.display(), version = %toolchain.version, "blood compiler for scripts");
        *found = Some(toolchain.clone());
        Ok(toolchain)
    }
}

async fn find() -> Result<Toolchain, ScriptError> {
    let clang_dir = clang_dir().ok_or_else(|| ScriptError::Unavailable {
        reason: if cfg!(target_os = "macos") {
            "Clang is missing, which links a script's program: run `xcode-select --install`"
        } else if cfg!(windows) {
            "Clang is missing, which links a script's program: run `winget install LLVM.LLVM`"
        } else {
            "Clang is missing, which links a script's program: install the `clang` package"
        }
        .to_string(),
    })?;
    let path = compiler_path(&clang_dir);
    if let Some(named) = std::env::var_os(BLOOD_ENV).filter(|value| !value.is_empty()) {
        let blood = PathBuf::from(named);
        return match version(&blood, &path).await {
            Ok(version) => Ok(Toolchain {
                blood,
                version,
                path,
            }),
            Err(reason) => {
                tracing::debug!(%reason, "the compiler ZLO_BLOOD names does not run");
                Err(ScriptError::Unavailable {
                    reason:
                        "ZLO_BLOOD does not name a Blood compiler that runs: correct it or unset it"
                            .to_string(),
                })
            }
        };
    }
    for blood in candidates() {
        if !is_program(&blood) {
            continue;
        }
        match version(&blood, &path).await {
            Ok(version) => {
                return Ok(Toolchain {
                    blood,
                    version,
                    path,
                });
            }
            Err(reason) => {
                tracing::debug!(blood = %blood.display(), %reason, "a blood compiler that does not run");
            }
        }
    }
    Err(ScriptError::Unavailable {
        reason: format!("the Blood compiler is missing: {HOW_TO_INSTALL}"),
    })
}

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

fn path_dirs() -> Vec<PathBuf> {
    std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect())
        .unwrap_or_default()
}

fn candidates() -> Vec<PathBuf> {
    let blood = file_name("blood");
    let mut all = Vec::new();
    if let Some(home) = home() {
        let local = home.join(".local");
        all.extend(PREFERRED.iter().map(|name| local.join(name).join(&blood)));
        all.extend(
            other_versions(&local)
                .into_iter()
                .map(|dir| dir.join(&blood)),
        );
        all.push(home.join(".blood/bin").join(&blood));
        all.push(local.join("blood").join(&blood));
    }
    all.extend(path_dirs().into_iter().map(|dir| dir.join(&blood)));
    all
}

/// `~/.local/blood-X.Y.Z` folders that are not preferred ones, newest first.
fn other_versions(local: &Path) -> Vec<PathBuf> {
    let entries = match std::fs::read_dir(local) {
        Ok(entries) => entries,
        Err(error) => {
            tracing::debug!(%error, "no folder of blood versions to look in");
            return Vec::new();
        }
    };
    let mut versions: Vec<(Vec<u32>, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?; // silent-ok: not one of our folders
            if PREFERRED.contains(&name.as_str()) {
                return None;
            }
            let numbers = name
                .strip_prefix("blood-")?
                .split('.')
                .map(|part| part.parse::<u32>().ok())
                .collect::<Option<Vec<u32>>>()?;
            Some((numbers, entry.path()))
        })
        .collect();
    versions.sort_by(|a, b| b.0.cmp(&a.0));
    versions.into_iter().map(|(_, dir)| dir).collect()
}

fn is_program(path: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false; // silent-ok: a candidate that is not there is not an error
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        metadata.is_file()
    }
}

/// The folder of a Clang. Blood picks the exact one itself (`clang`, or the
/// newest `clang-NN`) from the `PATH` we give it.
fn clang_dir() -> Option<PathBuf> {
    let mut dirs = path_dirs();
    if cfg!(windows)
        && let Some(programs) = std::env::var_os("ProgramFiles")
    {
        dirs.push(PathBuf::from(programs).join(r"LLVM\bin"));
    }
    // A service is often started with a shorter PATH than a person's shell.
    dirs.extend(
        [
            "/usr/local/bin",
            "/usr/bin",
            "/opt/homebrew/opt/llvm/bin",
            "/usr/local/opt/llvm/bin",
        ]
        .map(PathBuf::from),
    );
    if let Some(named) = std::env::var_os("BLOOD_CC").map(PathBuf::from)
        && named.is_absolute()
        && is_program(&named)
    {
        return named.parent().map(Path::to_path_buf);
    }
    dirs.into_iter().find(|dir| {
        is_program(&dir.join(file_name("clang")))
            || (cfg!(target_os = "macos") && is_program(&dir.join("cc")))
            || (16..=40).any(|major| is_program(&dir.join(format!("clang-{major}"))))
    })
}

/// Looked in after `PATH`.
const SYSTEM_DIRS: &[&str] = if cfg!(unix) {
    &["/usr/local/bin", "/usr/bin", "/bin"]
} else {
    &[]
};

fn compiler_path(clang_dir: &Path) -> OsString {
    let mut dirs = vec![clang_dir.to_path_buf()];
    for dir in path_dirs()
        .into_iter()
        .chain(SYSTEM_DIRS.iter().map(PathBuf::from))
    {
        if dir.is_absolute() && !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    std::env::join_paths(&dirs).unwrap_or_else(|error| {
        tracing::debug!(%error, "PATH cannot be joined; the compiler gets the system's folders");
        std::env::join_paths(SYSTEM_DIRS).unwrap_or_default() // silent-ok: none of these holds a separator
    })
}

async fn version(blood: &Path, path: &OsStr) -> Result<String, String> {
    let mut command = Command::new(blood);
    command
        .arg("--version")
        .env_clear()
        .envs(ironclaw_host_os::program::system_env())
        .env("PATH", path)
        .env("BLOOD_TOOLCHAIN", "local")
        .env("BLOOD_OFFLINE", "1")
        .stdin(Stdio::null())
        .kill_on_drop(true);
    if let Some(home) = home() {
        command.env("HOME", home);
    }
    let output = tokio::time::timeout(VERSION_TIMEOUT, command.output())
        .await
        .map_err(|error| format!("`--version` took too long: {error}"))?
        .map_err(|error| error.to_string())?;
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if !output.status.success() || !text.starts_with("blood ") {
        return Err(format!("`--version` ended with {}", output.status));
    }
    Ok(text)
}
