//! `t3_schedule`: scheduled prompts that post into an orchestrated thread,
//! even when no turn is active. A fire is a durable queue item authored by
//! `schedule`, so it waits while the thread is busy or held by a user Stop
//! and drains on the same tick when the thread is idle.
//!
//! The engine keeps the schedule rows (`orch_schedules`) and fires due rows
//! on its existing tick. *When* a schedule fires is not decided here: the
//! host plugs a [`SchedulePlanner`] in (the product tier backs it with the
//! routines engine's cron/timezone grammar in `ironclaw_triggers`), so there
//! is exactly one schedule grammar in the deployment.
//!
//! Fires are at-most-once: the row's `next_run_at` advances with a
//! conditional update before the queue insert, so two engines (or a retry
//! after a crash between the two writes) never post the same slot twice.
//!
//! A schedule posts into the thread that created it, or (with
//! `bind_to_current_thread=false`) into a fresh thread per run on the same
//! engine, profile and model. `{type:'webhook'}` schedules have no clock:
//! they fire per request to their loopback URL (`crate::schedule_webhooks`).

use ironclaw_host_api::ids::{TenantId, ThreadId, UserId};
use libsql::Value as Sql;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::engine::{CallContext, Engine, Result};
use crate::error::OrchestratorError;
use crate::model::*;
use crate::store::{Cols, s};

