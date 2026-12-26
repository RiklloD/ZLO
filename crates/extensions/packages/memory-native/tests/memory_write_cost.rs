//! What one after-turn note costs in storage reads. The host stores one
//! transcript document per finished prompt, so a write that reads the scope's
//! other documents makes every prompt dearer than the one before.

#![deny(clippy::let_underscore_must_use)]
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use async_trait::async_trait;
use ironclaw_filesystem::{
    BackendCapabilities, CasExpectation, DirEntry, Entry, FileStat, FilesystemError, Filter,
    InMemoryBackend, IndexSpec, LibSqlRootFilesystem, Page, RecordKind, RecordVersion,
    RootFilesystem, VersionedEntry,
};
use ironclaw_host_api::{
    ids::{InvocationId, TenantId, ThreadId, UserId},
    path::VirtualPath,
    resource::ResourceScope,
};
use ironclaw_memory::{
    MemoryInteractionMessage, MemoryInteractionRole, MemoryInvocation, MemoryService,
    MemoryServiceRecordRequest,
};
use ironclaw_memory_native::NativeMemoryService;

/// Counts what storage hands back: calls, rows, and bytes of contents.
struct Counting {
    inner: Arc<dyn RootFilesystem>,
    calls: AtomicUsize,
    rows: AtomicUsize,
    bytes: AtomicUsize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Cost {
    calls: usize,
    rows: usize,
    bytes: usize,
}

impl Counting {
    fn new(inner: Arc<dyn RootFilesystem>) -> Self {
        Self {
            inner,
            calls: AtomicUsize::new(0),
            rows: AtomicUsize::new(0),
            bytes: AtomicUsize::new(0),
        }
    }

    fn count<'a>(&self, rows: usize, entries: impl IntoIterator<Item = &'a VersionedEntry>) {
        let bytes = entries
            .into_iter()
            .map(|found| found.entry.body.len())
            .sum();
        self.calls.fetch_add(1, Ordering::Relaxed);
        self.rows.fetch_add(rows, Ordering::Relaxed);
        self.bytes.fetch_add(bytes, Ordering::Relaxed);
    }

    fn take(&self) -> Cost {
        Cost {
            calls: self.calls.swap(0, Ordering::Relaxed),
            rows: self.rows.swap(0, Ordering::Relaxed),
            bytes: self.bytes.swap(0, Ordering::Relaxed),
        }
    }
}

#[async_trait]
impl RootFilesystem for Counting {
    fn capabilities(&self) -> BackendCapabilities {
        self.inner.capabilities()
    }

    async fn put(
        &self,
        path: &VirtualPath,
        entry: Entry,
        cas: CasExpectation,
    ) -> Result<RecordVersion, FilesystemError> {
        self.inner.put(path, entry, cas).await
    }

    async fn get(&self, path: &VirtualPath) -> Result<Option<VersionedEntry>, FilesystemError> {
        let found = self.inner.get(path).await?;
        self.count(usize::from(found.is_some()), &found);
        Ok(found)
    }

    async fn query(
        &self,
        path: &VirtualPath,
        filter: &Filter,
        page: Page,
    ) -> Result<Vec<VersionedEntry>, FilesystemError> {
        let found = self.inner.query(path, filter, page).await?;
        self.count(found.len(), &found);
        Ok(found)
    }

    async fn record_paths(
        &self,
        path: &VirtualPath,
        kind: &RecordKind,
    ) -> Result<Vec<VirtualPath>, FilesystemError> {
        let found = self.inner.record_paths(path, kind).await?;
        self.count(found.len(), []);
        Ok(found)
    }

    async fn list_dir(&self, path: &VirtualPath) -> Result<Vec<DirEntry>, FilesystemError> {
        let found = self.inner.list_dir(path).await?;
        self.count(found.len(), []);
        Ok(found)
    }

    async fn stat(&self, path: &VirtualPath) -> Result<FileStat, FilesystemError> {
        self.inner.stat(path).await
    }

    async fn ensure_index(
        &self,
        path: &VirtualPath,
        spec: &IndexSpec,
    ) -> Result<(), FilesystemError> {
        self.inner.ensure_index(path, spec).await
    }

    async fn delete(&self, path: &VirtualPath) -> Result<(), FilesystemError> {
        self.inner.delete(path).await
    }
}

fn invocation(thread: Option<usize>) -> MemoryInvocation {
    MemoryInvocation {
        scope: ResourceScope {
            tenant_id: TenantId::new("tenant-cost").unwrap(),
            user_id: UserId::new("writer").unwrap(),
            agent_id: None,
            project_id: None,
            mission_id: None,
            thread_id: thread.map(|thread| ThreadId::new(format!("thread-{thread}")).unwrap()),
            invocation_id: InvocationId::new(),
        },
        correlation_id: ironclaw_host_api::ids::CorrelationId::new(),
    }
}

async fn note(service: &NativeMemoryService, prompt: usize) {
    let recorded = service
        .record_interaction(
            invocation(Some(prompt / 3)),
            MemoryServiceRecordRequest {
                turn_run_id: Some(format!("run-{prompt}")),
                messages: vec![MemoryInteractionMessage {
                    role: MemoryInteractionRole::User,
                    content: format!("prompt {prompt:06}"),
                    name: None,
                }],
                metadata: serde_json::Value::Null,
            },
        )
        .await
        .unwrap();
    assert!(recorded.recorded);
}

async fn note_cost_does_not_grow(backend: Arc<dyn RootFilesystem>) {
    let filesystem = Arc::new(Counting::new(backend));
    let service = NativeMemoryService::from_filesystem(filesystem.clone(), None);
    for prompt in 0..6 {
        note(&service, prompt).await;
    }
    filesystem.take();
    note(&service, 6).await;
    let few = filesystem.take();
    for prompt in 7..300 {
        note(&service, prompt).await;
    }
    filesystem.take();
    note(&service, 300).await;
    let many = filesystem.take();
    assert_eq!(few, many, "the 301st note reads more than the 7th");
    // The note itself, read back by the indexer: nobody else's.
    assert!(many.rows <= 4, "{many:?}");

    let listed = service.list_paths(invocation(None)).await.unwrap();
    assert_eq!(listed.len(), 301);
    let listing = filesystem.take();
    assert_eq!(listing.rows, 301, "one row per document, no chunks");
    assert_eq!(listing.bytes, 0, "a listing reads no contents");
}

#[tokio::test]
async fn a_note_reads_the_same_rows_however_many_exist_in_memory() {
    note_cost_does_not_grow(Arc::new(InMemoryBackend::new())).await;
}

#[tokio::test]
async fn a_note_reads_the_same_rows_however_many_exist_on_libsql() {
    let storage = tempfile::tempdir().unwrap();
    let database = libsql::Builder::new_local(storage.path().join("memory.db"))
        .build()
        .await
        .unwrap();
    let backend = LibSqlRootFilesystem::new(Arc::new(database)).unwrap();
    backend.run_migrations().await.unwrap();
    note_cost_does_not_grow(Arc::new(backend)).await;
}
