//! Requests an agent raises for the person, answered from any device
//! connected to this environment: a secret (`t3_request_secret`) and a
//! machine to link (`t3_environment_link`).
//!
//! A secret never enters the conversation or this table. Answered, it goes
//! either into the host's [`SecretVault`] under a one-use `secretRef` that a
//! tool spends (the agent never sees the value), or into an owner-only file
//! the agent's commands read, deleted after 24 hours. A secret reference
//! (`op://vault/item/field`) is read once, when the person answers.
//!
//! Rows are kept: the request, its status and the delivery (ref or file
//! path), never the value.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use ironclaw_host_api::ids::ThreadId;
use ironclaw_product_contracts::environment_access::PeerLinkAccess;
use ironclaw_product_contracts::peer::{
    AgentRequestAnswer, AgentRequestError, AgentRequestKind, AgentRequestList, AgentRequestService,
    AgentRequestStatus, AgentRequestView, LinkEnvironmentRequest, SecretDelivery, SecretField,
    SecretReferenceReader,
};
use libsql::Value as Sql;
use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::engine::{CallContext, Engine, Result, lock_poisoned};
use crate::error::OrchestratorError;
use crate::inbox::AwaitingKind;
use crate::model::*;
use crate::store::{Cols, Store, s};

pub(crate) const AGENT_REQUESTS_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS orch_agent_requests (
  id TEXT PRIMARY KEY,
  thread_id TEXT NOT NULL,
  kind TEXT NOT NULL,
  status TEXT NOT NULL,
  created_at INTEGER NOT NULL,
  expires_at INTEGER NOT NULL,
  answered_at INTEGER,
  result TEXT,
  file_path TEXT,
  file_removed_at INTEGER
);
CREATE INDEX IF NOT EXISTS orch_agent_requests_status ON orch_agent_requests(status, expires_at);
"#;

/// Default wait for an answer.
const DEFAULT_TIMEOUT_MS: i64 = 10 * 60_000;
const MAX_TIMEOUT_MS: i64 = 60 * 60_000;
/// How long a delivered secret file stays readable.
const SECRET_FILE_TTL_MS: i64 = 24 * 60 * 60_000;
/// Largest secret accepted.
const MAX_SECRET_BYTES: usize = 64 * 1024;
/// Most values one request asks for.
const MAX_FIELDS: usize = 8;
/// Longest field name (it names a file and a vault handle).
const MAX_FIELD_NAME: usize = 32;
/// Prefix of a one-use secret reference.
pub const SECRET_REF_PREFIX: &str = "secretref:";

/// Where answered secrets are kept until a tool spends them. Implemented by
/// the host over its encrypted operator secret store.
#[async_trait]
pub trait SecretVault: Send + Sync {
    async fn put(&self, handle: &str, value: SecretString) -> std::result::Result<(), String>;
    /// Read and delete: a `secretRef` is spent once.
    async fn take(&self, handle: &str) -> std::result::Result<Option<SecretString>, String>;
    /// Reads secret references (1Password) on this machine, when available.
    fn reference_reader(&self) -> Option<Arc<dyn SecretReferenceReader>>;
    /// Owner-only folder for `delivery: file` secrets.
    fn files_dir(&self) -> PathBuf;
}

#[derive(Debug, Clone, PartialEq)]
struct RequestRow {
    id: String,
    thread_id: ThreadId,
    kind: AgentRequestKind,
    status: AgentRequestStatus,
    created_at: Millis,
    expires_at: Millis,
    result: Option<Value>,
}

fn request_row(r: &libsql::Row) -> Result<RequestRow> {
    let mut c = Cols::new(r);
    let id = c.text()?;
    let thread_id = ThreadId::new(c.text()?)?;
    let kind: AgentRequestKind = serde_json::from_str(&c.text()?)?;
    let raw_status = c.text()?;
    let status = AgentRequestStatus::parse(&raw_status).ok_or_else(|| {
        OrchestratorError::Corrupt(format!("agent request status {raw_status:?}"))
    })?;
    let created_at = c.int()?;
    let expires_at = c.int()?;
    let result = c
        .otext()?
        .map(|raw| serde_json::from_str::<Value>(&raw))
        .transpose()?;
    Ok(RequestRow {
        id,
        thread_id,
        kind,
        status,
        created_at,
        expires_at,
        result,
    })
}

const REQUEST_COLS: &str = "id, thread_id, kind, status, created_at, expires_at, result";

