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

/// Build trees live in a folder of their own (`<home>/update/build-trees`):
/// each one is a fresh folder the updater creates itself
/// (`tree-<random>`), so no path anyone else made is ever taken over.
/// `current.json` names the tree in use and its token; the same token sits
/// in the tree's own administrative folder in the repository
/// (`.git/worktrees/<name>/`), which git deletes with the worktree. A tree
/// is reused, cleaned or removed only while both still match.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct CurrentTree {
    path: PathBuf,
    token: String,
    /// The folder's filesystem identity when the updater created it: a
    /// copy put in its place (even with the same `.git` file) is another
    /// folder.
    #[serde(default)]
    identity: Option<(u64, u64)>,
}

/// A folder's (device, inode), without following links.
#[cfg(unix)]
fn identity_of(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    std::fs::symlink_metadata(path)
        .ok()
        .filter(|meta| meta.is_dir())
        .map(|meta| (meta.dev(), meta.ino()))
}

#[cfg(not(unix))]
fn identity_of(_path: &Path) -> Option<(u64, u64)> {
    None
}

const CURRENT_TREE: &str = "current.json";
const OWNER_TOKEN: &str = "zlo-build-owner";

fn tree_error(reason: String) -> GitRefusal {
    GitRefusal::GitFailed {
        command: "build tree".into(),
        reason,
    }
}

/// The tree's administrative folder, from its `.git` link, and only when
/// git's registration there points back at this very folder.
fn admin_dir(dir: &Path) -> Option<PathBuf> {
    let link = std::fs::read_to_string(dir.join(".git")).ok()?;
    let target = link.trim().strip_prefix("gitdir:")?.trim();
    let admin = std::fs::canonicalize(dir.join(target)).ok()?;
    let back = std::fs::read_to_string(admin.join("gitdir")).ok()?;
    let points_here = std::fs::canonicalize(back.trim())
        .ok()
        .zip(std::fs::canonicalize(dir.join(".git")).ok())
        .is_some_and(|(theirs, ours)| theirs == ours);
    points_here.then_some(admin)
}

/// The tree `current` names is still the one the updater made: a real
/// folder (not a link) inside `home`, whose admin folder holds its token.
fn proven(home: &Path, current: &CurrentTree) -> bool {
    let inside = current.path.parent() == Some(home);
    let real_dir = std::fs::symlink_metadata(&current.path).is_ok_and(|m| m.is_dir());
    let same_folder = current.identity.is_some() && identity_of(&current.path) == current.identity;
    inside
        && real_dir
        && same_folder
        && admin_dir(&current.path)
            .and_then(|admin| std::fs::read_to_string(admin.join(OWNER_TOKEN)).ok())
            .is_some_and(|token| !current.token.is_empty() && token == current.token)
}

