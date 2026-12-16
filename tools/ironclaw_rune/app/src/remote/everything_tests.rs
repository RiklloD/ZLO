//! `everything.rs`: the plan from what each computer says, the capsule,
//! the outcome, and whole runs over scripted machines.

use std::sync::Mutex;

use futures::future::BoxFuture;
use zlo_client::cli_updates::{CliAgentStatus, CliInstall, CliUpdateRun, CliVersionState};
use zlo_client::self_update::{
    AvailableUpdate, BuildInfo, StagedUpdate, UpdateMethod, UpdateRun, UpdateRunState, UpdateStatus,
};
use zlo_client::update_calls::UpdateCallError;

use super::*;

fn pending(n: u32) -> Pending {
    Pending {
        behind: n,
        from: Some("a".repeat(40)),
        to: "b".repeat(40),
        subjects: vec![],
    }
}

fn cli(id: &str, label: &str, state: CliVersionState, can_update: bool) -> CliAgentStatus {
    CliAgentStatus {
        agent: CliAgentId::new(id).unwrap(),
        label: label.into(),
        installed: true,
        version: Some("1.0.0".into()),
        latest: Some("2.0.0".into()),
        state,
        install: Some(if can_update {
            CliInstall::Native
        } else {
            CliInstall::Bundled
        }),
        update_command: can_update.then(|| format!("{id} update")),
        can_update,
        manual_reason: (!can_update)
            .then(|| "The copy inside the ChatGPT app; it updates with that app.".into()),
        blocked_reason: None,
        running_threads: 0,
        update: None,
    }
}

fn members() -> Vec<Member> {
    vec![
        Member {
            key: THIS_MAC.into(),
            label: "This Mac".into(),
        },
        Member {
            key: "box".into(),
            label: "Linux box".into(),
        },
        Member {
            key: "studio".into(),
            label: "Studio".into(),
        },
    ]
}

#[test]
fn the_plan_lists_each_computers_zlo_and_clis_and_why_anything_is_skipped() {
    let mut u = UpdatesState::default();
    u.rows
        .insert(THIS_MAC.into(), RowState::Downloaded(pending(3)));
    u.rows.insert("box".into(), RowState::Behind(pending(5)));
    // Studio never answered.
    let mut clis = HashMap::new();
    clis.insert(
        THIS_MAC.to_string(),
        CliRead::Known(CliUpdatesView {
            agents: vec![
                cli("claude_code", "Claude Code", CliVersionState::Behind, true),
                cli("codex", "Codex", CliVersionState::Behind, false),
                cli("antigravity", "Antigravity", CliVersionState::Current, true),
            ],
            checked_at: None,
        }),
    );
    clis.insert("box".to_string(), CliRead::TooOld);
    let running = HashMap::from([(THIS_MAC.to_string(), 2), ("box".to_string(), 1)]);
    let plan = super::plan(&members(), &u, &clis, &running);

    let keys: Vec<&str> = plan.rows.iter().map(|r| r.key.as_str()).collect();
    assert_eq!(keys, ["box", "studio", THIS_MAC], "This Mac last");
    let mac = &plan.rows[2];
    assert_eq!(mac.zlo, Some(ZloStep::Install(pending(3))));
    assert_eq!(mac.clis.len(), 1);
    assert_eq!(mac.clis[0].label, "Claude Code");
    assert_eq!(mac.clis[0].to.as_deref(), Some("2.0.0"));
    assert_eq!(mac.running, 2);
    assert_eq!(
        mac.skipped,
        ["Codex: The copy inside the ChatGPT app; it updates with that app."]
    );
    let linux = &plan.rows[0];
    assert_eq!(linux.zlo, Some(ZloStep::Download(pending(5))));
    assert_eq!(linux.skipped, ["its ZLO is too old to update CLIs"]);
    let studio = &plan.rows[1];
    assert!(!studio.updates_anything());
    assert_eq!(studio.skipped, ["not reachable"]);

    assert!(plan.has_updates());
    assert!(plan.restarts_this_mac());
    assert!(plan.is_more_than_this_mac());
    assert_eq!(plan.cli_count(), 1);
    assert_eq!(
        plan.summary(false).as_deref(),
        Some("Update this computer, 1 computer and 1 CLI")
    );

    // Only This Mac's own ZLO, nothing skipped: the plain two-step flow.
    let mut alone = UpdatesState::default();
    alone
        .rows
        .insert(THIS_MAC.into(), RowState::Behind(pending(1)));
    let only = super::plan(&members()[..1], &alone, &HashMap::new(), &HashMap::new());
    assert!(only.has_updates() && !only.is_more_than_this_mac());
    // An old backend updates in one go; states that say nothing new stay out.
    let mut old = UpdatesState::default();
    old.rows.insert("box".into(), RowState::Behind(pending(1)));
    old.no_download.insert("box".into());
    old.rows.insert("studio".into(), RowState::UpToDate);
    old.rows.insert(THIS_MAC.into(), RowState::LocalBuild(4));
    let p = super::plan(&members(), &old, &HashMap::new(), &HashMap::new());
    assert_eq!(p.rows[0].zlo, Some(ZloStep::OneGo(pending(1))));
    assert_eq!(p.rows.len(), 2, "an up-to-date computer is not listed");
    assert_eq!(
        p.rows[1].skipped,
        ["ZLO there was built with 4 changes of its own"]
    );
}

