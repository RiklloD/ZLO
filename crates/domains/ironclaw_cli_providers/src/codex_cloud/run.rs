//! One `codex exec --cloud` process: the prompt goes in on stdin, the JSON
//! event stream comes out, and the session's record is kept in step.

use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::Arc;
use std::time::Duration;

use ironclaw_host_api::ids::ThreadId;
use ironclaw_orchestrator::model::now_ms;
use ironclaw_orchestrator::runtime::{RuntimeError, TurnOutcome};
use nix::sys::signal::{Signal, killpg};
use nix::unistd::Pid;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStderr, ChildStdout, Command};
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;

use super::record::{self, SessionRecord};
use super::verdict::{Exit, Reading, Remote, Shown};
use super::{CodexCloudConfig, account};
use crate::bridge::CliBridge;
use crate::journal;
use crate::rpc;

/// One event line longer than this ends the reading.
const MAX_LINE: u64 = 8 * 1024 * 1024;
/// How much of the CLI's last words is kept, for known phrases only.
const STDERR_TAIL: usize = 8 * 1024;
/// How long the CLI may take to exit once its stream closed.
const EXIT_GRACE: Duration = Duration::from_secs(10);

/// What the CLI gets from ZLO's environment. Everything else stays here:
/// API keys and base URLs (which would bill or reroute the run) and any
/// token of ZLO's own.
const PASSED_ENV: [&str; 16] = [
    "PATH",
    "HOME",
    "LANG",
    "LC_ALL",
    "TMPDIR",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
    "http_proxy",
    "https_proxy",
    "all_proxy",
    "no_proxy",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "CODEX_CA_CERTIFICATE",
];

/// The command of one turn. The person's Codex config is ignored, and
/// `--env` is always named for a new thread: without it Codex would derive
/// a project from the local folder.
pub(super) fn command(
    config: &CodexCloudConfig,
    cwd: &Path,
    session: &SessionRecord,
    effort: Option<&str>,
) -> Command {
    let mut cmd = Command::new(&config.binary);
    cmd.arg("exec");
    match &session.cloud_thread {
        Some(_) => cmd.args(["resume", "--cloud"]),
        None => cmd
            .arg("--cloud")
            .arg(format!("--env={}", session.environment)),
    };
    cmd.args(["--json", "--ignore-user-config", "--skip-git-repo-check"])
        // The sign-in ZLO checked, and only as a ChatGPT one.
        .args(["-c", "forced_login_method=\"chatgpt\""])
        .args(["-c", "cli_auth_credentials_store=\"file\""]);
    if let Some(effort) = effort {
        cmd.arg(format!("--effort={effort}"));
    }
    match &session.cloud_thread {
        // Cloud keeps the thread's environment and model.
        Some(id) => {
            cmd.arg(id);
        }
        None => {
            if let Some(model) = &session.model {
                cmd.arg(format!("--model={model}"));
            }
        }
    }
    // The prompt is read from stdin: it never shows in a process list.
    cmd.arg("-")
        .env_clear()
        .envs(
            PASSED_ENV
                .iter()
                .filter_map(|name| std::env::var_os(name).map(|value| (*name, value))),
        )
        .env("CODEX_HOME", &config.codex_home)
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .kill_on_drop(true);
    cmd
}

pub(super) struct Run {
    pub(super) config: Arc<CodexCloudConfig>,
    // arch-exempt: optional_arc, a host without the gateway has no live view, plan #25
    pub(super) bridge: Option<Arc<CliBridge>>,
    pub(super) thread: ThreadId,
    pub(super) run_id: String,
    pub(super) prompt: String,
    /// The session as sent, with this run open.
    pub(super) session: SessionRecord,
    /// The session before this run: what it goes back to when nothing was
    /// sent.
    pub(super) before: SessionRecord,
    pub(super) record_file: PathBuf,
    pub(super) transcript: PathBuf,
    pub(super) stop: watch::Receiver<bool>,
}

