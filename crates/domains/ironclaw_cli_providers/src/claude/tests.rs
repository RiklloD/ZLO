//! The driver's unit tests, and the seams they hold a turn by.

use std::path::{Path, PathBuf};
use std::sync::Arc;
#[cfg(unix)]
use std::time::Duration;

#[cfg(unix)]
use ironclaw_orchestrator::runtime::TurnEndStatus;
use ironclaw_orchestrator::runtime::{TurnAdmission, TurnRuntime};

use super::{
    ClaudeCliConfig, ClaudeCliRuntime, SECOND_ACCOUNT_DIR, SkillListing, autocompact_setting,
    default_accounts, thinking,
};
use crate::skill_listing::CliSkillUsage;
use crate::slot::PrepGate;
#[cfg(unix)]
use crate::slot::test_support::finished;
use crate::slot::test_support::{Recorder, marker_host, stop_before_launch, thread_and_input};

/// Test seams of one runtime.
#[derive(Default)]
pub(super) struct Seams {
    /// Holds a turn between admission and the CLI's launch.
    pub(super) prep_gate: Option<Arc<PrepGate>>,
    /// The turn's task panics at the CLI's first output line.
    pub(super) fault_on_output: bool,
}

fn runtime(dir: &Path, binary: PathBuf, recorder: &Arc<Recorder>) -> ClaudeCliRuntime {
    let config = ClaudeCliConfig {
        runtime_id: "claude-cli".into(),
        display_name: "Claude CLI".into(),
        binary,
        config_dir: None,
        work_dir: dir.join("work"),
        login_file: dir.join(".claude.json"),
        projects_dir: dir.join("projects"),
        usage_file: None,
        autocompact: None,
        artifacts: false,
        skills: SkillListing {
            usage: CliSkillUsage::default(),
            legacy_state_file: None,
        },
    };
    let mut rt = ClaudeCliRuntime::new(config, recorder.sink(), None).unwrap();
    // The fake CLI is never probed.
    rt.thinking_summaries = thinking::ThinkingSupport::settled(false);
    rt
}

/// A CLI that starts a tool subprocess (its pid goes to `pid_file`),
/// prints one line and then hangs.
#[cfg(unix)]
fn hanging_cli(dir: &Path) -> (PathBuf, PathBuf) {
    use std::os::unix::fs::PermissionsExt;
    let pid_file = dir.join("tool.pid");
    let cli = dir.join("claude");
    let script = format!(
        "#!/bin/sh\nsleep 30 &\necho $! > '{}'\necho '{{}}'\nwait\n",
        pid_file.display()
    );
    std::fs::write(&cli, script).unwrap();
    std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();
    (cli, pid_file)
}

