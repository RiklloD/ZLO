//! A thread's repository and console for a remote client, over real
//! temporary git repositories, driven through the engine's public calls
//! (`thread_git`, `thread_git_change`, `thread_console*`).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use ironclaw_host_api::ids::{TenantId, ThreadId, UserId};
use ironclaw_host_os::process::{GroupCommand as _, group_of, kill_group};
use ironclaw_host_os::shell::{self, Script as _};
use ironclaw_product_contracts::thread_repo::*;
use serde_json::Value;

use crate::engine::Engine;
use crate::error::OrchestratorError;
use crate::model::*;
use crate::runtime::*;
use crate::store::Store;
use crate::worktree::{
    HookApproval, HookApprover, HookDecision, HostCommand, HostCommandEvent, HostCommandOutput,
    HostCommandProcess, HostCommandRunner, WorktreeHost,
};

/// `sh -c` in its own process group, like the host process port: streamed
/// output, kill ends the group.
pub(crate) struct ShellRunner;

struct ShellProcess {
    child: tokio::process::Child,
    pid: Option<i32>,
    rx: tokio::sync::mpsc::Receiver<HostCommandEvent>,
    done: bool,
}

#[async_trait]
impl HostCommandProcess for ShellProcess {
    async fn next(&mut self) -> Option<HostCommandEvent> {
        if self.done {
            return None;
        }
        if let Some(event) = self.rx.recv().await {
            return Some(event);
        }
        self.done = true;
        let code = self.child.wait().await.ok().and_then(|s| s.code());
        self.pid = None;
        Some(HostCommandEvent::Exited {
            code,
            timed_out: false,
        })
    }
    fn kill(&mut self) {
        if let Some(pid) = self.pid {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "best-effort test teardown; the group may have ended by itself"
            )]
            let _ = kill_group(pid);
        }
        #[expect(
            clippy::let_underscore_must_use,
            reason = "best-effort test teardown in Drop; the process group was already killed above"
        )]
        let _ = self.child.start_kill();
    }
}

impl Drop for ShellProcess {
    fn drop(&mut self) {
        self.kill();
    }
}

#[async_trait]
impl HostCommandRunner for ShellRunner {
    async fn run(&self, c: HostCommand) -> Result<HostCommandOutput, OrchestratorError> {
        let out = tokio::process::Command::new(shell::program().unwrap())
            .script(format!("({}) 2>&1", c.line))
            .current_dir(&c.workdir)
            .envs(PLAIN_GIT)
            .output()
            .await
            .map_err(|e| OrchestratorError::request("command_failed", e.to_string()))?;
        Ok(HostCommandOutput {
            exit_code: i64::from(out.status.code().unwrap_or(-1)),
            output: String::from_utf8_lossy(&out.stdout).into_owned(),
        })
    }

    async fn spawn(
        &self,
        c: HostCommand,
    ) -> Result<Box<dyn HostCommandProcess>, OrchestratorError> {
        use tokio::io::AsyncReadExt;
        let mut child = tokio::process::Command::new(shell::program().unwrap())
            .script(&c.line)
            .current_dir(&c.workdir)
            .envs(PLAIN_GIT)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .lead_group()
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| OrchestratorError::request("command_failed", e.to_string()))?;
        let (tx, rx) = tokio::sync::mpsc::channel(64);
        let mut out = child.stdout.take().unwrap();
        let mut err = child.stderr.take().unwrap();
        let tx2 = tx.clone();
        tokio::spawn(async move {
            let mut buf = vec![0u8; 8192];
            while let Ok(n) = out.read(&mut buf).await {
                if n == 0
                    || tx
                        .send(HostCommandEvent::Stdout(buf[..n].to_vec()))
                        .await
                        .is_err()
                {
                    break;
                }
            }
        });
        tokio::spawn(async move {
            let mut buf = vec![0u8; 8192];
            while let Ok(n) = err.read(&mut buf).await {
                if n == 0
                    || tx2
                        .send(HostCommandEvent::Stderr(buf[..n].to_vec()))
                        .await
                        .is_err()
                {
                    break;
                }
            }
        });
        Ok(Box::new(ShellProcess {
            pid: group_of(&child),
            child,
            rx,
            done: false,
        }))
    }
}

pub(crate) struct NoApprover;

#[async_trait]
impl HookApprover for NoApprover {
    async fn approve(&self, _r: &HookApproval) -> HookDecision {
        HookDecision::Unavailable
    }
}

/// A runtime whose agents work in `home`.
struct HomeRuntime {
    home: PathBuf,
}

