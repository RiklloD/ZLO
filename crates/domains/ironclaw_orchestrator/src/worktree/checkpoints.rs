//! Universal per-turn git-tree checkpoints (`/undo` and `/redo`).
//!
//! Captures the exact working tree (tracked edits + untracked non-ignored
//! files) into a git tree object using a scratch `GIT_INDEX_FILE` so the
//! repository's real `.git/index`, `HEAD`, and `git stash` list are never
//! touched. Each snapshot is pinned under `refs/zlo/checkpoints/<thread>/<seq>`
//! so `git gc` keeps it reachable.
//!
//! Restoring a checkpoint automatically captures a safety snapshot of the
//! current working tree first (returned in [`CheckpointRestoreResult`]), making
//! every `/undo` cleanly reversible via `/redo`.

use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ironclaw_host_api::ids::ThreadId;
use serde::{Deserialize, Serialize};

use super::git::sh_quote;
use super::{HostCommand, HostCommandRunner};
use crate::error::OrchestratorError;

const CHECKPOINT_TIMEOUT: Duration = Duration::from_secs(60);

const SAFE_GIT_PREFIX: &str = "GIT_NO_LAZY_FETCH=1 GIT_TERMINAL_PROMPT=0 GIT_ASKPASS=false \
SSH_ASKPASS=false GIT_SSH_COMMAND=false git -c core.hooksPath=/dev/null -c core.fsmonitor=false \
-c protocol.allow=never -c core.sshCommand=false -c credential.helper=";

/// One captured working-tree checkpoint for a thread turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnCodeCheckpoint {
    pub seq: u32,
    pub tree_oid: String,
    pub head_oid: Option<String>,
    pub ref_name: String,
    pub label: Option<String>,
}

/// Outcome of restoring a working tree to a prior checkpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckpointRestoreResult {
    /// The tree OID that was restored into the working tree.
    pub restored_tree_oid: String,
    /// Snapshot of the working tree taken immediately before restoring, so
    /// the caller can `/redo` back to the pre-undo state.
    pub safety_tree_oid: String,
    /// Ref pinning `safety_tree_oid`.
    pub safety_ref_name: String,
}

fn sanitize_ref_segment(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() {
        "thread".to_string()
    } else {
        cleaned
    }
}

fn checkpoint_ref_prefix(thread_id: &ThreadId) -> String {
    format!(
        "refs/zlo/checkpoints/{}",
        sanitize_ref_segment(&thread_id.to_string())
    )
}

fn scratch_index_name(tag: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!(".zlo-ckpt-index-{tag}-{nanos}")
}