#[test]
fn sentences_name_every_combination() {
    assert_eq!(
        sentence("Update", true, 0, 0).as_deref(),
        Some("Update this computer")
    );
    assert_eq!(
        sentence("Update", false, 2, 3).as_deref(),
        Some("Update 2 computers and 3 CLIs")
    );
    assert_eq!(
        sentence("Updated", true, 1, 1).as_deref(),
        Some("Updated this computer, 1 computer and 1 CLI")
    );
    assert_eq!(sentence("Update", false, 0, 0), None);
    assert_eq!(elapsed(Duration::from_secs(30)), "<1m");
    assert_eq!(elapsed(Duration::from_secs(4 * 60)), "4m");
    assert_eq!(elapsed(Duration::from_secs(63 * 60)), "1h 3m");
}

fn run_of(statuses: &[(&str, MachineStatus, u64)], now: Instant) -> Run {
    Run {
        phase: Phase::Running,
        generation: 1,
        machines: statuses
            .iter()
            .map(|(key, status, ago)| RunMachine {
                key: key.to_string(),
                label: key.to_uppercase(),
                plan: PlanRow {
                    key: key.to_string(),
                    label: key.to_uppercase(),
                    zlo: None,
                    clis: vec![],
                    skipped: vec![],
                    running: 0,
                },
                status: status.clone(),
                since: now - Duration::from_secs(*ago),
                failures: vec![],
                clis_updated: 0,
                zlo_updated: false,
            })
            .collect(),
    }
}

#[test]
fn the_capsule_counts_flags_the_slow_one_and_offers_retry() {
    let now = Instant::now() + Duration::from_secs(3600);
    let run = run_of(
        &[
            ("box", MachineStatus::Clis, 10),
            (THIS_MAC, MachineStatus::Done, 5),
        ],
        now,
    );
    let c = capsule(&run, now);
    assert_eq!(c.label, "1 of 2 updated");
    assert_eq!(c.tone, Tone::Default);
    assert_eq!(c.action, None);

    let slow = run_of(&[("box", MachineStatus::Installing, 5 * 60)], now);
    let c = capsule(&slow, now);
    assert_eq!(c.tone, Tone::Slow);
    assert_eq!(c.label, "BOX");
    assert_eq!(c.slow, Some(("restarting".into(), "5m".into())));

    let mut failed = run_of(
        &[
            ("box", MachineStatus::Failed, 1),
            (THIS_MAC, MachineStatus::Done, 1),
        ],
        now,
    );
    failed.phase = Phase::Finished;
    let c = capsule(&failed, now);
    assert_eq!((c.tone, c.label.as_str()), (Tone::Failed, "BOX failed"));
    assert_eq!(c.action, Some(CapsuleAction::Retry));

    let mut counting = run_of(&[(THIS_MAC, MachineStatus::Waiting, 1)], now);
    counting.phase = Phase::Countdown {
        at: now + Duration::from_millis(4_200),
    };
    let c = capsule(&counting, now);
    assert_eq!(c.label, "Restart in 5s");
    assert_eq!(c.action, Some(CapsuleAction::Later));
}

