//! The git commands worktree isolation needs, run through the host's
//! [`HostCommandRunner`]. No command here forces anything: no `--force`,
//! no `reset --hard`, no checkout over local changes.
//!
//! Every invocation runs with the repository's hooks and fsmonitor off and
//! with every network path closed: no lazy fetch of missing objects from a
//! promisor remote, no transport of any protocol, no ssh, askpass or
//! credential helper. None of these commands needs the network, so a
//! missing object fails the command instead of reaching out. The one
//! exception is [`Git::fetch_branch`], which a new project's branch starts
//! from: one branch of `origin`, for a few seconds at most, and never by a
//! program the repository's own config names.
//!
//! Trusted: the repository's own local config (`.git/config`). Filters
//! (smudge/clean, e.g. git-lfs) and merge drivers named by
//! `.gitattributes` run as configured, because they can only be defined in
//! that local config, which a clone never brings — the same trust the
//! person already gives their own git.

use std::path::{Path, PathBuf};
use std::time::Duration;

use super::{
    CommitId, HostCommand, HostCommandEvent, HostCommandOutput, HostCommandRunner, WorktreeBranch,
};
use crate::error::OrchestratorError;

type Result<T> = std::result::Result<T, OrchestratorError>;

const GIT_TIMEOUT: Duration = Duration::from_secs(120);
/// A start waits this long for the newest main; then the one here has to do.
const FETCH_TIMEOUT: Duration = Duration::from_secs(8);
/// [`SAFE_CONFIG`] for the one command that may reach `origin`: with the
/// person's own way of signing in, and nobody to answer a prompt.
const FETCH_CONFIG: &str = "GIT_NO_LAZY_FETCH=1 GIT_TERMINAL_PROMPT=0 GIT_ASKPASS=false \
SSH_ASKPASS=false SSH_ASKPASS_REQUIRE=force git -c core.hooksPath=/dev/null \
-c core.fsmonitor=false -c gc.auto=0 -c maintenance.auto=false -c protocol.allow=never \
-c protocol.https.allow=always -c protocol.ssh.allow=always -c protocol.file.allow=always";
/// What in a repository's own config would have a fetch run a program of its
/// choice, or read more config.
const FETCH_PROGRAMS: &str = r"^(core\.(sshcommand|askpass|gitproxy)|credential\..*|remote\.origin\.(uploadpack|vcs|proxy)|include\..*|includeif\..*)$";
/// Git output past this many bytes is cut in error messages.
const MESSAGE_MAX: usize = 1_500;

/// Quote one argument for `sh -c`.
pub(crate) fn sh_quote(arg: &str) -> String {
    if !arg.is_empty()
        && arg
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./:=@%+,".contains(c))
    {
        return arg.to_string();
    }
    format!("'{}'", arg.replace('\'', r"'\''"))
}

/// Environment and config every orchestration git command runs with: no
/// hooks of any kind (`post-checkout` on `worktree add`, `post-commit`,
/// `post-merge`, `reference-transaction`, …), no fsmonitor program, and no
/// network: lazy fetch off, every transport protocol refused, ssh, askpass
/// and credential helpers neutralized.
const SAFE_CONFIG: &str = "GIT_NO_LAZY_FETCH=1 GIT_TERMINAL_PROMPT=0 GIT_ASKPASS=false \
SSH_ASKPASS=false GIT_SSH_COMMAND=false git -c core.hooksPath=/dev/null -c core.fsmonitor=false \
-c protocol.allow=never -c core.sshCommand=false -c credential.helper=";

fn line(args: &[&str]) -> String {
    let mut out = String::from(SAFE_CONFIG);
    for arg in args {
        out.push(' ');
        out.push_str(&sh_quote(arg));
    }
    out
}

fn path_arg(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

pub(crate) struct Git<'a> {
    runner: &'a dyn HostCommandRunner,
}

impl<'a> Git<'a> {
    pub(crate) fn new(runner: &'a dyn HostCommandRunner) -> Self {
        Self { runner }
    }

