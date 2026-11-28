//! The git half of a source update: which branch to follow, fetch it, see
//! how far behind the running build is, and fast-forward — never merge,
//! rebase or reset. A dirty or diverged checkout is refused with a message
//! the operator can act on.
//!
//! Every argument is either a fixed literal or a value validated by
//! [`ironclaw_config::is_safe_branch_name`] (branch and remote names) or a
//! full hex commit, so nothing here is an option or a revision expression
//! someone else chose. `GIT_TERMINAL_PROMPT=0` and a batch-mode SSH keep a
//! fetch from waiting on a prompt nobody sees.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use ironclaw_config::is_safe_branch_name;
use ironclaw_product_contracts::self_update::{MAX_UPDATE_SUBJECTS, bound_subject};

const FETCH_TIMEOUT: Duration = Duration::from_secs(120);
/// A background check's fetch: short, because it runs while a start or
/// enable waits behind it and a client gives those 20 seconds.
pub(crate) const BACKGROUND_FETCH_TIMEOUT: Duration = Duration::from_secs(10);
const LOCAL_TIMEOUT: Duration = Duration::from_secs(30);
/// Writing a whole tree (the first worktree of a big repository).
const CHECKOUT_TIMEOUT: Duration = Duration::from_secs(300);
/// Most bytes kept of one git command's output.
const MAX_OUTPUT_BYTES: usize = 256 * 1024;

/// Why the checkout cannot be checked or updated. `Display` is the
/// operator-facing message (the WebUI and ZLO show it as is).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum GitRefusal {
    #[error("The update checkout {0} does not exist. Fix `[update] repo` in config.toml.")]
    RepoMissing(PathBuf),
    #[error("{0} is not a git checkout. Fix `[update] repo` in config.toml.")]
    NotARepo(PathBuf),
    #[error(
        "The checkout is not on a branch (detached HEAD). Check out a branch, or set `[update] branch`."
    )]
    DetachedHead,
    #[error(
        "The checkout is on `{checked_out}`, but `[update] branch` is `{configured}`. Check out `{configured}` there, or change the setting."
    )]
    BranchMismatch {
        checked_out: String,
        configured: String,
    },
    #[error(
        "Branch `{0}` has no remote to update from (add one with `git remote add origin <url>`, or set the branch's with `git branch -u`)."
    )]
    NoUpstream(String),
    #[error("The checkout has local changes ({0}). Commit or stash them, then update again.")]
    Dirty(String),
    #[error(
        "The checkout has {ahead} commit(s) that are not on `{upstream}`. Only fast-forward updates run: push or reset them first."
    )]
    Diverged { ahead: u32, upstream: String },
    #[error("Could not fetch `{upstream}`: {reason}")]
    FetchFailed { upstream: String, reason: String },
    #[error("{0} is not the checkout this ZLO was built from ({1}).")]
    NotTheBuildCheckout(PathBuf, &'static str),
    #[error("git {command} failed: {reason}")]
    GitFailed { command: String, reason: String },
}

/// The branch an update follows and where its upstream lives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Tracking {
    pub branch: String,
    pub remote: String,
}

impl Tracking {
    /// `refs/remotes/<remote>/<branch>`, the ref a fetch updates.
    pub(crate) fn upstream_ref(&self) -> String {
        format!("refs/remotes/{}/{}", self.remote, self.branch)
    }

    /// `<remote>/<branch>`, for messages.
    pub(crate) fn upstream_name(&self) -> String {
        format!("{}/{}", self.remote, self.branch)
    }
}

/// What an installation is built from, for telling whether new commits
/// change it at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Scope {
    /// ZLO.app: the desktop app and the backend inside it.
    App,
    /// A plain `zlo` binary: the backend alone.
    Backend,
}

/// Whether any of `paths` (repository-relative) is part of what `scope`
/// builds. Documentation, agent guidance, CI files and the test trees never
/// are; the desktop app's sources are not part of a plain backend. Anything
/// not named here counts, so an unknown path means "rebuild".
pub(crate) fn rebuild_needed(scope: Scope, paths: &[String]) -> bool {
    const NEVER_BUILT: [&str; 6] = [
        "docs/",
        "openwiki/",
        ".github/",
        ".claude/",
        "tests/",
        "archive/",
    ];
    const GUIDANCE: [&str; 4] = ["README.md", "AGENTS.md", "CLAUDE.md", "CONTRACT.md"];
    paths.iter().any(|path| {
        let name = path.rsplit('/').next().unwrap_or(path);
        if NEVER_BUILT.iter().any(|dir| path.starts_with(dir)) || GUIDANCE.contains(&name) {
            return false;
        }
        match scope {
            Scope::App => !path.starts_with("tools/ironclaw_rune/docs/"),
            Scope::Backend => !path.starts_with("tools/"),
        }
    })
}

/// What a check found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CheckOutcome {
    pub tracking: Tracking,
    /// The checkout's HEAD.
    pub head: String,
    /// The upstream tip after the fetch.
    pub upstream: String,
    /// Commits from the running build (or HEAD, when the build is unknown
    /// to this checkout) to the upstream tip.
    pub behind: u32,
    /// Their subjects, newest first, bounded.
    pub subjects: Vec<String>,
    /// New upstream commits that change nothing this installation is built
    /// from (then `behind` is 0: there is nothing to update here).
    pub not_for_this_install: u32,
}

/// Proof the updater made a build tree: a random token written both
/// beside the tree (`<tree>.owner`) and in the tree's own administrative
/// folder in the repository (`.git/worktrees/<name>/`). Git deletes that
/// folder when the worktree is removed, so a worktree made later at the
/// same path (even with the same `.git` link) never carries the token.
fn made_record(dir: &Path) -> PathBuf {
    dir.with_extension("owner")
}

const OWNER_TOKEN: &str = "zlo-build-owner";

/// The tree's administrative folder, from its `.git` link.
fn admin_dir(dir: &Path) -> Option<PathBuf> {
    let link = std::fs::read_to_string(dir.join(".git")).ok()?;
    let target = link.trim().strip_prefix("gitdir:")?.trim();
    Some(dir.join(target)).filter(|admin| admin.is_dir())
}

/// The updater made the tree at `dir`, and it is still that tree.
fn made_here(dir: &Path) -> bool {
    let Some(admin) = admin_dir(dir) else {
        return false;
    };
    match (
        std::fs::read_to_string(made_record(dir)),
        std::fs::read_to_string(admin.join(OWNER_TOKEN)),
    ) {
        (Ok(recorded), Ok(token)) => !recorded.is_empty() && recorded == token,
        _ => false,
    }
}

