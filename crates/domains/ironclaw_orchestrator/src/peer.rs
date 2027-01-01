//! Several machines: orchestrator tools that run on a linked environment,
//! tasks delegated there, and the receiving side's fence.
//!
//! **Linking side.** A tool call whose input names `environment` (a linked
//! environment's id or label, or `auto` for `t3_delegate`) runs there through
//! the host's [`PeerLinkService`]. `t3_delegate` to a linked environment is
//! recorded here as an ordinary task without a child thread: its child is an
//! ordinary thread *there*, and a follower on the tick polls it and finalizes
//! the task here, so the parent wakes exactly as for a local child. The
//! follower survives restarts (`orch_remote_tasks`), backs off while the other
//! machine is unreachable, and carries Stop across (`cancel_pending`).
//!
//! **Receiving side.** [`PeerReceiver`] runs a linked environment's calls
//! here. Each link gets one hidden parent thread (`peer-link-<device>`), so a
//! link's tasks are its children and `t3_task` already sees only those. Below
//! full access every thread-targeting call is fenced to threads the link
//! started (linked work may also message the thread that delegated it), schedules are refused, and children never run on "Full access"
//! (`orch_link_origins`, read by [`Engine::link_origin`]).

use std::sync::Arc;

use async_trait::async_trait;
use ironclaw_host_api::ids::ThreadId;
use ironclaw_product_contracts::environment_access::PeerLinkAccess;
use ironclaw_product_contracts::peer::{
    EnvironmentResources, PeerCaller, PeerLinkError, PeerLinkService, PeerLinkSummary,
    PeerToolHandler, PeerToolRequest,
};
use libsql::Value as Sql;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::delegation::DelegateRequest;
use crate::engine::{CallContext, Engine, Result, clip_title, json_ok};
use crate::error::OrchestratorError;
use crate::model::*;
use crate::store::{Cols, Store, TaskPatch, s};