#[async_trait]
impl TurnRuntime for HomeRuntime {
    fn id(&self) -> RuntimeId {
        RuntimeId::new("fake").unwrap()
    }
    fn capabilities(&self) -> RuntimeCapabilities {
        RuntimeCapabilities::default()
    }
    fn default_work_dir(&self) -> Option<PathBuf> {
        Some(self.home.clone())
    }
    async fn create_thread(&self, _r: CreateThread) -> Result<CreatedThread, RuntimeError> {
        Err(RuntimeError::Unsupported("create"))
    }
    async fn start_turn(
        &self,
        _t: &ThreadRecord,
        _input: TurnInput,
    ) -> Result<TurnAdmission, RuntimeError> {
        Err(RuntimeError::Unsupported("turn"))
    }
    async fn steer(
        &self,
        _t: &ThreadRecord,
        _text: &str,
        _h: SteerHow,
    ) -> Result<SteerOutcome, RuntimeError> {
        Ok(SteerOutcome::Steered)
    }
    async fn cancel(&self, _t: &ThreadRecord, _reason: &str) -> Result<(), RuntimeError> {
        Ok(())
    }
    async fn history(
        &self,
        _t: &ThreadRecord,
        _limit: usize,
    ) -> Result<Vec<HistoryMessage>, RuntimeError> {
        Ok(Vec::new())
    }
}

/// Files in a test's repositories keep their line ends: git for Windows is
/// set up to change them.
pub(crate) const PLAIN_GIT: [(&str, &str); 3] = [
    ("GIT_CONFIG_COUNT", "1"),
    ("GIT_CONFIG_KEY_0", "core.autocrlf"),
    ("GIT_CONFIG_VALUE_0", "false"),
];

pub(crate) fn sh(dir: &Path, line: &str) -> String {
    let out = std::process::Command::new("sh")
        .arg("-c")
        .arg(line)
        .current_dir(dir)
        .envs(PLAIN_GIT)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{line}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

pub(crate) const GIT: &str = "git -c user.name=t -c user.email=t@example.com";

pub(crate) fn scope() -> ThreadScope {
    ThreadScope {
        tenant_id: TenantId::new("t1").unwrap(),
        user_id: UserId::new("u1").unwrap(),
        agent_id: None,
        project_id: None,
    }
}

pub(crate) struct Fixture {
    _dir: tempfile::TempDir,
    pub(crate) engine: Arc<Engine>,
    pub(crate) repo: PathBuf,
    pub(crate) thread: ThreadRecord,
}

/// A repository with one commit; the thread works in it. The console is
/// on when `console`.
pub(crate) async fn fixture(console: bool) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("project");
    std::fs::create_dir_all(&repo).unwrap();
    sh(&repo, "git init -q -b main");
    std::fs::write(repo.join("a.txt"), "one\n").unwrap();
    sh(&repo, &format!("git add -A && {GIT} commit -q -m first"));
    let repo = ironclaw_host_os::file::real_path(&repo).unwrap();
    let db = Arc::new(
        libsql::Builder::new_local(dir.path().join("o.db"))
            .build()
            .await
            .unwrap(),
    );
    let runtime = Arc::new(ironclaw_libsql_runtime::LibSqlRuntime::new(db).unwrap());
    let engine = Engine::open(Store::new(runtime), RuntimeId::new("fake").unwrap())
        .await
        .unwrap();
    engine.register_runtime(Arc::new(HomeRuntime { home: repo.clone() }));
    engine.set_worktree_host(WorktreeHost {
        runner: Arc::new(ShellRunner),
        root: dir.path().join("worktrees"),
        approver: Arc::new(NoApprover),
    });
    if console {
        engine.set_console_runner(Arc::new(ShellRunner));
    }
    let thread = engine
        .ensure_thread(&ThreadId::new("chat").unwrap(), &scope(), None)
        .await
        .unwrap();
    Fixture {
        _dir: dir,
        engine,
        repo,
        thread,
    }
}

impl Fixture {
    async fn read(&self, read: ThreadGitRead) -> Value {
        self.engine.thread_git(&self.thread, read).await.unwrap()
    }
    async fn change(&self, action: ThreadGitAction) -> Result<Value, OrchestratorError> {
        self.engine.thread_git_change(&self.thread, action).await
    }
    async fn status(&self) -> GitStatusView {
        serde_json::from_value(self.read(ThreadGitRead::Status {}).await).unwrap()
    }
}

