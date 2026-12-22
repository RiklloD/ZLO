//! Batch read queries supporting the Mission Control read model (`mission.map`,
//! `mission.attention`, `mission.ledger`) without N+1 queries or the inbox's
//! 100-thread recency page cap.

use std::collections::HashMap;

use ironclaw_host_api::ids::ThreadId;
use ironclaw_product_contracts::inbox::{GoalCheckRecord, GoalCheckStatus, GoalRecord, GoalStatus};
use ironclaw_product_contracts::peer::{AgentRequestKind, AgentRequestStatus};

use crate::cli_approvals::CliApprovalRecord;
use crate::error::OrchestratorError;
use crate::inbox::AwaitingKind;
use crate::model::{Millis, ProfileId, TaskStatus};
use crate::profiles::ProfileOwner;
use crate::store::{Cols, Store, s};
use crate::telemetry::{ThreadTelemetryRecord, TurnTelemetry};

type Result<T> = std::result::Result<T, OrchestratorError>;

/// One thread currently awaiting human input in `orch_awaiting`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AwaitingRow {
    pub thread_id: ThreadId,
    pub run_id: Option<String>,
    pub kind: AwaitingKind,
    pub since: Millis,
}

/// Lightweight task-tree edge for building projects -> tasks -> subagents.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissionTaskEdge {
    pub task_id: String,
    pub parent_thread: ThreadId,
    pub child_thread: Option<ThreadId>,
    pub root_thread: ThreadId,
    pub depth: u32,
    pub title: String,
    pub status: TaskStatus,
    pub runtime_id: String,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub created_at: Millis,
    pub started_at: Option<Millis>,
    pub finished_at: Option<Millis>,
    pub summary: Option<String>,
    pub error: Option<String>,
    pub limit_reset_at: Option<Millis>,
    /// Handed to a linked computer: which one, and its thread there.
    pub afar: Option<TaskAfar>,
}

/// Where a task that was handed to a linked computer runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskAfar {
    pub environment_id: String,
    pub label: String,
    /// `None` until that computer took it.
    pub thread: Option<String>,
}

/// Open agent request (`secret` or `link_computer`) for `mission.attention`.
#[derive(Debug, Clone, PartialEq)]
pub struct OpenAgentRequestRow {
    pub id: String,
    pub thread_id: ThreadId,
    pub kind: AgentRequestKind,
    pub created_at: Millis,
    pub expires_at: Millis,
}

/// Latest turn metadata for outcome generation and broken-turn diagnostics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LatestTurnInfo {
    pub turn_id: String,
    pub run_id: Option<String>,
    pub status: String,
    pub ended_at: Millis,
    pub error: Option<String>,
}

/// Who started a project's thread. Only [`NOVA_ASKS_ORIGIN`] rows change
/// anything: they keep asking for every approval.
pub(crate) const MISSION_ORIGINS_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS orch_mission_origins (
  thread_id TEXT PRIMARY KEY,
  origin TEXT NOT NULL,
  created_at INTEGER NOT NULL
);
"#;

/// Origin of the projects an earlier version started for Nova: they were
/// promised to ask for every approval, and still do.
pub const NOVA_ASKS_ORIGIN: &str = "nova";
/// Origin of a project Nova starts on the person's word: it runs at its
/// profile's own access mode.
pub const NOVA_ORIGIN: &str = "nova_asked";

fn parse_awaiting_kind(raw: &str) -> Result<AwaitingKind> {
    match raw {
        "approval" => Ok(AwaitingKind::Approval),
        "auth" => Ok(AwaitingKind::Auth),
        "question" => Ok(AwaitingKind::Question),
        other => Err(OrchestratorError::Corrupt(format!(
            "unknown awaiting kind {other:?}"
        ))),
    }
}

fn parse_goal_status(raw: &str) -> Result<GoalStatus> {
    match raw {
        "active" => Ok(GoalStatus::Active),
        "paused" => Ok(GoalStatus::Paused),
        "done" => Ok(GoalStatus::Done),
        other => Err(OrchestratorError::Corrupt(format!(
            "unknown goal status {other:?}"
        ))),
    }
}

fn parse_check_status(raw: &str) -> Result<GoalCheckStatus> {
    Ok(match raw {
        "not_run" => GoalCheckStatus::NotRun,
        "pending" => GoalCheckStatus::Pending,
        "awaiting_approval" => GoalCheckStatus::AwaitingApproval,
        "running" => GoalCheckStatus::Running,
        "passed" => GoalCheckStatus::Passed,
        "failed" => GoalCheckStatus::Failed,
        "needs_you" => GoalCheckStatus::NeedsYou,
        "stopped" => GoalCheckStatus::Stopped,
        other => {
            return Err(OrchestratorError::Corrupt(format!(
                "unknown goal check status {other:?}"
            )));
        }
    })
}