fn is_valid_oid(s: &str) -> bool {
    (s.len() == 40 || s.len() == 64) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

async fn run_sh(
    runner: &dyn HostCommandRunner,
    dir: &Path,
    line: String,
) -> Result<String, OrchestratorError> {
    let out = runner
        .run(HostCommand {
            line,
            workdir: dir.to_path_buf(),
            timeout: CHECKPOINT_TIMEOUT,
        })
        .await?;
    if !out.success() {
        let msg = out.output.trim();
        return Err(OrchestratorError::request(
            "checkpoint_git_failed",
            if msg.is_empty() {
                format!("git exited with status {}", out.exit_code)
            } else {
                msg.chars().take(600).collect()
            },
        ));
    }
    Ok(out.output.trim().to_string())
}

/// Snapshot the full working tree (tracked edits + untracked non-ignored files)
/// into a git tree object using a temporary scratch index.
async fn snapshot_working_tree(
    runner: &dyn HostCommandRunner,
    dir: &Path,
    tag: &str,
) -> Result<String, OrchestratorError> {
    let scratch = scratch_index_name(tag);
    // Resolve git-dir so the scratch index lives inside `.git/` (never in the
    // working tree itself) and is always cleaned up on exit.
    let script = format!(
        r#"gd=$({git} rev-parse --git-dir) || exit 1
idx="$gd/{scratch}"
cleanup() {{ rm -f "$idx"; }}
trap cleanup EXIT
GIT_INDEX_FILE="$idx" {git} add -A -- . || exit 1
GIT_INDEX_FILE="$idx" {git} write-tree"#,
        git = SAFE_GIT_PREFIX,
        scratch = sh_quote(&scratch),
    );
    let tree_oid = run_sh(runner, dir, script).await?;
    let oid = tree_oid
        .lines()
        .last()
        .map(str::trim)
        .unwrap_or_default()
        .to_string();
    if !is_valid_oid(&oid) {
        return Err(OrchestratorError::request(
            "checkpoint_invalid_tree",
            format!("expected git tree OID, got `{oid}`"),
        ));
    }
    Ok(oid)
}

/// Capture a working-tree checkpoint for `thread_id` at turn sequence `seq`
/// and pin it under `refs/zlo/checkpoints/<thread>/<seq>`.
pub async fn capture_turn_checkpoint(
    runner: &dyn HostCommandRunner,
    dir: &Path,
    thread_id: &ThreadId,
    seq: u32,
    label: Option<String>,
) -> Result<TurnCodeCheckpoint, OrchestratorError> {
    let tree_oid = snapshot_working_tree(runner, dir, &format!("cap-{seq}")).await?;
    let head_oid = run_sh(
        runner,
        dir,
        format!("{SAFE_GIT_PREFIX} rev-parse --verify HEAD"),
    )
    .await
    .ok()
    .filter(|s| is_valid_oid(s));

    let ref_name = format!("{}/{seq:06}", checkpoint_ref_prefix(thread_id));
    let pin = format!(
        "{SAFE_GIT_PREFIX} update-ref {} {}",
        sh_quote(&ref_name),
        sh_quote(&tree_oid)
    );
    run_sh(runner, dir, pin).await?;

    Ok(TurnCodeCheckpoint {
        seq,
        tree_oid,
        head_oid,
        ref_name,
        label,
    })
}

/// List pinned turn checkpoints for `thread_id` in ascending `seq` order.
pub async fn list_turn_checkpoints(
    runner: &dyn HostCommandRunner,
    dir: &Path,
    thread_id: &ThreadId,
) -> Result<Vec<TurnCodeCheckpoint>, OrchestratorError> {
    let prefix = format!("{}/", checkpoint_ref_prefix(thread_id));
    let cmd = format!(
        "{SAFE_GIT_PREFIX} for-each-ref {} {}",
        sh_quote("--format=%(refname)%09%(objectname)"),
        sh_quote(&prefix)
    );
    let raw = run_sh(runner, dir, cmd).await?;
    let mut checkpoints = Vec::new();
    for line in raw.lines() {
        let Some((ref_name, oid)) = line.split_once('\t') else {
            continue;
        };
        let Some(tail) = ref_name.strip_prefix(&prefix) else {
            continue;
        };
        let Ok(seq) = tail.parse::<u32>() else {
            continue;
        };
        if !is_valid_oid(oid) {
            continue;
        }
        checkpoints.push(TurnCodeCheckpoint {
            seq,
            tree_oid: oid.to_string(),
            head_oid: None,
            ref_name: ref_name.to_string(),
            label: None,
        });
    }
    checkpoints.sort_by_key(|c| c.seq);
    Ok(checkpoints)
}

/// Restore `dir`'s working tree to `target_tree_oid`.
///
/// Captures a safety snapshot of the current working tree first and pins it
/// under `refs/zlo/checkpoints/<thread>/redo` so the restore can always be
/// undone. Leaves `.gitignore`d files and `.git/index` untouched.
pub async fn restore_turn_checkpoint(
    runner: &dyn HostCommandRunner,
    dir: &Path,
    thread_id: &ThreadId,
    target_tree_oid: &str,
) -> Result<CheckpointRestoreResult, OrchestratorError> {
    if !is_valid_oid(target_tree_oid) {
        return Err(OrchestratorError::request(
            "checkpoint_invalid_tree",
            format!("invalid target tree OID `{target_tree_oid}`"),
        ));
    }

    let safety_tree_oid = snapshot_working_tree(runner, dir, "pre-restore").await?;
    let safety_ref_name = format!("{}/redo", checkpoint_ref_prefix(thread_id));
    run_sh(
        runner,
        dir,
        format!(
            "{SAFE_GIT_PREFIX} update-ref {} {}",
            sh_quote(&safety_ref_name),
            sh_quote(&safety_tree_oid)
        ),
    )
    .await?;

    if safety_tree_oid != target_tree_oid {
        let scratch = scratch_index_name("restore");
        // Populate scratch index from the exact current working-tree snapshot,
        // then perform a 2-way `read-tree -m -u` to `target_tree_oid`. This
        // updates modified/deleted files and removes files created after the
        // checkpoint without touching `.git/index`, `HEAD`, or ignored files.
        let script = format!(
            r#"gd=$({git} rev-parse --git-dir) || exit 1
idx="$gd/{scratch}"
cleanup() {{ rm -f "$idx"; }}
trap cleanup EXIT
GIT_INDEX_FILE="$idx" {git} add -A -- . || exit 1
GIT_INDEX_FILE="$idx" {git} read-tree -m -u {cur} {target}"#,
            git = SAFE_GIT_PREFIX,
            scratch = sh_quote(&scratch),
            cur = sh_quote(&safety_tree_oid),
            target = sh_quote(target_tree_oid),
        );
        run_sh(runner, dir, script).await?;
    }

    Ok(CheckpointRestoreResult {
        restored_tree_oid: target_tree_oid.to_string(),
        safety_tree_oid,
        safety_ref_name,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worktree::HostCommandOutput;
    use async_trait::async_trait;

    struct LocalShellRunner;

    #[async_trait]
    impl HostCommandRunner for LocalShellRunner {
        async fn run(&self, c: HostCommand) -> Result<HostCommandOutput, OrchestratorError> {
            let out = tokio::process::Command::new("sh")
                .arg("-c")
                .arg(format!("({}) 2>&1", c.line))
                .current_dir(&c.workdir)
                .env("GIT_TERMINAL_PROMPT", "0")
                .output()
                .await
                .map_err(|e| OrchestratorError::request("command_failed", e.to_string()))?;
            Ok(HostCommandOutput {
                exit_code: i64::from(out.status.code().unwrap_or(-1)),
                output: String::from_utf8_lossy(&out.stdout).into_owned(),
            })
        }
    }

    async fn init_temp_repo(dir: &Path) {
        let runner = LocalShellRunner;
        run_sh(&runner, dir, "git init -b main".into())
            .await
            .expect("git init");
        run_sh(
            &runner,
            dir,
            "git config user.email test@zlo.dev && git config user.name ZLO".into(),
        )
        .await
        .expect("git config");
        std::fs::write(dir.join(".gitignore"), "ignored.log\n").expect("gitignore");
        std::fs::write(dir.join("tracked.txt"), "v1\n").expect("tracked");
        std::fs::write(dir.join("keep_me.txt"), "original\n").expect("keep_me");
        run_sh(&runner, dir, "git add . && git commit -m init".into())
            .await
            .expect("commit");
    }

    #[tokio::test]
    async fn capture_restore_and_redo_round_trip_preserves_ignored_files() {
        let tmp = tempfile::tempdir().expect("tempdir");
        init_temp_repo(tmp.path()).await;
        let runner = LocalShellRunner;
        let thread = ThreadId::new("thread:ckpt-test").expect("valid");

        // Ignored file must survive undo and redo untouched.
        std::fs::write(tmp.path().join("ignored.log"), "build-cache").expect("ignored");

        let ckpt0 = capture_turn_checkpoint(&runner, tmp.path(), &thread, 1, Some("turn 1".into()))
            .await
            .expect("capture ckpt 1");
        assert!(ckpt0.head_oid.is_some());

        // Simulate an agent turn: edit tracked, delete tracked, add untracked.
        std::fs::write(tmp.path().join("tracked.txt"), "v2-broken\n").expect("edit");
        std::fs::remove_file(tmp.path().join("keep_me.txt")).expect("delete");
        std::fs::write(tmp.path().join("generated.rs"), "fn oops() {}\n").expect("untracked");

        let ckpt1 = capture_turn_checkpoint(&runner, tmp.path(), &thread, 2, Some("turn 2".into()))
            .await
            .expect("capture ckpt 2");
        assert_ne!(ckpt0.tree_oid, ckpt1.tree_oid);

        let listed = list_turn_checkpoints(&runner, tmp.path(), &thread)
            .await
            .expect("list");
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].seq, 1);
        assert_eq!(listed[1].seq, 2);

        // Undo back to checkpoint 1.
        let undone = restore_turn_checkpoint(&runner, tmp.path(), &thread, &ckpt0.tree_oid)
            .await
            .expect("undo");
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("tracked.txt")).expect("read"),
            "v1\n"
        );
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("keep_me.txt")).expect("read"),
            "original\n"
        );
        assert!(!tmp.path().join("generated.rs").exists());
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("ignored.log")).expect("ignored"),
            "build-cache"
        );

        // Redo using the safety snapshot returned by undo.
        restore_turn_checkpoint(&runner, tmp.path(), &thread, &undone.safety_tree_oid)
            .await
            .expect("redo");
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("tracked.txt")).expect("read"),
            "v2-broken\n"
        );
        assert!(!tmp.path().join("keep_me.txt").exists());
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("generated.rs")).expect("read"),
            "fn oops() {}\n"
        );
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("ignored.log")).expect("ignored"),
            "build-cache"
        );
    }
}
