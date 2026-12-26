//! The attachment landing/read ports.
//!
//! These are declared here, next to the landing routine they front, rather than
//! in `ironclaw_assistant` (PROPOSAL §6.4.9, "the single landing routine **plus
//! its ports**" — ending the three-crate spread where the contract, the routine
//! and the adapter each lived in a different crate). The implementations stay
//! wherever the behavior does: [`crate::ProjectScopedAttachmentLander`] is the
//! default one, over a project-scoped `ScopedFilesystem`.
//!
//! They error with [`ProductSurfaceError`] because the caller that fails is a
//! product surface — the WebUI bytes endpoint maps
//! [`ProductSurfaceErrorCode::NotFound`](ironclaw_product_contracts::surface::ProductSurfaceErrorCode)
//! straight onto its 404. Narrowing the ports onto an attachment-owned error
//! would move that HTTP status mapping, which is a behavior change and belongs
//! to its own slice; `ironclaw_product_contracts` is the *neutral* product-tier
//! contract crate and sits in the `contracts` layer, so naming it here is a
//! downward edge like `host_api`.

use async_trait::async_trait;
use ironclaw_common::AttachmentRef;
use ironclaw_host_api::attachment::InboundAttachment;
use ironclaw_product_contracts::surface::ProductSurfaceError;
use ironclaw_threads::ThreadScope;

/// What one [`InboundAttachmentLander::cleanup_stale`] pass reconciled.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AttachmentCleanupReport {
    pub scanned_batches: usize,
    pub deleted_batches: usize,
}

/// Lands inbound attachment bytes into durable, agent-accessible storage and
/// returns the transcript references to persist on the user message.
///
/// Injected by host composition, which owns the project-scoped filesystem
/// authority. `message_id` is a stable per-message id (the idempotency key)
/// used only to disambiguate the storage path; the implementation writes
/// through the same `MountView` the agent's file tools resolve through, so
/// landed bytes are readable by `file_read`/`list_dir` in later turns.
#[async_trait]
pub trait InboundAttachmentLander: Send + Sync {
    async fn land(
        &self,
        thread_scope: &ThreadScope,
        message_id: &str,
        attachments: Vec<InboundAttachment>,
    ) -> Result<Vec<AttachmentRef>, ProductSurfaceError>;

    /// Remove one complete batch previously returned by [`Self::land`].
    ///
    /// The inbound workflow calls this only when durable message acceptance
    /// fails after landing. Implementations must constrain deletion to the
    /// batch represented by `attachments`; they must never sweep unrelated
    /// workspace paths. A batch that was landed more than once stays, because the
    /// message of another landing may already reference it.
    async fn rollback(
        &self,
        thread_scope: &ThreadScope,
        attachments: &[AttachmentRef],
    ) -> Result<(), ProductSurfaceError>;

    /// Reconcile old committed batches against an exhaustive set of durable
    /// attachment storage keys for this exact thread scope.
    ///
    /// Callers must skip this operation when their reference scan was
    /// truncated. The complete snapshot may include attachment domains the
    /// implementation does not own, such as agent-created outbound workspace
    /// files; implementations ignore those references and fail closed when no
    /// owned reference proves the snapshot usable. Implementations keep a
    /// reconciliation window and bounded filesystem scan so recent in-flight
    /// work and unrelated workspace paths are never removed.
    ///
    /// Several thread scopes can share one workspace, so implementations delete
    /// a batch only when it carries a record that this exact scope landed it, and
    /// landed it once. A batch without a record, or with a different one, stays.
    async fn cleanup_stale(
        &self,
        thread_scope: &ThreadScope,
        referenced_storage_keys: &[String],
    ) -> Result<AttachmentCleanupReport, ProductSurfaceError>;
}

/// Reads a landed attachment's bytes back for the WebUI bytes endpoint. The
/// read counterpart of [`InboundAttachmentLander`]: host composition implements
/// it over the same project-scoped workspace filesystem the lander wrote
/// through, so `storage_key` is re-scoped through that mount authority and never
/// treated as a host path.
#[async_trait]
pub trait InboundAttachmentReader: Send + Sync {
    async fn read(
        &self,
        thread_scope: &ThreadScope,
        storage_key: &str,
    ) -> Result<Vec<u8>, ProductSurfaceError>;
}
