//! A thread move's frozen send (`MoveSession`) and the bytes it carries:
//! whole-file SHA-256 on the source, offset reads, the target's check of a
//! landed file, and the folder's git patch put back for the worktree.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Instant;

use base64::Engine as _;
use ironclaw_host_api::ids::ThreadId;
use ironclaw_orchestrator::error::OrchestratorError;
use ironclaw_orchestrator::store::Store;
use ironclaw_product_contracts::thread_move::ThreadMoveFile;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use tokio::io::{AsyncReadExt as _, AsyncSeekExt as _, AsyncWriteExt as _};

use super::{CHUNK_RAW_BYTES, CarriedFile, FILE_MAX, FileChunk, invalid, landing_path, stable_file_key};

/// A send part 0 froze (keyed by the source thread id): later parts are
/// served from it, so the plan cannot shift under the send and nothing is
/// read twice. Dropped on done, abort, or [`MOVE_HOLD_TTL`] without a part.
pub(super) struct MoveSession {
    pub(super) rows: Arc<Vec<Value>>,
    pub(super) ranges: Vec<std::ops::Range<usize>>,
    pub(super) files: Vec<CarriedFile>,
    pub(super) chunks: Vec<FileChunk>,
    /// Each file's SHA-256, once its first chunk was read.
    pub(super) hashes: Vec<Option<String>>,
    /// The upload being sent, read once for all its chunks.
    pub(super) upload: Option<(usize, Arc<Vec<u8>>)>,
    /// `ThreadRecord::updated_at` when part 0 froze this plan; if the source
    /// accepts a new turn after an expired hold, subsequent parts and
    /// completion refuse instead of stranding that turn.
    pub(super) source_updated_at: i64,
    pub(super) touched: Instant,
}

static SESSIONS: LazyLock<Mutex<HashMap<String, MoveSession>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

pub(super) fn sessions() -> std::sync::MutexGuard<'static, HashMap<String, MoveSession>> {
    // A poisoned map still holds whole sessions.
    SESSIONS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Insert `session` under `key`, pruning expired sessions and evicting the
/// oldest if at `max_sessions`. Returns any evicted/expired keys (excluding
/// `key`) so the caller releases their move holds.
pub(super) fn insert_session(
    key: &str,
    session: MoveSession,
    ttl: std::time::Duration,
    max_sessions: usize,
) -> Vec<String> {
    let mut map = sessions();
    let mut dropped = Vec::new();
    map.retain(|k, s| {
        if s.touched.elapsed() < ttl {
            true
        } else {
            dropped.push(k.clone());
            false
        }
    });
    if map.len() >= max_sessions
        && let Some(oldest) = map
            .iter()
            .min_by_key(|(_, s)| s.touched)
            .map(|(k, _)| k.clone())
    {
        map.remove(&oldest);
        dropped.push(oldest);
    }
    map.insert(key.to_string(), session);
    dropped.retain(|k| k != key);
    dropped
}

/// Returns `true` if `key` has an existing session that expired or whose
/// source thread changed (`updated_at` moved), removing it from the map.
pub(super) fn evict_if_stale(key: &str, source_updated_at: i64, ttl: std::time::Duration) -> bool {
    let mut map = sessions();
    let stale = map
        .get(key)
        .is_some_and(|s| s.touched.elapsed() >= ttl || s.source_updated_at != source_updated_at);
    if stale {
        map.remove(key);
    }
    stale
}

pub(super) fn sha256_hex(digest: &[u8]) -> String {
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// SHA-256 of the file at `path`, read in blocks.
pub(super) async fn file_sha256(path: &Path) -> Result<String, OrchestratorError> {
    let io = |e: std::io::Error| OrchestratorError::Store(format!("attachment read: {e}"));
    let mut file = tokio::fs::File::open(path).await.map_err(io)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let n = file.read(&mut buf).await.map_err(io)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]); // safety: a byte buffer `read` filled to `n`, not a string
    }
    Ok(sha256_hex(hasher.finalize().as_slice()))
}