pub(crate) const SCHEDULES_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS orch_schedules (
  id TEXT PRIMARY KEY,
  tenant_id TEXT NOT NULL,
  user_id TEXT NOT NULL,
  thread_id TEXT NOT NULL,
  title TEXT NOT NULL,
  prompt TEXT NOT NULL,
  spec TEXT NOT NULL,
  enabled INTEGER NOT NULL DEFAULT 1,
  next_run_at INTEGER,
  last_run_at INTEGER,
  run_count INTEGER NOT NULL DEFAULT 0,
  last_error TEXT,
  client_request_id TEXT,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS orch_schedules_due ON orch_schedules(enabled, next_run_at);
CREATE INDEX IF NOT EXISTS orch_schedules_owner ON orch_schedules(tenant_id, user_id);
CREATE UNIQUE INDEX IF NOT EXISTS orch_schedules_request ON orch_schedules(thread_id, client_request_id)
  WHERE client_request_id IS NOT NULL;
"#;

/// Columns added after the table first shipped, with their definitions.
const ADDED_COLUMNS: [(&str, &str); 7] = [
    ("new_thread", "INTEGER NOT NULL DEFAULT 0"),
    ("webhook_token", "TEXT"),
    ("signature", "TEXT"),
    ("last_run_thread_id", "TEXT"),
    ("last_delivery_at", "INTEGER"),
    ("last_delivery_status", "TEXT"),
    ("computer_use_reads", "TEXT"),
];

/// Bring an existing `orch_schedules` up to the current columns.
pub(crate) async fn upgrade_schema(store: &crate::store::Store) -> Result<()> {
    let present = store
        .rows("PRAGMA table_info(orch_schedules)", vec![], |r| {
            let mut c = Cols::new(r);
            c.int()?;
            c.text()
        })
        .await?;
    for (name, definition) in ADDED_COLUMNS {
        if !present.iter().any(|p| p == name) {
            store
                .exec(
                    &format!("ALTER TABLE orch_schedules ADD COLUMN {name} {definition}"),
                    vec![],
                )
                .await?;
        }
    }
    Ok(())
}

/// The webhook spec: no clock, one fire per request.
pub(crate) fn is_webhook(spec: &Value) -> bool {
    spec.get("type").and_then(Value::as_str) == Some("webhook")
}

const MAX_PROMPT_BYTES: usize = 32 * 1024;
const MAX_TITLE_CHARS: usize = 120;
/// Due rows fired per tick; the rest wait for the next tick.
const FIRES_PER_TICK: u32 = 32;

/// The message a run of the schedule `title` starts its thread with.
fn run_words(title: &str, prompt: &str) -> String {
    format!("[Scheduled: {title}]\n\n{prompt}")
}

/// The schedule a message was sent by ([`run_words`]), by name.
pub fn run_title(words: &str) -> Option<&str> {
    let (title, _) = words.strip_prefix("[Scheduled: ")?.split_once("]\n\n")?;
    Some(title)
}

/// Schedule grammar the host provides. Specs are the T3 trigger objects
/// (`{type:'interval', everyMs}`, `{type:'fixed_time', timeOfDay, weekdays}`).
pub trait SchedulePlanner: Send + Sync {
    /// Validate a schedule object and return its canonical form.
    fn normalize(&self, raw: &Value) -> Result<Value>;
    /// First fire strictly after `now`. `last_slot` is the slot that just
    /// fired (interval schedules stay on their grid); `None` = never again.
    fn next_after(
        &self,
        spec: &Value,
        last_slot: Option<Millis>,
        now: Millis,
    ) -> Result<Option<Millis>>;
    /// Human label, e.g. "every 2 hours" or "weekdays at 09:00".
    fn describe(&self, spec: &Value) -> String;
    /// Fires run with nobody watching: reject prompts the unattended-prompt
    /// safety scan refuses, at create/update time.
    fn check_prompt(&self, prompt: &str) -> Result<()>;
}

#[derive(Debug, Clone, PartialEq)]
pub struct ScheduleRecord {
    pub id: ScheduleId,
    pub tenant_id: TenantId,
    pub user_id: UserId,
    pub thread_id: ThreadId,
    pub title: String,
    pub prompt: String,
    pub spec: Value,
    pub enabled: bool,
    pub next_run_at: Option<Millis>,
    pub last_run_at: Option<Millis>,
    pub run_count: i64,
    pub last_error: Option<String>,
    pub created_at: Millis,
    /// Each run starts a fresh thread instead of posting into `thread_id`.
    pub new_thread: bool,
    /// Webhook schedules: the secret part of their URL.
    pub webhook_token: Option<String>,
    /// Webhook schedules: the optional HMAC-SHA256 check
    /// (`{header, encoding, prefix, secret}`).
    pub signature: Option<Value>,
    /// The thread the latest run was posted into.
    pub last_run_thread_id: Option<ThreadId>,
    /// Webhook schedules: when the latest request bearing the right token
    /// arrived, and how it was answered (`crate::schedule_webhooks`).
    pub last_delivery_at: Option<Millis>,
    pub last_delivery_status: Option<String>,
    /// The computer-use reading tools its runs may use with nobody present
    /// (`crate::schedule_reads`); empty: none.
    pub computer_use_reads: Vec<String>,
}

pub(crate) const COLS: &str = "id, tenant_id, user_id, thread_id, title, prompt, spec, enabled, next_run_at, \
                    last_run_at, run_count, last_error, created_at, new_thread, webhook_token, \
                    signature, last_run_thread_id, last_delivery_at, last_delivery_status, \
                    computer_use_reads";

pub(crate) fn schedule_row(row: &libsql::Row) -> Result<ScheduleRecord> {
    let mut c = Cols::new(row);
    Ok(ScheduleRecord {
        id: ScheduleId::new(c.text()?)?,
        tenant_id: TenantId::new(c.text()?)?,
        user_id: UserId::new(c.text()?)?,
        thread_id: ThreadId::new(c.text()?)?,
        title: c.text()?,
        prompt: c.text()?,
        spec: serde_json::from_str(&c.text()?)?,
        enabled: c.int()? != 0,
        next_run_at: c.oint()?,
        last_run_at: c.oint()?,
        run_count: c.int()?,
        last_error: c.otext()?,
        created_at: c.int()?,
        new_thread: c.int()? != 0,
        webhook_token: c.otext()?,
        signature: c
            .otext()?
            .map(|raw| serde_json::from_str(&raw))
            .transpose()?,
        last_run_thread_id: c.otext()?.map(ThreadId::new).transpose()?,
        last_delivery_at: c.oint()?,
        last_delivery_status: c.otext()?,
        computer_use_reads: crate::schedule_reads::decode(c.otext()?)?,
    })
}

impl crate::store::Store {
    /// Whether an enabled schedule posts into `thread` itself (not into a
    /// fresh thread per run).
    pub(crate) async fn posting_schedule(&self, thread: &ThreadId) -> Result<bool> {
        Ok(self
            .row(
                "SELECT 1 FROM orch_schedules WHERE thread_id = ?1 AND enabled = 1 \
                 AND new_thread = 0 LIMIT 1",
                vec![s(thread.as_str())],
                |_| Ok(()),
            )
            .await?
            .is_some())
    }
}

fn opt_int(v: Option<Millis>) -> Sql {
    v.map_or(Sql::Null, Sql::Integer)
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(crate) struct ScheduleArgs {
    action: String,
    id: Option<String>,
    prompt: Option<String>,
    title: Option<String>,
    schedule: Option<Value>,
    bind_to_current_thread: Option<bool>,
    enabled: Option<bool>,
    /// Absent: keep the stored signature. `null`: remove it. A value: set it.
    #[serde(deserialize_with = "present")]
    signature: Option<Option<Value>>,
    client_request_id: Option<String>,
    /// Computer-use reading tools the runs may use (`computer_use.<engine>.<tool>`).
    /// Absent keeps the stored list on update; `[]` clears it.
    computer_use_reads: Option<Vec<String>>,
}

/// Keeps a JSON `null` apart from an absent key (`Some(None)` vs `None`).
fn present<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Option<Option<Value>>, D::Error> {
    Ok(Some(Option::deserialize(d)?))
}

/// Who asks for a schedule change. The model (`t3_schedule`) may not
/// replace, regenerate or remove an existing signing secret; the owner on
/// the Automations page may.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ScheduleAuthority {
    Model,
    Owner,
}

impl Engine {
    pub(crate) fn planner(&self) -> Result<std::sync::Arc<dyn SchedulePlanner>> {
        self.schedule_planner.get().cloned().ok_or_else(|| {
            OrchestratorError::request(
                "schedules_unavailable",
                "Schedules are not available in this backend.",
            )
        })
    }

    pub(crate) async fn schedule_tool(
        &self,
        ctx: &CallContext,
        mut a: ScheduleArgs,
        authority: ScheduleAuthority,
    ) -> Result<Value> {
        // A signing secret from `t3_request_secret` arrives as a one-use ref.
        if let Some(Some(signature)) = a.signature.as_mut() {
            self.resolve_signature_secret_ref(signature).await?;
        }
        // Only the person lets an automation read the screen (the
        // Automations page); the model may clear the list, never fill it.
        if authority == ScheduleAuthority::Model
            && a.computer_use_reads
                .as_ref()
                .is_some_and(|ids| !ids.is_empty())
        {
            return Err(OrchestratorError::request(
                "computer_use_reads_owner_only",
                crate::schedule_reads::OWNER_ONLY,
            ));
        }
        match a.action.as_str() {
            "list" => self.schedule_list(ctx).await,
            "create" => self.schedule_create(ctx, a).await,
            "update" | "delete" | "run_now" => {
                let id =
                    a.id.as_deref()
                        .map(str::trim)
                        .filter(|v| !v.is_empty())
                        .ok_or_else(|| OrchestratorError::invalid("id is required"))?;
                let record = self.owned_schedule(ctx, &ScheduleId::new(id)?).await?;
                // A run nobody started neither edits nor fires a schedule
                // the person let read the screen.
                if authority == ScheduleAuthority::Model
                    && a.action != "delete"
                    && !record.computer_use_reads.is_empty()
                    && self.caller_unattended(ctx)
                {
                    return Err(OrchestratorError::request(
                        "computer_use_reads_unattended",
                        crate::schedule_reads::UNATTENDED_REFUSED,
                    ));
                }
                match a.action.as_str() {
                    "update" => self.schedule_update(record, a, authority).await,
                    "delete" => self.schedule_delete(record).await,
                    _ => self.schedule_run_now(record).await,
                }
            }
            _ => Err(OrchestratorError::invalid(
                "action must be create, list, update, delete or run_now",
            )),
        }
    }

    /// A schedule synced from another computer belongs to a thread that
    /// stays there: it can be edited or removed here, by the person or an
    /// agent, but it is switched on and run only where its thread is.
    async fn schedule_thread_is_here(&self, r: &ScheduleRecord) -> Result<()> {
        if self.store.thread(&r.thread_id).await?.is_some() {
            return Ok(());
        }
        Err(OrchestratorError::request(
            "schedule_thread_elsewhere",
            "This automation's thread is on another computer, so it runs there. Make a \
             schedule here to run it on this computer.",
        ))
    }

    async fn owned_schedule(&self, ctx: &CallContext, id: &ScheduleId) -> Result<ScheduleRecord> {
        match self.schedule(id).await? {
            Some(r) if r.tenant_id == ctx.scope.tenant_id && r.user_id == ctx.scope.user_id => {
                Ok(r)
            }
            _ => Err(OrchestratorError::not_found(
                "schedule_not_found",
                format!("No schedule {id} for this user."),
            )),
        }
    }

    pub async fn schedule(&self, id: &ScheduleId) -> Result<Option<ScheduleRecord>> {
        self.store
            .row(
                &format!("SELECT {COLS} FROM orch_schedules WHERE id = ?1"),
                vec![s(id.as_str())],
                schedule_row,
            )
            .await
    }

    /// `reveal_url`: the URL carries the webhook's token, so the desktop
    /// list shows a masked one and reveals it on request.
    fn schedule_view(&self, r: &ScheduleRecord, reveal_url: bool) -> Value {
        let describe = if is_webhook(&r.spec) {
            "on each webhook request".to_string()
        } else {
            self.schedule_planner
                .get()
                .map(|p| p.describe(&r.spec))
                .unwrap_or_default()
        };
        let mut view = json!({
            "id": r.id.as_str(), "title": r.title, "prompt": r.prompt, "schedule": r.spec,
            "describe": describe, "enabled": r.enabled, "threadId": r.thread_id.as_str(),
            "bindToCurrentThread": !r.new_thread,
            "nextRunAt": r.next_run_at, "lastRunAt": r.last_run_at, "runCount": r.run_count,
            "lastError": r.last_error, "createdAt": r.created_at,
            "lastRunThreadId": r.last_run_thread_id.as_ref().map(ThreadId::as_str),
            "lastDelivery": r.last_delivery_status.as_ref().map(|status| {
                json!({"status": status, "at": r.last_delivery_at})
            }),
            "computerUseReads": r.computer_use_reads,
        });
        if is_webhook(&r.spec) {
            if reveal_url {
                view["webhookUrl"] = json!(self.webhook_url(r));
            } else {
                view["webhookUrlMasked"] = json!(self.webhook_url_masked(r));
            }
            // The secret never leaves the store.
            view["signature"] = r.signature.as_ref().map_or(Value::Null, |s| {
                json!({"header": s["header"], "encoding": s["encoding"], "prefix": s["prefix"], "hasSecret": true})
            });
        }
        view
    }

    /// Read the row back so the tool reports the stored definition.
    async fn schedule_readback(&self, id: &ScheduleId) -> Result<Value> {
        let record = self
            .schedule(id)
            .await?
            .ok_or_else(|| OrchestratorError::Store("schedule row vanished after write".into()))?;
        Ok(json!({"ok": true, "schedule": self.schedule_view(&record, true)}))
    }

    async fn schedule_list(&self, ctx: &CallContext) -> Result<Value> {
        let rows = self.owned_schedules(&ctx.scope).await?;
        let views: Vec<Value> = rows.iter().map(|r| self.schedule_view(r, true)).collect();
        Ok(json!({"ok": true, "schedules": views}))
    }

    async fn owned_schedules(&self, scope: &ThreadScope) -> Result<Vec<ScheduleRecord>> {
        self.store
            .rows(
                &format!(
                    "SELECT {COLS} FROM orch_schedules WHERE tenant_id = ?1 AND user_id = ?2 \
                     ORDER BY created_at"
                ),
                vec![s(scope.tenant_id.as_str()), s(scope.user_id.as_str())],
                schedule_row,
            )
            .await
    }

    pub(crate) fn check_schedule_text(
        planner: &dyn SchedulePlanner,
        prompt: &str,
    ) -> Result<String> {
        let prompt = prompt.trim();
        if prompt.is_empty() || prompt.len() > MAX_PROMPT_BYTES {
            return Err(OrchestratorError::invalid(
                "prompt is required (at most 32 KiB)",
            ));
        }
        planner.check_prompt(prompt)?;
        Ok(prompt.to_string())
    }

    async fn schedule_create(&self, ctx: &CallContext, a: ScheduleArgs) -> Result<Value> {
        let planner = self.planner()?;
        let prompt = Self::check_schedule_text(&*planner, a.prompt.as_deref().unwrap_or(""))?;
        let raw = a
            .schedule
            .as_ref()
            .ok_or_else(|| OrchestratorError::invalid("schedule is required"))?;
        let spec = normalize_spec(&*planner, raw)?;
        let signature = crate::schedule_webhooks::check_signature(
            &spec,
            a.signature.clone().flatten().as_ref(),
        )?;
        let reads =
            crate::schedule_reads::normalize(a.computer_use_reads.as_deref().unwrap_or(&[]))?;
        crate::schedule_reads::refuse_on_webhook(&spec, &reads)?;
        self.check_declared_reads(&reads)?;
        let enabled = a.enabled.unwrap_or(true);
        let request = a
            .client_request_id
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty());
        if let Some(request) = request
            && let Some(existing) = self
                .store
                .row(
                    "SELECT id FROM orch_schedules WHERE thread_id = ?1 AND client_request_id = ?2",
                    vec![s(ctx.thread_id.as_str()), s(request)],
                    |r| Cols::new(r).text(),
                )
                .await?
        {
            return self.schedule_readback(&ScheduleId::new(existing)?).await;
        }
        let now = now_ms();
        let next = next_slot(&*planner, &spec, None, now)?;
        let token = is_webhook(&spec).then(crate::schedule_webhooks::new_token);
        let title = a
            .title
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(|v| v.chars().take(MAX_TITLE_CHARS).collect::<String>())
            .unwrap_or_else(|| prompt.chars().take(60).collect());
        let id = ScheduleId::generate();
        self.store
            .exec(
                "INSERT INTO orch_schedules (id, tenant_id, user_id, thread_id, title, prompt, spec, \
                 enabled, next_run_at, client_request_id, created_at, updated_at, new_thread, \
                 webhook_token, signature, computer_use_reads) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?14, ?8, ?9, ?10, ?10, ?11, ?12, ?13, ?15)",
                vec![
                    s(id.as_str()),
                    s(ctx.scope.tenant_id.as_str()),
                    s(ctx.scope.user_id.as_str()),
                    s(ctx.thread_id.as_str()),
                    s(&title),
                    s(&prompt),
                    s(serde_json::to_string(&spec)?),
                    opt_int(next),
                    request.map_or(Sql::Null, s),
                    now.into(),
                    i64::from(a.bind_to_current_thread == Some(false)).into(),
                    token.map_or(Sql::Null, s),
                    opt_json(signature.as_ref())?,
                    i64::from(enabled).into(),
                    crate::schedule_reads::encode(&reads)?,
                ],
            )
            .await?;
        self.schedule_readback(&id).await
    }

    async fn schedule_update(
        &self,
        r: ScheduleRecord,
        a: ScheduleArgs,
        authority: ScheduleAuthority,
    ) -> Result<Value> {
        let planner = self.planner()?;
        let prompt = match a.prompt.as_deref() {
            Some(p) => Self::check_schedule_text(&*planner, p)?,
            None => r.prompt.clone(),
        };
        let spec = match &a.schedule {
            Some(raw) => normalize_spec(&*planner, raw)?,
            None => r.spec.clone(),
        };
        // `signature` absent keeps the stored one; `null` removes it. An
        // existing secret is the owner's to change, never the model's.
        if authority == ScheduleAuthority::Model && a.signature.is_some() && r.signature.is_some() {
            return Err(OrchestratorError::request(
                "signature_owner_only",
                "This webhook's signing secret is managed on the Automations page (rotate or turn off signing there).",
            ));
        }
        let signature = match &a.signature {
            None if is_webhook(&spec) => r.signature.clone(),
            None => None,
            Some(given) => crate::schedule_webhooks::check_signature(&spec, given.as_ref())?,
        };
        let token = match (is_webhook(&spec), &r.webhook_token) {
            (true, Some(token)) => Some(token.clone()),
            (true, None) => Some(crate::schedule_webhooks::new_token()),
            (false, _) => None,
        };
        let new_thread = a.bind_to_current_thread.map_or(r.new_thread, |bind| !bind);
        // A list given is checked against the engine attached now; the
        // stored one is kept as it is (the fire checks it again). The person
        // let *this* automation read the screen: once the model changes what
        // it runs, when, or where, the person must turn it on again.
        let model_changed_run = authority == ScheduleAuthority::Model
            && (prompt != r.prompt || spec != r.spec || new_thread != r.new_thread);
        let reads = match a.computer_use_reads.as_deref() {
            Some(raw) => {
                let reads = crate::schedule_reads::normalize(raw)?;
                self.check_declared_reads(&reads)?;
                reads
            }
            None if model_changed_run => Vec::new(),
            None => r.computer_use_reads.clone(),
        };
        let reads_cleared = !r.computer_use_reads.is_empty() && reads.is_empty();
        crate::schedule_reads::refuse_on_webhook(&spec, &reads)?;
        let enabled = a.enabled.unwrap_or(r.enabled);
        if enabled && !r.enabled {
            self.schedule_thread_is_here(&r).await?;
        }
        let title = a
            .title
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(|v| v.chars().take(MAX_TITLE_CHARS).collect::<String>())
            .unwrap_or_else(|| r.title.clone());
        // A new grammar or a re-enable starts from now; otherwise keep the slot.
        // One that is off has no next run.
        let next = if !enabled {
            None
        } else if a.schedule.is_some() || !r.enabled {
            next_slot(&*planner, &spec, None, now_ms())?
        } else {
            r.next_run_at
        };
        self.store
            .exec(
                "UPDATE orch_schedules SET title = ?2, prompt = ?3, spec = ?4, enabled = ?5, \
                 next_run_at = ?6, updated_at = ?7, new_thread = ?8, webhook_token = ?9, \
                 signature = ?10, computer_use_reads = ?11 WHERE id = ?1",
                vec![
                    s(r.id.as_str()),
                    s(&title),
                    s(&prompt),
                    s(serde_json::to_string(&spec)?),
                    i64::from(enabled).into(),
                    opt_int(next),
                    now_ms().into(),
                    i64::from(new_thread).into(),
                    token.map_or(Sql::Null, s),
                    opt_json(signature.as_ref())?,
                    crate::schedule_reads::encode(&reads)?,
                ],
            )
            .await?;
        let mut view = self.schedule_readback(&r.id).await?;
        if reads_cleared && model_changed_run {
            view["note"] = json!(crate::schedule_reads::CLEARED_NOTE);
        }
        Ok(view)
    }

    async fn schedule_delete(&self, r: ScheduleRecord) -> Result<Value> {
        self.store
            .exec(
                "DELETE FROM orch_schedules WHERE id = ?1",
                vec![s(r.id.as_str())],
            )
            .await?;
        Ok(json!({"ok": true, "deleted": r.id.as_str()}))
    }

    async fn schedule_run_now(&self, r: ScheduleRecord) -> Result<Value> {
        self.schedule_thread_is_here(&r).await?;
        let (queued, thread) = self.post_schedule(&r, &r.prompt, now_ms()).await?;
        let mut view = self.schedule_readback(&r.id).await?;
        view["queuedId"] = json!(queued.as_str());
        view["runThreadId"] = json!(thread.as_str());
        Ok(view)
    }

    /// Queue one run of `r` with `prompt` (the stored prompt, or a
    /// webhook's rendering of it): into its thread, or a fresh one.
    pub(crate) async fn post_schedule(
        &self,
        r: &ScheduleRecord,
        prompt: &str,
        now: Millis,
    ) -> Result<(QueueItemId, ThreadId)> {
        let text = run_words(&r.title, prompt);
        // Its declared reads must still be reading tools of the engine
        // attached now: otherwise nothing is posted and the schedule says why.
        crate::schedule_reads::refuse_on_webhook(&r.spec, &r.computer_use_reads)?;
        self.check_declared_reads(&r.computer_use_reads)?;
        let target = if r.new_thread {
            self.schedule_run_thread(r, now).await?
        } else {
            // A moved thread is closed: the fire ends on `last_error`.
            self.refuse_moved(&r.thread_id).await?;
            r.thread_id.clone()
        };
        let id = self
            .store
            .queue_add_scheduled(&target, &text, &r.computer_use_reads)
            .await?;
        self.store
            .exec(
                "UPDATE orch_schedules SET last_run_at = ?2, run_count = run_count + 1, \
                 last_error = NULL, last_run_thread_id = ?3 WHERE id = ?1",
                vec![s(r.id.as_str()), now.into(), s(target.as_str())],
            )
            .await?;
        Ok((id, target))
    }

    /// A fresh thread for one run: the schedule thread's engine, profile,
    /// provider and model, titled after the schedule.
    async fn schedule_run_thread(&self, r: &ScheduleRecord, now: Millis) -> Result<ThreadId> {
        let origin = self.store.thread(&r.thread_id).await?.ok_or_else(|| {
            OrchestratorError::not_found("thread_not_found", "The schedule's thread is gone.")
        })?;
        let runtime = self.runtime(&origin.runtime_id)?;
        // The thread's own `automation` mark says what started it.
        let title = r.title.clone();
        let created = runtime
            .create_thread(crate::runtime::CreateThread {
                scope: origin.scope.clone(),
                title: Some(title.clone()),
                provider: origin.provider.clone(),
                model: origin.model.clone(),
                idempotency_key: format!("schedule:{}:{now}", r.id),
            })
            .await?;
        let mut thread = ThreadRecord::new(created.thread_id, origin.scope.clone(), runtime.id());
        thread.profile_id = origin.profile_id.clone();
        thread.provider = created.provider.or(origin.provider);
        thread.model = created.model.or(origin.model);
        thread.title = Some(title);
        thread.native_session_id = created.native_session_id;
        self.store.ensure_thread(&thread).await?;
        Ok(thread.thread_id)
    }

    /// Tick step: post every due schedule into its thread's queue. Missed
    /// slots (backend down) collapse into one fire.
    pub(crate) async fn fire_schedules(&self) -> Result<()> {
        let Some(planner) = self.schedule_planner.get().cloned() else {
            return Ok(());
        };
        let now = now_ms();
        let due = self
            .store
            .rows(
                &format!(
                    "SELECT {COLS} FROM orch_schedules WHERE enabled = 1 AND next_run_at IS NOT NULL \
                     AND next_run_at <= ?1 ORDER BY next_run_at LIMIT {FIRES_PER_TICK}"
                ),
                vec![now.into()],
                schedule_row,
            )
            .await?;
        for r in due {
            let (next, error) = match planner.next_after(&r.spec, r.next_run_at, now) {
                Ok(next) => (next, None),
                Err(e) => (None, Some(e.to_string())),
            };
            // Claim the slot; a lost race means another writer fired it.
            let claimed = self
                .store
                .exec(
                    "UPDATE orch_schedules SET next_run_at = ?3, last_error = ?4, updated_at = ?5 \
                     WHERE id = ?1 AND next_run_at = ?2",
                    vec![
                        s(r.id.as_str()),
                        opt_int(r.next_run_at),
                        opt_int(next),
                        error.clone().map_or(Sql::Null, s),
                        now.into(),
                    ],
                )
                .await?;
            if claimed == 0 || error.is_some() {
                continue;
            }
            if self.store.thread(&r.thread_id).await?.is_none() {
                self.store
                    .exec(
                        "UPDATE orch_schedules SET enabled = 0, last_error = 'thread_not_found' \
                         WHERE id = ?1",
                        vec![s(r.id.as_str())],
                    )
                    .await?;
                continue;
            }
            // The slot is claimed: a failed post is recorded on its
            // schedule and the other due schedules still fire.
            if let Err(error) = self.post_schedule(&r, &r.prompt, now).await {
                // debug!: a background tick (REPL/TUI rule), and a stale
                // schedule hits this every interval; `last_error` shows it.
                tracing::debug!(schedule = %r.id, %error, "scheduled run could not be posted");
                self.store
                    .exec(
                        "UPDATE orch_schedules SET last_error = ?2 WHERE id = ?1",
                        vec![s(r.id.as_str()), s(clip(&error.to_string(), 500))],
                    )
                    .await?;
            }
        }
        Ok(())
    }
}