    /// Run `git <args>` in `dir`, whatever it exits with.
    pub(crate) async fn raw(&self, dir: &Path, args: &[&str]) -> Result<HostCommandOutput> {
        self.runner
            .run(HostCommand {
                line: line(args),
                workdir: dir.to_path_buf(),
                timeout: GIT_TIMEOUT,
            })
            .await
    }

    /// Run `git <args>` in `dir` reading its output as it comes: at most
    /// `max` bytes of stdout are kept (then git is killed and `truncated`
    /// set), stderr separately and short. For outputs past [`Self::run`]'s
    /// preview (diffs, logs, long statuses), with the same hardening.
    pub(crate) async fn capture(&self, dir: &Path, args: &[&str], max: usize) -> Result<Captured> {
        self.capture_with_index(dir, None, args, max).await
    }

    /// [`Self::capture`] with `GIT_INDEX_FILE` pointed at `index` (a scratch
    /// index, so the repository's own index is never touched).
    pub(crate) async fn capture_with_index(
        &self,
        dir: &Path,
        index: Option<&Path>,
        args: &[&str],
        max: usize,
    ) -> Result<Captured> {
        let line = match index {
            Some(index) => format!(
                "GIT_INDEX_FILE={} {}",
                sh_quote(&path_arg(index)),
                line(args)
            ),
            None => line(args),
        };
        let mut process = self
            .runner
            .spawn(HostCommand {
                line,
                workdir: dir.to_path_buf(),
                timeout: GIT_TIMEOUT,
            })
            .await?;
        let mut out = Captured::default();
        let mut stderr = Vec::new();
        while let Some(event) = process.next().await {
            match event {
                HostCommandEvent::Stdout(bytes) => {
                    let room = max.saturating_sub(out.stdout.len());
                    if bytes.len() > room {
                        out.stdout.extend_from_slice(&bytes[..room]);
                        out.truncated = true;
                        process.kill();
                    } else {
                        out.stdout.extend_from_slice(&bytes);
                    }
                }
                HostCommandEvent::Stderr(bytes) => {
                    let room = MESSAGE_MAX.saturating_sub(stderr.len());
                    stderr.extend_from_slice(&bytes[..bytes.len().min(room)]);
                }
                HostCommandEvent::Exited { code, timed_out } => {
                    out.exit_code = code;
                    if timed_out && !out.truncated {
                        return Err(OrchestratorError::request(
                            "git_failed",
                            format!("git {} took too long", what(args)),
                        ));
                    }
                }
            }
        }
        out.stderr = String::from_utf8_lossy(&stderr).trim().to_string();
        Ok(out)
    }

    /// stdout of a successful [`Self::capture`]; `git_failed` with git's
    /// message otherwise (a cut output is a success).
    pub(crate) async fn capture_ok(
        &self,
        dir: &Path,
        args: &[&str],
        max: usize,
    ) -> Result<Captured> {
        let out = self.capture(dir, args, max).await?;
        if out.success() || out.truncated {
            return Ok(out);
        }
        Err(OrchestratorError::request(
            "git_failed",
            format!(
                "git {} failed (exit {}): {}",
                what(args),
                out.exit_code
                    .map_or_else(|| "signal".to_string(), |c| c.to_string()),
                out.stderr
            ),
        ))
    }

    /// stdout of a successful `git <args>`; a model-visible `git_failed`
    /// with git's own message otherwise.
    pub(crate) async fn run(&self, dir: &Path, args: &[&str]) -> Result<String> {
        let out = self.raw(dir, args).await?;
        if out.success() {
            Ok(out.output)
        } else {
            Err(failed(args, &out))
        }
    }

    /// Top folder of the repository `dir` is in.
    pub(crate) async fn toplevel(&self, dir: &Path) -> Result<PathBuf> {
        let out = self.raw(dir, &["rev-parse", "--show-toplevel"]).await?;
        if !out.success() {
            return Err(OrchestratorError::request(
                "not_a_git_repository",
                format!(
                    "{} is not inside a git repository, so a worktree cannot be made from it. \
                     Use isolation='shared', or work from a git checkout.",
                    dir.display()
                ),
            ));
        }
        Ok(ironclaw_host_os::file::from_program(last_line(&out.output)))
    }