fn parse_task_status(raw: &str) -> Result<TaskStatus> {
    match raw {
        "starting" => Ok(TaskStatus::Starting),
        "running" => Ok(TaskStatus::Running),
        "waiting" => Ok(TaskStatus::Waiting),
        "waiting_children" => Ok(TaskStatus::WaitingChildren),
        "completed" => Ok(TaskStatus::Completed),
        "failed" => Ok(TaskStatus::Failed),
        "cancelled" => Ok(TaskStatus::Cancelled),
        "interrupted" => Ok(TaskStatus::Interrupted),
        other => Err(OrchestratorError::Corrupt(format!(
            "unknown task status {other:?}"
        ))),
    }
}

impl Store {
    /// Record how a thread was started (`person`, [`NOVA_ORIGIN`],
    /// `schedule`).
    pub async fn set_mission_origin(
        &self,
        thread: &ThreadId,
        origin: &str,
        now: Millis,
    ) -> Result<()> {
        self.exec(
            "INSERT OR IGNORE INTO orch_mission_origins (thread_id, origin, created_at) \
             VALUES (?1, ?2, ?3)",
            vec![s(thread.as_str()), s(origin), now.into()],
        )
        .await?;
        Ok(())
    }

    /// Whether `thread` is one of the projects an earlier version started for
    /// Nova with approvals forced on ([`NOVA_ASKS_ORIGIN`]).
    pub async fn is_nova_origin(&self, thread: &ThreadId) -> Result<bool> {
        let hit: Option<i64> = self
            .row(
                "SELECT 1 FROM orch_mission_origins WHERE thread_id = ?1 AND origin = ?2 LIMIT 1",
                vec![s(thread.as_str()), s(NOVA_ASKS_ORIGIN)],
                |r| Cols::new(r).int(),
            )
            .await?;
        Ok(hit.is_some())
    }

    /// All open (undecided) CLI approvals for threads owned by `owner`.
    pub async fn open_cli_approvals_for_owner(
        &self,
        owner: &ProfileOwner,
    ) -> Result<Vec<CliApprovalRecord>> {
        self.rows(
            "SELECT a.gate_ref, a.thread_id, a.run_id, a.tool_name, a.body, a.requested_at \
             FROM orch_cli_approvals a \
             JOIN orch_threads t ON t.thread_id = a.thread_id \
             WHERE t.tenant_id = ?1 AND t.user_id = ?2 AND a.decided_at IS NULL \
             ORDER BY a.requested_at ASC, a.rowid ASC",
            vec![s(owner.tenant_id.as_str()), s(owner.user_id.as_str())],
            |r| {
                let mut c = Cols::new(r);
                Ok(CliApprovalRecord {
                    gate_ref: c.text()?,
                    thread_id: ThreadId::new(c.text()?)?,
                    run_id: c.text()?,
                    tool_name: c.text()?,
                    body: c.otext()?,
                    requested_at: c.int()?,
                    decision: None,
                    reason: None,
                    decided_at: None,
                })
            },
        )
        .await
    }

