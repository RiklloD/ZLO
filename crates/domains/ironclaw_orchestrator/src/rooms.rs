//! Rooms: lightweight containers that group independent draft threads
//! (each with its own model, context, and optional worktree) alongside one
//! lazily-created Main Bot (lead thread) that orchestrates them.
//!
//! - Threads created inside a Room automatically join `orch_room_threads`.
//! - The Main Bot (`orch_rooms.lead_thread_id`) stays dormant (`NULL`) until
//!   the user starts it, then sees every non-excluded draft in the Room via
//!   `t3_thread(action="list" | "read" | "send")`.
//! - When the Main Bot messages a draft, `orch_room_dispatches` tracks the
//!   pending reply so that draft's completed turn wakes the Main Bot
//!   automatically. Turns driven by the user by hand do not wake the Main Bot.
//! - Detaching a draft or archiving a Room never deletes threads or LLM data.

use ironclaw_host_api::ids::{TenantId, ThreadId, UserId};
use libsql::Value;
use serde::Serialize;
use serde_json::json;

use crate::engine::{CallContext, Engine, Result};
use crate::error::OrchestratorError;
use crate::model::{Millis, RoomId, ThreadRecord, ThreadScope, TurnState, now_ms};
use crate::runtime::{TurnEndStatus, TurnOrigin, TurnOutcome};
use crate::store::{Cols, Store, opt, s};
use crate::wake_backoff::WakePath;
use crate::wakes::Ack;

/// Prompt injected into a Room's Main Bot thread (and nowhere else).
pub const ROOM_LEAD_PROMPT: &str = include_str!("../prompts/room_lead.md");

const MAX_ROOM_TITLE_CHARS: usize = 120;
const LIST_PREVIEW_CHARS: usize = 400;
const DEFAULT_READ_LIMIT: usize = 20;
const MAX_READ_LIMIT: usize = 100;
const DEFAULT_READ_MAX_CHARS: usize = 4000;
const MAX_READ_MAX_CHARS: usize = 20_000;
const REPLY_SUMMARY_CHARS: usize = 1500;

pub(crate) const ROOMS_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS orch_rooms (
  room_id TEXT PRIMARY KEY,
  tenant_id TEXT NOT NULL,
  user_id TEXT NOT NULL,
  title TEXT NOT NULL,
  lead_thread_id TEXT,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL,
  archived_at INTEGER
);
CREATE INDEX IF NOT EXISTS orch_rooms_owner
  ON orch_rooms(tenant_id, user_id, archived_at);
CREATE UNIQUE INDEX IF NOT EXISTS orch_rooms_lead
  ON orch_rooms(lead_thread_id) WHERE lead_thread_id IS NOT NULL;

