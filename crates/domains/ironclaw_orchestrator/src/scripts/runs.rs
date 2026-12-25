//! What the runs of an automation's script came to (`orch_script_runs`), and
//! what programs keep between runs (`orch_script_state`).
//!
//! A run is a row from the moment it starts. One with nothing to say (it
//! completed, handed over nothing, logged nothing, woke nobody) is counted
//! into the quiet row before it, so a monitor that looks every few seconds
//! does not fill the database. No row is ever deleted: the row such a run
//! started as becomes the automation's `spare` one, which the next run takes.

use ironclaw_host_api::ids::RunId;
use libsql::Value as Sql;
use serde_json::{Value, json};

use crate::engine::{Engine, Result};
use crate::error::OrchestratorError;
use crate::model::{Millis, ScheduleId, ThreadScope, now_ms};
use crate::store::{Cols, Store, json_opt, opt, s};

pub(crate) const SCRIPTS_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS orch_script_runs (
  id TEXT PRIMARY KEY,
  schedule_id TEXT NOT NULL,
  started_by TEXT NOT NULL,
  started_at INTEGER NOT NULL,
  ended_at INTEGER,
  status TEXT NOT NULL,
  output TEXT,
  error TEXT,
  log TEXT,
  calls INTEGER NOT NULL DEFAULT 0,
  run_ms INTEGER NOT NULL DEFAULT 0,
  quiet_count INTEGER NOT NULL DEFAULT 0,
  woke INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS orch_script_runs_schedule ON orch_script_runs(schedule_id, started_at);
CREATE TABLE IF NOT EXISTS orch_script_state (
  owner TEXT NOT NULL,
  key TEXT NOT NULL,
  value TEXT NOT NULL,
  updated_at INTEGER NOT NULL,
  PRIMARY KEY (owner, key)
);
"#;

/// Keys one owner may keep.
const MAX_STATE_KEYS: i64 = 256;
/// The largest kept value, as JSON text.
const MAX_STATE_VALUE_BYTES: usize = 64 * 1024;
const MAX_STATE_KEY_BYTES: usize = 200;
/// Runs one page of history holds at most.
const MAX_RUNS_LISTED: usize = 200;

const RUN_COLS: &str = "id, started_by, started_at, ended_at, status, output, error, log, calls, \
                        run_ms, quiet_count, woke";

/// How a run ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RunStatus {
    Completed,
    Failed,
    TimedOut,
}

impl RunStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::TimedOut => "timed_out",
        }
    }
}

/// What a finished run leaves behind.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct RunEnd {
    pub(crate) status: RunStatus,
    /// `{code, message}`, and `diagnostics` when the program did not compile.
    pub(crate) error: Option<Value>,
    pub(crate) output: Option<Value>,
    pub(crate) log: Vec<String>,
    pub(crate) calls: u32,
    pub(crate) run_ms: u64,
    pub(crate) woke: bool,
}

impl RunEnd {
    /// Nothing anybody would look at.
    fn quiet(&self) -> bool {
        self.status == RunStatus::Completed
            && self.output.as_ref().is_none_or(Value::is_null)
            && self.log.is_empty()
            && !self.woke
    }
}

/// One run as clients read it. A `quietCount` above zero says the row stands
/// for that many runs with nothing to say, from `startedAt` to `endedAt`.
fn run_view(row: &libsql::Row) -> Result<Value> {
    let mut c = Cols::new(row);
    Ok(json!({
        "id": c.text()?,
        "trigger": c.text()?,
        "startedAt": c.int()?,
        "endedAt": c.oint()?,
        "status": c.text()?,
        "output": c.ojson::<Value>()?,
        "error": c.ojson::<Value>()?,
        "log": c.ojson::<Vec<String>>()?.unwrap_or_default(),
        "calls": c.int()?,
        "runMs": c.int()?,
        "quietCount": c.int()?,
        "woke": c.int()? != 0,
    }))
}

fn count(value: u64) -> Sql {
    Sql::Integer(i64::try_from(value).unwrap_or(i64::MAX))
}

