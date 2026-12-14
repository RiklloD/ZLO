//! "Continue on another computer" (`ironclaw_product_contracts::thread_move`;
//! the engine half is `ironclaw_orchestrator::thread_moves`).
//!
//! - **export** (source): the thread's header, then its timeline rows in
//!   byte-bounded parts, then each carried attachment in a part of its own.
//!   The rows are the timeline this backend serves, so a thread that
//!   arrived from elsewhere travels on with its own carried rows.
//! - **import** (target): every part lands on the one thread the engine
//!   keeps per (source computer, source thread); a thread already here whole
//!   is answered as such and nothing is written.
//! - **done** (source): the thread is marked moved and settled; its rows stay.

use std::path::{Path, PathBuf};

use base64::Engine as _;
use ironclaw_config::HomePathRewrite;
use ironclaw_host_api::ids::ThreadId;
use ironclaw_orchestrator::error::OrchestratorError;
use ironclaw_orchestrator::model::{ThreadScope, now_ms};
use ironclaw_orchestrator::profiles::ProfileOwner;
use ironclaw_orchestrator::thread_moves::{Landing, MAX_CARRIED_ROWS};
use ironclaw_product_contracts::inbox::{InboxAction, InboxMovedTo};
use ironclaw_product_contracts::surface::{
    ProductSurfaceCaller, ProductSurfaceError, ProductSurfaceQueryRequest,
};
use ironclaw_product_contracts::thread_move::*;
use serde_json::{Value, json};

use super::{OrchestratedProductSurface, answer, decode, to_json};
use crate::reborn_services::TIMELINE_VIEW;

/// Bytes of rows one export part carries (well under the import body limit).
const PART_BYTES: usize = 1536 * 1024;
/// Largest attachment carried (its base64 stays under the per-file cap).
const FILE_MAX: u64 = 2 * 1024 * 1024;
/// Attachments one thread carries, and their bytes together.
const FILES_MAX: usize = 32;
const FILES_TOTAL_MAX: u64 = 16 * 1024 * 1024;
const TIMELINE_PAGES_MAX: usize = 200;
const LABEL_MAX: usize = 200;
const HANDOFF_MAX: usize = 256 * 1024;
const SAVED_AT: &str = " is saved at: ";

fn invalid(reason: impl Into<String>) -> OrchestratorError {
    OrchestratorError::invalid(reason)
}

/// `[Attached image "a.png" is saved at: /path]` references in `text`:
/// (name, path). Folders are the person's own and never carried.
fn saved_files(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for (start, _) in text.match_indices("[Attached ") {
        let Some((reference, _)) = text
            .get(start + "[Attached ".len()..)
            .and_then(|rest| rest.split_once(']'))
        else {
            continue;
        };
        if reference.starts_with("folder ") {
            continue;
        }
        let Some((named, path)) = reference.rsplit_once(SAVED_AT) else {
            continue;
        };
        let name = named
            .split_once(' ')
            .map(|(_, quoted)| quoted)
            .and_then(|quoted| serde_json::from_str::<String>(quoted).ok())
            .unwrap_or_else(|| "attachment".to_string());
        out.push((name, path.to_string()));
    }
    out
}

/// A row bounded for the trip: an overlong text is cut on a char boundary.
fn bounded_row(mut row: Value) -> Value {
    let size = row.to_string().len();
    if size > THREAD_MOVE_MAX_ROW_BYTES
        && let Some(content) = row["content"].as_str()
    {
        let keep = content
            .len()
            .saturating_sub(size - THREAD_MOVE_MAX_ROW_BYTES + 1024);
        let cut: String = content
            .char_indices()
            .take_while(|(i, c)| i + c.len_utf8() <= keep)
            .map(|(_, c)| c)
            .collect();
        row["content"] = json!(format!("{cut}\n…[cut: too long to carry]"));
    }
    row
}