fn read_current(home: &Path) -> Option<CurrentTree> {
    let bytes = std::fs::read(home.join(CURRENT_TREE)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn write_current(home: &Path, current: &CurrentTree) -> Result<(), GitRefusal> {
    let bytes = serde_json::to_vec(current).map_err(|e| tree_error(e.to_string()))?;
    let tmp = home.join(format!("{CURRENT_TREE}.{}", uuid::Uuid::new_v4()));
    std::fs::write(&tmp, bytes)
        .and_then(|()| std::fs::rename(&tmp, home.join(CURRENT_TREE)))
        .map_err(|e| tree_error(format!("record the build tree: {e}")))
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

    /// The worktree update jobs build in, a worktree of this checkout
    /// detached at `commit` with its tracked files exactly that commit
    /// (build output kept, so later builds are incremental; everything else
    /// untracked or ignored removed). Edits in this checkout never reach
    /// it. `home` is the folder build trees live in ([`CurrentTree`]).
    pub(crate) fn build_tree(&self, home: &Path, commit: &str) -> Result<Checkout, GitRefusal> {
        if !is_full_hash(commit) {
            return Err(tree_error(format!("{commit} is not a full commit hash")));
        }
        std::fs::create_dir_all(home)
            .map_err(|e| tree_error(format!("create {}: {e}", home.display())))?;
        if let Some(current) = read_current(home).filter(|c| proven(home, c)) {
            let same_repo = Checkout::open(&current.path)
                .ok()
                .and_then(|tree| tree.common_dir().ok())
                .zip(self.common_dir().ok())
                .is_some_and(|(theirs, mine)| theirs == mine);
            if same_repo && let Ok(tree) = self.set_build_tree(home, &current, commit) {
                return Ok(tree);
            }
            // Ours, but of another clone (the checkout moved) or broken:
            // gone, and a new one made.
            self.drop_tree(home, &current);
        }
        let current = self.new_build_tree(home, commit)?;
        self.set_build_tree(home, &current, commit)
    }

    /// A new tree in a folder created here and now (never one that
    /// existed), recorded as the current one.
    fn new_build_tree(&self, home: &Path, commit: &str) -> Result<CurrentTree, GitRefusal> {
        let path = home.join(format!("tree-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir(&path)
            .map_err(|e| tree_error(format!("create {}: {e}", path.display())))?;
        // The folder just made: whatever is marked must still be it.
        let identity = identity_of(&path);
        let shown = path.to_string_lossy();
        self.git(
            &["worktree", "add", "--detach", &shown, commit],
            CHECKOUT_TIMEOUT,
        )
        .map_err(|e| e.refusal("worktree add"))?;
        let admin = admin_dir(&path)
            .filter(|_| identity.is_some() && identity_of(&path) == identity)
            .ok_or_else(|| tree_error(format!("{shown} changed while it was made; left alone")))?;
        let token = uuid::Uuid::new_v4().to_string();
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(admin.join(OWNER_TOKEN))
            .and_then(|mut file| std::io::Write::write_all(&mut file, token.as_bytes()))
            .map_err(|e| tree_error(format!("mark {shown}: {e}")))?;
        let current = CurrentTree {
            path,
            token,
            identity,
        };
        write_current(home, &current)?;
        Ok(current)
    }

    /// Remove a tree proven the updater's (only then).
    fn drop_tree(&self, home: &Path, current: &CurrentTree) {
        if !proven(home, current) {
            return;
        }
        let shown = current.path.to_string_lossy();
        // Only git removes it, through the repository it belongs to; when
        // that is not possible the folder stays (never deleted by hand: it
        // may no longer be the tree that was proven).
        let owner = Checkout::open(&current.path)
            .ok()
            .and_then(|tree| tree.common_dir().ok())
            .and_then(|common| common.parent().map(Path::to_path_buf))
            .and_then(|repo| Checkout::open(&repo).ok());
        if let Some(repo) = owner
            && let Err(error) = repo.git(&["worktree", "remove", "--force", &shown], LOCAL_TIMEOUT)
        {
            tracing::debug!(reason = %error.reason(), "update: the old build tree stays");
        }
    }

    fn set_build_tree(
        &self,
        home: &Path,
        current: &CurrentTree,
        commit: &str,
    ) -> Result<Checkout, GitRefusal> {
        let dir = &current.path;
        let tree = Checkout::open(dir)?;
        // Each destructive step runs on the admin folder proven ours, and
        // only after proving it again: a tree replaced since has lost the
        // token and is left be.
        let admin = admin_dir(dir)
            .ok_or_else(|| tree_error(format!("{} has no worktree folder", dir.display())))?;
        let git_dir = format!("--git-dir={}", admin.display());
        let work_tree = format!("--work-tree={}", dir.display());
        let guarded = |args: &[&str], what: &str| -> Result<(), GitRefusal> {
            if !proven(home, current) || admin_dir(dir).as_deref() != Some(admin.as_path()) {
                return Err(tree_error(format!(
                    "{} changed under the update; left alone",
                    dir.display()
                )));
            }
            let mut all = vec![git_dir.as_str(), work_tree.as_str()];
            all.extend_from_slice(args);
            tree.git(&all, CHECKOUT_TIMEOUT)
                .map(drop)
                .map_err(|e| e.refusal(what))
        };
        guarded(&["checkout", "--detach", "--force", commit], "checkout")?;
        // Ignored files go too (a local `.cargo/config` would steer the
        // build), all but the build output this tree itself keeps.
        let mut clean = vec!["clean", "-ffdxq"];
        for keep in BUILD_OUTPUT {
            clean.extend(["-e", keep]);
        }
        guarded(&clean, "clean")?;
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
#[path = "git_tests.rs"]
pub(crate) mod tests;