impl Store {
    pub(super) async fn start_script_run(
        &self,
        run: &RunId,
        schedule: &ScheduleId,
        started_by: &str,
        at: Millis,
    ) -> Result<()> {
        let values = || {
            vec![
                s(run.to_string()),
                s(schedule.as_str()),
                s(started_by),
                at.into(),
            ]
        };
        let reused = self
            .exec(
                "UPDATE orch_script_runs SET id = ?1, started_by = ?3, started_at = ?4, \
                 ended_at = NULL, status = 'running', output = NULL, error = NULL, log = NULL, \
                 calls = 0, run_ms = 0, quiet_count = 0, woke = 0 \
                 WHERE id = (SELECT id FROM orch_script_runs WHERE schedule_id = ?2 \
                 AND status = 'spare' LIMIT 1)",
                values(),
            )
            .await?;
        if reused == 0 {
            self.exec(
                "INSERT INTO orch_script_runs (id, schedule_id, started_by, started_at, status) \
                 VALUES (?1, ?2, ?3, ?4, 'running')",
                values(),
            )
            .await?;
        }
        Ok(())
    }

    pub(super) async fn finish_script_run(
        &self,
        run: &RunId,
        schedule: &ScheduleId,
        end: &RunEnd,
        at: Millis,
    ) -> Result<()> {
        let run = run.to_string();
        let quiet = end.quiet();
        if quiet {
            let counted = self
                .tx_when(
                    (
                        "UPDATE orch_script_runs SET quiet_count = quiet_count + 1, ended_at = ?3, \
                         calls = ?4, run_ms = ?5 WHERE quiet_count > 0 AND id = (SELECT id \
                         FROM orch_script_runs WHERE schedule_id = ?1 AND id != ?2 \
                         AND status != 'spare' ORDER BY started_at DESC, rowid DESC LIMIT 1)"
                            .into(),
                        vec![
                            s(schedule.as_str()),
                            s(&run),
                            at.into(),
                            count(end.calls.into()),
                            count(end.run_ms),
                        ],
                    ),
                    vec![(
                        "UPDATE orch_script_runs SET status = 'spare', ended_at = ?2 WHERE id = ?1"
                            .into(),
                        vec![s(&run), at.into()],
                    )],
                )
                .await?;
            if counted {
                return Ok(());
            }
        }
        self.exec(
            "UPDATE orch_script_runs SET ended_at = ?2, status = ?3, output = ?4, error = ?5, \
             log = ?6, calls = ?7, run_ms = ?8, quiet_count = ?9, woke = ?10 WHERE id = ?1",
            vec![
                s(&run),
                at.into(),
                s(end.status.as_str()),
                json_opt(end.output.as_ref())?,
                json_opt(end.error.as_ref())?,
                json_opt(Some(&end.log).filter(|log| !log.is_empty()))?,
                count(end.calls.into()),
                count(end.run_ms),
                i64::from(quiet).into(),
                i64::from(end.woke).into(),
            ],
        )
        .await?;
        Ok(())
    }

    /// Runs a backend that is gone left behind: it cut them.
    pub(crate) async fn cut_script_runs(&self, before: Millis) -> Result<u64> {
        self.exec(
            "UPDATE orch_script_runs SET status = 'cut', ended_at = ?1 \
             WHERE status = 'running' AND started_at < ?2",
            vec![now_ms().into(), before.into()],
        )
        .await
    }

    async fn script_runs(&self, schedule: &ScheduleId, limit: usize) -> Result<Vec<Value>> {
        let limit = i64::try_from(limit).unwrap_or(1);
        self.rows(
            &format!(
                "SELECT {RUN_COLS} FROM orch_script_runs WHERE schedule_id = ?1 \
                 AND status != 'spare' ORDER BY started_at DESC, rowid DESC LIMIT ?2"
            ),
            vec![s(schedule.as_str()), limit.into()],
            run_view,
        )
        .await
    }

    /// The latest run of `schedule`, or JSON null.
    pub(crate) async fn last_script_run(&self, schedule: &ScheduleId) -> Result<Value> {
        let latest = self.script_runs(schedule, 1).await?;
        Ok(latest.into_iter().next().unwrap_or(Value::Null))
    }

