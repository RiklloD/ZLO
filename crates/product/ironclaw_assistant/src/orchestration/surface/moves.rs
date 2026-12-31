//! "Continue on another computer" (`ironclaw_product_contracts::thread_move`;
//! the engine half is `ironclaw_orchestrator::thread_moves`).
//!
//! - **export** (source): the thread's header (part 0 only), then its
//!   timeline rows in byte-bounded parts, then each carried attachment in a
//!   part of its own — a file a prompt names by path, or an upload the
//!   loop kept, which the rows then name by reference. The rows are the
//!   timeline this backend serves, so a thread that arrived from elsewhere
//!   travels on with its own carried rows. Part 0 freezes the plan (rows,
//!   files, their parts) in a [`MoveSession`] and holds the thread in the
//!   durable move journal (`thread_moves`: the fence outlives a restart);
//!   later parts are served from it, files by offset, each with its
//!   SHA-256. [`THREAD_MOVE_ABORT_PART`] drops it, and
//!   [`THREAD_MOVE_NOT_LANDED_PART`] also frees a thread whose last part left.
//!   A repository folder's git state rides in the header and its binary
//!   patch as one more carried file.
//! - **import** (target): every part lands on the one thread the engine
//!   keeps per (source computer, source thread); a thread already here whole
//!   is answered as such and nothing is written. Paths are repointed in the
//!   rows' parsed text once the landed file matches its SHA-256; the notes
//!   ("Continued here from …", where its git work is) go after the rows
//!   when the last part lands.
//! - **done** (source): the thread is marked moved (journal first, so a
//!   crash mid-way still closes it) and settled; its rows stay.

use std::collections::{BTreeSet, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use base64::Engine as _;
use ironclaw_config::HomePathRewrite;
use ironclaw_host_api::ids::{ActivityId, ThreadId};
use ironclaw_orchestrator::error::OrchestratorError;
use ironclaw_orchestrator::model::ThreadRecord;
use ironclaw_orchestrator::model::{ThreadScope, now_ms};
use ironclaw_orchestrator::profiles::ProfileOwner;
use ironclaw_orchestrator::thread_moves::{self, Landing, MAX_CARRIED_ROWS, MOVE_HOLD_TTL};
use ironclaw_product_contracts::inbox::{InboxAction, InboxMovedTo};
use ironclaw_product_contracts::mission::MissionHintKind;
use ironclaw_product_contracts::product_wire::{RebornAttachmentBytes, RebornAttachmentRequest};
use ironclaw_product_contracts::surface::{
    ProductSurfaceCaller, ProductSurfaceError, ProductSurfaceErrorCode, ProductSurfaceErrorKind,
    ProductSurfaceInvokeRequest, ProductSurfaceQueryRequest,
};
use ironclaw_product_contracts::thread_move::*;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

use super::super::cli_attachments::{SAVED_AT, saved_files, saved_folders};
use super::{OrchestratedProductSurface, answer, decode, to_json};
use crate::reborn_services::{ATTACHMENT_READ_COMMAND, TIMELINE_VIEW};

/// Bytes of rows one export part carries (well under the import body limit).
const PART_BYTES: usize = 1536 * 1024;
/// Raw bytes carried per file chunk (2 MiB raw -> ~2.67 MiB base64, safely
/// under `THREAD_MOVE_MAX_FILE_BASE64` and the 4 MiB route body limit).
const CHUNK_RAW_BYTES: usize = 2 * 1024 * 1024;
/// Largest single file carried (chunked in [`CHUNK_RAW_BYTES`] parts).
const FILE_MAX: u64 = 25 * 1024 * 1024;
/// Files one thread carries, and their bytes together.
const FILES_MAX: usize = 256;
const FILES_TOTAL_MAX: u64 = 100 * 1024 * 1024;
/// Deepest subdirectory walk when carrying a session or attached folder.
const FOLDER_WALK_MAX_DEPTH: usize = 6;
const TIMELINE_PAGES_MAX: usize = 200;
const LABEL_MAX: usize = 200;
const HANDOFF_MAX: usize = 256 * 1024;
/// The workspace patch's `named_by` (no row names it).
const WORKSPACE_PATCH_REF: &str = "zlo-workspace-patch:";
/// Sends one backend serves at once (each holds its frozen plan).
const SESSIONS_MAX: usize = 4;

/// Home-relative prefixes whose session files land at the matching path
/// under the target computer's home directory.
const HOME_MIRROR_PREFIXES: &[&str] = &[
    ".ironclaw/profiles/",
    ".zlo/profiles/",
    ".ironclaw/workspace/",
    ".zlo/workspace/",
];

/// Directory names never walked when carrying a session or attached folder.
const SKIP_DIR_NAMES: &[&str] = &[
    ".git",
    "node_modules",
    "target",
    ".venv",
    "venv",
    "__pycache__",
    ".next",
    "dist",
    "build",
    ".cache",
    ".ssh",
    ".gnupg",
    ".aws",
];

fn invalid(reason: impl Into<String>) -> OrchestratorError {
    OrchestratorError::invalid(reason)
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
    /// Bytes the plan already holds (the folder's git patch).
    Bytes(Arc<Vec<u8>>),
}

/// One attachment or session file that travels: its name, the text the rows
/// name it by (its source path, or [`UPLOAD_REF`] plus its ids for an upload),
/// optional target relative path, total byte size, and where its bytes are.
#[derive(Debug, Clone, PartialEq, Eq)]
struct CarriedFile {
    name: String,
    named_by: String,
    target_rel_path: Option<String>,
    size: u64,
    origin: Origin,
    /// Only a session folder's walk found it (no row names it): if it
    /// changes or goes mid-send it stays behind, not the whole move.
    walked: bool,
}

impl CarriedFile {
    fn chunk_count(&self) -> usize {
        usize::try_from(self.size.div_ceil(CHUNK_RAW_BYTES as u64).max(1)).unwrap_or(1)
    }
}

/// One chunked file part mapped from an export `part` index.
#[derive(Debug, Clone, PartialEq, Eq)]
struct FileChunk {
    file_index: usize,
    offset: u64,
    more: bool,
}

fn file_chunks(files: &[CarriedFile]) -> Vec<FileChunk> {
    let mut out = Vec::new();
    for (file_index, file) in files.iter().enumerate() {
        let count = file.chunk_count();
        for chunk in 0..count {
            let offset = (chunk as u64).saturating_mul(CHUNK_RAW_BYTES as u64);
            let more = chunk + 1 < count;
            out.push(FileChunk {
                file_index,
                offset,
                more,
            });
        }
    }
    out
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
            target_rel_path: None,
            size: size.unwrap_or(0),
            origin: Origin::Upload {
                thread: thread.clone(),
                message: message.clone(),
                attachment: id,
            },
            walked: false,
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

/// Files that must never leave a machine (credentials, keys, databases,
/// backend state). Excluded directory segments are checked relative to
/// `user_home` when `path` sits inside it, so an ancestor above `user_home`
/// (such as a temp root under `~/.cache`) does not block files inside home.
fn is_sensitive_or_excluded_file(path: &Path, user_home: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return true;
    };
    let lower = name.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "webui-token"
            | "providers.json"
            | "providers.json.lock"
            | "config.toml"
            | "config.toml.lock"
            | ".env"
            | "id_rsa"
            | "id_ed25519"
            | "id_ecdsa"
            | "authorized_keys"
            | "known_hosts"
    ) || lower.starts_with(".env.")
        || lower.ends_with(".db")
        || lower.ends_with(".db-wal")
        || lower.ends_with(".db-shm")
        || lower.ends_with(".sqlite")
        || lower.ends_with(".sqlite3")
        || lower.ends_with(".pem")
        || lower.ends_with(".key")
        || lower.ends_with(".p12")
        || lower.contains("secrets-master-key")
    {
        return true;
    }
    let checked = path.strip_prefix(user_home).unwrap_or(path);
    for component in checked.components() {
        if let Component::Normal(seg) = component
            && let Some(s) = seg.to_str()
            && SKIP_DIR_NAMES.contains(&s)
        {
            return true;
        }
    }
    false
}

