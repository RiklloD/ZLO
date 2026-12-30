//! "Continue on another computer" (`ironclaw_product_contracts::thread_move`).
//!
//! **Source side.** [`Engine::move_header`] describes a thread for the trip
//! (refused while a turn runs or waits on the person, while its subagents
//! work, or with messages queued: that work would go on here without it);
//! [`Store::mark_moved`] records where it went once the target holds it. Nothing is deleted: the source keeps every row,
//! and the inbox shows the thread settled and moved.
//!
//! **A moved thread is closed.** It takes no turn and no queued message
//! and is not sent again: the live copy is where it went
//! ([`Engine::refuse_moved`], code `thread_moved`). Every turn the engine
//! starts passes `Engine::deliver_inner`, which refuses it; the entry
//! points refuse before they write anything: the person's send (the
//! product surface's turn submit), an agent's `t3_thread send` in every
//! mode, a queued message (`Engine::queue_add_with`), a schedule's fire
//! (`Engine::post_schedule`, which leaves the reason on the schedule's
//! `last_error`). A subagent result still waiting for a moved parent stays
//! on its task row, undelivered (`Store::pending_deliveries` skips it).
//!
//! **A thread on its way is held, durably.** Each send is one row of
//! `orch_move_journal` ([`MoveState`]): `prepared` on part 0, `sending`
//! once a part left, `target_committed` when the target is known to hold
//! the thread, then `source_closed` (with its `orch_thread_moves` row, in
//! one transaction) or `aborted`. The same gate refuses new turns with code
//! `thread_moving` while the row is open, so a restart keeps the fence:
//! - before the last part left, the target cannot hold the whole thread, so
//!   a send idle for [`MOVE_HOLD_TTL`] lapses to `aborted`;
//! - once the last part left it may (`target_may_hold`), and only the abort
//!   part, a new send (the target answers "already here") or `done` ends it;
//! - `target_committed` never un-fences: any read of where the thread went
//!   finishes the close a crash cut short ([`Store::reconcile_move_journal`]).

use std::collections::HashMap;
use std::time::Duration;

use ironclaw_host_api::ids::ThreadId;
use ironclaw_product_contracts::inbox::InboxMovedTo;
use ironclaw_product_contracts::thread_move::ThreadMoveHeader;
use libsql::Value;

use crate::engine::{Engine, Result};
use crate::error::OrchestratorError;
use crate::model::*;
use crate::profiles::{ProfileOwner, default_profile_id};
use crate::runtime::{CreateThread, HistoryMessage, HistoryRole};
use crate::store::{Cols, Store, opt, s};
use crate::transfers::insert_transfer_sql;

pub(crate) const THREAD_MOVES_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS orch_thread_moves (
  thread_id TEXT PRIMARY KEY,
  to_environment TEXT NOT NULL,
  to_label TEXT NOT NULL,
  to_thread TEXT NOT NULL,
  moved_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS orch_move_journal (
  thread_id TEXT PRIMARY KEY,
  operation_id TEXT NOT NULL,
  to_environment TEXT,
  to_label TEXT,
  to_thread TEXT,
  state TEXT NOT NULL,
  target_may_hold INTEGER NOT NULL DEFAULT 0,
  updated_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS orch_thread_arrivals (
  from_environment TEXT NOT NULL,
  from_thread TEXT NOT NULL,
  thread_id TEXT NOT NULL,
  from_label TEXT NOT NULL,
  folder TEXT,
  complete INTEGER NOT NULL DEFAULT 0,
  created_at INTEGER NOT NULL,
  PRIMARY KEY (from_environment, from_thread)
);
CREATE UNIQUE INDEX IF NOT EXISTS orch_thread_arrivals_thread ON orch_thread_arrivals(thread_id);
CREATE TABLE IF NOT EXISTS orch_carried_rows (
  thread_id TEXT NOT NULL,
  ordinal INTEGER NOT NULL,
  row TEXT NOT NULL,
  PRIMARY KEY (thread_id, ordinal)
);
"#;

/// Most carried rows one thread keeps (the export is cut to this).
pub const MAX_CARRIED_ROWS: u64 = 20_000;

/// How long a send may sit between two parts before its hold lapses.
pub const MOVE_HOLD_TTL: Duration = Duration::from_secs(5 * 60);

fn moved_row(r: &libsql::Row) -> Result<InboxMovedTo> {
    let mut c = Cols::new(r);
    Ok(InboxMovedTo {
        environment_id: c.text()?,
        label: c.text()?,
        thread_id: c.text()?,
        moved_at: c.int()?,
    })
}

#[path = "move_journal.rs"]
mod journal;
pub use journal::{MoveJournalEntry, MoveState};

/// A thread that came from another computer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Arrival {
    pub thread_id: ThreadId,
    pub from_label: String,
    /// Every part has landed.
    pub complete: bool,
}

/// What [`Engine::arrive`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Arrived {
    pub thread_id: ThreadId,
    /// The thread was already here (whole when `complete`).
    pub existing: bool,
    pub complete: bool,
    /// What did not come across as it was, in the order it was found.
    pub notes: Vec<String>,
}

/// Where the thread lands, decided by the caller (it knows this computer's
/// folders): the source folder when it exists here, and the notes the
/// caller already has ("The folder … is not on this computer").
#[derive(Debug, Clone, Default)]
pub struct Landing {
    pub folder: Option<String>,
    pub notes: Vec<String>,
}