impl Run {
    /// Drive the CLI to its end and settle the session's record. The
    /// process group is gone when this returns.
    pub(super) async fn drive(mut self, child: &mut Child, pgid: i32) -> TurnOutcome {
        let (reading, exit, stopped, stderr) = self.follow(child, pgid).await;
        let (outcome, remote) = reading.verdict(exit, stopped, &stderr);
        tracing::debug!(?exit, stopped, ?remote, "codex cloud: run ended");
        let rows: Vec<_> = journal::entries(reading.steps)
            .into_iter()
            .map(|row| ironclaw_orchestrator::runtime::HistoryMessage {
                run_id: Some(self.run_id.clone()),
                ..row
            })
            .collect();
        if !rows.is_empty() {
            journal::append(&self.transcript, &rows).await;
        }
        let settled = match remote {
            Remote::NotSent => Some(self.before),
            Remote::Over => {
                self.session.open_run = None;
                Some(self.session)
            }
            // Stays open on disk.
            Remote::Unknown => None,
        };
        if let Some(settled) = settled
            && let Err(error) = record::save(&self.record_file, &settled).await
        {
            // The record still says "sent": later turns ask the person first.
            tracing::debug!(%error, "codex cloud: session record not settled");
        }
        outcome
    }

    async fn follow(&mut self, child: &mut Child, pgid: i32) -> (Reading, Exit, bool, String) {
        let mut reading = Reading::default();
        let (Some(mut stdin), Some(stdout), Some(stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            rpc::end_group(child, pgid, Duration::ZERO).await;
            reading.broken = true;
            return (reading, Exit::Forced, false, String::new());
        };
        let prompt = std::mem::take(&mut self.prompt).into_bytes();
        tokio::spawn(async move {
            // Closing stdin (the drop) is what submits the prompt.
            if let Err(error) = stdin.write_all(&prompt).await {
                tracing::debug!(error = %error.kind(), "codex cloud: prompt not taken");
            }
        });
        let stderr = tokio::spawn(tail(stderr));
        let mut events = events(stdout);

        let mut stopped = false;
        let mut forced = false;
        // Set once the CLI was asked to interrupt the Cloud turn.
        let mut deadline: Option<Instant> = None;
        loop {
            let until = deadline.unwrap_or_else(Instant::now);
            tokio::select! {
                event = events.recv() => {
                    match event {
                        None => break,
                        Some(Some(event)) => {
                            if let Some(shown) = reading.push(&event, now_ms()) {
                                self.show(shown, &mut reading).await;
                            }
                        }
                        Some(None) => reading.broken = true,
                    }
                    if reading.broken && deadline.is_none() {
                        interrupt(pgid);
                        deadline = Some(Instant::now() + self.config.stop_grace);
                    }
                }
                Ok(()) = self.stop.changed(), if !stopped => {
                    stopped = true;
                    if deadline.is_none() {
                        interrupt(pgid);
                        deadline = Some(Instant::now() + self.config.stop_grace);
                    }
                }
                () = tokio::time::sleep_until(until), if deadline.is_some() => {
                    forced = true;
                    break;
                }
            }
        }
        let exit = if forced {
            rpc::end_group(child, pgid, Duration::ZERO).await;
            Exit::Forced
        } else {
            match tokio::time::timeout(EXIT_GRACE, child.wait()).await {
                Ok(Ok(status)) => exit_of(status),
                Ok(Err(_)) | Err(_) => {
                    rpc::end_group(child, pgid, Duration::ZERO).await;
                    Exit::Forced
                }
            }
        };
        // Helpers of the CLI go with it, which also closes its stderr.
        rpc::kill_group(pgid, "codex cloud: end of run");
        let stderr = match tokio::time::timeout(rpc::KILL_GRACE, stderr).await {
            Ok(Ok(text)) => text,
            // Unread last words must not read as "no error".
            Ok(Err(_)) | Err(_) => {
                reading.broken |= stopped;
                String::new()
            }
        };
        (reading, exit, stopped, stderr)
    }

    async fn show(&mut self, shown: Shown, reading: &mut Reading) {
        let (thread, run) = (&self.thread, self.run_id.as_str());
        let bridge = self.bridge.as_deref();
        match shown {
            Shown::Thread(id) => {
                if let Err(reason) = self.opened(id).await {
                    tracing::debug!(reason, "codex cloud: run abandoned");
                    reading.broken = true;
                }
            }
            Shown::Text(text) => {
                if let Some(bridge) = bridge {
                    bridge.text_delta(thread, run, &text, true);
                }
            }
            Shown::Thinking(text) => {
                if let Some(bridge) = bridge {
                    bridge.thinking_delta(thread, run, &text, true);
                }
            }
            Shown::ToolStarted { id, tool, subject } => {
                if let Some(bridge) = bridge {
                    bridge.tool_observed(thread, run, &tool, subject.as_deref(), &id);
                }
            }
            Shown::ToolEnded {
                id,
                tool,
                subject,
                failed,
            } => {
                if let Some(bridge) = bridge {
                    bridge.tool_observed(thread, run, &tool, subject.as_deref(), &id);
                    bridge.tool_finished(thread, run, &id, failed);
                }
            }
        }
    }

    /// Codex named the Cloud thread: it must be the one asked for, on the
    /// account that was checked, and its id is durable before the turn is
    /// followed any further.
    async fn opened(&mut self, id: String) -> Result<(), &'static str> {
        if self
            .session
            .cloud_thread
            .as_ref()
            .is_some_and(|asked| *asked != id)
        {
            return Err("another Cloud thread answered");
        }
        self.session.cloud_thread = Some(id);
        if let Err(error) = record::save(&self.record_file, &self.session).await {
            tracing::debug!(%error, "codex cloud: Cloud thread id not saved");
            return Err("the Cloud thread id was not saved");
        }
        match account::signed_in(&self.config.login_file()).await {
            Ok(account) if account == self.session.account => Ok(()),
            _ => Err("the sign-in changed while the run started"),
        }
    }
}