pub(crate) const PEER_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS orch_remote_tasks (
  task_id TEXT PRIMARY KEY,
  environment_id TEXT NOT NULL,
  environment_label TEXT NOT NULL,
  request_key TEXT NOT NULL,
  launch TEXT NOT NULL,
  remote_task_id TEXT,
  remote_thread_id TEXT,
  next_poll_at INTEGER NOT NULL,
  failures INTEGER NOT NULL DEFAULT 0,
  cancel_pending INTEGER NOT NULL DEFAULT 0,
  cancel_reason TEXT,
  last_error TEXT,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS orch_remote_tasks_poll ON orch_remote_tasks(next_poll_at);
CREATE TABLE IF NOT EXISTS orch_link_origins (
  thread_id TEXT PRIMARY KEY,
  device_id TEXT NOT NULL,
  label TEXT NOT NULL,
  access TEXT NOT NULL,
  created_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS orch_peer_workspaces (
  thread_id TEXT PRIMARY KEY,
  start_tree TEXT NOT NULL,
  created_at INTEGER NOT NULL
);
"#;

/// How often a followed remote task is read while all is well.
pub(crate) const POLL_MS: i64 = 5_000;
/// Longest back-off for an unreachable machine.
const MAX_BACKOFF_MS: i64 = 5 * 60_000;
/// Consecutive defects (answers that make no sense) before a task fails.
const MAX_DEFECTS: i64 = 8;
/// The runtime id a remote task reports.
const PEER_RUNTIME: &str = "peer";

/// A task here whose child runs on a linked environment.
#[derive(Debug, Clone, PartialEq)]
pub struct RemoteTaskRecord {
    pub task_id: TaskId,
    pub environment_id: String,
    pub environment_label: String,
    /// Retry key the remote launch carries (idempotent there).
    pub request_key: String,
    /// The `t3_delegate` input sent there.
    pub launch: Value,
    pub remote_task_id: Option<String>,
    pub remote_thread_id: Option<String>,
    pub next_poll_at: Millis,
    pub failures: i64,
    pub cancel_pending: bool,
    pub cancel_reason: Option<String>,
    pub last_error: Option<String>,
    /// Delegated by a run nobody started by hand (`crate::unattended`):
    /// every call carrying it there says so, a later launch from the tick
    /// (after a restart too) included.
    pub unattended: bool,
    /// What the child there waits on the person for (`approval`, `auth`,
    /// `question`), as its last status said.
    pub awaiting: Option<String>,
    /// A follow-up was sent to the finished child there: its reply is
    /// awaited until then (`crate::peer_remote`).
    pub followup_until: Option<Millis>,
    /// The remote summary the task here was last finalized with.
    pub summary_hash: Option<String>,
}

/// Where linked work here came from (receiving side).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkOrigin {
    pub device_id: String,
    pub label: String,
    pub access: PeerLinkAccess,
    /// Which calling thread there started it (`caller_key`): one link
    /// carries many threads, each with its own task cap.
    pub caller_key: Option<String>,
}

fn remote_row(r: &libsql::Row) -> Result<RemoteTaskRecord> {
    let mut c = Cols::new(r);
    Ok(RemoteTaskRecord {
        task_id: TaskId::new(c.text()?)?,
        environment_id: c.text()?,
        environment_label: c.text()?,
        request_key: c.text()?,
        launch: serde_json::from_str(&c.text()?)?,
        remote_task_id: c.otext()?,
        remote_thread_id: c.otext()?,
        next_poll_at: c.int()?,
        failures: c.int()?,
        cancel_pending: c.int()? != 0,
        cancel_reason: c.otext()?,
        last_error: c.otext()?,
        unattended: c.int()? != 0,
        awaiting: c.otext()?,
        followup_until: c.oint()?,
        summary_hash: c.otext()?,
    })
}

const REMOTE_COLS: &str = "task_id, environment_id, environment_label, request_key, launch, \
    remote_task_id, remote_thread_id, next_poll_at, failures, cancel_pending, cancel_reason, last_error, \
    unattended, awaiting, followup_until, summary_hash";

impl Store {
    pub(crate) async fn insert_remote_task(&self, r: &RemoteTaskRecord) -> Result<()> {
        let now = now_ms();
        self.exec(
            "INSERT INTO orch_remote_tasks (task_id, environment_id, environment_label, request_key, \
             launch, remote_task_id, remote_thread_id, next_poll_at, failures, cancel_pending, \
             cancel_reason, last_error, created_at, updated_at, unattended) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 0, 0, NULL, NULL, ?9, ?9, ?10)",
            vec![
                s(r.task_id.as_str()),
                s(&r.environment_id),
                s(&r.environment_label),
                s(&r.request_key),
                s(serde_json::to_string(&r.launch)?),
                r.remote_task_id.as_deref().map_or(Sql::Null, s),
                r.remote_thread_id.as_deref().map_or(Sql::Null, s),
                Sql::Integer(r.next_poll_at),
                Sql::Integer(now),
                Sql::Integer(i64::from(r.unattended)),
            ],
        )
        .await?;
        Ok(())
    }

    /// Columns added after the tables first shipped.
    pub(crate) async fn upgrade_peer_schema(&self) -> Result<()> {
        self.add_column_once(
            "orch_remote_tasks",
            "unattended",
            "INTEGER NOT NULL DEFAULT 0",
        )
        .await?;
        // Whether a pending cancel was asked by an unattended caller.
        self.add_column_once(
            "orch_remote_tasks",
            "cancel_unattended",
            "INTEGER NOT NULL DEFAULT 0",
        )
        .await?;
        // Whether a person asked it too: their ask is never withdrawn.
        self.add_column_once(
            "orch_remote_tasks",
            "cancel_attended",
            "INTEGER NOT NULL DEFAULT 0",
        )
        .await?;
        for (column, kind) in [
            ("awaiting", "TEXT"),
            ("followup_until", "INTEGER"),
            ("summary_hash", "TEXT"),
        ] {
            self.add_column_once("orch_remote_tasks", column, kind)
                .await?;
        }
        self.add_column_once("orch_link_origins", "caller_key", "TEXT")
            .await
    }

    /// Who asked the cancel pending on `task`: `(unattended, attended)`,
    /// any of them when several asked. A missing row reads as an
    /// unattended ask (fail closed).
    async fn remote_cancel_askers(&self, task: &TaskId) -> Result<(bool, bool)> {
        Ok(self
            .row(
                "SELECT cancel_unattended, cancel_attended FROM orch_remote_tasks \
                 WHERE task_id = ?1",
                vec![s(task.as_str())],
                |r| {
                    let mut c = Cols::new(r);
                    Ok((c.int()? != 0, c.int()? != 0))
                },
            )
            .await?
            .unwrap_or((true, false)))
    }

    /// Clear `task`'s pending cancel unless a person asked it: `false`
    /// when one did (their ask stays pending).
    async fn withdraw_unattended_remote_cancel(&self, task: &TaskId) -> Result<bool> {
        let n = self
            .exec(
                "UPDATE orch_remote_tasks SET cancel_pending = 0, cancel_unattended = 0, \
                 updated_at = ?2 WHERE task_id = ?1 AND cancel_attended = 0",
                vec![s(task.as_str()), Sql::Integer(now_ms())],
            )
            .await?;
        Ok(n > 0)
    }

    /// A live task's cancel withdrawn (the other computer refused it),
    /// `note` saying so in its error.
    async fn withdraw_task_cancel(&self, task: &TaskId, note: &str) -> Result<()> {
        self.exec(
            &format!(
                "UPDATE orch_tasks SET cancel_requested = 0, error = ?2 WHERE id = ?1 AND {}",
                crate::model::TASK_ACTIVE_SQL
            ),
            vec![s(task.as_str()), s(clip(note, 4_000))],
        )
        .await?;
        Ok(())
    }

    pub(crate) async fn remote_task(&self, task: &TaskId) -> Result<Option<RemoteTaskRecord>> {
        self.row(
            &format!("SELECT {REMOTE_COLS} FROM orch_remote_tasks WHERE task_id = ?1"),
            vec![s(task.as_str())],
            remote_row,
        )
        .await
    }

    /// Rows due for the follower: open tasks, and cancels still to carry.
    pub(crate) async fn due_remote_tasks(&self, now: Millis) -> Result<Vec<RemoteTaskRecord>> {
        self.rows(
            "SELECT r.task_id, r.environment_id, r.environment_label, r.request_key, r.launch, \
             r.remote_task_id, r.remote_thread_id, r.next_poll_at, r.failures, r.cancel_pending, \
             r.cancel_reason, r.last_error, r.unattended, r.awaiting, r.followup_until, \
             r.summary_hash FROM orch_remote_tasks r \
             JOIN orch_tasks t ON t.id = r.task_id \
             WHERE r.next_poll_at <= ?1 AND (r.cancel_pending = 1 OR r.followup_until > ?1 \
             OR t.status NOT IN ('completed', 'failed', 'cancelled', 'interrupted')) \
             ORDER BY r.next_poll_at LIMIT 64",
            vec![Sql::Integer(now)],
            remote_row,
        )
        .await
    }

    pub(crate) async fn set_remote_launched(
        &self,
        task: &TaskId,
        remote_task: &str,
        remote_thread: Option<&str>,
        next_poll_at: Millis,
    ) -> Result<()> {
        self.exec(
            "UPDATE orch_remote_tasks SET remote_task_id = ?2, remote_thread_id = ?3, \
             next_poll_at = ?4, failures = 0, last_error = NULL, updated_at = ?5 WHERE task_id = ?1",
            vec![
                s(task.as_str()),
                s(remote_task),
                remote_thread.map_or(Sql::Null, s),
                Sql::Integer(next_poll_at),
                Sql::Integer(now_ms()),
            ],
        )
        .await?;
        Ok(())
    }

    /// Schedule the next read; `failure` counts a consecutive failure.
    pub(crate) async fn set_remote_poll(
        &self,
        task: &TaskId,
        next_poll_at: Millis,
        failure: Option<&str>,
    ) -> Result<()> {
        match failure {
            Some(error) => {
                self.exec(
                    "UPDATE orch_remote_tasks SET next_poll_at = ?2, failures = failures + 1, \
                     last_error = ?3, updated_at = ?4 WHERE task_id = ?1",
                    vec![
                        s(task.as_str()),
                        Sql::Integer(next_poll_at),
                        s(error),
                        Sql::Integer(now_ms()),
                    ],
                )
                .await?
            }
            None => {
                self.exec(
                    "UPDATE orch_remote_tasks SET next_poll_at = ?2, failures = 0, last_error = NULL, \
                     updated_at = ?3 WHERE task_id = ?1",
                    vec![s(task.as_str()), Sql::Integer(next_poll_at), Sql::Integer(now_ms())],
                )
                .await?
            }
        };
        Ok(())
    }

    /// Set or clear `task`'s pending cancel. Who asked is remembered with
    /// the intent, OR-ed over every asker until it is sent: an unattended
    /// caller (`by_unattended`, `cancel_unattended`) or a person
    /// (`cancel_attended`). Clearing forgets both.
    pub(crate) async fn set_remote_cancel(
        &self,
        task: &TaskId,
        pending: bool,
        reason: Option<&str>,
        by_unattended: bool,
    ) -> Result<()> {
        self.exec(
            "UPDATE orch_remote_tasks SET cancel_pending = ?2, \
             cancel_reason = COALESCE(?3, cancel_reason), next_poll_at = CASE WHEN ?2 = 1 THEN 0 \
             ELSE next_poll_at END, cancel_unattended = CASE WHEN ?2 = 1 \
             THEN MAX(cancel_unattended, ?5) ELSE 0 END, cancel_attended = CASE WHEN ?2 = 1 \
             THEN MAX(cancel_attended, 1 - ?5) ELSE 0 END, updated_at = ?4 WHERE task_id = ?1",
            vec![
                s(task.as_str()),
                Sql::Integer(i64::from(pending)),
                reason.map_or(Sql::Null, s),
                Sql::Integer(now_ms()),
                Sql::Integer(i64::from(by_unattended)),
            ],
        )
        .await?;
        Ok(())
    }

    pub(crate) async fn put_link_origin(
        &self,
        thread: &ThreadId,
        origin: &LinkOrigin,
    ) -> Result<()> {
        self.exec(
            "INSERT INTO orch_link_origins (thread_id, device_id, label, access, created_at, \
             caller_key) VALUES (?1, ?2, ?3, ?4, ?5, ?6) ON CONFLICT(thread_id) DO UPDATE SET \
             label = excluded.label, access = excluded.access, \
             caller_key = COALESCE(excluded.caller_key, caller_key)",
            vec![
                s(thread.as_str()),
                s(&origin.device_id),
                s(&origin.label),
                s(origin.access.as_str()),
                Sql::Integer(now_ms()),
                origin.caller_key.as_deref().map_or(Sql::Null, s),
            ],
        )
        .await?;
        Ok(())
    }

    pub(crate) async fn link_origin(&self, thread: &ThreadId) -> Result<Option<LinkOrigin>> {
        self.row(
            "SELECT device_id, label, access, caller_key FROM orch_link_origins WHERE thread_id = ?1",
            vec![s(thread.as_str())],
            |r| {
                let mut c = Cols::new(r);
                let device_id = c.text()?;
                let label = c.text()?;
                let access = c.text()?;
                let caller_key = c.otext()?;
                Ok(LinkOrigin {
                    device_id,
                    label,
                    // An unreadable access is fenced, never full.
                    access: PeerLinkAccess::parse(&access).unwrap_or(PeerLinkAccess::ReadOnly),
                    caller_key,
                })
            },
        )
        .await
    }
}

pub(crate) const LINK_THREAD_PREFIX: &str = "peer-link-";

/// Whether `thread_id` names a link's hidden parent (the receiving side's
/// `peer-link-<device>`), which takes no turns and has no inbox row.
pub fn is_link_thread_id(thread_id: &str) -> bool {
    thread_id.starts_with(LINK_THREAD_PREFIX)
}

/// Prefix of an outside agent's MCP session thread
/// (`outside-agent-<device>[-<session>]`), made by the outside-agent host.
pub const OUTSIDE_AGENT_THREAD_PREFIX: &str = "outside-agent-";

/// Whether `thread_id` names an outside agent's MCP session thread. It
/// scopes that session's calls but holds no conversation, so like a link's
/// hidden parent it has no inbox row.
pub fn is_outside_agent_thread_id(thread_id: &str) -> bool {
    thread_id.starts_with(OUTSIDE_AGENT_THREAD_PREFIX)
}

/// The receiving side's hidden parent thread of one link.
pub(crate) fn link_thread_id(device_id: &str) -> Result<ThreadId> {
    Ok(ThreadId::new(format!("{LINK_THREAD_PREFIX}{device_id}"))?)
}

impl Engine {
    /// Whether `thread` is a link's hidden parent: recorded as a link's
    /// work and named after that link's device. It takes no turns; its
    /// children's results are read over the link.
    pub(crate) async fn is_link_parent(&self, thread: &ThreadId) -> Result<bool> {
        Ok(match self.store().link_origin(thread).await? {
            Some(origin) => link_thread_id(&origin.device_id)? == *thread,
            None => false,
        })
    }

    /// A link's hidden parent stands for another computer's work: it takes
    /// no turns, a person's included.
    pub(crate) async fn refuse_link_parent(&self, thread: &ThreadId) -> Result<()> {
        if is_link_thread_id(thread.as_str()) && self.is_link_parent(thread).await? {
            return Err(OrchestratorError::request(
                "link_parent",
                "This thread holds a linked computer's tasks and takes no messages. Open one of \
                 its tasks' threads to talk to that work.",
            ));
        }
        if is_outside_agent_thread_id(thread.as_str()) {
            return Err(OrchestratorError::request(
                "outside_agent_parent",
                "This thread holds an outside MCP agent's tasks and takes no messages. Open one \
                 of its tasks' threads to talk to that work.",
            ));
        }
        Ok(())
    }

    /// Boot repair: a late reply once re-armed a link's result as a turn on
    /// its hidden parent. Put such results back to skipped.
    pub(crate) async fn skip_link_parent_results(&self) -> Result<()> {
        for task in self.store().pending_deliveries().await? {
            if self.is_link_parent(&task.parent_thread).await? {
                self.store()
                    .set_delivery(&task.id, Delivery::Pending, Delivery::Skipped, now_ms())
                    .await?;
            }
        }
        Ok(())
    }
}

/// A key that names the calling thread without revealing it.
pub(crate) fn caller_key(thread: &ThreadId) -> String {
    let digest = Sha256::digest(thread.as_str().as_bytes());
    hex::encode(&digest[..12])
}

/// The retry key a remote launch carries: the caller's namespace plus its
/// own key, so two callers reusing a key never collide on the far side.
fn remote_request_key(caller: &str, key: &str) -> String {
    let digest = Sha256::digest(format!("{caller}\u{0}{key}").as_bytes());
    format!("peer_{}", hex::encode(&digest[..16]))
}

pub(crate) fn peer_error(error: PeerLinkError) -> OrchestratorError {
    OrchestratorError::request(error.code(), error.to_string())
}

fn without_environment(input: &Value) -> Value {
    let mut input = input.clone();
    if let Some(map) = input.as_object_mut() {
        map.remove("environment");
    }
    input
}

/// The `environment` an input names, unless it names this machine.
fn named_environment(input: &Value) -> Option<String> {
    input
        .get("environment")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|raw| !raw.is_empty() && !matches!(*raw, "local" | "here" | "this"))
        .map(str::to_string)
}