fn int(v: u64) -> Value {
    Value::Integer(i64::try_from(v).unwrap_or(i64::MAX))
}

impl Store {
    /// Record that `thread` now continues on another computer: the journal
    /// first (`target_committed`), then the close.
    pub async fn mark_moved(&self, thread: &ThreadId, to: &InboxMovedTo) -> Result<()> {
        self.commit_move(thread, to).await?;
        self.close_committed().await
    }

    async fn read_moved(&self, thread: &ThreadId) -> Result<Option<InboxMovedTo>> {
        self.row(
            "SELECT to_environment, to_label, to_thread, moved_at FROM orch_thread_moves \
             WHERE thread_id = ?1",
            vec![s(thread.as_str())],
            moved_row,
        )
        .await
    }

    /// Where `thread` continues and its send, closing a committed send
    /// first (so a crash before the close never shows the thread as here).
    async fn move_status(
        &self,
        thread: &ThreadId,
    ) -> Result<(Option<InboxMovedTo>, Option<MoveJournalEntry>)> {
        if let Some(to) = self.read_moved(thread).await? {
            return Ok((Some(to), None));
        }
        let entry = self.move_journal(thread).await?;
        if entry
            .as_ref()
            .is_some_and(|e| e.state == MoveState::TargetCommitted)
        {
            self.close_committed().await?;
            return Ok((self.read_moved(thread).await?, entry));
        }
        if entry
            .as_ref()
            .is_some_and(|e| e.state == MoveState::SourceClosed)
        {
            return Ok((self.read_moved(thread).await?, entry));
        }
        Ok((None, entry))
    }

    /// Where `thread` continues, once it moved.
    pub async fn moved_to(&self, thread: &ThreadId) -> Result<Option<InboxMovedTo>> {
        Ok(self.move_status(thread).await?.0)
    }

    /// The owner's moved threads, by thread id.
    pub async fn thread_moves(
        &self,
        owner: &ProfileOwner,
    ) -> Result<HashMap<String, InboxMovedTo>> {
        self.close_committed().await?;
        let rows = self
            .rows(
                "SELECT m.thread_id, m.to_environment, m.to_label, m.to_thread, m.moved_at \
                 FROM orch_thread_moves m JOIN orch_threads t ON t.thread_id = m.thread_id \
                 WHERE t.tenant_id = ?1 AND t.user_id = ?2",
                vec![s(owner.tenant_id.as_str()), s(owner.user_id.as_str())],
                |r| {
                    let mut c = Cols::new(r);
                    Ok((
                        c.text()?,
                        InboxMovedTo {
                            environment_id: c.text()?,
                            label: c.text()?,
                            thread_id: c.text()?,
                            moved_at: c.int()?,
                        },
                    ))
                },
            )
            .await?;
        Ok(rows.into_iter().collect())
    }

    pub async fn arrival(
        &self,
        from_environment: &str,
        from_thread: &str,
    ) -> Result<Option<Arrival>> {
        self.row(
            "SELECT thread_id, from_label, complete FROM orch_thread_arrivals \
             WHERE from_environment = ?1 AND from_thread = ?2",
            vec![s(from_environment), s(from_thread)],
            arrival_row,
        )
        .await
    }

    /// The source's folder, when it exists on this computer.
    pub async fn arrival_folder(&self, thread: &ThreadId) -> Result<Option<String>> {
        Ok(self
            .row(
                "SELECT folder FROM orch_thread_arrivals WHERE thread_id = ?1",
                vec![s(thread.as_str())],
                |r| Cols::new(r).otext(),
            )
            .await?
            .flatten())
    }

    /// Whether the thread began on another computer and was moved here.
    pub async fn has_arrived(&self, thread: &ThreadId) -> Result<bool> {
        let row = self
            .row(
                "SELECT 1 FROM orch_thread_arrivals WHERE thread_id = ?1",
                vec![s(thread.as_str())],
                |r| Cols::new(r).int(),
            )
            .await?;
        Ok(row.is_some())
    }

    /// Every part landed: it arrived now, not when an earlier send began it.
    pub async fn complete_arrival(&self, thread: &ThreadId) -> Result<()> {
        self.exec(
            "UPDATE orch_thread_arrivals SET complete = 1, created_at = ?2 WHERE thread_id = ?1",
            vec![s(thread.as_str()), Value::Integer(now_ms())],
        )
        .await?;
        Ok(())
    }

    /// Store carried rows at `first..`: a part sent again overwrites itself.
    pub async fn put_carried_rows(
        &self,
        thread: &ThreadId,
        first: u64,
        rows: &[String],
    ) -> Result<()> {
        if first.saturating_add(rows.len() as u64) > MAX_CARRIED_ROWS {
            return Err(OrchestratorError::invalid(format!(
                "a carried thread keeps at most {MAX_CARRIED_ROWS} rows"
            )));
        }
        let statements = rows
            .iter()
            .enumerate()
            .map(|(i, row)| {
                (
                    "INSERT OR REPLACE INTO orch_carried_rows (thread_id, ordinal, row) VALUES (?1,?2,?3)"
                        .to_string(),
                    vec![s(thread.as_str()), int(first + i as u64), s(row)],
                )
            })
            .collect();
        self.tx(statements).await
    }

