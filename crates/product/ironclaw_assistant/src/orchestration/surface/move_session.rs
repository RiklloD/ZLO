//! A thread move's frozen send (`MoveSession`) and the bytes it carries:
//! whole-file SHA-256 on the source, offset reads, the target's check of a
//! landed file, and the folder's git patch put back for the worktree.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Instant;

use base64::Engine as _;
use ironclaw_host_api::ids::ThreadId;
use ironclaw_orchestrator::error::OrchestratorError;
use ironclaw_orchestrator::store::Store;
use ironclaw_product_contracts::thread_move::ThreadMoveFile;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use tokio::io::{AsyncReadExt as _, AsyncSeekExt as _};

use super::{CHUNK_RAW_BYTES, CarriedFile, FileChunk, landing_path};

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

/// [`verify_landed`], except a walked file (no row names it) that changed
/// or went while it was sent: removed, noted in the timeline, and the move
/// goes on. `false` when it was left behind.
pub(super) async fn landed_or_left(
    store: &Store,
    thread: &ThreadId,
    landed: &Path,
    file: &ThreadMoveFile,
    from_label: &str,
) -> Result<bool, OrchestratorError> {
    match verify_landed(landed, file).await {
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
        verified => verified.map(|()| true),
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
