//! "Continue on another computer" (`ironclaw_product_contracts::thread_move`;
//! the engine half is `ironclaw_orchestrator::thread_moves`).
//!
//! - **export** (source): the thread's header (part 0 only), then its
//!   timeline rows in byte-bounded parts, then each carried attachment in a
//!   part of its own — a file a prompt names by path, or an upload the
//!   loop kept, which the rows then name by reference. The rows are the
//!   timeline this backend serves, so a thread that arrived from elsewhere
//!   travels on with its own carried rows.
//! - **import** (target): every part lands on the one thread the engine
//!   keeps per (source computer, source thread); a thread already here whole
//!   is answered as such and nothing is written. Paths are repointed in the
//!   rows' parsed text; the notes ("Continued here from …") go after the
//!   rows when the last part lands.
//! - **done** (source): the thread is marked moved and settled; its rows stay.

use std::path::{Path, PathBuf};

use base64::Engine as _;
use ironclaw_config::HomePathRewrite;
use ironclaw_host_api::ids::{ActivityId, ThreadId};
use ironclaw_orchestrator::error::OrchestratorError;
use ironclaw_orchestrator::model::{ThreadScope, now_ms};
use ironclaw_orchestrator::profiles::ProfileOwner;
use ironclaw_orchestrator::thread_moves::{self, Landing, MAX_CARRIED_ROWS};
use ironclaw_product_contracts::inbox::{InboxAction, InboxMovedTo};
use ironclaw_product_contracts::product_wire::{RebornAttachmentBytes, RebornAttachmentRequest};
use ironclaw_product_contracts::surface::{
    ProductSurfaceCaller, ProductSurfaceError, ProductSurfaceErrorCode, ProductSurfaceErrorKind,
    ProductSurfaceInvokeRequest, ProductSurfaceQueryRequest,
};
use ironclaw_product_contracts::thread_move::*;
use serde_json::{Value, json};

use super::{OrchestratedProductSurface, answer, decode, to_json};
use crate::reborn_services::{ATTACHMENT_READ_COMMAND, TIMELINE_VIEW};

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

/// A user row as the person wrote it: the handoff an arrival put in front
/// of its first message here does not travel on (the carried rows are that
/// conversation).
fn without_arrival_handoff(mut row: Value) -> Value {
    if row["kind"] == "user"
        && let Some(text) = row["content"].as_str()
    {
        let typed = thread_moves::without_arrival_handoff(text);
        if typed.len() != text.len() {
            row["content"] = json!(typed);
        }
    }
    row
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

/// Where a carried file's bytes are on the source.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Origin {
    /// A file on disk a prompt names by path.
    Path,
    /// An upload IronClaw's own loop keeps (a row's `attachments`), read
    /// back through the attachment surface.
    Upload {
        thread: String,
        message: String,
        attachment: String,
    },
}

/// One attachment that travels: its name, the text the rows name it by
/// (its path, or [`UPLOAD_REF`] plus its ids for an upload), and where
/// its bytes are.
#[derive(Debug, Clone, PartialEq, Eq)]
struct CarriedFile {
    name: String,
    named_by: String,
    origin: Origin,
}

struct Carried {
    files: Vec<CarriedFile>,
    left_behind: Vec<String>,
}

/// How rows name an upload on its way (the target's landed path replaces
/// it): unique per thread, message and attachment.
const UPLOAD_REF: &str = "zlo-upload:";
/// The content of a message that is only attachments (the web UI's).
const ATTACHMENTS_ONLY: &str = "__ironclaw_attachments_only_v1__";