    /// Carried rows `start..end` of `thread`, oldest first.
    pub async fn carried_rows_page(
        &self,
        thread: &ThreadId,
        start: u64,
        end: u64,
    ) -> Result<Vec<String>> {
        self.rows(
            "SELECT row FROM orch_carried_rows WHERE thread_id = ?1 ORDER BY ordinal \
             LIMIT ?2 OFFSET ?3",
            vec![
                s(thread.as_str()),
                int(end.saturating_sub(start)),
                int(start),
            ],
            |r| Cols::new(r).text(),
        )
        .await
    }

    /// Carried rows of `thread`, oldest first.
    pub async fn carried_rows(&self, thread: &ThreadId) -> Result<Vec<String>> {
        self.rows(
            "SELECT row FROM orch_carried_rows WHERE thread_id = ?1 ORDER BY ordinal",
            vec![s(thread.as_str())],
            |r| Cols::new(r).text(),
        )
        .await
    }

    /// A carried file landed here: rows naming its source path name its new
    /// one. Paths are replaced in the rows' parsed text, so a path that JSON
    /// escapes (a `"` or `\\` in it) is found and the row stays valid JSON.
    pub async fn repoint_carried_rows(
        &self,
        thread: &ThreadId,
        from: &str,
        to: &str,
    ) -> Result<()> {
        if from.is_empty() {
            return Ok(());
        }
        // The path as the stored JSON text spells it narrows the rows read.
        let escaped = serde_json::Value::String(from.to_string()).to_string();
        let escaped = escaped
            .strip_prefix('"')
            .and_then(|e| e.strip_suffix('"'))
            .unwrap_or(from)
            .to_string();
        let rows = self
            .rows(
                "SELECT ordinal, row FROM orch_carried_rows \
                 WHERE thread_id = ?1 AND instr(row, ?2) > 0",
                vec![s(thread.as_str()), s(&escaped)],
                |r| {
                    let mut c = Cols::new(r);
                    Ok((c.int()?, c.text()?))
                },
            )
            .await?;
        let mut statements = Vec::new();
        for (ordinal, raw) in rows {
            let Ok(mut row) = serde_json::from_str::<serde_json::Value>(&raw) else {
                continue; // silent-ok: an unreadable row is shown as a note, never rewritten
            };
            if repoint(&mut row, from, to) {
                statements.push((
                    "UPDATE orch_carried_rows SET row = ?3 WHERE thread_id = ?1 AND ordinal = ?2"
                        .to_string(),
                    vec![s(thread.as_str()), ordinal.into(), s(row.to_string())],
                ));
            }
        }
        if statements.is_empty() {
            return Ok(());
        }
        self.tx(statements).await
    }

    /// Repoint a carried file or directory path inside this thread's pending
    /// arrival handoff so the first turn on the target computer sees local
    /// paths rather than the source computer's paths.
    pub async fn repoint_arrival_handoff(
        &self,
        thread: &ThreadId,
        from: &str,
        to: &str,
    ) -> Result<()> {
        if from.is_empty() || from == to {
            return Ok(());
        }
        let rows = self
            .rows(
                "SELECT id, handoff FROM orch_transfers \
                 WHERE target_thread = ?1 AND kind = 'arrival' AND status = 'pending' \
                 AND handoff IS NOT NULL AND instr(handoff, ?2) > 0",
                vec![s(thread.as_str()), s(from)],
                |r| {
                    let mut c = Cols::new(r);
                    Ok((c.text()?, c.text()?))
                },
            )
            .await?;
        let mut statements = Vec::new();
        for (id, handoff) in rows {
            if handoff.contains(from) {
                let updated = handoff.replace(from, to);
                statements.push((
                    "UPDATE orch_transfers SET handoff = ?2 WHERE id = ?1".to_string(),
                    vec![s(&id), s(&updated)],
                ));
            }
        }
        if statements.is_empty() {
            return Ok(());
        }
        self.tx(statements).await
    }

    /// How many carried rows `thread` holds (the next ordinal: parts land
    /// in order from 0).
    pub async fn carried_count(&self, thread: &ThreadId) -> Result<u64> {
        let n = self
            .row(
                "SELECT COUNT(*) FROM orch_carried_rows WHERE thread_id = ?1",
                vec![s(thread.as_str())],
                |r| Cols::new(r).int(),
            )
            .await?
            .unwrap_or(0);
        Ok(u64::try_from(n).unwrap_or(0))
    }
}

/// Every string in `value` with `from` replaced by `to`; whether one changed.
fn repoint(value: &mut serde_json::Value, from: &str, to: &str) -> bool {
    match value {
        serde_json::Value::String(text) if text.contains(from) => {
            *text = text.replace(from, to);
            true
        }
        serde_json::Value::Array(items) => {
            let mut changed = false;
            for item in items {
                changed |= repoint(item, from, to);
            }
            changed
        }
        serde_json::Value::Object(map) => {
            let mut changed = false;
            for item in map.values_mut() {
                changed |= repoint(item, from, to);
            }
            changed
        }
        _ => false,
    }
}

fn arrival_row(r: &libsql::Row) -> Result<Arrival> {
    let mut c = Cols::new(r);
    Ok(Arrival {
        thread_id: c.thread()?,
        from_label: c.text()?,
        complete: c.int()? != 0,
    })
}

/// Why a moved thread's handoff says it was made (its first line reads
/// "Context handoff (continued on another computer)…").
const MOVE_REASON: &str = "continued on another computer";

/// `text` without the arrival handoff a moved thread's first message here
/// carried in front of the person's words. A thread sent on travels with
/// its carried rows; the handoff in front of that message is the same
/// conversation again, so neither its rows nor the next handoff repeat it.
pub fn without_arrival_handoff(text: &str) -> &str {
    if !text.starts_with(&format!("Context handoff ({MOVE_REASON})")) {
        return text;
    }
    crate::handoff::strip_context(text).unwrap_or(text)
}