    pub(crate) async fn head(&self, dir: &Path) -> Result<CommitId> {
        let out = self.raw(dir, &["rev-parse", "--verify", "HEAD"]).await?;
        if !out.success() {
            return Err(OrchestratorError::request(
                "git_failed",
                "the repository has no commits yet; commit once before using a worktree",
            ));
        }
        CommitId::new(last_line(&out.output))
    }

    pub(crate) async fn rev(&self, dir: &Path, rev: &str) -> Result<CommitId> {
        CommitId::new(last_line(
            &self.run(dir, &["rev-parse", "--verify", rev]).await?,
        ))
    }

    /// The commit `name` points at, `None` when there is no such ref.
    async fn ref_commit(&self, dir: &Path, name: &str) -> Result<Option<CommitId>> {
        let rev = format!("{name}^{{commit}}");
        let out = self
            .raw(dir, &["rev-parse", "-q", "--verify", &rev])
            .await?;
        out.success()
            .then(|| CommitId::new(last_line(&out.output)))
            .transpose()
    }

    /// Bring `origin`'s `branch` up to date. Best effort: offline, signed
    /// out, or with a transport program in the repository's own config,
    /// what is here stays as it is.
    async fn fetch_branch(&self, dir: &Path, branch: &str) {
        let origin = self
            .raw(dir, &["config", "--get", "remote.origin.url"])
            .await;
        if !origin.is_ok_and(|out| out.success()) {
            return; // silent-ok: a repository without a remote is an ordinary one
        }
        let programs = ["config", "--local", "--get-regexp", FETCH_PROGRAMS];
        // Exit 1: no such key. Anything else is not known to be safe.
        match self.raw(dir, &programs).await {
            Ok(out) if out.exit_code == 1 => {}
            _ => {
                tracing::debug!("origin not fetched: the repository's config names programs");
                return;
            }
        }
        let refspec = format!("+refs/heads/{branch}:refs/remotes/origin/{branch}");
        let mut command = String::from(FETCH_CONFIG);
        for arg in [
            "fetch",
            "--quiet",
            "--no-tags",
            "--no-recurse-submodules",
            "--no-write-fetch-head",
            "--upload-pack=git-upload-pack",
            "origin",
            &refspec,
        ] {
            command.push(' ');
            command.push_str(&sh_quote(arg));
        }
        let fetched = self
            .runner
            .run(HostCommand {
                line: command,
                workdir: dir.to_path_buf(),
                timeout: FETCH_TIMEOUT,
            })
            .await;
        match fetched {
            Ok(out) if out.success() => {}
            Ok(out) => tracing::debug!(exit = out.exit_code, "origin not fetched"),
            Err(error) => tracing::debug!(%error, "origin not fetched"),
        }
    }

    /// Where a new branch starts: `origin`'s default branch, fetched now,
    /// unless the local one has commits that are not there. `None` when the
    /// repository has no default branch (callers then keep `HEAD`).
    pub(crate) async fn newest_default(&self, dir: &Path) -> Result<Option<CommitId>> {
        let Some((name, _)) = self.default_branch(dir).await? else {
            return Ok(None);
        };
        self.fetch_branch(dir, &name).await;
        let local = self.ref_commit(dir, &format!("refs/heads/{name}")).await?;
        let there = self
            .ref_commit(dir, &format!("refs/remotes/origin/{name}"))
            .await?;
        Ok(match (local, there) {
            (Some(local), Some(there)) => {
                let behind = self
                    .is_ancestor(dir, local.as_str(), there.as_str())
                    .await?;
                Some(if behind { there } else { local })
            }
            (local, there) => local.or(there),
        })
    }

    /// The local branches with commits that neither the default branch here
    /// nor `origin`'s has. `None` without a default branch.
    pub(crate) async fn unmerged_branches(&self, dir: &Path) -> Result<Option<Vec<String>>> {
        let Some((name, _)) = self.default_branch(dir).await? else {
            return Ok(None);
        };
        let mut open: Option<Vec<String>> = None;
        for main in [
            format!("refs/heads/{name}"),
            format!("refs/remotes/origin/{name}"),
        ] {
            if self.ref_commit(dir, &main).await?.is_none() {
                continue;
            }
            let not_in = format!("--no-merged={main}");
            let out = self
                .run(
                    dir,
                    &[
                        "for-each-ref",
                        &not_in,
                        "--format=%(refname:lstrip=2)",
                        "refs/heads/zlo/",
                    ],
                )
                .await?;
            let these: Vec<String> = out.lines().map(|l| l.trim().to_string()).collect();
            open = Some(match open {
                Some(before) => before.into_iter().filter(|b| these.contains(b)).collect(),
                None => these,
            });
        }
        Ok(open)
    }