#[test]
fn the_outcome_counts_what_went_through_and_lists_failures() {
    let now = Instant::now();
    let mut run = run_of(
        &[
            ("box", MachineStatus::Done, 1),
            (THIS_MAC, MachineStatus::Failed, 1),
        ],
        now,
    );
    run.machines[0].zlo_updated = true;
    run.machines[0].clis_updated = 2;
    run.machines[1].failures.push("Codex: disk full".into());
    let outcome = Outcome::of(&run);
    assert_eq!(outcome.title(), "Updated 1 computer and 2 CLIs");
    assert_eq!(outcome.failures, ["THIS-MAC: Codex: disk full"]);
    assert!(outcome.failed());
    let nothing = Outcome {
        this_mac: false,
        computers: 0,
        clis: 0,
        failures: vec!["x".into()],
    };
    assert_eq!(nothing.title(), "Update failed");
}

// ── whole runs over scripted machines ────────────────────────────────────

fn status(staged: Option<&str>) -> UpdateStatus {
    UpdateStatus {
        method: UpdateMethod::Source,
        current: BuildInfo {
            version: "1".into(),
            commit: Some("a".repeat(40)),
        },
        available: None,
        last_run: UpdateRun {
            state: UpdateRunState::Succeeded,
            id: Some("job".into()),
            job: UpdateJob::Download,
            started_at: None,
            finished_at: None,
            message: Some("Downloaded".into()),
            log_tail: String::new(),
        },
        can_enable: false,
        staged: staged.map(|c| StagedUpdate {
            commit: c.into(),
            staged_at: chrono::Utc::now(),
        }),
        local_changes: 0,
    }
}

/// A computer: its download leaves `staged`, its installs and CLI runs
/// succeed unless told otherwise; every call is logged.
struct Scripted {
    key: String,
    log: Arc<Mutex<Vec<String>>>,
    staged: Option<String>,
    cli_fails: bool,
    install_fails: bool,
    /// The download fails, leaving an older staged build in place.
    download_fails: bool,
    cli_view: Mutex<CliUpdatesView>,
}

impl Scripted {
    fn new(key: &str, log: &Arc<Mutex<Vec<String>>>) -> Self {
        Self {
            key: key.into(),
            log: log.clone(),
            staged: Some("c".repeat(40)),
            cli_fails: false,
            install_fails: false,
            download_fails: false,
            cli_view: Mutex::new(CliUpdatesView {
                agents: vec![cli(
                    "claude_code",
                    "Claude Code",
                    CliVersionState::Behind,
                    true,
                )],
                checked_at: None,
            }),
        }
    }

    fn note(&self, what: &str) {
        self.log
            .lock()
            .unwrap()
            .push(format!("{what}:{}", self.key));
    }
}

