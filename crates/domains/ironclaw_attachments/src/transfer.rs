//! Bounded inbound file transfers, shared by the gateway and the landing service.
use ironclaw_product_contracts::descriptors::ProductSurfaceCommandDescriptor;
use serde::{Deserialize, Serialize};

/// Clients send raw bytes over HTTP. Only the JSON product boundary
/// uses base64, one bounded part at a time. Do not log the payload.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AttachmentChunk {
    pub thread_id: String,
    pub upload_id: String,
    pub offset: u64,
    pub total: u64,
    pub sha256: String,
    pub data_base64: String,
}

/// The end of the verified byte range, exclusive.
#[derive(Serialize, Deserialize)]
pub struct AttachmentChunkAck {
    pub next: u64,
}

pub const ATTACHMENT_CHUNK_BYTES: usize = 4 * 1024 * 1024;
pub const ATTACHMENT_CHUNK_COMMAND: ProductSurfaceCommandDescriptor<
    AttachmentChunk,
    AttachmentChunkAck,
> = ProductSurfaceCommandDescriptor::new("attachment.chunk");
