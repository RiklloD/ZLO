//! One agent process and its connection: started for a turn, ended with it.

use std::collections::VecDeque;
use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ironclaw_host_os::process::GroupCommand as _;
use ironclaw_orchestrator::runtime::RuntimeError;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, ChildStderr, Command};
use tokio::sync::mpsc;
use tokio::time::Instant;

use super::AcpConfig;
use super::agents::Reach;
use super::failure::Exit;
use super::wire::Session;
use crate::antigravity::store;
use crate::rpc::{self, Inbound, PendingReply, RpcClient, RpcError};
use crate::slot::GroupGuard;

/// How much of the agent's stderr is kept to say why it stopped.
const SAID_LINES: usize = 20;
const SAID_CHARS: usize = 400;
/// What an agent wrote before it exited may still be on its way.
pub(super) const LAST_WORDS: Duration = Duration::from_millis(500);
/// Longer than any request; its caller keeps the real deadline.
const NO_DEADLINE: Duration = Duration::from_secs(24 * 3600);

type Said = Arc<Mutex<VecDeque<String>>>;

pub(super) struct Host {
    pub(super) child: Child,
    pub(super) pgid: i32,
    group: GroupGuard,
    pub(super) client: RpcClient,
    pub(super) inbound: mpsc::UnboundedReceiver<Inbound>,
    said: Said,
}

impl Host {
    pub(super) fn start(
        config: &AcpConfig,
        cwd: &Path,
        reach: &Reach,
    ) -> Result<Self, RuntimeError> {
        let name = config.agent.id;
        let unavailable = |what: String| RuntimeError::Unavailable(format!("{name}: {what}"));
        let mut command = Command::new(&config.binary);
        if let Reach::Only(server) = reach {
            let closing = config.agent.closing;
            command
                .args(closing.args(&config.state_dir, server))
                .envs(closing.env(&config.state_dir));
        }
        command
            .args(config.agent.args)
            .envs(config.agent.environment(reach))
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .lead_group()
            .kill_on_drop(true);
        let mut child =
            rpc::start(&mut command).map_err(|e| unavailable(format!("spawn: {}", e.kind())))?;
        let pgid =
            rpc::group_of(&child).ok_or_else(|| unavailable("exited at spawn".to_string()))?;
        let group = GroupGuard::new(pgid, "acp: dropped agent group");
        let (Some(stdin), Some(stdout), Some(stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            return Err(unavailable("no stdio".to_string()));
        };
        let said = Said::default();
        tokio::spawn(listen(stderr, Arc::clone(&said), name));
        let (client, inbound) = RpcClient::start(stdin, stdout, name);
        Ok(Self {
            child,
            pgid,
            group,
            client,
            inbound,
            said,
        })
    }

    /// Ask the agent before its prompt, reading what it sends meanwhile. A
    /// loaded session replays its history first, which can take longer than
    /// `patience`: the wait counts from the last thing the agent sent.
    pub(super) async fn ask(
        &mut self,
        session: &mut Session,
        method: &str,
        params: Value,
        patience: Duration,
    ) -> Result<Value, RpcError> {
        let reply = self.client.start_request(method, params)?;
        self.answer(session, reply, patience).await
    }

    async fn answer(
        &mut self,
        session: &mut Session,
        reply: PendingReply,
        patience: Duration,
    ) -> Result<Value, RpcError> {
        let mut reply = std::pin::pin!(reply.wait(NO_DEADLINE));
        let mut until = Instant::now() + patience;
        let mut exited = false;
        loop {
            tokio::select! {
                answer = &mut reply => break answer,
                Some(message) = self.inbound.recv() => {
                    if !exited {
                        until = Instant::now() + patience;
                    }
                    session.read(&self.client, message);
                }
                _ = self.child.wait(), if !exited => {
                    exited = true;
                    until = Instant::now() + LAST_WORDS;
                }
                () = self.client.writer_failed(), if !exited => break Err(RpcError::Closed),
                () = tokio::time::sleep_until(until) => {
                    break Err(if exited { RpcError::Closed } else { RpcError::Timeout });
                }
            }
        }
    }

    /// Read what the agent sends on its own until `enough`, for at most
    /// `patience`.
    pub(super) async fn hear(
        &mut self,
        session: &mut Session,
        patience: Duration,
        enough: impl Fn(&Session) -> bool,
    ) {
        let until = Instant::now() + patience;
        while !enough(session) {
            match tokio::time::timeout_at(until, self.inbound.recv()).await {
                Ok(Some(message)) => session.read(&self.client, message),
                Ok(None) | Err(_) => return,
            }
        }
    }

    /// What is left of the agent, to say why it stopped.
    pub(super) async fn exit(&mut self) -> Exit {
        let status = tokio::time::timeout(LAST_WORDS, self.child.wait()).await;
        let code = match status {
            Ok(Ok(status)) => status.code(),
            Ok(Err(_)) | Err(_) => None, // silent-ok: it still runs, or cannot be asked: no exit code to tell
        };
        let said = self
            .said
            .lock()
            .map(|lines| lines.iter().cloned().collect::<Vec<_>>().join("\n"))
            .unwrap_or_default(); // silent-ok: a poisoned tail only follows a panic elsewhere; the reason is less exact
        Exit { code, said }
    }

    /// Close the agent's input, then make sure its processes are gone, the
    /// commands it started in groups of their own included.
    pub(super) async fn close(self) {
        let Self {
            mut child,
            pgid,
            mut group,
            client,
            inbound,
            said: _,
        } = self;
        let detached = rpc::descendant_groups(pgid).await;
        drop((client, inbound));
        store::close_host(&mut child, pgid).await;
        for group in detached {
            rpc::kill_group(group, "acp: a command the agent left running");
        }
        group.disarm();
    }
}

/// Keep the end of the agent's stderr; it goes on whatever bytes come.
async fn listen(stderr: ChildStderr, said: Said, name: &'static str) {
    let mut lines = BufReader::new(stderr);
    let mut line = Vec::new();
    loop {
        line.clear();
        match lines.read_until(b'\n', &mut line).await {
            Ok(0) | Err(_) => return, // silent-ok: the agent is gone
            Ok(_) => {}
        }
        let text: String = String::from_utf8_lossy(&line)
            .trim_end()
            .chars()
            .take(SAID_CHARS)
            .collect();
        tracing::debug!(target: "acp", agent = name, "stderr: {text}");
        if let Ok(mut kept) = said.lock()
            && !text.is_empty()
        {
            if kept.len() == SAID_LINES {
                kept.pop_front();
            }
            kept.push_back(text);
        }
    }
}
