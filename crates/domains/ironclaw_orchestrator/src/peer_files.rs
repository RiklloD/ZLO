//! `t3_files`: file access on a linked computer. The computer that holds
//! the file answers `list`, `read` and `fetch` through its peer receiver
//! (`crate::peer_receiver`), never a route of its own; `fetch` then lands
//! the bytes at a new path on the calling computer, and `send` (operate
//! access and up) lands a file from here at a new path there. Paths are
//! canonicalized before anything is read or written, credential stores and
//! ZLO's own data are refused on both ends, a file is only ever created
//! (never overwritten, never through a symlink), and every answer is
//! bounded.

use std::path::{Path, PathBuf};

use base64::Engine as _;
use ironclaw_product_contracts::peer::PeerLinkSummary;
use serde_json::{Value, json};

use crate::engine::{CallContext, Engine, Result};
use crate::error::OrchestratorError;

/// Entries one `list` returns at most.
const LIST_MAX: usize = 500;
/// Lines one `read` returns by default and at most.
const READ_LINES_DEFAULT: usize = 400;
const READ_LINES_MAX: usize = 2_000;
/// Bytes of text one `read` returns at most.
const READ_TEXT_MAX: usize = 256 * 1024;
/// Largest file `read` or `fetch` opens.
const FILE_MAX: u64 = 8 * 1024 * 1024;

/// Path endings that are ZLO's own or a database's, beyond the shared
/// credential denylist (`ironclaw_safety::sensitive_paths`).
const PRIVATE_ENDINGS: [&str; 12] = [
    "/webui-token",
    "/credentials",
    "/credentials.json",
    "/credentials.toml",
    "/rclone.conf",
    ".db",
    ".db-wal",
    ".db-shm",
    ".db-journal",
    ".sqlite",
    ".sqlite3",
    ".sqlite-wal",
];
/// Folders holding ZLO's data or local tool credentials (threads, tokens,
/// secrets, keyrings, signing keys).
const PRIVATE_DIRS: [&str; 6] = [
    "/.zlo",
    "/.zlo-mobile",
    "/.ironclaw",
    "/.gemini",
    "/.t3",
    "/keyrings",
];

/// Magic header of SQLite 3 database files (covers extensionless DBs such as
/// browser `Cookies`, `Login Data`, `Web Data`, `History`).
const SQLITE_MAGIC: &[u8; 16] = b"SQLite format 3\0";

fn refused(path: &str) -> OrchestratorError {
    OrchestratorError::request(
        "file_refused",
        format!(
            "{path} may hold secrets (keys, tokens, credentials, databases, ZLO data) and is never read over a link."
        ),
    )
}

/// Whether `path` (lexical or canonical) must never be read over a link.
pub(crate) fn is_private(path: &Path) -> bool {
    let text = path.to_string_lossy().replace('\\', "/");
    if ironclaw_safety::sensitive_paths::is_sensitive_path_str(&text) {
        return true;
    }
    let lower = text.to_ascii_lowercase();
    if let Ok(zlo_home) = std::env::var("ZLO_HOME") {
        let home_norm = zlo_home
            .trim()
            .replace('\\', "/")
            .trim_end_matches('/')
            .to_ascii_lowercase();
        if !home_norm.is_empty()
            && (lower == home_norm || lower.starts_with(&format!("{home_norm}/")))
        {
            return true;
        }
    }
    PRIVATE_ENDINGS.iter().any(|end| lower.ends_with(end))
        || PRIVATE_DIRS
            .iter()
            .any(|dir| lower.ends_with(dir) || lower.contains(&format!("{dir}/")))
}

/// `raw` as an absolute path, `~` meaning this computer's home.
fn absolute(raw: &str) -> Result<PathBuf> {
    let raw = raw.trim();
    let path = match raw.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with(std::path::is_separator) => {
            let home = std::env::var_os("HOME")
                .ok_or_else(|| OrchestratorError::invalid("this computer has no home folder"))?;
            PathBuf::from(home).join(rest.trim_start_matches(std::path::is_separator))
        }
        _ => PathBuf::from(raw),
    };
    if !path.is_absolute() {
        return Err(OrchestratorError::invalid(
            "path must be absolute (or start with ~/)",
        ));
    }
    Ok(path)
}

/// The existing, allowed, canonical path `raw` names.
async fn resolve(raw: &str) -> Result<PathBuf> {
    let path = absolute(raw)?;
    if is_private(&path) {
        return Err(refused(raw));
    }
    let canonical = ironclaw_host_os::file::real_path_async(&path)
        .await
        .map_err(|e| {
            OrchestratorError::not_found("file_not_found", format!("{raw}: {}", e.kind()))
        })?;
    if is_private(&canonical) {
        return Err(refused(raw));
    }
    Ok(canonical)
}