    // ── what programs keep ──────────────────────────────────────────────

    pub(super) async fn script_state(&self, owner: &str, key: &str) -> Result<Option<Value>> {
        let raw = self
            .row(
                "SELECT value FROM orch_script_state WHERE owner = ?1 AND key = ?2",
                vec![s(owner), s(key)],
                |r| Cols::new(r).text(),
            )
            .await?;
        Ok(raw.map(|raw| serde_json::from_str(&raw)).transpose()?)
    }

    pub(super) async fn script_state_all(&self, owner: &str) -> Result<Value> {
        let rows = self
            .rows(
                "SELECT key, value FROM orch_script_state WHERE owner = ?1 ORDER BY key",
                vec![s(owner)],
                |r| {
                    let mut c = Cols::new(r);
                    let key = c.text()?;
                    let value: Value = serde_json::from_str(&c.text()?)?;
                    Ok((key, value))
                },
            )
            .await?;
        Ok(Value::Object(rows.into_iter().collect()))
    }

    pub(super) async fn set_script_state(
        &self,
        owner: &str,
        key: &str,
        value: &Value,
    ) -> Result<()> {
        if key.is_empty() || key.len() > MAX_STATE_KEY_BYTES {
            return Err(OrchestratorError::invalid(format!(
                "a key is 1 to {MAX_STATE_KEY_BYTES} bytes"
            )));
        }
        let text = serde_json::to_string(value)?;
        if text.len() > MAX_STATE_VALUE_BYTES {
            return Err(OrchestratorError::request(
                "value_too_large",
                format!(
                    "{key:?} is {} bytes; a kept value is at most 64 KiB.",
                    text.len()
                ),
            ));
        }
        // One statement, so two runs of one owner never pass the limit.
        let stored = self
            .exec(
                "INSERT INTO orch_script_state (owner, key, value, updated_at) \
                 SELECT ?1, ?2, ?3, ?4 WHERE \
                 (SELECT COUNT(*) FROM orch_script_state WHERE owner = ?1) < ?5 \
                 OR EXISTS (SELECT 1 FROM orch_script_state WHERE owner = ?1 AND key = ?2) \
                 ON CONFLICT(owner, key) DO UPDATE SET value = excluded.value, \
                 updated_at = excluded.updated_at",
                vec![
                    s(owner),
                    s(key),
                    s(text),
                    now_ms().into(),
                    MAX_STATE_KEYS.into(),
                ],
            )
            .await?;
        if stored == 0 {
            return Err(OrchestratorError::request(
                "too_many_keys",
                format!(
                    "Scripts keep at most {MAX_STATE_KEYS} keys here. Delete some, or keep one \
                     list or object under one key."
                ),
            ));
        }
        Ok(())
    }

    /// The program's own forgetting of a key it set.
    pub(super) async fn delete_script_state(&self, owner: &str, key: &str) -> Result<()> {
        self.exec(
            "DELETE FROM orch_script_state WHERE owner = ?1 AND key = ?2",
            vec![s(owner), s(key)],
        )
        .await?;
        Ok(())
    }

    /// Note why a schedule's latest run or post did not work (`None`: it did).
    pub(crate) async fn set_schedule_error(
        &self,
        id: &ScheduleId,
        error: Option<String>,
    ) -> Result<()> {
        self.exec(
            "UPDATE orch_schedules SET last_error = ?2 WHERE id = ?1",
            vec![s(id.as_str()), opt(error)],
        )
        .await?;
        Ok(())
    }
}

impl Engine {
    /// The latest runs of a script automation of `scope`'s user, newest
    /// first: `{"ok": true, "runs": […]}`. Empty for a prompt automation.
    pub async fn schedule_runs(
        &self,
        scope: &ThreadScope,
        id: &ScheduleId,
        limit: usize,
    ) -> Result<Value> {
        let record = self.schedule_owned_by(scope, id).await?;
        let runs = self
            .store
            .script_runs(&record.id, limit.clamp(1, MAX_RUNS_LISTED))
            .await?;
        Ok(json!({"ok": true, "runs": runs}))
    }
}