/// One chunk of the file at `path`, read from `offset`.
pub(super) async fn read_chunk(path: &Path, offset: u64) -> Result<Vec<u8>, OrchestratorError> {
    let io = |e: std::io::Error| OrchestratorError::Store(format!("attachment read: {e}"));
    let mut file = tokio::fs::File::open(path).await.map_err(io)?;
    file.seek(std::io::SeekFrom::Start(offset))
        .await
        .map_err(io)?;
    let mut buf = Vec::with_capacity(CHUNK_RAW_BYTES.min(64 * 1024));
    file.take(CHUNK_RAW_BYTES as u64)
        .read_to_end(&mut buf)
        .await
        .map_err(io)?;
    Ok(buf)
}

/// What a walked file gone mid-send sends as its SHA-256: the target drops
/// what of it landed.
pub(super) const GONE: &str = "gone";

/// One chunk of the file at `path` from `offset`, with the whole file's
/// SHA-256 (`hash` once its first chunk was read).
pub(super) async fn path_chunk(
    path: &Path,
    hash: Option<String>,
    offset: u64,
) -> Result<(String, Vec<u8>), OrchestratorError> {
    let hash = match hash {
        Some(hash) => hash,
        None => file_sha256(path).await?,
    };
    Ok((hash, read_chunk(path, offset).await?))
}

/// Write one chunk of a carried file into a transfer-owned staging file and
/// return `(staged_path, final_landing_path)`. The final destination is never
/// touched until verification succeeds and [`publish_staged`] renames it.
pub(super) async fn land_file_chunk(
    user_home: &Path,
    attachments_root: &Path,
    thread: &ThreadId,
    file: &ThreadMoveFile,
) -> Result<(PathBuf, PathBuf), OrchestratorError> {
    if file.offset > FILE_MAX {
        return Err(invalid("carried file exceeds size limit"));
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(&file.data)
        .map_err(|e| invalid(format!("attachment data: {e}")))?;
    if file.offset.saturating_add(bytes.len() as u64) > FILE_MAX {
        return Err(invalid("carried file exceeds size limit"));
    }
    let dest = landing_path(user_home, attachments_root, thread, file)?;
    let staged = staging_path(attachments_root, thread, file);
    let io = |e: std::io::Error| OrchestratorError::Store(format!("attachment write: {e}"));
    if let Some(parent) = staged.parent() {
        tokio::fs::create_dir_all(parent).await.map_err(io)?;
    }
    if file.offset == 0 {
        tokio::fs::write(&staged, bytes).await.map_err(io)?;
    } else {
        let mut handle = tokio::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&staged)
            .await
            .map_err(io)?;
        handle
            .seek(std::io::SeekFrom::Start(file.offset))
            .await
            .map_err(io)?;
        handle.write_all(&bytes).await.map_err(io)?;
        handle.flush().await.map_err(io)?;
    }
    Ok((staged, dest))
}

/// Transfer-owned staging path for incoming chunks so an interrupted or
/// corrupted transfer never truncates or deletes an existing destination file.
pub(super) fn staging_path(
    attachments_root: &Path,
    thread: &ThreadId,
    file: &ThreadMoveFile,
) -> PathBuf {
    attachments_root
        .join(crate::orchestration::cli_attachments::safe_segment(thread.as_str()))
        .join(".staging")
        .join(format!("{}.part", stable_file_key(&file.path)))
}

/// Atomically publish a verified staged file to `dest` without ever exposing
/// partial bytes or deleting an existing file before verification passes.
pub(super) async fn publish_staged(staged: &Path, dest: &Path) -> Result<(), OrchestratorError> {
    let io = |e: std::io::Error| OrchestratorError::Store(format!("attachment publish: {e}"));
    if let Some(parent) = dest.parent() {
        tokio::fs::create_dir_all(parent).await.map_err(io)?;
    }
    match tokio::fs::rename(staged, dest).await {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::CrossesDevices => {
            // Different filesystems: copy into a sibling temp file next to `dest`,
            // then atomically rename into place and remove `staged`.
            let parent = dest.parent().ok_or_else(|| {
                OrchestratorError::Store("attachment publish: destination has no parent".into())
            })?;
            let sibling = parent.join(format!(
                ".zlo-move-{}.tmp",
                uuid::Uuid::new_v4().simple()
            ));
            if let Err(copy_err) = tokio::fs::copy(staged, &sibling).await {
                if let Err(error) = tokio::fs::remove_file(&sibling).await {
                    tracing::debug!(%error, "thread move: staging sibling cleanup failed");
                }
                return Err(io(copy_err));
            }
            if let Err(ren_err) = tokio::fs::rename(&sibling, dest).await {
                if let Err(error) = tokio::fs::remove_file(&sibling).await {
                    tracing::debug!(%error, "thread move: staging sibling cleanup failed");
                }
                return Err(io(ren_err));
            }
            if let Err(error) = tokio::fs::remove_file(staged).await {
                tracing::debug!(%error, "thread move: staged file cleanup failed");
            }
            Ok(())
        }
        Err(err) => Err(io(err)),
    }
}

