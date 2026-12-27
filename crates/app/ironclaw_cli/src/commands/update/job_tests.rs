//! `job.rs`'s tests: jobs end to end over a scratch checkout, with a
//! recording host (nothing is built, installed or restarted).

use std::cell::RefCell;

use super::super::git::tests::{commit, push_upstream, repos};
use super::*;

#[derive(Default)]
struct RecordingHost {
    builds: RefCell<Vec<InstallKind>>,
    /// Where each build ran.
    built_in: RefCell<Vec<PathBuf>>,
    /// Change this file (a tracked one, here or in the checkout) while
    /// building.
    tamper: Option<PathBuf>,
    /// What each install found in the staging folder.
    installs: RefCell<Vec<Vec<u8>>>,
    fail_build: bool,
    restarted: Option<Restarted>,
    /// The backend each restart was told to make sure is replaced.
    restarts: RefCell<Vec<Option<u32>>>,
    /// Each job that asked for stale windows to be reopened.
    stale_checks: RefCell<Vec<InstallKind>>,
}

impl UpdateHost for RecordingHost {
    fn build_staged(
        &self,
        kind: &InstallKind,
        _repo: &Path,
        staging: &Path,
        log: &std::fs::File,
    ) -> anyhow::Result<()> {
        self.builds.borrow_mut().push(kind.clone());
        self.built_in.borrow_mut().push(_repo.to_path_buf());
        if let Some(file) = &self.tamper {
            std::fs::write(file, "changed while building\n")?;
        }
        writeln!(&*log, "Finished `release` profile")?;
        if self.fail_build {
            anyhow::bail!("cargo build exited with exit status: 101");
        }
        let n = self.builds.borrow().len();
        std::fs::write(staging.join("zlo"), format!("build {n}"))?;
        Ok(())
    }

    fn install_staged(
        &self,
        _kind: &InstallKind,
        staging: &Path,
        _log: &std::fs::File,
    ) -> anyhow::Result<()> {
        self.installs
            .borrow_mut()
            .push(std::fs::read(staging.join("zlo"))?);
        Ok(())
    }

    fn restart(
        &self,
        _kind: &InstallKind,
        _paths: &UpdatePaths,
        backend_pid: Option<u32>,
    ) -> anyhow::Result<Restarted> {
        self.restarts.borrow_mut().push(backend_pid);
        Ok(self.restarted.unwrap_or(Restarted::No))
    }

    fn reopen_stale_windows(&self, kind: &InstallKind) {
        self.stale_checks.borrow_mut().push(kind.clone());
    }
}

fn src(repo: PathBuf, branch: Option<&str>) -> UpdateSettings {
    UpdateSettings::Source(SourceUpdateSettings {
        repo,
        branch: branch.map(str::to_string),
        auto_download: false,
    })
}

fn binary() -> InstallKind {
    InstallKind::Binary {
        target: PathBuf::from("/opt/ironclaw/bin/ironclaw"),
    }
}

// Installs of macOS and Linux; Windows has its own above or below.
#[cfg(unix)]
#[test]
fn install_kind_follows_the_backend_path() {
    assert_eq!(
        InstallKind::detect(Path::new(
            "/Users/me/Applications/ZLO.app/Contents/MacOS/zlo-backend"
        )),
        InstallKind::Zlo {
            app: PathBuf::from("/Users/me/Applications/ZLO.app"),
        }
    );
    for plain in [
        "/Users/me/.ironclaw/bin/ironclaw",
        "/Users/me/zlo-backend",
        "/Users/me/ZLO.app/Contents/MacOS/zlo",
    ] {
        assert_eq!(
            InstallKind::detect(Path::new(plain)),
            InstallKind::Binary {
                target: PathBuf::from(plain)
            },
            "{plain}"
        );
    }
}

// Installs of macOS and Linux; Windows has its own above or below.
#[cfg(unix)]
#[test]
fn a_moved_or_ad_hoc_signed_app_is_rebuilt_where_it_is_and_the_same_way() {
    let moved = Path::new("/Volumes/Work/Apps/ZLO.app/Contents/MacOS/zlo-backend");
    let InstallKind::Zlo { app, .. } = InstallKind::detect(moved) else {
        panic!("a bundle backend is a ZLO install");
    };
    assert_eq!(app, Path::new("/Volumes/Work/Apps/ZLO.app"));
    assert_eq!(
        bundle_env(&app, false),
        vec![(
            "ZLO_INSTALL_DEST",
            OsString::from("/Volumes/Work/Apps/ZLO.app")
        )]
    );
    assert!(bundle_env(&app, true).contains(&("ZLO_ALLOW_ADHOC", OsString::from("1"))));

    let adhoc = "Executable=/x/ZLO.app/Contents/MacOS/zlo\nCodeDirectory v=20400 size=1 flags=0x2(adhoc) hashes=1+7 location=embedded\nSignature=adhoc\nTeamIdentifier=not set\n";
    assert!(is_adhoc_signature(adhoc));
    let developer = "Executable=/x/ZLO.app/Contents/MacOS/zlo\nCodeDirectory v=20500 size=1 flags=0x0(none) hashes=1+7 location=embedded\nAuthority=Apple Development: Someone (ABCDE12345)\nTeamIdentifier=ABCDE12345\n";
    assert!(!is_adhoc_signature(developer));
    assert!(!is_adhoc_signature(
        "/x/ZLO.app: code object is not signed at all"
    ));
}

