//! The `codex app-server` process: spawned in its own process group, spoken
//! to over stdio (JSON-RPC), and ended with its whole group.

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use ironclaw_host_os::process::GroupCommand as _;
use ironclaw_orchestrator::runtime::RuntimeError;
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
    connect_bounded(child, pgid, rpc::WRITE_TIMEOUT)
}

/// [`connect`] with another per-frame write bound.
pub(super) fn connect_bounded(
    child: &mut Child,
    pgid: i32,
    write_timeout: Duration,
) -> Result<(RpcClient, mpsc::UnboundedReceiver<Inbound>), RuntimeError> {
    let (Some(stdin), Some(stdout), Some(stderr)) =
        (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        crate::rpc::kill_group(pgid, "codex: half-spawned child");
        return Err(RuntimeError::Unavailable("codex stdio unavailable".into()));
    };
    tokio::spawn(async move {
        let mut lines = BufReader::new(stderr).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            tracing::debug!(target: "codex", "stderr: {line}");
        }
    });
    Ok(RpcClient::start_bounded(
        stdin,
        stdout,
        "codex",
        write_timeout,
    ))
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
/// whole group is gone.
pub(super) async fn close_server(child: &mut Child, pgid: i32) {
    if tokio::time::timeout(DRAIN, child.wait()).await.is_err() {
        rpc::end_group(child, pgid, rpc::KILL_GRACE).await;
    } else {
        crate::rpc::kill_group(pgid, "codex: server group");
    }
}