/// An upload a row keeps becomes a file the rows name by reference: the
/// row's `attachments` go, and its text names each one that travels
/// (where the loop's own `[Attached …]` marker sat, or after the text);
/// one that does not travel is left behind. A target serves no upload of
/// another computer's storage, so no row keeps one.
fn uploads_as_references(row: &mut Value, thread: &str, plan: &mut Carried, budget: &mut Budget) {
    let Some(Value::Array(attachments)) = row.get_mut("attachments").map(Value::take) else {
        return;
    };
    if let Some(map) = row.as_object_mut() {
        map.remove("attachments");
    }
    let mut text = row["content"].as_str().unwrap_or_default().to_string();
    if text == ATTACHMENTS_ONLY {
        text.clear();
    }
    let message = row["message_id"].as_str().unwrap_or_default().to_string();
    let thread = row["thread_id"].as_str().unwrap_or(thread).to_string();
    for attachment in attachments {
        let name = attachment["filename"]
            .as_str()
            .filter(|n| !n.is_empty())
            .unwrap_or("attachment")
            .to_string();
        let mime = attachment["mime_type"].as_str().unwrap_or_default();
        let id = attachment["id"].as_str().unwrap_or_default().to_string();
        let size = attachment["size_bytes"].as_u64();
        let landed = attachment["storage_key"].as_str().is_some();
        let inline = super::super::cli_attachments::reference(&name, mime, None);
        let travels = landed && !message.is_empty() && size.is_some_and(|n| budget.take(n));
        let named_by = format!("{UPLOAD_REF}{thread}/{message}/{id}");
        let shown = if travels {
            super::super::cli_attachments::reference(&name, mime, Some(Path::new(&named_by)))
        } else {
            // Named without a path: the text still says a file was here,
            // and no card offers what this computer cannot open.
            inline.clone()
        };
        if text.contains(&inline) {
            text = text.replacen(&inline, &shown, 1);
        } else {
            if !text.is_empty() {
                text.push_str("\n\n");
            }
            text.push_str(&shown);
        }
        if !travels {
            plan.left_behind.push(name);
            continue;
        }
        plan.files.push(CarriedFile {
            name,
            named_by,
            origin: Origin::Upload {
                thread: thread.clone(),
                message: message.clone(),
                attachment: id,
            },
        });
    }
    row["content"] = json!(text.trim());
}

/// What the carried files may still take: count and bytes together.
struct Budget {
    files: usize,
    bytes: u64,
}

impl Budget {
    fn new() -> Self {
        Self {
            files: FILES_MAX,
            bytes: FILES_TOTAL_MAX,
        }
    }

    /// Room for a file of `size` bytes: taken, or `false`.
    fn take(&mut self, size: u64) -> bool {
        if size > FILE_MAX || size > self.bytes || self.files == 0 {
            return false;
        }
        self.bytes -= size;
        self.files -= 1;
        true
    }
}

