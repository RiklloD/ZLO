//! Memory path grammar, scope, and validation.
//!
//! The public scope/path value types and segment/relative-path validators moved
//! to `ironclaw_memory` and are re-exported below. The repository-facing
//! virtual-path parser and the sanitized backend-error helpers stay here because
//! they depend on `ironclaw_filesystem`.

use std::sync::OnceLock;

use ironclaw_filesystem::{FilesystemError, FilesystemOperation};
use ironclaw_host_api::path::VirtualPath;
use ironclaw_memory::MemoryDocumentScope;

pub(crate) fn memory_backend_unsupported(
    scope: &MemoryDocumentScope,
    operation: FilesystemOperation,
    reason: impl Into<String>,
) -> FilesystemError {
    memory_error(
        scope
            .virtual_prefix()
            .unwrap_or_else(|_| valid_memory_path()),
        operation,
        reason,
    )
}

pub(crate) fn memory_error(
    path: VirtualPath,
    operation: FilesystemOperation,
    reason: impl Into<String>,
) -> FilesystemError {
    let reason = sanitize_memory_backend_reason(reason.into());
    FilesystemError::Backend {
        path,
        operation,
        reason,
    }
}

const MEMORY_BACKEND_DETAIL_MARKERS: &[&str] = &[
    "no such table",
    "drop table",
    "sql",
    "sqlite",
    "libsql",
    "postgres error",
    "database error",
    "connection refused",
    "timeout",
    "host=",
    "port=",
    "reborn_memory_",
    "/tmp/",
    "/var/folders/",
    "/private/",
    "/workspace/",
    "/home/",
    "\\appdata\\",
];

fn sanitize_memory_backend_reason(reason: String) -> String {
    let lower = reason.to_ascii_lowercase();
    if MEMORY_BACKEND_DETAIL_MARKERS
        .iter()
        .any(|marker| lower.as_str().contains(marker))
    {
        "memory backend operation failed".to_string()
    } else {
        reason
    }
}

pub(crate) fn valid_memory_path() -> VirtualPath {
    static MEMORY_PATH: OnceLock<VirtualPath> = OnceLock::new();
    // safety: `/memory` is a registered VIRTUAL_ROOT in ironclaw_host_api::path.
    // If construction fails, host_api's VIRTUAL_ROOTS list is out of sync with
    // this crate at build time, which is a build-system invariant violation.
    MEMORY_PATH
        .get_or_init(|| VirtualPath::new("/memory").expect("/memory is a registered VIRTUAL_ROOT")) // safety: `/memory` is a registered VIRTUAL_ROOT.
        .clone()
}