/// Ranges of `rows` that fit one part each (at least one part, maybe empty).
fn parts(rows: &[Value]) -> Vec<std::ops::Range<usize>> {
    let mut out = Vec::new();
    let (mut start, mut bytes) = (0, 0);
    for (i, row) in rows.iter().enumerate() {
        let size = row.to_string().len() + 1;
        if i > start && (bytes + size > PART_BYTES || i - start >= THREAD_MOVE_MAX_ROWS_PER_PART) {
            out.push(start..i);
            (start, bytes) = (i, 0);
        }
        bytes += size;
    }
    out.push(start..rows.len());
    out
}

struct Carried {
    files: Vec<(String, String)>,
    left_behind: Vec<String>,
}

/// The attachments the rows name, split into what travels and what stays.
async fn carried_files(rows: &[Value]) -> Carried {
    let mut files: Vec<(String, String)> = Vec::new();
    let mut left_behind = Vec::new();
    let mut total = 0;
    for row in rows.iter().filter(|r| r["kind"] == "user") {
        for (name, path) in saved_files(row["content"].as_str().unwrap_or_default()) {
            if files.iter().any(|(_, p)| *p == path) {
                continue;
            }
            let size = match tokio::fs::metadata(&path).await {
                Ok(meta) if meta.is_file() => meta.len(),
                // silent-ok: a file gone from the source is reported as left behind
                _ => u64::MAX,
            };
            if size <= FILE_MAX && total + size <= FILES_TOTAL_MAX && files.len() < FILES_MAX {
                total += size;
                files.push((name, path));
            } else {
                left_behind.push(name);
            }
        }
    }
    Carried { files, left_behind }
}

impl OrchestratedProductSurface {
    pub(super) async fn thread_move(
        &self,
        caller: &ProductSurfaceCaller,
        operation: &str,
        input: Value,
        scope: &ThreadScope,
    ) -> Result<Value, ProductSurfaceError> {
        match operation {
            THREAD_MOVE_EXPORT_COMMAND_ID => {
                let req: ThreadMoveExportRequest = decode(input)?;
                answer(self.move_export(caller, req, scope).await.and_then(to_json))
            }
            THREAD_MOVE_IMPORT_COMMAND_ID => {
                let req: ThreadMoveImportRequest = decode(input)?;
                let value = answer(self.move_import(req, scope).await.and_then(to_json))?;
                self.inbox_hints.notify_caller(caller, None);
                Ok(value)
            }
            _ => {
                let req: ThreadMoveDoneRequest = decode(input)?;
                let thread_id = req.thread_id.clone();
                let value = answer(self.move_done(req, scope).await)?;
                self.inbox_hints.notify_caller(caller, Some(thread_id));
                Ok(value)
            }
        }
    }

    /// Every timeline row of `thread`, oldest first.
    async fn all_rows(
        &self,
        caller: &ProductSurfaceCaller,
        thread: &ThreadId,
        scope: &ThreadScope,
    ) -> Result<Vec<Value>, OrchestratorError> {
        let mut pages: Vec<Vec<Value>> = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..TIMELINE_PAGES_MAX {
            let request = ProductSurfaceQueryRequest {
                view_id: TIMELINE_VIEW.id.to_string(),
                input: json!({"thread_id": thread.as_str(), "limit": 500, "cursor": cursor}),
                cursor: cursor.clone(),
                limit: None,
            };
            let page = self
                .timeline(caller.clone(), request, scope)
                .await
                .map_err(|e| OrchestratorError::Store(format!("timeline read: {e}")))?;
            let item = page.items.into_iter().next().unwrap_or(Value::Null);
            let mut rows = match &item["messages"] {
                Value::Array(rows) => rows.clone(),
                _ => Vec::new(),
            };
            rows.sort_by_key(|r| r["sequence"].as_u64().unwrap_or(0));
            pages.push(rows);
            match page.next_cursor {
                Some(next) => cursor = Some(next),
                None => break,
            }
        }
        let mut rows: Vec<Value> = pages.into_iter().rev().flatten().map(bounded_row).collect();
        let cap = usize::try_from(MAX_CARRIED_ROWS).unwrap_or(usize::MAX) - 16;
        if rows.len() > cap {
            rows.drain(..rows.len() - cap);
        }
        Ok(rows)
    }

