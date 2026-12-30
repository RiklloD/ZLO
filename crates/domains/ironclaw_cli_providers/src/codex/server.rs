//! The `codex app-server` process: spawned in its own process group, spoken
//! to over stdio (JSON-RPC), and ended with its whole group.

use std::collections::VecDeque;
use std::path::Path;
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use ironclaw_host_os::process::GroupCommand as _;
use ironclaw_orchestrator::runtime::{RuntimeError, TurnEndStatus, TurnOutcome};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::mpsc;

use super::CodexConfig;
use crate::rpc::{self, Inbound, RpcClient, RpcError};

/// Codex features that let the agent spawn its own subagents.
const CODEX_SUBAGENT_FEATURES: [&str; 2] = ["multi_agent", "multi_agent_v2"];

/// How long an app-server may drain after stdin closes before its group is killed.
const DRAIN: Duration = Duration::from_secs(10);

/// The error of a turn whose app-server went away; [`explain_exit`] adds why.
pub(super) const EXITED: &str = "codex app-server exited before the turn completed";

/// The end of what the app-server wrote to stderr, for the turn's error when
/// it dies.
#[derive(Clone, Default)]
pub(super) struct StderrTail(Arc<Mutex<VecDeque<String>>>);

impl StderrTail {
    const LINES: usize = 40;

    fn push(&self, line: String) {
        let mut lines = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if lines.len() == Self::LINES {
            lines.pop_front();
        }
        lines.push_back(line);
    }

    /// The line that says what went wrong: the last that names an error,
    /// else the last before a closing `note:`; a Rust panic says where on
    /// the line before.
    fn cause(&self) -> Option<String> {
        let lines = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let lines: Vec<String> = lines
            .iter()
            .map(|line| super::notices::strip_escapes(line).trim().to_string())
            .filter(|line| !line.is_empty() && !line.to_ascii_lowercase().starts_with("note:"))
            .collect();
        let names_error = |line: &String| {
            let lower = line.to_ascii_lowercase();
            let word = lower.split([':', ' ', '[']).next().unwrap_or_default(); // silent-ok: `split` always yields one part
            (word.ends_with("error") || word == "fatal") && lower.contains(':')
        };
        let at = lines
            .iter()
            .rposition(names_error)
            .or_else(|| lines.len().checked_sub(1))?;
        let from = match at.checked_sub(1) {
            Some(before) if lines[before].contains("panicked at") => before,
            _ => at,
        };
        crate::approval_reason::bounded(&lines[from..=at].join(" "))
    }
}

/// `outcome` with why the app-server went away, when that is what ended it.
pub(super) fn explain_exit(
    outcome: TurnOutcome,
    exit: Option<ExitStatus>,
    stderr: &StderrTail,
) -> TurnOutcome {
    if outcome.status != TurnEndStatus::Failed || outcome.error.as_deref() != Some(EXITED) {
        return outcome;
    }
    let how = exit
        .map(|status| format!(" ({status})"))
        .unwrap_or_default(); // silent-ok: no status known, nothing to add
    let why = stderr
        .cause()
        .map(|why| format!(": {why}"))
        .unwrap_or_default(); // silent-ok: it said nothing
    TurnOutcome {
        error: Some(format!("{EXITED}{how}{why}")),
        ..outcome
    }
}

/// One `codex app-server` over stdio in its own process group.
pub(super) fn spawn_app_server(
    config: &CodexConfig,
    cwd: &Path,
) -> Result<(Child, i32), RuntimeError> {
    let mut cmd = Command::new(&config.binary);
    cmd.arg("app-server");
    // Subagents are orchestrator threads (`t3_delegate`), never Codex's
    // own hidden ones.
    for feature in CODEX_SUBAGENT_FEATURES {
        cmd.args(["--disable", feature]);
    }
    cmd.args(["--listen", "stdio://"])
        // Keep the CLI's ChatGPT login; never an API-key override.
        .env_remove("OPENAI_API_KEY")
        .env_remove("CODEX_API_KEY")
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .lead_group()
        .kill_on_drop(true);
    let child = rpc::start(&mut cmd)
        .map_err(|e| RuntimeError::Unavailable(format!("spawn codex: {}", e.kind())))?;
    let pgid = rpc::group_of(&child)
        .ok_or_else(|| RuntimeError::Unavailable("codex exited at spawn".into()))?;
    Ok((child, pgid))
}

pub(super) fn connect(
    child: &mut Child,
    pgid: i32,
) -> Result<(RpcClient, mpsc::UnboundedReceiver<Inbound>), RuntimeError> {
    let (client, inbound, _stderr) = connect_bounded(child, pgid, rpc::WRITE_TIMEOUT)?;
    Ok((client, inbound))
}

/// [`connect`] with another per-frame write bound.
pub(super) fn connect_bounded(
    child: &mut Child,
    pgid: i32,
    write_timeout: Duration,
) -> Result<(RpcClient, mpsc::UnboundedReceiver<Inbound>, StderrTail), RuntimeError> {
    let (Some(stdin), Some(stdout), Some(stderr)) =
        (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        crate::rpc::kill_group(pgid, "codex: half-spawned child");
        return Err(RuntimeError::Unavailable("codex stdio unavailable".into()));
    };
    let tail = StderrTail::default();
    let kept = tail.clone();
    tokio::spawn(async move {
        let mut lines = BufReader::new(stderr).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            tracing::debug!(target: "codex", "stderr: {line}");
            kept.push(line);
        }
    });
    let (client, inbound) = RpcClient::start_bounded(stdin, stdout, "codex", write_timeout);
    Ok((client, inbound, tail))
}

/// `initialize` + `initialized`.
pub(super) async fn handshake(client: &RpcClient) -> Result<Value, RpcError> {
    let init = client
        .request(
            "initialize",
            json!({
                "clientInfo": {"name": "ironclaw", "title": "IronClaw", "version": env!("CARGO_PKG_VERSION")},
                "capabilities": null,
            }),
            Duration::from_secs(20),
        )
        .await?;
    client.notify("initialized", None)?;
    Ok(init)
}

/// After the turn: let the server drain on stdin EOF, then make sure the
/// whole group is gone. How it ended, when it did by itself.
pub(super) async fn close_server(child: &mut Child, pgid: i32) -> Option<ExitStatus> {
    match tokio::time::timeout(DRAIN, child.wait()).await {
        Ok(exit) => {
            crate::rpc::kill_group(pgid, "codex: server group");
            exit.ok() // silent-ok: only the words of an error, which stands without it
        }
        Err(_) => {
            rpc::end_group(child, pgid, rpc::KILL_GRACE).await;
            None
        }
    }
}