#[cfg(unix)]
#[test]
fn a_standalone_binary_is_replaced_at_its_own_path_and_a_symlink_is_refused() {
    let dir = tempfile::tempdir().expect("dir");
    let real = dir.path().join("zlo");
    std::fs::write(&real, b"bin").expect("binary");
    let link = dir.path().join("zlo-link");
    std::os::unix::fs::symlink(&real, &link).expect("link");

    // The path as started is kept for a standalone binary, never its
    // resolved target; only a bundle backend resolves through the link.
    assert_eq!(super::super::install_path_for(real.clone()), real);
    assert_eq!(super::super::install_path_for(link.clone()), link);
    assert!(refuse_symlinked_binary(&real).is_ok());
    let refused = refuse_symlinked_binary(&link).expect_err("a symlink is refused");
    assert!(refused.to_string().contains("is a symlink"), "{refused}");
    // And the refusal comes before any build: nothing was run or replaced.
    let log = tempfile::tempfile().expect("log");
    let kind = InstallKind::Binary {
        target: link.clone(),
    };
    let err = SystemUpdateHost
        .build_staged(&kind, dir.path(), dir.path(), &log)
        .expect_err("refused");
    assert!(err.to_string().contains("is a symlink"), "{err}");
    let staging = dir.path().join("staged");
    std::fs::create_dir_all(&staging).expect("staging");
    std::fs::write(staging.join("zlo"), b"new").expect("staged");
    let err = SystemUpdateHost
        .install_staged(&kind, &staging, &log)
        .expect_err("refused");
    assert!(err.to_string().contains("is a symlink"), "{err}");
    assert!(
        std::fs::symlink_metadata(&link)
            .expect("link")
            .file_type()
            .is_symlink()
    );

    // A link into a ZLO.app resolves to the bundle, so update rebuilds the app.
    let macos = dir.path().join("Apps/ZLO.app/Contents/MacOS");
    std::fs::create_dir_all(&macos).expect("bundle");
    std::fs::write(macos.join("zlo-backend"), b"bin").expect("backend");
    let cli = dir.path().join("bin/zlo");
    std::fs::create_dir_all(cli.parent().expect("bin")).expect("bin");
    std::os::unix::fs::symlink(macos.join("zlo-backend"), &cli).expect("cli link");
    let resolved = super::super::install_path_for(cli);
    assert_eq!(
        resolved,
        ironclaw_host_os::file::real_path(macos.join("zlo-backend")).expect("canonical")
    );
    assert_eq!(InstallKind::scope_of(&resolved), Scope::App);
}

#[test]
fn a_job_fast_forwards_builds_and_records_success() {
    let r = repos();
    let built = super::super::git::tests::sh(&r.checkout, &["rev-parse", "HEAD"]);
    let tip = push_upstream(&r, &["New feature"]);
    let home = tempfile::tempdir().expect("home");
    let paths = UpdatePaths::new(home.path());
    let settings = src(r.checkout.clone(), None);
    let host = RecordingHost {
        restarted: Some(Restarted::Service),
        ..Default::default()
    };
    let mut steps = Vec::new();
    let record = run_job(
        JobInput {
            job: UpdateJob::Update,
            run_id: None,
            expect: None,
            paths: &paths,
            settings: &settings,
            running_commit: Some(&built),
            installed_commit: None,
            backend_pid: None,
            install: binary(),
        },
        &host,
        &mut |m| steps.push(m.to_string()),
    )
    .expect("runs")
    .expect("not locked");
    assert_eq!(record.state, UpdateRunState::Succeeded);
    let message = record.message.clone().expect("message");
    assert!(
        message.contains(short(&tip)) && message.contains("restarted"),
        "{message}"
    );
    assert_eq!(*host.builds.borrow(), vec![binary()]);
    assert_eq!(*host.installs.borrow(), vec![b"build 1".to_vec()]);
    assert_eq!(
        records::read_staged(&paths).expect("staged"),
        None,
        "a full update leaves nothing staged"
    );
    assert_eq!(
        super::super::git::tests::sh(&r.checkout, &["rev-parse", "HEAD"]),
        tip
    );
    assert_eq!(records::read_run(&paths).expect("read"), Some(record));
    assert!(
        records::log_tail(&paths)
            .expect("tail")
            .contains("Finished `release` profile")
    );
    assert!(steps.iter().any(|s| s.starts_with("Building")), "{steps:?}");
}

/// The update is the fetched commit, built in the updater's own tree: edits
/// and commits in the source folder neither block it nor get built or lost.
#[test]
fn edits_and_commits_in_the_checkout_neither_block_an_update_nor_change() {
    let r = repos();
    let sh = super::super::git::tests::sh;
    let built = sh(&r.checkout, &["rev-parse", "HEAD"]);
    let tip = push_upstream(&r, &["New feature"]);
    let mine = commit(&r.checkout, "mine.txt", "x", "Local work");
    std::fs::write(r.checkout.join("README"), "edited\n").expect("edit");
    let home = tempfile::tempdir().expect("home");
    let paths = UpdatePaths::new(home.path());
    let settings = src(r.checkout.clone(), None);
    let host = RecordingHost::default();
    let record = run_job(
        JobInput {
            job: UpdateJob::Download,
            run_id: None,
            expect: None,
            paths: &paths,
            settings: &settings,
            // The installed build came from the published commit.
            running_commit: Some(&built),
            installed_commit: None,
            backend_pid: None,
            install: binary(),
        },
        &host,
        &mut |_| {},
    )
    .expect("runs")
    .expect("not locked");
    assert_eq!(record.state, UpdateRunState::Succeeded, "{record:?}");
    assert_eq!(
        records::read_staged(&paths)
            .expect("read")
            .map(|staged| staged.commit),
        Some(tip),
        "the published commit is what was built"
    );
    assert_ne!(host.built_in.borrow()[0], r.checkout, "not in the checkout");
    assert_eq!(sh(&r.checkout, &["rev-parse", "HEAD"]), mine, "left alone");
    assert_eq!(
        std::fs::read_to_string(r.checkout.join("README")).expect("read"),
        "edited\n"
    );
}