#[cfg(unix)]
async fn gone(pid: i32) -> bool {
    use nix::errno::Errno;
    use nix::sys::signal::kill;
    use nix::unistd::Pid;
    for _ in 0..500 {
        if kill(Pid::from_raw(pid), None) == Err(Errno::ESRCH) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    false
}

/// The bug: the turn's task was a bare `tokio::spawn` that freed the thread
/// and told the engine only on its normal exit. A panic inside it left the
/// thread "running" forever (every later start `Busy`, no `turn_finished`)
/// and orphaned the CLI's tool subprocesses (`kill_on_drop` reaches only the
/// CLI). Now the slot is freed, the process group is ended and the turn is
/// reported failed, and the thread takes its next turn.
#[cfg(unix)]
#[tokio::test]
async fn a_panicking_turn_task_frees_the_thread_and_is_reported_failed() {
    let dir = tempfile::tempdir().unwrap();
    let (cli, pid_file) = hanging_cli(dir.path());
    let recorder = Arc::new(Recorder::default());
    let mut rt = runtime(dir.path(), cli, &recorder);
    rt.seams.fault_on_output = true;
    let (thread, input) = thread_and_input(&rt).await;

    let started = rt.start_turn(&thread, input.clone()).await.unwrap();
    assert!(matches!(started, TurnAdmission::Started { .. }));
    let outcomes = finished(&recorder, 1).await;
    assert_eq!(outcomes.len(), 1, "the panicked turn was never reported");
    assert_eq!(outcomes[0].status, TurnEndStatus::Failed);
    assert_eq!(
        outcomes[0].error.as_deref(),
        Some("claude cli: the turn ended unexpectedly")
    );
    assert!(!rt.is_active(&thread.thread_id), "the thread stayed busy");
    let tool: i32 = std::fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(gone(tool).await, "the CLI's tool subprocess outlived it");

    // The thread takes its next turn (which the seam fails the same way).
    let again = rt.start_turn(&thread, input).await.unwrap();
    assert!(matches!(again, TurnAdmission::Started { .. }));
    assert_eq!(finished(&recorder, 2).await.len(), 2);
    assert!(!rt.is_active(&thread.thread_id));
}

/// Admission is one atomic claim: while a turn still prepares (nothing
/// launched or published yet), a second start is `Busy`, where the old
/// check-then-insert let both run.
#[tokio::test]
async fn a_start_racing_a_preparing_turn_is_busy() {
    let dir = tempfile::tempdir().unwrap();
    let (cli, marker) = marker_host(dir.path());
    let recorder = Arc::new(Recorder::default());
    let mut rt = runtime(dir.path(), cli, &recorder);
    let gate = Arc::new(PrepGate::default());
    rt.seams.prep_gate = Some(Arc::clone(&gate));
    let rt = Arc::new(rt);
    let (thread, input) = thread_and_input(rt.as_ref()).await;
    let first = tokio::spawn({
        let (rt, thread, input) = (Arc::clone(&rt), thread.clone(), input.clone());
        async move { rt.start_turn(&thread, input).await }
    });
    gate.reached.notified().await;
    assert!(rt.is_active(&thread.thread_id));
    let second = rt.start_turn(&thread, input).await.unwrap();
    assert!(matches!(second, TurnAdmission::Busy));
    assert!(!marker.exists());

    // Stopped where it waits: the first turn ends without a launch.
    let (stopped, ()) = tokio::join!(rt.cancel(&thread, "stop"), async {
        gate.release.notify_one();
    });
    stopped.unwrap();
    assert!(matches!(
        first.await.unwrap().unwrap(),
        TurnAdmission::Started { .. }
    ));
    assert!(!rt.is_active(&thread.thread_id));
}

/// A Stop that lands while the turn prepares ends it `Cancelled`, and the
/// CLI is never launched.
#[tokio::test]
async fn stop_while_the_turn_prepares_never_launches_the_cli() {
    let dir = tempfile::tempdir().unwrap();
    let (cli, marker) = marker_host(dir.path());
    let recorder = Arc::new(Recorder::default());
    let mut rt = runtime(dir.path(), cli, &recorder);
    let gate = Arc::new(PrepGate::default());
    rt.seams.prep_gate = Some(Arc::clone(&gate));
    stop_before_launch(Arc::new(rt), gate, recorder, &marker).await;
}

fn login(path: &std::path::Path, uuid: Option<&str>) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let body = match uuid {
        Some(uuid) => serde_json::json!({"oauthAccount": {"accountUuid": uuid}}),
        None => serde_json::json!({"numStartups": 1}),
    };
    std::fs::write(path, body.to_string()).unwrap();
}

fn runtimes(home: &std::path::Path) -> Vec<String> {
    default_accounts(home, &home.join("claude"), &CliSkillUsage::default())
        .into_iter()
        .map(|c| c.runtime_id)
        .collect()
}

/// The bug: a fresh install listed "Claude CLI 2" beside "Claude CLI",
/// both Ready, both the same login. The second account runs only for a
/// different signed-in login, or one that already has transcripts (its
/// threads and profiles must keep resolving).
#[test]
fn the_second_account_runs_only_when_distinct_or_already_used() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    let first = home.join(".claude.json");
    let dir = home.join(SECOND_ACCOUNT_DIR);
    let second = dir.join(".claude.json");
    login(&first, Some("acct-a"));
    assert_eq!(runtimes(home), ["claude-cli"], "no second login");

    login(&second, None);
    assert_eq!(
        runtimes(home),
        ["claude-cli"],
        "a login file that never signed in"
    );

    login(&second, Some(" acct-a "));
    assert_eq!(runtimes(home), ["claude-cli"], "the same account");

    login(&second, Some("acct-b"));
    assert_eq!(runtimes(home), ["claude-cli", "claude-cli-2"]);

    // Used before: kept even as a duplicate, or with its login gone.
    std::fs::remove_file(&second).unwrap();
    std::fs::create_dir_all(dir.join("projects").join("-work")).unwrap();
    assert_eq!(runtimes(home), ["claude-cli", "claude-cli-2"]);
}