impl Machine for Scripted {
    fn key(&self) -> &str {
        &self.key
    }
    fn start(&self) -> BoxFuture<'_, Result<UpdateStatus, UpdateCallError>> {
        Box::pin(async { Err(UpdateCallError::TooOld) })
    }
    fn download(&self) -> BoxFuture<'_, Result<UpdateStatus, UpdateCallError>> {
        self.note("download");
        Box::pin(async {
            let mut s = status(None);
            s.last_run.state = UpdateRunState::Running;
            s.last_run.started_at = Some(chrono::Utc::now());
            Ok(s)
        })
    }
    fn install(
        &self,
        expect: Option<UpdateCommit>,
    ) -> BoxFuture<'_, Result<UpdateStatus, UpdateCallError>> {
        self.note(&format!(
            "install({})",
            expect
                .map(|c| c.as_str()[..1].to_string())
                .unwrap_or_default()
        ));
        let fails = self.install_fails;
        Box::pin(async move {
            let mut s = status(None);
            s.last_run.job = UpdateJob::Install;
            s.last_run.state = UpdateRunState::Running;
            s.last_run.started_at = Some(chrono::Utc::now());
            if fails {
                s.last_run.message = Some("disk full".into());
            }
            Ok(s)
        })
    }
    fn status(&self) -> BoxFuture<'_, Result<UpdateStatus, UpdateCallError>> {
        let staged = self.staged.clone();
        let fails = self.install_fails;
        let download_fails = self.download_fails;
        let installing = self
            .log
            .lock()
            .unwrap()
            .iter()
            .any(|l| l.starts_with("install") && l.ends_with(&format!(":{}", self.key)));
        Box::pin(async move {
            let mut s = status(staged.as_deref());
            // The job a client follows started after it asked.
            s.last_run.started_at = Some(chrono::Utc::now());
            if download_fails && !installing {
                s.last_run.state = UpdateRunState::Failed;
                s.last_run.message = Some("build failed".into());
            }
            if installing {
                s.last_run.job = UpdateJob::Install;
                s.last_run.state = if fails {
                    UpdateRunState::Failed
                } else {
                    UpdateRunState::Succeeded
                };
                if fails {
                    s.last_run.message = Some("disk full".into());
                }
            }
            Ok(s)
        })
    }
    fn check(&self) -> BoxFuture<'_, Result<UpdateStatus, UpdateCallError>> {
        Box::pin(async { Ok(status(None)) })
    }
    fn enable(&self) -> BoxFuture<'_, Result<UpdateStatus, UpdateCallError>> {
        Box::pin(async { Err(UpdateCallError::TooOld) })
    }
    fn disable(&self) -> BoxFuture<'_, Result<UpdateStatus, UpdateCallError>> {
        Box::pin(async { Err(UpdateCallError::TooOld) })
    }
    fn cli_status(&self) -> BoxFuture<'_, Result<CliUpdatesView, CliCallError>> {
        let view = self.cli_view.lock().unwrap().clone();
        Box::pin(async move { Ok(view) })
    }
    fn cli_start(&self, agent: CliAgentId) -> BoxFuture<'_, Result<CliUpdatesView, CliCallError>> {
        self.note(&format!("cli({agent})"));
        let mut view = self.cli_view.lock().unwrap();
        for a in &mut view.agents {
            if a.agent == agent {
                a.update = Some(CliUpdateRun {
                    id: "run-1".into(),
                    phase: if self.cli_fails {
                        CliUpdatePhase::Failed
                    } else {
                        CliUpdatePhase::Succeeded
                    },
                    started_at: chrono::Utc::now(),
                    finished_at: None,
                    message: if self.cli_fails {
                        "claude update exited with code 1: Error: offline".into()
                    } else {
                        "Updated to 2.0.0.".into()
                    },
                    from_version: None,
                    to_version: None,
                    output: None,
                });
            }
        }
        let answer = view.clone();
        Box::pin(async move { Ok(answer) })
    }
}

fn quick() -> Timing {
    Timing {
        poll_every: Duration::from_millis(5),
        give_up_after: Duration::from_secs(5),
    }
}

fn row(key: &str, zlo: Option<ZloStep>, with_cli: bool) -> PlanRow {
    PlanRow {
        key: key.into(),
        label: key.to_uppercase(),
        zlo,
        clis: if with_cli {
            vec![PlannedCli {
                id: CliAgentId::new("claude_code").unwrap(),
                label: "Claude Code".into(),
                from: Some("1.0.0".into()),
                to: Some("2.0.0".into()),
                running: 0,
            }]
        } else {
            vec![]
        },
        skipped: vec![],
        running: 0,
    }
}

/// A run over `parts`, with the run kept in a mutex the way `State` keeps it.
async fn run(parts: Vec<(Arc<dyn Machine>, PlanRow)>) -> (Run, Option<Task>) {
    let shared = Arc::new(Mutex::new(Run {
        phase: Phase::Running,
        generation: 1,
        machines: parts.iter().map(|(_, row)| new_machine(row)).collect(),
    }));
    let note: Note = {
        let shared = shared.clone();
        Arc::new(move |change| change(&mut shared.lock().unwrap()))
    };
    let report: updates::Report = Arc::new(|_, _| {});
    let this_mac = run_parts(
        parts
            .into_iter()
            .map(|(machine, row)| Part { machine, row })
            .collect(),
        report,
        note,
        quick(),
    )
    .await;
    let run = shared.lock().unwrap().clone();
    (run, this_mac)
}