/// The bytes of a regular file under [`FILE_MAX`], read through a single
/// opened handle with a hard byte bound so concurrent growth cannot bypass
/// the limit or race between `metadata` and `read`.
async fn file_bytes(path: &Path, raw: &str) -> Result<Vec<u8>> {
    use tokio::io::AsyncReadExt;
    let file = tokio::fs::File::open(path).await.map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            OrchestratorError::not_found("file_not_found", format!("{raw}: {}", e.kind()))
        } else {
            OrchestratorError::request("file_unreadable", format!("{raw}: {}", e.kind()))
        }
    })?;
    let meta = file.metadata().await.map_err(|e| {
        OrchestratorError::request("file_unreadable", format!("{raw}: {}", e.kind()))
    })?;
    if !meta.is_file() {
        return Err(OrchestratorError::invalid(format!(
            "{raw} is not a file (list a folder)"
        )));
    }
    if meta.len() > FILE_MAX {
        return Err(OrchestratorError::request(
            "file_too_large",
            format!(
                "{raw} is {} bytes; t3_files reads at most {FILE_MAX}. Delegate the work there instead.",
                meta.len()
            ),
        ));
    }
    let mut bytes = Vec::with_capacity(usize::try_from(meta.len().min(64 * 1024)).unwrap_or(0));
    file.take(FILE_MAX + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(|e| {
            OrchestratorError::request("file_unreadable", format!("{raw}: {}", e.kind()))
        })?;
    if bytes.len() as u64 > FILE_MAX {
        return Err(OrchestratorError::request(
            "file_too_large",
            format!(
                "{raw} exceeds {FILE_MAX} bytes while being read; delegate the work there instead."
            ),
        ));
    }
    if bytes.starts_with(SQLITE_MAGIC) {
        return Err(refused(raw));
    }
    Ok(bytes)
}

fn count_arg(input: &Value, key: &str) -> Option<usize> {
    input[key]
        .as_u64()
        .and_then(|n| usize::try_from(n).ok())
        .filter(|n| *n > 0)
}

/// Answer one `t3_files` call on the computer that holds the files.
pub(crate) async fn serve(input: &Value) -> Result<Value> {
    if input["action"] == "send" {
        return receive(input).await;
    }
    let raw = input["path"]
        .as_str()
        .filter(|p| !p.trim().is_empty())
        .ok_or_else(|| OrchestratorError::invalid("path is required"))?;
    let path = resolve(raw).await?;
    match input["action"].as_str().unwrap_or_default() {
        "list" => list(&path, raw).await,
        "read" => {
            let bytes = file_bytes(&path, raw).await?;
            let text = String::from_utf8(bytes).map_err(|_| {
                OrchestratorError::request("binary_file", format!("{raw} is not text; fetch it."))
            })?;
            let offset = count_arg(input, "offset").unwrap_or(1);
            let limit = count_arg(input, "limit")
                .unwrap_or(READ_LINES_DEFAULT)
                .min(READ_LINES_MAX);
            Ok(read_lines(&path, &text, offset, limit))
        }
        "fetch" => {
            let bytes = file_bytes(&path, raw).await?;
            Ok(json!({
                "path": path.to_string_lossy(), "bytes": bytes.len(),
                "base64": base64::engine::general_purpose::STANDARD.encode(&bytes),
            }))
        }
        _ => Err(OrchestratorError::invalid(
            "action must be list, read, fetch or send",
        )),
    }
}

async fn list(path: &Path, raw: &str) -> Result<Value> {
    let mut dir = tokio::fs::read_dir(path)
        .await
        .map_err(|e| OrchestratorError::invalid(format!("{raw} cannot be listed: {}", e.kind())))?;
    let mut entries = Vec::new();
    let mut truncated = false;
    while let Some(entry) = dir.next_entry().await.map_err(|e| {
        OrchestratorError::request("file_unreadable", format!("{raw}: {}", e.kind()))
    })? {
        if is_private(&entry.path()) {
            continue;
        }
        if entries.len() == LIST_MAX {
            truncated = true;
            break;
        }
        let kind = match entry.file_type().await {
            Ok(t) if t.is_dir() => "dir",
            Ok(t) if t.is_symlink() => "symlink",
            Ok(_) => "file",
            Err(_) => "unknown",
        };
        let size = match entry.metadata().await {
            Ok(meta) if meta.is_file() => Some(meta.len()),
            _ => None,
        };
        entries.push(json!({
            "name": entry.file_name().to_string_lossy(), "kind": kind, "size": size,
        }));
    }
    entries.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    Ok(json!({"path": path.to_string_lossy(), "entries": entries, "truncated": truncated}))
}