CREATE TABLE IF NOT EXISTS orch_room_threads (
  room_id TEXT NOT NULL,
  thread_id TEXT PRIMARY KEY,
  position INTEGER NOT NULL DEFAULT 0,
  bot_excluded INTEGER NOT NULL DEFAULT 0,
  added_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS orch_room_threads_room
  ON orch_room_threads(room_id, position, added_at);

CREATE TABLE IF NOT EXISTS orch_room_dispatches (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  room_id TEXT NOT NULL,
  lead_thread_id TEXT NOT NULL,
  draft_thread_id TEXT NOT NULL,
  status TEXT NOT NULL DEFAULT 'pending',
  sent_at INTEGER NOT NULL,
  settled_at INTEGER,
  reply_summary TEXT
);
CREATE INDEX IF NOT EXISTS orch_room_dispatches_draft
  ON orch_room_dispatches(draft_thread_id, status);
CREATE INDEX IF NOT EXISTS orch_room_dispatches_lead
  ON orch_room_dispatches(lead_thread_id, status);
"#;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RoomRecord {
    pub room_id: RoomId,
    pub tenant_id: TenantId,
    pub user_id: UserId,
    pub title: String,
    pub lead_thread_id: Option<ThreadId>,
    pub created_at: Millis,
    pub updated_at: Millis,
    pub archived_at: Option<Millis>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RoomThreadRecord {
    pub room_id: RoomId,
    pub thread_id: ThreadId,
    pub position: i64,
    pub bot_excluded: bool,
    pub added_at: Millis,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RoomDispatchRecord {
    pub id: i64,
    pub room_id: RoomId,
    pub lead_thread_id: ThreadId,
    pub draft_thread_id: ThreadId,
    pub status: String,
    pub sent_at: Millis,
    pub settled_at: Option<Millis>,
    pub reply_summary: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RoomDraftView {
    pub thread_id: ThreadId,
    pub title: Option<String>,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub turn_state: TurnState,
    pub last_error: Option<String>,
    pub bot_excluded: bool,
    pub position: i64,
    pub added_at: Millis,
    pub updated_at: Millis,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RoomDispatchView {
    pub id: i64,
    pub draft_thread_id: ThreadId,
    pub status: String,
    pub sent_at: Millis,
    pub settled_at: Option<Millis>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RoomDetailView {
    pub room_id: RoomId,
    pub title: String,
    pub lead_thread_id: Option<ThreadId>,
    pub lead_state: String,
    pub lead_provider: Option<String>,
    pub lead_model: Option<String>,
    pub draft_count: usize,
    pub running_count: usize,
    pub created_at: Millis,
    pub updated_at: Millis,
    pub archived_at: Option<Millis>,
    pub drafts: Vec<RoomDraftView>,
    pub dispatches: Vec<RoomDispatchView>,
}

fn sanitize_title(raw: Option<&str>) -> Result<String> {
    let trimmed = raw.map(str::trim).unwrap_or("");
    if trimmed.is_empty() {
        return Ok("New room".to_string());
    }
    if trimmed.chars().count() > MAX_ROOM_TITLE_CHARS {
        return Err(OrchestratorError::invalid(format!(
            "room title exceeds {MAX_ROOM_TITLE_CHARS} characters"
        )));
    }
    Ok(trimmed.to_string())
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    if trimmed.chars().nth(max_chars).is_some() {
        let prefix: String = trimmed.chars().take(max_chars).collect();
        format!("{prefix}…")
    } else {
        trimmed.to_string()
    }
}

fn read_room(row: &libsql::Row) -> Result<RoomRecord> {
    let mut c = Cols::new(row);
    Ok(RoomRecord {
        room_id: RoomId::new(c.text()?)?,
        tenant_id: TenantId::new(c.text()?)?,
        user_id: UserId::new(c.text()?)?,
        title: c.text()?,
        lead_thread_id: c.othread()?,
        created_at: c.int()?,
        updated_at: c.int()?,
        archived_at: c.oint()?,
    })
}

fn read_room_thread(row: &libsql::Row) -> Result<RoomThreadRecord> {
    let mut c = Cols::new(row);
    Ok(RoomThreadRecord {
        room_id: RoomId::new(c.text()?)?,
        thread_id: c.thread()?,
        position: c.int()?,
        bot_excluded: c.int()? != 0,
        added_at: c.int()?,
    })
}

fn read_room_dispatch(row: &libsql::Row) -> Result<RoomDispatchRecord> {
    let mut c = Cols::new(row);
    Ok(RoomDispatchRecord {
        id: c.int()?,
        room_id: RoomId::new(c.text()?)?,
        lead_thread_id: c.thread()?,
        draft_thread_id: c.thread()?,
        status: c.text()?,
        sent_at: c.int()?,
        settled_at: c.oint()?,
        reply_summary: c.otext()?,
    })
}

const ROOM_COLS: &str =
    "room_id, tenant_id, user_id, title, lead_thread_id, created_at, updated_at, archived_at";
const ROOM_THREAD_COLS: &str = "room_id, thread_id, position, bot_excluded, added_at";
const ROOM_DISPATCH_COLS: &str =
    "id, room_id, lead_thread_id, draft_thread_id, status, sent_at, settled_at, reply_summary";

impl Store {
    pub async fn create_room(&self, scope: &ThreadScope, title: &str) -> Result<RoomRecord> {
        let now = now_ms();
        let record = RoomRecord {
            room_id: RoomId::generate(),
            tenant_id: scope.tenant_id.clone(),
            user_id: scope.user_id.clone(),
            title: title.to_string(),
            lead_thread_id: None,
            created_at: now,
            updated_at: now,
            archived_at: None,
        };
        self.exec(
            "INSERT INTO orch_rooms \
             (room_id, tenant_id, user_id, title, lead_thread_id, created_at, updated_at, archived_at) \
             VALUES (?1, ?2, ?3, ?4, NULL, ?5, ?6, NULL)",
            vec![
                s(record.room_id.as_str()),
                s(record.tenant_id.as_str()),
                s(record.user_id.as_str()),
                s(&record.title),
                record.created_at.into(),
                record.updated_at.into(),
            ],
        )
        .await?;
        Ok(record)
    }

    pub async fn room(&self, room_id: &RoomId) -> Result<Option<RoomRecord>> {
        self.row(
            &format!("SELECT {ROOM_COLS} FROM orch_rooms WHERE room_id = ?1"),
            vec![s(room_id.as_str())],
            read_room,
        )
        .await
    }

    pub async fn room_by_lead_thread(&self, lead_thread_id: &ThreadId) -> Result<Option<RoomRecord>> {
        self.row(
            &format!(
                "SELECT {ROOM_COLS} FROM orch_rooms \
                 WHERE lead_thread_id = ?1 AND archived_at IS NULL"
            ),
            vec![s(lead_thread_id.as_str())],
            read_room,
        )
        .await
    }

    pub async fn room_for_thread(&self, thread_id: &ThreadId) -> Result<Option<RoomThreadRecord>> {
        self.row(
            &format!("SELECT {ROOM_THREAD_COLS} FROM orch_room_threads WHERE thread_id = ?1"),
            vec![s(thread_id.as_str())],
            read_room_thread,
        )
        .await
    }

    pub async fn rooms_for_owner(
        &self,
        tenant_id: &TenantId,
        user_id: &UserId,
        include_archived: bool,
    ) -> Result<Vec<RoomRecord>> {
        let sql = if include_archived {
            format!(
                "SELECT {ROOM_COLS} FROM orch_rooms \
                 WHERE tenant_id = ?1 AND user_id = ?2 \
                 ORDER BY updated_at DESC, created_at DESC"
            )
        } else {
            format!(
                "SELECT {ROOM_COLS} FROM orch_rooms \
                 WHERE tenant_id = ?1 AND user_id = ?2 AND archived_at IS NULL \
                 ORDER BY updated_at DESC, created_at DESC"
            )
        };
        self.rows(&sql, vec![s(tenant_id.as_str()), s(user_id.as_str())], read_room)
            .await
    }

    pub async fn update_room(
        &self,
        room_id: &RoomId,
        title: Option<&str>,
        archive: Option<bool>,
    ) -> Result<()> {
        let now = now_ms();
        if let Some(title) = title {
            self.exec(
                "UPDATE orch_rooms SET title = ?1, updated_at = ?2 WHERE room_id = ?3",
                vec![s(title), now.into(), s(room_id.as_str())],
            )
            .await?;
        }
        if let Some(archive) = archive {
            let archived_at: Value = if archive { now.into() } else { Value::Null };
            self.exec(
                "UPDATE orch_rooms SET archived_at = ?1, updated_at = ?2 WHERE room_id = ?3",
                vec![archived_at, now.into(), s(room_id.as_str())],
            )
            .await?;
        }
        Ok(())
    }

    pub async fn set_room_lead_thread(
        &self,
        room_id: &RoomId,
        lead_thread_id: &ThreadId,
    ) -> Result<()> {
        let now = now_ms();
        self.exec(
            "UPDATE orch_rooms SET lead_thread_id = ?1, updated_at = ?2 WHERE room_id = ?3",
            vec![s(lead_thread_id.as_str()), now.into(), s(room_id.as_str())],
        )
        .await?;
        Ok(())
    }

    pub async fn set_thread_title(&self, thread_id: &ThreadId, title: &str) -> Result<()> {
        self.exec(
            "UPDATE orch_threads SET title = ?1, updated_at = ?2 WHERE thread_id = ?3",
            vec![s(title), now_ms().into(), s(thread_id.as_str())],
        )
        .await?;
        Ok(())
    }

    pub async fn room_add_thread(
        &self,
        room_id: &RoomId,
        thread_id: &ThreadId,
    ) -> Result<RoomThreadRecord> {
        let now = now_ms();
        let next_pos = self
            .row(
                "SELECT COALESCE(MAX(position), -1) + 1 FROM orch_room_threads WHERE room_id = ?1",
                vec![s(room_id.as_str())],
                |r| Cols::new(r).int(),
            )
            .await?
            .unwrap_or(0);
        self.exec(
            "INSERT INTO orch_room_threads (room_id, thread_id, position, bot_excluded, added_at) \
             VALUES (?1, ?2, ?3, 0, ?4) \
             ON CONFLICT(thread_id) DO UPDATE SET \
               room_id = excluded.room_id, \
               position = CASE WHEN orch_room_threads.room_id = excluded.room_id \
                               THEN orch_room_threads.position ELSE excluded.position END, \
               added_at = CASE WHEN orch_room_threads.room_id = excluded.room_id \
                               THEN orch_room_threads.added_at ELSE excluded.added_at END",
            vec![
                s(room_id.as_str()),
                s(thread_id.as_str()),
                next_pos.into(),
                now.into(),
            ],
        )
        .await?;
        self.exec(
            "UPDATE orch_rooms SET updated_at = ?1 WHERE room_id = ?2",
            vec![now.into(), s(room_id.as_str())],
        )
        .await?;
        self.room_for_thread(thread_id)
            .await?
            .ok_or_else(|| OrchestratorError::Store("inserted room thread missing".into()))
    }

    pub async fn room_update_thread(
        &self,
        room_id: &RoomId,
        thread_id: &ThreadId,
        bot_excluded: Option<bool>,
        position: Option<i64>,
    ) -> Result<bool> {
        let mut changed = 0u64;
        if let Some(excluded) = bot_excluded {
            changed += self
                .exec(
                    "UPDATE orch_room_threads SET bot_excluded = ?1 \
                     WHERE room_id = ?2 AND thread_id = ?3",
                    vec![
                        i64::from(excluded).into(),
                        s(room_id.as_str()),
                        s(thread_id.as_str()),
                    ],
                )
                .await?;
        }
        if let Some(pos) = position {
            changed += self
                .exec(
                    "UPDATE orch_room_threads SET position = ?1 \
                     WHERE room_id = ?2 AND thread_id = ?3",
                    vec![pos.into(), s(room_id.as_str()), s(thread_id.as_str())],
                )
                .await?;
        }
        if changed > 0 {
            self.exec(
                "UPDATE orch_rooms SET updated_at = ?1 WHERE room_id = ?2",
                vec![now_ms().into(), s(room_id.as_str())],
            )
            .await?;
        }
        Ok(changed > 0)
    }

    pub async fn room_detach_thread(
        &self,
        room_id: &RoomId,
        thread_id: &ThreadId,
    ) -> Result<bool> {
        let removed = self
            .exec(
                "DELETE FROM orch_room_threads WHERE room_id = ?1 AND thread_id = ?2",
                vec![s(room_id.as_str()), s(thread_id.as_str())],
            )
            .await?;
        if removed > 0 {
            self.exec(
                "UPDATE orch_rooms SET updated_at = ?1 WHERE room_id = ?2",
                vec![now_ms().into(), s(room_id.as_str())],
            )
            .await?;
        }
        Ok(removed > 0)
    }

    pub async fn room_threads(&self, room_id: &RoomId) -> Result<Vec<RoomThreadRecord>> {
        self.rows(
            &format!(
                "SELECT {ROOM_THREAD_COLS} FROM orch_room_threads \
                 WHERE room_id = ?1 ORDER BY position ASC, added_at ASC"
            ),
            vec![s(room_id.as_str())],
            read_room_thread,
        )
        .await
    }

    pub async fn insert_room_dispatch(
        &self,
        room_id: &RoomId,
        lead_thread_id: &ThreadId,
        draft_thread_id: &ThreadId,
    ) -> Result<()> {
        let now = now_ms();
        self.exec(
            "INSERT INTO orch_room_dispatches \
             (room_id, lead_thread_id, draft_thread_id, status, sent_at) \
             VALUES (?1, ?2, ?3, 'pending', ?4)",
            vec![
                s(room_id.as_str()),
                s(lead_thread_id.as_str()),
                s(draft_thread_id.as_str()),
                now.into(),
            ],
        )
        .await?;
        Ok(())
    }

    pub async fn settle_pending_room_dispatches(
        &self,
        draft_thread_id: &ThreadId,
        summary: &str,
        settled_at: Millis,
    ) -> Result<u64> {
        self.exec(
            "UPDATE orch_room_dispatches \
             SET status = 'ready', settled_at = ?1, reply_summary = ?2 \
             WHERE draft_thread_id = ?3 AND status = 'pending'",
            vec![
                settled_at.into(),
                opt(Some(summary.to_string())),
                s(draft_thread_id.as_str()),
            ],
        )
        .await
    }

    pub async fn ready_room_dispatches(&self) -> Result<Vec<RoomDispatchRecord>> {
        self.rows(
            &format!(
                "SELECT {ROOM_DISPATCH_COLS} FROM orch_room_dispatches \
                 WHERE status = 'ready' ORDER BY settled_at ASC, id ASC"
            ),
            vec![],
            read_room_dispatch,
        )
        .await
    }

    pub async fn mark_room_dispatches_delivered(&self, ids: &[i64]) -> Result<()> {
        for &id in ids {
            self.exec(
                "UPDATE orch_room_dispatches SET status = 'delivered' \
                 WHERE id = ?1 AND status = 'ready'",
                vec![id.into()],
            )
            .await?;
        }
        Ok(())
    }

    pub async fn room_dispatches(
        &self,
        room_id: &RoomId,
        limit: i64,
    ) -> Result<Vec<RoomDispatchRecord>> {
        self.rows(
            &format!(
                "SELECT {ROOM_DISPATCH_COLS} FROM orch_room_dispatches \
                 WHERE room_id = ?1 ORDER BY sent_at DESC, id DESC LIMIT ?2"
            ),
            vec![s(room_id.as_str()), limit.into()],
            read_room_dispatch,
        )
        .await
    }
}

impl Engine {
    /// Look up a Room owned by `scope`, returning 404 when missing or owned by someone else.
    pub async fn owned_room(&self, room_id: &RoomId, scope: &ThreadScope) -> Result<RoomRecord> {
        match self.store.room(room_id).await? {
            Some(r) if r.tenant_id == scope.tenant_id && r.user_id == scope.user_id => Ok(r),
            _ => Err(OrchestratorError::not_found(
                "room_not_found",
                format!("No room {room_id} for this user."),
            )),
        }
    }

    /// Return the active Room whose Main Bot is `thread_id`, if any.
    pub async fn room_by_lead_thread(&self, thread_id: &ThreadId) -> Result<Option<RoomRecord>> {
        self.store.room_by_lead_thread(thread_id).await
    }

    /// Create a new Room owned by `scope`.
    pub async fn room_create(
        &self,
        scope: &ThreadScope,
        title: Option<&str>,
    ) -> Result<RoomDetailView> {
        let title = sanitize_title(title)?;
        let room = self.store.create_room(scope, &title).await?;
        self.build_room_detail(&room).await
    }

    /// List all rooms owned by `scope`.
    pub async fn room_list(
        &self,
        scope: &ThreadScope,
        include_archived: bool,
    ) -> Result<Vec<RoomDetailView>> {
        let rooms = self
            .store
            .rooms_for_owner(&scope.tenant_id, &scope.user_id, include_archived)
            .await?;
        let mut views = Vec::with_capacity(rooms.len());
        for room in &rooms {
            views.push(self.build_room_detail(room).await?);
        }
        Ok(views)
    }

    /// Fetch one Room with its ordered drafts and recent dispatches.
    pub async fn room_detail(
        &self,
        room_id: &RoomId,
        scope: &ThreadScope,
    ) -> Result<RoomDetailView> {
        let room = self.owned_room(room_id, scope).await?;
        self.build_room_detail(&room).await
    }

    /// Rename or archive/unarchive a Room.
    pub async fn room_update(
        &self,
        room_id: &RoomId,
        scope: &ThreadScope,
        title: Option<&str>,
        archive: Option<bool>,
    ) -> Result<RoomDetailView> {
        self.owned_room(room_id, scope).await?;
        let clean_title = match title {
            Some(t) => Some(sanitize_title(Some(t))?),
            None => None,
        };
        self.store
            .update_room(room_id, clean_title.as_deref(), archive)
            .await?;
        let updated = self.owned_room(room_id, scope).await?;
        self.build_room_detail(&updated).await
    }

    /// Attach an existing thread to a Room as a draft tab.
    pub async fn room_attach_thread(
        &self,
        room_id: &RoomId,
        thread_id: &ThreadId,
        scope: &ThreadScope,
    ) -> Result<RoomDetailView> {
        let room = self.owned_room(room_id, scope).await?;
        self.owned_thread(thread_id, scope).await?;
        if room.lead_thread_id.as_ref() == Some(thread_id) {
            return Err(OrchestratorError::invalid(
                "A room's Main Bot thread cannot also be added as a draft tab.",
            ));
        }
        self.store.room_add_thread(room_id, thread_id).await?;
        let updated = self.owned_room(room_id, scope).await?;
        self.build_room_detail(&updated).await
    }

    /// Update a draft's exclusion flag or position within a Room.
    pub async fn room_update_draft(
        &self,
        room_id: &RoomId,
        thread_id: &ThreadId,
        scope: &ThreadScope,
        bot_excluded: Option<bool>,
        position: Option<i64>,
    ) -> Result<RoomDetailView> {
        self.owned_room(room_id, scope).await?;
        self.owned_thread(thread_id, scope).await?;
        let updated_row = self
            .store
            .room_update_thread(room_id, thread_id, bot_excluded, position)
            .await?;
        if !updated_row {
            return Err(OrchestratorError::not_found(
                "draft_not_in_room",
                format!("Thread {thread_id} is not in room {room_id}."),
            ));
        }
        let updated = self.owned_room(room_id, scope).await?;
        self.build_room_detail(&updated).await
    }

    /// Detach a draft from a Room without deleting the thread.
    pub async fn room_detach_draft(
        &self,
        room_id: &RoomId,
        thread_id: &ThreadId,
        scope: &ThreadScope,
    ) -> Result<RoomDetailView> {
        self.owned_room(room_id, scope).await?;
        self.store.room_detach_thread(room_id, thread_id).await?;
        let updated = self.owned_room(room_id, scope).await?;
        self.build_room_detail(&updated).await
    }

    /// Bind a thread as the Room's Main Bot (lead thread).
    pub async fn room_bind_lead(
        &self,
        room_id: &RoomId,
        lead_thread_id: &ThreadId,
        scope: &ThreadScope,
    ) -> Result<RoomDetailView> {
        let room = self.owned_room(room_id, scope).await?;
        self.owned_thread(lead_thread_id, scope).await?;
        if let Some(existing) = &room.lead_thread_id {
            if existing != lead_thread_id {
                return Err(OrchestratorError::invalid(
                    "Room already has a Main Bot thread.",
                ));
            }
        } else {
            // Ensure the lead thread is not also listed as a draft in this room.
            self.store.room_detach_thread(room_id, lead_thread_id).await?;
            self.store
                .set_room_lead_thread(room_id, lead_thread_id)
                .await?;
        }
        let updated = self.owned_room(room_id, scope).await?;
        self.build_room_detail(&updated).await
    }

    async fn build_room_detail(&self, room: &RoomRecord) -> Result<RoomDetailView> {
        let memberships = self.store.room_threads(&room.room_id).await?;
        let mut drafts = Vec::with_capacity(memberships.len());
        let mut running_count = 0usize;
        for m in memberships {
            let Some(thread) = self.store.thread(&m.thread_id).await? else {
                continue;
            };
            if thread.is_running() {
                running_count += 1;
            }
            drafts.push(RoomDraftView {
                thread_id: thread.thread_id,
                title: thread.title,
                provider: thread.provider,
                model: thread.model,
                turn_state: thread.turn_state,
                last_error: thread.last_error,
                bot_excluded: m.bot_excluded,
                position: m.position,
                added_at: m.added_at,
                updated_at: thread.updated_at,
            });
        }
        let (lead_state, lead_provider, lead_model) = match &room.lead_thread_id {
            None => ("dormant".to_string(), None, None),
            Some(lead_id) => match self.store.thread(lead_id).await? {
                Some(t) => (t.turn_state.as_str().to_string(), t.provider, t.model),
                None => ("dormant".to_string(), None, None),
            },
        };
        let dispatches = self
            .store
            .room_dispatches(&room.room_id, 50)
            .await?
            .into_iter()
            .map(|d| RoomDispatchView {
                id: d.id,
                draft_thread_id: d.draft_thread_id,
                status: d.status,
                sent_at: d.sent_at,
                settled_at: d.settled_at,
            })
            .collect();
        Ok(RoomDetailView {
            room_id: room.room_id.clone(),
            title: room.title.clone(),
            lead_thread_id: room.lead_thread_id.clone(),
            lead_state,
            lead_provider,
            lead_model,
            draft_count: drafts.len(),
            running_count,
            created_at: room.created_at,
            updated_at: room.updated_at,
            archived_at: room.archived_at,
            drafts,
            dispatches,
        })
    }

    // ── Model-facing tool helpers (`t3_thread list` / `read` / `send`) ───

    /// `t3_thread(action="list")`: if called from a Room's Main Bot (or a
    /// member of a Room), returns the non-excluded drafts with compact last
    /// message previews. Outside a Room, returns the caller's delegated child
    /// threads.
    pub async fn thread_list_for_tool(&self, ctx: &CallContext) -> Result<serde_json::Value> {
        let room = match self.store.room_by_lead_thread(&ctx.thread_id).await? {
            Some(r) => Some(r),
            None => match self.store.room_for_thread(&ctx.thread_id).await? {
                Some(m) => self.store.room(&m.room_id).await?,
                None => None,
            },
        };
        if let Some(room) = room {
            let memberships = self.store.room_threads(&room.room_id).await?;
            let mut items = Vec::new();
            for m in memberships {
                if m.bot_excluded {
                    continue;
                }
                let Some(thread) = self.store.thread(&m.thread_id).await? else {
                    continue;
                };
                let preview = self.latest_message_preview(&thread).await;
                items.push(json!({
                    "threadId": thread.thread_id.as_str(),
                    "title": thread.title,
                    "provider": thread.provider,
                    "model": thread.model,
                    "turnState": thread.turn_state.as_str(),
                    "lastError": thread.last_error,
                    "updatedAt": thread.updated_at,
                    "lastMessagePreview": preview,
                }));
            }
            return Ok(json!({
                "ok": true,
                "roomId": room.room_id.as_str(),
                "roomTitle": room.title,
                "threads": items,
            }));
        }

        // Outside a Room: list delegated children of this thread.
        let tasks = self.store.tasks_for_parent(&ctx.thread_id, false).await?;
        let mut items = Vec::new();
        for task in tasks {
            let Some(child_id) = task.child_thread else {
                continue;
            };
            let Some(thread) = self.store.thread(&child_id).await? else {
                continue;
            };
            let preview = self.latest_message_preview(&thread).await;
            items.push(json!({
                "threadId": thread.thread_id.as_str(),
                "title": thread.title.or(Some(task.title)),
                "provider": thread.provider,
                "model": thread.model,
                "turnState": thread.turn_state.as_str(),
                "lastError": thread.last_error,
                "updatedAt": thread.updated_at,
                "lastMessagePreview": preview,
            }));
        }
        Ok(json!({
            "ok": true,
            "threads": items,
        }))
    }

    async fn latest_message_preview(&self, thread: &ThreadRecord) -> Option<String> {
        let messages = self.history(thread).await.ok()?;
        let last = messages
            .iter()
            .rev()
            .find(|m| !m.hidden && !m.text.trim().is_empty())?;
        Some(truncate_chars(&last.text, LIST_PREVIEW_CHARS))
    }

    /// `t3_thread(action="read")`: bounded tail of a thread's transcript.
    pub async fn thread_read_for_tool(
        &self,
        ctx: &CallContext,
        thread_id: &ThreadId,
        limit: Option<usize>,
        max_chars: Option<usize>,
    ) -> Result<serde_json::Value> {
        let thread = self.owned_thread(thread_id, &ctx.scope).await?;
        self.ensure_not_excluded_from_lead(&ctx.thread_id, thread_id)
            .await?;
        let limit = limit
            .unwrap_or(DEFAULT_READ_LIMIT)
            .clamp(1, MAX_READ_LIMIT);
        let max_chars = max_chars
            .unwrap_or(DEFAULT_READ_MAX_CHARS)
            .clamp(200, MAX_READ_MAX_CHARS);
        let all = self.history(&thread).await?;
        let visible: Vec<_> = all.iter().filter(|m| !m.hidden).collect();
        let total = visible.len();
        let start = total.saturating_sub(limit);
        let messages: Vec<serde_json::Value> = visible[start..]
            .iter()
            .map(|m| {
                json!({
                    "role": m.role,
                    "content": truncate_chars(&m.text, max_chars),
                })
            })
            .collect();
        Ok(json!({
            "ok": true,
            "threadId": thread.thread_id.as_str(),
            "title": thread.title,
            "provider": thread.provider,
            "model": thread.model,
            "turnState": thread.turn_state.as_str(),
            "lastError": thread.last_error,
            "totalMessages": total,
            "returnedMessages": messages.len(),
            "messages": messages,
        }))
    }

    /// Guard: if `caller_thread_id` is a Room's Main Bot and `target_thread_id`
    /// is marked `bot_excluded` in that Room, refuse with a correctable error.
    pub(crate) async fn ensure_not_excluded_from_lead(
        &self,
        caller_thread_id: &ThreadId,
        target_thread_id: &ThreadId,
    ) -> Result<()> {
        let Some(room) = self.store.room_by_lead_thread(caller_thread_id).await? else {
            return Ok(());
        };
        if let Some(member) = self.store.room_for_thread(target_thread_id).await?
            && member.room_id == room.room_id
            && member.bot_excluded
        {
            return Err(OrchestratorError::request(
                "draft_excluded",
                "The user excluded this draft tab from the Main Bot.",
            ));
        }
        Ok(())
    }

    /// Record a pending reply dispatch when a Room's Main Bot sends a message
    /// to one of its Room's drafts.
    pub(crate) async fn record_room_dispatch_if_lead(
        &self,
        caller_thread_id: &ThreadId,
        target_thread_id: &ThreadId,
    ) -> Result<()> {
        let Some(room) = self.store.room_by_lead_thread(caller_thread_id).await? else {
            return Ok(());
        };
        if let Some(member) = self.store.room_for_thread(target_thread_id).await?
            && member.room_id == room.room_id
            && !member.bot_excluded
        {
            self.store
                .insert_room_dispatch(&room.room_id, caller_thread_id, target_thread_id)
                .await?;
        }
        Ok(())
    }

    /// Called when `t3_delegate` spawns a child thread: if the caller is a
    /// Room's Main Bot, automatically add the child thread to the Room.
    pub(crate) async fn auto_attach_delegated_child_to_room(
        &self,
        parent_thread_id: &ThreadId,
        child_thread_id: &ThreadId,
    ) {
        match self.store.room_by_lead_thread(parent_thread_id).await {
            Ok(Some(room)) => {
                if let Err(error) = self
                    .store
                    .room_add_thread(&room.room_id, child_thread_id)
                    .await
                {
                    tracing::warn!(%error, room = %room.room_id, child = %child_thread_id, "failed to attach delegated child to room");
                }
            }
            Ok(None) => {}
            Err(error) => {
                tracing::debug!(%error, parent = %parent_thread_id, "room lookup during delegate failed");
            }
        }
    }

    // ── Turn-end settlement & wake delivery ──────────────────────────────

    /// Called from `Engine::turn_finished`: if this draft has pending
    /// dispatches from a Room Main Bot, mark them `ready` with a concise
    /// summary of the finished turn.
    pub(crate) async fn settle_room_dispatches(
        &self,
        thread: &ThreadRecord,
        outcome: &TurnOutcome,
        at: Millis,
    ) -> Result<()> {
        let summary = match outcome.status {
            TurnEndStatus::Completed => {
                let text = self.final_text(thread, outcome).await;
                if text.trim().is_empty() {
                    "(completed with no text reply)".to_string()
                } else {
                    truncate_chars(&text, REPLY_SUMMARY_CHARS)
                }
            }
            TurnEndStatus::Failed => {
                let err = outcome.error.as_deref().unwrap_or("turn failed");
                format!("[error] {}", truncate_chars(err, REPLY_SUMMARY_CHARS))
            }
            TurnEndStatus::Cancelled => "[cancelled] turn was stopped".to_string(),
            TurnEndStatus::Interrupted => "[interrupted] turn was interrupted".to_string(),
        };
        let _settled = self
            .store
            .settle_pending_room_dispatches(&thread.thread_id, &summary, at)
            .await?;
        Ok(())
    }

    /// Tick step: deliver ready Room draft replies back to each Room's Main Bot.
    pub(crate) async fn deliver_room_replies(&self) -> Result<()> {
        let mut by_lead: Vec<(ThreadId, Vec<RoomDispatchRecord>)> = Vec::new();
        for dispatch in self.store.ready_room_dispatches().await? {
            if self.acks.holds_room_dispatch(dispatch.id) {
                continue;
            }
            match by_lead
                .iter_mut()
                .find(|(lead, _)| *lead == dispatch.lead_thread_id)
            {
                Some((_, list)) => list.push(dispatch),
                None => by_lead.push((dispatch.lead_thread_id.clone(), vec![dispatch])),
            }
        }
        for (lead, dispatches) in by_lead {
            if !self.wake_backoff.ready(&lead, WakePath::RoomReplies) {
                continue;
            }
            let outcome = self.deliver_room_replies_to(&lead, &dispatches).await;
            self.wake_backoff
                .settle(&lead, WakePath::RoomReplies, outcome);
        }
        Ok(())
    }

    async fn deliver_room_replies_to(
        &self,
        lead: &ThreadId,
        dispatches: &[RoomDispatchRecord],
    ) -> Result<bool> {
        if self.store.hold(lead).await?.is_some() {
            return Ok(false);
        }
        let mut parts = Vec::with_capacity(dispatches.len());
        for d in dispatches {
            let thread = self.store.thread(&d.draft_thread_id).await?;
            let title = thread
                .as_ref()
                .and_then(|t| t.title.as_deref())
                .unwrap_or("Draft");
            let model = thread
                .as_ref()
                .and_then(|t| t.model.as_deref())
                .unwrap_or("default");
            let body = d.reply_summary.as_deref().unwrap_or("(no reply)");
            parts.push(format!(
                "[Room draft reply] \"{title}\" ({}, model: {model})\n{body}",
                d.draft_thread_id
            ));
        }
        let text = parts.join("\n\n---\n\n");
        let delivered = self.steer_automatic(lead, &text, false).await?
            || (self.store.queue(lead, false).await?.is_empty()
                && self
                    .deliver(lead, text, TurnOrigin::ResultDelivery, true)
                    .await?);
        if delivered {
            let ids: Vec<i64> = dispatches.iter().map(|d| d.id).collect();
            self.settle_ack(Ack::RoomDispatches(ids)).await;
        }
        Ok(delivered)
    }
}
