//! Semantic (vector) search through an injected `MemoryEmbedder`: hybrid
//! ranking, vector-space identity across a reopen, bounded query waits, the
//! shared query embedding, and degradation on provider failure or an
//! exhausted embedding budget. Split from `memory_service_contract.rs`.

use super::*;

/// Deterministic embedder: one bucket per known synonym group, so "car" and
/// "automobile" embed identically while sharing no full-text term. Records
/// every batch; can fail, report another model (fingerprint), or stall its
/// single-text (query) calls.
struct SynonymEmbedder {
    fail: bool,
    /// Refuse every call as over budget (checked before `fail`).
    over_budget: std::sync::atomic::AtomicBool,
    model: &'static str,
    stall_queries: std::sync::atomic::AtomicBool,
    calls: std::sync::Mutex<Vec<Vec<String>>>,
}

impl SynonymEmbedder {
    fn new(fail: bool) -> Arc<Self> {
        Self::for_model("synonym-a", fail)
    }

    fn for_model(model: &'static str, fail: bool) -> Arc<Self> {
        Arc::new(Self {
            fail,
            over_budget: std::sync::atomic::AtomicBool::new(false),
            model,
            stall_queries: std::sync::atomic::AtomicBool::new(false),
            calls: std::sync::Mutex::new(Vec::new()),
        })
    }

    fn calls(&self) -> usize {
        self.calls.lock().unwrap().len()
    }

    fn calls_for(&self, text: &str) -> usize {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|batch| batch.iter().any(|t| t == text))
            .count()
    }

    fn vector(text: &str) -> Vec<f32> {
        let mut vector = vec![0.0_f32; 3];
        for word in text.split(|c: char| !c.is_alphanumeric()) {
            match word.to_ascii_lowercase().as_str() {
                "car" | "automobile" => vector[0] += 1.0,
                "banana" | "plantain" => vector[1] += 1.0,
                "" => {}
                _ => vector[2] += 0.1,
            }
        }
        vector
    }
}

#[async_trait]
impl ironclaw_memory_native::MemoryEmbedder for SynonymEmbedder {
    fn dimension(&self) -> u32 {
        3
    }

    fn max_batch(&self) -> usize {
        1
    }

    fn max_input_bytes(&self) -> usize {
        32_000
    }

    fn fingerprint(&self) -> ironclaw_memory_native::MemoryEmbeddingFingerprint {
        ironclaw_memory_native::MemoryEmbeddingFingerprint::new(format!("test:{}:3", self.model))
            .unwrap()
    }

    async fn embed(
        &self,
        _scope: &ironclaw_memory::MemoryDocumentScope,
        texts: Vec<String>,
    ) -> Result<Vec<Vec<f32>>, ironclaw_memory_native::MemoryEmbeddingError> {
        self.calls.lock().unwrap().push(texts.clone());
        if self.over_budget.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(ironclaw_memory_native::MemoryEmbeddingError::budget_exhausted());
        }
        if self.fail {
            return Err(ironclaw_memory_native::MemoryEmbeddingError::new("offline"));
        }
        if self.stall_queries.load(std::sync::atomic::Ordering::SeqCst) {
            tokio::time::sleep(std::time::Duration::from_secs(30)).await;
        }
        Ok(texts.iter().map(|text| Self::vector(text)).collect())
    }
}

async fn search_paths(service: &NativeMemoryService, query: &str) -> Vec<(String, bool)> {
    service
        .search(
            invocation(),
            MemoryServiceSearchRequest {
                query: query.to_string(),
                limit: 5,
            },
        )
        .await
        .expect("search")
        .results
        .into_iter()
        .map(|result| (result.path, result.is_hybrid_match))
        .collect()
}

// With an embedder, a write embeds its chunks and search fuses a vector
// branch: a meaning-only query finds the document (not hybrid), a query that
// matches by word and meaning is a hybrid match, and an unrelated document
// that full text cannot reach is not dragged in — not anywhere in the
// results, since the vector branch has a relevance floor.
#[tokio::test]
async fn embedder_makes_native_search_hybrid() {
    let embedder = SynonymEmbedder::new(false);
    let service = NativeMemoryService::from_filesystem_with_embedder(
        Arc::new(InMemoryBackend::new()),
        None,
        Some(embedder.clone()),
    );
    write_general_doc(&service, "notes/car.md", "my car is teal").await;
    write_general_doc(&service, "notes/fruit.md", "a banana for lunch").await;
    assert!(embedder.calls() >= 2, "each write embeds its chunks");

    let meaning = search_paths(&service, "automobile").await;
    assert_eq!(
        meaning,
        vec![("notes/car.md".to_string(), false)],
        "only the related document, never the unrelated one"
    );

    let both = search_paths(&service, "car automobile").await;
    assert_eq!(both, vec![("notes/car.md".to_string(), true)], "{both:?}");

    // A query related to nothing returns nothing (the floor, not top-k).
    assert!(
        search_paths(&service, "plantain")
            .await
            .iter()
            .all(|(path, _)| path != "notes/car.md")
    );
    assert!(search_paths(&service, "hello").await.is_empty());

    // Without an embedder the same meaning-only query finds nothing.
    let plain = NativeMemoryService::from_filesystem(Arc::new(InMemoryBackend::new()), None);
    write_general_doc(&plain, "notes/car.md", "my car is teal").await;
    assert!(search_paths(&plain, "automobile").await.is_empty());
}