/// Lines `offset..offset+limit` (1-based) of `text`, within [`READ_TEXT_MAX`].
fn read_lines(path: &Path, text: &str, offset: usize, limit: usize) -> Value {
    let total = text.lines().count();
    let mut out = String::new();
    let mut returned = 0;
    let mut line_clipped = false;
    for line in text.lines().skip(offset - 1).take(limit) {
        if out.len() + line.len() + 1 > READ_TEXT_MAX {
            if out.is_empty() {
                let mut end = READ_TEXT_MAX.min(line.len());
                while end > 0 && !line.is_char_boundary(end) {
                    end -= 1;
                }
                out.push_str(line.get(..end).unwrap_or_default());
                out.push('\n');
                returned = 1;
                line_clipped = true;
            }
            break;
        }
        out.push_str(line);
        out.push('\n');
        returned += 1;
    }
    json!({
        "path": path.to_string_lossy(), "offset": offset, "lines": returned,
        "totalLines": total, "truncated": line_clipped || offset - 1 + returned < total, "text": out,
    })
}

impl Engine {
    /// `t3_files action="fetch"`: the file from `link`, written to a new
    /// `dest_path` here.
    pub(crate) async fn fetch_file(
        &self,
        ctx: &CallContext,
        link: &PeerLinkSummary,
        input: &Value,
    ) -> Result<Value> {
        let raw_dest = input["dest_path"]
            .as_str()
            .filter(|p| !p.trim().is_empty())
            .ok_or_else(|| {
                OrchestratorError::invalid("fetch needs dest_path: where to put it here")
            })?;
        let dest = new_file_path(raw_dest).await?;
        let mut remote = input.clone();
        if let Some(map) = remote.as_object_mut() {
            map.remove("environment");
            map.remove("dest_path");
        }
        let value = self
            .call_peer(ctx, &link.environment_id, "t3_files", remote)
            .await?;
        if value["ok"] == Value::Bool(false) {
            return Ok(value);
        }
        let bytes = value["base64"]
            .as_str()
            .and_then(|b| base64::engine::general_purpose::STANDARD.decode(b).ok())
            .filter(|b| b.len() as u64 <= FILE_MAX)
            .ok_or_else(|| {
                OrchestratorError::request(
                    "bad_answer",
                    format!("{} sent no readable file.", link.label),
                )
            })?;
        let written = write_new(&dest, &bytes, raw_dest).await?;
        Ok(json!({
            "ok": true, "path": dest.to_string_lossy(), "bytes": written,
            "from": value["path"], "environment": link.label,
            "environmentId": link.environment_id,
        }))
    }

    /// `t3_files action="send"`: the file at `path` here, written to a new
    /// `dest_path` on `link`.
    pub(crate) async fn send_file(
        &self,
        ctx: &CallContext,
        link: &PeerLinkSummary,
        input: &Value,
    ) -> Result<Value> {
        let raw = input["path"]
            .as_str()
            .filter(|p| !p.trim().is_empty())
            .ok_or_else(|| OrchestratorError::invalid("path is required"))?;
        let raw_dest = input["dest_path"]
            .as_str()
            .filter(|p| !p.trim().is_empty())
            .ok_or_else(|| {
                OrchestratorError::invalid("send needs dest_path: where to put it there")
            })?;
        let source = resolve(raw).await?;
        let bytes = file_bytes(&source, raw).await?;
        let remote = json!({
            "action": "send", "path": raw_dest,
            "base64": base64::engine::general_purpose::STANDARD.encode(&bytes),
        });
        let value = self
            .call_peer(ctx, &link.environment_id, "t3_files", remote)
            .await?;
        if value["ok"] == Value::Bool(false) {
            return Ok(value);
        }
        Ok(json!({
            "ok": true, "path": value["path"], "bytes": value["bytes"],
            "from": source.to_string_lossy(), "environment": link.label,
            "environmentId": link.environment_id,
        }))
    }
}

/// The receiving end of `send`: the bytes at a new `path` here.
async fn receive(input: &Value) -> Result<Value> {
    let raw = input["path"]
        .as_str()
        .filter(|p| !p.trim().is_empty())
        .ok_or_else(|| OrchestratorError::invalid("path is required"))?;
    let dest = new_file_path(raw).await?;
    let bytes = input["base64"]
        .as_str()
        .filter(|b| b.len() as u64 <= FILE_MAX.div_ceil(3) * 4)
        .and_then(|b| base64::engine::general_purpose::STANDARD.decode(b).ok())
        .filter(|b| b.len() as u64 <= FILE_MAX)
        .ok_or_else(|| {
            OrchestratorError::request(
                "file_too_large",
                format!("send carries a file of at most {FILE_MAX} bytes, as base64"),
            )
        })?;
    if bytes.starts_with(SQLITE_MAGIC) {
        return Err(refused(raw));
    }
    let written = write_new(&dest, &bytes, raw).await?;
    Ok(json!({"ok": true, "path": dest.to_string_lossy(), "bytes": written}))
}

