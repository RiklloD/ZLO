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
fn the_build_tree_is_reused_and_cleaned() {
    let r = repos();
    let checkout = Checkout::open(&r.checkout).expect("checkout");
    let head = sh(&r.checkout, &["rev-parse", "HEAD"]);
    let home = r._root.path().join("build-trees");
    let first = checkout.build_tree(&home, &head).expect("made");
    let tree = first.path().to_path_buf();
    assert_eq!(tree, home.join("tree"));
    // Stray files go, even ignored ones that would steer a build; the
    // build output it keeps stays; the same tree is used again.
    std::fs::create_dir_all(tree.join(".cargo")).expect("dir");
    std::fs::write(tree.join(".cargo/config"), "[build]\n").expect("config");
    std::fs::create_dir_all(tree.join("target/release")).expect("target");
    std::fs::write(tree.join("target/release/zlo"), "bin").expect("bin");
    std::fs::write(tree.join("README"), "edited\n").expect("edit");
    let again = checkout.build_tree(&home, &head).expect("reused");
    assert_eq!(again.path(), tree.as_path());
    assert!(!tree.join(".cargo/config").exists(), "a stray config goes");
    assert!(
        tree.join("target/release/zlo").exists(),
        "build output stays"
    );
    assert!(
        again.dirty().expect("status").is_none(),
        "tracked files reset"
    );
}

/// A tree an older updater made (`tree-<random>` named by `current.json`)
/// becomes the build tree, its build output kept.
#[test]
fn a_legacy_build_tree_is_adopted() {
    let r = repos();
    let checkout = Checkout::open(&r.checkout).expect("checkout");
    let head = sh(&r.checkout, &["rev-parse", "HEAD"]);
    let home = r._root.path().join("build-trees");
    std::fs::create_dir_all(&home).expect("home");
    let old = home.join("tree-0123");
    sh(
        &r.checkout,
        &[
            "worktree",
            "add",
            "-q",
            "--detach",
            old.to_str().expect("utf8"),
            &head,
        ],
    );
    std::fs::create_dir_all(old.join("target")).expect("target");
    std::fs::write(old.join("target/cache"), "x").expect("cache");
    let record = serde_json::json!({ "path": old, "token": "t" });
    std::fs::write(home.join("current.json"), record.to_string()).expect("record");
    let tree = checkout.build_tree(&home, &head).expect("adopted");
    assert_eq!(tree.path(), home.join("tree").as_path());
    assert!(home.join("tree/target/cache").exists(), "build output kept");
    assert!(!old.exists() && !home.join("current.json").exists());
}