#[tokio::test]
async fn status_diff_stage_and_unstage_read_back() {
    let f = fixture(false).await;
    std::fs::write(f.repo.join("a.txt"), "two\n").unwrap();
    std::fs::write(f.repo.join("new.txt"), "fresh\n").unwrap();
    let status = f.status().await;
    assert_eq!(status.repo_root, f.repo.to_string_lossy());
    assert_eq!(status.branch.name, "main");
    let mut paths: Vec<_> = status
        .changes
        .iter()
        .map(|c| (c.path.as_str(), c.index, c.worktree))
        .collect();
    paths.sort();
    assert_eq!(paths, vec![("a.txt", ' ', 'M'), ("new.txt", '?', '?')]);

    let working: GitPatchView = serde_json::from_value(
        f.read(ThreadGitRead::Diff {
            scope: GitDiffScope::Working,
            path: None,
        })
        .await,
    )
    .unwrap();
    assert!(working.patch.contains("-one\n+two"), "{}", working.patch);
    assert!(
        working.patch.contains("+fresh"),
        "new files are patches too"
    );
    assert!(!working.truncated);

    // Stage → the read-back status shows it staged.
    let staged: GitChangeResult = serde_json::from_value(
        f.change(ThreadGitAction::Stage {
            paths: vec!["a.txt".into()],
        })
        .await
        .unwrap(),
    )
    .unwrap();
    let a = staged
        .status
        .changes
        .iter()
        .find(|c| c.path == "a.txt")
        .unwrap();
    assert_eq!((a.index, a.worktree), ('M', ' '));
    let cached: GitPatchView = serde_json::from_value(
        f.read(ThreadGitRead::Diff {
            scope: GitDiffScope::Staged,
            path: Some("a.txt".into()),
        })
        .await,
    )
    .unwrap();
    assert!(cached.patch.contains("+two"));
    assert_eq!(sh(&f.repo, "git diff --cached --name-only"), "a.txt");

    let unstaged: GitChangeResult = serde_json::from_value(
        f.change(ThreadGitAction::Unstage {
            paths: vec!["a.txt".into()],
        })
        .await
        .unwrap(),
    )
    .unwrap();
    let a = unstaged
        .status
        .changes
        .iter()
        .find(|c| c.path == "a.txt")
        .unwrap();
    assert_eq!((a.index, a.worktree), (' ', 'M'));

    // Discard: a modified file comes back, a new file is deleted.
    for path in ["a.txt", "new.txt"] {
        f.change(ThreadGitAction::Discard { path: path.into() })
            .await
            .unwrap();
    }
    assert!(f.status().await.changes.is_empty());
    assert_eq!(
        std::fs::read_to_string(f.repo.join("a.txt")).unwrap(),
        "one\n"
    );
    assert!(!f.repo.join("new.txt").exists());
}

#[tokio::test]
async fn discarding_a_staged_rename_puts_the_old_file_back() {
    let f = fixture(false).await;
    sh(&f.repo, "git mv a.txt b.txt");
    for path in ["b.txt", "a.txt"] {
        f.change(ThreadGitAction::Discard { path: path.into() })
            .await
            .unwrap();
    }
    assert!(f.status().await.changes.is_empty());
    assert_eq!(
        std::fs::read_to_string(f.repo.join("a.txt")).unwrap(),
        "one\n"
    );
    assert!(!f.repo.join("b.txt").exists());
}

#[tokio::test]
async fn paths_outside_the_thread_repository_are_refused_before_git_runs() {
    let f = fixture(false).await;
    let outside = f.repo.parent().unwrap().join("secret.txt");
    std::fs::write(&outside, "keep\n").unwrap();
    for path in [
        "../secret.txt",
        outside.to_str().unwrap(),
        "a/../../secret.txt",
    ] {
        for action in [
            ThreadGitAction::Discard { path: path.into() },
            ThreadGitAction::Stage {
                paths: vec![path.into()],
            },
        ] {
            let err = f.change(action).await.unwrap_err();
            assert_eq!(err.code(), "path_outside_repository", "{path}");
        }
        let err = f
            .engine
            .thread_git(
                &f.thread,
                ThreadGitRead::Diff {
                    scope: GitDiffScope::Working,
                    path: Some(path.into()),
                },
            )
            .await
            .unwrap_err();
        assert_eq!(err.code(), "path_outside_repository");
    }
    assert_eq!(std::fs::read_to_string(&outside).unwrap(), "keep\n");
    #[cfg(unix)]
    {
        // A symlink out of the repository is not followed by discard.
        std::os::unix::fs::symlink(&outside, f.repo.join("link")).unwrap();
        f.change(ThreadGitAction::Discard {
            path: "link".into(),
        })
        .await
        .unwrap();
        assert!(!f.repo.join("link").exists());
        assert_eq!(std::fs::read_to_string(&outside).unwrap(), "keep\n");
    }
}

#[tokio::test]
async fn hooks_and_fsmonitor_never_run() {
    let f = fixture(false).await;
    let marker = f.repo.parent().unwrap().join("marker");
    let hook = format!("#!/bin/sh\necho ran >> '{}'\n", marker.display());
    let hooks = f.repo.join(".git/hooks");
    for name in [
        "post-index-change",
        "reference-transaction",
        "post-checkout",
    ] {
        let path = hooks.join(name);
        std::fs::write(&path, &hook).unwrap();
        sh(&f.repo, &format!("chmod +x '{}'", path.display()));
    }
    let monitor = f.repo.parent().unwrap().join("fsmonitor.sh");
    std::fs::write(&monitor, &hook).unwrap();
    sh(&f.repo, &format!("chmod +x '{}'", monitor.display()));
    sh(
        &f.repo,
        &format!("git config core.fsmonitor '{}'", monitor.display()),
    );
    // The hook does run for plain git: the fixture is armed.
    sh(
        &f.repo,
        "touch armed && git add armed && git reset -q armed",
    );
    assert!(marker.exists(), "plain git runs the hook");
    std::fs::remove_file(&marker).unwrap();

    std::fs::write(f.repo.join("a.txt"), "two\n").unwrap();
    f.status().await;
    f.change(ThreadGitAction::Stage {
        paths: vec!["a.txt".into()],
    })
    .await
    .unwrap();
    f.change(ThreadGitAction::Checkpoint {}).await.unwrap();
    f.change(ThreadGitAction::Discard {
        path: "a.txt".into(),
    })
    .await
    .unwrap();
    assert!(!marker.exists(), "a hook or fsmonitor ran");
}