/// Verify the staged file against `file.sha256` and atomically publish it to
/// `dest`. A walked file (no row names it) that changed or disappeared mid-send
/// is discarded from staging, noted in the timeline, and the move goes on.
/// Existing files at `dest` are never modified or deleted on failure.
pub(super) async fn landed_or_left(
    store: &Store,
    thread: &ThreadId,
    staged: &Path,
    dest: &Path,
    file: &ThreadMoveFile,
    from_label: &str,
) -> Result<bool, OrchestratorError> {
    match verify_landed(staged, file).await {
        Err(error) if file.walked && error.code() == "move_file_damaged" => {
            let note = format!(
                "{} stayed on {from_label}: it changed while it was sent.",
                file.name
            );
            let at = chrono::Utc::now().to_rfc3339();
            let row = json!({"kind": "system", "content": note, "created_at": at}).to_string();
            let end = store.carried_count(thread).await?;
            store.put_carried_rows(thread, end, &[row]).await?;
            Ok(false)
        }
        Ok(()) => {
            publish_staged(staged, dest).await?;
            Ok(true)
        }
        Err(error) => Err(error),
    }
}

/// The whole landed file against the SHA-256 its source sent (none from
/// an older source): a mismatch removes it and refuses the part, before
/// any row names it.
pub(super) async fn verify_landed(
    landed: &Path,
    file: &ThreadMoveFile,
) -> Result<(), OrchestratorError> {
    let Some(expected) = &file.sha256 else {
        return Ok(());
    };
    if file_sha256(landed).await?.eq_ignore_ascii_case(expected) {
        return Ok(());
    }
    if let Err(error) = tokio::fs::remove_file(landed).await {
        tracing::debug!(%error, "thread move: damaged file not removed");
    }
    Err(OrchestratorError::request(
        "move_file_damaged",
        format!(
            "{} arrived damaged (it changed while it was sent, or a part was lost). Send the \
             thread again.",
            file.name
        ),
    ))
}

/// `workspace` with its patch back in it (base64), read from where the
/// carried patch file landed, which then goes: only the worktree keeps it.
pub(super) async fn with_landed_patch(
    workspace: &Value,
    user_home: &Path,
    attachments_root: &Path,
    thread: &ThreadId,
) -> Value {
    let mut workspace = workspace.clone();
    let Some(named_by) = workspace["patch_file"].as_str().map(str::to_string) else {
        return workspace;
    };
    let file = ThreadMoveFile {
        name: "workspace.patch".into(),
        path: named_by,
        data: String::new(),
        target_rel_path: None,
        offset: 0,
        more: false,
        sha256: None,
        walked: false,
    };
    let Ok(path) = landing_path(user_home, attachments_root, thread, &file) else {
        return workspace;
    };
    match tokio::fs::read(&path).await {
        Ok(bytes) => {
            workspace["patch"] = json!(base64::engine::general_purpose::STANDARD.encode(bytes));
            if let Err(error) = tokio::fs::remove_file(&path).await {
                tracing::debug!(%error, "thread move: patch file not removed");
            }
        }
        Err(error) => {
            // Named but not here: no worktree claims changes it lacks.
            tracing::debug!(%error, "thread move: workspace patch did not land");
            workspace["omitted"] = json!("patch_missing");
        }
    }
    workspace
}