#[test]
fn a_download_builds_without_installing_and_install_swaps_it_in() {
    let r = repos();
    let built = super::super::git::tests::sh(&r.checkout, &["rev-parse", "HEAD"]);
    let tip = push_upstream(&r, &["New feature"]);
    let home = tempfile::tempdir().expect("home");
    let paths = UpdatePaths::new(home.path());
    let settings = src(r.checkout.clone(), None);
    let host = RecordingHost {
        restarted: Some(Restarted::ByZlo),
        ..Default::default()
    };
    let run = |job: UpdateJob| {
        run_job(
            JobInput {
                job,
                run_id: None,
                expect: None,
                paths: &paths,
                settings: &settings,
                running_commit: Some(&built),
                installed_commit: None,
                backend_pid: None,
                install: binary(),
            },
            &host,
            &mut |_| {},
        )
        .expect("runs")
        .expect("not locked")
    };

    // Install before anything is downloaded: refused, nothing touched.
    let early = run(UpdateJob::Install);
    assert_eq!(early.state, UpdateRunState::Failed);
    assert_eq!(early.job, UpdateJob::Install);
    assert!(
        early
            .message
            .expect("message")
            .contains("Nothing is downloaded"),
        "says why"
    );
    assert!(host.installs.borrow().is_empty());

    // Download: built and staged, nothing installed or restarted.
    let downloaded = run(UpdateJob::Download);
    assert_eq!(downloaded.state, UpdateRunState::Succeeded);
    assert_eq!(downloaded.job, UpdateJob::Download);
    assert!(
        downloaded
            .message
            .expect("message")
            .contains("Restart to install"),
    );
    assert_eq!(host.builds.borrow().len(), 1);
    assert!(host.installs.borrow().is_empty(), "nothing installed yet");
    let staged = records::read_staged(&paths).expect("read").expect("staged");
    assert_eq!(staged.commit, tip);

    // A second download of the same commit builds nothing.
    let again = run(UpdateJob::Download);
    assert!(again.message.expect("message").contains("is downloaded"));
    assert_eq!(host.builds.borrow().len(), 1, "not rebuilt");

    // Confirmed another build than the one staged now: refused under
    // the lock, nothing installed, the download kept.
    let other = UpdateCommit::new("c".repeat(40)).expect("commit");
    let refused = run_job(
        JobInput {
            job: UpdateJob::Install,
            run_id: None,
            expect: Some(other),
            paths: &paths,
            settings: &settings,
            running_commit: Some(&built),
            installed_commit: None,
            backend_pid: None,
            install: binary(),
        },
        &host,
        &mut |_| {},
    )
    .expect("runs")
    .expect("not locked");
    assert_eq!(refused.state, UpdateRunState::Failed);
    assert!(refused.message.expect("message").contains("changed to"),);
    assert!(host.installs.borrow().is_empty());
    assert!(
        records::read_staged(&paths).expect("read").is_some(),
        "kept"
    );

    // Install: the staged build goes in, then the restart.
    let installed = run(UpdateJob::Install);
    assert_eq!(installed.state, UpdateRunState::Succeeded);
    assert_eq!(installed.job, UpdateJob::Install);
    let message = installed.message.expect("message");
    assert!(
        message.contains(short(&tip)) && message.contains("ZLO reopened"),
        "{message}"
    );
    assert_eq!(*host.installs.borrow(), vec![b"build 1".to_vec()]);
    assert_eq!(host.builds.borrow().len(), 1, "install builds nothing");
    assert_eq!(records::read_staged(&paths).expect("read"), None, "spent");
}

#[test]
fn a_failed_download_leaves_no_staged_build_and_an_up_to_date_one_drops_it() {
    let r = repos();
    let built = super::super::git::tests::sh(&r.checkout, &["rev-parse", "HEAD"]);
    let tip = push_upstream(&r, &["New feature"]);
    let home = tempfile::tempdir().expect("home");
    let paths = UpdatePaths::new(home.path());
    let settings = src(r.checkout.clone(), None);
    fn download<'a>(
        paths: &'a UpdatePaths,
        settings: &'a UpdateSettings,
        running: &'a str,
    ) -> JobInput<'a> {
        JobInput {
            job: UpdateJob::Download,
            run_id: None,
            expect: None,
            paths,
            settings,
            running_commit: Some(running),
            installed_commit: None,
            backend_pid: None,
            install: binary(),
        }
    }
    let input = |running| download(&paths, &settings, running);
    // An older staged build is replaced, not kept, when the build fails.
    std::fs::create_dir_all(paths.staged_dir()).expect("dir");
    records::write_staged(
        &paths,
        &StagedRecord {
            origin: Some(records::origin(&settings)),
            commit: "c".repeat(40),
            staged_at: chrono::Utc::now(),
            base: None,
            installed: false,
        },
    )
    .expect("old staged");
    let failing = RecordingHost {
        fail_build: true,
        ..Default::default()
    };
    let failed = run_job(input(&built), &failing, &mut |_| {})
        .expect("runs")
        .expect("not locked");
    assert_eq!(failed.state, UpdateRunState::Failed);
    assert_eq!(records::read_staged(&paths).expect("read"), None);

    // Staged, then the running build catches up (installed some other
    // way): the next download drops the staged copy.
    let host = RecordingHost::default();
    run_job(input(&built), &host, &mut |_| {})
        .expect("runs")
        .expect("not locked");
    assert!(records::read_staged(&paths).expect("read").is_some());
    let caught_up = run_job(input(&tip), &host, &mut |_| {})
        .expect("runs")
        .expect("not locked");
    assert!(
        caught_up
            .message
            .expect("message")
            .contains("Already up to date")
    );
    assert_eq!(records::read_staged(&paths).expect("read"), None);
}

#[test]
fn a_download_over_another_build_is_never_installed() {
    let r = repos();
    let home = tempfile::tempdir().expect("home");
    let paths = UpdatePaths::new(home.path());
    let settings = src(r.checkout.clone(), None);
    // Downloaded over A; then C got installed some other way.
    std::fs::create_dir_all(paths.staged_dir()).expect("dir");
    records::write_staged(
        &paths,
        &StagedRecord {
            origin: Some(records::origin(&settings)),
            commit: "b".repeat(40),
            staged_at: chrono::Utc::now(),
            base: Some("a".repeat(40)),
            installed: false,
        },
    )
    .expect("staged");
    let host = RecordingHost::default();
    let running = "c".repeat(40);
    let refused = run_job(
        JobInput {
            job: UpdateJob::Install,
            run_id: None,
            expect: None,
            paths: &paths,
            settings: &settings,
            running_commit: Some(&running),
            installed_commit: None,
            backend_pid: None,
            install: binary(),
        },
        &host,
        &mut |_| {},
    )
    .expect("runs")
    .expect("not locked");
    assert_eq!(refused.state, UpdateRunState::Failed);
    assert!(
        refused
            .message
            .expect("message")
            .contains("no longer applies"),
    );
    assert!(host.installs.borrow().is_empty(), "nothing went backwards");
    assert_eq!(records::read_staged(&paths).expect("read"), None, "spent");
}

#[test]
fn a_job_carries_its_reservations_id_to_its_outcome() {
    let r = repos();
    let head = super::super::git::tests::sh(&r.checkout, &["rev-parse", "HEAD"]);
    let home = tempfile::tempdir().expect("home");
    let paths = UpdatePaths::new(home.path());
    let settings = src(r.checkout.clone(), None);
    let records::Reservation::Reserved(reserved) =
        records::reserve(&paths, UpdateJob::Download).expect("reserve")
    else {
        panic!("reserved");
    };
    let run = |run_id: Option<String>| {
        run_job(
            JobInput {
                job: UpdateJob::Download,
                run_id,
                expect: None,
                paths: &paths,
                settings: &settings,
                running_commit: Some(&head),
                installed_commit: None,
                backend_pid: None,
                install: binary(),
            },
            &RecordingHost::default(),
            &mut |_| {},
        )
        .expect("runs")
    };
    let done = run(Some(reserved.clone())).expect("its own");
    assert_eq!(done.id.as_deref(), Some(reserved.as_str()));
    assert_eq!(
        records::last_run(&paths, false, chrono::Utc::now())
            .expect("view")
            .id
            .as_deref(),
        Some(reserved.as_str()),
        "the wire names it"
    );
    // A job nobody reserved gets one of its own.
    let unreserved = run(None).expect("free now");
    assert!(unreserved.id.is_some());
    assert_ne!(unreserved.id.as_deref(), Some(reserved.as_str()));
}

