//! Remote thread attachments. Only a complete, checked file can be resolved
//! by a turn or queue edit. The link is scoped to the caller and thread.
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use ironclaw_attachments::transfer::{ATTACHMENT_CHUNK_BYTES, AttachmentChunk, AttachmentChunkAck};
use ironclaw_common::hashing::sha256_hex;
use ironclaw_host_api::ids::ThreadId;
use ironclaw_orchestrator::model::ThreadScope;
use ironclaw_product_contracts::inbound_requests::ProductSubmitTurnRequest;
use ironclaw_product_contracts::surface::{
    ProductSurfaceError as Error, ProductSurfaceValidationCode,
};
use uuid::Uuid;

use super::OrchestratedProductSurface;

const PREFIX: &str = "zlo-upload:";
const EXPIRY: Duration = Duration::from_secs(24 * 3600);

fn invalid() -> Error {
    Error::validation(
        "attachments.upload",
        ProductSurfaceValidationCode::InvalidValue,
    )
}

fn location(
    root: &Path,
    scope: &ThreadScope,
    thread: &ThreadId,
    id: &str,
    total: u64,
) -> Result<PathBuf, Error> {
    let id = Uuid::parse_str(id).map_err(|error| {
        tracing::debug!(%error, "invalid attachment transfer id");
        invalid()
    })?;
    if id.is_nil() {
        return Err(invalid());
    }
    let key = serde_json::to_vec(&(scope, thread, id, total)).map_err(Error::internal_from)?;
    Ok(root
        .join(".incoming")
        .join(format!("{}.ready", sha256_hex(&key))))
}

impl OrchestratedProductSurface {
    pub(super) async fn upload_chunk(
        &self,
        scope: &ThreadScope,
        part: AttachmentChunk,
    ) -> Result<AttachmentChunkAck, Error> {
        let thread = self
            .owned(&part.thread_id, scope)
            .await
            .map_err(|error| {
                if error.code().ends_with("not_found") {
                    Error::not_found()
                } else {
                    Error::internal_from(error)
                }
            })?
            .thread_id;
        self.engine
            .refuse_moved(&thread)
            .await
            .map_err(super::moves::refusal)?;
        let root = self.home().map_err(Error::internal_from)?.attachments();
        let dest = location(&root, scope, &thread, &part.upload_id, part.total)?;
        let chunk = ATTACHMENT_CHUNK_BYTES as u64;
        if part.total > i64::MAX as u64
            || part.offset >= part.total.max(1)
            || !part.offset.is_multiple_of(chunk)
            || part.data_base64.len() > ATTACHMENT_CHUNK_BYTES.div_ceil(3) * 4
        {
            return Err(invalid());
        }
        // File locking, hashing and read-back all run off the async executor.
        tokio::task::spawn_blocking(move || {
            let bytes = STANDARD.decode(part.data_base64).map_err(|error| {
                tracing::debug!(%error, "invalid attachment chunk");
                invalid()
            })?;
            if bytes.len() as u64 != chunk.min(part.total - part.offset)
                || sha256_hex(&bytes) != part.sha256
            {
                return Err(invalid());
            }
            append(&dest, part.offset, part.total, &bytes)
        })
        .await
        .map_err(Error::internal_from)?
    }

    /// Resolve the opaque handle before the existing path-attachment pipeline.
    /// A handle is never an absolute path supplied by the sending computer.
    pub(super) async fn resolve_uploads(
        &self,
        scope: &ThreadScope,
        thread: &ThreadId,
        body: &mut ProductSubmitTurnRequest,
    ) -> Result<Vec<usize>, Error> {
        let mut slots = Vec::new();
        let inline = body
            .attachments
            .iter()
            .filter(|file| file.path.is_none())
            .count();
        for (slot, file) in body.attachments.iter_mut().enumerate() {
            let Some(handle) = file.path.as_deref().and_then(|p| p.strip_prefix(PREFIX)) else {
                continue;
            };
            if inline + slots.len() >= ironclaw_attachments::DEFAULT_ATTACHMENT_BUDGETS.max_count
                || !file.data_base64.is_empty()
                || file
                    .filename
                    .as_ref()
                    .is_none_or(|n| n.trim().is_empty() || n.len() > 256 || n.contains(['/', '\0']))
            {
                return Err(invalid());
            }
            let (id, size) = handle.split_once(':').ok_or_else(invalid)?;
            let total = size.parse::<u64>().map_err(|error| {
                tracing::debug!(%error, "invalid attachment length");
                invalid()
            })?;
            let root = self.home().map_err(Error::internal_from)?.attachments();
            let dest = location(&root, scope, thread, id, total)?;
            let meta = tokio::fs::symlink_metadata(&dest).await.map_err(|error| {
                tracing::debug!(%error, "completed upload unavailable");
                invalid()
            })?;
            if !meta.is_file() || meta.len() != total {
                return Err(invalid());
            }
            slots.push(slot);
            file.path = Some(dest.into_os_string().into_string().map_err(|path| {
                tracing::debug!(length = path.len(), "non-UTF8 attachment root");
                invalid()
            })?);
        }
        Ok(slots)
    }
}