/// The whole order: every computer's CLIs and download at once; each other
/// computer installs its own staged build once both are done; This Mac's
/// install is handed back (it restarts ZLO, after the countdown).
#[tokio::test]
async fn a_run_updates_clis_and_downloads_then_installs_others_and_leaves_this_mac_last() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let linux: Arc<dyn Machine> = Arc::new(Scripted::new("box", &log));
    let mac: Arc<dyn Machine> = Arc::new(Scripted::new(THIS_MAC, &log));
    let (run, this_mac) = run(vec![
        (linux, row("box", Some(ZloStep::Download(pending(2))), true)),
        (
            mac,
            row(THIS_MAC, Some(ZloStep::Download(pending(2))), true),
        ),
    ])
    .await;
    let linux = run.machines.iter().find(|m| m.key == "box").unwrap();
    assert_eq!(linux.status, MachineStatus::Done, "{linux:?}");
    assert!(linux.zlo_updated);
    assert_eq!(linux.clis_updated, 1);
    let mac = run.machines.iter().find(|m| m.key == THIS_MAC).unwrap();
    assert_eq!(
        mac.status,
        MachineStatus::Waiting,
        "This Mac waits to restart"
    );
    assert_eq!(mac.clis_updated, 1);
    let task = this_mac.expect("This Mac's install is handed back");
    assert_eq!(task.job, UpdateJob::Install);
    assert_eq!(
        task.expect.unwrap().as_str(),
        "c".repeat(40),
        "the staged build"
    );
    let log = log.lock().unwrap().clone();
    assert!(log.contains(&"install(c):box".to_string()), "{log:?}");
    assert!(
        !log.iter()
            .any(|l| l.ends_with(THIS_MAC) && l.starts_with("install"))
    );
    // The other computer installs only after its CLI and its download.
    let at = |what: &str| log.iter().position(|l| l == what).unwrap();
    assert!(at("cli(claude_code):box") < at("install(c):box"));
    assert!(at("download:box") < at("install(c):box"));
}

/// A CLI that fails and an install that fails both fail the computer, each
/// with its own line; a computer with nothing left to install settles done.
#[tokio::test]
async fn failures_are_kept_per_computer_with_what_went_wrong() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut broken = Scripted::new("box", &log);
    broken.cli_fails = true;
    broken.install_fails = true;
    let only_clis: Arc<dyn Machine> = Arc::new(Scripted::new("studio", &log));
    let (run, this_mac) = run(vec![
        (
            Arc::new(broken),
            row("box", Some(ZloStep::Install(pending(1))), true),
        ),
        (only_clis, row("studio", None, true)),
    ])
    .await;
    assert!(this_mac.is_none());
    let linux = run.machines.iter().find(|m| m.key == "box").unwrap();
    assert_eq!(linux.status, MachineStatus::Failed);
    assert_eq!(
        linux.failures,
        [
            "Claude Code: claude update exited with code 1: Error: offline".to_string(),
            "ZLO: disk full".to_string()
        ]
    );
    assert!(!linux.zlo_updated);
    let studio = run.machines.iter().find(|m| m.key == "studio").unwrap();
    assert_eq!(studio.status, MachineStatus::Done);
    assert_eq!(studio.clis_updated, 1);
    let outcome = Outcome::of(&run);
    assert_eq!(outcome.title(), "Updated 1 CLI");
    assert_eq!(outcome.failures.len(), 2);
}

/// A download that fails never installs the older build it left staged:
/// the computer fails with the download's reason and nothing is installed.
#[tokio::test]
async fn a_failed_download_never_installs_an_older_staged_build() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut stale = Scripted::new("box", &log);
    stale.download_fails = true;
    let (run, this_mac) = run(vec![(
        Arc::new(stale),
        row("box", Some(ZloStep::Download(pending(2))), false),
    )])
    .await;
    assert!(this_mac.is_none());
    let m = run.machines.iter().find(|m| m.key == "box").unwrap();
    assert_eq!(m.status, MachineStatus::Failed);
    assert_eq!(m.failures, ["ZLO: build failed".to_string()]);
    assert!(
        !log.lock().unwrap().iter().any(|l| l.starts_with("install")),
        "{:?}",
        log.lock().unwrap()
    );
}