#[test]
fn builds_run_in_a_pinned_worktree_the_checkout_cannot_touch() {
    let r = repos();
    let built = super::super::git::tests::sh(&r.checkout, &["rev-parse", "HEAD"]);
    let tip = push_upstream(&r, &["New feature"]);
    let home = tempfile::tempdir().expect("home");
    let paths = UpdatePaths::new(home.path());
    let settings = src(r.checkout.clone(), None);
    let download = |host: &RecordingHost| {
        run_job(
            JobInput {
                job: UpdateJob::Download,
                run_id: None,
                expect: None,
                paths: &paths,
                settings: &settings,
                running_commit: Some(&built),
                installed_commit: None,
                backend_pid: None,
                install: binary(),
            },
            host,
            &mut |_| {},
        )
        .expect("runs")
        .expect("not locked")
    };
    let host = RecordingHost::default();
    let done = download(&host);
    assert_eq!(done.state, UpdateRunState::Succeeded, "{:?}", done.message);
    let tree = host.built_in.borrow()[0].clone();
    assert_eq!(
        tree.parent(),
        Some(paths.build_dir().as_path()),
        "a tree of the updater's own, never the checkout"
    );
    assert_eq!(
        super::super::git::tests::sh(&tree, &["rev-parse", "HEAD"]),
        tip
    );
    // An edit in the checkout while building never reaches the build.
    records::clear_staged(&paths).expect("clear");
    let editing = RecordingHost {
        tamper: Some(r.checkout.join("README")),
        ..Default::default()
    };
    let done = download(&editing);
    assert_eq!(done.state, UpdateRunState::Succeeded, "{:?}", done.message);
    assert_eq!(
        std::fs::read_to_string(tree.join("README"))
            .expect("read")
            // Git for Windows is set up to change line ends.
            .replace("\r\n", "\n"),
        "one\n"
    );
    super::super::git::tests::sh(&r.checkout, &["checkout", "--", "README"]);
    // The build tree itself changed under the build: not recorded.
    records::clear_staged(&paths).expect("clear");
    let tampering = RecordingHost {
        tamper: Some(tree.join("README")),
        ..Default::default()
    };
    let refused = download(&tampering);
    assert_eq!(refused.state, UpdateRunState::Failed);
    assert!(refused.message.expect("message").contains("has changes"));
    assert_eq!(records::read_staged(&paths).expect("read"), None);
    // The worktree is set right again for the next build.
    let again = download(&RecordingHost::default());
    assert_eq!(
        again.state,
        UpdateRunState::Succeeded,
        "{:?}",
        again.message
    );
}

#[test]
fn an_up_to_date_build_is_not_rebuilt() {
    let r = repos();
    let head = super::super::git::tests::sh(&r.checkout, &["rev-parse", "HEAD"]);
    let home = tempfile::tempdir().expect("home");
    let paths = UpdatePaths::new(home.path());
    let settings = src(r.checkout.clone(), None);
    let host = RecordingHost::default();
    let record = run_job(
        JobInput {
            job: UpdateJob::Update,
            run_id: None,
            expect: None,
            paths: &paths,
            settings: &settings,
            running_commit: Some(&head),
            installed_commit: None,
            backend_pid: None,
            install: binary(),
        },
        &host,
        &mut |_| {},
    )
    .expect("runs")
    .expect("not locked");
    assert_eq!(record.state, UpdateRunState::Succeeded);
    assert!(
        record
            .message
            .expect("message")
            .contains("Already up to date")
    );
    assert!(host.builds.borrow().is_empty());
}

#[test]
fn commits_that_change_nothing_here_are_pulled_but_not_built() {
    let r = repos();
    let built = super::super::git::tests::sh(&r.checkout, &["rev-parse", "HEAD"]);
    std::fs::create_dir_all(r.other.join("tools/ironclaw_blood/app")).expect("dirs");
    let tip = commit(
        &r.other,
        "tools/ironclaw_blood/app/main.blood",
        "app\n",
        "App only",
    );
    super::super::git::tests::sh(&r.other, &["push", "-q", "origin", "main"]);
    let home = tempfile::tempdir().expect("home");
    let paths = UpdatePaths::new(home.path());
    let settings = src(r.checkout.clone(), None);
    let run = |install: InstallKind, host: &RecordingHost| {
        run_job(
            JobInput {
                job: UpdateJob::Update,
                run_id: None,
                expect: None,
                paths: &paths,
                settings: &settings,
                running_commit: Some(&built),
                installed_commit: None,
                backend_pid: None,
                install,
            },
            host,
            &mut |_| {},
        )
        .expect("runs")
        .expect("not locked")
    };

    // A plain backend: the app's sources are not its own.
    let host = RecordingHost::default();
    let record = run(binary(), &host);
    assert_eq!(record.state, UpdateRunState::Succeeded);
    assert!(
        record
            .message
            .expect("message")
            .contains("nothing new for this computer")
    );
    assert!(
        host.builds.borrow().is_empty(),
        "nothing built or restarted"
    );
    assert_eq!(
        super::super::git::tests::sh(&r.checkout, &["rev-parse", "HEAD"]),
        tip,
        "the checkout still follows its branch"
    );

    // ZLO.app is built from them: it rebuilds.
    let app = InstallKind::Zlo {
        app: PathBuf::from("/Users/me/Applications/ZLO.app"),
    };
    let host = RecordingHost::default();
    let record = run(app.clone(), &host);
    assert_eq!(record.state, UpdateRunState::Succeeded);
    assert_eq!(*host.builds.borrow(), vec![app]);

    // So is the Linux desktop install's window.
    let linux = InstallKind::LinuxApp {
        dir: PathBuf::from("/home/me/.local/share/zlo/app"),
    };
    let host = RecordingHost {
        restarted: Some(Restarted::ByWindow),
        ..Default::default()
    };
    let record = run(linux.clone(), &host);
    assert_eq!(record.state, UpdateRunState::Succeeded);
    assert_eq!(*host.builds.borrow(), vec![linux.clone()]);
    assert_eq!(host.installs.borrow().len(), 1, "installed once");
    assert!(
        record.message.expect("message").contains("window reopens"),
        "the window reopens on its new binary by itself"
    );
    assert_eq!(
        *host.stale_checks.borrow(),
        vec![linux],
        "after the outcome, a window still on the old binary is looked for"
    );
}