/// `handoff` with `notes` after its first line (the "Context handoff (…)"
/// header that `crate::handoff::strip_context` keys on stays first).
fn with_notes(handoff: &str, notes: &[String]) -> String {
    if notes.is_empty() {
        return handoff.to_string();
    }
    let notes = notes.join(" ");
    match handoff.split_once('\n') {
        Some((first, rest)) => format!("{first}\n{notes}\n{rest}"),
        None => format!("{handoff}\n{notes}"),
    }
}

/// A carried tool row as a handoff's `name(hint)` line: the capability it
/// ran and what it ran on, never its output.
fn carried_tool_call(row: &serde_json::Value) -> Option<String> {
    let kind = row["kind"].as_str()?;
    if kind != "capability_display_preview" && kind != "capability_activity" {
        return None;
    }
    let content: serde_json::Value = serde_json::from_str(row["content"].as_str()?).ok()?;
    let name = content["title"]
        .as_str()
        .or_else(|| content["capability_id"].as_str())?;
    let name = name.strip_prefix("cli.").unwrap_or(name);
    let hint = content["input_summary"].as_str().unwrap_or_default().trim();
    Some(format!("{name}({})", clip(hint, 120)))
}

/// The carried rows a model should know about, as history: what the person
/// and the assistant said on the computers this thread came from, and the
/// tools the assistant ran there (folded onto its turn as `name(hint)`
/// lines, so a handoff on another engine still knows what was done).
pub(crate) fn carried_messages(rows: &[String]) -> Vec<HistoryMessage> {
    let mut out: Vec<HistoryMessage> = Vec::new();
    for row in rows
        .iter()
        .filter_map(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
    {
        if let Some(call) = carried_tool_call(&row) {
            match out.last_mut() {
                Some(last) if last.role == HistoryRole::Assistant && last.text.is_empty() => {
                    last.tool_calls.push(call);
                }
                _ => out.push(HistoryMessage {
                    role: HistoryRole::Assistant,
                    text: String::new(),
                    tool_calls: vec![call],
                    run_id: None,
                    hidden: false,
                    at: None,
                    steer_id: None,
                }),
            }
            continue;
        }
        let role = match row["kind"].as_str() {
            Some("user") => HistoryRole::User,
            Some("assistant") => HistoryRole::Assistant,
            _ => continue,
        };
        let Some(text) = row["content"].as_str().filter(|t| !t.is_empty()) else {
            continue;
        };
        out.push(HistoryMessage {
            role,
            text: text.to_string(),
            tool_calls: Vec::new(),
            run_id: None,
            hidden: false,
            at: None,
            steer_id: None,
        });
    }
    out
}

/// `handoff` with what was written to the thread and waited its turn.
fn with_unread(handoff: String, unread: &[String]) -> String {
    if unread.is_empty() {
        return handoff;
    }
    format!(
        "{handoff}\n\nWritten since and not answered yet:\n{}",
        unread.join("\n\n")
    )
}

/// Why a moved thread takes nothing more here.
pub fn moved_error(to: &InboxMovedTo) -> OrchestratorError {
    OrchestratorError::request(
        "thread_moved",
        format!(
            "This thread continues on {}. Open it there, or start a new thread here.",
            to.label
        ),
    )
}

impl Engine {
    /// A moved thread is closed and one on its way is held (see the module
    /// docs): refused, naming the computer it continues on. So is Nova's
    /// where she does not run (`crate::device_roles`).
    pub async fn refuse_moved(&self, thread: &ThreadId) -> Result<()> {
        self.refuse_nova_turn(thread).await?;
        let (moved, entry) = self.store.move_status(thread).await?;
        if let Some(to) = moved {
            return Err(moved_error(&to));
        }
        if entry
            .as_ref()
            .is_some_and(|e| e.state == MoveState::SourceClosed)
        {
            return Err(OrchestratorError::request(
                "thread_moved",
                "This thread already moved to another computer. Open it there, or start a new thread here.",
            ));
        }
        let Some(entry) = entry.filter(MoveJournalEntry::open) else {
            return Ok(());
        };
        let now = now_ms();
        if entry.fenced(now) {
            return Err(OrchestratorError::request(
                "thread_moving",
                "This thread is on its way to another computer. Wait for it to land there, \
                 or send it again once the send stops.",
            ));
        }
        // Its lease ran out before the last part left: the send is over.
        self.store.reconcile_move_journal(now).await
    }

    /// The thread as it travels: route, profile, folder and the conversation
    /// so far as a bounded portable handoff. Refused while a turn runs.
    pub async fn move_header(&self, thread: &ThreadRecord) -> Result<ThreadMoveHeader> {
        // Sent once: the live copy is where it went. (A send of its own
        // that is still held starts over: no `refuse_moved` here.)
        if let Some(to) = self.store.moved_to(&thread.thread_id).await? {
            return Err(moved_error(&to));
        }
        if thread.is_running() {
            return Err(OrchestratorError::request(
                "thread_running",
                "This thread is still working (or waiting on you). Send it once the turn ends.",
            ));
        }
        // Work that would go on here after the thread left: refused, not
        // stranded.
        if !self
            .store
            .tasks_for_parent(&thread.thread_id, true)
            .await?
            .is_empty()
        {
            return Err(OrchestratorError::request(
                "subagents_working",
                "Its subagents are still working. Send it once they finish.",
            ));
        }
        let waiting = self.store.queue(&thread.thread_id, false).await?;
        // Nova left this computer: words she did not get to go with her chat.
        let left = thread.host_tools_only() && !self.nova_lives_here().await?;
        if !waiting.is_empty() && !left {
            return Err(OrchestratorError::request(
                "messages_queued",
                "It has queued messages. Send or remove them first, then send the thread.",
            ));
        }
        if self.store.posting_schedule(&thread.thread_id).await? {
            return Err(OrchestratorError::request(
                "thread_scheduled",
                "This thread has an automation that posts into it. Switch it off or delete it first.",
            ));
        }
        let mut messages = self.history(thread).await?;
        for m in messages.iter_mut().filter(|m| m.role == HistoryRole::User) {
            let typed = without_arrival_handoff(&m.text);
            if typed.len() != m.text.len() {
                m.text = typed.to_string();
            }
        }
        let named = self.name_of(thread).await;
        let title = named.clone().unwrap_or_else(|| "thread".into());
        let route = format!(
            "{} / {}",
            thread.provider.as_deref().unwrap_or("default provider"),
            thread.model.as_deref().unwrap_or("default model")
        );
        let budget = self.store.settings().await?.handoff_bytes;
        let handoff = crate::handoff::portable_context(
            &messages,
            &title,
            thread.thread_id.as_str(),
            &route,
            MOVE_REASON,
            budget,
        );
        let unread: Vec<String> = waiting.into_iter().map(|item| item.text).collect();
        let handoff = with_unread(handoff, &unread);
        let profile = self.store.thread_profile(&thread.thread_id).await?;
        let folder = match self.thread_work_dir(&thread.thread_id).await {
            Ok(Some(dir)) => Some(dir.display().to_string()),
            // A removed shared worktree only means no folder travels.
            Ok(None) | Err(_) => match self.store.arrival_folder(&thread.thread_id).await? {
                Some(dir) => Some(dir),
                None => profile
                    .as_ref()
                    .and_then(|p| p.settings.working_folder.clone()),
            },
        };
        // Its git state, as a remote delegation carries it (best effort).
        let workspace = self.peer_workspace(thread).await;
        Ok(ThreadMoveHeader {
            source_thread_id: thread.thread_id.as_str().to_string(),
            title: named,
            profile_id: profile.as_ref().map(|p| p.profile_id.as_str().to_string()),
            profile_name: profile.as_ref().map(|p| p.settings.display_name.clone()),
            runtime_id: thread.runtime_id.as_str().to_string(),
            provider: thread.provider.clone(),
            model: thread.model.clone(),
            effort: self.store.thread_effort(&thread.thread_id).await?,
            nova_model: match thread.host_tools_only() {
                true => {
                    self.store
                        .nova_model(&ProfileOwner::from(&thread.scope))
                        .await?
                }
                false => None,
            },
            folder,
            handoff,
            rows: 0,
            files: Vec::new(),
            left_behind: Vec::new(),
            workspace,
        })
    }

    /// Set up the git state a moved thread carried (`workspace`, its patch
    /// back in `patch`) as the arrived thread's own worktree: the same
    /// commit with the same changes, from a checkout here that holds it.
    /// Fail-open: the note says where it is, or why it stayed behind.
    pub async fn arrive_workspace(
        &self,
        thread: &ThreadId,
        workspace: &serde_json::Value,
        from_label: &str,
    ) -> String {
        let repo = workspace["origin"]
            .as_str()
            .or_else(|| workspace["path"].as_str())
            .unwrap_or("its repository")
            .to_string();
        let result = async {
            let record = self.store.thread(thread).await?.ok_or_else(|| {
                OrchestratorError::not_found("thread_not_found", "the arrived thread is gone")
            })?;
            let runtime = self.runtime(&record.runtime_id)?;
            // The owner moved it between their own computers: any checkout
            // of theirs here may hold the commit.
            let origin = crate::peer::LinkOrigin {
                device_id: String::new(),
                label: from_label.to_string(),
                access: ironclaw_product_contracts::environment_access::PeerLinkAccess::Full,
                caller_key: None,
            };
            let Some(arrival) = self
                .arriving_workspace(&record, &runtime, workspace, &origin)
                .await?
            else {
                return Ok(None);
            };
            let title = record.title.clone().unwrap_or_else(|| "moved".into());
            let binding = self
                .create_worktree(thread, &arrival.plan, &title, None, None)
                .await?;
            self.seed_arrival(thread, &binding.path, &arrival).await?;
            Ok::<_, OrchestratorError>(Some(binding))
        }
        .await;
        match result {
            Ok(Some(binding)) => format!(
                "Its git work from {from_label} ({repo}, branch {} here, with the changes that \
                 were only there) is in a worktree on this computer: {}.",
                binding.branch,
                binding.path.display()
            ),
            Ok(None) => format!(
                "Its git work in {repo} did not come across (nothing of it was pushed, or its \
                 changes were too large); push it on {from_label} and pull it here."
            ),
            Err(error) => {
                tracing::debug!(%error, "thread move: workspace not set up");
                format!(
                    "Its git work in {repo} is not set up here ({}). Code moves with git: push it \
                     on {from_label} and pull it here.",
                    error.to_string().trim_end_matches('.')
                )
            }
        }
    }

    /// What this computer runs the thread on: its engine (this computer's
    /// default when the thread's is not set up here) and profile (the
    /// default when the thread's is not here), with a note for each that
    /// changed after the caller's own.
    async fn landing_choices(
        &self,
        scope: &ThreadScope,
        header: &ThreadMoveHeader,
        mut notes: Vec<String>,
    ) -> Result<LandingChoices> {
        let wanted = RuntimeId::new(header.runtime_id.clone())?;
        let (runtime_id, provider, model) = if self.has_runtime(&wanted) {
            (wanted, header.provider.clone(), header.model.clone())
        } else {
            notes.push(format!(
                "The engine this thread used ({}) is not set up on this computer; it continues on \
                 this computer's default engine.",
                header.runtime_id
            ));
            (self.default_runtime.clone(), None, None)
        };
        let owner = ProfileOwner::from(scope);
        // Hers is made when she is first opened, which may not have been here.
        if header.profile_id.as_deref()
            == Some(ironclaw_product_contracts::profiles::NOVA_PROFILE_ID)
        {
            self.store.ensure_nova_profile(&owner).await?;
            // One Nova: what she runs on comes with her.
            if let Some(hers) = &header.nova_model {
                self.store.set_nova_model(&owner, hers).await?;
            }
        }
        let profile_id = match header
            .profile_id
            .as_deref()
            .map(ProfileId::new)
            .transpose()?
        {
            Some(id) if self.store.profile(&owner, &id, false).await?.is_some() => id,
            Some(id) if id.as_str() != ironclaw_product_contracts::profiles::DEFAULT_PROFILE_ID => {
                notes.push(format!(
                    "The profile \"{}\" is not on this computer; this thread uses the default profile.",
                    header.profile_name.as_deref().unwrap_or(id.as_str())
                ));
                default_profile_id()?
            }
            _ => default_profile_id()?,
        };
        Ok(LandingChoices {
            runtime_id,
            provider,
            model,
            profile_id,
            notes,
        })
    }

    /// The thread `header` describes, here: created on the first part, the
    /// same one on every later part and on a second send. A first part
    /// (`restart`) to a thread whose earlier send stopped half way starts
    /// it over: its carried rows are replaced (they are copies; the source
    /// keeps the originals) and its pending handoff is the one this send
    /// carries, so a retried send ends as a clean first send would.
    pub async fn arrive(
        &self,
        scope: &ThreadScope,
        from_environment: &str,
        from_label: &str,
        header: &ThreadMoveHeader,
        landing: Landing,
        restart: bool,
    ) -> Result<Arrived> {
        let from_thread = ThreadId::new(header.source_thread_id.clone())
            .map_err(|e| OrchestratorError::invalid(format!("source thread id: {e}")))?;
        let existing = self
            .store
            .arrival(from_environment, from_thread.as_str())
            .await?;
        if let Some(existing) = &existing {
            self.owned_thread(&existing.thread_id, scope).await?;
            if existing.complete {
                let carried = self.store.carried_count(&existing.thread_id).await?;
                if header.rows > carried {
                    return Err(OrchestratorError::request(
                        "move_diverged",
                        "This thread already landed on this computer earlier, and the source \
                         has newer messages since then. Open the copy here or start a fresh thread.",
                    ));
                }
                return Ok(Arrived {
                    thread_id: existing.thread_id.clone(),
                    existing: true,
                    complete: true,
                    notes: Vec::new(),
                });
            }
        }
        let choices = self.landing_choices(scope, header, landing.notes).await?;
        let handoff = with_notes(
            &header.handoff,
            &arrival_notes(from_label, !header.files.is_empty(), &choices.notes),
        );
        if let Some(existing) = existing {
            if restart {
                let thread = existing.thread_id.as_str();
                self.store
                    .tx(vec![
                        (
                            "DELETE FROM orch_carried_rows WHERE thread_id = ?1".to_string(),
                            vec![s(thread)],
                        ),
                        (
                            "UPDATE orch_thread_arrivals SET folder = ?2 WHERE thread_id = ?1"
                                .to_string(),
                            vec![s(thread), opt(landing.folder)],
                        ),
                        (
                            "UPDATE orch_transfers SET handoff = ?2 WHERE target_thread = ?1 \
                             AND kind = 'arrival' AND status = 'pending'"
                                .to_string(),
                            vec![s(thread), s(&handoff)],
                        ),
                    ])
                    .await?;
            }
            return Ok(Arrived {
                thread_id: existing.thread_id,
                existing: true,
                complete: false,
                notes: choices.notes,
            });
        }
        let LandingChoices {
            runtime_id,
            provider,
            model,
            profile_id,
            notes,
        } = choices;
        let runtime = self.runtime(&runtime_id)?;
        let created = runtime
            .create_thread(CreateThread {
                scope: scope.clone(),
                title: header.title.clone(),
                provider: provider.clone(),
                model: model.clone(),
                idempotency_key: format!("move:{from_environment}:{from_thread}"),
            })
            .await?;
        let mut record = ThreadRecord::new(created.thread_id.clone(), scope.clone(), runtime_id);
        record.profile_id = Some(profile_id.clone());
        record.provider = created.provider.or(provider);
        record.model = created.model.or(model);
        record.title = header.title.clone();
        record.native_session_id = created.native_session_id;
        self.store.ensure_thread(&record).await?;
        self.store
            .set_thread_profile(&record.thread_id, &profile_id)
            .await?;
        if header.effort.is_some() {
            self.store
                .set_thread_effort(&record.thread_id, header.effort.as_deref())
                .await?;
        }
        let now = now_ms();
        // It keeps its name: the next words sent to it are not its first.
        if let Some(title) = header.title.clone() {
            let kept = crate::inbox::SavedTitle {
                title,
                replies: Some(0),
            };
            let owner = crate::profiles::ProfileOwner::from(scope);
            self.store
                .inbox_set_title(&owner, &record.thread_id, &kept, None, now)
                .await?;
        }
        let transfer = TransferRecord {
            id: TransferId::generate(),
            kind: TransferKind::Arrival,
            source_thread: from_thread.clone(),
            target_thread: Some(record.thread_id.clone()),
            source_point: Some(serde_json::json!({
                "environmentId": from_environment, "label": from_label,
            })),
            base_point: None,
            strategy: TransferStrategy::PortableContext,
            status: TransferStatus::Pending,
            delivery: TransferDelivery::NextMessage,
            handoff: Some(handoff),
            created_by: Author::User,
            created_at: now,
            consumed_at: None,
            unattended: false,
        };
        let arrival = (
            "INSERT INTO orch_thread_arrivals (from_environment, from_thread, thread_id, from_label, \
             folder, complete, created_at) VALUES (?1,?2,?3,?4,?5,0,?6)"
                .to_string(),
            vec![
                s(from_environment),
                s(from_thread.as_str()),
                s(record.thread_id.as_str()),
                s(from_label),
                opt(landing.folder),
                now.into(),
            ],
        );
        self.store
            .tx(vec![arrival, insert_transfer_sql(&transfer)?])
            .await?;
        Ok(Arrived {
            thread_id: record.thread_id,
            existing: false,
            complete: false,
            notes,
        })
    }
}

struct LandingChoices {
    runtime_id: RuntimeId,
    provider: Option<String>,
    model: Option<String>,
    profile_id: ProfileId,
    notes: Vec<String>,
}

/// What the first turn here is told before the conversation.
fn arrival_notes(from_label: &str, has_files: bool, notes: &[String]) -> Vec<String> {
    let mut out = vec![if has_files {
        format!(
            "This thread was moved to this computer from \"{from_label}\". Session files and \
             attachments from that computer were transferred here and their paths have been \
             updated below."
        )
    } else {
        format!(
            "This thread was moved to this computer from \"{from_label}\"; files on that computer \
             are not here unless the person put them here."
        )
    }];
    out.extend(notes.iter().cloned());
    out
}

#[cfg(test)]
mod tests {
    use super::{carried_messages, with_notes};
    use crate::runtime::HistoryRole;

    /// A tool the assistant ran on the source reaches the next handoff as
    /// `name(hint)` on its turn (its output never); a run of calls folds onto
    /// one text-less assistant turn.
    #[test]
    fn carried_tool_calls_are_summarized_for_the_next_trip() {
        let tool = |title: &str, hint: &str| {
            serde_json::json!({
                "kind": "capability_display_preview",
                "content": serde_json::json!({"title": title, "input_summary": hint}).to_string(),
            })
            .to_string()
        };
        let rows = [
            r#"{"kind":"user","content":"fix the build"}"#.to_string(),
            tool("cli.Bash", "cargo check"),
            tool("cli.Edit", "src/lib.rs"),
            r#"{"kind":"tool_result","content":"raw output"}"#.to_string(),
            r#"{"kind":"assistant","content":"Fixed."}"#.to_string(),
        ];
        let got = carried_messages(&rows);
        assert_eq!(got.len(), 3, "{got:?}");
        assert_eq!(got[1].role, HistoryRole::Assistant);
        assert!(got[1].text.is_empty());
        assert_eq!(
            got[1].tool_calls,
            vec!["Bash(cargo check)", "Edit(src/lib.rs)"]
        );
        let handoff = crate::handoff::portable_context(&got, "t", "s", "r", "x", 10_000);
        assert!(handoff.contains("Bash(cargo check)"), "{handoff}");
        assert!(!handoff.contains("raw output"), "{handoff}");
    }

    /// The timeline reads carried rows by page, not all of them.
    #[tokio::test]
    async fn carried_rows_are_read_by_page() {
        use crate::tests::{harness, tid};
        let h = harness().await;
        let t = tid("move-paged");
        let rows: Vec<String> = (0..5).map(|i| format!("{{\"n\":{i}}}")).collect();
        h.engine
            .store()
            .put_carried_rows(&t, 0, &rows)
            .await
            .unwrap();
        let page = h.engine.store().carried_rows_page(&t, 1, 3).await.unwrap();
        assert_eq!(page, rows[1..3].to_vec());
        assert!(
            h.engine
                .store()
                .carried_rows_page(&t, 5, 9)
                .await
                .unwrap()
                .is_empty()
        );
    }

    /// Git state that cannot be set up here leaves a note, never a failed
    /// arrival: nothing pushed, or no worktrees on this computer.
    #[tokio::test]
    async fn carried_git_state_fails_open_with_a_note() {
        use crate::tests::{harness, scope, tid};
        let h = harness().await;
        let t = tid("move-ws");
        h.engine.ensure_thread(&t, &scope(), None).await.unwrap();
        let omitted = serde_json::json!({"origin": "git@x:r.git", "omitted": "no_pushed_base"});
        let note = h.engine.arrive_workspace(&t, &omitted, "Mac").await;
        assert!(note.contains("did not come across"), "{note}");
        let pushed = serde_json::json!({
            "origin": "git@x:r.git", "omitted": null,
            "base_commit": "0123456789abcdef0123456789abcdef01234567",
        });
        let note = h.engine.arrive_workspace(&t, &pushed, "Mac").await;
        assert!(note.contains("is not set up here"), "{note}");
        assert!(note.contains("push it on Mac"), "{note}");
    }

    #[test]
    fn carried_rows_are_history_for_the_next_trip() {
        let rows = [
            r#"{"kind":"user","content":"plan the garden"}"#.to_string(),
            r#"{"kind":"tool","content":"ls"}"#.to_string(),
            r#"{"kind":"assistant","content":"Beds first."}"#.to_string(),
            r#"{"kind":"system","content":"Continued here from Studio."}"#.to_string(),
            "not json".to_string(),
        ];
        let got = carried_messages(&rows);
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].role, HistoryRole::User);
        assert_eq!(got[0].text, "plan the garden");
        assert_eq!(got[1].role, HistoryRole::Assistant);
    }

    /// A thread whose subagents still work, or with messages queued (held
    /// after a Stop), stays: that work would carry on here without it.
    #[tokio::test]
    async fn a_thread_with_work_still_to_run_here_is_not_sent() {
        use crate::model::Author;
        use crate::tests::{harness, scope, tid};
        let h = harness().await;
        let t = tid("move-src");
        h.engine.ensure_thread(&t, &scope(), None).await.unwrap();
        let record = || async { h.engine.store().thread(&t).await.unwrap().unwrap() };
        assert!(h.engine.move_header(&record().await).await.is_ok());

        h.engine
            .store()
            .exec(
                "INSERT INTO orch_tasks (id, parent_thread, root_thread, depth, title, role, \
                 runtime_id, prompt, status, created_at) \
                 VALUES ('k1', ?1, ?1, 1, 'x', 'general', 'fake', 'p', 'running', 1)",
                vec![crate::store::s(t.as_str())],
            )
            .await
            .unwrap();
        let err = h.engine.move_header(&record().await).await.unwrap_err();
        assert!(err.to_string().contains("subagents"), "{err}");
        h.engine
            .store()
            .exec(
                "UPDATE orch_tasks SET status = 'completed' WHERE id = 'k1'",
                Vec::new(),
            )
            .await
            .unwrap();

        h.engine
            .store()
            .set_hold(&t, Some(crate::model::HoldReason::Stopped))
            .await
            .unwrap();
        h.engine
            .store()
            .queue_add(&t, "later", Author::User)
            .await
            .unwrap();
        let err = h.engine.move_header(&record().await).await.unwrap_err();
        assert!(err.to_string().contains("queued"), "{err}");
    }

    #[test]
    fn notes_go_after_the_handoff_header_line() {
        let text = with_notes(
            "Context handoff (x). Source.\nbody\n[End of context handoff]",
            &["Moved.".into()],
        );
        assert!(text.starts_with("Context handoff (x). Source.\nMoved.\nbody"));
        assert_eq!(
            crate::handoff::strip_context(&format!("{text}\n\n---\n\nhi")),
            Some("hi")
        );
    }

    #[tokio::test]
    async fn arrival_handoff_repoints_carried_paths_and_notes_transferred_files() {
        use crate::tests::{harness, scope};
        use ironclaw_product_contracts::thread_move::ThreadMoveHeader;

        let h = harness().await;
        let header = ThreadMoveHeader {
            source_thread_id: "src-1".into(),
            title: Some("Flats".into()),
            profile_id: Some("default".into()),
            profile_name: Some("Default".into()),
            runtime_id: "fake".into(),
            provider: None,
            model: None,
            effort: None,
            nova_model: None,
            folder: None,
            handoff: "Context handoff (continued on another computer).\nSaved /Users/mac/.ironclaw/profiles/default/zurich-flats/SHORTLIST.md\n[End of context handoff]".into(),
            rows: 1,
            files: vec!["SHORTLIST.md".into()],
            left_behind: Vec::new(),
            workspace: None,
        };
        let arrived = h
            .engine
            .arrive(
                &scope(),
                "env-mac",
                "Mac",
                &header,
                super::Landing::default(),
                true,
            )
            .await
            .unwrap();
        h.engine
            .store()
            .repoint_arrival_handoff(
                &arrived.thread_id,
                "/Users/mac/.ironclaw/profiles/default/zurich-flats/SHORTLIST.md",
                "/home/fedora/.ironclaw/profiles/default/zurich-flats/SHORTLIST.md",
            )
            .await
            .unwrap();
        let transfers = h
            .engine
            .store()
            .pending_next_message(&arrived.thread_id)
            .await
            .unwrap();
        let handoff = transfers[0].handoff.as_deref().unwrap();
        assert!(
            handoff.contains("/home/fedora/.ironclaw/profiles/default/zurich-flats/SHORTLIST.md"),
            "{handoff}"
        );
        assert!(
            !handoff.contains("/Users/mac/"),
            "old source path should be repointed: {handoff}"
        );
        assert!(
            handoff
                .contains("Session files and attachments from that computer were transferred here"),
            "{handoff}"
        );
        // Its name is settled here: the next words sent to it do not rename it.
        let owner = crate::profiles::ProfileOwner::from(&scope());
        let named = h.engine.store().inbox_title(&owner, &arrived.thread_id);
        let named = named.await.unwrap().unwrap();
        assert_eq!((named.title.as_str(), named.replies), ("Flats", Some(0)));
    }
}