/// If `path` is under one of [`HOME_MIRROR_PREFIXES`] inside `user_home`,
/// return that normalized forward-slash relative path (e.g.
/// `.ironclaw/profiles/default/zurich-flats/SHORTLIST.md`).
fn home_mirror_rel(path: &Path, user_home: &Path) -> Option<String> {
    let rel = path.strip_prefix(user_home).ok()?;
    let rel_str = rel_to_forward_slash(rel)?;
    if HOME_MIRROR_PREFIXES
        .iter()
        .any(|prefix| rel_str.starts_with(prefix))
    {
        Some(rel_str)
    } else {
        None
    }
}

/// If `path` is inside a profile or workspace subdirectory (e.g.
/// `<home>/.ironclaw/profiles/default/zurich-flats/SHORTLIST.md`), return
/// that session subdirectory (`<home>/.ironclaw/profiles/default/zurich-flats`)
/// so sibling session documents travel together.
fn profile_session_subdir(path: &Path, user_home: &Path) -> Option<PathBuf> {
    let rel = path.strip_prefix(user_home).ok()?;
    let parts: Vec<&str> = rel
        .components()
        .filter_map(|c| match c {
            Component::Normal(s) => s.to_str(),
            _ => None,
        })
        .collect();
    match parts.as_slice() {
        // `.ironclaw/profiles/<profile>/<subdir>[/...]`
        [
            root @ (".ironclaw" | ".zlo"),
            "profiles",
            profile,
            subdir,
            ..,
        ] => {
            let candidate = user_home
                .join(root)
                .join("profiles")
                .join(profile)
                .join(subdir);
            Some(candidate)
        }
        // `.ironclaw/workspace/<subdir>[/...]`
        [root @ (".ironclaw" | ".zlo"), "workspace", subdir, ..] => {
            let candidate = user_home.join(root).join("workspace").join(subdir);
            Some(candidate)
        }
        _ => None,
    }
}