#[test]
fn refusals_and_build_failures_are_recorded_as_failed() {
    let r = repos();
    push_upstream(&r, &["Upstream"]);
    commit(&r.checkout, "mine.txt", "x", "Local");
    let home = tempfile::tempdir().expect("home");
    let paths = UpdatePaths::new(home.path());
    let settings = src(r.checkout.clone(), None);
    let host = RecordingHost::default();
    let input = || JobInput {
        job: UpdateJob::Update,
        run_id: None,
        expect: None,
        paths: &paths,
        settings: &settings,
        running_commit: None,
        installed_commit: None,
        backend_pid: None,
        install: binary(),
    };
    // A build of local work (here: a commit the source does not have) is
    // not replaced by the source's version, and that is no failure.
    let local = run_job(input(), &host, &mut |_| {})
        .expect("runs")
        .expect("not locked");
    assert_eq!(local.state, UpdateRunState::Succeeded);
    let message = local.message.expect("message");
    assert!(
        message.contains("Nothing to install") && message.contains("1 change of its own"),
        "{message}"
    );
    assert!(host.builds.borrow().is_empty(), "nothing built");
    // Recorded as the check's answer, so the app shows it instead of an
    // older "update available".
    let check = records::read_check(&paths).expect("read").expect("check");
    assert_eq!((check.behind, check.local_changes), (0, 1));

    super::super::git::tests::sh(&r.checkout, &["reset", "-q", "--hard", "origin/main"]);
    push_upstream(&r, &["More"]);
    let failing = RecordingHost {
        fail_build: true,
        ..Default::default()
    };
    let failed = run_job(input(), &failing, &mut |_| {})
        .expect("runs")
        .expect("not locked");
    assert_eq!(failed.state, UpdateRunState::Failed);
    assert!(failed.message.expect("message").contains("See the log"));
    assert!(
        failing.stale_checks.borrow().is_empty(),
        "a failed job installed nothing: no window is stopped"
    );
    assert!(
        records::log_tail(&paths)
            .expect("tail")
            .contains("exit status: 101")
    );

    // A build that does not know its commit updates in one go: what it just
    // built is installed.
    let working = RecordingHost {
        restarted: Some(Restarted::Service),
        ..Default::default()
    };
    let updated = run_job(input(), &working, &mut |_| {})
        .expect("runs")
        .expect("not locked");
    assert_eq!(updated.state, UpdateRunState::Succeeded, "{updated:?}");
    assert_eq!(working.installs.borrow().len(), 1);
}

#[test]
fn a_status_probe_holding_the_lock_does_not_refuse_a_starting_job() {
    let r = repos();
    let head = super::super::git::tests::sh(&r.checkout, &["rev-parse", "HEAD"]);
    let home = tempfile::tempdir().expect("home");
    let paths = UpdatePaths::new(home.path());
    let probe = records::try_lock(&paths).expect("lock").expect("free");
    let release = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(200));
        drop(probe);
    });
    let settings = src(r.checkout.clone(), None);
    let record = run_job(
        JobInput {
            job: UpdateJob::Update,
            run_id: None,
            expect: None,
            paths: &paths,
            settings: &settings,
            running_commit: Some(&head),
            installed_commit: None,
            backend_pid: None,
            install: binary(),
        },
        &RecordingHost::default(),
        &mut |_| {},
    )
    .expect("runs")
    .expect("the job waited out the probe");
    release.join().expect("probe thread");
    assert_eq!(record.state, UpdateRunState::Succeeded);
}

#[test]
fn one_job_at_a_time() {
    let r = repos();
    let home = tempfile::tempdir().expect("home");
    let paths = UpdatePaths::new(home.path());
    let _held = records::try_lock(&paths).expect("lock").expect("free");
    let settings = src(r.checkout.clone(), None);
    let host = RecordingHost::default();
    let refused = run_job(
        JobInput {
            job: UpdateJob::Update,
            run_id: None,
            expect: None,
            paths: &paths,
            settings: &settings,
            running_commit: None,
            installed_commit: None,
            backend_pid: None,
            install: binary(),
        },
        &host,
        &mut |_| {},
    )
    .expect("runs");
    assert_eq!(refused, Err(JobRefused::AlreadyRunning));
    assert_eq!(
        records::read_run(&paths).expect("read"),
        None,
        "nothing recorded"
    );
}

#[test]
fn the_detached_command_carries_only_local_values() {
    let spec = detached_command(
        JobOrder::UPDATE,
        Path::new("/home/me/.ironclaw/reborn/update/zlo-updater"),
        Path::new("/home/me/.ironclaw/bin/ironclaw"),
        Path::new("/home/me/.ironclaw/reborn"),
        None,
        false,
    );
    assert_eq!(
        spec.program,
        PathBuf::from("/home/me/.ironclaw/reborn/update/zlo-updater")
    );
    assert_eq!(
        spec.args,
        [
            "update",
            "--run-job",
            "--install-path",
            "/home/me/.ironclaw/bin/ironclaw"
        ]
        .map(OsString::from)
    );
    assert_eq!(
        spec.env,
        vec![(
            REBORN_HOME_ENV.to_string(),
            OsString::from("/home/me/.ironclaw/reborn")
        )]
    );

    let download = detached_command(
        JobOrder {
            job: UpdateJob::Download,
            expect: None,
            run_id: None,
            backend: None,
        },
        Path::new("/u/zlo-updater"),
        Path::new("/u/ironclaw"),
        Path::new("/u/home"),
        None,
        false,
    );
    assert_eq!(
        &download.args[download.args.len() - 2..],
        ["--job", "download"].map(OsString::from)
    );
    assert_eq!(job_flag(UpdateJob::Install), Some("install"));

    let systemd = detached_command(
        JobOrder::UPDATE,
        Path::new("/u/zlo-updater"),
        Path::new("/u/ironclaw"),
        Path::new("/u/home"),
        Some("local".into()),
        true,
    );
    assert_eq!(systemd.program, PathBuf::from("systemd-run"));
    let args: Vec<String> = systemd
        .args
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    assert_eq!(&args[..3], ["--user", "--collect", "--quiet"]);
    assert!(args[3].starts_with("--unit=zlo-update-"));
    assert!(args.contains(&format!("--setenv={REBORN_HOME_ENV}=/u/home")));
    assert!(args.contains(&format!("--setenv={REBORN_PROFILE_ENV}=local")));
    assert_eq!(
        &args[args.len() - 5..],
        [
            "/u/zlo-updater",
            "update",
            "--run-job",
            "--install-path",
            "/u/ironclaw"
        ]
    );
}