/// Retry keeps a failed computer's ZLO step (a failed row no longer offers
/// one) with the CLIs it still offers; one whose ZLO went through gets only
/// its CLIs, and one with nothing left gets nothing.
#[test]
fn retry_keeps_the_zlo_step_that_did_not_go_through() {
    let failed = |zlo_updated: bool| RunMachine {
        key: "box".into(),
        label: "Box".into(),
        plan: row("box", Some(ZloStep::Download(pending(2))), false),
        status: MachineStatus::Failed,
        since: Instant::now(),
        failures: vec!["ZLO: build failed".into()],
        clis_updated: 0,
        zlo_updated,
    };
    // Nothing in the plan now (its row reads failed): the old step again.
    let again = retry_row(&failed(false), None).expect("a retry");
    assert_eq!(again.zlo, Some(ZloStep::Download(pending(2))));
    // What it offers now wins (downloaded since: install it).
    let now = row("box", Some(ZloStep::Install(pending(2))), true);
    let again = retry_row(&failed(false), Some(&now)).expect("a retry");
    assert_eq!(again.zlo, Some(ZloStep::Install(pending(2))));
    assert_eq!(again.clis.len(), 1);
    // ZLO went through; only a CLI failed and none is offered any more.
    assert_eq!(retry_row(&failed(true), None), None);
}

/// Another computer failing never counts This Mac down to a restart (that
/// would lose the failure and its Retry): the run holds This Mac's install.
#[test]
fn a_failed_computer_holds_this_macs_restart_instead_of_counting_down() {
    let now = Instant::now();
    let install = Task {
        job: UpdateJob::Install,
        expect: UpdateCommit::new("c".repeat(40)).ok(),
    };
    let ok = run_of(
        &[
            ("box", MachineStatus::Done, 1),
            (THIS_MAC, MachineStatus::Waiting, 1),
        ],
        now,
    );
    assert_eq!(
        next_step(&ok, Some(install.clone())),
        NextStep::Countdown(install.clone())
    );
    let failed = run_of(
        &[
            ("box", MachineStatus::Failed, 1),
            ("studio", MachineStatus::Done, 1),
            (THIS_MAC, MachineStatus::Waiting, 1),
        ],
        now,
    );
    assert_eq!(
        next_step(&failed, Some(install.clone())),
        NextStep::Hold(install.clone())
    );
    // Others still going, or nothing to install here: no countdown either.
    let going = run_of(
        &[
            ("box", MachineStatus::Installing, 1),
            (THIS_MAC, MachineStatus::Waiting, 1),
        ],
        now,
    );
    assert_eq!(next_step(&going, Some(install.clone())), NextStep::Finish);
    assert_eq!(next_step(&failed, None), NextStep::Finish);

    // Held: the capsule shows the failure with Retry, and the run no
    // longer counts as running (nothing does while it waits).
    let mut held = failed;
    held.phase = Phase::Held {
        task: install.clone(),
    };
    let c = capsule(&held, now);
    assert_eq!((c.tone, c.label.as_str()), (Tone::Failed, "BOX failed"));
    assert_eq!(c.action, Some(CapsuleAction::Retry));
}

/// Retry from a held run re-runs only the failed computers, plus This
/// Mac's held install (so it counts down once they went through); the
/// computers that went through are left alone.
#[test]
fn retry_from_a_held_run_reruns_the_failed_ones_and_this_macs_install() {
    let now = Instant::now();
    let mut run = run_of(
        &[
            ("box", MachineStatus::Failed, 1),
            ("studio", MachineStatus::Done, 1),
            (THIS_MAC, MachineStatus::Waiting, 1),
        ],
        now,
    );
    run.machines[0].plan.zlo = Some(ZloStep::Download(pending(2)));
    run.machines[2].plan.zlo = Some(ZloStep::Download(pending(2)));
    run.phase = Phase::Held {
        task: Task {
            job: UpdateJob::Install,
            expect: UpdateCommit::new("c".repeat(40)).ok(),
        },
    };
    let rows = retry_rows(&run, &[]);
    let keys: Vec<&str> = rows.iter().map(|r| r.key.as_str()).collect();
    assert_eq!(keys, ["box", THIS_MAC]);
    assert_eq!(rows[0].zlo, Some(ZloStep::Download(pending(2))));
    match &rows[1].zlo {
        Some(ZloStep::Install(p)) => assert_eq!(p.to, "c".repeat(40)),
        other => panic!("This Mac installs its held build, got {other:?}"),
    }
    // A finished run retries only the failed ones.
    run.phase = Phase::Finished;
    let keys: Vec<String> = retry_rows(&run, &[]).into_iter().map(|r| r.key).collect();
    assert_eq!(keys, ["box"]);
}