fn record_made(dir: &Path) -> Result<(), GitRefusal> {
    let fail = |reason: String| GitRefusal::GitFailed {
        command: "worktree".into(),
        reason,
    };
    let admin =
        admin_dir(dir).ok_or_else(|| fail(format!("{} has no worktree folder", dir.display())))?;
    let token = uuid::Uuid::new_v4().to_string();
    std::fs::write(admin.join(OWNER_TOKEN), &token)
        .and_then(|()| std::fs::write(made_record(dir), &token))
        .map_err(|e| fail(format!("record {}: {e}", dir.display())))
}

fn forget_made(dir: &Path) -> Result<(), GitRefusal> {
    match std::fs::remove_file(made_record(dir)) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(GitRefusal::GitFailed {
            command: "worktree".into(),
            reason: format!("forget {}: {e}", dir.display()),
        }),
    }
}

/// How many paths a build tree may take (`build`, `build-2`, …) when the
/// ones before hold something the updater cannot prove it made.
const BUILD_TREE_SLOTS: u32 = 8;

/// What is at the build tree's path.
enum BuildTree {
    /// Nothing (or an empty folder): made there.
    Missing,
    /// A worktree of this checkout: reused.
    Ours,
    /// A worktree of another clone (the checkout moved or was cloned
    /// again): made again.
    OtherClone,
    /// Anything else (a link, a file, someone's folder): never touched.
    Foreign,
}

/// The build output a build tree keeps between builds (so builds stay
/// incremental); every other untracked or ignored file is removed first.
/// Written only by the builds themselves.
const BUILD_OUTPUT: [&str; 3] = ["/target/", "/tools/ironclaw_rune/target/", "node_modules/"];

/// One checkout, driven through the `git` on `PATH`.
pub(crate) struct Checkout {
    repo: PathBuf,
    fetch_timeout: Duration,
}

impl Checkout {
    /// Fails when `repo` is missing or not a git work tree.
    pub(crate) fn open(repo: &Path) -> Result<Self, GitRefusal> {
        if !repo.is_dir() {
            return Err(GitRefusal::RepoMissing(repo.to_path_buf()));
        }
        let checkout = Self {
            repo: repo.to_path_buf(),
            fetch_timeout: FETCH_TIMEOUT,
        };
        match checkout.git(&["rev-parse", "--is-inside-work-tree"], LOCAL_TIMEOUT) {
            Ok(out) if out.trim() == "true" => Ok(checkout),
            _ => Err(GitRefusal::NotARepo(repo.to_path_buf())),
        }
    }

    /// The same checkout, fetching within `timeout`.
    pub(crate) fn fetching_within(mut self, timeout: Duration) -> Self {
        self.fetch_timeout = timeout;
        self
    }

    /// Open the checkout a binary says it was built from, for turning
    /// self-update on without being told where the source is. A path alone
    /// proves nothing (the folder may have been replaced since the build),
    /// so it must still be a real folder (not a link to somewhere else),
    /// belong to the user running this, hold the very commit the binary was
    /// built from, and sit on a branch with a remote.
    pub(crate) fn open_build_checkout(
        dir: &Path,
        build_commit: Option<&str>,
    ) -> Result<(Self, Tracking), GitRefusal> {
        let not_it = |why| GitRefusal::NotTheBuildCheckout(dir.to_path_buf(), why);
        let meta = std::fs::symlink_metadata(dir)
            .map_err(|_| GitRefusal::RepoMissing(dir.to_path_buf()))?;
        if !meta.is_dir() {
            return Err(not_it("it is a link or a file now"));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            // SAFETY: `geteuid` takes no arguments and cannot fail.
            if meta.uid() != unsafe { libc::geteuid() } {
                return Err(not_it("it belongs to another user"));
            }
        }
        let checkout = Self::open(dir)?;
        let commit = build_commit.ok_or_else(|| not_it("this build does not know its commit"))?;
        if !checkout.knows(commit) {
            return Err(not_it("it does not hold the commit this build came from"));
        }
        let tracking = checkout.tracking(None)?;
        Ok((checkout, tracking))
    }

    /// The branch to follow: the configured one, which must be the one
    /// checked out, else the checked-out branch. Its remote comes from
    /// `branch.<name>.remote`, default `origin`.
    pub(crate) fn tracking(&self, configured: Option<&str>) -> Result<Tracking, GitRefusal> {
        // The full ref, not `--short`: with a tag of the same name `--short`
        // says `heads/<name>`, which would never match the configured branch.
        let checked_out = self
            .git(&["symbolic-ref", "--quiet", "HEAD"], LOCAL_TIMEOUT)
            .ok()
            .and_then(|full| branch_of_symbolic_ref(full.trim()).map(str::to_string))
            .ok_or(GitRefusal::DetachedHead)?;
        if !is_safe_branch_name(&checked_out) {
            return Err(GitRefusal::NoUpstream(checked_out));
        }
        if let Some(configured) = configured
            && configured != checked_out
        {
            return Err(GitRefusal::BranchMismatch {
                checked_out,
                configured: configured.to_string(),
            });
        }
        let key = format!("branch.{checked_out}.remote");
        let remote = self
            .git(&["config", "--get", &key], LOCAL_TIMEOUT)
            .map(|s| s.trim().to_string())
            .unwrap_or_else(|_| "origin".to_string()); // silent-ok: an unset branch remote means git's own default, `origin`.
        if !is_safe_branch_name(&remote) {
            return Err(GitRefusal::NoUpstream(checked_out));
        }
        // A checkout with nowhere to fetch from can never update.
        if self
            .git(&["remote", "get-url", &remote], LOCAL_TIMEOUT)
            .is_err()
        {
            return Err(GitRefusal::NoUpstream(checked_out));
        }
        Ok(Tracking {
            branch: checked_out,
            remote,
        })
    }

    /// Fetch the branch into its remote-tracking ref (and nothing else).
    pub(crate) fn fetch(&self, tracking: &Tracking) -> Result<String, GitRefusal> {
        let refspec = format!(
            "+refs/heads/{}:{}",
            tracking.branch,
            tracking.upstream_ref()
        );
        self.git(
            &["fetch", "--quiet", "--no-tags", &tracking.remote, &refspec],
            self.fetch_timeout,
        )
        .map_err(|e| GitRefusal::FetchFailed {
            upstream: tracking.upstream_name(),
            reason: e.reason(),
        })?;
        self.rev(&tracking.upstream_ref())
    }