impl Engine {
    /// Install the host's peer links (first call wins).
    pub fn set_peer_links(&self, links: Arc<dyn PeerLinkService>) {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "first call wins: the host wires one peer-link service per process"
        )]
        let _ = self.peer_links.set(links);
    }

    /// The host's peer links, when they are wired.
    pub fn peer_links(&self) -> Option<Arc<dyn PeerLinkService>> {
        self.peer_links.get().cloned()
    }

    pub(crate) fn peers(&self) -> Result<&Arc<dyn PeerLinkService>> {
        self.peer_links.get().ok_or_else(|| {
            OrchestratorError::request(
                "peer_links_unavailable",
                "Linked environments are not available on this machine.",
            )
        })
    }

    /// Where linked work here came from, when it did.
    pub async fn link_origin(&self, thread: &ThreadId) -> Result<Option<LinkOrigin>> {
        self.store.link_origin(thread).await
    }

    /// The link `raw` names: an id, exact label, or unique normalized label
    /// (see [`crate::peer_label::resolve_in_links`]).
    pub async fn resolve_link(&self, raw: &str) -> Result<PeerLinkSummary> {
        let links = self.peers()?.links().await.map_err(peer_error)?;
        crate::peer_label::resolve_in_links(&links, raw)
    }

    /// The calling agent's own access: "Full access" profiles may run
    /// full-access work elsewhere, every other agent at most supervised work.
    pub(crate) async fn caller_mode(&self, thread: &ThreadId) -> PeerLinkAccess {
        if let Ok(Some(origin)) = self.store.link_origin(thread).await {
            // Linked work never reaches further than the link it came from.
            return origin.access.min(PeerLinkAccess::Operate);
        }
        if self.store.thread_full_access(thread).await {
            PeerLinkAccess::Full
        } else {
            PeerLinkAccess::Operate
        }
    }

    /// Run a tool whose input names another environment there. `None` when
    /// the input names this machine (the caller runs it here).
    pub(crate) async fn forward_tool(
        &self,
        name: &str,
        ctx: &CallContext,
        input: &Value,
    ) -> Option<Result<Value>> {
        let raw = named_environment(input)?;
        if self.peer_links.get().is_none() {
            return Some(Err(OrchestratorError::request(
                "peer_links_unavailable",
                "Linked environments are not available on this machine; omit environment.",
            )));
        }
        Some(self.forward_named(name, ctx, input, &raw).await)
    }

    async fn forward_named(
        &self,
        name: &str,
        ctx: &CallContext,
        input: &Value,
        raw: &str,
    ) -> Result<Value> {
        match name {
            "t3_request_secret" | "t3_environment_link" | "zlo_script" | "zlo_game" => {
                return Err(OrchestratorError::invalid(format!(
                    "{name} acts as this thread and cannot run on another environment; omit environment."
                )));
            }
            "t3_delegate" if raw.eq_ignore_ascii_case("auto") => {
                return match self.pick_environment(ctx).await? {
                    None => {
                        let req: DelegateRequest =
                            serde_json::from_value(without_environment(input)).map_err(|e| {
                                OrchestratorError::invalid(format!("invalid arguments: {e}"))
                            })?;
                        let mut view = self.delegate(ctx, req).await?;
                        view["environment"] = json!("local");
                        Ok(view)
                    }
                    Some(link) => self.remote_delegate(ctx, &link, input).await,
                };
            }
            _ => {}
        }
        if name == "t3_thread" && input["action"] == "search" && raw.eq_ignore_ascii_case("all") {
            return self.search_everywhere(ctx, input).await;
        }
        let link = self.resolve_link(raw).await?;
        if name == "t3_delegate" {
            return self.remote_delegate(ctx, &link, input).await;
        }
        match (name, input["action"].as_str()) {
            ("t3_files", Some("fetch")) => return self.fetch_file(ctx, &link, input).await,
            ("t3_files", Some("send")) => return self.send_file(ctx, &link, input).await,
            _ => {}
        }
        if name == "t3_task"
            && let Some(local) = self.remote_task_for_local_view(input).await?
        {
            // A task id from here that follows a remote child: answer locally.
            return Ok(local);
        }
        let mut sent = without_environment(input);
        if name == "t3_thread" && input["action"] == "send" {
            sent = self.signed_message(ctx, &link.environment_id, sent).await?;
        }
        let mut value = self
            .call_peer(ctx, &link.environment_id, name, sent)
            .await?;
        if name == "t3_thread" && input["action"] == "send" && value["ok"] != Value::Bool(false) {
            // A message to a child there whose task already ended here: its
            // reply is followed back instead of being lost. Log any local
            // store failure rather than reporting the already-succeeded send
            // as failed (which would cause the agent to resend).
            if let Some(thread) = input["thread"].as_str()
                && let Err(error) = self
                    .mark_remote_followup(&link.environment_id, thread)
                    .await
            {
                tracing::warn!(%error, thread, "could not arm remote follow-up polling after send");
            }
        }
        if let Some(map) = value.as_object_mut() {
            map.insert("environment".into(), json!(link.label));
            map.insert("environmentId".into(), json!(link.environment_id));
        }
        Ok(value)
    }

    /// `t3_task` with a local task id needs no hop.
    async fn remote_task_for_local_view(&self, input: &Value) -> Result<Option<Value>> {
        let Some(id) = input.get("task_id").and_then(Value::as_str) else {
            return Ok(None);
        };
        let Ok(id) = TaskId::new(id) else {
            return Ok(None);
        };
        if self.store.remote_task(&id).await?.is_none() {
            return Ok(None);
        }
        Err(OrchestratorError::invalid(
            "That task is followed from this machine: call t3_task without environment.",
        ))
    }

    /// `t3_delegate` to a linked environment: a local task, launched there.
    pub(crate) async fn remote_delegate(
        &self,
        ctx: &CallContext,
        link: &PeerLinkSummary,
        input: &Value,
    ) -> Result<Value> {
        let req: DelegateRequest = serde_json::from_value(without_environment(input))
            .map_err(|e| OrchestratorError::invalid(format!("invalid arguments: {e}")))?;
        let text = req.task.trim().to_string();
        if text.is_empty() {
            return Err(OrchestratorError::invalid("task is required"));
        }
        let inherit = match req.context.as_deref().map(str::trim) {
            None | Some("") | Some("brief") => false,
            Some("inherit") => true,
            Some(_) => {
                return Err(OrchestratorError::invalid(
                    "context must be inherit or brief",
                ));
            }
        };
        if link.access == PeerLinkAccess::ReadOnly {
            return Err(OrchestratorError::request(
                "peer_refused",
                format!(
                    "The link to {} is read-only; ask the person to link it again with more access.",
                    link.label
                ),
            ));
        }
        let role = match req.role.as_deref() {
            None | Some("") => TaskRole::General,
            Some(raw) => TaskRole::parse(raw).map_err(|_| {
                OrchestratorError::invalid(
                    "role must be one of implementation, research, review, design, test, general",
                )
            })?,
        };
        let wait = match req.mode.as_deref() {
            None | Some("async") => false,
            Some("wait") => true,
            Some(_) => return Err(OrchestratorError::invalid("mode must be async or wait")),
        };
        let timeout = req.timeout_s.unwrap_or(600.0).clamp(1.0, 3600.0);
        let parent = self.ensure_thread(&ctx.thread_id, &ctx.scope, None).await?;
        let request_id = req
            .client_request_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        if let Some(rid) = &request_id
            && let Some(existing) = self.store.task_by_request(&parent.thread_id, rid).await?
        {
            return self.maybe_wait(existing, wait, timeout).await;
        }
        let settings = self.store.settings().await?;
        let parent_task = self.store.task_for_child(&parent.thread_id).await?;
        let depth = parent_task.as_ref().map_or(1, |t| t.depth + 1);
        if depth > settings.max_depth {
            return Err(OrchestratorError::request(
                "depth_exceeded",
                format!("Delegation depth limit ({}) reached.", settings.max_depth),
            ));
        }
        let active = self.store.tasks_for_parent(&parent.thread_id, true).await?;
        if active.len() as u32 >= settings.max_running_per_parent {
            return Err(OrchestratorError::request(
                "too_many_tasks",
                format!(
                    "{} delegated tasks are already active for this thread.",
                    active.len()
                ),
            ));
        }
        let title = clip_title(
            req.title
                .as_deref()
                .filter(|t| !t.trim().is_empty())
                .unwrap_or(&text),
        );
        let target = req.target.clone().unwrap_or_default();
        let task = TaskRecord {
            id: TaskId::generate(),
            parent_thread: parent.thread_id.clone(),
            child_thread: None,
            root_thread: parent_task
                .as_ref()
                .map_or_else(|| parent.thread_id.clone(), |t| t.root_thread.clone()),
            depth,
            profile_id: None,
            parent_profile_id: parent.profile_id.clone(),
            title: title.clone(),
            role,
            runtime_id: RuntimeId::new(PEER_RUNTIME)?,
            provider: target.provider.clone(),
            model: target.model.clone(),
            prompt: text.clone(),
            status: TaskStatus::Starting,
            result: None,
            error: None,
            progress: None,
            usage: None,
            created_at: now_ms(),
            started_at: None,
            finished_at: None,
            client_request_id: request_id.clone(),
            delivery: Delivery::None,
            delivered_at: None,
            cancel_requested: false,
            limit_reset_at: None,
            parent_run_id: ctx.run_id.clone().or_else(|| parent.active_run_id.clone()),
        };
        let key = remote_request_key(
            &caller_key(&ctx.thread_id),
            request_id.as_deref().unwrap_or(task.id.as_str()),
        );
        let mut launch = json!({
            "task": text,
            "title": title,
            "role": role.as_str(),
            "context": "brief",
            "mode": "async",
            "client_request_id": key,
            "parent": {
                "runtime": parent.runtime_id.as_str(),
                "provider": parent.provider,
                "model": parent.model,
            },
        });
        // The conversation so far travels as text: the other machine has no
        // copy of this thread.
        if inherit && let Some(context) = self.inherited_context(&parent, &settings).await? {
            launch["context"] = json!("inherit");
            launch["handoff_context"] = json!(context);
        }
        if req.target.is_some() {
            launch["target"] = serde_json::to_value(&target)?;
        } else if inherit {
            // Same route as this thread, as a local inherit would keep.
            launch["target"] = json!({
                "provider": parent.provider.clone().unwrap_or_else(|| parent.runtime_id.as_str().to_string()),
                "model": parent.model,
            });
        }
        // This thread's folder: its pushed base and what is only here.
        if let Some(workspace) = self.peer_workspace(&parent).await {
            launch["workspace"] = workspace;
        }
        if let Some(isolation) = &req.isolation {
            launch["isolation"] = json!(isolation);
        }
        // The composer's files, and the machine size a cloud environment runs it on
        for (key, v) in ["attachments", "machine"].map(|k| (k, input.get(k))) {
            if let Some(v) = v.filter(|v| v.is_array() || v.is_string()) {
                launch[key] = v.clone();
            }
        }
        self.store.insert_task(&task).await?;
        self.store.set_hold(&parent.thread_id, None).await?;
        self.store
            .insert_remote_task(&RemoteTaskRecord {
                task_id: task.id.clone(),
                environment_id: link.environment_id.clone(),
                environment_label: link.label.clone(),
                request_key: key,
                launch,
                remote_task_id: None,
                remote_thread_id: None,
                next_poll_at: now_ms() + POLL_MS,
                failures: 0,
                cancel_pending: false,
                cancel_reason: None,
                last_error: None,
                unattended: self.caller_unattended(ctx),
                awaiting: None,
                followup_until: None,
                summary_hash: None,
            })
            .await?;
        let record = self
            .store
            .remote_task(&task.id)
            .await?
            .ok_or_else(|| OrchestratorError::Corrupt("remote task vanished".into()))?;
        if let Err(error) = self.launch_remote(ctx.thread_id.clone(), &record).await {
            if !error.is_retryable() {
                let message = error.to_string();
                self.fail_remote(
                    &task.id,
                    &format!("could not start on {}: {message}", link.label),
                )
                .await?;
                return Err(OrchestratorError::StartFailed {
                    code: error.code(),
                    message: format!("Could not start the task on {}: {message}", link.label),
                    task_id: task.id.clone(),
                });
            }
            // Retried by the follower with the same key.
            self.store
                .set_remote_poll(&task.id, now_ms() + POLL_MS, Some(&error.to_string()))
                .await?;
        }
        let current = self.require_task(&task.id).await?;
        let mut view = self.maybe_wait(current, wait, timeout).await?;
        view["environment"] = json!(link.label);
        view["environmentId"] = json!(link.environment_id);
        Ok(view)
    }

    /// Start (or re-find, by its key) the remote child.
    async fn launch_remote(
        &self,
        caller: ThreadId,
        record: &RemoteTaskRecord,
    ) -> std::result::Result<(), PeerLinkError> {
        let peers = self.peers().map_err(|_| PeerLinkError::Unavailable)?;
        let origin_label = peers
            .local_environment()
            .await
            .map(|(_, label)| label)
            .unwrap_or_else(|_| "another machine".into());
        let mut launch = record.launch.clone();
        let answer = loop {
            let request = PeerToolRequest {
                input: launch.clone(),
                mode_limit: self.caller_mode(&caller).await,
                caller_key: caller_key(&caller),
                origin_label: origin_label.clone(),
                unattended: Some(self.remote_unattended(record).await),
                devices: None,
            };
            let answer = peers
                .call_tool(&record.environment_id, "t3_delegate", request)
                .await;
            self.peer_liveness.record(&record.environment_id, &answer);
            let answer = answer?;
            // The other computer has no checkout to put this folder in: the
            // task goes without it, and says so in its result (never dropped
            // silently).
            match crate::peer_remote::without_workspace(&launch, &answer) {
                Some(next) => {
                    self.store
                        .set_remote_launch(&record.task_id, &next)
                        .await
                        .map_err(|e| {
                            tracing::warn!(error = %e, "could not persist workspace-stripped remote launch");
                            PeerLinkError::Unavailable
                        })?;
                    launch = next;
                }
                None => break answer,
            }
        };
        if answer.get("ok") == Some(&Value::Bool(false)) {
            return Err(PeerLinkError::Refused(
                answer["message"]
                    .as_str()
                    .unwrap_or("the other machine refused the task")
                    .to_string(),
            ));
        }
        let Some(remote_task) = answer["taskId"].as_str() else {
            return Err(PeerLinkError::Refused(
                "the other machine answered without a task".into(),
            ));
        };
        self.store
            .set_remote_launched(
                &record.task_id,
                remote_task,
                answer["childThreadId"].as_str(),
                now_ms() + POLL_MS,
            )
            .await
            .map_err(|_| PeerLinkError::Unavailable)?;
        // Waiting on the remote child to start is the follower's job.
        if let Err(error) = self
            .store
            .move_task(
                &record.task_id,
                &[TaskStatus::Starting],
                false,
                TaskStatus::Running,
                TaskPatch {
                    started_at: Some(now_ms()),
                    ..TaskPatch::default()
                },
            )
            .await
        {
            tracing::debug!(%error, "remote task start not recorded");
        }
        Ok(())
    }

    /// Whether a remote task's launch speaks for an unattended run: stored
    /// with the task, or (a row from before the column) its parent run's
    /// mark here. A launch the tick retries is the engine's own automation,
    /// never a person's word.
    async fn remote_unattended(&self, record: &RemoteTaskRecord) -> bool {
        if record.unattended {
            return true;
        }
        match self.store.task(&record.task_id).await {
            Ok(Some(task)) => self
                .unattended
                .run_unattended(&task.parent_thread, task.parent_run_id.as_deref()),
            Ok(None) => false,
            Err(error) => {
                // Fail closed: an unreadable task never vouches for a person.
                tracing::debug!(%error, "remote task unreadable; launched unattended");
                true
            }
        }
    }

    async fn fail_remote(&self, task: &TaskId, message: &str) -> Result<()> {
        let current = self.require_task(task).await?;
        if !current.status.is_terminal() {
            self.finalize(
                &current,
                TaskStatus::Failed,
                None,
                Some(message.to_string()),
            )
            .await?;
        }
        Ok(())
    }

    /// Cancel intent for a task, carried to its remote child by the
    /// follower with the canceller's mark (`by_unattended`), so the other
    /// computer applies its unattended rules to a cancel an unattended run
    /// asked for even when a person launched the task.
    pub(crate) async fn mark_remote_cancel(
        &self,
        task: &TaskId,
        reason: &str,
        by_unattended: bool,
    ) -> Result<()> {
        if self.store.remote_task(task).await?.is_some() {
            self.store
                .set_remote_cancel(task, true, Some(reason), by_unattended)
                .await?;
        }
        Ok(())
    }

    /// Whether the cancel pending on `record` goes out unattended: a
    /// person's ask makes it attended (never refused for being
    /// unattended); otherwise the canceller's mark, OR-ed with the
    /// launch's. Unreadable: unattended.
    async fn remote_cancel_unattended(&self, record: &RemoteTaskRecord) -> bool {
        match self.store.remote_cancel_askers(&record.task_id).await {
            Ok((_, true)) => false,
            Ok((unattended, false)) => record.unattended || unattended,
            Err(error) => {
                tracing::debug!(%error, "remote cancel requester unreadable; sent unattended");
                true
            }
        }
    }

    /// Whether a cancel of `task` waits for the other computer's answer
    /// instead of ending it here at once: a remote task already launched,
    /// whose cancel goes out unattended ([`Self::remote_cancel_unattended`]:
    /// no person asked it), which the other computer may refuse (a
    /// person's turn there). Its follower ends it once the cancel is
    /// accepted. With no links to follow it, it ends here as before.
    pub(crate) async fn awaits_remote_cancel(&self, task: &TaskRecord) -> Result<bool> {
        if task.child_thread.is_some() || self.peer_links.get().is_none() {
            return Ok(false);
        }
        let Some(record) = self.store.remote_task(&task.id).await? else {
            return Ok(false);
        };
        Ok(record.cancel_pending
            && record.remote_task_id.is_some()
            && self.remote_cancel_unattended(&record).await)
    }

    /// The other computer refused the cancel. A person's ask is never
    /// withdrawn: one made while the refused unattended cancel was out is
    /// sent again at once, attended; a refused attended cancel ends the
    /// task here as before. Otherwise clear it here (the task stays live,
    /// its cancel withdrawn), say why on the task where the requester
    /// reads it (`t3_task status`), and keep following it.
    async fn withdraw_remote_cancel(
        &self,
        task: &TaskRecord,
        record: &RemoteTaskRecord,
        sent_unattended: bool,
        answer: &Value,
    ) -> Result<()> {
        if !sent_unattended {
            return self.end_remote_cancel(task, record).await;
        }
        if !self
            .store
            .withdraw_unattended_remote_cancel(&record.task_id)
            .await?
        {
            // A person asked meanwhile: sent again, attended.
            return self.store.set_remote_poll(&record.task_id, 0, None).await;
        }
        if !task.status.is_terminal() {
            let why = answer["message"].as_str().unwrap_or("no reason given");
            let note = format!(
                "{} refused the cancel; the task keeps running there: {why}",
                record.environment_label
            );
            self.store.withdraw_task_cancel(&task.id, &note).await?;
        }
        // A later cancel gets its own grace (`finalize_stale_cancel`).
        if let Ok(mut map) = self.enforced.lock() {
            map.remove(&task.id);
        }
        self.store
            .set_remote_poll(&record.task_id, now_ms() + POLL_MS, None)
            .await
    }

    /// A remote cancel answered (or its link gone): clear it and end the
    /// task here.
    async fn end_remote_cancel(&self, task: &TaskRecord, record: &RemoteTaskRecord) -> Result<()> {
        self.store
            .set_remote_cancel(&record.task_id, false, None, false)
            .await?;
        if !task.status.is_terminal() {
            let reason = record
                .cancel_reason
                .clone()
                .unwrap_or_else(|| "cancelled by the parent".into());
            self.finalize(task, TaskStatus::Cancelled, None, Some(reason))
                .await?;
        }
        Ok(())
    }

    /// Tick step: follow every due remote task.
    pub(crate) async fn follow_remote_tasks(&self) -> Result<()> {
        let Some(peers) = self.peer_links.get().cloned() else {
            return Ok(());
        };
        let now = now_ms();
        for record in self.store.due_remote_tasks(now).await? {
            if let Err(error) = self.follow_one(&peers, &record).await {
                tracing::debug!(%error, task = %record.task_id, "remote task follow failed");
            }
        }
        Ok(())
    }

    fn backoff(failures: i64) -> i64 {
        let exp = failures.clamp(0, 10) as u32;
        (POLL_MS * 2_i64.pow(exp)).min(MAX_BACKOFF_MS)
    }

    async fn follow_one(
        &self,
        peers: &Arc<dyn PeerLinkService>,
        record: &RemoteTaskRecord,
    ) -> Result<()> {
        let task = self.require_task(&record.task_id).await?;
        let caller = task.parent_thread.clone();
        // Never launched yet (the first try failed retryably): try again.
        let Some(remote_task) = record.remote_task_id.clone() else {
            if task.status.is_terminal() {
                return self
                    .store
                    .set_remote_cancel(&record.task_id, false, None, false)
                    .await;
            }
            return match self.launch_remote(caller, record).await {
                Ok(()) => Ok(()),
                Err(error) if error.is_retryable() => {
                    self.store
                        .set_remote_poll(
                            &record.task_id,
                            now_ms() + Self::backoff(record.failures + 1),
                            Some(&error.to_string()),
                        )
                        .await
                }
                Err(error) => {
                    self.fail_remote(
                        &record.task_id,
                        &format!("could not start on {}: {error}", record.environment_label),
                    )
                    .await
                }
            };
        };
        let request = |input: Value, unattended: bool| async move {
            let mode_limit = self.caller_mode(&caller).await;
            PeerToolRequest {
                input,
                mode_limit,
                caller_key: caller_key(&caller),
                origin_label: String::new(),
                unattended: Some(unattended),
                devices: None,
            }
        };
        if record.cancel_pending {
            // The canceller's mark, OR-ed with the launch's: a cancel an
            // unattended run asked for speaks for an unattended run there.
            // A person's ask goes out attended.
            let unattended = self.remote_cancel_unattended(record).await;
            let reason = record
                .cancel_reason
                .clone()
                .unwrap_or_else(|| "cancelled by the parent".into());
            let call = peers
                .call_tool(
                    &record.environment_id,
                    "t3_task",
                    request(
                        json!({"action": "cancel", "task_id": remote_task, "reason": reason}),
                        unattended,
                    )
                    .await,
                )
                .await;
            return match call {
                // Refused there (a person may run the task's turn): the
                // cancel is withdrawn and the task followed on.
                Ok(answer) if answer["error"] == "cancel_refused" => {
                    self.withdraw_remote_cancel(&task, record, unattended, &answer)
                        .await
                }
                Ok(_) | Err(PeerLinkError::NotLinked(_) | PeerLinkError::Revoked(_)) => {
                    self.end_remote_cancel(&task, record).await
                }
                Err(error) => {
                    self.store
                        .set_remote_poll(
                            &record.task_id,
                            now_ms() + Self::backoff(record.failures + 1),
                            Some(&error.to_string()),
                        )
                        .await
                }
            };
        }
        let answer = peers
            .call_tool(
                &record.environment_id,
                "t3_task",
                request(
                    json!({"action": "status", "task_id": remote_task}),
                    record.unattended,
                )
                .await,
            )
            .await;
        self.peer_liveness.record(&record.environment_id, &answer);
        let view = match answer {
            Ok(view) => view,
            Err(error @ (PeerLinkError::NotLinked(_) | PeerLinkError::Revoked(_))) => {
                return self
                    .fail_remote(
                        &record.task_id,
                        &format!("{error}; the task there may still be running"),
                    )
                    .await;
            }
            Err(error) => {
                return self
                    .store
                    .set_remote_poll(
                        &record.task_id,
                        now_ms() + Self::backoff(record.failures + 1),
                        Some(&error.to_string()),
                    )
                    .await;
            }
        };
        let status = view["status"]
            .as_str()
            .and_then(|raw| TaskStatus::parse(raw).ok());
        let Some(status) = status else {
            if record.failures + 1 >= MAX_DEFECTS {
                return self
                    .fail_remote(
                        &record.task_id,
                        &format!(
                            "{} kept answering without a task status: {}",
                            record.environment_label,
                            clip(&view.to_string(), 300)
                        ),
                    )
                    .await;
            }
            return self
                .store
                .set_remote_poll(
                    &record.task_id,
                    now_ms() + Self::backoff(record.failures + 1),
                    Some("answer without a status"),
                )
                .await;
        };
        if task.status.is_terminal() {
            // Finished here already: only a follow-up's reply is awaited.
            return self.follow_up_remote(record, &task, &view).await;
        }
        self.record_remote_awaiting(record, &view).await?;
        if let Some(progress) = view.get("progress").filter(|p| !p.is_null()) {
            let mut progress = progress.clone();
            progress["environment"] = json!(record.environment_label);
            self.store
                .set_task_progress(&record.task_id, &progress)
                .await?;
        }
        if status.is_terminal() {
            // Its work comes back into the folder it left from.
            let landing = match status {
                TaskStatus::Completed => self.land_remote_work(peers, record, &task, &view).await,
                _ => None,
            };
            let landing = crate::peer_remote::with_dropped_folder(record, landing);
            let result = view["summary"].as_str().map(|r| match &landing {
                Some(note) => format!("{r}\n\n{note}\n\n(Ran on {}.)", record.environment_label),
                None => format!("{r}\n\n(Ran on {}.)", record.environment_label),
            });
            let error = view["error"].as_str().map(str::to_string);
            let status = match status {
                TaskStatus::Interrupted => TaskStatus::Failed,
                other => other,
            };
            self.finalize(&task, status, result, error).await?;
            self.store
                .set_remote_summary(&record.task_id, &crate::peer_remote::summary_hash(&view))
                .await?;
            return Ok(());
        }
        self.store
            .set_remote_poll(&record.task_id, now_ms() + POLL_MS, None)
            .await
    }

    /// `environment: "auto"`: the machine with the most headroom, weighted
    /// by each link's preference. The computer the person works from is
    /// spared: taken only when no other has room. `None` picks this machine.
    pub(crate) async fn pick_environment(
        &self,
        ctx: &CallContext,
    ) -> Result<Option<PeerLinkSummary>> {
        let peers = self.peers()?;
        let devices = self.devices().await?;
        let spared = |environment_id: &str| {
            let roles = devices.as_ref().map(|devices| &devices.roles);
            roles.is_some_and(|roles| roles.is_shell(environment_id))
        };
        // The smallest wins: any other before the shell, then the headroom.
        let mut best: Option<((bool, f64), Option<PeerLinkSummary>)> = None;
        let local = self.local_resources().await;
        if !local.is_full() {
            let here = devices.as_ref().is_some_and(|devices| devices.is_shell());
            best = Some(((here, local.pressure()), None));
        }
        let mode = self.caller_mode(&ctx.thread_id).await;
        for link in peers.links().await.map_err(peer_error)? {
            if link.revoked
                || link.access == PeerLinkAccess::ReadOnly
                || mode == PeerLinkAccess::ReadOnly
            {
                continue;
            }
            // Known silent lately: never waited on again for `auto`.
            let (Some(weight), false) = (
                link.preference.weight(),
                self.peer_liveness.known(&link.environment_id) == Some(false),
            ) else {
                continue;
            };
            let answer = peers.resources(&link.environment_id).await;
            self.peer_liveness.record(&link.environment_id, &answer);
            let Ok(resources) = answer else {
                continue;
            };
            if resources.is_full() {
                continue;
            }
            let shell = spared(&link.environment_id);
            let score = (shell, resources.pressure() * weight);
            if best.as_ref().is_none_or(|(s, _)| score < *s) {
                best = Some((score, Some(link)));
            }
        }
        match best {
            Some((_, choice)) => Ok(choice),
            None => Err(OrchestratorError::request(
                "all_machines_busy",
                "Every machine is busy or excluded from automatic selection; name one with environment.",
            )),
        }
    }

    /// This machine's headroom (CPU load, memory, running turns).
    pub async fn local_resources(&self) -> EnvironmentResources {
        let mut resources = crate::resources::probe().await;
        resources.active_turns = self.local_turns().await.unwrap_or(0);
        resources
    }

    /// `t3_capabilities`' `environments`: this machine and every link.
    pub(crate) async fn environments_view(&self) -> Value {
        let Some(peers) = self.peer_links.get() else {
            return Value::Null;
        };
        let device = peers.local_device();
        let mut local = match peers.local_environment().await {
            Ok((id, label)) => json!({"environmentId": id.as_str(), "label": label, "local": true}),
            Err(_) => json!({"local": true}),
        };
        local["os"] = json!(device.os);
        local["arch"] = json!(device.arch);
        local["hostname"] = json!(device.hostname);
        let links: Vec<Value> = match peers.links().await {
            Ok(links) => links
                .into_iter()
                .map(|l| {
                    json!({
                        "environmentId": l.environment_id, "label": l.label,
                        "access": l.access.as_str(), "preference": l.preference,
                        "expiresAt": l.expires_at, "revoked": l.revoked,
                        "os": l.device.os, "arch": l.device.arch, "hostname": l.device.hostname,
                    })
                })
                .collect(),
            Err(_) => Vec::new(),
        };
        json!({
            "this": local,
            "linked": links,
            "hint": "Pass environment (id or label) to any t3_* tool to run it there; \
                     t3_delegate also takes environment='auto' to pick the machine with the most headroom.",
        })
    }
}