// `running.sh` serves the installs of macOS and Linux.
#[cfg(unix)]
#[test]
fn the_quit_walk_stops_at_the_updater_so_the_zlo_above_it_quits() {
    let running =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../tools/ironclaw_blood/running.sh");
    // An outer shell stands in for the updater; the inner one is the
    // install script. Without the variable the walk climbs past the
    // updater into whatever started it (the ZLO that must quit).
    let walk = |updater_env: bool| {
        let inner = format!(
            ". '{}'; zlo_self_and_ancestors; echo; echo \"parent=$PPID\"",
            running.display()
        );
        // `; true` keeps the outer shell alive (no exec into the
        // inner one), as the updater stays alive under its script.
        let outer = if updater_env {
            format!("{UPDATER_PID_ENV}=$$ /bin/sh -c \"$0\"; true")
        } else {
            "/bin/sh -c \"$0\"; true".to_string()
        };
        let out = Command::new("/bin/sh")
            .args(["-c", &outer, &inner])
            .output()
            .expect("sh");
        String::from_utf8(out.stdout).expect("utf8")
    };
    let stopped = walk(true);
    let mut lines = stopped.lines();
    let pids: Vec<&str> = lines.next().expect("walk").split_whitespace().collect();
    let updater = lines
        .next()
        .and_then(|l| l.strip_prefix("parent="))
        .expect("parent");
    assert_eq!(pids.len(), 2, "self and the updater only: {stopped}");
    assert_eq!(pids[1], updater);
    let climbed = walk(false);
    let pids = climbed
        .lines()
        .next()
        .expect("walk")
        .split_whitespace()
        .count();
    assert!(pids > 2, "without it the walk climbs on: {climbed}");
}

/// The ZLO an in-app install quits (window, backend) is an ancestor of the
/// script; macOS `pgrep` leaves ancestors out, so nothing ever quit.
// `running.sh` serves the installs of macOS and Linux.
#[cfg(unix)]
#[test]
fn the_quit_lookup_finds_processes_above_the_install_script() {
    let running =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../tools/ironclaw_blood/running.sh");
    // The outer shell stands in for the ZLO: looked up by its own name.
    let inner = format!(
        ". '{}'; n=$(ps -o comm= -p $PPID); echo $PPID; zlo_named_pids \"${{n##*/}}\"",
        running.display()
    );
    let out = Command::new("/bin/sh")
        .args(["-c", "/bin/sh -c \"$0\"; true", &inner])
        .output()
        .expect("sh");
    let out = String::from_utf8(out.stdout).expect("utf8");
    let mut lines = out.lines().map(str::trim);
    let parent = lines.next().expect("parent");
    assert!(lines.any(|pid| pid == parent), "ancestor missing: {out}");
}

#[test]
fn executables_are_replaced_atomically() {
    let dir = tempfile::tempdir().expect("dir");
    let src = dir.path().join("new");
    let dest = dir.path().join("ironclaw");
    std::fs::write(&src, b"new build").expect("src");
    std::fs::write(&dest, b"old build").expect("dest");
    copy_executable(&src, &dest).expect("copy");
    assert_eq!(std::fs::read(&dest).expect("read"), b"new build");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&dest).expect("meta").permissions().mode();
        assert_eq!(mode & 0o777, 0o755);
    }
}

/// A Linux desktop install (`install-linux.sh`): `zlo` and `zlo-backend`
/// side by side in `dir`.
#[cfg(unix)]
fn linux_install(root: &Path) -> PathBuf {
    let dir = root.join("share/zlo/app");
    std::fs::create_dir_all(&dir).expect("app dir");
    std::fs::write(dir.join("zlo"), b"old window").expect("window");
    std::fs::write(dir.join("zlo-backend"), b"old backend").expect("backend");
    dir
}

#[cfg(unix)]
#[test]
fn a_linux_desktop_install_is_detected_from_its_backend_beside_the_window() {
    let root = tempfile::tempdir().expect("root");
    let dir = linux_install(root.path());
    let backend = dir.join("zlo-backend");
    assert_eq!(
        InstallKind::detect(&backend),
        InstallKind::LinuxApp { dir: dir.clone() }
    );
    assert_eq!(InstallKind::scope_of(&backend), Scope::App);
    assert_eq!(InstallKind::detect(&backend).scope(), Scope::App);
    // The window itself is not the backend.
    assert_eq!(InstallKind::scope_of(&dir.join("zlo")), Scope::Backend);

    // A lone `zlo-backend` (no window beside it) is a plain binary.
    let lone = root.path().join("bin");
    std::fs::create_dir_all(&lone).expect("bin");
    std::fs::write(lone.join("zlo-backend"), b"bin").expect("lone");
    assert_eq!(
        InstallKind::detect(&lone.join("zlo-backend")),
        InstallKind::Binary {
            target: lone.join("zlo-backend")
        }
    );
    assert_eq!(
        InstallKind::scope_of(&lone.join("zlo-backend")),
        Scope::Backend
    );

    // A `Contents/MacOS` folder outside any `.app` is neither.
    let folder = root.path().join("Folder/Contents/MacOS");
    std::fs::create_dir_all(&folder).expect("folder");
    std::fs::write(folder.join("zlo"), b"w").expect("window");
    std::fs::write(folder.join("zlo-backend"), b"b").expect("backend");
    assert!(matches!(
        InstallKind::detect(&folder.join("zlo-backend")),
        InstallKind::Binary { .. }
    ));

    // `~/.zlo/bin/zlo` linked to the install's backend updates the install;
    // a copy there (what `install-linux.sh` left before December 2026) stays a plain binary.
    let cli = root.path().join("home/.zlo/bin/zlo");
    std::fs::create_dir_all(cli.parent().expect("bin")).expect("bin");
    std::os::unix::fs::symlink(&backend, &cli).expect("cli link");
    let resolved = super::super::install_path_for(cli.clone());
    assert_eq!(
        InstallKind::detect(&resolved),
        InstallKind::LinuxApp {
            dir: ironclaw_host_os::file::real_path(&dir).expect("canonical")
        }
    );
    std::fs::remove_file(&cli).expect("unlink");
    std::fs::copy(&backend, &cli).expect("copy");
    assert_eq!(
        InstallKind::detect(&super::super::install_path_for(cli.clone())),
        InstallKind::Binary { target: cli }
    );
}