    pub(crate) fn head(&self) -> Result<String, GitRefusal> {
        self.rev("HEAD")
    }

    fn rev(&self, name: &str) -> Result<String, GitRefusal> {
        let spec = format!("{name}^{{commit}}");
        self.git(&["rev-parse", "--verify", "--quiet", &spec], LOCAL_TIMEOUT)
            .map(|s| s.trim().to_string())
            .map_err(|e| e.refusal("rev-parse"))
    }

    /// Whether `commit` (a full hex hash) is known to this checkout.
    fn knows(&self, commit: &str) -> bool {
        is_full_hash(commit)
            && self
                .git(
                    &["cat-file", "-e", &format!("{commit}^{{commit}}")],
                    LOCAL_TIMEOUT,
                )
                .is_ok()
    }

    /// Tracked files with local changes, `None` when clean. Untracked files
    /// do not count: a fast-forward refuses by itself to overwrite one.
    pub(crate) fn dirty(&self) -> Result<Option<String>, GitRefusal> {
        let out = self
            .git(
                &["status", "--porcelain", "--untracked-files=no"],
                LOCAL_TIMEOUT,
            )
            .map_err(|e| e.refusal("status"))?;
        let files: Vec<&str> = out
            .lines()
            .filter_map(|l| l.get(3..))
            .filter(|f| !f.is_empty())
            .collect();
        if files.is_empty() {
            return Ok(None);
        }
        let mut sample = files.iter().take(3).copied().collect::<Vec<_>>().join(", ");
        if files.len() > 3 {
            sample.push_str(&format!(" and {} more", files.len() - 3));
        }
        Ok(Some(sample))
    }

    fn count(&self, range: &str) -> Result<u32, GitRefusal> {
        let out = self
            .git(&["rev-list", "--count", range], LOCAL_TIMEOUT)
            .map_err(|e| e.refusal("rev-list"))?;
        out.trim().parse().map_err(|_| GitRefusal::GitFailed {
            command: "rev-list".into(),
            reason: format!("unexpected count {:?}", out.trim()),
        })
    }

    fn subjects(&self, range: &str) -> Result<Vec<String>, GitRefusal> {
        let limit = format!("--max-count={MAX_UPDATE_SUBJECTS}");
        let out = self
            .git(&["log", &limit, "--format=%s", range], LOCAL_TIMEOUT)
            .map_err(|e| e.refusal("log"))?;
        Ok(out.lines().map(bound_subject).collect())
    }

    /// The paths that differ between two commits, or `None` when that cannot
    /// be told for sure (a commit this checkout does not have, or a list too
    /// long to read whole).
    fn changed_paths(&self, base: &str, head: &str) -> Result<Option<Vec<String>>, GitRefusal> {
        if !self.knows(base) || !self.knows(head) {
            return Ok(None);
        }
        let out = self
            .git(
                &["diff", "--name-only", "--no-renames", "-z", base, head],
                LOCAL_TIMEOUT,
            )
            .map_err(|e| e.refusal("diff"))?;
        if out.len() >= MAX_OUTPUT_BYTES {
            return Ok(None);
        }
        Ok(Some(
            out.split('\0')
                .filter(|path| !path.is_empty())
                .map(str::to_string)
                .collect(),
        ))
    }

    /// Whether going from `base` to `head` changes what `scope` builds.
    /// Unknown means yes.
    pub(crate) fn changes_install(
        &self,
        scope: Scope,
        base: &str,
        head: &str,
    ) -> Result<bool, GitRefusal> {
        Ok(match self.changed_paths(base, head)? {
            Some(paths) => rebuild_needed(scope, &paths),
            None => true,
        })
    }

    /// Fetch and compare. `running` is the commit the running build came
    /// from, when known; else the checkout's HEAD is the base. New commits
    /// that change nothing `scope` builds are not an update for it.
    pub(crate) fn check(
        &self,
        configured: Option<&str>,
        running: Option<&str>,
        scope: Scope,
    ) -> Result<CheckOutcome, GitRefusal> {
        let tracking = self.tracking(configured)?;
        let upstream = self.fetch(&tracking)?;
        let head = self.head()?;
        let base = match running {
            Some(commit) if self.knows(commit) => commit.to_string(),
            _ => head.clone(),
        };
        let range = format!("{base}..{upstream}");
        let behind = self.count(&range)?;
        if behind > 0 && !self.changes_install(scope, &base, &upstream)? {
            return Ok(CheckOutcome {
                behind: 0,
                subjects: Vec::new(),
                not_for_this_install: behind,
                tracking,
                head,
                upstream,
            });
        }
        Ok(CheckOutcome {
            behind,
            subjects: self.subjects(&range)?,
            not_for_this_install: 0,
            tracking,
            head,
            upstream,
        })
    }

    /// Fast-forward the checkout to the fetched upstream. Refuses a dirty
    /// checkout and one with commits the upstream lacks. Returns the new
    /// HEAD.
    pub(crate) fn fast_forward(&self, tracking: &Tracking) -> Result<String, GitRefusal> {
        if let Some(files) = self.dirty()? {
            return Err(GitRefusal::Dirty(files));
        }
        let upstream = tracking.upstream_ref();
        let ahead = self.count(&format!("{upstream}..HEAD"))?;
        if ahead > 0 {
            return Err(GitRefusal::Diverged {
                ahead,
                upstream: tracking.upstream_name(),
            });
        }
        // `status` lists no ignored files, so a file of yours that upstream
        // starts tracking would be overwritten silently: git refuses instead.
        self.git(
            &[
                "merge",
                "--ff-only",
                "--no-overwrite-ignore",
                "--quiet",
                &upstream,
            ],
            LOCAL_TIMEOUT,
        )
        .map_err(|e| e.refusal("merge --ff-only"))?;
        self.head()
    }