/// SIGINT: the CLI asks Cloud to interrupt the turn, then exits.
fn interrupt(pgid: i32) {
    if let Err(error) = killpg(Pid::from_raw(pgid), Signal::SIGINT) {
        tracing::debug!(%error, "codex cloud: SIGINT failed");
    }
}

fn exit_of(status: ExitStatus) -> Exit {
    match (status.code(), status.signal()) {
        (Some(code), _) => Exit::Code(code),
        (None, Some(signal)) => Exit::Signal(signal),
        (None, None) => Exit::Forced,
    }
}

/// The stream's events, in order; `None` for a line that is not one, after
/// which nothing more is read.
fn events(stdout: ChildStdout) -> mpsc::Receiver<Option<Value>> {
    let (tx, rx) = mpsc::channel(64);
    tokio::spawn(async move {
        let mut reader = BufReader::new(stdout);
        let mut line = Vec::new();
        loop {
            line.clear();
            let event = match (&mut reader)
                .take(MAX_LINE)
                .read_until(b'\n', &mut line)
                .await
            {
                Ok(0) => return,
                Ok(_) if line.iter().all(u8::is_ascii_whitespace) => continue,
                Ok(_) => serde_json::from_slice::<Value>(&line).ok(), // silent-ok: `None` tells the reader the stream broke
                Err(error) => {
                    tracing::debug!(error = %error.kind(), "codex cloud: stream not readable");
                    None
                }
            };
            let last = event.is_none();
            if tx.send(event).await.is_err() || last {
                break;
            }
        }
        // Drained, so a CLI still writing is not stuck on a full pipe.
        if let Err(error) = tokio::io::copy(&mut reader, &mut tokio::io::sink()).await {
            tracing::debug!(error = %error.kind(), "codex cloud: stream not drained");
        }
    });
    rx
}

async fn tail(mut stderr: ChildStderr) -> String {
    let mut kept: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        match stderr.read(&mut chunk).await {
            Ok(0) => break,
            Ok(n) => {
                kept.extend(chunk.iter().take(n));
                let over = kept.len().saturating_sub(STDERR_TAIL);
                kept.drain(..over);
            }
            Err(error) => {
                tracing::debug!(error = %error.kind(), "codex cloud: stderr not readable");
                break;
            }
        }
    }
    String::from_utf8_lossy(&kept).into_owned()
}

/// What a session is refused with before anything is spawned.
pub(super) fn rejected(message: impl Into<String>) -> RuntimeError {
    RuntimeError::Rejected(message.into())
}