/// Runs linked environments' tool calls on this machine, as `scope` (the
/// installation's operator).
pub struct PeerReceiver {
    pub(crate) engine: Arc<Engine>,
    pub(crate) scope: ThreadScope,
}

impl PeerReceiver {
    pub fn new(engine: Arc<Engine>, scope: ThreadScope) -> Self {
        Self { engine, scope }
    }
}

#[async_trait]
impl PeerToolHandler for PeerReceiver {
    async fn call_peer_tool(&self, caller: PeerCaller, tool: &str, input: Value) -> Value {
        match self.run(&caller, tool, input).await {
            Ok(value) => json_ok(value),
            Err(error) => {
                if !error.is_correctable() {
                    tracing::debug!(tool, %error, "peer tool failed");
                }
                error.to_tool_json()
            }
        }
    }

    async fn resources(&self) -> EnvironmentResources {
        self.engine.local_resources().await
    }

    fn tool_catalog(&self) -> Vec<ironclaw_product_contracts::peer::PeerToolSpec> {
        crate::tools::TOOLS
            .iter()
            // These act as a calling thread, which a link has none of (a
            // script runs in its folder).
            .filter(|t| {
                !matches!(
                    t.name,
                    "t3_request_secret" | "t3_environment_link" | "zlo_script" | "zlo_game"
                )
            })
            .map(|t| {
                let mut schema = (t.schema)();
                if let Some(props) = schema.get_mut("properties").and_then(Value::as_object_mut) {
                    props.remove("environment");
                }
                ironclaw_product_contracts::peer::PeerToolSpec {
                    name: t.name.to_string(),
                    description: t.description.to_string(),
                    input_schema: schema,
                }
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_keys_are_namespaced_per_caller() {
        let a = remote_request_key("caller-a", "same");
        let b = remote_request_key("caller-b", "same");
        assert_ne!(a, b);
        assert_eq!(a, remote_request_key("caller-a", "same"));
    }

    #[test]
    fn environment_names_skip_this_machine() {
        assert_eq!(
            named_environment(&json!({"environment": "vps"})),
            Some("vps".into())
        );
        assert_eq!(named_environment(&json!({"environment": "local"})), None);
        assert_eq!(named_environment(&json!({"environment": " "})), None);
        assert_eq!(named_environment(&json!({})), None);
    }

    #[test]
    fn backoff_grows_to_a_ceiling() {
        assert_eq!(Engine::backoff(0), POLL_MS);
        assert_eq!(Engine::backoff(1), POLL_MS * 2);
        assert_eq!(Engine::backoff(50), MAX_BACKOFF_MS);
    }
}