    /// The worktree update jobs build in: `dir`, a worktree of this
    /// checkout detached at `commit`, its tracked files exactly that commit
    /// (ignored build output kept, so later builds are incremental). Edits in
    /// this checkout, during a build or after, never reach it. Created on
    /// first use; a missing or broken one is made again.
    pub(crate) fn build_tree(&self, base: &Path, commit: &str) -> Result<Checkout, GitRefusal> {
        if !is_full_hash(commit) {
            return Err(GitRefusal::GitFailed {
                command: "worktree".into(),
                reason: format!("{commit} is not a full commit hash"),
            });
        }
        // Something there the updater cannot prove it made is left alone,
        // and the build moves to the next path instead of stopping for good
        // (a tree from an earlier updater, one cut short before its record
        // was written, or anyone's folder).
        for slot in 1..=BUILD_TREE_SLOTS {
            let dir = match slot {
                1 => base.to_path_buf(),
                n => {
                    let mut name = base.as_os_str().to_owned();
                    name.push(format!("-{n}"));
                    PathBuf::from(name)
                }
            };
            if let Some(tree) = self.build_tree_at(&dir, commit)? {
                return Ok(tree);
            }
        }
        Err(GitRefusal::GitFailed {
            command: "worktree".into(),
            reason: format!(
                "every build tree path next to {} holds something ZLO did not make; move those away and update again",
                base.display()
            ),
        })
    }

    /// The build tree at `dir`, or `None` when something there is not the
    /// updater's to touch.
    fn build_tree_at(&self, dir: &Path, commit: &str) -> Result<Option<Checkout>, GitRefusal> {
        let tree = match self.tree_at(dir)? {
            BuildTree::Ours => match self.set_build_tree(dir, commit) {
                Ok(tree) => tree,
                // Broken in some other way: made again, once.
                Err(_) => {
                    self.new_build_tree(dir, commit)?;
                    self.set_build_tree(dir, commit)?
                }
            },
            BuildTree::Missing | BuildTree::OtherClone => {
                self.new_build_tree(dir, commit)?;
                self.set_build_tree(dir, commit)?
            }
            // Nothing there is touched: it may be someone's work.
            BuildTree::Foreign => return Ok(None),
        };
        Ok(Some(tree))
    }

    /// What is at `dir`, judged without following links: only a real
    /// folder that is itself a git worktree's top (or nothing, or an empty
    /// folder) is ever reset, cleaned or removed.
    fn tree_at(&self, dir: &Path) -> Result<BuildTree, GitRefusal> {
        let meta = match std::fs::symlink_metadata(dir) {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(BuildTree::Missing),
            Err(e) => {
                return Err(GitRefusal::GitFailed {
                    command: "worktree".into(),
                    reason: format!("read {}: {e}", dir.display()),
                });
            }
        };
        if !meta.is_dir() {
            return Ok(BuildTree::Foreign);
        }
        let empty = std::fs::read_dir(dir).is_ok_and(|mut entries| entries.next().is_none());
        if empty {
            return Ok(BuildTree::Missing);
        }
        // A linked worktree's `.git` is a plain file, never a link.
        let git_file = std::fs::symlink_metadata(dir.join(".git")).is_ok_and(|m| m.is_file());
        let Some(tree) = git_file.then(|| Checkout::open(dir).ok()).flatten() else {
            return Ok(BuildTree::Foreign);
        };
        let top = tree.toplevel().ok();
        let here = std::fs::canonicalize(dir).ok();
        if top.is_none() || top != here {
            return Ok(BuildTree::Foreign);
        }
        // A worktree someone made there by hand looks the same: only one
        // the updater recorded when it made it is ever reset or removed.
        if !made_here(dir) {
            return Ok(BuildTree::Foreign);
        }
        Ok(match (tree.common_dir(), self.common_dir()) {
            (Ok(theirs), Ok(mine)) if theirs == mine => BuildTree::Ours,
            _ => BuildTree::OtherClone,
        })
    }

    fn new_build_tree(&self, dir: &Path, commit: &str) -> Result<(), GitRefusal> {
        // Only what `tree_at` allows: nothing, an empty folder, or a
        // worktree top of this repository or another clone.
        if matches!(self.tree_at(dir)?, BuildTree::Foreign) {
            return Err(GitRefusal::GitFailed {
                command: "worktree".into(),
                reason: format!("{} is not a build tree ZLO made", dir.display()),
            });
        }
        if dir.exists() {
            std::fs::remove_dir_all(dir).map_err(|e| GitRefusal::GitFailed {
                command: "worktree".into(),
                reason: format!("remove {}: {e}", dir.display()),
            })?;
        }
        forget_made(dir)?;
        // Forget a registration whose folder is gone.
        self.git(&["worktree", "prune"], LOCAL_TIMEOUT)
            .map_err(|e| e.refusal("worktree prune"))?;
        let path = dir.to_string_lossy();
        self.git(
            &["worktree", "add", "--detach", "--force", &path, commit],
            CHECKOUT_TIMEOUT,
        )
        .map_err(|e| e.refusal("worktree add"))?;
        record_made(dir)
    }

    /// The top folder of this work tree, resolved.
    fn toplevel(&self) -> Result<PathBuf, GitRefusal> {
        let out = self
            .git(&["rev-parse", "--show-toplevel"], LOCAL_TIMEOUT)
            .map_err(|e| e.refusal("rev-parse"))?;
        std::fs::canonicalize(out.trim()).map_err(|e| GitRefusal::GitFailed {
            command: "rev-parse".into(),
            reason: format!("resolve {}: {e}", out.trim()),
        })
    }

    fn set_build_tree(&self, dir: &Path, commit: &str) -> Result<Checkout, GitRefusal> {
        let tree = Checkout::open(dir)?;
        tree.git(
            &["checkout", "--detach", "--force", commit],
            CHECKOUT_TIMEOUT,
        )
        .map_err(|e| e.refusal("checkout"))?;
        // Ignored files go too (a local `.cargo/config` would steer the
        // build), all but the build output this tree itself keeps.
        let mut clean = vec!["clean", "-ffdxq"];
        for keep in BUILD_OUTPUT {
            clean.extend(["-e", keep]);
        }
        tree.git(&clean, CHECKOUT_TIMEOUT)
            .map_err(|e| e.refusal("clean"))?;
        tree.at_clean(commit)?;
        Ok(tree)
    }

    /// The repository's shared `.git` (the same for every worktree of it),
    /// resolved.
    fn common_dir(&self) -> Result<PathBuf, GitRefusal> {
        let out = self
            .git(&["rev-parse", "--git-common-dir"], LOCAL_TIMEOUT)
            .map_err(|e| e.refusal("rev-parse"))?;
        let dir = self.repo.join(out.trim());
        std::fs::canonicalize(&dir).map_err(|e| GitRefusal::GitFailed {
            command: "rev-parse".into(),
            reason: format!("resolve {}: {e}", dir.display()),
        })
    }

