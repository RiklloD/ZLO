//! "Continue on another computer": a thread carried from one of the
//! owner's backends to another by the desktop app, which reads the export
//! from the source over its own connection and posts it to the target over
//! the other (as configuration sync does). No backend talks to another.
//!
//! The source pages its thread out ([`ThreadMoveExportPage`]: the header on
//! part 0, transcript rows, then one carried file per part); the target
//! takes each page with that header ([`ThreadMoveImportRequest`]),
//! idempotent on the source computer and thread (a part 0 to a thread whose
//! earlier send stopped half way starts that thread over); the source is
//! then marked as moved ([`ThreadMoveDoneRequest`]), keeping every row.

use serde::{Deserialize, Serialize};

use crate::descriptors::ProductSurfaceCommandDescriptor;

/// Most rows one import request carries.
pub const THREAD_MOVE_MAX_ROWS_PER_PART: usize = 2_000;
/// Most bytes of one carried row (its JSON).
pub const THREAD_MOVE_MAX_ROW_BYTES: usize = 256 * 1024;
/// Most bytes of the base64 data of one carried file.
pub const THREAD_MOVE_MAX_FILE_BASE64: usize = 3 * 1024 * 1024;

/// What a thread is, apart from its rows: everything the target needs to
/// recreate it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThreadMoveHeader {
    pub source_thread_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The profile's id (its slug) and name on the source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_name: Option<String>,
    /// The engine the thread ran on (an orchestrator runtime id).
    pub runtime_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// The folder it worked in, home-relative (`$HOME/...` or `~/...`)
    /// where it was under the source's home.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    /// The conversation so far as the first turn on the target reads it.
    pub handoff: String,
    /// Transcript rows the export holds.
    pub rows: u64,
    /// Attachments that travel, one per file part.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
    /// Attachments too large to carry or no longer on the source.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub left_behind: Vec<String>,
}

fn is_zero(v: &u64) -> bool {
    *v == 0
}

fn is_false(v: &bool) -> bool {
    !*v
}

/// One attachment or session file, named in the rows by its source path.
/// Large files travel in chunks (`offset` / `more`); older peers omit those
/// fields and send the whole file in one part.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThreadMoveFile {
    pub name: String,
    /// The text the rows name it by on the source: its path, or for an
    /// upload the source's loop kept, a `zlo-upload:` reference.
    pub path: String,
    /// Its bytes, base64 (or one chunk when `offset` / `more` are set).
    pub data: String,
    /// Relative landing path for session/profile documents and carried
    /// folders (e.g. `.ironclaw/profiles/default/proj/notes.md` or
    /// `folders/src/main.rs`). `None` lands under the thread's attachments.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_rel_path: Option<String>,
    /// Byte offset of this chunk within the file (`0` for the first chunk or
    /// a whole-file transfer).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub offset: u64,
    /// `true` when more chunks of this same file follow in subsequent parts.
    #[serde(default, skip_serializing_if = "is_false")]
    pub more: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThreadMoveExportRequest {
    pub thread_id: String,
    #[serde(default)]
    pub part: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ThreadMoveExportPage {
    /// On part 0 only: the carrier keeps it and sends it with every part.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header: Option<ThreadMoveHeader>,
    /// Position of `rows[0]` in the whole transcript.
    #[serde(default)]
    pub first_row: u64,
    /// Timeline rows, oldest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rows: Vec<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<ThreadMoveFile>,
    /// `None`: this was the last part.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_part: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThreadMoveImportRequest {
    /// The source computer (its environment id) and its name as the owner
    /// knows it.
    pub from_environment_id: String,
    pub from_label: String,
    pub header: ThreadMoveHeader,
    #[serde(default)]
    pub first_row: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rows: Vec<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<ThreadMoveFile>,
    /// The last part: the thread is whole here.
    #[serde(default)]
    pub done: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadMoveImportResponse {
    pub thread_id: String,
    /// The thread was already carried here whole; nothing was written.
    #[serde(default)]
    pub already_here: bool,
    /// What did not come across as it was ("The folder … is not on this
    /// computer; …").
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThreadMoveDoneRequest {
    pub thread_id: String,
    pub to_environment_id: String,
    pub to_label: String,
    pub to_thread_id: String,
}

/// Outputs are the orchestrator's JSON documents: a [`ThreadMoveExportPage`] /
/// [`ThreadMoveImportResponse`], or a correctable `{"ok": false, …}` error.
pub const THREAD_MOVE_EXPORT_COMMAND_ID: &str = "orchestrator.thread_move_export";
pub const THREAD_MOVE_EXPORT_COMMAND: ProductSurfaceCommandDescriptor<
    ThreadMoveExportRequest,
    serde_json::Value,
> = ProductSurfaceCommandDescriptor::new(THREAD_MOVE_EXPORT_COMMAND_ID);
pub const THREAD_MOVE_IMPORT_COMMAND_ID: &str = "orchestrator.thread_move_import";
pub const THREAD_MOVE_IMPORT_COMMAND: ProductSurfaceCommandDescriptor<
    ThreadMoveImportRequest,
    serde_json::Value,
> = ProductSurfaceCommandDescriptor::new(THREAD_MOVE_IMPORT_COMMAND_ID);
pub const THREAD_MOVE_DONE_COMMAND_ID: &str = "orchestrator.thread_move_done";
pub const THREAD_MOVE_DONE_COMMAND: ProductSurfaceCommandDescriptor<
    ThreadMoveDoneRequest,
    serde_json::Value,
> = ProductSurfaceCommandDescriptor::new(THREAD_MOVE_DONE_COMMAND_ID);