/// Clicking `×` on a held capsule closes it in one click (without leaving a
/// Finished capsule behind), and Retry while `updates.busy()` never drops
/// `Phase::Held` prematurely.
#[test]
fn held_run_dismiss_clears_in_one_click_and_busy_retry_preserves_held() {
    let now = Instant::now();
    let held_run = || {
        let mut run = run_of(
            &[
                ("box", MachineStatus::Failed, 1),
                (THIS_MAC, MachineStatus::Waiting, 1),
            ],
            now,
        );
        run.machines[0].plan.zlo = Some(ZloStep::Download(pending(2)));
        run.machines[1].plan.zlo = Some(ZloStep::Download(pending(2)));
        run.phase = Phase::Held {
            task: Task {
                job: UpdateJob::Install,
                expect: UpdateCommit::new("c".repeat(40)).ok(),
            },
        };
        run
    };

    fn no_init() -> State {
        unreachable!("the state is built by the test")
    }
    let app = rune::App::new(rune::AppSpec::new(
        "ZLO test",
        (1280., 820.),
        no_init,
        crate::view,
    ));
    let mut s = State::new(crate::jobs::Rt::new(app.handle()));
    s.remote.everything.run = Some(held_run());
    s.remote.updates.updating = true;
    retry(&mut s);
    assert!(
        matches!(
            s.remote.everything.run.as_ref().map(|r| &r.phase),
            Some(Phase::Held { .. })
        ),
        "busy retry must keep Phase::Held so This Mac's install is not dropped"
    );

    s.remote.updates.updating = false;
    dismiss(&mut s);
    assert!(s.remote.everything.run.is_none());
    assert!(!s.remote.updates.failed_run);
}

// ── "Update all" opening checks stale computers again ───────────────────