    /// The repository's default branch and its commit: the branch
    /// `origin/HEAD` names, else `main`, else `master`, as it is here, else
    /// as `origin` had it. `None` when the repository has none of them.
    pub(crate) async fn default_branch(&self, dir: &Path) -> Result<Option<(String, CommitId)>> {
        let origin = self
            .raw(
                dir,
                &["symbolic-ref", "-q", "--short", "refs/remotes/origin/HEAD"],
            )
            .await?;
        let named = origin
            .success()
            .then(|| {
                last_line(&origin.output)
                    .strip_prefix("origin/")
                    .map(str::to_string)
            })
            .flatten();
        let candidates = named
            .into_iter()
            .chain(["main".to_string(), "master".to_string()]);
        for name in candidates {
            for at in ["refs/heads", "refs/remotes/origin"] {
                if let Some(commit) = self.ref_commit(dir, &format!("{at}/{name}")).await? {
                    return Ok(Some((name, commit)));
                }
            }
        }
        Ok(None)
    }

    /// The ref `HEAD` points at (`refs/heads/<name>`), `None` when detached.
    pub(crate) async fn symbolic_head(&self, dir: &Path) -> Result<Option<String>> {
        let out = self.raw(dir, &["symbolic-ref", "-q", "HEAD"]).await?;
        match out.exit_code {
            0 => Ok(Some(last_line(&out.output).to_string())),
            1 => Ok(None),
            _ => Err(failed(&["symbolic-ref"], &out)),
        }
    }

    /// Paths staged in the index of the checkout `dir`.
    pub(crate) async fn staged(&self, dir: &Path) -> Result<Vec<String>> {
        let out = self.run(dir, &["diff", "--cached", "--name-only"]).await?;
        Ok(out.lines().map(str::to_string).collect())
    }

    /// Paths that differ between two commits.
    pub(crate) async fn changed_between(
        &self,
        dir: &Path,
        a: &str,
        b: &str,
    ) -> Result<Vec<String>> {
        let out = self.run(dir, &["diff", "--name-only", a, b]).await?;
        Ok(out.lines().map(str::to_string).collect())
    }

    /// The repository's identity, as opposed to its path: the device and
    /// inode of its common git dir plus its root commits. Another repository
    /// put at the same path has another identity.
    pub(crate) async fn repo_identity(&self, dir: &Path) -> Result<String> {
        let common = self.run(dir, &["rev-parse", "--git-common-dir"]).await?;
        let common = PathBuf::from(last_line(&common));
        let common = if common.is_absolute() {
            common
        } else {
            dir.join(common)
        };
        let meta = tokio::fs::metadata(&common).await.map_err(|e| {
            OrchestratorError::request("git_failed", format!("could not read the git dir: {e}"))
        })?;
        #[cfg(unix)]
        let place = {
            use std::os::unix::fs::MetadataExt;
            format!("{}:{}", meta.dev(), meta.ino())
        };
        #[cfg(not(unix))]
        let place = {
            let _ = &meta;
            ironclaw_host_os::file::real_path_async(&common)
                .await
                .map(|p| p.to_string_lossy().into_owned())
                .map_err(|e| {
                    OrchestratorError::request(
                        "git_failed",
                        format!("could not read the git dir: {e}"),
                    )
                })?
        };
        let roots = self
            .run(dir, &["rev-list", "--max-parents=0", "HEAD"])
            .await?;
        let mut roots: Vec<&str> = roots
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect();
        roots.sort_unstable();
        Ok(format!("{place}:{}", roots.join(",")))
    }