impl Store {
    async fn insert_agent_request(&self, row: &RequestRow) -> Result<()> {
        self.exec(
            "INSERT INTO orch_agent_requests (id, thread_id, kind, status, created_at, expires_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            vec![
                s(&row.id),
                s(row.thread_id.as_str()),
                s(serde_json::to_string(&row.kind)?),
                s(row.status.as_str()),
                Sql::Integer(row.created_at),
                Sql::Integer(row.expires_at),
            ],
        )
        .await?;
        Ok(())
    }

    async fn agent_request(&self, id: &str) -> Result<Option<RequestRow>> {
        self.row(
            &format!("SELECT {REQUEST_COLS} FROM orch_agent_requests WHERE id = ?1"),
            vec![s(id)],
            request_row,
        )
        .await
    }

    async fn pending_agent_requests(&self) -> Result<Vec<RequestRow>> {
        self.rows(
            &format!(
                "SELECT {REQUEST_COLS} FROM orch_agent_requests WHERE status = 'pending' \
                 ORDER BY created_at LIMIT 200"
            ),
            vec![],
            request_row,
        )
        .await
    }

    /// Close a pending request; `false` when another writer closed it first.
    async fn close_agent_request(
        &self,
        id: &str,
        status: AgentRequestStatus,
        result: Option<&Value>,
        file_path: Option<&str>,
    ) -> Result<bool> {
        let n = self
            .exec(
                "UPDATE orch_agent_requests SET status = ?2, answered_at = ?3, result = ?4, \
                 file_path = ?5 WHERE id = ?1 AND status = 'pending'",
                vec![
                    s(id),
                    s(status.as_str()),
                    Sql::Integer(now_ms()),
                    match result {
                        Some(v) => s(serde_json::to_string(v)?),
                        None => Sql::Null,
                    },
                    file_path.map_or(Sql::Null, s),
                ],
            )
            .await?;
        Ok(n > 0)
    }

    async fn expired_agent_requests(&self, now: Millis) -> Result<Vec<String>> {
        self.rows(
            "SELECT id FROM orch_agent_requests WHERE status = 'pending' AND expires_at <= ?1",
            vec![Sql::Integer(now)],
            |r| Cols::new(r).text(),
        )
        .await
    }

    async fn stale_secret_files(&self, before: Millis) -> Result<Vec<(String, String)>> {
        self.rows(
            "SELECT id, file_path FROM orch_agent_requests WHERE file_path IS NOT NULL \
             AND file_removed_at IS NULL AND answered_at <= ?1",
            vec![Sql::Integer(before)],
            |r| {
                let mut c = Cols::new(r);
                Ok((c.text()?, c.text()?))
            },
        )
        .await
    }

    async fn mark_secret_file_removed(&self, id: &str) -> Result<()> {
        self.exec(
            "UPDATE orch_agent_requests SET file_removed_at = ?2 WHERE id = ?1",
            vec![s(id), Sql::Integer(now_ms())],
        )
        .await?;
        Ok(())
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct SecretArgs {
    label: String,
    reason: String,
    url: Option<String>,
    placeholder: Option<String>,
    delivery: Option<String>,
    /// Pasted into the chat already: stored without a card.
    value: Option<String>,
    timeout_ms: Option<i64>,
    /// Several values that belong together, one input each.
    fields: Vec<FieldArgs>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct FieldArgs {
    name: String,
    label: String,
    placeholder: Option<String>,
    secret: Option<bool>,
}

/// Validate `fields`: at most [`MAX_FIELDS`], each named `[a-z0-9_-]`
/// (starting with a letter or digit, unique) and labelled.
fn secret_fields(raw: Vec<FieldArgs>) -> Result<Vec<SecretField>> {
    if raw.len() > MAX_FIELDS {
        return Err(OrchestratorError::invalid(format!(
            "at most {MAX_FIELDS} fields per request"
        )));
    }
    let mut out: Vec<SecretField> = Vec::with_capacity(raw.len());
    for f in raw {
        let name = f.name.trim().to_string();
        let label = f.label.trim().to_string();
        let valid = !name.is_empty()
            && name.len() <= MAX_FIELD_NAME
            && name.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
            && name
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-');
        if !valid {
            return Err(OrchestratorError::invalid(format!(
                "field name {name:?} must be 1-{MAX_FIELD_NAME} of a-z, 0-9, '_' or '-'"
            )));
        }
        if label.is_empty() {
            return Err(OrchestratorError::invalid(format!(
                "field {name:?} needs a label"
            )));
        }
        if out.iter().any(|o| o.name == name) {
            return Err(OrchestratorError::invalid(format!(
                "field name {name:?} is used twice"
            )));
        }
        out.push(SecretField {
            name,
            label,
            placeholder: f.placeholder.filter(|p| !p.trim().is_empty()),
            secret: f.secret.unwrap_or(true),
        });
    }
    Ok(out)
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct LinkArgs {
    environment_id: Option<String>,
    url: Option<String>,
    hint: Option<String>,
    access: Option<String>,
    timeout_ms: Option<i64>,
}

fn vault_handle(request_id: &str) -> String {
    format!("agent_secret_{request_id}")
}

fn timeout_of(raw: Option<i64>) -> i64 {
    raw.unwrap_or(DEFAULT_TIMEOUT_MS)
        .clamp(1_000, MAX_TIMEOUT_MS)
}

fn view_of(row: RequestRow, title: Option<String>) -> AgentRequestView {
    AgentRequestView {
        request_id: row.id,
        thread_id: row.thread_id.as_str().to_string(),
        thread_title: title,
        status: row.status,
        created_at: row.created_at,
        expires_at: row.expires_at,
        kind: row.kind,
    }
}

impl Engine {
    /// Install where answered secrets go (first call wins).
    pub fn set_secret_vault(&self, vault: Arc<dyn SecretVault>) {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "first call wins: the host wires one vault per process"
        )]
        let _ = self.secret_vault.set(vault);
    }

    fn vault(&self) -> Result<&Arc<dyn SecretVault>> {
        self.secret_vault.get().ok_or_else(|| {
            OrchestratorError::request(
                "secrets_unavailable",
                "Secret requests are not available on this machine.",
            )
        })
    }

    /// Spend a one-use `secretRef` from `t3_request_secret`.
    pub async fn take_secret_ref(&self, secret_ref: &str) -> Result<SecretString> {
        let id = secret_ref
            .trim()
            .strip_prefix(SECRET_REF_PREFIX)
            .ok_or_else(|| {
                OrchestratorError::invalid("secretRef must come from t3_request_secret")
            })?;
        self.vault()?
            .take(&vault_handle(id))
            .await
            .map_err(|e| OrchestratorError::request("secrets_unavailable", e))?
            .ok_or_else(|| {
                OrchestratorError::request(
                    "secret_ref_spent",
                    "That secretRef was already used or never saved; ask for the secret again.",
                )
            })
    }

    /// `{secret_ref}` in a schedule signature becomes its `secret`.
    pub(crate) async fn resolve_signature_secret_ref(&self, signature: &mut Value) -> Result<()> {
        let Some(map) = signature.as_object_mut() else {
            return Ok(());
        };
        let Some(raw) = map.remove("secret_ref").or_else(|| map.remove("secretRef")) else {
            return Ok(());
        };
        let reference = raw
            .as_str()
            .ok_or_else(|| OrchestratorError::invalid("secret_ref must be a string"))?;
        let secret = self.take_secret_ref(reference).await?;
        map.insert("secret".into(), json!(secret.expose_secret()));
        Ok(())
    }

    fn waiter(&self, id: &str) -> Result<Arc<tokio::sync::Notify>> {
        let mut map = self.request_waiters.lock().map_err(lock_poisoned)?;
        Ok(Arc::clone(
            map.entry(id.to_string())
                .or_insert_with(|| Arc::new(tokio::sync::Notify::new())),
        ))
    }

    fn wake(&self, id: &str) {
        if let Ok(mut map) = self.request_waiters.lock()
            && let Some(notify) = map.remove(id)
        {
            notify.notify_waiters();
        }
    }

    /// Wait until the request closes or `until`; then answer the tool.
    async fn await_request(&self, id: &str, thread: &ThreadId, until: Millis) -> Result<Value> {
        loop {
            let notify = self.waiter(id)?;
            let notified = notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let row = self
                .store
                .agent_request(id)
                .await?
                .ok_or_else(|| OrchestratorError::Corrupt("agent request vanished".into()))?;
            if row.status != AgentRequestStatus::Pending {
                self.store.clear_awaiting(thread).await?;
                return Ok(self.request_result(&row));
            }
            let left = until - now_ms();
            if left <= 0 {
                self.store
                    .close_agent_request(id, AgentRequestStatus::TimedOut, None, None)
                    .await?;
                self.store.clear_awaiting(thread).await?;
                return Ok(json!({"status": "timed_out", "requestId": id,
                    "message": "Nobody answered in time. Ask again only if the work still needs it."}));
            }
            // Re-read at least every minute: an answer from another
            // process (or a missed wake) is still seen.
            let wait = Duration::from_millis(left.clamp(1, 60_000) as u64);
            if tokio::time::timeout(wait, notified).await.is_err() {
                continue;
            }
        }
    }

    fn request_result(&self, row: &RequestRow) -> Value {
        match row.status {
            AgentRequestStatus::Answered => {
                let mut out = row.result.clone().unwrap_or_else(|| json!({}));
                out["status"] = json!(match row.kind {
                    AgentRequestKind::Secret { .. } => "saved",
                    AgentRequestKind::EnvironmentLink { .. } => "linked",
                });
                out["requestId"] = json!(row.id);
                out
            }
            other => json!({"status": other.as_str(), "requestId": row.id}),
        }
    }

    /// `t3_request_secret`.
    pub(crate) async fn request_secret_tool(
        &self,
        ctx: &CallContext,
        input: &Value,
    ) -> Result<Value> {
        let a: SecretArgs = serde_json::from_value(input.clone())
            .map_err(|e| OrchestratorError::invalid(format!("invalid arguments: {e}")))?;
        let label = a.label.trim();
        let reason = a.reason.trim();
        if label.is_empty() || reason.is_empty() {
            return Err(OrchestratorError::invalid("label and reason are required"));
        }
        if let Some(url) = &a.url
            && !(url.starts_with("https://") || url.starts_with("http://"))
        {
            return Err(OrchestratorError::invalid("url must be an http(s) URL"));
        }
        let delivery = match a.delivery.as_deref() {
            None => SecretDelivery::SecretRef,
            Some(raw) => SecretDelivery::parse(raw)
                .ok_or_else(|| OrchestratorError::invalid("delivery must be secretRef or file"))?,
        };
        let fields = secret_fields(a.fields)?;
        if !fields.is_empty() && a.value.as_deref().is_some_and(|v| !v.is_empty()) {
            return Err(OrchestratorError::invalid(
                "value is for one pasted secret; a request with fields always shows a card",
            ));
        }
        self.vault()?;
        let now = now_ms();
        let row = RequestRow {
            id: format!("sec_{}", &uuid::Uuid::new_v4().simple().to_string()[..20]),
            thread_id: ctx.thread_id.clone(),
            kind: AgentRequestKind::Secret {
                label: label.to_string(),
                reason: reason.to_string(),
                url: a.url.clone(),
                placeholder: a.placeholder.clone(),
                delivery,
                fields,
            },
            status: AgentRequestStatus::Pending,
            created_at: now,
            expires_at: now + timeout_of(a.timeout_ms),
            result: None,
        };
        self.store.insert_agent_request(&row).await?;
        if let Some(value) = a.value.filter(|v| !v.is_empty()) {
            // Already in the chat: store it without a card.
            let view = self
                .answer(
                    &row.id,
                    AgentRequestAnswer::Secret {
                        value,
                        values: Default::default(),
                    },
                )
                .await
                .map_err(|e| OrchestratorError::invalid(e.to_string()))?;
            let row = self
                .store
                .agent_request(&view.request_id)
                .await?
                .ok_or_else(|| OrchestratorError::Corrupt("agent request vanished".into()))?;
            return Ok(self.request_result(&row));
        }
        self.store
            .set_awaiting(&ctx.thread_id, None, AwaitingKind::Question, now)
            .await?;
        self.await_request(&row.id, &ctx.thread_id, row.expires_at)
            .await
    }

    /// `t3_environment_link`.
    pub(crate) async fn environment_link_tool(
        &self,
        ctx: &CallContext,
        input: &Value,
    ) -> Result<Value> {
        let a: LinkArgs = serde_json::from_value(input.clone())
            .map_err(|e| OrchestratorError::invalid(format!("invalid arguments: {e}")))?;
        self.peers()?;
        let access = match a.access.as_deref() {
            None => None,
            Some(raw) => Some(PeerLinkAccess::parse(raw).ok_or_else(|| {
                OrchestratorError::invalid("access must be read_only, operate or full")
            })?),
        };
        if let Some(url) = &a.url
            && !(url.starts_with("https://") || url.starts_with("http://"))
        {
            return Err(OrchestratorError::invalid(
                "url must be an address the person gave: https, Tailscale, LAN or loopback",
            ));
        }
        let now = now_ms();
        let row = RequestRow {
            id: format!("lnk_{}", &uuid::Uuid::new_v4().simple().to_string()[..20]),
            thread_id: ctx.thread_id.clone(),
            kind: AgentRequestKind::EnvironmentLink {
                hint: a.hint.filter(|h| !h.trim().is_empty()),
                environment_id: a.environment_id.filter(|h| !h.trim().is_empty()),
                url: a.url,
                access,
            },
            status: AgentRequestStatus::Pending,
            created_at: now,
            expires_at: now + timeout_of(a.timeout_ms),
            result: None,
        };
        self.store.insert_agent_request(&row).await?;
        self.store
            .set_awaiting(&ctx.thread_id, None, AwaitingKind::Question, now)
            .await?;
        self.await_request(&row.id, &ctx.thread_id, row.expires_at)
            .await
    }

    async fn answer(
        &self,
        id: &str,
        answer: AgentRequestAnswer,
    ) -> std::result::Result<AgentRequestView, AgentRequestError> {
        let row = self
            .store
            .agent_request(id)
            .await
            .map_err(|_| AgentRequestError::Unavailable)?
            .ok_or(AgentRequestError::NotFound)?;
        if row.status != AgentRequestStatus::Pending {
            return Err(AgentRequestError::Closed);
        }
        let (status, result, file) = match (&row.kind, answer) {
            (_, AgentRequestAnswer::Decline) => (AgentRequestStatus::Declined, None, None),
            (
                AgentRequestKind::Secret {
                    delivery, fields, ..
                },
                AgentRequestAnswer::Secret { value, values },
            ) => {
                let (result, file) = if fields.is_empty() {
                    self.deliver_secret(&row.id, *delivery, value).await?
                } else {
                    self.deliver_fields(&row.id, *delivery, fields, values)
                        .await?
                };
                (AgentRequestStatus::Answered, Some(result), file)
            }
            (
                AgentRequestKind::EnvironmentLink { .. },
                AgentRequestAnswer::Link {
                    environment_id,
                    url,
                    pairing_code,
                    access,
                },
            ) => {
                let result = self
                    .answer_link(environment_id, url, pairing_code, access)
                    .await?;
                (AgentRequestStatus::Answered, Some(result), None)
            }
            _ => {
                return Err(AgentRequestError::Invalid(
                    "That answer does not fit this request.".into(),
                ));
            }
        };
        let closed = self
            .store
            .close_agent_request(&row.id, status, result.as_ref(), file.as_deref())
            .await
            .map_err(|_| AgentRequestError::Unavailable)?;
        if !closed {
            return Err(AgentRequestError::Closed);
        }
        self.wake(&row.id);
        let row = self
            .store
            .agent_request(id)
            .await
            .map_err(|_| AgentRequestError::Unavailable)?
            .ok_or(AgentRequestError::NotFound)?;
        Ok(view_of(row, None))
    }

    /// One value per field: `secretRefs` or `files`, keyed by field name.
    /// Every value is read (and checked) before any is stored, so a bad one
    /// leaves the request open with nothing written.
    async fn deliver_fields(
        &self,
        id: &str,
        delivery: SecretDelivery,
        fields: &[SecretField],
        mut values: std::collections::BTreeMap<String, String>,
    ) -> std::result::Result<(Value, Option<String>), AgentRequestError> {
        if let Some(extra) = values
            .keys()
            .find(|k| !fields.iter().any(|f| &f.name == *k))
        {
            return Err(AgentRequestError::Invalid(format!(
                "This request has no field {extra:?}."
            )));
        }
        let mut secrets = Vec::with_capacity(fields.len());
        for field in fields {
            let value = values.remove(&field.name).unwrap_or_default();
            if value.trim().is_empty() {
                return Err(AgentRequestError::Invalid(format!(
                    "Fill in {}.",
                    field.label
                )));
            }
            secrets.push((field.name.as_str(), self.read_secret(value).await?));
        }
        let vault = self.vault().map_err(|_| AgentRequestError::Unavailable)?;
        match delivery {
            SecretDelivery::SecretRef => {
                let mut refs = serde_json::Map::new();
                for (name, secret) in secrets {
                    let key = format!("{id}.{name}");
                    vault
                        .put(&vault_handle(&key), secret)
                        .await
                        .map_err(|_| AgentRequestError::Unavailable)?;
                    refs.insert(name.into(), json!(format!("{SECRET_REF_PREFIX}{key}")));
                }
                Ok((json!({"secretRefs": refs}), None))
            }
            SecretDelivery::File => {
                // One owner-only folder per request; the day-old sweep
                // removes it whole.
                let dir = vault.files_dir().join(id);
                // A retry after a failed write starts clean: the request is
                // still open, so nothing reads the folder yet.
                match tokio::fs::remove_dir_all(&dir).await {
                    Ok(()) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => {
                        tracing::debug!(%error, "stale secret folder not removed");
                        return Err(AgentRequestError::Unavailable);
                    }
                }
                let mut files = serde_json::Map::new();
                for (name, secret) in secrets {
                    let path = write_owner_only(&dir, name, secret.expose_secret().as_bytes())
                        .await
                        .map_err(|error| {
                            tracing::debug!(%error, "secret file write failed");
                            AgentRequestError::Unavailable
                        })?;
                    files.insert(name.into(), json!(path.display().to_string()));
                }
                Ok((json!({"files": files}), Some(dir.display().to_string())))
            }
        }
    }

    /// The typed value, or the one a secret reference names; checked for
    /// size.
    async fn read_secret(
        &self,
        value: String,
    ) -> std::result::Result<SecretString, AgentRequestError> {
        let vault = self.vault().map_err(|_| AgentRequestError::Unavailable)?;
        let trimmed = value.trim();
        let secret = match vault.reference_reader() {
            Some(reader) if reader.is_reference(trimmed) => reader
                .read(trimmed)
                .await
                .map_err(AgentRequestError::Invalid)?,
            _ => SecretString::from(value),
        };
        if secret.expose_secret().is_empty() {
            return Err(AgentRequestError::Invalid("The secret is empty.".into()));
        }
        if secret.expose_secret().len() > MAX_SECRET_BYTES {
            return Err(AgentRequestError::Invalid(
                "The secret is too large.".into(),
            ));
        }
        Ok(secret)
    }

    async fn deliver_secret(
        &self,
        id: &str,
        delivery: SecretDelivery,
        value: String,
    ) -> std::result::Result<(Value, Option<String>), AgentRequestError> {
        let vault = self.vault().map_err(|_| AgentRequestError::Unavailable)?;
        let secret = self.read_secret(value).await?;
        match delivery {
            SecretDelivery::SecretRef => {
                vault
                    .put(&vault_handle(id), secret)
                    .await
                    .map_err(|_| AgentRequestError::Unavailable)?;
                Ok((
                    json!({"secretRef": format!("{SECRET_REF_PREFIX}{id}")}),
                    None,
                ))
            }
            SecretDelivery::File => {
                let dir = vault.files_dir();
                let path = write_owner_only(&dir, id, secret.expose_secret().as_bytes())
                    .await
                    .map_err(|error| {
                        tracing::debug!(%error, "secret file write failed");
                        AgentRequestError::Unavailable
                    })?;
                let shown = path.display().to_string();
                Ok((json!({"file": shown}), Some(shown)))
            }
        }
    }

    async fn answer_link(
        &self,
        environment_id: Option<String>,
        url: Option<String>,
        pairing_code: Option<String>,
        access: PeerLinkAccess,
    ) -> std::result::Result<Value, AgentRequestError> {
        let peers = self.peers().map_err(|_| AgentRequestError::Unavailable)?;
        let link = match (environment_id, url, pairing_code) {
            (_, Some(url), Some(code)) => peers
                .link(LinkEnvironmentRequest {
                    url,
                    pairing_code: code,
                    access,
                })
                .await
                .map_err(|e| AgentRequestError::Invalid(e.to_string()))?,
            (Some(id), _, _) => peers
                .links()
                .await
                .map_err(|_| AgentRequestError::Unavailable)?
                .into_iter()
                .find(|l| l.environment_id == id)
                .ok_or_else(|| {
                    AgentRequestError::Invalid(
                        "That machine is not linked yet: paste a pairing code from it.".into(),
                    )
                })?,
            _ => {
                return Err(AgentRequestError::Invalid(
                    "Pick a linked machine, or give its address and a pairing code from it.".into(),
                ));
            }
        };
        Ok(json!({
            "environmentId": link.environment_id, "label": link.label,
            "access": link.access.as_str(),
        }))
    }

    /// Tick step: time out unanswered requests; remove day-old secret files.
    pub(crate) async fn expire_agent_requests(&self) -> Result<()> {
        let now = now_ms();
        for id in self.store.expired_agent_requests(now).await? {
            // One request that cannot be closed never keeps the rest open.
            match self
                .store
                .close_agent_request(&id, AgentRequestStatus::TimedOut, None, None)
                .await
            {
                Ok(true) => self.wake(&id),
                Ok(false) => {}
                Err(error) => {
                    tracing::debug!(%error, "expired request not closed; retrying next tick");
                }
            }
        }
        for (id, path) in self
            .store
            .stale_secret_files(now - SECRET_FILE_TTL_MS)
            .await?
        {
            // A several-field request delivered a folder of files.
            let removed = if tokio::fs::metadata(&path).await.is_ok_and(|m| m.is_dir()) {
                tokio::fs::remove_dir_all(&path).await
            } else {
                tokio::fs::remove_file(&path).await
            };
            match removed {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    tracing::debug!(%error, "secret file removal failed; retrying next tick");
                    continue;
                }
            }
            if let Err(error) = self.store.mark_secret_file_removed(&id).await {
                tracing::debug!(%error, "secret file removal not recorded; retrying next tick");
            }
        }
        Ok(())
    }
}