#[test]
fn a_tree_of_another_clone_is_replaced_by_one_of_this_checkout() {
    let r = repos();
    // An old clone (the checkout before it was cloned again) made the
    // tree; it never sees what the new checkout fetches.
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
    let home = r._root.path().join("build-trees");
    let head = sh(&old, &["rev-parse", "HEAD"]);
    Checkout::open(&old)
        .expect("old")
        .build_tree(&home, &head)
        .expect("old tree");
    let tip = push_upstream(&r, &["New"]);
    let checkout = Checkout::open(&r.checkout).expect("checkout");
    let tracking = checkout.tracking(None).expect("tracking");
    checkout.fetch(&tracking).expect("fetch");
    let built = checkout.build_tree(&home, &tip).expect("made again");
    assert_eq!(built.head().expect("head"), tip);
    assert_eq!(
        built.common_dir().expect("common"),
        checkout.common_dir().expect("common"),
        "a tree of this checkout now"
    );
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
            &["tools/ironclaw_blood/app/main.blood"],
            false,
        ),
        (Scope::App, &["tools/ironclaw_blood/app/main.blood"], true),
        (Scope::App, &["crates/app/ironclaw_cli/src/main.rs"], true),
        (Scope::App, &["docs/using/cli.mdx", "README.md"], false),
        (Scope::App, &["tools/ironclaw_blood/docs/updates.md"], false),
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
    std::fs::create_dir_all(r.other.join("tools/ironclaw_blood/app")).expect("dirs");
    commit(
        &r.other,
        "tools/ironclaw_blood/app/main.blood",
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

/// A build of local work is not behind: installing the source's version
/// would take that work away, so the check offers nothing and says why.
#[test]
fn a_build_of_local_work_is_offered_no_update() {
    let r = repos();
    push_upstream(&r, &["Upstream one", "Upstream two"]);
    commit(&r.checkout, "mine.txt", "x", "Local work");
    let local = commit(&r.checkout, "mine.txt", "y", "More local work");
    let checkout = Checkout::open(&r.checkout).expect("opens");
    for running in [Some(local.as_str()), None] {
        let outcome = checkout.check(None, running, Scope::App).expect("check");
        assert_eq!(
            (outcome.behind, outcome.local_changes),
            (0, 2),
            "{running:?}"
        );
        assert!(outcome.subjects.is_empty());
    }
    // Published since: it is an ordinary, up-to-date build again.
    sh(&r.checkout, &["pull", "-q", "--rebase"]);
    sh(&r.checkout, &["push", "-q", "origin", "main"]);
    let head = sh(&r.checkout, &["rev-parse", "HEAD"]);
    let outcome = checkout
        .check(None, Some(&head), Scope::App)
        .expect("check");
    assert_eq!((outcome.behind, outcome.local_changes), (0, 0));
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
    // Killed, it answers `kill -0` until its new parent (launchd, init) has
    // collected it, which takes a moment on a busy computer.
    let alive = || {
        Command::new("kill")
            .args(["-0", helper.trim()])
            .stderr(Stdio::null())
            .status()
            .expect("kill -0")
            .success()
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    while alive() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!alive(), "the helper outlived the timeout");
}

#[test]
fn remote_urls_reject_helpers_options_and_controls() {
    for url in [
        "",
        " \t",
        "-oProxyCommand=id",
        "ext::sh -c id",
        "EXT::sh -c id",
        "fd::0",
        "FD::0",
        "remote-evil::sh -c id",
        "REMOTE-evil::sh -c id",
        "remote-evil",
        "https://example.com/repo.git\n-oProxyCommand=id",
        "https://example.com/repo.git\0",
    ] {
        assert!(validate_remote_url(url).is_err(), "accepted {url:?}");
    }
    for url in [
        "https://github.com/RiklloD/ZLO.git",
        "ssh://git@github.com/RiklloD/ZLO.git",
        "git@github.com:RiklloD/ZLO.git",
        "git://github.com/RiklloD/ZLO.git",
        "file:///tmp/ZLO.git",
        "/tmp/ZLO.git",
        "./ZLO.git",
        "../ZLO.git",
        "./remote-repo",
    ] {
        assert!(validate_remote_url(url).is_ok(), "rejected {url:?}");
    }
    assert_eq!(
        remote_url_from_output("https://github.com/RiklloD/ZLO.git\n".into()),
        "https://github.com/RiklloD/ZLO.git"
    );
    assert!(
        validate_remote_url(&remote_url_from_output(
            "https://github.com/RiklloD/ZLO.git\r\n".into()
        ))
        .is_err()
    );
    assert!(
        validate_remote_url(&remote_url_from_output(
            "https://github.com/RiklloD/ZLO.git\n\n".into()
        ))
        .is_err()
    );
}

#[test]
fn dangerous_remotes_are_rejected_before_fetch() {
    let r = repos();
    let marker = r._root.path().join("remote-helper-ran");
    let checkout = Checkout::open(&r.checkout).expect("opens");
    let tracking = Tracking {
        branch: "main".into(),
        remote: "origin".into(),
    };
    let urls = vec![
        format!("ext::sh -c 'touch {}'", marker.display()),
        "fd::0".to_string(),
        "-oProxyCommand=touch remote-helper-ran".to_string(),
    ];
    for url in urls {
        sh(&r.checkout, &["config", "remote.origin.url", &url]);
        let error = checkout
            .fetch(&tracking)
            .expect_err("unsafe remote must be refused before fetch");
        assert!(
            matches!(error, GitRefusal::InvalidRemoteUrl { .. }),
            "unexpected refusal for {url:?}: {error:?}"
        );
    }
    assert!(!marker.exists(), "the ext helper must never run");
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