    /// Tracked files with staged or unstaged changes (untracked ignored).
    pub(crate) async fn tracked_changes(&self, dir: &Path) -> Result<Vec<String>> {
        let out = self
            .run(dir, &["status", "--porcelain=v1", "--untracked-files=no"])
            .await?;
        Ok(porcelain_paths(&out))
    }

    /// A merge, cherry-pick, revert, rebase or bisect left in progress in
    /// the checkout `dir`, by name.
    pub(crate) async fn in_progress(&self, dir: &Path) -> Result<Option<&'static str>> {
        for (name, what) in [
            ("MERGE_HEAD", "merge"),
            ("CHERRY_PICK_HEAD", "cherry-pick"),
            ("REVERT_HEAD", "revert"),
            ("sequencer", "cherry-pick/revert sequence"),
            ("rebase-merge", "rebase"),
            ("rebase-apply", "rebase or am"),
            ("BISECT_LOG", "bisect"),
        ] {
            let out = self.run(dir, &["rev-parse", "--git-path", name]).await?;
            let path = PathBuf::from(last_line(&out));
            let path = if path.is_absolute() {
                path
            } else {
                dir.join(path)
            };
            if tokio::fs::try_exists(&path).await.map_err(|e| {
                OrchestratorError::request("git_failed", format!("could not read git state: {e}"))
            })? {
                return Ok(Some(what));
            }
        }
        Ok(None)
    }

    pub(crate) async fn worktree_add(
        &self,
        repo: &Path,
        branch: &WorktreeBranch,
        path: &Path,
        base: &CommitId,
    ) -> Result<()> {
        self.run(
            repo,
            &[
                "worktree",
                "add",
                "-b",
                branch.as_str(),
                &path_arg(path),
                base.as_str(),
            ],
        )
        .await
        .map(drop)
    }

    /// Paths `git status` reports as changed or untracked.
    pub(crate) async fn dirty_files(&self, dir: &Path) -> Result<Vec<String>> {
        let out = self
            .run(dir, &["status", "--porcelain=v1", "--untracked-files=all"])
            .await?;
        Ok(porcelain_paths(&out))
    }

    /// Files git ignores in the checkout `dir` (build output, local env
    /// files): not dirty, yet `git worktree remove` deletes them.
    pub(crate) async fn ignored_files(&self, dir: &Path) -> Result<Vec<String>> {
        let out = self
            .run(
                dir,
                &[
                    "status",
                    "--porcelain=v1",
                    "--ignored=traditional",
                    "--untracked-files=all",
                ],
            )
            .await?;
        Ok(out
            .lines()
            .filter_map(|line| line.strip_prefix("!! "))
            .map(str::to_string)
            .collect())
    }

    /// Commits reachable from `to` but not from `from`.
    pub(crate) async fn count(&self, dir: &Path, from: &str, to: &str) -> Result<u64> {
        let range = format!("{from}..{to}");
        let out = self.run(dir, &["rev-list", "--count", &range]).await?;
        last_line(&out).parse().map_err(|e| {
            OrchestratorError::request(
                "git_failed",
                format!("unexpected rev-list output {out:?}: {e}"),
            )
        })
    }

    pub(crate) async fn is_ancestor(&self, dir: &Path, rev: &str, of: &str) -> Result<bool> {
        let out = self
            .raw(dir, &["merge-base", "--is-ancestor", rev, of])
            .await?;
        match out.exit_code {
            0 => Ok(true),
            1 => Ok(false),
            _ => Err(failed(&["merge-base", "--is-ancestor"], &out)),
        }
    }

    pub(crate) async fn merge_base(&self, dir: &Path, a: &str, b: &str) -> Result<CommitId> {
        CommitId::new(last_line(&self.run(dir, &["merge-base", a, b]).await?))
    }

    /// `-c user.*` for commits when the person has no git identity set.
    async fn identity(&self, dir: &Path) -> Result<Vec<&'static str>> {
        let set = self.raw(dir, &["config", "user.email"]).await?.success();
        Ok(if set {
            Vec::new()
        } else {
            vec!["-c", "user.name=ZLO", "-c", "user.email=zlo@localhost"]
        })
    }

    /// Run a merge-like command with the person's identity (or ZLO's).
    pub(crate) async fn integrate(&self, dir: &Path, args: &[&str]) -> Result<HostCommandOutput> {
        let mut full = self.identity(dir).await?;
        full.extend_from_slice(args);
        self.raw(dir, &full).await
    }

    /// Files left with conflict markers by a merge or cherry-pick.
    pub(crate) async fn conflicts(&self, dir: &Path) -> Result<Vec<String>> {
        let out = self
            .run(dir, &["diff", "--name-only", "--diff-filter=U"])
            .await?;
        Ok(out.lines().map(str::to_string).collect())
    }

    pub(crate) async fn update_ref(&self, dir: &Path, name: &str, to: &CommitId) -> Result<()> {
        self.run(dir, &["update-ref", name, to.as_str()])
            .await
            .map(drop)
    }

    /// Remove a clean worktree (git refuses a dirty one; it is never forced).
    pub(crate) async fn worktree_remove(&self, repo: &Path, path: &Path) -> Result<()> {
        self.run(repo, &["worktree", "remove", &path_arg(path)])
            .await
            .map(drop)
    }

    pub(crate) async fn worktree_prune(&self, repo: &Path) -> Result<()> {
        self.run(repo, &["worktree", "prune"]).await.map(drop)
    }

    /// Delete a branch the caller has checked holds no unique work.
    pub(crate) async fn branch_delete(&self, repo: &Path, branch: &WorktreeBranch) -> Result<()> {
        self.run(repo, &["branch", "-D", branch.as_str()])
            .await
            .map(drop)
    }

    /// Rename a branch; a worktree that has it checked out follows.
    pub(crate) async fn branch_rename(
        &self,
        repo: &Path,
        from: &WorktreeBranch,
        to: &WorktreeBranch,
    ) -> Result<()> {
        self.run(repo, &["branch", "-m", from.as_str(), to.as_str()])
            .await
            .map(drop)
    }

    pub(crate) async fn branch_exists(&self, repo: &Path, branch: &WorktreeBranch) -> Result<bool> {
        let name = format!("refs/heads/{branch}");
        Ok(self
            .raw(repo, &["show-ref", "--verify", "--quiet", &name])
            .await?
            .success())
    }
}

