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

    fn restart(&self, _kind: &InstallKind) -> anyhow::Result<Restarted> {
        Ok(self.restarted.unwrap_or(Restarted::No))
    }
}

fn binary() -> InstallKind {
    InstallKind::Binary {
        target: PathBuf::from("/opt/ironclaw/bin/ironclaw"),
    }
}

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
        std::fs::canonicalize(macos.join("zlo-backend")).expect("canonical")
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
    let settings = SourceUpdateSettings {
        repo: r.checkout.clone(),
        branch: None,
    };
    let host = RecordingHost {
        restarted: Some(Restarted::Service),
        ..Default::default()
    };
    let mut steps = Vec::new();
    let record = run_job(
        JobInput {
            job: UpdateJob::Update,
            claim: records::Claim::Unreserved,
            expect: None,
            paths: &paths,
            settings: &settings,
            running_commit: Some(&built),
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

#[test]
fn a_download_builds_without_installing_and_install_swaps_it_in() {
    let r = repos();
    let built = super::super::git::tests::sh(&r.checkout, &["rev-parse", "HEAD"]);
    let tip = push_upstream(&r, &["New feature"]);
    let home = tempfile::tempdir().expect("home");
    let paths = UpdatePaths::new(home.path());
    let settings = SourceUpdateSettings {
        repo: r.checkout.clone(),
        branch: None,
    };
    let host = RecordingHost {
        restarted: Some(Restarted::ByZlo),
        ..Default::default()
    };
    let run = |job: UpdateJob| {
        run_job(
            JobInput {
                job,
                claim: records::Claim::Unreserved,
                expect: None,
                paths: &paths,
                settings: &settings,
                running_commit: Some(&built),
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
            claim: records::Claim::Unreserved,
            expect: Some(other),
            paths: &paths,
            settings: &settings,
            running_commit: Some(&built),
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
    let settings = SourceUpdateSettings {
        repo: r.checkout.clone(),
        branch: None,
    };
    fn download<'a>(
        paths: &'a UpdatePaths,
        settings: &'a SourceUpdateSettings,
        running: &'a str,
    ) -> JobInput<'a> {
        JobInput {
            job: UpdateJob::Download,
            claim: records::Claim::Unreserved,
            expect: None,
            paths,
            settings,
            running_commit: Some(running),
            install: binary(),
        }
    }
    let input = |running| download(&paths, &settings, running);
    // An older staged build is replaced, not kept, when the build fails.
    std::fs::create_dir_all(paths.staged_dir()).expect("dir");
    records::write_staged(
        &paths,
        &StagedRecord {
            commit: "c".repeat(40),
            staged_at: chrono::Utc::now(),
            base: None,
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
    let settings = SourceUpdateSettings {
        repo: r.checkout.clone(),
        branch: None,
    };
    // Downloaded over A; then C got installed some other way.
    std::fs::create_dir_all(paths.staged_dir()).expect("dir");
    records::write_staged(
        &paths,
        &StagedRecord {
            commit: "b".repeat(40),
            staged_at: chrono::Utc::now(),
            base: Some("a".repeat(40)),
        },
    )
    .expect("staged");
    let host = RecordingHost::default();
    let running = "c".repeat(40);
    let refused = run_job(
        JobInput {
            job: UpdateJob::Install,
            claim: records::Claim::Unreserved,
            expect: None,
            paths: &paths,
            settings: &settings,
            running_commit: Some(&running),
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
    let settings = SourceUpdateSettings {
        repo: r.checkout.clone(),
        branch: None,
    };
    let records::Reservation::Reserved(reserved) =
        records::reserve(&paths, UpdateJob::Download).expect("reserve")
    else {
        panic!("reserved");
    };
    let run = |claim: records::Claim| {
        run_job(
            JobInput {
                job: UpdateJob::Download,
                claim,
                expect: None,
                paths: &paths,
                settings: &settings,
                running_commit: Some(&head),
                install: binary(),
            },
            &RecordingHost::default(),
            &mut |_| {},
        )
        .expect("runs")
    };
    // While the reservation stands, only its own job runs: not the CLI's
    // own run, not a job told another id.
    assert_eq!(
        run(records::Claim::Unreserved),
        Err(JobRefused::AlreadyRunning)
    );
    assert_eq!(
        run(records::Claim::Reserved("someone-else".into())),
        Err(JobRefused::AlreadyRunning)
    );
    let done = run(records::Claim::Reserved(reserved.clone())).expect("its own");
    assert_eq!(done.id.as_deref(), Some(reserved.as_str()));
    assert_eq!(
        records::last_run(&paths, false, chrono::Utc::now())
            .expect("view")
            .id
            .as_deref(),
        Some(reserved.as_str()),
        "the wire names it"
    );
    // Its reservation spent, a late copy of it does not run again.
    assert_eq!(
        run(records::Claim::Reserved(reserved.clone())),
        Err(JobRefused::AlreadyRunning)
    );
    // A job nobody reserved gets one of its own.
    let unreserved = run(records::Claim::Unreserved).expect("free now");
    assert!(unreserved.id.is_some());
    assert_ne!(unreserved.id.as_deref(), Some(reserved.as_str()));
    // A job started without its id takes a fresh reservation of its kind
    // only when its launcher marked it so; a modern one needs its id.
    let records::Reservation::Reserved(modern) =
        records::reserve(&paths, UpdateJob::Download).expect("reserve")
    else {
        panic!("reserved");
    };
    assert_eq!(
        run(records::Claim::Legacy),
        Err(JobRefused::AlreadyRunning),
        "a modern reservation is never taken by kind"
    );
    records::mark_legacy(&paths, &modern).expect("mark");
    let legacy = run(records::Claim::Legacy).expect("legacy");
    assert_eq!(legacy.id.as_deref(), Some(modern.as_str()));
    // The kind must match too: a reserved id of another kind is refused.
    let records::Reservation::Reserved(other) =
        records::reserve(&paths, UpdateJob::Update).expect("reserve")
    else {
        panic!("reserved");
    };
    assert_eq!(
        run(records::Claim::Reserved(other)),
        Err(JobRefused::AlreadyRunning),
        "a download never runs on a whole update's reservation"
    );
}

#[test]
fn builds_run_in_a_pinned_worktree_the_checkout_cannot_touch() {
    let r = repos();
    let built = super::super::git::tests::sh(&r.checkout, &["rev-parse", "HEAD"]);
    let tip = push_upstream(&r, &["New feature"]);
    let home = tempfile::tempdir().expect("home");
    let paths = UpdatePaths::new(home.path());
    let settings = SourceUpdateSettings {
        repo: r.checkout.clone(),
        branch: None,
    };
    let download = |host: &RecordingHost| {
        run_job(
            JobInput {
                job: UpdateJob::Download,
                claim: records::Claim::Unreserved,
                expect: None,
                paths: &paths,
                settings: &settings,
                running_commit: Some(&built),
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
    assert_eq!(*host.built_in.borrow(), vec![paths.build_dir()]);
    assert_eq!(
        super::super::git::tests::sh(&paths.build_dir(), &["rev-parse", "HEAD"]),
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
        std::fs::read_to_string(paths.build_dir().join("README")).expect("read"),
        "one\n"
    );
    super::super::git::tests::sh(&r.checkout, &["checkout", "--", "README"]);
    // The build tree itself changed under the build: not recorded.
    records::clear_staged(&paths).expect("clear");
    let tampering = RecordingHost {
        tamper: Some(paths.build_dir().join("README")),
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
    let settings = SourceUpdateSettings {
        repo: r.checkout.clone(),
        branch: None,
    };
    let host = RecordingHost::default();
    let record = run_job(
        JobInput {
            job: UpdateJob::Update,
            claim: records::Claim::Unreserved,
            expect: None,
            paths: &paths,
            settings: &settings,
            running_commit: Some(&head),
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
    std::fs::create_dir_all(r.other.join("tools/ironclaw_rune/app")).expect("dirs");
    let tip = commit(
        &r.other,
        "tools/ironclaw_rune/app/main.rs",
        "app\n",
        "App only",
    );
    super::super::git::tests::sh(&r.other, &["push", "-q", "origin", "main"]);
    let home = tempfile::tempdir().expect("home");
    let paths = UpdatePaths::new(home.path());
    let settings = SourceUpdateSettings {
        repo: r.checkout.clone(),
        branch: None,
    };
    let run = |install: InstallKind, host: &RecordingHost| {
        run_job(
            JobInput {
                job: UpdateJob::Update,
                claim: records::Claim::Unreserved,
                expect: None,
                paths: &paths,
                settings: &settings,
                running_commit: Some(&built),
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
}

#[test]
fn refusals_and_build_failures_are_recorded_as_failed() {
    let r = repos();
    push_upstream(&r, &["Upstream"]);
    commit(&r.checkout, "mine.txt", "x", "Local");
    let home = tempfile::tempdir().expect("home");
    let paths = UpdatePaths::new(home.path());
    let settings = SourceUpdateSettings {
        repo: r.checkout.clone(),
        branch: None,
    };
    let host = RecordingHost::default();
    let input = || JobInput {
        job: UpdateJob::Update,
        claim: records::Claim::Unreserved,
        expect: None,
        paths: &paths,
        settings: &settings,
        running_commit: None,
        install: binary(),
    };
    let diverged = run_job(input(), &host, &mut |_| {})
        .expect("runs")
        .expect("not locked");
    assert_eq!(diverged.state, UpdateRunState::Failed);
    assert!(
        diverged.message.expect("message").contains("fast-forward"),
        "the diverged refusal is the message"
    );
    assert!(host.builds.borrow().is_empty(), "nothing built");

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
        records::log_tail(&paths)
            .expect("tail")
            .contains("exit status: 101")
    );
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
    let settings = SourceUpdateSettings {
        repo: r.checkout.clone(),
        branch: None,
    };
    let record = run_job(
        JobInput {
            job: UpdateJob::Update,
            claim: records::Claim::Unreserved,
            expect: None,
            paths: &paths,
            settings: &settings,
            running_commit: Some(&head),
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
    let settings = SourceUpdateSettings {
        repo: r.checkout.clone(),
        branch: None,
    };
    let host = RecordingHost::default();
    let refused = run_job(
        JobInput {
            job: UpdateJob::Update,
            claim: records::Claim::Unreserved,
            expect: None,
            paths: &paths,
            settings: &settings,
            running_commit: None,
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

#[test]
fn the_quit_walk_stops_at_the_updater_so_the_zlo_above_it_quits() {
    let running =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../tools/ironclaw_rune/running.sh");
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

#[test]
fn the_kept_updater_stays_the_running_build_after_an_install() {
    let home = tempfile::tempdir().expect("home");
    let paths = UpdatePaths::new(home.path());
    let bin = home.path().join("bin");
    std::fs::create_dir_all(&bin).expect("bin");
    let installed = bin.join("zlo");
    std::fs::write(&installed, b"running build").expect("installed");
    std::fs::create_dir_all(paths.dir()).expect("dir");
    // A backend long gone (no such pid), and one still running (this test's
    // parent, alive for as long as the test runs).
    let gone = paths.dir().join(format!("zlo-updater-{}", u32::MAX - 1));
    std::fs::write(&gone, b"an earlier backend's").expect("old");
    let live = paths.dir().join(format!(
        "zlo-updater-{}",
        std::os::unix::process::parent_id()
    ));
    std::fs::write(&live, b"a running backend's").expect("live");
    let kept = keep_updater(&paths, &installed).expect("kept");
    assert!(!gone.exists(), "a gone backend's goes");
    assert!(live.exists(), "a running backend's stays");
    // An install (or a rollback) swaps another file in.
    let next = bin.join("zlo.next");
    std::fs::write(&next, b"another build").expect("next");
    std::fs::rename(&next, &installed).expect("swap");
    assert_eq!(std::fs::read(&kept).expect("kept"), b"running build");
    // Jobs start from it, not from what is installed now; without it
    // (it could not be kept), from a copy of the installed one.
    let (updater, own) = updater_for(&paths, &installed, Some(&kept)).expect("updater");
    assert_eq!(std::fs::read(updater).expect("read"), b"running build");
    assert!(own, "its own: --expect may go to it");
    let (fallback, own) = updater_for(&paths, &installed, None).expect("updater");
    assert_eq!(std::fs::read(fallback).expect("read"), b"another build");
    assert!(!own, "maybe older: no --expect");
}

#[test]
fn a_download_or_install_never_runs_on_an_updater_that_may_be_older() {
    let home = tempfile::tempdir().expect("home");
    let paths = UpdatePaths::new(home.path());
    let installed = home.path().join("zlo");
    std::fs::write(&installed, b"whatever is installed").expect("installed");
    let commit = UpdateCommit::new("b".repeat(40)).expect("commit");
    for job in [UpdateJob::Download, UpdateJob::Install] {
        let refused = spawn_detached(
            JobOrder {
                job,
                expect: Some(&commit),
                run_id: Some("run-1"),
            },
            &paths,
            &installed,
            None,
            home.path(),
        )
        .expect_err("no kept updater");
        assert!(
            refused.downcast_ref::<NeedsRestart>().is_some(),
            "{refused}"
        );
        assert!(refused.to_string().contains("Restart ZLO"), "{refused}");
        assert!(!paths.updater_binary().exists(), "nothing was copied");
    }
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