async fn libsql_filesystem(path: &std::path::Path) -> Arc<dyn ironclaw_filesystem::RootFilesystem> {
    let database = Arc::new(libsql::Builder::new_local(path).build().await.unwrap());
    let backend = ironclaw_filesystem::LibSqlRootFilesystem::new(database).unwrap();
    backend.run_migrations().await.unwrap();
    Arc::new(backend)
}

// Vectors persist with their model's fingerprint. Reopening the store with the
// same model keeps semantic recall; switching to another model of the SAME
// dimension never ranks the old model's vectors (a different space) — the
// document falls back to full text until its next write re-embeds it under
// the new model.
#[tokio::test]
async fn a_model_switch_never_mixes_vector_spaces_across_a_reopen() {
    let storage = tempfile::tempdir().unwrap();
    let db = storage.path().join("memory.db");
    {
        let model_a = SynonymEmbedder::for_model("synonym-a", false);
        let service = NativeMemoryService::from_filesystem_with_embedder(
            libsql_filesystem(&db).await,
            None,
            Some(model_a),
        );
        write_general_doc(&service, "notes/car.md", "my car is teal").await;
    }
    {
        let model_a = SynonymEmbedder::for_model("synonym-a", false);
        let reopened = NativeMemoryService::from_filesystem_with_embedder(
            libsql_filesystem(&db).await,
            None,
            Some(model_a),
        );
        assert_eq!(
            search_paths(&reopened, "automobile").await,
            vec![("notes/car.md".to_string(), false)],
            "the same model finds its stored vectors after a reopen"
        );
    }
    let model_b = SynonymEmbedder::for_model("synonym-b", false);
    let switched = NativeMemoryService::from_filesystem_with_embedder(
        libsql_filesystem(&db).await,
        None,
        Some(model_b.clone()),
    );
    assert!(
        search_paths(&switched, "automobile").await.is_empty(),
        "model B must not rank model A's vectors"
    );
    assert_eq!(
        search_paths(&switched, "car").await,
        vec![("notes/car.md".to_string(), false)],
        "full text still reaches the document"
    );
    write_general_doc(&switched, "notes/car.md", "my car is teal and fast").await;
    assert_eq!(
        search_paths(&switched, "automobile").await,
        vec![("notes/car.md".to_string(), false)],
        "the next write re-embeds under model B"
    );
}

// A stalled embedding provider cannot hold a search: past the query budget
// it degrades to full text.
#[tokio::test]
async fn a_stalled_query_embedding_falls_back_to_full_text_within_budget() {
    let embedder = SynonymEmbedder::new(false);
    let service = NativeMemoryService::from_filesystem_with_embedder(
        Arc::new(InMemoryBackend::new()),
        None,
        Some(embedder.clone()),
    );
    write_general_doc(&service, "notes/car.md", "my car is teal").await;
    embedder
        .stall_queries
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let started = std::time::Instant::now();
    assert_eq!(
        search_paths(&service, "car").await,
        vec![("notes/car.md".to_string(), false)]
    );
    assert!(
        started.elapsed() < std::time::Duration::from_secs(10),
        "search waited {:?} for a stalled embedder",
        started.elapsed()
    );
}