/// The live case: This Mac had just seen 9 new changes while Fedora had
/// not polled yet, so the dialog showed "fedora: —" and Update skipped
/// Fedora's ZLO. Opening the dialog checks Fedora again, once, and its
/// answer puts it in the plan.
#[tokio::test]
async fn opening_update_all_checks_a_computer_that_has_not_seen_the_new_commit() {
    let keys: Vec<String> = vec![THIS_MAC.into(), "fedora".into()];
    let now = Instant::now();
    let mut u = UpdatesState::default();
    u.rows.insert(THIS_MAC.into(), RowState::Behind(pending(9)));
    u.rows.insert("fedora".into(), RowState::UpToDate);
    u.checked_at.insert(THIS_MAC.into(), now);
    u.checked_at.insert("fedora".into(), now);

    // Both answered just now, but Fedora lags the commit This Mac offers.
    assert_eq!(
        updates::stale_keys(&u, &keys, now),
        vec!["fedora".to_string()]
    );
    let started = u.begin_refresh(&keys, now);
    assert_eq!(started, vec!["fedora".to_string()]);
    assert!(u.refreshing.contains("fedora"));
    // Opening it again while that check is on the way starts none.
    assert!(u.begin_refresh(&keys, now).is_empty());

    // The row says so while it is checked.
    let members = vec![
        Member {
            key: "fedora".into(),
            label: "fedora".into(),
        },
        Member {
            key: THIS_MAC.into(),
            label: "This Mac".into(),
        },
    ];
    let before = plan(&members, &u, &HashMap::new(), &HashMap::new());
    assert!(
        before
            .rows
            .iter()
            .all(|r| r.key != "fedora" || r.zlo.is_none())
    );

    // Fedora's backend now sees the commit: the check answers through the
    // fake machine and the row joins the plan.
    let log = Arc::new(Mutex::new(Vec::new()));
    struct Sees(Scripted, Arc<Mutex<Vec<String>>>);
    impl Machine for Sees {
        fn key(&self) -> &str {
            self.0.key()
        }
        fn start(&self) -> BoxFuture<'_, Result<UpdateStatus, UpdateCallError>> {
            self.0.start()
        }
        fn download(&self) -> BoxFuture<'_, Result<UpdateStatus, UpdateCallError>> {
            self.0.download()
        }
        fn install(
            &self,
            expect: Option<UpdateCommit>,
        ) -> BoxFuture<'_, Result<UpdateStatus, UpdateCallError>> {
            self.0.install(expect)
        }
        fn status(&self) -> BoxFuture<'_, Result<UpdateStatus, UpdateCallError>> {
            self.0.status()
        }
        fn check(&self) -> BoxFuture<'_, Result<UpdateStatus, UpdateCallError>> {
            self.1.lock().unwrap().push(format!("check:{}", self.0.key));
            Box::pin(async {
                let mut st = status(None);
                st.available = Some(AvailableUpdate {
                    commit: "b".repeat(40),
                    behind: 9,
                    subjects: vec![],
                    checked_at: chrono::Utc::now(),
                });
                Ok(st)
            })
        }
        fn enable(&self) -> BoxFuture<'_, Result<UpdateStatus, UpdateCallError>> {
            self.0.enable()
        }
        fn disable(&self) -> BoxFuture<'_, Result<UpdateStatus, UpdateCallError>> {
            self.0.disable()
        }
    }
    let fedora: Arc<dyn Machine> = Arc::new(Sees(Scripted::new("fedora", &log), log.clone()));
    let answers = Arc::new(Mutex::new(Vec::new()));
    let sink = answers.clone();
    updates::check_each(
        vec![fedora],
        Arc::new(move |key, result| sink.lock().unwrap().push((key, result))),
    )
    .await;
    assert_eq!(*log.lock().unwrap(), vec!["check:fedora".to_string()]);
    let (key, result) = answers.lock().unwrap().pop().unwrap();
    let later = now + Duration::from_secs(1);
    let row = u
        .refreshed(&key, result.as_ref(), later)
        .expect("a new row");
    assert!(matches!(&row, RowState::Behind(p) if p.behind == 9));
    u.rows.insert(key, row);
    assert!(u.refreshing.is_empty());
    assert_eq!(u.checked_at.get("fedora"), Some(&later));

    let after = plan(&members, &u, &HashMap::new(), &HashMap::new());
    let fedora_row = after.rows.iter().find(|r| r.key == "fedora").unwrap();
    assert!(matches!(fedora_row.zlo, Some(ZloStep::Download(_))));
    // Caught up and fresh: nothing is stale now.
    assert!(updates::stale_keys(&u, &keys, later).is_empty());
}

#[test]
fn a_stale_check_waits_for_age_and_leaves_busy_rows_alone() {
    let keys: Vec<String> = vec![THIS_MAC.into(), "box".into(), "studio".into()];
    let now = Instant::now();
    let mut u = UpdatesState::default();
    u.rows.insert(THIS_MAC.into(), RowState::UpToDate);
    u.rows.insert("box".into(), RowState::UpToDate);
    u.rows
        .insert("studio".into(), RowState::Downloading("fetching".into()));
    // Never checked from here: worth checking (a downloading one is not).
    assert_eq!(
        updates::stale_keys(&u, &keys, now),
        vec![THIS_MAC.to_string(), "box".to_string()]
    );
    for key in &keys {
        u.checked_at.insert(key.clone(), now);
    }
    // All agree and fresh: nothing to do.
    assert!(updates::stale_keys(&u, &keys, now).is_empty());
    // Older than FRESH_FOR: checked again.
    let later = now + updates::FRESH_FOR;
    assert_eq!(
        updates::stale_keys(&u, &keys, later),
        vec![THIS_MAC.to_string(), "box".to_string()]
    );
    // An unreachable answer leaves the row and its age, and frees the key.
    u.refreshing.insert("box".into());
    assert_eq!(
        u.refreshed("box", Err(&UpdateCallError::Running), later),
        None
    );
    assert!(!u.refreshing.contains("box"));
    assert_eq!(u.checked_at.get("box"), Some(&now));
    // A run that started meanwhile wins over the answer and does not stamp checked_at.
    u.refreshing.insert("box".into());
    u.fleet_run = true;
    assert_eq!(u.refreshed("box", Ok(&status(None)), later), None);
    assert!(!u.refreshing.contains("box"));
    assert_eq!(u.checked_at.get("box"), Some(&now));
}
