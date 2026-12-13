//! `cli_updates`: classification from real file layouts, and whole updates
//! over a real engine with scripted CLIs and a recorded release endpoint.

use std::os::unix::fs::{PermissionsExt, symlink};
use std::sync::Mutex as StdMutex;

use async_trait::async_trait;
use ironclaw_host_api::ids::{TenantId, ThreadId, UserId};
use ironclaw_network::{NetworkHttpError, NetworkHttpRequest, NetworkHttpResponse, NetworkUsage};
use ironclaw_orchestrator::model::{ThreadRecord, ThreadScope, TurnState};
use ironclaw_product_contracts::cli_updates::CliInstall;

use super::install::classify;
use super::*;

fn write_exec(path: &Path, body: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, body).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn no_tools(_: &str) -> Option<PathBuf> {
    None
}

#[test]
fn the_installation_is_read_from_where_the_files_are() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let at = |p: &str| home.join(p);

    // Claude's native installer: the launcher links into its versions.
    let claude = classify(
        CliAgent::ClaudeCode,
        &at(".local/bin/claude"),
        &at(".local/share/claude/versions/2.1.346"),
        &home,
        &no_tools,
    );
    assert_eq!(claude.install, CliInstall::Native);
    let updater = claude.updater.unwrap();
    assert_eq!(updater.program, at(".local/bin/claude"));
    assert_eq!(updater.args, ["update"]);
    assert_eq!(
        claude.latest,
        LatestSource::ClaudeNative {
            channel: "latest".into()
        }
    );
    // The user's chosen channel is the one checked.
    write_exec(
        &at(".claude/settings.json"),
        r#"{"autoUpdatesChannel": "stable"}"#,
    );
    assert_eq!(
        classify(
            CliAgent::ClaudeCode,
            &at(".local/bin/claude"),
            &at(".local/share/claude/versions/2.1.346"),
            &home,
            &no_tools,
        )
        .latest,
        LatestSource::ClaudeNative {
            channel: "stable".into()
        }
    );

    // Codex's standalone installer finds itself through CODEX_HOME.
    let codex = classify(
        CliAgent::Codex,
        &at(".local/bin/codex"),
        &at(".codex/packages/standalone/releases/0.177.4/bin/codex"),
        &home,
        &no_tools,
    );
    let updater = codex.updater.unwrap();
    assert_eq!(codex.install, CliInstall::Native);
    assert_eq!(
        updater.env,
        vec![(
            "CODEX_HOME".to_string(),
            OsString::from(at(".codex").to_string_lossy().to_string())
        )]
    );

    // agy: the standalone binary updates itself; a wrapper script is someone else's.
    write_exec(&at(".local/bin/agy"), "\u{7f}ELF-ish binary");
    let agy = classify(
        CliAgent::Antigravity,
        &at(".local/bin/agy"),
        &at(".local/bin/agy"),
        &home,
        &no_tools,
    );
    assert_eq!(agy.install, CliInstall::Native);
    assert_eq!(agy.updater.unwrap().command, "agy update");
    write_exec(&at(".local/bin/agy"), "#!/bin/sh\nexec /opt/agy \"$@\"\n");
    let wrapped = classify(
        CliAgent::Antigravity,
        &at(".local/bin/agy"),
        &at(".local/bin/agy"),
        &home,
        &no_tools,
    );
    assert!(
        wrapped.updater.is_none(),
        "a wrapper is updated where it came from"
    );
    assert!(wrapped.manual_reason.is_some());

    // npm global: updated with that prefix's npm.
    let prefix = dir.path().join("node");
    write_exec(&prefix.join("bin/npm"), "#!/bin/sh\n");
    let npm = classify(
        CliAgent::ClaudeCode,
        &prefix.join("bin/claude"),
        &prefix.join("lib/node_modules/@anthropic-ai/claude-code/cli.js"),
        &home,
        &no_tools,
    );
    assert_eq!(npm.install, CliInstall::Npm);
    let updater = npm.updater.unwrap();
    assert_eq!(updater.program, prefix.join("bin/npm"));
    assert_eq!(
        updater.args,
        [
            "install".to_string(),
            "-g".into(),
            "--prefix".into(),
            prefix.to_string_lossy().to_string(),
            "@anthropic-ai/claude-code@latest".into()
        ]
    );
    assert_eq!(npm.lock, format!("npm:{}", prefix.to_string_lossy()));
    assert_eq!(
        npm.latest,
        LatestSource::Npm {
            package: "@anthropic-ai/claude-code"
        }
    );
    // A package nested in another package is not a global install.
    let nested = classify(
        CliAgent::Codex,
        &home.join("x/codex"),
        &home.join("proj/node_modules/foo/lib/node_modules/@openai/codex/bin/codex.js"),
        &home,
        &no_tools,
    );
    assert!(nested.updater.is_none());

    // Homebrew: formula and cask, one Homebrew at a time.
    let brew_prefix = dir.path().join("brew");
    write_exec(&brew_prefix.join("bin/brew"), "#!/bin/sh\n");
    let cask = classify(
        CliAgent::Codex,
        &brew_prefix.join("bin/codex"),
        &brew_prefix.join("Caskroom/codex/0.177.4/codex"),
        &home,
        &no_tools,
    );
    assert_eq!(cask.install, CliInstall::Homebrew);
    assert_eq!(cask.updater.unwrap().args, ["upgrade", "--cask", "codex"]);
    assert_eq!(cask.lock, "homebrew");
    let formula = classify(
        CliAgent::ClaudeCode,
        &brew_prefix.join("bin/claude"),
        &brew_prefix.join("Cellar/claude-code/2.1.0/bin/claude"),
        &home,
        &no_tools,
    );
    assert_eq!(formula.updater.unwrap().args, ["upgrade", "claude-code"]);

    // pnpm and bun use the program found for them.
    let pnpm_bin = dir.path().join("tools/pnpm");
    let finder = |name: &str| (name == "pnpm").then(|| pnpm_bin.clone());
    let pnpm = classify(
        CliAgent::Codex,
        &home.join("Library/pnpm/codex"),
        &home.join("Library/pnpm/global/5/node_modules/@openai/codex/bin/codex.js"),
        &home,
        &finder,
    );
    assert_eq!(pnpm.install, CliInstall::Pnpm);
    assert_eq!(
        pnpm.updater.unwrap().args,
        ["add", "-g", "@openai/codex@latest"]
    );
    let bun = classify(
        CliAgent::Codex,
        &home.join(".bun/bin/codex"),
        &home.join(".bun/install/global/node_modules/@openai/codex/bin/codex.js"),
        &home,
        &no_tools,
    );
    assert_eq!(bun.install, CliInstall::Bun);
    assert!(bun.updater.is_none(), "no bun found: said how, not offered");
    assert!(bun.manual_reason.unwrap().contains("bun add -g"));

    // Copies that update with something else.
    let bundled = classify(
        CliAgent::Codex,
        Path::new("/Applications/ChatGPT.app/Contents/Resources/codex-cli/bin/codex"),
        Path::new("/Applications/ChatGPT.app/Contents/Resources/codex-cli/bin/codex"),
        &home,
        &no_tools,
    );
    assert_eq!(bundled.install, CliInstall::Bundled);
    assert!(bundled.manual_reason.unwrap().contains("ChatGPT"));
    let nix = classify(
        CliAgent::ClaudeCode,
        Path::new("/run/current-system/sw/bin/claude"),
        Path::new("/nix/store/abc-claude/bin/claude"),
        &home,
        &no_tools,
    );
    assert!(nix.updater.is_none() && nix.manual_reason.unwrap().contains("Nix"));
    let elsewhere = classify(
        CliAgent::ClaudeCode,
        Path::new("/opt/tools/claude"),
        Path::new("/opt/tools/claude"),
        &home,
        &no_tools,
    );
    assert_eq!(elsewhere.install, CliInstall::Other);
    assert!(elsewhere.updater.is_none());
}