/// The last non-empty line: git's answer, after any warning it printed
/// (stderr is folded into the output).
fn last_line(out: &str) -> &str {
    out.lines()
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("")
}

fn porcelain_paths(out: &str) -> Vec<String> {
    out.lines()
        .filter(|l| l.len() > 3)
        .map(|l| l.get(3..).unwrap_or(l).to_string())
        .collect()
}

/// What [`Git::capture`] read.
#[derive(Debug, Default)]
pub(crate) struct Captured {
    /// `None` when a signal ended git (a kill after `truncated`).
    pub(crate) exit_code: Option<i32>,
    pub(crate) stdout: Vec<u8>,
    pub(crate) stderr: String,
    /// stdout went past the asked maximum and was cut.
    pub(crate) truncated: bool,
}

impl Captured {
    pub(crate) fn success(&self) -> bool {
        self.exit_code == Some(0)
    }

    /// stdout as text (lossy).
    pub(crate) fn text(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }
}

/// The subcommand in `args` (the first word that is not an option).
fn what<'a>(args: &[&'a str]) -> &'a str {
    args.iter()
        .find(|a| !a.starts_with('-') && !a.contains('='))
        .copied()
        .unwrap_or("git")
}

fn failed(args: &[&str], out: &HostCommandOutput) -> OrchestratorError {
    let what = what(args);
    let text = out.output.trim();
    let text = if text.len() > MESSAGE_MAX {
        super::tail(text, MESSAGE_MAX)
    } else {
        text.to_string()
    };
    OrchestratorError::request(
        "git_failed",
        format!("git {what} failed (exit {}): {text}", out.exit_code),
    )
}

#[cfg(test)]
mod tests {
    use super::sh_quote;

    #[test]
    fn quotes_only_what_needs_it() {
        assert_eq!(sh_quote("zlo/fix-1"), "zlo/fix-1");
        assert_eq!(sh_quote("a b"), "'a b'");
        assert_eq!(sh_quote("it's"), r"'it'\''s'");
        assert_eq!(sh_quote(""), "''");
    }
}