/// Slots a preview shows.
const PREVIEW_RUNS: usize = 3;

/// The desktop's schedule surface (the product tier's `orchestrator.schedule*`
/// operations). Ownership is the caller's tenant and user, as for the tool.
impl Engine {
    /// One `t3_schedule` action on behalf of `ctx` (`create` posts into
    /// `ctx.thread_id`, which the caller has already checked it owns).
    pub async fn schedule_action(&self, ctx: &CallContext, args: Value) -> Result<Value> {
        let args: ScheduleArgs = serde_json::from_value(args)
            .map_err(|e| OrchestratorError::invalid(format!("bad schedule request: {e}")))?;
        self.schedule_tool(ctx, args, ScheduleAuthority::Owner)
            .await
    }

    /// Every schedule of `scope`'s user, with webhook URLs masked.
    pub async fn schedule_list_for(&self, scope: &ThreadScope) -> Result<Value> {
        let rows = self.owned_schedules(scope).await?;
        let mut views = Vec::with_capacity(rows.len());
        for r in &rows {
            let mut view = self.schedule_view(r, false);
            // The run's profile and model live on the schedule's thread.
            if let Some(thread) = self.store.thread(&r.thread_id).await? {
                view["profileId"] = json!(thread.profile_id.as_ref().map(|p| p.as_str()));
                view["provider"] = json!(thread.provider);
                view["model"] = json!(thread.model);
            }
            views.push(view);
        }
        // What the editor's "read the screen" opt-in would declare now.
        let computer_use = self
            .read_offer()
            .map(|offer| json!({"engine": offer.engine, "reads": offer.reads}));
        Ok(json!({"ok": true, "schedules": views, "computerUse": computer_use}))
    }