/// The release endpoint: one answer per URL, every request kept.
#[derive(Default)]
struct Releases {
    answers: StdMutex<HashMap<String, (u16, Vec<u8>)>>,
    seen: StdMutex<Vec<NetworkHttpRequest>>,
}

impl Releases {
    fn answer(&self, url: &str, status: u16, body: &str) {
        self.answers
            .lock()
            .unwrap()
            .insert(url.into(), (status, body.as_bytes().to_vec()));
    }
}

#[async_trait]
impl NetworkHttpEgress for Releases {
    async fn execute(
        &self,
        request: NetworkHttpRequest,
    ) -> std::result::Result<NetworkHttpResponse, NetworkHttpError> {
        let (status, body) = self
            .answers
            .lock()
            .unwrap()
            .get(&request.url)
            .cloned()
            .unwrap_or((404, Vec::new()));
        self.seen.lock().unwrap().push(request);
        Ok(NetworkHttpResponse {
            status,
            headers: Vec::new(),
            body,
            usage: NetworkUsage::default(),
        })
    }
}

const CLAUDE_LATEST: &str = "https://downloads.claude.ai/claude-code-releases/latest";

/// A scripted Claude Code laid out like the native installer: `--version`
/// reads a state file, `update` runs `update_body` (which may write it).
struct World {
    _dir: tempfile::TempDir,
    home: PathBuf,
    state: PathBuf,
    ran: PathBuf,
    engine: Arc<Engine>,
    releases: Arc<Releases>,
    updates: CliUpdates,
}