/// A retry repeats the first part under the same id and learns the next
/// offset. Never accept a different prefix, gaps, or writes to a sealed file.
fn append(dest: &Path, offset: u64, total: u64, data: &[u8]) -> Result<AttachmentChunkAck, Error> {
    let dir = dest.parent().ok_or_else(invalid)?;
    let staging = dest.with_extension("part");
    if offset == 0 {
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder
            .recursive(true)
            .create(dir)
            .map_err(Error::internal_from)?;
        if !dir
            .symlink_metadata()
            .map_err(Error::internal_from)?
            .is_dir()
        {
            return Err(invalid());
        }
        expire(dir).map_err(Error::internal_from)?;
    }
    let sealed = dest.try_exists().map_err(Error::internal_from)?;
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true)
        .write(!sealed)
        .create(!sealed && offset == 0);
    ironclaw_host_os::file::no_follow(ironclaw_host_os::file::private(&mut opts));
    let mut file = opts
        .open(if sealed { dest } else { &staging })
        .map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                tracing::debug!(%error, "missing upload prefix");
                invalid()
            } else {
                Error::internal_from(error)
            }
        })?;
    file.try_lock().map_err(Error::internal_from)?;
    let meta = file.metadata().map_err(Error::internal_from)?;
    if !meta.file_type().is_file() {
        return Err(invalid());
    }
    let len = meta.len();
    let end = offset + data.len() as u64;
    if len > total || offset > len || (sealed && len != total) {
        return Err(invalid());
    }
    if len < end {
        // No sparse writes. A short last write can be replaced from its boundary.
        #[cfg(unix)]
        {
            let stat = rustix::fs::fstatvfs(&file).map_err(Error::internal_from)?;
            let free = stat.f_bavail.saturating_mul(stat.f_frsize);
            if free < (total - len).saturating_add(256 * 1024 * 1024) {
                return Err(Error::validation(
                    "attachments.disk_space",
                    ProductSurfaceValidationCode::TooLong,
                ));
            }
        }
        file.seek(SeekFrom::Start(offset))
            .map_err(Error::internal_from)?;
        file.write_all(data).map_err(Error::internal_from)?;
    }
    file.seek(SeekFrom::Start(offset))
        .map_err(Error::internal_from)?;
    let mut saved = vec![0; data.len()];
    file.read_exact(&mut saved).map_err(Error::internal_from)?;
    if saved != data {
        return Err(invalid());
    }
    let next = len.max(end);
    if !sealed && next == total {
        file.sync_all().map_err(Error::internal_from)?;
        // Publish without overwriting an existing upload.
        std::fs::hard_link(&staging, dest).map_err(Error::internal_from)?;
        std::fs::remove_file(staging).map_err(Error::internal_from)?;
        // Each landing links this inode. Protect it against incidental writes
        // by tools working with the thread's copy.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(std::fs::Permissions::from_mode(0o400))
                .map_err(Error::internal_from)?;
        }
    }
    // A process may have been interrupted in the middle of a write. Only
    // advertise whole parts until the final, possibly short part is sealed.
    let next = if next == total {
        next
    } else {
        next - next % ATTACHMENT_CHUNK_BYTES as u64
    };
    Ok(AttachmentChunkAck { next })
}

/// Clear abandoned transfers on subsequent uploads. A landed file has
/// its own directory entry in the thread, outside the staging directory.
fn expire(dir: &Path) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if !path
            .file_stem()
            .and_then(|s| s.to_str())
            .is_some_and(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            || !matches!(
                path.extension().and_then(|x| x.to_str()),
                Some("part" | "ready")
            )
        {
            continue;
        }
        let meta = match entry.metadata() {
            Ok(meta) => meta,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        if meta.is_file()
            && meta.modified()?.elapsed().is_ok_and(|age| age > EXPIRY)
            && let Err(error) = std::fs::remove_file(path)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            return Err(error);
        }
    }
    Ok(())
}