#[cfg(unix)]
#[test]
fn a_linux_desktop_install_replaces_everything_or_nothing() {
    let root = tempfile::tempdir().expect("root");
    let dir = linux_install(root.path());
    let staging = root.path().join("staged");
    std::fs::create_dir_all(&staging).expect("staging");
    let log = tempfile::tempfile().expect("log");
    let kind = InstallKind::LinuxApp { dir: dir.clone() };

    // Only the backend downloaded: nothing is replaced.
    std::fs::write(staging.join("zlo-backend"), b"new backend").expect("staged");
    let err = SystemUpdateHost
        .install_staged(&kind, &staging, &log)
        .expect_err("the window is missing");
    assert!(err.to_string().contains("zlo is missing"), "{err}");
    assert_eq!(
        std::fs::read(dir.join("zlo-backend")).expect("backend"),
        b"old backend"
    );

    // Both, with what the window needs beside it: all swapped in, the
    // programs executable. A font only the old version had goes; what else
    // lies in the folder is not the update's to touch.
    let put = |root: &Path, file: &str, text: &str| {
        let at = root.join(file);
        std::fs::create_dir_all(at.parent().expect("folder")).expect("folder");
        std::fs::write(at, text).expect("file");
    };
    put(&dir, "assets/fonts/a.ttf", "old a");
    put(&dir, "assets/fonts/gone.ttf", "old");
    put(&dir, "notes.txt", "mine");
    let window = staging.join("window");
    put(&window, "zlo", "new window");
    put(&window, "LICENSE-blood", "new licence");
    put(&window, "assets/fonts/a.ttf", "new a");
    put(&window, "assets/icon.svg", "new icon");
    SystemUpdateHost
        .install_staged(&kind, &staging, &log)
        .expect("installs");
    for (file, text) in [
        ("LICENSE-blood", "new licence"),
        ("assets/fonts/a.ttf", "new a"),
        ("assets/icon.svg", "new icon"),
        ("notes.txt", "mine"),
    ] {
        assert_eq!(
            std::fs::read_to_string(dir.join(file)).expect("installed"),
            text,
            "{file}"
        );
    }
    let mut fonts: Vec<_> = std::fs::read_dir(dir.join("assets/fonts"))
        .expect("fonts")
        .map(|e| e.expect("font").file_name())
        .collect();
    fonts.sort();
    assert_eq!(fonts, ["a.ttf"], "nothing old, nothing half-copied");
    assert_eq!(
        std::fs::read(dir.join("zlo")).expect("window"),
        b"new window"
    );
    assert_eq!(
        std::fs::read(dir.join("zlo-backend")).expect("backend"),
        b"new backend"
    );
    {
        use std::os::unix::fs::PermissionsExt;
        for file in ["zlo", "zlo-backend"] {
            let mode = std::fs::metadata(dir.join(file))
                .expect("meta")
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o755, "{file}");
        }
    }

    // A symlinked window is refused before either file is touched, and
    // before any build runs.
    let elsewhere = root.path().join("elsewhere-zlo");
    std::fs::write(&elsewhere, b"elsewhere").expect("elsewhere");
    std::fs::remove_file(dir.join("zlo")).expect("rm");
    std::os::unix::fs::symlink(&elsewhere, dir.join("zlo")).expect("link");
    std::fs::write(staging.join("zlo-backend"), b"newer backend").expect("staged");
    let err = SystemUpdateHost
        .install_staged(&kind, &staging, &log)
        .expect_err("refused");
    assert!(err.to_string().contains("is a symlink"), "{err}");
    assert_eq!(
        std::fs::read(dir.join("zlo-backend")).expect("backend"),
        b"new backend",
        "the backend was left alone"
    );
    assert!(
        std::fs::symlink_metadata(dir.join("zlo"))
            .expect("link")
            .file_type()
            .is_symlink()
    );
    let err = SystemUpdateHost
        .build_staged(&kind, root.path(), &staging, &log)
        .expect_err("refused");
    assert!(err.to_string().contains("is a symlink"), "{err}");
}

// Installs of macOS and Linux; Windows has its own above or below.
#[cfg(unix)]
#[test]
fn a_linux_desktop_build_needs_the_window_in_the_source() {
    let root = tempfile::tempdir().expect("root");
    let dir = linux_install(root.path());
    let repo = root.path().join("repo");
    std::fs::create_dir_all(&repo).expect("repo");
    let staging = root.path().join("staged");
    std::fs::create_dir_all(&staging).expect("staging");
    let log = tempfile::tempfile().expect("log");
    let err = SystemUpdateHost
        .build_staged(&InstallKind::LinuxApp { dir }, &repo, &staging, &log)
        .expect_err("no window in the source");
    assert!(
        err.to_string()
            .contains("tools/ironclaw_blood/install-linux.sh is missing"),
        "{err}"
    );
    assert!(
        std::fs::read_dir(&staging)
            .expect("staging")
            .next()
            .is_none(),
        "nothing staged"
    );
}

#[test]
fn builds_use_the_committed_lockfile() {
    assert!(BACKEND_BUILD_ARGS.contains(&"--locked"));
}