    /// Validate a schedule (and optionally its prompt) without storing
    /// anything: the canonical spec, its label and the next fire times.
    pub fn schedule_preview(&self, raw: &Value, prompt: Option<&str>) -> Result<Value> {
        let planner = self.planner()?;
        if let Some(prompt) = prompt {
            Self::check_schedule_text(&*planner, prompt)?;
        }
        let spec = normalize_spec(&*planner, raw)?;
        let mut runs = Vec::new();
        if !is_webhook(&spec) {
            let mut at = now_ms();
            let mut last = None;
            while runs.len() < PREVIEW_RUNS {
                let Some(next) = planner.next_after(&spec, last, at)? else {
                    break;
                };
                runs.push(next);
                last = Some(next);
                at = next;
            }
        }
        let describe = if is_webhook(&spec) {
            "on each webhook request".to_string()
        } else {
            planner.describe(&spec)
        };
        Ok(json!({"ok": true, "schedule": spec, "describe": describe, "nextRuns": runs}))
    }

    async fn schedule_owned_by(
        &self,
        scope: &ThreadScope,
        id: &ScheduleId,
    ) -> Result<ScheduleRecord> {
        match self.schedule(id).await? {
            Some(r) if r.tenant_id == scope.tenant_id && r.user_id == scope.user_id => Ok(r),
            _ => Err(OrchestratorError::not_found(
                "schedule_not_found",
                format!("No schedule {id} for this user."),
            )),
        }
    }