/// A new file's path from `raw`: its folder must exist (canonicalized),
/// and neither the lexical nor the canonical path may be private.
async fn new_file_path(raw: &str) -> Result<PathBuf> {
    let dest = absolute(raw)?;
    if is_private(&dest) {
        return Err(refused(raw));
    }
    let (Some(parent), Some(name)) = (dest.parent(), dest.file_name()) else {
        return Err(OrchestratorError::invalid("dest_path must name a file"));
    };
    let parent = ironclaw_host_os::file::real_path_async(parent)
        .await
        .map_err(|e| {
            OrchestratorError::invalid(format!("{raw}: its folder does not exist ({})", e.kind()))
        })?;
    let dest = parent.join(name);
    if is_private(&dest) {
        return Err(refused(raw));
    }
    Ok(dest)
}

/// Stage `bytes` into a sibling temp file, then atomically publish to `path`
/// only if `path` does not exist yet (never overwrites an existing file, never
/// follows a symlink at `path`, and never leaves a partial file on error).
async fn write_new(path: &Path, bytes: &[u8], raw: &str) -> Result<u64> {
    use tokio::io::AsyncWriteExt;
    let failed = |e: std::io::Error| {
        OrchestratorError::request("write_failed", format!("{raw}: {}", e.kind()))
    };
    let parent = path
        .parent()
        .ok_or_else(|| OrchestratorError::invalid("dest_path must name a file"))?;
    let tmp = parent.join(format!(".zlo-peer-{}.tmp", uuid::Uuid::new_v4().simple()));
    let write_res = async {
        let mut file = tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
            .await?;
        file.write_all(bytes).await?;
        file.flush().await?;
        // `hard_link` atomically fails with `AlreadyExists` if `path` (or a
        // symlink at `path`) exists, so it never overwrites or follows symlinks.
        tokio::fs::hard_link(&tmp, path).await?;
        Ok::<u64, std::io::Error>(bytes.len() as u64)
    }
    .await;
    if let Err(error) = tokio::fs::remove_file(&tmp).await {
        tracing::debug!(%error, "peer file temp cleanup failed");
    }
    write_res.map_err(failed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_and_zlo_data_are_private() {
        for path in [
            "/home/me/.ssh/id_ed25519",
            "/home/me/project/.env",
            "/home/me/.zlo/webui-token",
            "/home/me/.zlo",
            "/home/me/.ironclaw/reborn/state.db",
            "/srv/app/data.sqlite",
            "/home/me/.aws/credentials",
            "/home/me/.config/gh/hosts.yml",
            "/home/me/.gemini/oauth_creds.json",
            "/home/me/.zlo-mobile/release.keystore",
            "/home/me/.t3/userdata/secrets.json",
            "/home/me/.cargo/credentials.toml",
            "/home/me/.config/rclone/rclone.conf",
            "/home/me/.local/share/keyrings/login.keyring",
        ] {
            assert!(is_private(Path::new(path)), "{path}");
        }
        for path in [
            "/home/me/project/src/main.rs",
            "/home/me/.env.example",
            "/home/me/notes.md",
        ] {
            assert!(!is_private(Path::new(path)), "{path}");
        }
    }

    #[tokio::test]
    async fn sqlite_magic_header_is_refused_without_extension() {
        let dir = tempfile::tempdir().unwrap();
        let cookies = dir.path().join("Cookies");
        let mut bytes = SQLITE_MAGIC.to_vec();
        bytes.extend_from_slice(b"extra-table-data");
        std::fs::write(&cookies, bytes).unwrap();
        let err = file_bytes(&cookies, &cookies.display().to_string())
            .await
            .unwrap_err();
        assert_eq!(err.code(), "file_refused");
    }

    #[test]
    fn reads_are_bounded_by_lines() {
        let text = "a\nb\nc\nd\n";
        let view = read_lines(Path::new("/x"), text, 2, 2);
        assert_eq!(view["text"], "b\nc\n");
        assert_eq!(view["totalLines"], 4);
        assert_eq!(view["truncated"], true);
    }

    #[test]
    fn oversized_single_line_is_byte_clipped_not_empty() {
        let huge = "x".repeat(READ_TEXT_MAX + 128);
        let view = read_lines(Path::new("/x"), &huge, 1, 10);
        assert_eq!(view["lines"], 1);
        assert_eq!(view["truncated"], true);
        assert_eq!(view["text"].as_str().unwrap().len(), READ_TEXT_MAX + 1);
    }
}