    async fn move_export(
        &self,
        caller: &ProductSurfaceCaller,
        req: ThreadMoveExportRequest,
        scope: &ThreadScope,
    ) -> Result<ThreadMoveExportPage, OrchestratorError> {
        let thread = self.owned(&req.thread_id, scope).await?;
        let mut header = self.engine.move_header(&thread).await?;
        let home = self.home()?.user_home().display().to_string();
        header.folder = header.folder.map(|folder| {
            HomePathRewrite::to_tokens("", &home)
                .rewrite(&folder)
                .unwrap_or(folder)
        });
        let rows = self.all_rows(caller, &thread.thread_id, scope).await?;
        let carried = carried_files(&rows).await;
        header.rows = rows.len() as u64;
        header.files = carried.files.iter().map(|(name, _)| name.clone()).collect();
        header.left_behind = carried.left_behind;
        let ranges = parts(&rows);
        let total = ranges.len() + carried.files.len();
        let part = req.part as usize;
        let next_part = (part + 1 < total).then(|| req.part + 1);
        if let Some(range) = ranges.get(part) {
            return Ok(ThreadMoveExportPage {
                header,
                first_row: range.start as u64,
                rows: rows[range.clone()].to_vec(),
                file: None,
                next_part,
            });
        }
        let (name, path) = carried
            .files
            .get(part - ranges.len())
            .cloned()
            .ok_or_else(|| invalid(format!("this thread has {total} parts")))?;
        let bytes = tokio::fs::read(&path)
            .await
            .map_err(|e| OrchestratorError::Store(format!("attachment read: {e}")))?;
        Ok(ThreadMoveExportPage {
            header,
            first_row: rows.len() as u64,
            rows: Vec::new(),
            file: Some(ThreadMoveFile {
                name,
                path,
                data: base64::engine::general_purpose::STANDARD.encode(bytes),
            }),
            next_part,
        })
    }

    async fn move_import(
        &self,
        req: ThreadMoveImportRequest,
        scope: &ThreadScope,
    ) -> Result<ThreadMoveImportResponse, OrchestratorError> {
        let label = req.from_label.trim();
        if req.from_environment_id.trim().is_empty()
            || label.is_empty()
            || label.chars().count() > LABEL_MAX
            || req.from_environment_id.len() > LABEL_MAX
        {
            return Err(invalid("Name the computer the thread comes from."));
        }
        if req.rows.len() > THREAD_MOVE_MAX_ROWS_PER_PART
            || req.header.handoff.len() > HANDOFF_MAX
            || req
                .file
                .as_ref()
                .is_some_and(|f| f.data.len() > THREAD_MOVE_MAX_FILE_BASE64)
        {
            return Err(invalid("This part is larger than a thread move carries."));
        }
        let mut rows = Vec::with_capacity(req.rows.len());
        for row in &req.rows {
            let raw = row.to_string();
            if !row.is_object() || raw.len() > THREAD_MOVE_MAX_ROW_BYTES {
                return Err(invalid("A carried row is not a timeline row."));
            }
            rows.push(raw);
        }
        let home = self.home()?;
        let mut landing = Landing::default();
        if let Some(folder) = req.header.folder.as_deref() {
            let user_home = home.user_home().display().to_string();
            let here = HomePathRewrite::from_tokens("", &user_home)
                .rewrite(folder)
                .unwrap_or_else(|| folder.to_string());
            let here = match here.strip_prefix("~/") {
                Some(rest) => home.user_home().join(rest).display().to_string(),
                None => here,
            };
            if tokio::fs::metadata(&here).await.is_ok_and(|m| m.is_dir()) {
                landing.folder = Some(here);
            } else {
                landing.notes.push(format!(
                    "The folder {folder} is not on this computer, so this thread starts in its \
                     profile's folder here. Code moves with git, not with the thread."
                ));
            }
        }
        let arrived = self
            .engine
            .arrive(scope, &req.from_environment_id, label, &req.header, landing)
            .await?;
        let thread = arrived.thread_id.clone();
        if arrived.existing && arrived.complete {
            return Ok(ThreadMoveImportResponse {
                thread_id: thread.to_string(),
                already_here: true,
                notes: Vec::new(),
            });
        }
        if !arrived.existing {
            let at = chrono::Utc::now().to_rfc3339();
            let mut lines = vec![format!("Continued here from {label}.")];
            lines.extend(arrived.notes.iter().cloned());
            if !req.header.left_behind.is_empty() {
                lines.push(format!(
                    "Left on {label} (too large to carry, or no longer there): {}.",
                    req.header.left_behind.join(", ")
                ));
            }
            let notes: Vec<String> = lines
                .into_iter()
                .map(|line| {
                    json!({"kind": "system", "content": line, "created_at": at}).to_string()
                })
                .collect();
            self.engine
                .store()
                .put_carried_rows(&thread, req.header.rows, &notes)
                .await?;
        }
        self.engine
            .store()
            .put_carried_rows(&thread, req.first_row, &rows)
            .await?;
        if let Some(file) = req.file {
            let landed = land_file(&home.attachments(), &thread, &file).await?;
            self.engine
                .store()
                .repoint_carried_rows(&thread, &file.path, &landed.display().to_string())
                .await?;
        }
        if req.done {
            self.engine.store().complete_arrival(&thread).await?;
        }
        Ok(ThreadMoveImportResponse {
            thread_id: thread.to_string(),
            already_here: false,
            notes: arrived.notes,
        })
    }