    /// All uncleared goals for threads owned by `owner`, keyed by thread_id.
    pub async fn all_goals_for_owner(
        &self,
        owner: &ProfileOwner,
    ) -> Result<HashMap<String, GoalRecord>> {
        let rows = self
            .rows(
                "SELECT g.thread_id, g.objective, g.status, g.updated_at, \
                        g.check_command, g.check_max_attempts, g.check_timeout_secs, \
                        g.check_status, g.check_attempts, g.check_exit_code, \
                        g.check_output, g.check_ran_at, g.check_revision \
                 FROM orch_goals g \
                 JOIN orch_threads t ON t.thread_id = g.thread_id \
                 WHERE t.tenant_id = ?1 AND t.user_id = ?2 AND g.cleared_at IS NULL",
                vec![s(owner.tenant_id.as_str()), s(owner.user_id.as_str())],
                |r| {
                    let mut c = Cols::new(r);
                    let thread_id = c.text()?;
                    let objective = c.text()?;
                    let status = parse_goal_status(&c.text()?)?;
                    let updated_at = c.int()?;
                    let command = c.otext()?;
                    let max_attempts = c.oint()?;
                    let timeout_secs = c.oint()?;
                    let check_status = c.otext()?;
                    let attempts = c.oint()?;
                    let exit_code = c.oint()?;
                    let output_tail = c.otext()?;
                    let ran_at = c.oint()?;
                    let revision = c.oint()?.and_then(|v| u64::try_from(v).ok()).unwrap_or(0);
                    let check = match command {
                        Some(command) => Some(GoalCheckRecord {
                            revision,
                            command,
                            max_attempts: max_attempts
                                .and_then(|v| u32::try_from(v).ok())
                                .unwrap_or(crate::goals::DEFAULT_CHECK_MAX_ATTEMPTS),
                            timeout_secs: timeout_secs
                                .and_then(|v| u64::try_from(v).ok())
                                .unwrap_or(crate::goals::DEFAULT_CHECK_TIMEOUT_SECS),
                            status: check_status
                                .as_deref()
                                .map(parse_check_status)
                                .transpose()?
                                .unwrap_or(GoalCheckStatus::NotRun),
                            attempts: attempts.and_then(|v| u32::try_from(v).ok()).unwrap_or(0),
                            exit_code,
                            output_tail,
                            ran_at,
                        }),
                        None => None,
                    };
                    Ok((
                        thread_id,
                        GoalRecord {
                            objective,
                            status,
                            updated_at,
                            check,
                        },
                    ))
                },
            )
            .await?;
        Ok(rows.into_iter().collect())
    }

    /// All delegation task edges for threads owned by `owner`, oldest first.
    pub async fn all_mission_tasks_for_owner(
        &self,
        owner: &ProfileOwner,
    ) -> Result<Vec<MissionTaskEdge>> {
        self.rows(
            "SELECT k.id, k.parent_thread, k.child_thread, k.root_thread, k.depth, \
                    k.title, k.status, k.runtime_id, k.provider, k.model, \
                    k.created_at, k.started_at, k.finished_at, k.result, k.error, k.limit_reset_at, \
                    r.environment_id, r.environment_label, r.remote_thread_id \
             FROM orch_tasks k \
             JOIN orch_threads t ON t.thread_id = k.root_thread \
             LEFT JOIN orch_remote_tasks r ON r.task_id = k.id \
             WHERE t.tenant_id = ?1 AND t.user_id = ?2 \
             ORDER BY k.created_at ASC, k.rowid ASC",
            vec![s(owner.tenant_id.as_str()), s(owner.user_id.as_str())],
            |r| {
                let mut c = Cols::new(r);
                Ok(MissionTaskEdge {
                    task_id: c.text()?,
                    parent_thread: ThreadId::new(c.text()?)?,
                    child_thread: c.otext()?.map(ThreadId::new).transpose()?,
                    root_thread: ThreadId::new(c.text()?)?,
                    depth: u32::try_from(c.int()?.max(0)).unwrap_or(0),
                    title: c.text()?,
                    status: parse_task_status(&c.text()?)?,
                    runtime_id: c.text()?,
                    provider: c.otext()?,
                    model: c.otext()?,
                    created_at: c.int()?,
                    started_at: c.oint()?,
                    finished_at: c.oint()?,
                    summary: c.otext()?,
                    error: c.otext()?,
                    limit_reset_at: c.oint()?,
                    afar: match (c.otext()?, c.otext()?, c.otext()?) {
                        (Some(environment_id), Some(label), thread) => Some(TaskAfar {
                            environment_id,
                            label,
                            thread,
                        }),
                        _ => None,
                    },
                })
            },
        )
        .await
    }

    /// All currently awaiting threads (native gates) owned by `owner`.
    pub async fn awaiting_threads_for_owner(
        &self,
        owner: &ProfileOwner,
    ) -> Result<Vec<AwaitingRow>> {
        self.rows(
            "SELECT a.thread_id, a.run_id, a.kind, a.since \
             FROM orch_awaiting a \
             JOIN orch_threads t ON t.thread_id = a.thread_id \
             WHERE t.tenant_id = ?1 AND t.user_id = ?2 \
             ORDER BY a.since ASC",
            vec![s(owner.tenant_id.as_str()), s(owner.user_id.as_str())],
            |r| {
                let mut c = Cols::new(r);
                Ok(AwaitingRow {
                    thread_id: ThreadId::new(c.text()?)?,
                    run_id: c.otext()?,
                    kind: parse_awaiting_kind(&c.text()?)?,
                    since: c.int()?,
                })
            },
        )
        .await
    }