#[tokio::test]
async fn oversized_diffs_are_capped_on_a_line() {
    let f = fixture(false).await;
    let big = "x".repeat(99) + "\n";
    std::fs::write(
        f.repo.join("a.txt"),
        big.repeat(GIT_PATCH_MAX_BYTES / 100 + 2_000),
    )
    .unwrap();
    let view: GitPatchView = serde_json::from_value(
        f.read(ThreadGitRead::Diff {
            scope: GitDiffScope::Working,
            path: None,
        })
        .await,
    )
    .unwrap();
    assert!(view.truncated);
    assert!(view.patch.len() <= GIT_PATCH_MAX_BYTES);
    assert!(view.patch.ends_with('\n'));
}

#[tokio::test]
async fn checkpoint_turn_diff_undo_and_history() {
    let f = fixture(false).await;
    std::fs::write(f.repo.join("before.txt"), "untracked before\n").unwrap();
    let cp: GitChangeResult =
        serde_json::from_value(f.change(ThreadGitAction::Checkpoint {}).await.unwrap()).unwrap();
    assert!(cp.status.checkpoint);
    // The "turn": edits a file and creates one.
    std::fs::write(f.repo.join("a.txt"), "turn\n").unwrap();
    std::fs::write(f.repo.join("made.txt"), "by the turn\n").unwrap();
    // The turn also stages the file that was untracked before it.
    sh(&f.repo, "git add before.txt");
    let turn: GitPatchView = serde_json::from_value(
        f.read(ThreadGitRead::Diff {
            scope: GitDiffScope::Turn,
            path: None,
        })
        .await,
    )
    .unwrap();
    assert!(turn.patch.contains("+turn"));
    assert!(turn.patch.contains("made.txt"));
    let undone: GitChangeResult =
        serde_json::from_value(f.change(ThreadGitAction::UndoTurn {}).await.unwrap()).unwrap();
    assert_eq!(undone.note.as_deref(), Some("Restored 2 files."));
    assert_eq!(
        std::fs::read_to_string(f.repo.join("a.txt")).unwrap(),
        "one\n"
    );
    assert!(!f.repo.join("made.txt").exists());
    // Staged during the turn, but untracked before it: kept, with its bytes.
    assert_eq!(
        std::fs::read_to_string(f.repo.join("before.txt")).unwrap(),
        "untracked before\n"
    );
    let kept: GitChangeResult =
        serde_json::from_value(f.change(ThreadGitAction::KeepTurn {}).await.unwrap()).unwrap();
    assert!(!kept.status.checkpoint);

    sh(
        &f.repo,
        &format!("git add -A && {GIT} commit -q -m 'second one'"),
    );
    let log: GitLogView =
        serde_json::from_value(f.read(ThreadGitRead::Log { limit: Some(10) }).await).unwrap();
    assert_eq!(log.commits.len(), 2);
    assert_eq!(log.commits[0].subject, "second one");
    let commit: GitCommitView = serde_json::from_value(
        f.read(ThreadGitRead::Commit {
            sha: log.commits[0].sha.clone(),
        })
        .await,
    )
    .unwrap();
    assert_eq!(commit.message, "second one");
    assert!(commit.patch.contains("before.txt"));
    let bad = f
        .engine
        .thread_git(
            &f.thread,
            ThreadGitRead::Commit {
                sha: "--output=/tmp/x".into(),
            },
        )
        .await
        .unwrap_err();
    assert!(bad.is_correctable());
}

#[tokio::test]
async fn a_thread_without_a_repository_says_so() {
    let f = fixture(false).await;
    sh(&f.repo, "rm -rf .git");
    let err = f
        .engine
        .thread_git(&f.thread, ThreadGitRead::Status {})
        .await
        .unwrap_err();
    assert_eq!(err.code(), "not_a_git_repository");
}

