//! Resolve the project-scoped path an attachment lands at.

use ironclaw_filesystem::FilesystemError;
use ironclaw_host_api::{error::HostApiError, path::ScopedPath};

/// Subdirectory, under the project mount, where landed attachments live.
pub const ATTACHMENTS_DIR: &str = "attachments";

/// Defensive ceiling on the size of a single landed attachment (25 MiB).
///
/// This is a sane default callers may pass to [`crate::land_inbound_attachments`], not a policy
/// authority — channel adapters that know their own provider limits should pass
/// a tighter bound. It exists so the leaf write routine always has *some* cap
/// rather than persisting an unbounded `Vec<u8>`.
pub const DEFAULT_MAX_ATTACHMENT_BYTES: usize = 25 * 1024 * 1024;

/// Failure landing an attachment into the project filesystem.
#[derive(Debug, thiserror::Error)]
pub enum AttachmentLandingError {
    /// The resolved attachment path was not a valid scoped path (e.g. the
    /// project alias was malformed). Sanitization plus [`ScopedPath`] parsing
    /// make attacker-controlled traversal unreachable, so this is a
    /// configuration error, not a user-input error.
    #[error("invalid attachment path: {0}")]
    InvalidPath(#[from] HostApiError),
    /// The attachment exceeds the caller-supplied `max_bytes`. Rejected before
    /// any write so an oversized upload cannot grow project storage without
    /// bound — the write-side counterpart to `read_bytes_bounded`.
    #[error("attachment is {size} bytes, over the {max} byte limit")]
    TooLarge { size: usize, max: usize },
    /// The batch carries more attachments than the shared host policy permits.
    #[error("attachment batch has {count} files, over the {max} file limit")]
    TooMany { count: usize, max: usize },
    /// The complete batch exceeds the shared aggregate byte budget.
    #[error("attachment batch is {size} bytes, over the {max} byte limit")]
    BatchTooLarge { size: usize, max: usize },
    /// Writing through the scoped filesystem failed. Notably
    /// [`FilesystemError::PermissionDenied`] when the project `MountView` lacks
    /// a write grant — landing fails closed rather than escaping the authority.
    #[error("failed to write attachment bytes: {0}")]
    Write(#[from] FilesystemError),
}

/// Identifying metadata for one attachment being landed.
///
/// Every user-influenced field is sanitized into a single safe path segment
/// before it reaches the filesystem; see [`sanitize_attachment_segment`].
#[derive(Debug, Clone, Copy)]
pub struct AttachmentLanding<'a> {
    /// Stable id of the message the attachment belongs to.
    pub message_id: &'a str,
    /// Zero-based index of this attachment within its message. Always rendered
    /// into the landed path (1-based) so two attachments on one message never
    /// collide, even when they share a filename, and it supplies the fallback
    /// filename when `filename` is absent.
    pub index: usize,
    /// Original filename, when the source provided one.
    pub filename: Option<&'a str>,
    /// Canonical extension (no dot) used to synthesize a filename when
    /// `filename` is absent — typically resolved from the attachment format
    /// registry by the caller. Falls back to `bin` when empty.
    pub fallback_extension: &'a str,
}

/// Collapse a raw, possibly attacker-controlled string into one safe path
/// segment: keep ASCII alphanumerics and `.`/`-`/`_`, replace everything else
/// with `_`, then trim leading/trailing dots (which neutralizes `..` and
/// hidden-file segments). An empty result becomes `attachment`.
fn sanitize_attachment_segment(raw: &str) -> String {
    let sanitized: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let sanitized = sanitized.trim_matches('.');
    if sanitized.is_empty() {
        "attachment".to_string()
    } else {
        sanitized.to_string()
    }
}

/// Filename portion of the landed path: the sanitized original name, or a
/// synthesized `attachment.{ext}` when the source provided none. Uniqueness
/// across attachments is carried by the index prefix in the path, not here.
fn attachment_filename(landing: &AttachmentLanding<'_>) -> String {
    match landing.filename {
        Some(name) => sanitize_attachment_segment(name),
        None => {
            let ext = sanitize_attachment_segment(landing.fallback_extension);
            let ext = if ext == "attachment" {
                "bin".to_string()
            } else {
                ext
            };
            format!("attachment.{ext}")
        }
    }
}

/// Build the batch directory for one inbound message:
/// `{project_alias}/attachments/{date}/{message_id}`.
pub fn attachment_batch_scoped_path(
    project_alias: &str,
    date: &str,
    message_id: &str,
) -> Result<ScopedPath, AttachmentLandingError> {
    let date = sanitize_attachment_segment(date);
    let message_id = sanitize_attachment_segment(message_id);
    let full = format!(
        "{}/{ATTACHMENTS_DIR}/{date}/{message_id}",
        project_alias.trim_end_matches('/')
    );
    ScopedPath::new(full).map_err(AttachmentLandingError::InvalidPath)
}

/// Build the [`ScopedPath`] an attachment lands at:
/// `{project_alias}/attachments/{date}/{message_id}/{index}-{filename}`, where
/// `index` is the 1-based attachment index so two attachments on one message
/// never collide even when they share a filename.
///
/// Every segment derived from the message or the upload is sanitized, and
/// [`ScopedPath::new`] additionally rejects path traversal and raw host paths,
/// so the result is always contained under `project_alias`.
pub fn attachment_scoped_path(
    project_alias: &str,
    date: &str,
    landing: &AttachmentLanding<'_>,
) -> Result<ScopedPath, AttachmentLandingError> {
    let batch = attachment_batch_scoped_path(project_alias, date, landing.message_id)?;
    let index = landing.index + 1;
    let filename = attachment_filename(landing);
    let full = format!("{}/{index}-{filename}", batch.as_str());
    ScopedPath::new(full).map_err(AttachmentLandingError::InvalidPath)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn landing<'a>(message_id: &'a str, filename: Option<&'a str>) -> AttachmentLanding<'a> {
        AttachmentLanding {
            message_id,
            index: 0,
            filename,
            fallback_extension: "png",
        }
    }

    #[test]
    fn sanitize_neutralizes_separators_dots_and_empties() {
        assert_eq!(sanitize_attachment_segment("report.pdf"), "report.pdf");
        assert_eq!(sanitize_attachment_segment("a b/c"), "a_b_c");
        // Separators become `_`; only *leading/trailing* dots are trimmed, so an
        // interior `..` survives as literal filename chars (harmless — it is not
        // a `/../` path segment) while a segment that is *only* dots collapses.
        assert_eq!(sanitize_attachment_segment("../../etc"), "_.._etc");
        assert_eq!(sanitize_attachment_segment(".."), "attachment");
        assert_eq!(sanitize_attachment_segment(""), "attachment");
        assert_eq!(sanitize_attachment_segment("résumé.txt"), "r_sum_.txt");
    }

    #[test]
    fn uuid_message_ids_are_sanitization_stable_so_distinct_messages_never_alias() {
        // In production `message_id` is a v4 UUID (Display = lowercase hex +
        // hyphens). `sanitize_attachment_segment` keeps `[alnum.-_]`, so a UUID
        // passes through unchanged — two distinct message ids can never collapse
        // to one path segment. Path uniqueness is carried by (message_id, index);
        // the filename segment is cosmetic and its lossy sanitization cannot
        // cause an overwrite because no two attachments share that prefix.
        let uuid = "f47ac10b-58cc-4372-a567-0e02b2c3d479";
        assert_eq!(sanitize_attachment_segment(uuid), uuid);
        let other = "a1b2c3d4-0000-4000-8000-000000000000";
        assert_ne!(
            sanitize_attachment_segment(uuid),
            sanitize_attachment_segment(other),
            "distinct uuid message ids must not alias to one path segment"
        );
    }

    #[test]
    fn scoped_path_is_built_under_the_project_mount() {
        let path = attachment_scoped_path(
            "/workspace",
            "2026-06-09",
            &landing("msg1", Some("report.pdf")),
        )
        .unwrap();
        assert_eq!(
            path.as_str(),
            "/workspace/attachments/2026-06-09/msg1/1-report.pdf"
        );
    }

    #[test]
    fn scoped_path_synthesizes_filename_when_absent() {
        let mut meta = landing("msg1", None);
        meta.index = 2;
        meta.fallback_extension = "jpg";
        let path = attachment_scoped_path("/workspace", "2026-06-09", &meta).unwrap();
        assert_eq!(
            path.as_str(),
            "/workspace/attachments/2026-06-09/msg1/3-attachment.jpg"
        );
    }

    #[test]
    fn same_named_attachments_on_one_message_never_collide() {
        let mut first = landing("msg1", Some("report.pdf"));
        first.index = 0;
        let mut second = landing("msg1", Some("report.pdf"));
        second.index = 1;
        let first = attachment_scoped_path("/workspace", "2026-06-09", &first).unwrap();
        let second = attachment_scoped_path("/workspace", "2026-06-09", &second).unwrap();
        assert_eq!(
            first.as_str(),
            "/workspace/attachments/2026-06-09/msg1/1-report.pdf"
        );
        assert_eq!(
            second.as_str(),
            "/workspace/attachments/2026-06-09/msg1/2-report.pdf"
        );
        assert_ne!(
            first.as_str(),
            second.as_str(),
            "same-named attachments must land at distinct paths"
        );
    }

    #[test]
    fn scoped_path_contains_traversal_inside_the_mount() {
        // A filename and message id trying to escape are sanitized to safe
        // segments and the path stays under the project alias.
        let path = attachment_scoped_path(
            "/workspace",
            "2026-06-09",
            &landing("../../escape", Some("../../../etc/passwd")),
        )
        .unwrap();
        assert!(
            path.as_str().starts_with("/workspace/attachments/"),
            "path escaped the mount: {}",
            path.as_str()
        );
        // What matters for traversal is that no path *segment* is `..`; an
        // interior `..` inside the filename segment is just literal bytes.
        assert!(
            !path.as_str().split('/').any(|segment| segment == ".."),
            "path retained a `..` traversal segment: {}",
            path.as_str()
        );
    }
}
