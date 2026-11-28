//! `git.rs`'s tests, over scratch repositories (a bare origin, a seed and
//! two clones).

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
fn a_fallback_tree_leaves_other_worktrees_and_strange_records_alone() {
    let r = repos();
    let checkout = Checkout::open(&r.checkout).expect("checkout");
    let head = sh(&r.checkout, &["rev-parse", "HEAD"]);
    let tree = r._root.path().join("build");
    // Someone's worktree, its folder on a drive that is not mounted:
    // its registration must survive (no repository-wide prune).
    let away = r._root.path().join("away");
    sh(
        &r.checkout,
        &[
            "worktree",
            "add",
            "-q",
            away.to_str().expect("utf8"),
            "HEAD",
        ],
    );
    std::fs::remove_dir_all(&away).expect("unmount");
    // `build` is someone's folder; `build-2.owner` a folder nobody
    // explained; `build-3.owner` a note that is no record of ours.
    std::fs::create_dir_all(&tree).expect("dir");
    std::fs::write(tree.join("keep.txt"), "x").expect("file");
    let slot = |n: u32| r._root.path().join(format!("build-{n}"));
    std::fs::create_dir_all(slot(2).with_extension("owner")).expect("odd dir");
    std::fs::write(slot(3).with_extension("owner"), "my notes").expect("note");
    let built = checkout.build_tree(&tree, &head).expect("builds");
    assert_eq!(built.path(), slot(4).as_path(), "the first free path");
    assert!(slot(2).with_extension("owner").is_dir());
    assert_eq!(
        std::fs::read_to_string(slot(3).with_extension("owner")).expect("read"),
        "my notes"
    );
    let registrations = sh(&r.checkout, &["worktree", "list", "--porcelain"]);
    assert!(
        registrations.contains(away.to_str().expect("utf8")),
        "{registrations}"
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