async fn console_until(
    f: &Fixture,
    done: impl Fn(&ThreadConsoleView) -> bool,
) -> ThreadConsoleView {
    // Starting a shell takes seconds on a busy Windows machine.
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        let view = f.engine.thread_console(&f.thread, None).await.unwrap();
        if done(&view) {
            return view;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "console never got there: {:?} running={} exit={:?}",
            view.lines,
            view.running,
            view.exit_code
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test]
async fn console_runs_one_command_streams_it_and_cancel_kills_its_tree() {
    let f = fixture(true).await;
    let start = |command: &str| ThreadConsoleAction::Start {
        command: command.into(),
    };
    // The shell on Windows says `/c/x` unless asked for the system's name.
    let pwd = if cfg!(windows) { "pwd -W" } else { "pwd" };
    let line = format!("{pwd}; echo oops >&2; exit 4");
    let view = f
        .engine
        .thread_console_control(&f.thread, start(&line))
        .await
        .unwrap();
    assert!(view.available);
    assert_eq!(view.folder.as_deref(), Some(f.repo.to_str().unwrap()));
    let done = console_until(&f, |v| !v.running).await;
    let texts: Vec<_> = done
        .lines
        .iter()
        .map(|l| (l.kind, l.text.as_str()))
        .collect();
    assert_eq!(texts[0], (ConsoleLineKind::Command, line.as_str()));
    let folder = f.repo.to_str().unwrap().replace('\\', "/");
    assert!(texts.contains(&(ConsoleLineKind::Out, folder.as_str())));
    assert!(texts.contains(&(ConsoleLineKind::Err, "oops")));
    assert_eq!(done.exit_code, Some(4));
    // The cursor returns only newer lines.
    let after = f
        .engine
        .thread_console(&f.thread, Some(done.next))
        .await
        .unwrap();
    assert!(after.lines.is_empty());

    // One command at a time; cancel kills what it started.
    let pid_file = f.repo.join("child.pid");
    f.engine
        .thread_console_control(
            &f.thread,
            start(&format!(
                "sleep 60 & echo $! > '{}'; echo started; wait",
                pid_file.display()
            )),
        )
        .await
        .unwrap();
    console_until(&f, |v| v.lines.iter().any(|l| l.text == "started")).await;
    let busy = f
        .engine
        .thread_console_control(&f.thread, start("echo no"))
        .await
        .unwrap_err();
    assert_eq!(busy.code(), "console_busy");
    let pid = std::fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .to_string();
    f.engine
        .thread_console_control(&f.thread, ThreadConsoleAction::Cancel {})
        .await
        .unwrap();
    let stopped = console_until(&f, |v| !v.running).await;
    assert_eq!(stopped.lines.last().unwrap().text, "Stopped.");
    assert_eq!(stopped.exit_code, None);
    let mut gone = false;
    for _ in 0..50 {
        let state = sh(&f.repo, &format!("ps -o stat= -p {pid} || true"));
        if state.is_empty() || state.starts_with('Z') {
            gone = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(gone, "the background child survived cancel");
}

#[tokio::test]
async fn without_a_console_runner_the_console_is_unavailable() {
    let f = fixture(false).await;
    let view = f.engine.thread_console(&f.thread, None).await.unwrap();
    assert!(!view.available);
    let err = f
        .engine
        .thread_console_control(
            &f.thread,
            ThreadConsoleAction::Start {
                command: "echo hi".into(),
            },
        )
        .await
        .unwrap_err();
    assert_eq!(err.code(), "console_unavailable");
    assert!(err.is_correctable());
}

#[tokio::test]
async fn shutdown_stops_running_console_commands() {
    let f = fixture(true).await;
    f.engine
        .thread_console_control(
            &f.thread,
            ThreadConsoleAction::Start {
                command: "sleep 60".into(),
            },
        )
        .await
        .unwrap();
    console_until(&f, |v| v.running).await;
    f.engine.prepare_for_shutdown().await.unwrap();
    let stopped = console_until(&f, |v| !v.running).await;
    assert_eq!(stopped.lines.last().unwrap().text, "Stopped.");
}

/// A remote delegation's `workspace`: pushed base, and a patch with the
/// unpushed commit, the edit and the new file, never the `.env`, and the
/// person's index untouched.
#[tokio::test]
async fn peer_workspace_carries_what_is_only_here() {
    use base64::Engine as _;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    sh(root, "git init -q --bare origin.git");
    sh(
        root,
        &format!(
            "git clone -q origin.git work 2>/dev/null; cd work && echo one > a.txt && {GIT} add a.txt && {GIT} commit -qm one && git push -q origin HEAD"
        ),
    );
    let work = root.join("work");
    let pushed = sh(&work, "git rev-parse HEAD");
    sh(
        &work,
        &format!("echo two > b.txt && {GIT} add b.txt && {GIT} commit -qm two"),
    );
    sh(
        &work,
        "echo edited > a.txt && echo new > c.txt && echo SECRET=1 > .env && mkdir -p sub && echo k > sub/x.pem",
    );
    let before = sh(&work, "git status --porcelain; git diff --cached --stat");
    let runner = ShellRunner;
    let view = crate::peer_workspace::workspace_of(
        crate::worktree::git::Git::new(&runner),
        &work.join("sub"),
    )
    .await
    .expect("a git folder");
    assert_eq!(
        sh(&work, "git status --porcelain; git diff --cached --stat"),
        before
    );
    assert_eq!(view["base_commit"], Value::String(pushed));
    assert!(view["origin"].as_str().unwrap().ends_with("origin.git"));
    assert!(view["omitted"].is_null());
    let patch = base64::engine::general_purpose::STANDARD
        .decode(view["patch"].as_str().unwrap())
        .unwrap();
    let patch = String::from_utf8(patch).unwrap();
    for file in ["a.txt", "b.txt", "c.txt"] {
        assert!(
            patch.contains(&format!("b/{file}")),
            "{file} missing:\n{patch}"
        );
    }
    assert!(
        !patch.contains(".env") && !patch.contains("x.pem"),
        "{patch}"
    );
    assert_eq!(view["files"], 3);
}

/// Nothing pushed: no base, no patch.
#[tokio::test]
async fn peer_workspace_without_a_pushed_base() {
    let dir = tempfile::tempdir().unwrap();
    sh(
        dir.path(),
        &format!("git init -q && echo x > f && {GIT} add f && {GIT} commit -qm x"),
    );
    let runner = ShellRunner;
    let view =
        crate::peer_workspace::workspace_of(crate::worktree::git::Git::new(&runner), dir.path())
            .await
            .unwrap();
    assert_eq!(view["omitted"], "no_pushed_base");
    assert!(view["patch"].is_null());
}

/// The folder says which toolchains it needs.
#[test]
fn peer_workspace_hints_toolchains_from_marker_files() {
    let dir = tempfile::tempdir().unwrap();
    assert!(crate::peer_workspace::toolchains(dir.path()).is_empty());
    std::fs::write(dir.path().join("Cargo.toml"), "[workspace]\n").unwrap();
    std::fs::write(dir.path().join("package.json"), "{}\n").unwrap();
    assert_eq!(
        crate::peer_workspace::toolchains(dir.path()),
        vec!["rust", "node"]
    );
}

/// A remote task's patch lands in the working tree only when all of it
/// applies; otherwise the folder is left exactly as it was.
#[tokio::test]
async fn remote_work_lands_whole_or_not_at_all() {
    use crate::peer_land::{Landed, apply_patch};
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    sh(
        root,
        &format!(
            "git init -q -b main && echo one > a.txt && {GIT} add a.txt && {GIT} commit -qm one"
        ),
    );
    // What the other machine did: edit a.txt, add b.txt.
    sh(root, "echo two > a.txt && echo new > b.txt && git add -A");
    let patch = sh(root, "git diff --cached --binary HEAD");
    sh(root, "git reset -q --hard HEAD && git clean -fdq");
    let patch = format!("{patch}\n");
    let runner = ShellRunner;
    let git = || crate::worktree::git::Git::new(&runner);

    // The folder as it was sent, plus an unrelated local file: it lands.
    sh(root, "echo mine > local.txt");
    let landed = apply_patch(git(), root, patch.as_bytes()).await;
    assert_eq!(
        landed,
        Landed::Applied {
            dir: root.to_path_buf(),
            files: 2
        }
    );
    assert_eq!(
        std::fs::read_to_string(root.join("a.txt")).unwrap(),
        "two\n"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("b.txt")).unwrap(),
        "new\n"
    );
    assert_eq!(
        sh(root, "git diff --cached --stat"),
        "",
        "the index is untouched"
    );
    assert_eq!(
        sh(root, "git log --oneline | wc -l").trim(),
        "1",
        "no commit"
    );

    // The same file changed here meanwhile: nothing is touched.
    sh(
        root,
        "git checkout -q -- a.txt && rm b.txt && echo theirs > a.txt",
    );
    let landed = apply_patch(git(), root, patch.as_bytes()).await;
    assert!(
        matches!(&landed, Landed::Skipped { why } if why.contains("changed since")),
        "{landed:?}"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("a.txt")).unwrap(),
        "theirs\n"
    );
    assert!(!root.join("b.txt").exists(), "a half-applied patch");

    assert!(matches!(
        apply_patch(git(), root, b"").await,
        Landed::Skipped { .. }
    ));
}

/// A linked environment that runs tasks itself (a cloud): it accepts a
/// delegation, reports it completed with work, and hands that work back as
/// a patch.
struct ScriptedCloud {
    patch: String,
    calls: std::sync::Mutex<Vec<(String, Value)>>,
    /// The task is still running there (it takes messages).
    running: std::sync::atomic::AtomicBool,
    /// The link asks before its work is applied.
    ask: std::sync::atomic::AtomicBool,
}

impl ScriptedCloud {
    fn new(patch: String) -> Arc<Self> {
        Arc::new(Self {
            patch,
            calls: std::sync::Mutex::new(Vec::new()),
            running: std::sync::atomic::AtomicBool::new(false),
            ask: std::sync::atomic::AtomicBool::new(false),
        })
    }
}

#[async_trait]
impl ironclaw_product_contracts::peer::PeerLinkService for ScriptedCloud {
    async fn local_environment(
        &self,
    ) -> Result<
        (
            ironclaw_product_contracts::environment_access::EnvironmentId,
            String,
        ),
        ironclaw_product_contracts::peer::PeerLinkError,
    > {
        Ok((
            ironclaw_product_contracts::environment_access::EnvironmentId::new(
                "0b7c1f6e-1a2b-4c3d-8e9f-001122334455",
            )
            .unwrap(),
            "laptop".into(),
        ))
    }
    async fn links(
        &self,
    ) -> Result<
        Vec<ironclaw_product_contracts::peer::PeerLinkSummary>,
        ironclaw_product_contracts::peer::PeerLinkError,
    > {
        Ok(vec![
            serde_json::from_value(serde_json::json!({
                "environment_id": "9b7c1f6e-1a2b-4c3d-8e9f-001122334455",
                "label": "Cloud",
                "urls": ["https://cloud.example"],
                "access": "operate",
                "linked_at": "2026-12-01T00:00:00Z",
                "expires_at": "2099-01-01T00:00:00Z",
            }))
            .unwrap(),
        ])
    }
    async fn link(
        &self,
        _: ironclaw_product_contracts::peer::LinkEnvironmentRequest,
    ) -> Result<
        ironclaw_product_contracts::peer::PeerLinkSummary,
        ironclaw_product_contracts::peer::PeerLinkError,
    > {
        Err(ironclaw_product_contracts::peer::PeerLinkError::Unavailable)
    }
    async fn forget(
        &self,
        _: &str,
    ) -> Result<bool, ironclaw_product_contracts::peer::PeerLinkError> {
        Ok(false)
    }
    async fn set_preference(
        &self,
        _: &str,
        _: ironclaw_product_contracts::peer::BalancePreference,
    ) -> Result<
        ironclaw_product_contracts::peer::PeerLinkSummary,
        ironclaw_product_contracts::peer::PeerLinkError,
    > {
        Err(ironclaw_product_contracts::peer::PeerLinkError::Unavailable)
    }
    async fn call_tool(
        &self,
        _environment_id: &str,
        tool: &str,
        request: ironclaw_product_contracts::peer::PeerToolRequest,
    ) -> Result<Value, ironclaw_product_contracts::peer::PeerLinkError> {
        use base64::Engine as _;
        self.calls
            .lock()
            .unwrap()
            .push((tool.to_string(), request.input.clone()));
        use std::sync::atomic::Ordering::SeqCst;
        let running = self.running.load(SeqCst);
        Ok(match (tool, request.input["action"].as_str()) {
            ("t3_delegate", _) => serde_json::json!({"ok": true, "taskId": "cloud-1"}),
            ("t3_thread", Some("send")) if running => {
                serde_json::json!({"ok": true, "taskId": "cloud-1", "queued": 1})
            }
            ("t3_thread", Some("send")) => serde_json::json!({
                "ok": false, "error": "not_running", "message": "That run has finished.",
            }),
            ("t3_task", Some("status")) if running => serde_json::json!({
                "ok": true, "taskId": "cloud-1", "status": "running",
                "progress": {"message": "Working"},
            }),
            ("t3_task", Some("changes")) => serde_json::json!({
                "ok": true,
                "patch": base64::engine::general_purpose::STANDARD.encode(&self.patch),
            }),
            ("t3_task", _) => serde_json::json!({
                "ok": true, "taskId": "cloud-1", "status": "completed",
                "summary": "Built it.", "branch": "verpin/build-ab12", "repo": "o/r",
                "work": if self.ask.load(SeqCst) {
                    serde_json::json!({"files": 1, "apply": "ask"})
                } else {
                    serde_json::json!({"files": 1})
                },
            }),
            _ => serde_json::json!({"ok": false, "error": "unsupported", "message": "no"}),
        })
    }
    async fn resources(
        &self,
        _: &str,
    ) -> Result<
        ironclaw_product_contracts::peer::EnvironmentResources,
        ironclaw_product_contracts::peer::PeerLinkError,
    > {
        Err(ironclaw_product_contracts::peer::PeerLinkError::Unavailable)
    }
}

/// The composer's "send to a linked computer": the thread's conversation
/// and folder go there as one task, and when it completes its work is in
/// this folder and the result says so.
#[tokio::test]
async fn an_offloaded_thread_gets_its_work_back_in_its_folder() {
    let f = fixture(false).await;
    sh(
        &f.repo,
        "git init -q --bare ../origin.git && git remote add origin ../origin.git && git push -q origin main",
    );
    // The work the cloud will do: one new file.
    sh(&f.repo, "echo built > out.txt && git add out.txt");
    let patch = format!("{}\n", sh(&f.repo, "git diff --cached --binary HEAD"));
    sh(&f.repo, "git reset -q HEAD && rm out.txt");
    // A local edit that is not pushed travels with the task.
    sh(&f.repo, "echo wip >> a.txt");
    let cloud = ScriptedCloud::new(patch);
    f.engine.set_peer_links(cloud.clone());
    let ctx = crate::engine::CallContext::as_thread(&f.thread, None);

    let refused = f.engine.offload(&ctx, " ", None, &[]).await.unwrap_err();
    assert!(refused.to_string().contains("linked computer"), "{refused}");

    let view = f
        .engine
        .offload(&ctx, "cloud", Some("  "), &[])
        .await
        .unwrap();
    assert_eq!(view["environment"], "Cloud");
    let task_id = view["taskId"].as_str().expect("a task").to_string();
    {
        let calls = cloud.calls.lock().unwrap();
        let (tool, launch) = &calls[0];
        assert_eq!(tool, "t3_delegate");
        assert!(
            launch["task"]
                .as_str()
                .unwrap()
                .starts_with("Continue this thread"),
            "an empty composer continues the work: {launch}"
        );
        assert_eq!(launch["workspace"]["files"], 1, "the local edit travels");
        assert!(launch["workspace"]["patch"].is_string());
        assert_eq!(
            launch["workspace"]["hints"]["toolchains"],
            serde_json::json!([])
        );
    }

    f.engine
        .store()
        .exec("UPDATE orch_remote_tasks SET next_poll_at = 0", Vec::new())
        .await
        .unwrap();
    f.engine.follow_remote_tasks().await.unwrap();

    assert_eq!(
        std::fs::read_to_string(f.repo.join("out.txt")).unwrap(),
        "built\n",
        "the cloud's file is in the folder"
    );
    assert!(
        std::fs::read_to_string(f.repo.join("a.txt"))
            .unwrap()
            .ends_with("wip\n"),
        "the local edit is still there"
    );
    let task = f
        .engine
        .store()
        .task(&TaskId::new(task_id).unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(task.status, TaskStatus::Completed);
    let result = task.result.unwrap();
    assert!(
        result.contains("Built it.")
            && result.contains("are now in")
            && result.contains("(Ran on Cloud.)"),
        "{result}"
    );
    let calls = cloud.calls.lock().unwrap();
    assert!(
        calls
            .iter()
            .any(|(tool, input)| tool == "t3_task" && input["action"] == "changes"),
        "the work was read back over the link"
    );
}

/// The composer's button while the thread's task still runs there talks to
/// that task; a link that asks first holds the work until `t3_task land`;
/// attached files travel in the launch.
#[tokio::test]
async fn a_running_cloud_task_takes_messages_and_an_asking_link_waits_to_land() {
    use crate::peer_offload::OffloadFile;
    use std::sync::atomic::Ordering::SeqCst;
    let f = fixture(false).await;
    sh(
        &f.repo,
        "git init -q --bare ../origin.git && git remote add origin ../origin.git && git push -q origin main",
    );
    sh(&f.repo, "echo built > out.txt && git add out.txt");
    let patch = format!("{}\n", sh(&f.repo, "git diff --cached --binary HEAD"));
    sh(&f.repo, "git reset -q HEAD && rm out.txt");
    let cloud = ScriptedCloud::new(patch);
    cloud.running.store(true, SeqCst);
    cloud.ask.store(true, SeqCst);
    f.engine.set_peer_links(cloud.clone());
    let ctx = crate::engine::CallContext::as_thread(&f.thread, None);

    let files = [OffloadFile {
        name: "spec.pdf".into(),
        data: "aGVsbG8=".into(),
    }];
    let started = f
        .engine
        .offload(&ctx, "Cloud", Some("build it"), &files)
        .await
        .unwrap();
    let task_id = started["taskId"].as_str().unwrap().to_string();
    assert_eq!(
        cloud.calls.lock().unwrap()[0].1["attachments"],
        serde_json::json!([{"name": "spec.pdf", "data": "aGVsbG8="}]),
        "attached files ride in the launch"
    );

    // Still running there: what is typed next goes to that task.
    let steered = f
        .engine
        .offload(&ctx, "Cloud", Some("also run the tests"), &[])
        .await
        .unwrap();
    assert_eq!(steered["steered"], true, "{steered}");
    assert_eq!(steered["taskId"], task_id.as_str(), "no second task");
    {
        let calls = cloud.calls.lock().unwrap();
        let (tool, input) = calls.last().unwrap();
        assert_eq!(tool, "t3_thread");
        assert_eq!(input["thread"], "cloud-1");
        assert_eq!(input["message"], "also run the tests");
        assert_eq!(calls.iter().filter(|(t, _)| t == "t3_delegate").count(), 1);
    }
    let nothing_typed = f
        .engine
        .offload(&ctx, "Cloud", None, &[])
        .await
        .unwrap_err();
    assert!(
        nothing_typed.to_string().contains("still running"),
        "{nothing_typed}"
    );

    // It completes; the link asks first, so the folder is left alone.
    cloud.running.store(false, SeqCst);
    f.engine
        .store()
        .exec("UPDATE orch_remote_tasks SET next_poll_at = 0", Vec::new())
        .await
        .unwrap();
    f.engine.follow_remote_tasks().await.unwrap();
    assert!(!f.repo.join("out.txt").exists(), "applied without asking");
    let id = TaskId::new(task_id.clone()).unwrap();
    let result = f
        .engine
        .store()
        .task(&id)
        .await
        .unwrap()
        .unwrap()
        .result
        .unwrap();
    assert!(
        result.contains("asks first") && result.contains(&task_id),
        "{result}"
    );

    // The person says yes.
    let landed = f
        .engine
        .call_tool(
            "t3_task",
            &ctx,
            &serde_json::json!({"action": "land", "task_id": task_id}),
        )
        .await;
    assert_eq!(landed["landed"], true, "{landed}");
    assert_eq!(
        std::fs::read_to_string(f.repo.join("out.txt")).unwrap(),
        "built\n"
    );

    // With the task finished, the next send starts a new one.
    let next = f
        .engine
        .offload(&ctx, "Cloud", Some("next step"), &[])
        .await
        .unwrap();
    assert_ne!(next["taskId"], task_id.as_str());
    assert!(next.get("steered").is_none(), "{next}");

    // The agent picks the machine size for a task it sends to the cloud.
    f.engine
        .call_tool(
            "t3_delegate",
            &ctx,
            &serde_json::json!({"task": "cargo test", "environment": "Cloud", "machine": "xlarge"}),
        )
        .await;
    let calls = cloud.calls.lock().unwrap();
    let launch = &calls
        .iter()
        .rev()
        .find(|(t, _)| t == "t3_delegate")
        .unwrap()
        .1;
    assert_eq!(launch["machine"], "xlarge", "{launch}");
}