    /// Refuse unless this tree is at `commit` with no tracked file changed.
    pub(crate) fn at_clean(&self, commit: &str) -> Result<(), GitRefusal> {
        let head = self.head()?;
        let dirty = self.dirty()?;
        if head == commit && dirty.is_none() {
            return Ok(());
        }
        Err(GitRefusal::GitFailed {
            command: "build tree".into(),
            reason: match dirty {
                Some(files) => format!("{} has changes: {files}", self.repo.display()),
                None => format!("{} moved to {head}", self.repo.display()),
            },
        })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.repo
    }

    fn git(&self, args: &[&str], timeout: Duration) -> Result<String, GitRun> {
        let mut command = Command::new("git");
        command
            .arg("-C")
            .arg(&self.repo)
            // Unattended: the checkout's own hooks and fsmonitor never run
            // from here, and nothing may pop up a password prompt (an empty
            // GIT_ASKPASS ends git's askpass lookup). Credential helpers
            // stay: a private source needs them to fetch.
            .args([
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "core.fsmonitor=false",
            ])
            .args(args)
            .env("GIT_ASKPASS", "")
            .env("SSH_ASKPASS", "")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if std::env::var_os("GIT_SSH_COMMAND").is_none() {
            command.env("GIT_SSH_COMMAND", "ssh -o BatchMode=yes");
        }
        run_bounded(command, timeout)
    }
}

/// A full lowercase 40- or 64-character hex hash.
pub(crate) fn is_full_hash(s: &str) -> bool {
    matches!(s.len(), 40 | 64) && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// One failed git run.
#[derive(Debug)]
struct GitRun {
    stderr: String,
}

impl GitRun {
    fn reason(&self) -> String {
        let line = self
            .stderr
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .unwrap_or("no output");
        bound_subject(line)
    }

    fn refusal(&self, command: &str) -> GitRefusal {
        GitRefusal::GitFailed {
            command: command.to_string(),
            reason: self.reason(),
        }
    }
}

/// How long output readers may take to finish once git has exited or been
/// killed; a helper git started could still hold the pipes open.
const DRAIN_GRACE: Duration = Duration::from_secs(2);

/// Run `command` to completion within `timeout`. Git runs in its own process
/// group, and the whole group is killed on timeout, so a helper it started
/// (ssh, a remote helper) cannot outlive it. Output is read on threads so a
/// full pipe cannot stall the child, and reading stops after
/// [`DRAIN_GRACE`] even if a pipe is never closed.
fn run_bounded(mut command: Command, timeout: Duration) -> Result<String, GitRun> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let mut child = command.spawn().map_err(|e| GitRun {
        stderr: format!("could not run git: {e}"),
    })?;
    let stdout = child.stdout.take().map(drain);
    let stderr = child.stderr.take().map(drain);
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) if Instant::now() >= deadline => {
                kill_group(&mut child);
                break Err(format!("timed out after {}s", timeout.as_secs()));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => {
                kill_group(&mut child);
                break Err(format!("wait failed: {e}"));
            }
        }
    };
    let drain_deadline = Instant::now() + DRAIN_GRACE;
    let out = stdout
        .map(|r| collect(r, drain_deadline))
        .unwrap_or_default();
    let err = stderr
        .map(|r| collect(r, drain_deadline))
        .unwrap_or_default();
    match status {
        Ok(status) if status.success() => Ok(out),
        Ok(_) => Err(GitRun { stderr: err }),
        Err(reason) => Err(GitRun { stderr: reason }),
    }
}

/// Kill git's whole process group, then reap git itself.
fn kill_group(child: &mut std::process::Child) {
    #[cfg(unix)]
    {
        if let Ok(pgid) = libc::pid_t::try_from(child.id()) {
            // SAFETY: `kill` takes plain integers; a negative pid names the
            // process group git leads (`process_group(0)` above).
            unsafe {
                libc::kill(-pgid, libc::SIGKILL);
            }
        }
    }
    if let Err(error) = child.kill() {
        tracing::debug!(%error, "update: killing the timed-out git failed");
    }
    if let Err(error) = child.wait() {
        tracing::debug!(%error, "update: reaping the timed-out git failed");
    }
}

fn drain<R: Read + Send + 'static>(mut pipe: R) -> std::sync::mpsc::Receiver<String> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 8192];
        loop {
            match pipe.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let room = MAX_OUTPUT_BYTES.saturating_sub(buf.len());
                    buf.extend_from_slice(&chunk[..n.min(room)]);
                }
            }
        }
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the receiver gave up after the drain grace; the output is no longer wanted."
        )]
        let _ = tx.send(String::from_utf8_lossy(&buf).into_owned());
    });
    rx
}

/// The reader's output, or nothing once `deadline` passes.
fn collect(reader: std::sync::mpsc::Receiver<String>, deadline: Instant) -> String {
    let wait = deadline.saturating_duration_since(Instant::now());
    reader.recv_timeout(wait).unwrap_or_default() // silent-ok: a pipe still held open after the grace yields no output; the exit status still decides
}