    /// Open (pending, unexpired) agent requests (`secret` / `link_computer`) for `owner`.
    pub async fn open_agent_requests_for_owner(
        &self,
        owner: &ProfileOwner,
        now: Millis,
    ) -> Result<Vec<OpenAgentRequestRow>> {
        self.rows(
            "SELECT r.id, r.thread_id, r.kind, r.created_at, r.expires_at \
             FROM orch_agent_requests r \
             JOIN orch_threads t ON t.thread_id = r.thread_id \
             WHERE t.tenant_id = ?1 AND t.user_id = ?2 \
               AND r.status = ?3 AND r.expires_at > ?4 \
             ORDER BY r.created_at ASC",
            vec![
                s(owner.tenant_id.as_str()),
                s(owner.user_id.as_str()),
                s(AgentRequestStatus::Pending.as_str()),
                now.into(),
            ],
            |r| {
                let mut c = Cols::new(r);
                let id = c.text()?;
                let thread_id = ThreadId::new(c.text()?)?;
                let kind: AgentRequestKind = serde_json::from_str(&c.text()?)?;
                let created_at = c.int()?;
                let expires_at = c.int()?;
                Ok(OpenAgentRequestRow {
                    id,
                    thread_id,
                    kind,
                    created_at,
                    expires_at,
                })
            },
        )
        .await
    }

    /// Queued message count per thread for `owner` (used to compute `blocks`).
    pub async fn queued_counts_for_owner(
        &self,
        owner: &ProfileOwner,
    ) -> Result<HashMap<String, u32>> {
        let rows = self
            .rows(
                "SELECT q.thread_id, COUNT(*) \
                 FROM orch_queue q \
                 JOIN orch_threads t ON t.thread_id = q.thread_id \
                 WHERE t.tenant_id = ?1 AND t.user_id = ?2 AND q.status = 'queued' \
                 GROUP BY q.thread_id",
                vec![s(owner.tenant_id.as_str()), s(owner.user_id.as_str())],
                |r| {
                    let mut c = Cols::new(r);
                    Ok((c.text()?, u32::try_from(c.int()?.max(0)).unwrap_or(0)))
                },
            )
            .await?;
        Ok(rows.into_iter().collect())
    }

    /// Latest telemetry record per thread for `owner` (for runaway-agent heat).
    pub async fn all_telemetry_for_owner(
        &self,
        owner: &ProfileOwner,
    ) -> Result<HashMap<String, ThreadTelemetryRecord>> {
        let rows = self
            .rows(
                "SELECT m.thread_id, m.doc, m.updated_at \
                 FROM orch_telemetry m \
                 JOIN orch_threads t ON t.thread_id = m.thread_id \
                 WHERE t.tenant_id = ?1 AND t.user_id = ?2",
                vec![s(owner.tenant_id.as_str()), s(owner.user_id.as_str())],
                |r| {
                    let mut c = Cols::new(r);
                    let thread_id = c.text()?;
                    let telemetry: TurnTelemetry =
                        serde_json::from_str(&c.text()?).unwrap_or_default();
                    let updated_at = c.int()?;
                    Ok((
                        thread_id,
                        ThreadTelemetryRecord {
                            telemetry,
                            updated_at,
                        },
                    ))
                },
            )
            .await?;
        Ok(rows.into_iter().collect())
    }

    /// Latest recorded turn row for `thread`.
    pub async fn latest_turn_info(&self, thread: &ThreadId) -> Result<Option<LatestTurnInfo>> {
        self.row(
            "SELECT id, run_id, status, ended_at, error \
             FROM orch_turns WHERE thread_id = ?1 \
             ORDER BY ended_at DESC, rowid DESC LIMIT 1",
            vec![s(thread.as_str())],
            |r| {
                let mut c = Cols::new(r);
                Ok(LatestTurnInfo {
                    turn_id: c.text()?,
                    run_id: c.otext()?,
                    status: c.text()?,
                    ended_at: c.int()?,
                    error: c.otext()?,
                })
            },
        )
        .await
    }

    /// Find the owner's persistent Nova thread, if one exists.
    pub async fn nova_thread_id(&self, owner: &ProfileOwner) -> Result<Option<ThreadId>> {
        let nova_id = ProfileId::new(ironclaw_product_contracts::profiles::NOVA_PROFILE_ID)?;
        self.row(
            "SELECT thread_id FROM orch_threads \
             WHERE tenant_id = ?1 AND user_id = ?2 AND profile_id = ?3 \
             ORDER BY created_at ASC LIMIT 1",
            vec![
                s(owner.tenant_id.as_str()),
                s(owner.user_id.as_str()),
                s(nova_id.as_str()),
            ],
            |r| Ok(ThreadId::new(Cols::new(r).text()?)?),
        )
        .await
    }
}