    /// The webhook's full URL and signing secret. Only the desktop's
    /// explicit Reveal asks for this; the tool never returns the secret.
    pub async fn schedule_reveal(&self, scope: &ThreadScope, id: &ScheduleId) -> Result<Value> {
        let r = self.schedule_owned_by(scope, id).await?;
        if !is_webhook(&r.spec) {
            return Err(OrchestratorError::invalid(
                "only webhook schedules have a secret",
            ));
        }
        Ok(json!({
            "ok": true,
            "id": r.id.as_str(),
            "webhookUrl": self.webhook_url(&r),
            "signature": r.signature,
        }))
    }

    /// A fresh signing secret for a webhook schedule; the URL stays. A
    /// webhook without a signature gains the desktop's default one.
    pub async fn schedule_rotate_secret(
        &self,
        scope: &ThreadScope,
        id: &ScheduleId,
    ) -> Result<Value> {
        let r = self.schedule_owned_by(scope, id).await?;
        if !is_webhook(&r.spec) {
            return Err(OrchestratorError::invalid(
                "only webhook schedules have a secret",
            ));
        }
        let mut raw = r.signature.clone().unwrap_or_else(|| {
            json!({"header": crate::schedule_webhooks::DEFAULT_SIGNATURE_HEADER, "prefix": "sha256=", "encoding": "hex"})
        });
        raw["secret"] = Value::Null;
        raw["generate"] = json!(true);
        let signature = crate::schedule_webhooks::check_signature(&r.spec, Some(&raw))?;
        self.store
            .exec(
                "UPDATE orch_schedules SET signature = ?2, updated_at = ?3 WHERE id = ?1",
                vec![
                    s(r.id.as_str()),
                    opt_json(signature.as_ref())?,
                    now_ms().into(),
                ],
            )
            .await?;
        self.schedule_readback(&r.id).await
    }
}

/// The canonical spec: webhooks are ours, every clock goes to the planner.
pub(crate) fn normalize_spec(planner: &dyn SchedulePlanner, raw: &Value) -> Result<Value> {
    if is_webhook(raw) {
        Ok(json!({"type": "webhook"}))
    } else {
        planner.normalize(raw)
    }
}

/// Next clock slot; a webhook has none.
pub(crate) fn next_slot(
    planner: &dyn SchedulePlanner,
    spec: &Value,
    last: Option<Millis>,
    now: Millis,
) -> Result<Option<Millis>> {
    if is_webhook(spec) {
        Ok(None)
    } else {
        planner.next_after(spec, last, now)
    }
}

fn opt_json(v: Option<&Value>) -> Result<Sql> {
    Ok(match v {
        Some(v) => s(serde_json::to_string(v)?),
        None => Sql::Null,
    })
}