    async fn move_done(
        &self,
        req: ThreadMoveDoneRequest,
        scope: &ThreadScope,
    ) -> Result<Value, OrchestratorError> {
        let thread = self.owned(&req.thread_id, scope).await?;
        if req.to_label.trim().is_empty() || req.to_environment_id.trim().is_empty() {
            return Err(invalid("Name the computer the thread went to."));
        }
        let moved = InboxMovedTo {
            environment_id: req.to_environment_id,
            label: req.to_label,
            thread_id: req.to_thread_id,
            moved_at: now_ms(),
        };
        let store = self.engine.store();
        store.mark_moved(&thread.thread_id, &moved).await?;
        store
            .inbox_mark(
                &ProfileOwner::from(scope),
                &thread.thread_id,
                InboxAction::Settle,
                None,
                moved.moved_at,
            )
            .await?;
        Ok(json!({"ok": true, "threadId": thread.thread_id.as_str(), "movedTo": moved}))
    }
}

/// Write a carried file under this computer's attachments for `thread`.
async fn land_file(
    root: &Path,
    thread: &ThreadId,
    file: &ThreadMoveFile,
) -> Result<PathBuf, OrchestratorError> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(&file.data)
        .map_err(|e| invalid(format!("attachment data: {e}")))?;
    let dir = root.join(super::super::cli_attachments::safe_segment(thread.as_str()));
    let name = super::super::cli_attachments::safe_segment(&file.name);
    let path = dir.join(format!("moved-{}-{name}", uuid::Uuid::new_v4().simple()));
    let io = |e: std::io::Error| OrchestratorError::Store(format!("attachment write: {e}"));
    tokio::fs::create_dir_all(&dir).await.map_err(io)?;
    tokio::fs::write(&path, bytes).await.map_err(io)?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_file_references_are_found_and_folders_skipped() {
        let text = "see [Attached image \"a b.png\" is saved at: /x/a.png] and \
                    [Attached folder \"src\" is saved at: /x/src] [Attached file \"n.txt\"]";
        assert_eq!(
            saved_files(text),
            vec![("a b.png".to_string(), "/x/a.png".to_string())]
        );
    }

    #[test]
    fn parts_are_bounded_and_never_empty() {
        assert_eq!(parts(&[]), vec![0..0]);
        let big = json!({"content": "x".repeat(PART_BYTES / 3)});
        let rows = vec![big.clone(), big.clone(), big];
        assert_eq!(parts(&rows).len(), 2);
    }

    #[test]
    fn an_overlong_row_is_cut_on_a_char_boundary() {
        let row = bounded_row(json!({"content": "é".repeat(THREAD_MOVE_MAX_ROW_BYTES)}));
        assert!(row.to_string().len() <= THREAD_MOVE_MAX_ROW_BYTES);
    }
}