/// Whether an explicitly referenced file path in the conversation is in a
/// safe user/session location to carry across computers.
fn is_carriable_session_path(path: &Path, user_home: &Path) -> bool {
    if is_sensitive_or_excluded_file(path, user_home) {
        return false;
    }
    if home_mirror_rel(path, user_home).is_some() {
        return true;
    }
    if let Ok(rel) = path.strip_prefix(user_home) {
        let Some(rel_str) = rel_to_forward_slash(rel) else {
            return false;
        };
        return rel_str.starts_with(".ironclaw/attachments/")
            || rel_str.starts_with(".zlo/attachments/")
            || rel_str.starts_with("Desktop/")
            || rel_str.starts_with("Documents/")
            || rel_str.starts_with("Downloads/");
    }
    path.starts_with("/tmp/")
}

fn rel_to_forward_slash(rel: &Path) -> Option<String> {
    let mut segs = Vec::new();
    for c in rel.components() {
        match c {
            Component::Normal(s) => segs.push(s.to_str()?.to_string()),
            _ => return None,
        }
    }
    if segs.is_empty() {
        return None;
    }
    Some(segs.join("/"))
}

/// Whether `path` is one of Windows, from whichever computer it was written on.
fn is_drive_path(path: &str) -> bool {
    matches!(path.as_bytes(), [drive, b':', b'\\' | b'/', ..] if drive.is_ascii_alphabetic())
}

/// `path` without `rel` at its end. `rel` has `/` between its parts, and
/// `path` may be of Windows.
fn without_rel<'a>(path: &'a str, rel: &str) -> Option<&'a str> {
    let ends = if is_drive_path(path) {
        path.replace('\\', "/").ends_with(rel)
    } else {
        path.ends_with(rel)
    };
    // One byte stands for the other, so the lengths are the same.
    ends.then(|| path.get(..path.len() - rel.len()))?
}

/// The folder of a file that another computer named.
fn folder_of(path: &str) -> Option<&str> {
    let ends = |c: char| c == '/' || (c == '\\' && is_drive_path(path));
    path.rsplit_once(ends).map(|(folder, _)| folder)
}

/// Extract candidate absolute and `~/` filesystem paths mentioned in `text`.
/// Quoted paths (`"..."`, `'...'`, `` `...` ``) may contain spaces (e.g.
/// `Pasted image.png`, `My Report.pdf`); unquoted prose paths stop at spaces.
fn extract_mentioned_paths(text: &str, user_home: &Path) -> Vec<PathBuf> {
    let home_str = user_home.display().to_string();
    let mut found = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let prev = if i > 0 { Some(bytes[i - 1]) } else { None };
        let is_delim = prev.is_none()
            || matches!(
                prev,
                Some(
                    b' ' | b'\t' | b'\n' | b'\r' | b'"' | b'\'' | b'`' | b'(' | b'[' | b':' | b'='
                )
            );
        let is_abs = bytes[i] == b'/' && is_delim;
        let is_tilde = bytes[i] == b'~' && bytes.get(i + 1) == Some(&b'/') && is_delim;
        let is_drive = cfg!(windows)
            && is_delim
            && bytes[i].is_ascii()
            && text.get(i..).is_some_and(is_drive_path);
        if !is_abs && !is_tilde && !is_drive {
            i += 1;
            continue;
        }
        let quote = match prev {
            Some(q @ (b'"' | b'\'' | b'`')) => Some(q),
            _ => None,
        };
        let start = i;
        let mut end = i;
        while end < bytes.len() {
            let b = bytes[end];
            if let Some(q) = quote {
                if b == q || matches!(b, b'\n' | b'\r' | b'\t') {
                    break;
                }
            } else if matches!(
                b,
                b'\n'
                    | b'\r'
                    | b'\t'
                    | b'"'
                    | b'\''
                    | b'`'
                    | b')'
                    | b']'
                    | b'>'
                    | b';'
                    | b','
                    | b' '
            ) {
                break;
            }
            end += 1;
        }
        let raw = text[start..end].trim_end_matches(['.', ':', '*']);
        if raw.len() > 2 && !raw.starts_with("//") {
            let candidate = if let Some(rest) = raw.strip_prefix("~/") {
                format!("{home_str}/{rest}")
            } else if is_drive {
                // A string inside JSON doubles them, and `/` serves as well.
                raw.replace(r"\\", r"\").replace('/', r"\")
            } else {
                raw.to_string()
            };
            // Only keep paths under the user's home or /tmp (not URL paths like `/api/v1`).
            if candidate.starts_with(&home_str) || candidate.starts_with("/tmp/") {
                found.push(PathBuf::from(candidate));
            }
        }
        i = end.max(i + 1);
    }
    found
}

