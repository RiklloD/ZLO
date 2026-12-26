//! Document metadata, hygiene, write options, and `.config` inheritance.

use std::collections::HashMap;

use ironclaw_filesystem::{FilesystemError, FilesystemOperation};

use crate::path::{memory_error, valid_memory_path};
use crate::repo::MemoryDocumentRepository;
use ironclaw_memory::MemoryDocumentPath;
use ironclaw_memory::{CONFIG_FILE_NAME, DocumentMetadata};

/// Options resolved by the memory backend before persisting a document write.
#[derive(Debug, Clone, Default)]
pub struct MemoryWriteOptions {
    pub metadata: DocumentMetadata,
    pub changed_by: Option<String>,
}

impl MemoryWriteOptions {
    pub fn set_changed_by(mut self, changed_by: impl Into<String>) -> Self {
        self.changed_by = Some(changed_by.into());
        self
    }
}

/// Backend-facing options for a document write.
#[derive(Debug, Clone, Default)]
pub struct MemoryBackendWriteOptions {
    pub metadata_overlay: Option<DocumentMetadata>,
}

impl MemoryBackendWriteOptions {
    /// Backend write options carrying a metadata overlay.
    pub fn with_metadata_overlay(metadata_overlay: Option<DocumentMetadata>) -> Self {
        Self { metadata_overlay }
    }
}

pub(crate) async fn resolve_document_metadata<R>(
    repository: &R,
    path: &MemoryDocumentPath,
) -> Result<DocumentMetadata, FilesystemError>
where
    R: MemoryDocumentRepository + ?Sized,
{
    let doc_meta = repository
        .read_document_metadata(path)
        .await?
        .unwrap_or_else(|| serde_json::json!({}));
    let base = read_nearest_config(repository, path)
        .await?
        .unwrap_or_else(|| serde_json::json!({}));
    Ok(DocumentMetadata::from_value(&DocumentMetadata::merge(
        &base, &doc_meta,
    )))
}

/// The metadata of the nearest `.config` above `path`. Asks for the few
/// places that can hold one, never for the scope's documents: this runs
/// several times on every write, and an account keeps one document per prompt.
async fn read_nearest_config<R>(
    repository: &R,
    path: &MemoryDocumentPath,
) -> Result<Option<serde_json::Value>, FilesystemError>
where
    R: MemoryDocumentRepository + ?Sized,
{
    for candidate in config_candidates(path.relative_path()) {
        let config =
            MemoryDocumentPath::from_scope(path.scope().clone(), candidate).map_err(|error| {
                memory_error(
                    valid_memory_path(),
                    FilesystemOperation::ReadFile,
                    error.to_string(),
                )
            })?;
        let metadata = repository.read_document_metadata(&config).await;
        if matches!(metadata, Ok(None)) {
            continue;
        }
        // A metadata sidecar counts, or fails the write when it cannot be
        // read, only while its `.config` document exists.
        if repository.contains_document(&config).await? {
            return metadata;
        }
    }
    Ok(None)
}

pub(crate) fn is_config_path(path: &str) -> bool {
    path.rsplit('/').next().unwrap_or(path) == CONFIG_FILE_NAME
}

/// Every `.config` that applies to `path`, nearest first.
fn config_candidates(path: &str) -> impl Iterator<Item = String> + '_ {
    path.rmatch_indices('/')
        .filter_map(|(at, _)| path.get(..at))
        .map(|folder| format!("{folder}/{CONFIG_FILE_NAME}"))
        .chain(std::iter::once(CONFIG_FILE_NAME.to_string()))
}

pub(crate) fn find_nearest_config(
    path: &str,
    configs: &HashMap<String, serde_json::Value>,
) -> Option<serde_json::Value> {
    config_candidates(path).find_map(|candidate| configs.get(&candidate).cloned())
}
