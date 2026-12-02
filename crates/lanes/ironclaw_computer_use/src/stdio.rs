//! One engine process spoken to over newline-delimited JSON-RPC on stdio
//! (MCP). Dropping a [`StdioServer`] kills the process, so a cancelled,
//! timed-out or failed call can never leave a late reply behind for the next
//! call to read.

use std::process::Stdio;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

use crate::config::{ComputerUseConfig, INHERITED_ENV};
use crate::engine::Engine;
use crate::error::ComputerUseError;

const PROTOCOL_VERSION: &str = "2025-03-26";
const SERVER_ERROR_CHARS: usize = 300;

pub(crate) struct StdioServer {
    child: Child,
    /// The engine's process group (it leads one), killed whole so a helper
    /// it started cannot outlive it. Only signalled while the leader is
    /// unreaped (its pid, and so the group id, cannot be reused yet); `None`
    /// once it has been signalled or the leader reaped.
    #[cfg(unix)]
    group: Option<rustix::process::Pid>,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
    max_message_bytes: usize,
}

impl StdioServer {
    /// Spawn `engine` and run the MCP handshake. It starts in its package
    /// folder with a scrubbed environment plus the package's own variables
    /// and `session_env` (this session's cursor file and screenshot switch).
    pub(crate) async fn start(
        engine: &Engine,
        config: &ComputerUseConfig,
        session_env: &[(String, String)],
    ) -> Result<Self, ComputerUseError> {
        #[cfg(target_os = "linux")]
        if engine.speaks_open_computer_use() {
            enable_linux_accessibility().await;
        }
        let mut command = Command::new(&engine.executable);
        command
            .args(&engine.args)
            .current_dir(&engine.root)
            .env_clear();
        for name in INHERITED_ENV {
            if let Ok(value) = std::env::var(name) {
                command.env(name, value);
            }
        }
        command
            .envs(
                engine
                    .env
                    .iter()
                    .chain(session_env)
                    .map(|(k, v)| (k.as_str(), v.as_str())),
            )
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        #[cfg(unix)]
        command.process_group(0);
        let mut child = command
            .spawn()
            .map_err(|error| ComputerUseError::Spawn { kind: error.kind() })?;
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            return Err(ComputerUseError::Exited);
        };
        #[cfg(unix)]
        let group = child
            .id()
            .and_then(|pid| rustix::process::Pid::from_raw(pid as i32));
        let mut server = Self {
            #[cfg(unix)]
            group,
            child,
            stdin,
            stdout: BufReader::new(stdout),
            next_id: 0,
            max_message_bytes: config.max_message_bytes,
        };
        server
            .request(
                "initialize",
                json!({
                    "protocolVersion": PROTOCOL_VERSION,
                    "capabilities": {},
                    "clientInfo": {"name": "ironclaw-computer-use", "version": env!("CARGO_PKG_VERSION")},
                }),
                config.start_timeout,
            )
            .await?;
        server.notify("notifications/initialized").await?;
        Ok(server)
    }

    pub(crate) fn alive(&mut self) -> bool {
        // An exited leader is still a zombie here (looked at, not reaped):
        // end its group while the id is still its own, then reap.
        // The answer comes from the probe alone while it works, so the
        // leader is never reaped between looking and signalling.
        #[cfg(unix)]
        if let Some(group) = self.group {
            match rustix::process::waitid(
                rustix::process::WaitId::Pid(group),
                rustix::process::WaitIdOptions::EXITED
                    | rustix::process::WaitIdOptions::NOHANG
                    | rustix::process::WaitIdOptions::NOWAIT,
            ) {
                Ok(None) => return true,
                Ok(Some(_exited)) => self.kill_group(),
                // Not ours to probe any more (reaped elsewhere): never
                // signal the old id.
                Err(_) => self.group = None,
            }
        }
        matches!(self.child.try_wait(), Ok(None))
    }

    /// Kill the engine's process group, once, while the leader is unreaped.
    #[cfg(unix)]
    fn kill_group(&mut self) {
        if let Some(group) = self.group.take()
            && let Err(error) =
                rustix::process::kill_process_group(group, rustix::process::Signal::KILL)
            && error != rustix::io::Errno::SRCH
        {
            tracing::debug!(%error, "computer-use engine process group not killed");
        }
    }

    /// One request; replies with another id and notifications are skipped.
    pub(crate) async fn request(
        &mut self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, ComputerUseError> {
        self.next_id += 1;
        let id = self.next_id;
        let exchange = async {
            self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
                .await?;
            loop {
                let line = self.read_line().await?;
                let Ok(message) = serde_json::from_slice::<Value>(&line) else {
                    continue; // silent-ok: stray non-JSON output is not a reply
                };
                if message.get("id").and_then(Value::as_u64) != Some(id) {
                    continue;
                }
                if let Some(error) = message.get("error") {
                    let text = error
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("request failed");
                    return Err(ComputerUseError::Server {
                        message: text.chars().take(SERVER_ERROR_CHARS).collect(),
                    });
                }
                return message
                    .get("result")
                    .cloned()
                    .ok_or(ComputerUseError::Protocol);
            }
        };
        tokio::time::timeout(timeout, exchange)
            .await
            .map_err(|_elapsed| ComputerUseError::Timeout)?
    }

    pub(crate) async fn notify(&mut self, method: &str) -> Result<(), ComputerUseError> {
        self.send(&json!({"jsonrpc": "2.0", "method": method}))
            .await
    }

    /// Close stdin and kill; waits briefly so the child is reaped. The group
    /// goes first, while the leader is unreaped.
    pub(crate) async fn shutdown(mut self) {
        #[cfg(unix)]
        self.kill_group();
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the process is being killed anyway"
        )]
        let _ = self.stdin.shutdown().await;
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the child may have exited already"
        )]
        let _ = self.child.start_kill();
        #[expect(
            clippy::let_underscore_must_use,
            reason = "kill_on_drop backs up a reap that does not finish in time"
        )]
        let _ = tokio::time::timeout(Duration::from_secs(2), self.child.wait()).await;
    }

    async fn send(&mut self, message: &Value) -> Result<(), ComputerUseError> {
        let mut line = serde_json::to_vec(message).map_err(|_error| ComputerUseError::Protocol)?;
        line.push(b'\n');
        self.stdin
            .write_all(&line)
            .await
            .map_err(ComputerUseError::io)?;
        self.stdin.flush().await.map_err(ComputerUseError::io)
    }

    /// One line, bounded before it is buffered.
    async fn read_line(&mut self) -> Result<Vec<u8>, ComputerUseError> {
        let limit = self.max_message_bytes;
        let mut line = Vec::new();
        loop {
            let buffer = self.stdout.fill_buf().await.map_err(ComputerUseError::io)?;
            if buffer.is_empty() {
                return Err(ComputerUseError::Exited);
            }
            let (take, done) = match buffer.iter().position(|byte| *byte == b'\n') {
                Some(end) => (end, true),
                None => (buffer.len(), false),
            };
            if line.len() + take > limit {
                return Err(ComputerUseError::MessageTooLarge { limit });
            }
            line.extend_from_slice(&buffer[..take]);
            self.stdout.consume(if done { take + 1 } else { take });
            if done {
                return Ok(line);
            }
        }
    }
}
impl Drop for StdioServer {
    /// `kill_on_drop` ends the engine itself; this ends anything it started
    /// in its process group (a daemon its launcher script ran, say). Runs
    /// before the child field is dropped, so the leader is still unreaped
    /// unless `alive` or `shutdown` reaped it, and they cleared the group.
    fn drop(&mut self) {
        #[cfg(unix)]
        self.kill_group();
    }
}

/// Upstream Open Computer Use needs desktop accessibility enabled on Linux
/// (Cua Driver turns it on itself). Enable GNOME's toolkit accessibility flag
/// once per process, best effort and bounded so non-GNOME desktops or missing
/// `gsettings` never fail startup.
#[cfg(target_os = "linux")]
async fn enable_linux_accessibility() {
    use std::sync::atomic::{AtomicBool, Ordering};

    static ATTEMPTED: AtomicBool = AtomicBool::new(false);
    if ATTEMPTED.swap(true, Ordering::AcqRel) {
        return;
    }
    let mut cmd = Command::new("gsettings");
    cmd.args([
        "set",
        "org.gnome.desktop.interface",
        "toolkit-accessibility",
        "true",
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::null())
    .kill_on_drop(true);
    let _ = tokio::time::timeout(Duration::from_secs(2), cmd.status()).await;
}