async fn world(installed: &str, update_body: &str) -> World {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let state = dir.path().join("claude.version");
    let ran = dir.path().join("updater.ran");
    std::fs::write(&state, installed).unwrap();
    let real = home.join(".local/share/claude/versions/1");
    write_exec(
        &real,
        &format!(
            "#!/bin/sh\nSTATE='{}'\nRAN='{}'\ncase \"$1\" in\n  --version) echo \"$(cat \"$STATE\") (Claude Code)\";;\n  update) touch \"$RAN\"\n{update_body}\n;;\nesac\n",
            state.display(),
            ran.display()
        ),
    );
    let launcher = home.join(".local/bin/claude");
    std::fs::create_dir_all(launcher.parent().unwrap()).unwrap();
    symlink(&real, &launcher).unwrap();

    let db = Arc::new(
        libsql::Builder::new_local(dir.path().join("o.db"))
            .build()
            .await
            .unwrap(),
    );
    let runtime = Arc::new(ironclaw_libsql_runtime::LibSqlRuntime::new(db).unwrap());
    let engine = Engine::open_libsql(runtime, "ironclaw").await.unwrap();
    let releases = Arc::new(Releases::default());
    let found = launcher.clone();
    let locate: Locate =
        Arc::new(move |agent| (agent == CliAgent::ClaudeCode).then(|| found.clone()));
    let updates = CliUpdates::new(
        home.clone(),
        releases.clone(),
        locate,
        Arc::new(|_: &str| None),
        Timing {
            drain_poll: Duration::from_millis(20),
            progress_every: Duration::from_millis(1),
            updater_limit: Duration::from_millis(1500),
        },
    );
    World {
        _dir: dir,
        home,
        state,
        ran,
        engine,
        releases,
        updates,
    }
}

impl World {
    async fn claude(&self) -> CliAgentStatus {
        let view = self.updates.status(&self.engine).await.unwrap();
        view.agents
            .into_iter()
            .find(|a| a.agent == CliAgent::ClaudeCode.id())
            .unwrap()
    }