/// The attachments the rows name, split into what travels and what stays;
/// uploads in `rows` are turned into references on the way
/// ([`uploads_as_references`]).
async fn carried_files(rows: &mut [Value], thread: &str) -> Carried {
    let mut plan = Carried {
        files: Vec::new(),
        left_behind: Vec::new(),
    };
    let mut budget = Budget::new();
    for row in rows.iter_mut().filter(|r| r["kind"] == "user") {
        uploads_as_references(row, thread, &mut plan, &mut budget);
        let named = saved_files(row["content"].as_str().unwrap_or_default());
        for (i, (name, path)) in named.iter().enumerate() {
            // A path named twice in one row is one file (its every
            // reference is rewritten below).
            if plan.files.iter().any(|f| &f.named_by == path)
                || named.iter().take(i).any(|(_, seen)| seen == path)
            {
                continue;
            }
            let size = match tokio::fs::metadata(path).await {
                Ok(meta) if meta.is_file() => Some(meta.len()),
                // silent-ok: a file gone from the source is reported as left behind
                _ => None,
            };
            if size.is_some_and(|n| budget.take(n)) {
                plan.files.push(CarriedFile {
                    name: name.clone(),
                    named_by: path.clone(),
                    origin: Origin::Path,
                });
            } else {
                // Its path names nothing on the target: named without one,
                // wherever the row names it.
                let text = row["content"].as_str().unwrap_or_default();
                let unpathed = text.replace(&format!("{SAVED_AT}{path}]"), "]");
                row["content"] = json!(unpathed);
                plan.left_behind.push(name.clone());
            }
        }
    }
    plan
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
        let mut rows: Vec<Value> = pages
            .into_iter()
            .rev()
            .flatten()
            .map(without_arrival_handoff)
            .map(bounded_row)
            .collect();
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
        // Part 0 decides whether the thread may go; later parts follow it.
        let header = if req.part == 0 {
            Some(self.engine.move_header(&thread).await?)
        } else {
            None
        };
        let mut rows = self.all_rows(caller, &thread.thread_id, scope).await?;
        let carried = carried_files(&mut rows, thread.thread_id.as_str()).await;
        let home = self.home()?.user_home().display().to_string();
        let header = header.map(|mut header| {
            header.folder = header.folder.map(|folder| {
                HomePathRewrite::to_tokens("", &home)
                    .rewrite(&folder)
                    .unwrap_or(folder)
            });
            header.rows = rows.len() as u64;
            header.files = carried.files.iter().map(|f| f.name.clone()).collect();
            header.left_behind = carried.left_behind.clone();
            header
        });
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
        let file = carried
            .files
            .get(part - ranges.len())
            .cloned()
            .ok_or_else(|| invalid(format!("this thread has {total} parts")))?;
        let bytes = self
            .file_bytes(caller, &file.origin, &file.named_by)
            .await?;
        Ok(ThreadMoveExportPage {
            header,
            first_row: rows.len() as u64,
            rows: Vec::new(),
            file: Some(ThreadMoveFile {
                name: file.name,
                path: file.named_by,
                data: base64::engine::general_purpose::STANDARD.encode(bytes),
            }),
            next_part,
        })
    }

    /// A carried file's bytes: off disk, or an upload read back through the
    /// attachment surface as the person's own client reads it.
    async fn file_bytes(
        &self,
        caller: &ProductSurfaceCaller,
        origin: &Origin,
        path: &str,
    ) -> Result<Vec<u8>, OrchestratorError> {
        let Origin::Upload {
            thread,
            message,
            attachment,
        } = origin
        else {
            return tokio::fs::read(path)
                .await
                .map_err(|e| OrchestratorError::Store(format!("attachment read: {e}")));
        };
        let request = ProductSurfaceInvokeRequest {
            operation_id: ATTACHMENT_READ_COMMAND
                .capability_id()
                .map_err(|e| OrchestratorError::Store(format!("attachment read: {e}")))?,
            input: serde_json::to_value(RebornAttachmentRequest {
                thread_id: thread.clone(),
                message_id: message.clone(),
                attachment_id: attachment.clone(),
            })
            .map_err(|e| OrchestratorError::Store(format!("attachment read: {e}")))?,
            activity_id: ActivityId::new(),
        };
        let response = self
            .inner
            .invoke(caller.clone(), request)
            .await
            .map_err(|e| OrchestratorError::Store(format!("attachment read: {e}")))?;
        let read: RebornAttachmentBytes = serde_json::from_value(response.output)
            .map_err(|e| OrchestratorError::Store(format!("attachment read: {e}")))?;
        Ok(read.bytes)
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
        // Part 0 of a send (rows from the start, no file) starts over a
        // thread an earlier send left half way.
        let restart = req.first_row == 0 && req.file.is_none();
        let arrived = self
            .engine
            .arrive(
                scope,
                &req.from_environment_id,
                label,
                &req.header,
                landing,
                restart,
            )
            .await?;
        let thread = arrived.thread_id.clone();
        if arrived.existing && arrived.complete {
            return Ok(ThreadMoveImportResponse {
                thread_id: thread.to_string(),
                already_here: true,
                notes: Vec::new(),
            });
        }
        let store = self.engine.store();
        store
            .put_carried_rows(&thread, req.first_row, &rows)
            .await?;
        if let Some(file) = req.file {
            let landed = land_file(&home.attachments(), &thread, &file).await?;
            store
                .repoint_carried_rows(&thread, &file.path, &landed.display().to_string())
                .await?;
        }
        if req.done {
            // Where it came from and what stayed, after every carried row.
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
            let end = store.carried_count(&thread).await?;
            store.put_carried_rows(&thread, end, &notes).await?;
            store.complete_arrival(&thread).await?;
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
        // Its background work here (a CLI thread's idle compaction) ends.
        if let Some(external) = self.external(&thread.thread_id, scope).await {
            super::soft("move cleanup", self.engine.forget_external(&external).await);
        }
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

/// The person's send to a moved thread, refused: 409 with `field`
/// `thread_moved` (the client names the computer from the thread's
/// `moved_to`); any other failure stays a sanitized 5xx.
pub(super) fn refusal(error: OrchestratorError) -> ProductSurfaceError {
    if error.code() != "thread_moved" {
        return ProductSurfaceError::internal_from(error);
    }
    ProductSurfaceError {
        field: Some("thread_moved".to_string()),
        ..ProductSurfaceError::from_status_kind(
            ProductSurfaceErrorCode::Conflict,
            ProductSurfaceErrorKind::Conflict,
            409,
            false,
        )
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
    // `safe_name` keeps the extension, so the chip opens it and CLI
    // engines read it.
    let name = super::super::cli_attachments::safe_name(&file.name);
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

    /// A file that stays behind loses its path wherever the row names it:
    /// a path named twice is stripped twice and left behind once.
    #[tokio::test]
    async fn a_path_named_twice_is_stripped_everywhere() {
        let gone = "/no/such/dir/shot.png";
        let reference = format!("[Attached image \"shot.png\"{SAVED_AT}{gone}]");
        let mut rows = vec![json!({
            "kind": "user",
            "content": format!("{reference} and again {reference}"),
        })];
        let plan = carried_files(&mut rows, "t").await;
        let text = rows[0]["content"].as_str().unwrap_or_default();
        assert!(!text.contains(gone), "{text}");
        assert_eq!(
            text.matches("[Attached image \"shot.png\"]").count(),
            2,
            "{text}"
        );
        assert_eq!(plan.left_behind, vec!["shot.png".to_string()]);
        assert!(plan.files.is_empty());
    }
}