/// Write `bytes` to `<dir>/<id>` readable only by this user.
async fn write_owner_only(
    dir: &std::path::Path,
    id: &str,
    bytes: &[u8],
) -> std::io::Result<PathBuf> {
    let dir = dir.to_path_buf();
    let id = id.to_string();
    let bytes = bytes.to_vec();
    tokio::task::spawn_blocking(move || {
        use std::io::Write as _;
        std::fs::create_dir_all(&dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
        }
        let path = dir.join(&id);
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let mut file = options.open(&path)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        Ok(path)
    })
    .await
    .map_err(std::io::Error::other)?
}

#[async_trait]
impl AgentRequestService for Engine {
    async fn pending_requests(&self) -> std::result::Result<AgentRequestList, AgentRequestError> {
        let rows = self
            .store
            .pending_agent_requests()
            .await
            .map_err(|_| AgentRequestError::Unavailable)?;
        let mut requests = Vec::new();
        for row in rows {
            let title = self
                .store
                .thread(&row.thread_id)
                .await
                .ok()
                .flatten()
                .and_then(|t| t.title);
            requests.push(view_of(row, title));
        }
        Ok(AgentRequestList { requests })
    }

    async fn answer_request(
        &self,
        request_id: &str,
        answer: AgentRequestAnswer,
    ) -> std::result::Result<AgentRequestView, AgentRequestError> {
        self.answer(request_id, answer).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn secret_files_are_owner_only_and_never_overwritten() {
        let dir = std::env::temp_dir().join(format!("zlo-secret-test-{}", uuid::Uuid::new_v4()));
        let path = write_owner_only(&dir, "sec_1", b"hunter2").await.unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"hunter2");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        assert!(write_owner_only(&dir, "sec_1", b"other").await.is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// An in-memory vault over a temp folder.
    struct MemVault {
        values: std::sync::Mutex<std::collections::HashMap<String, String>>,
        dir: PathBuf,
    }

    #[async_trait]
    impl SecretVault for MemVault {
        async fn put(&self, handle: &str, value: SecretString) -> std::result::Result<(), String> {
            self.values
                .lock()
                .unwrap()
                .insert(handle.into(), value.expose_secret().to_string());
            Ok(())
        }
        async fn take(&self, handle: &str) -> std::result::Result<Option<SecretString>, String> {
            Ok(self
                .values
                .lock()
                .unwrap()
                .remove(handle)
                .map(SecretString::from))
        }
        fn reference_reader(&self) -> Option<Arc<dyn SecretReferenceReader>> {
            None
        }
        fn files_dir(&self) -> PathBuf {
            self.dir.clone()
        }
    }

    async fn with_vault() -> (crate::tests::Harness, tempfile::TempDir) {
        let h = crate::tests::harness().await;
        let files = tempfile::tempdir().unwrap();
        h.engine.set_secret_vault(Arc::new(MemVault {
            values: Default::default(),
            dir: files.path().to_path_buf(),
        }));
        (h, files)
    }

    /// Raise a request with `input`, answer the card with `answer` the way
    /// a client does, and return what the agent's tool call got back.
    async fn ask_and_answer(
        engine: &Arc<Engine>,
        input: Value,
        answer: AgentRequestAnswer,
    ) -> (
        AgentRequestView,
        std::result::Result<AgentRequestView, AgentRequestError>,
        Value,
    ) {
        let asking = {
            let engine = Arc::clone(engine);
            tokio::spawn(async move {
                engine
                    .request_secret_tool(&crate::tests::ctx("t1"), &input)
                    .await
                    .unwrap()
            })
        };
        let card = loop {
            let list = engine.pending_requests().await.unwrap();
            if let Some(r) = list.requests.into_iter().next() {
                break r;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        };
        let answered = engine.answer_request(&card.request_id, answer).await;
        if answered.is_err() {
            engine
                .answer_request(&card.request_id, AgentRequestAnswer::Decline)
                .await
                .unwrap();
        }
        (card, answered, asking.await.unwrap())
    }

    fn values(pairs: &[(&str, &str)]) -> AgentRequestAnswer {
        AgentRequestAnswer::Secret {
            value: String::new(),
            values: pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        }
    }

    #[tokio::test]
    async fn several_fields_arrive_as_one_file_each() {
        let (h, _files) = with_vault().await;
        let input = json!({
            "label": "Colab sign-in", "reason": "provision GPUs", "delivery": "file",
            "fields": [
                {"name": "email", "label": "Email", "secret": false},
                {"name": "password", "label": "Password"}
            ]
        });
        let (card, answered, got) = ask_and_answer(
            &h.engine,
            input,
            values(&[("email", "me@example.com"), ("password", "hunter2")]),
        )
        .await;
        answered.unwrap();
        let AgentRequestKind::Secret { fields, .. } = &card.kind else {
            panic!("not a secret card: {card:?}");
        };
        assert_eq!(
            fields
                .iter()
                .map(|f| (f.name.as_str(), f.secret))
                .collect::<Vec<_>>(),
            [("email", false), ("password", true)]
        );
        assert_eq!(got["status"], "saved");
        let read =
            |name: &str| std::fs::read_to_string(got["files"][name].as_str().unwrap()).unwrap();
        assert_eq!(read("email"), "me@example.com");
        assert_eq!(read("password"), "hunter2");
        assert!(!got.to_string().contains("hunter2"), "{got}");
    }

    #[tokio::test]
    async fn several_fields_arrive_as_one_secret_ref_each() {
        let (h, _files) = with_vault().await;
        let input = json!({
            "label": "Login", "reason": "r",
            "fields": [{"name": "user", "label": "User"}, {"name": "token", "label": "Token"}]
        });
        let (_, answered, got) =
            ask_and_answer(&h.engine, input, values(&[("user", "u"), ("token", "t0k")])).await;
        answered.unwrap();
        let token = got["secretRefs"]["token"].as_str().unwrap().to_string();
        assert_eq!(
            h.engine
                .take_secret_ref(&token)
                .await
                .unwrap()
                .expose_secret(),
            "t0k"
        );
        // One use only.
        assert!(h.engine.take_secret_ref(&token).await.is_err());
        let user = got["secretRefs"]["user"].as_str().unwrap();
        assert_eq!(
            h.engine
                .take_secret_ref(user)
                .await
                .unwrap()
                .expose_secret(),
            "u"
        );
    }

    #[tokio::test]
    async fn a_missing_or_unknown_field_keeps_the_request_open() {
        let (h, _files) = with_vault().await;
        let input = json!({
            "label": "Login", "reason": "r",
            "fields": [{"name": "user", "label": "User"}, {"name": "token", "label": "Token"}]
        });
        let (_, answered, got) =
            ask_and_answer(&h.engine, input.clone(), values(&[("user", "u")])).await;
        assert!(matches!(answered, Err(AgentRequestError::Invalid(m)) if m.contains("Token")));
        assert_eq!(got["status"], "declined");
        let (_, answered, _) = ask_and_answer(
            &h.engine,
            input,
            values(&[("user", "u"), ("token", "t"), ("other", "x")]),
        )
        .await;
        assert!(matches!(answered, Err(AgentRequestError::Invalid(m)) if m.contains("other")));
    }

    #[test]
    fn fields_are_validated() {
        let field = |name: &str, label: &str| FieldArgs {
            name: name.into(),
            label: label.into(),
            ..Default::default()
        };
        assert!(secret_fields(vec![field("ok_1", "Ok")]).is_ok());
        for bad in [
            vec![field("Bad", "x")],
            vec![field("../x", "x")],
            vec![field("_x", "x")],
            vec![field("a", "")],
            vec![field("a", "A"), field("a", "B")],
            (0..9).map(|i| field(&format!("f{i}"), "F")).collect(),
        ] {
            assert!(secret_fields(bad).is_err());
        }
    }

    #[tokio::test]
    async fn the_day_old_sweep_removes_a_folder_of_fields() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("sec_x");
        write_owner_only(&folder, "a", b"1").await.unwrap();
        write_owner_only(&folder, "b", b"2").await.unwrap();
        let (h, _files) = with_vault().await;
        h.engine
            .store
            .exec(
                "INSERT INTO orch_agent_requests (id, thread_id, kind, status, created_at, \
                 expires_at, answered_at, file_path) VALUES ('sec_x', 't1', '{}', 'answered', 0, 0, 0, ?1)",
                vec![s(folder.display().to_string())],
            )
            .await
            .unwrap();
        h.engine.expire_agent_requests().await.unwrap();
        assert!(!folder.exists());
    }

    #[test]
    fn timeouts_are_bounded() {
        assert_eq!(timeout_of(None), DEFAULT_TIMEOUT_MS);
        assert_eq!(timeout_of(Some(5)), 1_000);
        assert_eq!(timeout_of(Some(i64::MAX)), MAX_TIMEOUT_MS);
    }
}