/// Walk a directory deterministically (sorted, bounded depth, no symlinks,
/// skipping excluded dirs and sensitive files) and return regular files with
/// their sizes.
async fn walk_dir_files(root: &Path, user_home: &Path, max_depth: usize) -> Vec<(PathBuf, u64)> {
    let mut out = Vec::new();
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        let Ok(mut entries) = tokio::fs::read_dir(&dir).await else {
            continue;
        };
        let mut children = Vec::new();
        while let Ok(Some(entry)) = entries.next_entry().await {
            children.push(entry.path());
        }
        children.sort();
        for path in children {
            let Ok(meta) = tokio::fs::symlink_metadata(&path).await else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_dir() {
                if depth < max_depth
                    && path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|name| !SKIP_DIR_NAMES.contains(&name))
                {
                    stack.push((path, depth + 1));
                }
            } else if meta.is_file() && !is_sensitive_or_excluded_file(&path, user_home) {
                out.push((path, meta.len()));
            }
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// The attachments and session files the rows name, split into what travels
/// and what stays; uploads in `rows` are turned into references on the way
/// ([`uploads_as_references`]).
async fn carried_files(rows: &mut [Value], thread: &str, user_home: &Path) -> Carried {
    let mut plan = Carried {
        files: Vec::new(),
        left_behind: Vec::new(),
    };
    let mut budget = Budget::new();
    let mut seen_paths: HashSet<String> = HashSet::new();

    // 1. User uploads, explicitly attached files, and explicitly attached folders.
    let mut attached_folders: Vec<(String, PathBuf)> = Vec::new();
    for row in rows.iter_mut().filter(|r| r["kind"] == "user") {
        uploads_as_references(row, thread, &mut plan, &mut budget);
        let content = row["content"].as_str().unwrap_or_default().to_string();
        for (name, path) in saved_folders(&content) {
            attached_folders.push((name, PathBuf::from(path)));
        }
        let named = saved_files(&content);
        for (i, (name, path)) in named.iter().enumerate() {
            if plan.files.iter().any(|f| &f.named_by == path)
                || named.iter().take(i).any(|(_, seen)| seen == path)
            {
                continue;
            }
            let size = match tokio::fs::symlink_metadata(path).await {
                Ok(meta) if meta.is_file() && !meta.file_type().is_symlink() => Some(meta.len()),
                // silent-ok: a file gone from the source is reported as left behind
                _ => None,
            };
            if let Some(size) = size.filter(|&n| budget.take(n)) {
                let target_rel_path = home_mirror_rel(Path::new(path), user_home);
                seen_paths.insert(path.clone());
                plan.files.push(CarriedFile {
                    name: name.clone(),
                    named_by: path.clone(),
                    target_rel_path,
                    size,
                    origin: Origin::Path,
                    walked: false,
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

    // 2. Files inside explicitly attached folders (`[Attached folder ... is saved at: /path]`).
    for (folder_name, folder_path) in attached_folders {
        let Ok(meta) = tokio::fs::symlink_metadata(&folder_path).await else {
            continue;
        };
        if !meta.is_dir() || meta.file_type().is_symlink() {
            continue;
        }
        let safe_folder = super::super::cli_attachments::safe_segment(&folder_name);
        for (file_path, size) in
            walk_dir_files(&folder_path, user_home, FOLDER_WALK_MAX_DEPTH).await
        {
            let path_str = file_path.display().to_string();
            if seen_paths.contains(&path_str) {
                continue;
            }
            let Some(rel) = file_path
                .strip_prefix(&folder_path)
                .ok()
                .and_then(rel_to_forward_slash)
            else {
                continue;
            };
            let name = file_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("file")
                .to_string();
            if budget.take(size) {
                seen_paths.insert(path_str.clone());
                let target_rel_path = home_mirror_rel(&file_path, user_home)
                    .or_else(|| Some(format!("folders/{safe_folder}/{rel}")));
                plan.files.push(CarriedFile {
                    name,
                    named_by: path_str,
                    target_rel_path,
                    size,
                    origin: Origin::Path,
                    walked: false,
                });
            } else {
                plan.left_behind.push(format!("{folder_name}/{rel}"));
            }
        }
    }

    // 3. Session documents & profile/workspace directories referenced anywhere
    //    in the conversation timeline (user, assistant, tool rows).
    let mut mentioned_files: BTreeSet<PathBuf> = BTreeSet::new();
    let mut session_dirs: BTreeSet<PathBuf> = BTreeSet::new();
    for row in rows.iter() {
        let Some(text) = row["content"].as_str() else {
            continue;
        };
        for path in extract_mentioned_paths(text, user_home) {
            if let Some(subdir) = profile_session_subdir(&path, user_home) {
                session_dirs.insert(subdir);
            }
            if is_carriable_session_path(&path, user_home) {
                mentioned_files.insert(path);
            }
        }
    }

    // Walk discovered profile/workspace session directories first so all sibling
    // files (e.g. geocache.json, backups, HTML, CSVs) come across together.
    for dir in session_dirs {
        let Ok(meta) = tokio::fs::symlink_metadata(&dir).await else {
            continue;
        };
        if !meta.is_dir() || meta.file_type().is_symlink() {
            continue;
        }
        for (file_path, size) in walk_dir_files(&dir, user_home, FOLDER_WALK_MAX_DEPTH).await {
            let path_str = file_path.display().to_string();
            if seen_paths.contains(&path_str) {
                continue;
            }
            let name = file_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("file")
                .to_string();
            if budget.take(size) {
                seen_paths.insert(path_str.clone());
                let target_rel_path = home_mirror_rel(&file_path, user_home);
                plan.files.push(CarriedFile {
                    name,
                    named_by: path_str,
                    target_rel_path,
                    size,
                    origin: Origin::Path,
                    walked: !mentioned_files.contains(&file_path),
                });
            } else {
                plan.left_behind.push(name);
            }
        }
    }

    // Any remaining explicitly mentioned regular files (e.g. ~/Documents/foo.pdf,
    // /tmp/report.csv, or a file directly in ~/.ironclaw/profiles/default/).
    for file_path in mentioned_files {
        let path_str = file_path.display().to_string();
        if seen_paths.contains(&path_str) {
            continue;
        }
        let Ok(meta) = tokio::fs::symlink_metadata(&file_path).await else {
            continue;
        };
        if !meta.is_file() || meta.file_type().is_symlink() {
            continue;
        }
        let size = meta.len();
        let name = file_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("file")
            .to_string();
        if budget.take(size) {
            seen_paths.insert(path_str.clone());
            let target_rel_path = home_mirror_rel(&file_path, user_home);
            plan.files.push(CarriedFile {
                name,
                named_by: path_str,
                target_rel_path,
                size,
                origin: Origin::Path,
                walked: false,
            });
        } else {
            plan.left_behind.push(name);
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
                let done = req.done;
                let landed = self.move_import(req, scope).await;
                let whole = landed.as_ref().is_ok_and(|l| done || l.already_here);
                let value = answer(landed.and_then(to_json))?;
                self.inbox_hints.notify_caller(caller, None);
                // The garden reads its map again only when told to.
                if whole {
                    let thread = value["thread_id"].as_str().map(str::to_string);
                    self.mission_hints
                        .notify_caller(caller, MissionHintKind::Structure, thread);
                }
                Ok(value)
            }
            _ => {
                let req: ThreadMoveDoneRequest = decode(input)?;
                let thread_id = req.thread_id.clone();
                let left = self.move_done(req, scope).await;
                let gone = left.is_ok();
                let value = answer(left)?;
                self.inbox_hints
                    .notify_caller(caller, Some(thread_id.clone()));
                if gone {
                    self.mission_hints.notify_caller(
                        caller,
                        MissionHintKind::Structure,
                        Some(thread_id),
                    );
                }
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
        let key = thread.thread_id.as_str().to_string();
        if matches!(
            req.part,
            THREAD_MOVE_ABORT_PART | THREAD_MOVE_NOT_LANDED_PART
        ) {
            sessions().remove(&key);
            let store = self.engine.store();
            if req.part == THREAD_MOVE_NOT_LANDED_PART {
                store.release_move(&thread.thread_id, now_ms()).await?;
            } else {
                store.abort_move(&thread.thread_id, now_ms()).await?;
            }
            return Ok(ThreadMoveExportPage {
                header: None,
                first_row: 0,
                rows: Vec::new(),
                file: None,
                next_part: None,
            });
        }
        let header = if req.part == 0 {
            let store = self.engine.store();
            store
                .begin_move(
                    &thread.thread_id,
                    req.to_environment_id.as_deref(),
                    now_ms(),
                )
                .await?;
            let mut header = match self.engine.move_header(&thread).await {
                Ok(h) => h,
                Err(error) => {
                    self.release_move(&thread.thread_id).await;
                    return Err(error);
                }
            };
            match self.plan_move(caller, &thread, scope, &mut header).await {
                Ok(session) => {
                    for old in insert_session(&key, session, MOVE_HOLD_TTL, SESSIONS_MAX) {
                        if let Ok(tid) = ThreadId::new(old) {
                            self.release_move(&tid).await;
                        }
                    }
                }
                Err(error) => {
                    self.release_move(&thread.thread_id).await;
                    return Err(error);
                }
            }
            Some(header)
        } else {
            None
        };
        self.export_part(caller, &thread, &key, req.part, header)
            .await
    }

    /// A send's plan is gone (not the abort part): its hold goes unless its
    /// last part left. A failed write only leaves the lease to run out.
    async fn release_move(&self, thread: &ThreadId) {
        let released = self.engine.store().abort_move(thread, now_ms()).await;
        super::soft("move release", released);
    }

    /// What part 0 freezes: every row, the files they name (and the
    /// folder's git patch), and the parts they make.
    async fn plan_move(
        &self,
        caller: &ProductSurfaceCaller,
        thread: &ThreadRecord,
        scope: &ThreadScope,
        header: &mut ThreadMoveHeader,
    ) -> Result<MoveSession, OrchestratorError> {
        let home = self.home()?;
        let user_home = home.user_home();
        let mut rows = self.all_rows(caller, &thread.thread_id, scope).await?;
        let mut carried = carried_files(&mut rows, thread.thread_id.as_str(), user_home).await;
        let home_str = user_home.display().to_string();
        header.folder = header.folder.take().map(|folder| {
            HomePathRewrite::to_tokens("", &home_str)
                .rewrite(&folder)
                .unwrap_or(folder)
        });
        header.rows = rows.len() as u64;
        header.files = carried.files.iter().map(|f| f.name.clone()).collect();
        header.left_behind = carried.left_behind.clone();
        if let Some(workspace) = header.workspace.as_mut() {
            let patch = workspace["patch"].take();
            if let Some(encoded) = patch.as_str().filter(|p| !p.is_empty()) {
                match base64::engine::general_purpose::STANDARD.decode(encoded) {
                    Ok(bytes) => {
                        let named_by = format!("{WORKSPACE_PATCH_REF}{}", thread.thread_id);
                        workspace["patch_file"] = json!(named_by);
                        carried.files.push(CarriedFile {
                            name: "workspace.patch".into(),
                            named_by,
                            target_rel_path: None,
                            size: bytes.len() as u64,
                            origin: Origin::Bytes(Arc::new(bytes)),
                            walked: false,
                        });
                    }
                    Err(error) => {
                        tracing::debug!(%error, "thread move: workspace patch unreadable");
                        workspace["omitted"] = json!("unreadable");
                    }
                }
            }
        }
        let ranges = parts(&rows);
        let chunks = file_chunks(&carried.files);
        Ok(MoveSession {
            hashes: vec![None; carried.files.len()],
            rows: Arc::new(rows),
            ranges,
            files: carried.files,
            chunks,
            upload: None,
            source_updated_at: thread.updated_at,
            touched: Instant::now(),
        })
    }

    /// Part `part` of the send frozen under `key`.
    async fn export_part(
        &self,
        caller: &ProductSurfaceCaller,
        thread: &ThreadRecord,
        key: &str,
        part: u32,
        header: Option<ThreadMoveHeader>,
    ) -> Result<ThreadMoveExportPage, OrchestratorError> {
        let expired = || {
            OrchestratorError::request(
                "move_expired",
                "This send stopped on this computer (it waited too long, or the computer \
                 restarted). Send the thread again.",
            )
        };
        if evict_if_stale(key, thread.updated_at, MOVE_HOLD_TTL) {
            self.release_move(&thread.thread_id).await;
            return Err(expired());
        }
        let index = part as usize;
        let total = sessions().get(key).map(|s| s.ranges.len() + s.chunks.len());
        let total = total.ok_or_else(expired)?;
        let next_part = (index + 1 < total).then(|| part + 1);
        // In the journal before the part leaves: once the last one is out,
        // the target may hold the whole thread and no lease ends the hold.
        let store = self.engine.store();
        store
            .renew_move(&thread.thread_id, index + 1 == total, now_ms())
            .await?;
        let (rows, file, chunk, hash, cached) = {
            let mut map = sessions();
            let session = map.get_mut(key).ok_or_else(expired)?;
            session.touched = Instant::now();
            if let Some(range) = session.ranges.get(index) {
                return Ok(ThreadMoveExportPage {
                    header,
                    first_row: range.start as u64,
                    rows: session.rows[range.clone()].to_vec(),
                    file: None,
                    next_part,
                });
            }
            let chunk = index
                .checked_sub(session.ranges.len())
                .and_then(|i| session.chunks.get(i))
                .cloned()
                .ok_or_else(|| invalid(format!("this thread has {total} parts")))?;
            let file = session.files[chunk.file_index].clone();
            let cached = session
                .upload
                .as_ref()
                .filter(|(i, _)| *i == chunk.file_index)
                .map(|(_, bytes)| bytes.clone());
            (
                session.rows.len() as u64,
                file,
                chunk.clone(),
                session.hashes[chunk.file_index].clone(),
                cached,
            )
        };
        // Whole bytes for an upload (read once, kept for its later chunks)
        // or the patch; a file on disk is read at its offset.
        let whole = match (&file.origin, cached) {
            (_, Some(bytes)) => Some(bytes),
            (Origin::Bytes(bytes), None) => Some(bytes.clone()),
            (
                Origin::Upload {
                    thread,
                    message,
                    attachment,
                },
                None,
            ) => Some(Arc::new(
                self.upload_bytes(caller, thread, message, attachment)
                    .await?,
            )),
            (Origin::Path, None) => None,
        };
        if hash.as_deref() == Some(GONE) {
            // A walked file left behind: its later chunks carry nothing.
            return Ok(ThreadMoveExportPage {
                header,
                first_row: rows,
                rows: Vec::new(),
                file: None,
                next_part,
            });
        }
        let read = match &whole {
            Some(bytes) => {
                let start = usize::try_from(chunk.offset)
                    .unwrap_or(bytes.len())
                    .min(bytes.len());
                let end = start.saturating_add(CHUNK_RAW_BYTES).min(bytes.len());
                let hash =
                    hash.unwrap_or_else(|| sha256_hex(Sha256::digest(bytes.as_slice()).as_slice()));
                Ok((hash, bytes[start..end].to_vec()))
            }
            None => path_chunk(Path::new(&file.named_by), hash, chunk.offset).await,
        };
        let (hash, bytes) = match read {
            Ok(read) => read,
            // Gone mid-send: the target drops what of it landed.
            Err(error) if file.walked => {
                tracing::debug!(%error, "thread move: walked file gone mid-send");
                (GONE.to_string(), Vec::new())
            }
            Err(error) => return Err(error),
        };
        if let Some(session) = sessions().get_mut(key) {
            session.hashes[chunk.file_index] = Some(hash.clone());
            if matches!(file.origin, Origin::Upload { .. }) {
                session.upload = whole.map(|bytes| (chunk.file_index, bytes));
            }
        }
        Ok(ThreadMoveExportPage {
            header,
            first_row: rows,
            rows: Vec::new(),
            file: Some(ThreadMoveFile {
                name: file.name,
                path: file.named_by,
                data: base64::engine::general_purpose::STANDARD.encode(bytes),
                target_rel_path: file.target_rel_path,
                offset: chunk.offset,
                more: chunk.more && hash != GONE,
                sha256: Some(hash),
                walked: file.walked,
            }),
            next_part,
        })
    }

    /// An upload's bytes, read back through the attachment surface as the
    /// person's own client reads it.
    async fn upload_bytes(
        &self,
        caller: &ProductSurfaceCaller,
        thread: &str,
        message: &str,
        attachment: &str,
    ) -> Result<Vec<u8>, OrchestratorError> {
        let err = |e: String| OrchestratorError::Store(format!("attachment read: {e}"));
        let request = ProductSurfaceInvokeRequest {
            operation_id: ATTACHMENT_READ_COMMAND
                .capability_id()
                .map_err(|e| err(e.to_string()))?,
            input: serde_json::to_value(RebornAttachmentRequest {
                thread_id: thread.to_string(),
                message_id: message.to_string(),
                attachment_id: attachment.to_string(),
            })
            .map_err(|e| err(e.to_string()))?,
            activity_id: ActivityId::new(),
        };
        let response = self
            .inner
            .invoke(caller.clone(), request)
            .await
            .map_err(|e| err(e.to_string()))?;
        let read: RebornAttachmentBytes =
            serde_json::from_value(response.output).map_err(|e| err(e.to_string()))?;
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
            let found = tokio::fs::metadata(&here).await.is_ok_and(|m| m.is_dir())
                || (home_mirror_rel(Path::new(&here), home.user_home()).is_some()
                    && tokio::fs::create_dir_all(&here).await.is_ok());
            if found {
                // A resumed native session still names the source's paths.
                if here != folder {
                    landing.notes.push(format!(
                        "Its workspace moved from {folder} on {label} to {here} on this computer."
                    ));
                }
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
            self.settle_novas_chat(&thread).await?;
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
            let (staged, landed) =
                land_file_chunk(home.user_home(), &home.attachments(), &thread, &file).await?;
            let kept =
                file.more || landed_or_left(store, &thread, &staged, &landed, &file, label).await?;
            if kept && !file.more && !file.path.starts_with(WORKSPACE_PATCH_REF) {
                let landed_str = landed.display().to_string();
                store
                    .repoint_carried_rows(&thread, &file.path, &landed_str)
                    .await?;
                store
                    .repoint_arrival_handoff(&thread, &file.path, &landed_str)
                    .await?;
                for (from_dir, to_dir) in dir_repoints(&file, &landed, home.user_home()) {
                    store
                        .repoint_carried_rows(&thread, &from_dir, &to_dir)
                        .await?;
                    store
                        .repoint_arrival_handoff(&thread, &from_dir, &to_dir)
                        .await?;
                }
            }
        }
        if req.done {
            // Where it came from and what stayed, after every carried row.
            let at = chrono::Utc::now().to_rfc3339();
            let mut lines = vec![format!("Continued here from {label}.")];
            lines.extend(arrived.notes.iter().cloned());
            if let Some(workspace) = &req.header.workspace {
                let workspace =
                    with_landed_patch(workspace, home.user_home(), &home.attachments(), &thread)
                        .await;
                lines.push(
                    self.engine
                        .arrive_workspace(&thread, &workspace, label)
                        .await,
                );
            }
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
            self.settle_novas_chat(&thread).await?;
        }
        Ok(ThreadMoveImportResponse {
            thread_id: thread.to_string(),
            already_here: false,
            notes: arrived.notes,
        })
    }

    /// A thread is whole here: if it is Nova's chat, it goes on in it.
    async fn settle_novas_chat(&self, thread: &ThreadId) -> Result<(), OrchestratorError> {
        if self.engine.novas_chat_landed(thread).await? {
            self.mission_hints
                .notify_everybody(MissionHintKind::Structure);
        }
        Ok(())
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
        if evict_if_stale(thread.thread_id.as_str(), thread.updated_at, MOVE_HOLD_TTL) {
            self.release_move(&thread.thread_id).await;
            return Err(OrchestratorError::request(
                "move_expired",
                "This thread changed on this computer while it was being sent. Send it again.",
            ));
        }
        let moved = InboxMovedTo {
            environment_id: req.to_environment_id,
            label: req.to_label,
            thread_id: req.to_thread_id,
            moved_at: now_ms(),
        };
        let store = self.engine.store();
        // Journal first (`target_committed`), then the close: a crash
        // between them leaves the thread fenced, and the next read closes it.
        store.mark_moved(&thread.thread_id, &moved).await?;
        sessions().remove(thread.thread_id.as_str());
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

/// The person's send to a moved thread, or one on its way, refused: 409
/// with `field` `thread_moved` (the client names the computer from the
/// thread's `moved_to`), `thread_moving`, or `nova_elsewhere` for Nova's
/// where she does not run (the client names it from the map's `devices`);
/// any other failure stays a sanitized 5xx.
pub(in crate::orchestration) fn refusal(error: OrchestratorError) -> ProductSurfaceError {
    let code = error.code();
    let closed = matches!(code, "thread_moved" | "thread_moving");
    if !closed && !crate::orchestration::devices::is_elsewhere(&error) {
        return ProductSurfaceError::internal_from(error);
    }
    ProductSurfaceError {
        field: Some(code.to_string()),
        ..ProductSurfaceError::from_status_kind(
            ProductSurfaceErrorCode::Conflict,
            ProductSurfaceErrorKind::Conflict,
            409,
            false,
        )
    }
}

/// Deterministic 64-bit FNV-1a hex digest so chunk 0, 1, 2… of the same
/// carried file always land at the exact same path on the target.
fn stable_file_key(source_path: &str) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in source_path.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{hash:016x}")
}

/// Validate a relative landing path: only normal path components, no `..`,
/// root, or empty segments.
fn validated_rel_path(raw: &str) -> Result<PathBuf, OrchestratorError> {
    let mut out = PathBuf::new();
    for seg in raw.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." || seg.contains('\\') || seg.contains('\0') {
            return Err(invalid("invalid carried file path"));
        }
        out.push(seg);
    }
    if out.as_os_str().is_empty() {
        return Err(invalid("invalid carried file path"));
    }
    Ok(out)
}

/// Resolve where a carried file lands on the target computer.
fn landing_path(
    user_home: &Path,
    attachments_root: &Path,
    thread: &ThreadId,
    file: &ThreadMoveFile,
) -> Result<PathBuf, OrchestratorError> {
    if let Some(rel) = file.target_rel_path.as_deref() {
        let safe_rel = validated_rel_path(rel)?;
        if HOME_MIRROR_PREFIXES
            .iter()
            .any(|prefix| rel.starts_with(prefix))
        {
            return Ok(user_home.join(safe_rel));
        }
        let dir =
            attachments_root.join(super::super::cli_attachments::safe_segment(thread.as_str()));
        return Ok(dir.join(safe_rel));
    }
    let dir = attachments_root.join(super::super::cli_attachments::safe_segment(thread.as_str()));
    // `safe_name` keeps the extension, so the chip opens it and CLI
    // engines read it.
    let name = super::super::cli_attachments::safe_name(&file.name);
    Ok(dir.join(format!("moved-{}-{name}", stable_file_key(&file.path))))
}

/// Compute `(source_dir, target_dir)` pairs to repoint when a mirrored
/// profile/workspace file or an attached-folder file lands, so bare folder
/// references (both immediate parent and session/attached folder root) are
/// updated in carried rows and the arrival handoff.
fn dir_repoints(
    file: &ThreadMoveFile,
    landed: &Path,
    target_user_home: &Path,
) -> Vec<(String, String)> {
    let mut pairs = Vec::new();
    let Some(rel) = file.target_rel_path.as_deref() else {
        return pairs;
    };
    let mut push = |from: String, to: String| {
        if !from.is_empty() && from != to && !pairs.iter().any(|(f, _)| f == &from) {
            pairs.push((from, to));
        }
    };
    if HOME_MIRROR_PREFIXES
        .iter()
        .any(|prefix| rel.starts_with(prefix))
    {
        if let (Some(from_dir), Some(to_dir)) = (folder_of(&file.path), landed.parent()) {
            push(from_dir.to_string(), to_dir.display().to_string());
        }
        // Also repoint the top-level profile/workspace session directory
        // (e.g. `/Users/mac/.ironclaw/profiles/default/zurich-flats` ->
        // `/home/fedora/.ironclaw/profiles/default/zurich-flats`).
        if let Some(target_session_root) = profile_session_subdir(landed, target_user_home)
            && let Ok(session_rel) = target_session_root.strip_prefix(target_user_home)
            && let Some(session_rel_str) = rel_to_forward_slash(session_rel)
            && let Some(src_home) = without_rel(&file.path, rel)
        {
            // `src_home` ends as its paths are spelled.
            let from_root = if src_home.ends_with('\\') {
                format!("{src_home}{}", session_rel_str.replace('/', r"\"))
            } else {
                format!("{}/{session_rel_str}", src_home.trim_end_matches('/'))
            };
            push(from_root, target_session_root.display().to_string());
        }
    } else if let Some(after_folders) = rel.strip_prefix("folders/")
        && let Some((_safe_folder, inner_rel)) = after_folders.split_once('/')
    {
        // Attached folder: strip `/<inner_rel>` from both source and landed
        // paths so `[Attached folder "docs" is saved at: /src/docs]` repoints
        // to `<attachments>/<thread>/folders/docs`.
        let suffix = format!("/{inner_rel}");
        let landed_str = landed.display().to_string();
        if let (Some(from_folder), Some(to_folder)) = (
            without_rel(&file.path, &suffix),
            without_rel(&landed_str, &suffix),
        ) {
            push(from_folder.to_string(), to_folder.to_string());
        }
    }
    pairs
}

#[path = "move_session.rs"]
mod session;
use session::{
    GONE, MoveSession, evict_if_stale, insert_session, land_file_chunk, landed_or_left, path_chunk,
    sessions, sha256_hex, with_landed_patch,
};

#[cfg(test)]
#[path = "moves_tests.rs"]
mod tests;
