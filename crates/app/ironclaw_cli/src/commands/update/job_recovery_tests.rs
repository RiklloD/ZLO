use super::*;
use crate::commands::update::recovery::Plan;
use ironclaw_product_contracts::self_update::ReleaseState;

#[test]
fn fallback_stages_the_pinned_source_only_on_request_and_stays_in_release_mode() {
    let r = repos();
    let home = tempfile::tempdir().expect("home");
    let paths = UpdatePaths::new(home.path());
    let host = RecordingHost::default();
    let mut log = tempfile::tempfile().expect("log");
    let mut record = RunRecord::running("Downloading");
    let settings = UpdateSettings::Release(ironclaw_config::ReleaseUpdateSettings {
        repo: ironclaw_config::DEFAULT_RELEASE_REPO.into(),
        tag: ironclaw_config::DEFAULT_RELEASE_TAG.into(),
        auto_download: true,
    });
    let repo = Checkout::open(&r.checkout).expect("checkout");
    let base = repo.head().expect("head");
    let tip = push_upstream(&r, &["new build"]);
    repo.fetch(&repo.tracking(None).expect("tracking"))
        .expect("fetch");
    let plan = Plan {
        upstream: tip.clone(),
        behind: 1,
        subjects: vec![],
        local_changes: 0,
        state: ReleaseState::Fallback,
        manifest: None,
        source: Some(SourceUpdateSettings {
            repo: r.checkout.clone(),
            branch: Some("main".into()),
            auto_download: false,
        }),
    };
    let mut input = JobInput {
        paths: &paths,
        settings: &settings,
        install: binary(),
        job: UpdateJob::Download,
        backend_pid: None,
        running_commit: Some(&base),
        installed_commit: Some(&base),
        run_id: None,
        expect: Some(UpdateCommit::new(tip.clone()).expect("target")),
    };
    let mut stage = |input: &JobInput<'_>| {
        stage::stage_and_finish(
            input,
            &host,
            &mut record,
            &mut log,
            &mut |_, _, _| Ok(()),
            &tip,
            Some(&plan),
        )
    };
    assert!(
        stage(&input).is_err(),
        "a background request never compiles locally"
    );
    assert!(host.builds.borrow().is_empty());
    input.expect = None;
    assert!(!stage(&input).expect("explicit update builds locally").1);
    assert_eq!(host.builds.borrow().len(), 1);
    assert!(host.installs.borrow().is_empty());
    let saved = records::read_staged(&paths)
        .expect("record")
        .expect("staged");
    assert_eq!(saved.origin, Some(records::origin(&settings)));
    assert_eq!(saved.commit, tip);
    assert_eq!(repo.head().expect("head"), base);
    let source = src(r.checkout.clone(), None);
    input.job = UpdateJob::Install;
    input.settings = &source;
    assert_eq!(
        run_job(input, &host, &mut |_| {})
            .expect("job")
            .expect("lock")
            .state,
        UpdateRunState::Failed
    );
    assert!(host.installs.borrow().is_empty());
}