// A prompt-context load runs both recall lanes concurrently with the same
// query; the query is embedded once and shared.
#[tokio::test]
async fn both_recall_lanes_share_one_query_embedding() {
    let embedder = SynonymEmbedder::new(false);
    let service = NativeMemoryService::from_filesystem_with_embedder(
        Arc::new(InMemoryBackend::new()),
        None,
        Some(embedder.clone()),
    );
    write_general_doc(&service, "notes/car.md", "my car is teal").await;
    let mut scoped = invocation();
    scoped.scope.thread_id = Some(ThreadId::new("convo").unwrap());
    let request = || MemoryServiceContextRequest {
        query: "automobile".to_string(),
        max_snippets: 5,
        context_profile_id: MemoryContextProfileId::new("default").unwrap(),
    };
    let (long, short) = tokio::join!(
        service.read_long_term(scoped.clone(), request()),
        service.read_short_term(scoped.clone(), request()),
    );
    let long = long.expect("long-term lane");
    short.expect("short-term lane");
    assert!(
        long.iter()
            .any(|snippet| snippet.relative_path == "notes/car.md"),
        "{long:?}"
    );
    assert_eq!(
        embedder.calls_for("automobile"),
        1,
        "one query embedding per load"
    );
}

// An embedder failure never fails a write or a search: chunks are indexed
// text-only and search degrades to full text with today's results.
#[tokio::test]
async fn failing_embedder_degrades_to_full_text() {
    let embedder = SynonymEmbedder::new(true);
    let service = NativeMemoryService::from_filesystem_with_embedder(
        Arc::new(InMemoryBackend::new()),
        None,
        Some(embedder.clone()),
    );
    write_general_doc(&service, "notes/car.md", "my car is teal").await;
    assert_eq!(
        search_paths(&service, "car").await,
        vec![("notes/car.md".to_string(), false)]
    );
    assert!(search_paths(&service, "automobile").await.is_empty());
    assert!(
        embedder.calls() >= 3,
        "write and both searches tried the embedder"
    );
    // A provider fault is a server-side diagnostic, not a model-visible
    // degradation.
    let written = write_doc(&service, "notes/more.md", "another car").await;
    assert_eq!(written.degraded, None);
    assert_eq!(search(&service, "car").await.degraded, None);
}

// An exhausted embedding budget never fails a write or a search either, and
// both say so: the write reports `Written` with the document stored in full
// (full text finds it) and `degraded = embedding_budget_exhausted`; a search
// runs full text only and reports the same.
#[tokio::test]
async fn an_exhausted_embedding_budget_degrades_write_and_search_visibly() {
    let embedder = SynonymEmbedder::new(false);
    let service = NativeMemoryService::from_filesystem_with_embedder(
        Arc::new(InMemoryBackend::new()),
        None,
        Some(embedder.clone()),
    );
    embedder
        .over_budget
        .store(true, std::sync::atomic::Ordering::SeqCst);

    let written = write_doc(&service, "notes/car.md", "my car is teal").await;
    assert_eq!(written.status, MemoryWriteStatus::Written);
    assert_eq!(
        written.degraded,
        Some(MemoryDegradation::EmbeddingBudgetExhausted)
    );
    let read = service
        .read(
            invocation(),
            MemoryServiceReadRequest {
                path: "notes/car.md".to_string(),
            },
        )
        .await
        .expect("the document is stored");
    assert!(read.content.contains("my car is teal"), "{read:?}");

    let found = search(&service, "teal").await;
    assert_eq!(
        found.degraded,
        Some(MemoryDegradation::EmbeddingBudgetExhausted)
    );
    assert_eq!(
        found
            .results
            .iter()
            .map(|result| result.path.as_str())
            .collect::<Vec<_>>(),
        vec!["notes/car.md"],
        "full text finds the text-only document"
    );
    // The reused query vector (same query, both recall lanes) keeps the note.
    assert_eq!(
        search(&service, "teal").await.degraded,
        Some(MemoryDegradation::EmbeddingBudgetExhausted)
    );

    // Budget back: the next write embeds again and reports no degradation.
    embedder
        .over_budget
        .store(false, std::sync::atomic::Ordering::SeqCst);
    let rewritten = write_doc(&service, "notes/car.md", "my car is teal and fast").await;
    assert_eq!(rewritten.degraded, None);
    assert_eq!(
        search_paths(&service, "automobile").await,
        vec![("notes/car.md".to_string(), false)]
    );
}

async fn write_doc(
    service: &NativeMemoryService,
    path: &str,
    content: &str,
) -> MemoryServiceWriteResponse {
    service
        .write(
            invocation(),
            MemoryServiceWriteRequest {
                target: path.to_string(),
                content: content.to_string(),
                append: false,
                old_string: None,
                new_string: None,
                replace_all: false,
                metadata: None,
                timezone: None,
                expected_content_hash: None,
            },
        )
        .await
        .expect("write succeeds")
}

async fn search(service: &NativeMemoryService, query: &str) -> MemoryServiceSearchResponse {
    service
        .search(
            invocation(),
            MemoryServiceSearchRequest {
                query: query.to_string(),
                limit: 5,
            },
        )
        .await
        .expect("search succeeds")
}