/// The MacBook case: an install replaced the app, but the backend that was
/// serving kept running the old build. The job is a copy of the *installed*
/// binary, so judging by its own build it answered "Already up to date"
/// while the backend's check kept saying "behind", forever. It is told
/// which build serves, builds nothing, and replaces that backend.
#[test]
fn a_backend_that_outlived_an_install_is_restarted_not_called_up_to_date() {
    let r = repos();
    let old = super::super::git::tests::sh(&r.checkout, &["rev-parse", "HEAD"]);
    let tip = push_upstream(&r, &["New feature"]);
    let home = tempfile::tempdir().expect("home");
    let paths = UpdatePaths::new(home.path());
    let settings = src(r.checkout.clone(), None);
    let host = RecordingHost {
        restarted: Some(Restarted::ByZlo),
        ..Default::default()
    };
    let run = |job: UpdateJob, installed: &str| {
        run_job(
            JobInput {
                job,
                run_id: None,
                expect: UpdateCommit::new(tip.clone())
                    .ok()
                    .filter(|_| job == UpdateJob::Install),
                paths: &paths,
                settings: &settings,
                running_commit: Some(&old),
                installed_commit: Some(installed),
                backend_pid: Some(4242),
                install: binary(),
            },
            &host,
            &mut |_| {},
        )
        .expect("runs")
        .expect("not locked")
    };

    // "Get update": nothing to build, and it says what is really the case.
    let downloaded = run(UpdateJob::Download, &tip);
    assert_eq!(downloaded.state, UpdateRunState::Succeeded);
    let message = downloaded.message.expect("message");
    assert!(message.contains("already installed"), "{message}");
    assert!(!message.contains("up to date"), "{message}");
    assert!(host.builds.borrow().is_empty(), "nothing is rebuilt");
    assert!(
        host.restarts.borrow().is_empty(),
        "a download restarts nothing"
    );
    // The serving backend (still the old build) offers it as ready.
    let staged = records::read_staged(&paths).expect("read").expect("staged");
    assert!(staged.installed);
    assert_eq!(
        staged.offer(Some(&old)).map(|s| s.commit),
        Some(tip.clone())
    );

    // "Restart to install": swaps nothing in, replaces that backend.
    let installed = run(UpdateJob::Install, &tip);
    assert_eq!(installed.state, UpdateRunState::Succeeded);
    let message = installed.message.expect("message");
    assert!(
        message.contains(short(&tip)) && message.contains("restarted"),
        "{message}"
    );
    assert!(host.installs.borrow().is_empty(), "nothing is swapped in");
    assert_eq!(*host.restarts.borrow(), vec![Some(4242)]);
    assert_eq!(records::read_staged(&paths).expect("read"), None);

    // A whole update (`zlo update`, an older client) does both at once.
    let whole = run(UpdateJob::Update, &tip);
    assert_eq!(whole.state, UpdateRunState::Succeeded);
    assert!(host.builds.borrow().is_empty());
    assert_eq!(*host.restarts.borrow(), vec![Some(4242), Some(4242)]);

    // Recorded as installed, then something else got installed: refused.
    run(UpdateJob::Download, &tip);
    let moved = run(UpdateJob::Install, &old);
    assert_eq!(moved.state, UpdateRunState::Failed);
    assert_eq!(*host.restarts.borrow(), vec![Some(4242), Some(4242)]);
    assert_eq!(records::read_staged(&paths).expect("read"), None);

    // Installed something older than upstream: an ordinary update, built
    // over the build that serves, and the restart still names its backend.
    let between = "c".repeat(40);
    let built = run(UpdateJob::Update, &between);
    assert_eq!(built.state, UpdateRunState::Succeeded);
    assert_eq!(host.builds.borrow().len(), 1);
    assert_eq!(host.restarts.borrow().last(), Some(&Some(4242)));
}

#[test]
fn a_job_is_told_which_backend_serves_and_guesses_only_for_an_older_one() {
    let (old, new) = ("a".repeat(40), "b".repeat(40));
    // The backend says which build it runs and who it is.
    let order = JobOrder {
        backend: Some(ServingBackend {
            commit: Some(&old),
            pid: 77,
        }),
        ..JobOrder::UPDATE
    };
    let spec = detached_command(
        order,
        Path::new("/u/zlo-updater"),
        Path::new("/u/zlo"),
        Path::new("/u/home"),
        None,
        false,
    );
    assert!(
        spec.env
            .contains(&(RUNNING_COMMIT_ENV.to_string(), OsString::from(&old)))
    );
    assert!(
        spec.env
            .contains(&(BACKEND_PID_ENV.to_string(), OsString::from("77")))
    );
    // Never on the command line: an older installed binary would refuse a
    // flag it does not know.
    assert_eq!(spec.args.len(), 4, "{:?}", spec.args);
    let systemd = detached_command(
        order,
        Path::new("/u/zlo-updater"),
        Path::new("/u/zlo"),
        Path::new("/u/home"),
        None,
        true,
    );
    assert!(systemd.args.contains(&OsString::from(format!(
        "--setenv={RUNNING_COMMIT_ENV}={old}"
    ))));

    // Told: taken as said, whatever this (installed) binary is.
    assert_eq!(
        serving_backend(
            (Some(old.clone()), Some("77".into())),
            Some(new.clone()),
            Some(5),
            Some(&new)
        ),
        Serving {
            commit: Some(old.clone()),
            pid: Some(77)
        }
    );
    // Started by a backend from before it said so, which is then older than
    // the installed binary: its last check names its build, and it is the
    // job's parent.
    assert_eq!(
        serving_backend((None, None), Some(old.clone()), Some(5), Some(&new)),
        Serving {
            commit: Some(old),
            pid: Some(5)
        }
    );
    // Nothing to go by: the installed build is what runs.
    assert_eq!(
        serving_backend((None, None), Some("junk".into()), None, Some(&new)),
        Serving {
            commit: Some(new),
            pid: None
        }
    );
}

#[test]
fn only_a_backend_that_is_still_there_is_stopped() {
    assert!(names_backend(
        "/Users/me/Applications/ZLO.app/Contents/MacOS/zlo-backend\n"
    ));
    assert!(names_backend("zlo-backend") && names_backend("zlo"));
    assert!(!names_backend("zlo-updater") && !names_backend("/usr/bin/vim") && !names_backend(""));

    let quick = Duration::from_millis(1);
    // Exited by itself (its window stopped it): left alone.
    assert!(!retire_backend_with(999_999_990, quick, quick, &|_| false));
    // Never this process, and never pid 0 or 1.
    assert!(!retire_backend_with(
        std::process::id(),
        quick,
        quick,
        &|_| true
    ));
    assert!(!retire_backend_with(1, quick, quick, &|_| true));
    // Still serving after its grace: stopped from here.
    let mut child = Command::new("sleep").arg("60").spawn().expect("sleep");
    let pid = child.id();
    let alive =
        |pid: u32| Path::new(&format!("/proc/{pid}")).exists() || cfg!(not(target_os = "linux"));
    assert!(retire_backend_with(pid, quick, quick, &alive));
    let status = child.wait().expect("reaped");
    assert!(!status.success(), "it was signalled: {status:?}");
}

#[path = "job_recovery_tests.rs"]
mod recovery_tests;
