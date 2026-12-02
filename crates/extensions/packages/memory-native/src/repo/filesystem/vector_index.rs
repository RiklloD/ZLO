//! Per-embedding-space `Vector` index declaration for memory search.
//!
//! Search declares `IndexKind::Vector { dim }` named
//! `memory_chunks_<space key>` at the scope prefix for the query's
//! embedding space. A backend with a native ANN index (libSQL vector index,
//! PostgreSQL pgvector HNSW) then proposes an oversampled candidate pool;
//! every backend still ranks by exact cosine (filesystem `CONTRACT.md`
//! invariant 10), so the relevance floor and fusion below are unchanged.
//! Backends cache a declared spec, so re-declaring it on every search costs
//! no DDL and no libSQL writer.

use super::*;

impl<F> FilesystemMemoryDocumentRepository<F>
where
    F: RootFilesystem + ?Sized + 'static,
{
    /// Declare the `Vector` index for the embedding space stored under
    /// `vector_key`, sized to the query `vector`. The index only accelerates
    /// candidate selection — search is correct without it — so a failure is
    /// logged and search proceeds on the backend's exact scan.
    pub(super) async fn ensure_vector_index(
        &self,
        prefix: &VirtualPath,
        vector_key: &IndexKey,
        vector: &[f32],
    ) {
        let Ok(dim) = u32::try_from(vector.len()) else {
            return;
        };
        if dim == 0 {
            return;
        }
        let Ok(name) = IndexName::new(format!("memory_chunks_{}", vector_key.as_str())) else {
            return;
        };
        let spec = IndexSpec::new(name, vec![vector_key.clone()], IndexKind::Vector { dim });
        if let Err(error) = self.filesystem.ensure_index(prefix, &spec).await {
            // silent-ok: optional ANN accelerator; the vector query that
            // follows is served by the exact scan and surfaces any real
            // backend fault itself.
            tracing::debug!(%error, "memory vector index declaration failed; using exact scan");
        }
    }
}
