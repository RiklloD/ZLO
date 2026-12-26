//! Which documents exist, asked by path and without their contents.

use ironclaw_filesystem::{FilesystemError, FilesystemOperation, RootFilesystem};
use ironclaw_host_api::path::VirtualPath;
use ironclaw_memory::{MemoryDocumentPath, MemoryDocumentScope};

use super::{FilesystemMemoryDocumentRepository, META_SUFFIX, relative_is_sidecar};
use crate::path::{memory_error, valid_memory_path};
use crate::repo::MemoryDocumentRepository;

impl<F> FilesystemMemoryDocumentRepository<F>
where
    F: RootFilesystem + ?Sized + 'static,
{
    /// The documents of `scope` at or below `below`, without their contents.
    pub(super) async fn documents_at_or_below(
        &self,
        scope: &MemoryDocumentScope,
        below: &VirtualPath,
    ) -> Result<Vec<MemoryDocumentPath>, FilesystemError> {
        let prefix = scope.virtual_prefix().map_err(|error| {
            memory_error(
                valid_memory_path(),
                FilesystemOperation::ListDir,
                error.to_string(),
            )
        })?;
        let prefix = format!("{}/", prefix.as_str().trim_end_matches('/'));
        // Only true document records count: chunks, versions and metadata
        // sidecars are of other kinds.
        let found = match self
            .filesystem
            .record_paths(below, &Self::document_kind())
            .await
        {
            Ok(found) => found,
            Err(FilesystemError::NotFound { .. }) => Vec::new(),
            Err(error) => return Err(error),
        };
        Ok(found
            .iter()
            .filter_map(|found| found.as_str().strip_prefix(&prefix))
            // Defensive sibling-suffix filter: even though kind alone
            // should exclude these, the convention is small enough
            // that being explicit guards against any future
            // kind-less write landing on a sibling subtree.
            .filter(|relative| !relative.ends_with(META_SUFFIX) && !relative_is_sidecar(relative))
            .filter_map(|relative| {
                // silent-ok: a stored path outside today's grammar is no document
                MemoryDocumentPath::from_scope(scope.clone(), relative).ok()
            })
            .collect())
    }

    /// The only documents a write to `path` can collide with: those below it
    /// and those standing where it needs a folder. Asked for by path, so a
    /// write costs the same however many documents the scope holds.
    pub(super) async fn conflicting_documents(
        &self,
        path: &MemoryDocumentPath,
    ) -> Result<Vec<MemoryDocumentPath>, FilesystemError> {
        let virtual_path = Self::document_virtual_path(path, FilesystemOperation::WriteFile)?;
        let mut documents = self
            .documents_at_or_below(path.scope(), &virtual_path)
            .await?;
        let relative = path.relative_path();
        for folder in relative
            .match_indices('/')
            .filter_map(|(at, _)| relative.get(..at))
        {
            let ancestor =
                MemoryDocumentPath::from_scope(path.scope().clone(), folder).map_err(|error| {
                    memory_error(
                        virtual_path.clone(),
                        FilesystemOperation::WriteFile,
                        error.to_string(),
                    )
                })?;
            if self.contains_document(&ancestor).await? {
                documents.push(ancestor);
            }
        }
        Ok(documents)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Arc;

    use ironclaw_filesystem::{CasExpectation, Entry, InMemoryBackend};
    use ironclaw_memory::DocumentMetadata;

    use super::*;
    use crate::chunking::MemoryChunkWrite;
    use crate::metadata::{find_nearest_config, is_config_path};
    use crate::repo::ensure_document_path_does_not_conflict;

    fn doc(relative: &str) -> MemoryDocumentPath {
        MemoryDocumentPath::new("tenant-a", "alice", Some("proj-1"), relative).unwrap()
    }

    /// The point lookups answer exactly as the whole listing did, in a scope
    /// made of what could tell them apart: orphaned chunks and versions,
    /// neighbours that share a beginning, letter case, wildcard characters,
    /// a sidecar without its document, and another scope.
    #[tokio::test]
    async fn point_lookups_agree_with_the_whole_listing() {
        let repo = FilesystemMemoryDocumentRepository::new(Arc::new(InMemoryBackend::new()));
        let listed_documents = [
            ".config",
            "a/.config",
            "a/b/.config",
            "a/b/note.md",
            "a/b-old/note.md",
            "a/b0",
            "A/other.md",
            "a%/x_y.md",
            "a%/xzy/deep.md",
            "ünï cödé/päge.md",
            "file",
        ];
        for relative in listed_documents {
            repo.write_document(&doc(relative), b"body").await.unwrap();
        }
        let config = |name: &str| serde_json::json!({ "schema": { "title": name } });
        for relative in [".config", "a/.config"] {
            repo.write_document_metadata(&doc(relative), &config(relative))
                .await
                .unwrap();
        }
        // `a/b/.config` has no metadata, so the next one up still applies.
        // These two have metadata and no document, so they do not count.
        for relative in ["a%/.config", "ünï cödé/.config"] {
            repo.write_document_metadata(&doc(relative), &config(relative))
                .await
                .unwrap();
        }
        // Not even when it cannot be read.
        let broken = FilesystemMemoryDocumentRepository::<InMemoryBackend>::metadata_virtual_path(
            &doc("file-not-there/.config"),
            FilesystemOperation::WriteFile,
        )
        .unwrap();
        repo.filesystem
            .put(&broken, Entry::bytes(b"{".to_vec()), CasExpectation::Any)
            .await
            .unwrap();
        // A document taken away leaves its chunks behind: `gone` holds only those.
        let gone = doc("gone/page.md");
        for index in 0..3 {
            let chunk = MemoryChunkWrite {
                content: "left".to_string(),
                embedding: None,
            };
            let path = FilesystemMemoryDocumentRepository::<InMemoryBackend>::chunk_child_path(
                &gone,
                index,
                FilesystemOperation::WriteFile,
            )
            .unwrap();
            let entry = FilesystemMemoryDocumentRepository::<InMemoryBackend>::build_chunk_entry(
                &gone, index, &chunk,
            );
            repo.filesystem
                .put(&path, entry, CasExpectation::Absent)
                .await
                .unwrap();
        }
        let other_scope =
            MemoryDocumentPath::new("tenant-a", "bob", Some("proj-1"), "a/b/c/d").unwrap();
        repo.write_document(&other_scope, b"theirs").await.unwrap();

        let listed = repo.list_documents(doc("x").scope()).await.unwrap();
        assert_eq!(listed.len(), listed_documents.len());
        let mut configs = HashMap::new();
        for config in listed
            .iter()
            .filter(|path| is_config_path(path.relative_path()))
        {
            if let Some(metadata) = repo.read_document_metadata(config).await.unwrap() {
                configs.insert(config.relative_path().to_string(), metadata);
            }
        }
        let mut refused = 0;
        for relative in [
            "a",
            "A",
            "a%",
            "a/b",
            "a/B",
            "a/b/c",
            "a/b/c/d",
            "a/b/note.md",
            "a/b/note.md/x",
            "a/b/note.md/x/y",
            "a/b0/x",
            "a/b-old",
            "a/b-older",
            "a/x",
            "a_",
            "a_/x_y.md",
            "a%/x",
            "a%/xzy",
            "a%/x_y.md/z",
            "file",
            "FILE/x",
            "file/x",
            "file-not-there/x",
            "gone",
            "gone/page.md",
            "gone/page.md/x",
            "ünï cödé",
            "ünï cödé/päge.md/x",
            "ünï",
            ".config",
            ".config/x",
            "a/.config",
            "a/b/.config",
            "new.md",
        ] {
            let path = doc(relative);
            let whole = ensure_document_path_does_not_conflict(
                &path,
                &listed,
                FilesystemOperation::WriteFile,
            );
            let near = ensure_document_path_does_not_conflict(
                &path,
                &repo.conflicting_documents(&path).await.unwrap(),
                FilesystemOperation::WriteFile,
            );
            assert_eq!(format!("{near:?}"), format!("{whole:?}"), "{relative}");
            refused += usize::from(whole.is_err());
            let own = repo.read_document_metadata(&path).await.unwrap();
            let base = find_nearest_config(relative, &configs);
            let empty = || serde_json::json!({});
            let expected = DocumentMetadata::from_value(&DocumentMetadata::merge(
                &base.unwrap_or_else(empty),
                &own.unwrap_or_else(empty),
            ));
            let resolved = crate::metadata::resolve_document_metadata(&repo, &path)
                .await
                .unwrap();
            assert_eq!(resolved.to_value(), expected.to_value(), "{relative}");
        }
        assert!(
            refused >= 12,
            "the scenarios must include conflicts: {refused}"
        );
    }
}
