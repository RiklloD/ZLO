//! The checkout a finished Claude session is read back into
//! (`claude --teleport` fetches and switches branches there): a clone of the
//! planet's repository that ZLO makes and keeps for nothing else.

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use tokio::process::Command;

use super::config::canonical_repo;

const CLONE: Duration = Duration::from_secs(600);

/// Git without the repository's hooks, prompts or an outer repository.
fn git() -> Command {
    let mut git = Command::new("git");
    git.args([
        "-c",
        "core.hooksPath=/dev/null",
        "-c",
        "core.fsmonitor=false",
    ])
    .env_remove("GIT_DIR")
    .env_remove("GIT_WORK_TREE")
    .env_remove("GIT_INDEX_FILE")
    .env("GIT_TERMINAL_PROMPT", "0")
    .env("GIT_LFS_SKIP_SMUDGE", "1")
    .stdin(Stdio::null())
    .stderr(Stdio::null())
    .kill_on_drop(true);
    git
}

/// Make the clone when it is not there. Two at once end with one.
pub(crate) async fn ensure(root: &Path, reader: &Path) -> Result<(), String> {
    if canonical_repo(reader) {
        return Ok(());
    }
    let failed = |what: &str| {
        format!("ZLO could not prepare its own copy of the repository to read results in ({what}).")
    };
    let folder = reader.parent().ok_or_else(|| failed("no folder"))?;
    crate::session_import::files::private_dir(folder)
        .await
        .map_err(|e| failed(&e.kind().to_string()))?;
    let next = folder.join(format!(".new-{}", uuid::Uuid::new_v4().simple()));
    let made = clone(root, &next).await;
    let placed = match made {
        Ok(()) => tokio::fs::rename(&next, reader)
            .await
            .map_err(|e| e.kind().to_string()),
        Err(why) => Err(why),
    };
    let Err(why) = placed else {
        return Ok(());
    };
    if let Err(error) = tokio::fs::remove_dir_all(&next).await {
        tracing::debug!(%error, "no unfinished clone to remove");
    }
    // Another run placed it first.
    if canonical_repo(reader) {
        return Ok(());
    }
    Err(failed(&why))
}

async fn clone(root: &Path, to: &Path) -> Result<(), String> {
    let run = |mut cmd: Command| async move {
        tokio::time::timeout(CLONE, cmd.output())
            .await
            .map_err(|_| "git took too long".to_string())?
            .map_err(|e| format!("git: {}", e.kind()))
    };
    let mut cmd = git();
    cmd.args(["clone", "--quiet", "--"]).arg(root).arg(to);
    if !run(cmd).await?.status.success() {
        return Err("git clone failed".into());
    }
    // Branches of the cloud arrive where the repository's own do.
    let mut cmd = git();
    cmd.arg("-C")
        .arg(root)
        .args(["config", "--get", "remote.origin.url"]);
    let origin = run(cmd).await?.stdout;
    let origin = String::from_utf8_lossy(&origin).trim().to_string();
    if origin.is_empty() {
        return Ok(());
    }
    let mut cmd = git();
    cmd.arg("-C")
        .arg(to)
        .args(["config", "remote.origin.url", &origin]);
    if !run(cmd).await?.status.success() {
        return Err("git config failed".into());
    }
    Ok(())
}
