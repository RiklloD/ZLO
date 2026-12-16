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

use std::collections::{BTreeSet, HashSet};
use std::path::{Component, Path, PathBuf};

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
use tokio::io::{AsyncReadExt as _, AsyncSeekExt as _, AsyncWriteExt as _};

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
const SAVED_AT: &str = " is saved at: ";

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

/// `[Attached image/file "a.png" is saved at: /path]` references in `text`:
/// (name, path). Folders are returned by [`saved_folders`].
fn saved_files(text: &str) -> Vec<(String, String)> {
    saved_entries(text, false)
}

/// `[Attached folder "src" is saved at: /path]` references in `text`:
/// (name, path).
fn saved_folders(text: &str) -> Vec<(String, String)> {
    saved_entries(text, true)
}

fn saved_entries(text: &str, want_folders: bool) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for (start, _) in text.match_indices("[Attached ") {
        let Some((reference, _)) = text
            .get(start + "[Attached ".len()..)
            .and_then(|rest| rest.split_once(']'))
        else {
            continue;
        };
        let is_folder = reference.starts_with("folder ");
        if is_folder != want_folders {
            continue;
        }
        let Some((named, path)) = reference.rsplit_once(SAVED_AT) else {
            continue;
        };
        let name = named
            .split_once(' ')
            .map(|(_, quoted)| quoted)
            .and_then(|quoted| serde_json::from_str::<String>(quoted).ok())
            .unwrap_or_else(|| {
                if want_folders {
                    "folder".to_string()
                } else {
                    "attachment".to_string()
                }
            });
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
/// backend state).
fn is_sensitive_or_excluded_file(path: &Path) -> bool {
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
    for component in path.components() {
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
    if is_sensitive_or_excluded_file(path) {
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
        if !is_abs && !is_tilde {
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
async fn walk_dir_files(root: &Path, max_depth: usize) -> Vec<(PathBuf, u64)> {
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
            } else if meta.is_file() && !is_sensitive_or_excluded_file(&path) {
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
        for (file_path, size) in walk_dir_files(&folder_path, FOLDER_WALK_MAX_DEPTH).await {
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
        for (file_path, size) in walk_dir_files(&dir, FOLDER_WALK_MAX_DEPTH).await {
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
        let home = self.home()?;
        let user_home = home.user_home();
        let mut rows = self.all_rows(caller, &thread.thread_id, scope).await?;
        let carried = carried_files(&mut rows, thread.thread_id.as_str(), user_home).await;
        let home_str = user_home.display().to_string();
        let header = header.map(|mut header| {
            header.folder = header.folder.map(|folder| {
                HomePathRewrite::to_tokens("", &home_str)
                    .rewrite(&folder)
                    .unwrap_or(folder)
            });
            header.rows = rows.len() as u64;
            header.files = carried.files.iter().map(|f| f.name.clone()).collect();
            header.left_behind = carried.left_behind.clone();
            header
        });
        let ranges = parts(&rows);
        let chunks = file_chunks(&carried.files);
        let total = ranges.len() + chunks.len();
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
        let chunk = chunks
            .get(part - ranges.len())
            .cloned()
            .ok_or_else(|| invalid(format!("this thread has {total} parts")))?;
        let file = carried
            .files
            .get(chunk.file_index)
            .cloned()
            .ok_or_else(|| invalid(format!("this thread has {total} parts")))?;
        let bytes = self
            .file_chunk_bytes(caller, &file.origin, &file.named_by, chunk.offset)
            .await?;
        Ok(ThreadMoveExportPage {
            header,
            first_row: rows.len() as u64,
            rows: Vec::new(),
            file: Some(ThreadMoveFile {
                name: file.name,
                path: file.named_by,
                data: base64::engine::general_purpose::STANDARD.encode(bytes),
                target_rel_path: file.target_rel_path,
                offset: chunk.offset,
                more: chunk.more,
            }),
            next_part,
        })
    }

    /// One chunk of a carried file's bytes: off disk, or an upload read back
    /// through the attachment surface as the person's own client reads it.
    async fn file_chunk_bytes(
        &self,
        caller: &ProductSurfaceCaller,
        origin: &Origin,
        path: &str,
        offset: u64,
    ) -> Result<Vec<u8>, OrchestratorError> {
        let Origin::Upload {
            thread,
            message,
            attachment,
        } = origin
        else {
            let io = |e: std::io::Error| OrchestratorError::Store(format!("attachment read: {e}"));
            let mut file = tokio::fs::File::open(path).await.map_err(io)?;
            if offset > 0 {
                file.seek(std::io::SeekFrom::Start(offset))
                    .await
                    .map_err(io)?;
            }
            let mut buf = Vec::with_capacity(CHUNK_RAW_BYTES.min(64 * 1024));
            file.take(CHUNK_RAW_BYTES as u64)
                .read_to_end(&mut buf)
                .await
                .map_err(io)?;
            return Ok(buf);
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
        let start = usize::try_from(offset)
            .unwrap_or(read.bytes.len())
            .min(read.bytes.len());
        let end = start.saturating_add(CHUNK_RAW_BYTES).min(read.bytes.len());
        Ok(read.bytes[start..end].to_vec())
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
            } else if home_mirror_rel(Path::new(&here), home.user_home()).is_some()
                && tokio::fs::create_dir_all(&here).await.is_ok()
            {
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
            let landed =
                land_file_chunk(home.user_home(), &home.attachments(), &thread, &file).await?;
            if !file.more {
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
        if let (Some(from_dir), Some(to_dir)) = (Path::new(&file.path).parent(), landed.parent()) {
            push(from_dir.display().to_string(), to_dir.display().to_string());
        }
        // Also repoint the top-level profile/workspace session directory
        // (e.g. `/Users/mac/.ironclaw/profiles/default/zurich-flats` ->
        // `/home/fedora/.ironclaw/profiles/default/zurich-flats`).
        if let Some(target_session_root) = profile_session_subdir(landed, target_user_home)
            && let Ok(session_rel) = target_session_root.strip_prefix(target_user_home)
            && let Some(session_rel_str) = rel_to_forward_slash(session_rel)
            && let Some(src_home) = file.path.strip_suffix(rel)
        {
            let from_root = format!("{}/{session_rel_str}", src_home.trim_end_matches('/'));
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
            file.path.strip_suffix(&suffix),
            landed_str.strip_suffix(&suffix),
        ) {
            push(from_folder.to_string(), to_folder.to_string());
        }
    }
    pairs
}

/// Write one chunk of a carried file under the target computer's home or
/// thread attachments folder.
async fn land_file_chunk(
    user_home: &Path,
    attachments_root: &Path,
    thread: &ThreadId,
    file: &ThreadMoveFile,
) -> Result<PathBuf, OrchestratorError> {
    if file.offset > FILE_MAX {
        return Err(invalid("carried file exceeds size limit"));
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(&file.data)
        .map_err(|e| invalid(format!("attachment data: {e}")))?;
    if file.offset.saturating_add(bytes.len() as u64) > FILE_MAX {
        return Err(invalid("carried file exceeds size limit"));
    }
    let path = landing_path(user_home, attachments_root, thread, file)?;
    let io = |e: std::io::Error| OrchestratorError::Store(format!("attachment write: {e}"));
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await.map_err(io)?;
    }
    if file.offset == 0 {
        tokio::fs::write(&path, bytes).await.map_err(io)?;
    } else {
        let mut handle = tokio::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .await
            .map_err(io)?;
        handle
            .seek(std::io::SeekFrom::Start(file.offset))
            .await
            .map_err(io)?;
        handle.write_all(&bytes).await.map_err(io)?;
        handle.flush().await.map_err(io)?;
    }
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
        let plan = carried_files(&mut rows, "t", Path::new("/tmp")).await;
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

    #[tokio::test]
    async fn session_profile_folder_files_and_attached_folders_are_carried_and_secrets_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let session_dir = home.join(".ironclaw/profiles/default/zurich-flats");
        tokio::fs::create_dir_all(session_dir.join("node_modules"))
            .await
            .unwrap();
        let shortlist = session_dir.join("SHORTLIST.md");
        let sibling = session_dir.join("geocache.json");
        let secret = session_dir.join(".env");
        let ignored = session_dir.join("node_modules/pkg.js");
        tokio::fs::write(&shortlist, "# Shortlist").await.unwrap();
        tokio::fs::write(&sibling, "{}").await.unwrap();
        tokio::fs::write(&secret, "SECRET=1").await.unwrap();
        tokio::fs::write(&ignored, "module.exports = {}")
            .await
            .unwrap();

        let attached_dir = home.join("Desktop/docs");
        tokio::fs::create_dir_all(&attached_dir).await.unwrap();
        let note = attached_dir.join("notes.txt");
        tokio::fs::write(&note, "hello").await.unwrap();

        let mut rows = vec![
            json!({
                "kind": "user",
                "content": format!("[Attached folder \"docs\"{SAVED_AT}{}]", attached_dir.display()),
            }),
            json!({
                "kind": "assistant",
                "content": format!("Saved results to {}", shortlist.display()),
            }),
        ];
        let plan = carried_files(&mut rows, "t1", home).await;
        let rels: Vec<Option<&str>> = plan
            .files
            .iter()
            .map(|f| f.target_rel_path.as_deref())
            .collect();
        assert!(
            rels.contains(&Some(
                ".ironclaw/profiles/default/zurich-flats/SHORTLIST.md"
            )),
            "expected SHORTLIST.md, got {rels:?}"
        );
        assert!(
            rels.contains(&Some(
                ".ironclaw/profiles/default/zurich-flats/geocache.json"
            )),
            "expected sibling geocache.json, got {rels:?}"
        );
        assert!(
            rels.contains(&Some("folders/docs/notes.txt")),
            "expected attached folder file, got {rels:?}"
        );
        assert!(
            !plan
                .files
                .iter()
                .any(|f| f.name == ".env" || f.name == "pkg.js"),
            "secrets and node_modules must never be carried: {:?}",
            plan.files
        );
    }

    #[tokio::test]
    async fn chunked_file_lands_whole_and_rejects_path_traversal() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let attachments = home.join(".ironclaw/attachments");
        let thread = ThreadId::new("t-chunk").unwrap();
        let part0 = ThreadMoveFile {
            name: "big.bin".into(),
            path: "/Users/mac/.ironclaw/profiles/default/proj/big.bin".into(),
            data: base64::engine::general_purpose::STANDARD.encode(b"hello "),
            target_rel_path: Some(".ironclaw/profiles/default/proj/big.bin".into()),
            offset: 0,
            more: true,
        };
        let part1 = ThreadMoveFile {
            name: "big.bin".into(),
            path: "/Users/mac/.ironclaw/profiles/default/proj/big.bin".into(),
            data: base64::engine::general_purpose::STANDARD.encode(b"world!"),
            target_rel_path: Some(".ironclaw/profiles/default/proj/big.bin".into()),
            offset: 6,
            more: false,
        };
        let p0 = land_file_chunk(&home, &attachments, &thread, &part0)
            .await
            .unwrap();
        let p1 = land_file_chunk(&home, &attachments, &thread, &part1)
            .await
            .unwrap();
        assert_eq!(p0, p1);
        assert_eq!(p0, home.join(".ironclaw/profiles/default/proj/big.bin"));
        assert_eq!(tokio::fs::read(&p0).await.unwrap(), b"hello world!");

        let bad = ThreadMoveFile {
            name: "x".into(),
            path: "/x".into(),
            data: String::new(),
            target_rel_path: Some("../escape.txt".into()),
            offset: 0,
            more: false,
        };
        assert!(
            land_file_chunk(&home, &attachments, &thread, &bad)
                .await
                .is_err()
        );
    }

    #[test]
    fn quoted_paths_with_spaces_and_nested_folder_repoints_work() {
        let home = Path::new("/Users/lorik");
        let text = r#"{"input_summary":"/Users/lorik/Documents/My Report 2026.pdf"} and `/Users/lorik/Desktop/Screenshot 1.png`"#;
        let paths = extract_mentioned_paths(text, home);
        assert!(
            paths.contains(&PathBuf::from("/Users/lorik/Documents/My Report 2026.pdf")),
            "expected spaced PDF path, got {paths:?}"
        );
        assert!(
            paths.contains(&PathBuf::from("/Users/lorik/Desktop/Screenshot 1.png")),
            "expected spaced PNG path, got {paths:?}"
        );

        let nested = ThreadMoveFile {
            name: "data.csv".into(),
            path: "/Users/lorik/.ironclaw/profiles/default/zurich-flats/sub/data.csv".into(),
            data: String::new(),
            target_rel_path: Some(".ironclaw/profiles/default/zurich-flats/sub/data.csv".into()),
            offset: 0,
            more: false,
        };
        let landed = Path::new("/home/rikllo/.ironclaw/profiles/default/zurich-flats/sub/data.csv");
        let repoints = dir_repoints(&nested, landed, Path::new("/home/rikllo"));
        assert!(
            repoints.contains(&(
                "/Users/lorik/.ironclaw/profiles/default/zurich-flats".into(),
                "/home/rikllo/.ironclaw/profiles/default/zurich-flats".into(),
            )),
            "expected root session dir repoint, got {repoints:?}"
        );

        let folder_file = ThreadMoveFile {
            name: "notes.txt".into(),
            path: "/Users/lorik/Desktop/my docs/sub/notes.txt".into(),
            data: String::new(),
            target_rel_path: Some("folders/my_docs/sub/notes.txt".into()),
            offset: 0,
            more: false,
        };
        let folder_landed =
            Path::new("/home/rikllo/.ironclaw/attachments/t1/folders/my_docs/sub/notes.txt");
        let folder_repoints = dir_repoints(&folder_file, folder_landed, Path::new("/home/rikllo"));
        assert_eq!(
            folder_repoints,
            vec![(
                "/Users/lorik/Desktop/my docs".into(),
                "/home/rikllo/.ironclaw/attachments/t1/folders/my_docs".into(),
            )]
        );
    }
}