#[test]
fn autocompact_takes_only_what_the_cli_accepts() {
    assert_eq!(autocompact_setting(Some("300000")), Some(300_000));
    assert_eq!(autocompact_setting(Some(" 1_000_000 ")), Some(1_000_000));
    assert_eq!(autocompact_setting(Some("99999")), None);
    assert_eq!(autocompact_setting(Some("2000000")), None);
    assert_eq!(autocompact_setting(Some("auto")), None);
    assert_eq!(autocompact_setting(None), None);
}

#[cfg(unix)]
#[tokio::test]
async fn catalog_probes_cli_models_caches_success_and_does_not_cache_failure() {
    use ironclaw_orchestrator::model::ThreadScope;
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let count_file = dir.path().join("probe.count");
    let mode_file = dir.path().join("probe.mode");
    let cli = dir.path().join("claude");
    // Fake CLI: increments counter on each invocation; fails while mode=="fail",
    // otherwise answers the `initialize` control_request with live models.
    let script = format!(
        r#"#!/bin/sh
echo 1 >> '{count}'
if [ "$(cat '{mode}' 2>/dev/null)" = "fail" ]; then
  exit 1
fi
read -r _line
printf '%s\n' '{{"type":"control_response","response":{{"subtype":"success","request_id":"ironclaw-models-probe","response":{{"models":[{{"value":"default","resolvedModel":"claude-opus-5-6","supportedEffortLevels":["low","medium","high","xhigh","max"]}},{{"value":"opus","resolvedModel":"claude-opus-5-6","supportedEffortLevels":["low","medium","high","xhigh","max"]}},{{"value":"sonnet","resolvedModel":"claude-sonnet-5-6","supportedEffortLevels":["low","medium","high"]}}]}}}}}}'
"#,
        count = count_file.display(),
        mode = mode_file.display(),
    );
    std::fs::write(&cli, script).unwrap();
    std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();
    login(&dir.path().join(".claude.json"), Some("acct-a"));

    let recorder = Arc::new(Recorder::default());
    let rt = runtime(dir.path(), cli, &recorder);
    let scope = ThreadScope {
        tenant_id: ironclaw_host_api::ids::TenantId::new("t").unwrap(),
        user_id: ironclaw_host_api::ids::UserId::new("u").unwrap(),
        agent_id: None,
        project_id: None,
    };

    // Cold-cache failure falls back without poisoning the cache.
    std::fs::write(&mode_file, "fail").unwrap();
    let first = rt.catalog(&scope).await.unwrap();
    assert!(first[0].authenticated);
    assert!(!first[0].models.is_empty());

    // Once the CLI succeeds, catalog returns the live models and efforts.
    std::fs::write(&mode_file, "ok").unwrap();
    let second = rt.catalog(&scope).await.unwrap();
    assert_eq!(
        second[0].models,
        vec!["claude-opus-5-6", "claude-sonnet-5-6"]
    );
    assert_eq!(
        second[0].model_efforts.get("claude-opus-5-6").unwrap(),
        &vec!["low", "medium", "high", "xhigh", "max"]
    );
    assert_eq!(
        second[0].model_efforts.get("claude-sonnet-5-6").unwrap(),
        &vec!["low", "medium", "high"]
    );

    // Subsequent call within TTL reuses the cached probe.
    let third = rt.catalog(&scope).await.unwrap();
    assert_eq!(
        third[0].models,
        vec!["claude-opus-5-6", "claude-sonnet-5-6"]
    );
    let invocations = std::fs::read_to_string(&count_file)
        .unwrap()
        .lines()
        .count();
    assert_eq!(invocations, 2, "failed probe + one cached success probe");
}