    /// The run once it is no longer queued or running.
    async fn settled(&self) -> CliUpdateRun {
        for _ in 0..500 {
            let run = self.claude().await.update.unwrap();
            if !run.phase.is_active() {
                return run;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the update never ended");
    }

    async fn running_thread(&self, id: &str) -> ThreadId {
        let thread = ThreadId::new(id).unwrap();
        self.engine
            .store()
            .ensure_thread(&ThreadRecord::new(
                thread.clone(),
                ThreadScope {
                    tenant_id: TenantId::new("t").unwrap(),
                    user_id: UserId::new("u").unwrap(),
                    agent_id: None,
                    project_id: None,
                },
                RuntimeId::new("claude-cli").unwrap(),
            ))
            .await
            .unwrap();
        self.engine
            .store()
            .set_turn_running(&thread, Some("r1"), 1)
            .await
            .unwrap();
        thread
    }

    async fn end_turn(&self, thread: &ThreadId) {
        self.engine
            .store()
            .set_turn_ended(thread, Some("r1"), TurnState::Idle, None, 2)
            .await
            .unwrap();
    }
}

const WRITES_NEW: &str = "printf 'Checking for updates\\n\\033[32mInstalling\\033[0m 2.0.0\\r100%%\\n'\necho 2.0.0 > \"$STATE\"";

/// The whole path: behind, held while a turn runs (nothing starts on it,
/// the step says why), the updater runs once that turn ends, the version is
/// verified and the CLI reads as current; the runtime is free again.
#[tokio::test]
async fn an_update_waits_for_running_turns_then_runs_and_is_verified() {
    let w = world("1.0.0", WRITES_NEW).await;
    w.releases.answer(CLAUDE_LATEST, 200, "2.0.0\n");
    // Nothing looked up yet: the view does not wait on the network.
    let first = w.claude().await;
    assert_eq!(first.version.as_deref(), Some("1.0.0"));
    assert_eq!(first.install, Some(CliInstall::Native));
    assert_eq!(first.update_command.as_deref(), Some("claude update"));

    let checked = w.updates.check(&w.engine).await.unwrap();
    let claude = checked
        .agents
        .iter()
        .find(|a| a.agent == CliAgent::ClaudeCode.id())
        .unwrap();
    assert_eq!(claude.latest.as_deref(), Some("2.0.0"));
    assert_eq!(claude.state, CliVersionState::Behind);
    assert!(claude.offers_update());
    assert!(checked.checked_at.is_some());
    // Every lookup is HTTPS to exactly the release host.
    for request in w.releases.seen.lock().unwrap().iter() {
        let allowed = &request.policy.allowed_targets;
        assert_eq!(allowed.len(), 1);
        assert_eq!(allowed[0].host_pattern, "downloads.claude.ai");
        assert!(request.policy.deny_private_ip_ranges);
    }

    let thread = w.running_thread("busy").await;
    assert_eq!(w.claude().await.running_threads, 1);
    w.updates
        .start(&w.engine, &CliAgent::ClaudeCode.id())
        .await
        .unwrap();
    // Waiting for the running turn: the updater has not run.
    let mut waiting = None;
    for _ in 0..200 {
        let run = w.claude().await.update.unwrap();
        if run.message.starts_with("Waiting for 1 running thread") {
            waiting = Some(run);
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let waiting = waiting.expect("the update waits for the running turn");
    assert_eq!(
        waiting.phase,
        CliUpdatePhase::Queued,
        "not started yet: it can still be called off"
    );
    assert_eq!(waiting.from_version.as_deref(), Some("1.0.0"));
    assert!(!w.ran.exists(), "nothing runs while a turn uses the CLI");
    // A second start while it runs is refused.
    let again = w.updates.start(&w.engine, &CliAgent::ClaudeCode.id()).await;
    assert_eq!(again.err().map(|e| e.code()), Some("cli_update_running"));

    w.end_turn(&thread).await;
    let run = w.settled().await;
    assert_eq!(run.phase, CliUpdatePhase::Succeeded, "{run:?}");
    assert_eq!(run.message, "Updated to 2.0.0.");
    assert_eq!(run.to_version.as_deref(), Some("2.0.0"));
    assert!(w.ran.exists());
    let after = w.claude().await;
    assert_eq!(after.version.as_deref(), Some("2.0.0"));
    assert_eq!(after.state, CliVersionState::Current);
    assert!(!after.offers_update());
    // Turns may start on it again: a new hold-free count reads it idle.
    assert_eq!(after.running_threads, 0);
}

/// Until the updater starts the update can be called off; it never runs.
#[tokio::test]
async fn an_update_waiting_for_turns_can_be_called_off() {
    let w = world("1.0.0", WRITES_NEW).await;
    w.releases.answer(CLAUDE_LATEST, 200, "2.0.0");
    let _busy = w.running_thread("busy").await;
    w.updates
        .start(&w.engine, &CliAgent::ClaudeCode.id())
        .await
        .unwrap();
    for _ in 0..200 {
        if w.claude()
            .await
            .update
            .unwrap()
            .message
            .starts_with("Waiting")
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    w.updates
        .cancel(&w.engine, &CliAgent::ClaudeCode.id())
        .await
        .unwrap();
    let run = w.settled().await;
    assert_eq!(run.phase, CliUpdatePhase::Failed);
    assert_eq!(run.message, CALLED_OFF);
    assert!(!w.ran.exists());
    assert_eq!(std::fs::read_to_string(&w.state).unwrap(), "1.0.0");
    // Nothing left to call off.
    let nothing = w
        .updates
        .cancel(&w.engine, &CliAgent::ClaudeCode.id())
        .await;
    assert_eq!(
        nothing.err().map(|e| e.code()),
        Some("cli_update_not_running")
    );
}

/// A failing updater: the line naming the error (not the hint after it),
/// and the end of its output for the details.
#[tokio::test]
async fn a_failing_updater_says_why_and_keeps_its_output() {
    let w = world(
        "1.0.0",
        "echo 'Downloading 2.0.0' ; echo 'Error: not enough disk space' >&2 ; echo 'Try running claude doctor' ; exit 3",
    )
    .await;
    w.releases.answer(CLAUDE_LATEST, 200, "2.0.0");
    w.updates
        .start(&w.engine, &CliAgent::ClaudeCode.id())
        .await
        .unwrap();
    let run = w.settled().await;
    assert_eq!(run.phase, CliUpdatePhase::Failed);
    assert_eq!(
        run.message,
        "claude update exited with code 3: Error: not enough disk space"
    );
    let output = run.output.unwrap();
    assert!(
        output.contains("Downloading 2.0.0") && output.contains("claude doctor"),
        "{output}"
    );
}

/// An updater that never ends is stopped at the limit (its whole group),
/// the run fails saying so, and the CLI can be updated again: its hold and
/// its installation lock are gone.
#[tokio::test]
async fn a_hung_updater_is_stopped_and_releases_the_cli() {
    let w = world("1.0.0", "echo 'Downloading 2.0.0' ; sleep 30").await;
    w.releases.answer(CLAUDE_LATEST, 200, "2.0.0");
    w.updates
        .start(&w.engine, &CliAgent::ClaudeCode.id())
        .await
        .unwrap();
    let run = w.settled().await;
    assert_eq!(run.phase, CliUpdatePhase::Failed);
    assert!(
        run.message.contains("did not finish within"),
        "{}",
        run.message
    );
    assert!(run.output.unwrap().contains("Downloading 2.0.0"));
    // Not "already being updated": the run let go of everything.
    w.updates
        .start(&w.engine, &CliAgent::ClaudeCode.id())
        .await
        .unwrap();
    assert_eq!(w.settled().await.phase, CliUpdatePhase::Failed);
}

/// An updater that leaves a helper running with its output open still
/// finishes when the updater itself exits.
#[tokio::test]
async fn a_helper_left_behind_does_not_hold_the_update_open() {
    let w = world("1.0.0", &format!("{WRITES_NEW}\nsleep 30 &")).await;
    w.releases.answer(CLAUDE_LATEST, 200, "2.0.0");
    w.updates
        .start(&w.engine, &CliAgent::ClaudeCode.id())
        .await
        .unwrap();
    let run = w.settled().await;
    assert_eq!(run.phase, CliUpdatePhase::Succeeded, "{}", run.message);
}

/// Already current when looked again: nothing runs. The newest release
/// unknown: nothing runs either, and it says to check the connection.
#[tokio::test]
async fn nothing_runs_when_current_or_when_the_newest_is_unknown() {
    let w = world("2.0.0", WRITES_NEW).await;
    w.releases.answer(CLAUDE_LATEST, 200, "2.0.0");
    w.updates
        .start(&w.engine, &CliAgent::ClaudeCode.id())
        .await
        .unwrap();
    let run = w.settled().await;
    assert_eq!(run.phase, CliUpdatePhase::Succeeded);
    assert_eq!(run.message, "Already up to date (2.0.0).");
    assert!(!w.ran.exists());

    let w = world("1.0.0", WRITES_NEW).await;
    w.releases.answer(CLAUDE_LATEST, 503, "");
    w.updates
        .start(&w.engine, &CliAgent::ClaudeCode.id())
        .await
        .unwrap();
    let run = w.settled().await;
    assert_eq!(run.phase, CliUpdatePhase::Failed);
    assert!(
        run.message
            .starts_with("Could not look up the newest version")
    );
    assert!(!w.ran.exists());
}

/// The updater ran but the version did not move: unchanged, not succeeded.
#[tokio::test]
async fn an_updater_that_changes_nothing_reads_as_unchanged() {
    let w = world("1.0.0", "echo 'Already latest'").await;
    w.releases.answer(CLAUDE_LATEST, 200, "2.0.0");
    w.updates
        .start(&w.engine, &CliAgent::ClaudeCode.id())
        .await
        .unwrap();
    let run = w.settled().await;
    assert_eq!(run.phase, CliUpdatePhase::Unchanged);
    assert!(
        run.message.contains("still reports 1.0.0 (2.0.0 is out)"),
        "{}",
        run.message
    );
}

/// What cannot be updated here is never started: not installed, or a copy
/// that updates with something else.
#[tokio::test]
async fn copies_zlo_cannot_update_are_refused_with_the_reason() {
    let w = world("1.0.0", WRITES_NEW).await;
    let missing = w.updates.start(&w.engine, &CliAgent::Codex.id()).await;
    assert_eq!(missing.err().map(|e| e.code()), Some("cli_not_installed"));

    let dir = tempfile::tempdir().unwrap();
    let bundled = dir
        .path()
        .join("ChatGPT.app/Contents/Resources/codex-cli/bin/codex");
    write_exec(&bundled, "#!/bin/sh\necho codex-cli 0.1.0\n");
    let locate: Locate = Arc::new(move |agent| (agent == CliAgent::Codex).then(|| bundled.clone()));
    let updates = CliUpdates::new(
        w.home.clone(),
        w.releases.clone(),
        locate,
        Arc::new(|_: &str| None),
        Timing::default(),
    );
    let refused = updates
        .start(&w.engine, &CliAgent::Codex.id())
        .await
        .err()
        .unwrap();
    assert_eq!(refused.code(), "cli_update_manual");
    assert!(refused.to_string().contains("ChatGPT"), "{refused}");
    let view = updates.status(&w.engine).await.unwrap();
    let codex = view
        .agents
        .iter()
        .find(|a| a.agent == CliAgent::Codex.id())
        .unwrap();
    assert_eq!(codex.install, Some(CliInstall::Bundled));
    assert!(!codex.can_update);
    assert_eq!(codex.version.as_deref(), Some("0.1.0"));
}

#[test]
fn progress_lines_are_plain_and_bounded() {
    assert_eq!(
        clean_line("\u{1b}[32mInstalling\u{1b}[0m   2.0.0\t"),
        Some("Installing 2.0.0".into())
    );
    assert_eq!(clean_line("   "), None);
    let long = "x".repeat(500);
    assert_eq!(clean_line(&long).unwrap().chars().count(), PROGRESS_CHARS);
    let mut tail = Tail::default();
    for n in 0..2_000 {
        tail.push(&format!("line {n}"));
    }
    assert!(tail.text().len() <= CLI_UPDATE_OUTPUT_MAX_BYTES);
    assert_eq!(tail.reason().as_deref(), Some("line 1999"));
}

#[test]
fn every_cli_has_a_valid_wire_id_and_unknown_ids_are_refused() {
    for agent in CliAgent::ALL {
        assert_eq!(agent.id().as_str(), agent.as_str());
        assert_eq!(CliAgent::from_id(&agent.id()), Some(agent));
    }
    assert_eq!(CliAgent::from_id(&CliAgentId::new("muse").unwrap()), None);
    assert_eq!(
        known(&CliAgentId::new("muse").unwrap())
            .err()
            .map(|e| e.code()),
        Some("cli_unknown")
    );
}