/// The branch a full symbolic ref (`refs/heads/<name>`) names; `None` for
/// anything else.
fn branch_of_symbolic_ref(full: &str) -> Option<&str> {
    full.strip_prefix("refs/heads/").filter(|b| !b.is_empty())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Run git in `dir` for test setup, failing the test on error.
    pub(crate) fn sh(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .expect("git runs");
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    pub(crate) fn commit(dir: &Path, file: &str, text: &str, subject: &str) -> String {
        std::fs::write(dir.join(file), text).expect("write");
        sh(dir, &["add", file]);
        sh(dir, &["commit", "-q", "-m", subject]);
        sh(dir, &["rev-parse", "HEAD"])
    }

    /// A bare `origin`, a checkout of it on `main` with one commit, and a
    /// second clone ("upstream work") to push new commits from. No network.
    pub(crate) struct Repos {
        pub _root: tempfile::TempDir,
        pub checkout: PathBuf,
        pub other: PathBuf,
    }

    pub(crate) fn repos() -> Repos {
        let root = tempfile::tempdir().expect("tempdir");
        let origin = root.path().join("origin.git");
        let seed = root.path().join("seed");
        std::fs::create_dir_all(&seed).expect("seed dir");
        sh(
            root.path(),
            &["init", "-q", "--bare", "-b", "main", "origin.git"],
        );
        sh(&seed, &["init", "-q", "-b", "main"]);
        commit(&seed, "README", "one\n", "First");
        let origin_str = origin.to_str().expect("utf8 path");
        sh(&seed, &["remote", "add", "origin", origin_str]);
        sh(&seed, &["push", "-q", "origin", "main"]);
        let checkout = root.path().join("checkout");
        let other = root.path().join("other");
        for dir in [&checkout, &other] {
            sh(
                root.path(),
                &["clone", "-q", origin_str, dir.to_str().expect("utf8")],
            );
        }
        Repos {
            _root: root,
            checkout,
            other,
        }
    }

    #[test]
    fn a_build_tree_left_by_another_clone_is_made_again_from_this_one() {
        let r = repos();
        // An old clone (the checkout before it was cloned again) left the
        // build tree; it never sees what the new checkout fetches.
        let old = r._root.path().join("old-clone");
        let origin = r._root.path().join("origin.git");
        sh(
            r._root.path(),
            &[
                "clone",
                "-q",
                origin.to_str().expect("utf8"),
                old.to_str().expect("utf8"),
            ],
        );
        let tree = r._root.path().join("build");
        let head = sh(&old, &["rev-parse", "HEAD"]);
        Checkout::open(&old)
            .expect("old")
            .build_tree(&tree, &head)
            .expect("old tree");
        let tip = push_upstream(&r, &["New"]);
        let checkout = Checkout::open(&r.checkout).expect("checkout");
        let tracking = checkout.tracking(None).expect("tracking");
        checkout.fetch(&tracking).expect("fetch");
        let built = checkout.build_tree(&tree, &tip).expect("made again");
        assert_eq!(built.head().expect("head"), tip);
        assert_eq!(
            built.common_dir().expect("common"),
            checkout.common_dir().expect("common"),
            "a tree of this checkout now"
        );
    }

    #[test]
    fn the_build_tree_never_touches_what_it_did_not_make() {
        let r = repos();
        let checkout = Checkout::open(&r.checkout).expect("checkout");
        let head = sh(&r.checkout, &["rev-parse", "HEAD"]);
        let tree = r._root.path().join("build");
        let next = r._root.path().join("build-2");
        // Whatever stands at the path, the build moves on and leaves it be.
        let builds_elsewhere = |what: &str| {
            let built = checkout.build_tree(&tree, &head).expect(what);
            assert_eq!(
                built.path(),
                next.as_path(),
                "{what}: the next path, not this one"
            );
        };

        // A link to someone's worktree of the same repository.
        let mine = r._root.path().join("my-work");
        sh(
            &r.checkout,
            &[
                "worktree",
                "add",
                "-q",
                mine.to_str().expect("utf8"),
                "HEAD",
            ],
        );
        std::fs::write(mine.join("README"), "my edit\n").expect("edit");
        std::fs::write(mine.join("notes.txt"), "mine\n").expect("notes");
        std::os::unix::fs::symlink(&mine, &tree).expect("link");
        builds_elsewhere("a link");
        assert_eq!(
            std::fs::read_to_string(mine.join("README")).expect("read"),
            "my edit\n"
        );
        assert!(mine.join("notes.txt").exists());
        std::fs::remove_file(&tree).expect("unlink");

        // A folder with other things in it.
        std::fs::create_dir_all(&tree).expect("dir");
        std::fs::write(tree.join("keep.txt"), "x").expect("file");
        builds_elsewhere("someone's folder");
        assert!(tree.join("keep.txt").exists());
        std::fs::remove_dir_all(&tree).expect("rm");

        // The updater's own tree, removed with git and a worktree made by
        // hand at the same path (git may write the very same `.git` link):
        // the old record does not make it the updater's.
        let built = checkout.build_tree(&tree, &head).expect("made");
        assert_eq!(built.path(), tree.as_path());
        sh(
            &r.checkout,
            &[
                "worktree",
                "remove",
                "--force",
                tree.to_str().expect("utf8"),
            ],
        );
        sh(
            &r.checkout,
            &[
                "worktree",
                "add",
                "-q",
                tree.to_str().expect("utf8"),
                "HEAD",
            ],
        );
        std::fs::write(tree.join("README"), "hand edit\n").expect("edit");
        std::fs::write(tree.join("ignored.local"), "mine\n").expect("notes");
        builds_elsewhere("a worktree made by hand");
        assert_eq!(
            std::fs::read_to_string(tree.join("README")).expect("read"),
            "hand edit\n"
        );
        assert!(tree.join("ignored.local").exists());
        sh(
            &r.checkout,
            &[
                "worktree",
                "remove",
                "--force",
                tree.to_str().expect("utf8"),
            ],
        );

        // Its own tree: stray files go, even ignored ones that would steer
        // a build; the build output it keeps stays.
        let built = checkout.build_tree(&tree, &head).expect("made");
        assert_eq!(built.path(), tree.as_path());
        std::fs::create_dir_all(tree.join(".cargo")).expect("dir");
        std::fs::write(tree.join(".cargo/config"), "[build]\n").expect("config");
        std::fs::create_dir_all(tree.join("target/release")).expect("target");
        std::fs::write(tree.join("target/release/zlo"), "bin").expect("bin");
        let reused = checkout.build_tree(&tree, &head).expect("reused");
        assert_eq!(reused.path(), tree.as_path());
        assert!(!tree.join(".cargo/config").exists(), "a stray config goes");
        assert!(
            tree.join("target/release/zlo").exists(),
            "build output stays"
        );
    }

    #[test]
    fn a_tree_cut_short_before_its_record_never_blocks_builds() {
        let r = repos();
        let checkout = Checkout::open(&r.checkout).expect("checkout");
        let head = sh(&r.checkout, &["rev-parse", "HEAD"]);
        let tree = r._root.path().join("build");
        // A worktree added but never recorded (an updater stopped in
        // between, or one from before records).
        sh(
            &r.checkout,
            &[
                "worktree",
                "add",
                "-q",
                "--detach",
                tree.to_str().expect("utf8"),
                "HEAD",
            ],
        );
        let built = checkout.build_tree(&tree, &head).expect("still builds");
        assert_ne!(built.path(), tree.as_path());
        assert_eq!(built.head().expect("head"), head);
    }

    pub(crate) fn push_upstream(r: &Repos, subjects: &[&str]) -> String {
        let mut last = String::new();
        for (i, s) in subjects.iter().enumerate() {
            last = commit(&r.other, &format!("f{i}-{s}"), s, s);
        }
        sh(&r.other, &["push", "-q", "origin", "main"]);
        last
    }

    #[test]
    fn check_reports_commits_behind_with_subjects_newest_first() {
        let r = repos();
        let checkout = Checkout::open(&r.checkout).expect("opens");
        let head = checkout.head().expect("head");
        let before = checkout
            .check(None, Some(&head), Scope::App)
            .expect("check");
        assert_eq!(before.behind, 0);
        assert_eq!(before.upstream, head);
        assert_eq!(before.tracking.branch, "main");
        assert_eq!(before.tracking.remote, "origin");

        let tip = push_upstream(&r, &["Second", "Third"]);
        let after = checkout
            .check(None, Some(&head), Scope::App)
            .expect("check");
        assert_eq!(after.behind, 2);
        assert_eq!(after.upstream, tip);
        assert_eq!(after.subjects, vec!["Third", "Second"]);
        assert_eq!(after.head, head, "a check never moves the checkout");
    }

    #[test]
    fn check_counts_from_the_running_build_not_just_head() {
        let r = repos();
        let checkout = Checkout::open(&r.checkout).expect("opens");
        let built = checkout.head().expect("head");
        push_upstream(&r, &["Second"]);
        let tracking = checkout.tracking(None).expect("tracking");
        checkout.fetch(&tracking).expect("fetch");
        checkout
            .fast_forward(&tracking)
            .expect("pulled, not rebuilt");
        let outcome = checkout
            .check(None, Some(&built), Scope::App)
            .expect("check");
        assert_eq!(outcome.behind, 1, "the running build is still behind");
        let unknown = "f".repeat(40);
        let outcome = checkout
            .check(None, Some(&unknown), Scope::App)
            .expect("check");
        assert_eq!(outcome.behind, 0, "an unknown build falls back to HEAD");
    }

    #[test]
    fn only_paths_an_installation_is_built_from_need_a_rebuild() {
        let paths = |list: &[&str]| list.iter().map(|p| p.to_string()).collect::<Vec<_>>();
        for (scope, changed, needed) in [
            (
                Scope::Backend,
                &["crates/app/ironclaw_cli/src/main.rs"][..],
                true,
            ),
            (
                Scope::Backend,
                &["tools/ironclaw_rune/app/src/main.rs"],
                false,
            ),
            (Scope::App, &["tools/ironclaw_rune/app/src/main.rs"], true),
            (Scope::App, &["crates/app/ironclaw_cli/src/main.rs"], true),
            (Scope::App, &["docs/using/cli.mdx", "README.md"], false),
            (Scope::App, &["tools/ironclaw_rune/docs/updates.md"], false),
            (
                Scope::Backend,
                &["crates/x/AGENTS.md", ".github/workflows/ci.yml"],
                false,
            ),
            (Scope::Backend, &["tests/integration/a.rs"], false),
            // A prompt is a Markdown file the binary embeds.
            (
                Scope::Backend,
                &["crates/loop/ironclaw_loop_host/prompts/system.md"],
                true,
            ),
            (Scope::Backend, &["Cargo.lock"], true),
            // One relevant path among irrelevant ones is enough.
            (
                Scope::Backend,
                &["docs/a.md", "tools/x", "Cargo.toml"],
                true,
            ),
            (Scope::Backend, &[], false),
        ] {
            assert_eq!(
                rebuild_needed(scope, &paths(changed)),
                needed,
                "{scope:?} {changed:?}"
            );
        }
    }

    #[test]
    fn commits_that_change_nothing_here_are_not_an_update() {
        let r = repos();
        let checkout = Checkout::open(&r.checkout).expect("opens");
        let built = checkout.head().expect("head");
        std::fs::create_dir_all(r.other.join("tools/ironclaw_rune/app")).expect("dirs");
        commit(
            &r.other,
            "tools/ironclaw_rune/app/main.rs",
            "app\n",
            "App only",
        );
        sh(&r.other, &["push", "-q", "origin", "main"]);

        let backend = checkout
            .check(None, Some(&built), Scope::Backend)
            .expect("check");
        assert_eq!((backend.behind, backend.not_for_this_install), (0, 1));
        assert!(backend.subjects.is_empty());
        let app = checkout
            .check(None, Some(&built), Scope::App)
            .expect("check");
        assert_eq!((app.behind, app.not_for_this_install), (1, 0));
        assert_eq!(app.subjects, vec!["App only"]);

        // A backend change on top makes the whole range an update again.
        std::fs::create_dir_all(r.other.join("crates")).expect("dirs");
        commit(&r.other, "crates/lib.rs", "backend\n", "Backend too");
        sh(&r.other, &["push", "-q", "origin", "main"]);
        let backend = checkout
            .check(None, Some(&built), Scope::Backend)
            .expect("check");
        assert_eq!((backend.behind, backend.not_for_this_install), (2, 0));
    }

    #[test]
    fn a_checkout_with_no_remote_cannot_be_followed() {
        let dir = tempfile::tempdir().expect("tempdir");
        sh(dir.path(), &["init", "-q", "-b", "main"]);
        commit(dir.path(), "README", "one\n", "First");
        let checkout = Checkout::open(dir.path()).expect("opens");
        let err = checkout.tracking(None).expect_err("no remote");
        assert_eq!(err, GitRefusal::NoUpstream("main".into()));
        assert!(err.to_string().contains("git remote add"), "{err}");
    }

    #[test]
    fn subjects_are_bounded() {
        let r = repos();
        let checkout = Checkout::open(&r.checkout).expect("opens");
        let names: Vec<String> = (0..MAX_UPDATE_SUBJECTS + 5)
            .map(|i| format!("c{i}"))
            .collect();
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        push_upstream(&r, &refs);
        let outcome = checkout.check(None, None, Scope::App).expect("check");
        assert_eq!(outcome.behind as usize, MAX_UPDATE_SUBJECTS + 5);
        assert_eq!(outcome.subjects.len(), MAX_UPDATE_SUBJECTS);
    }

    #[test]
    fn fast_forward_moves_a_clean_checkout() {
        let r = repos();
        let tip = push_upstream(&r, &["Second"]);
        let checkout = Checkout::open(&r.checkout).expect("opens");
        let tracking = checkout.tracking(Some("main")).expect("tracking");
        checkout.fetch(&tracking).expect("fetch");
        assert_eq!(checkout.fast_forward(&tracking).expect("ff"), tip);
    }

    #[test]
    fn a_dirty_checkout_is_refused_and_left_alone() {
        let r = repos();
        push_upstream(&r, &["Second"]);
        std::fs::write(r.checkout.join("README"), "edited\n").expect("edit");
        let checkout = Checkout::open(&r.checkout).expect("opens");
        let head = checkout.head().expect("head");
        let tracking = checkout.tracking(None).expect("tracking");
        checkout.fetch(&tracking).expect("fetch");
        let err = checkout.fast_forward(&tracking).expect_err("refused");
        assert_eq!(err, GitRefusal::Dirty("README".into()));
        assert!(err.to_string().contains("Commit or stash"), "{err}");
        assert_eq!(checkout.head().expect("head"), head);
        assert_eq!(
            std::fs::read_to_string(r.checkout.join("README")).expect("read"),
            "edited\n"
        );
    }

    /// `status` lists no ignored files, so the checkout reads clean; when
    /// upstream starts tracking an ignored file of the user's, the update
    /// is refused rather than overwrite it.
    #[test]
    fn an_ignored_file_upstream_starts_tracking_is_never_overwritten() {
        let r = repos();
        commit(&r.other, ".gitignore", "local.txt\n", "Ignore local");
        sh(&r.other, &["push", "-q", "origin", "main"]);
        sh(&r.checkout, &["pull", "-q", "--ff-only"]);
        std::fs::write(r.checkout.join("local.txt"), "mine\n").expect("write");
        std::fs::write(r.other.join("local.txt"), "upstream\n").expect("write");
        sh(&r.other, &["add", "-f", "local.txt"]);
        sh(&r.other, &["commit", "-q", "-m", "Track local"]);
        sh(&r.other, &["push", "-q", "origin", "main"]);
        let checkout = Checkout::open(&r.checkout).expect("opens");
        let head = checkout.head().expect("head");
        let tracking = checkout.tracking(None).expect("tracking");
        checkout.fetch(&tracking).expect("fetch");
        assert!(checkout.fast_forward(&tracking).is_err(), "refused");
        assert_eq!(checkout.head().expect("head"), head);
        assert_eq!(
            std::fs::read_to_string(r.checkout.join("local.txt")).expect("read"),
            "mine\n"
        );
    }

    #[test]
    fn untracked_files_do_not_make_a_checkout_dirty() {
        let r = repos();
        std::fs::write(r.checkout.join("scratch.txt"), "x").expect("write");
        let checkout = Checkout::open(&r.checkout).expect("opens");
        assert_eq!(checkout.dirty().expect("status"), None);
    }

    #[test]
    fn a_diverged_checkout_is_refused() {
        let r = repos();
        push_upstream(&r, &["Upstream"]);
        let local = commit(&r.checkout, "local.txt", "mine", "Local work");
        let checkout = Checkout::open(&r.checkout).expect("opens");
        let tracking = checkout.tracking(None).expect("tracking");
        checkout.fetch(&tracking).expect("fetch");
        let err = checkout.fast_forward(&tracking).expect_err("refused");
        assert_eq!(
            err,
            GitRefusal::Diverged {
                ahead: 1,
                upstream: "origin/main".into()
            }
        );
        assert_eq!(checkout.head().expect("head"), local, "nothing merged");
    }

    #[test]
    fn a_branch_with_a_same_named_tag_is_still_followed() {
        assert_eq!(branch_of_symbolic_ref("refs/heads/main"), Some("main"));
        assert_eq!(branch_of_symbolic_ref("refs/heads/a/b"), Some("a/b"));
        assert_eq!(branch_of_symbolic_ref("refs/tags/main"), None);
        assert_eq!(branch_of_symbolic_ref("refs/heads/"), None);
        let r = repos();
        sh(&r.checkout, &["tag", "main"]);
        let checkout = Checkout::open(&r.checkout).expect("open");
        let tracking = checkout.tracking(Some("main")).expect("tracking");
        assert_eq!(tracking.branch, "main");
    }

    #[test]
    fn branch_rules_are_enforced() {
        let r = repos();
        let checkout = Checkout::open(&r.checkout).expect("opens");
        assert_eq!(
            checkout.tracking(Some("release")).expect_err("mismatch"),
            GitRefusal::BranchMismatch {
                checked_out: "main".into(),
                configured: "release".into()
            }
        );
        let head = checkout.head().expect("head");
        sh(&r.checkout, &["checkout", "-q", "--detach", &head]);
        assert_eq!(
            checkout.tracking(None).expect_err("detached"),
            GitRefusal::DetachedHead
        );
    }

    #[test]
    fn missing_and_non_git_directories_are_refused() {
        let dir = tempfile::tempdir().expect("tempdir");
        let missing = dir.path().join("nope");
        assert!(matches!(
            Checkout::open(&missing),
            Err(GitRefusal::RepoMissing(_))
        ));
        assert!(matches!(
            Checkout::open(dir.path()),
            Err(GitRefusal::NotARepo(_))
        ));
    }

    #[cfg(unix)]
    #[test]
    fn a_timeout_kills_helpers_that_hold_the_pipes() {
        // Like git leaving an ssh helper behind: the child exits only when
        // killed, and its own child keeps stdout and stderr open.
        let marker = tempfile::tempdir().expect("tempdir");
        let pid_file = marker.path().join("helper.pid");
        let mut command = Command::new("sh");
        command
            .arg("-c")
            .arg(format!("sleep 60 & echo $! > {}; wait", pid_file.display()))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let started = Instant::now();
        let err = run_bounded(command, Duration::from_millis(500)).unwrap_err();
        assert!(err.stderr.contains("timed out"), "{}", err.stderr);
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "returned after {:?}",
            started.elapsed()
        );
        let helper = std::fs::read_to_string(&pid_file).expect("helper pid");
        let alive = Command::new("kill")
            .args(["-0", helper.trim()])
            .status()
            .expect("kill -0");
        assert!(!alive.success(), "the helper outlived the timeout");
    }

    #[test]
    fn an_unreachable_remote_is_a_fetch_failure() {
        let r = repos();
        let gone = r.checkout.join("no-such-origin.git");
        sh(
            &r.checkout,
            &["remote", "set-url", "origin", gone.to_str().expect("utf8")],
        );
        let checkout = Checkout::open(&r.checkout).expect("opens");
        assert!(matches!(
            checkout.check(None, None, Scope::App),
            Err(GitRefusal::FetchFailed { .. })
        ));
    }
}
