//! Thread hydration during one history search, observed at the storage
//! seam: the recording backend counts every session-record and projection
//! summary read the query makes.

use std::sync::Arc;
use std::time::Duration;

use ironclaw_filesystem::{
    FaultInjecting, FilesystemOperation, InMemoryBackend, RecordedOp, ScopedFilesystem,
};
use ironclaw_host_api::{
    ids::{AgentId, ProjectId, TenantId, ThreadId, UserId},
    mount::{MountGrant, MountPermissions, MountView},
    path::{MountAlias, VirtualPath},
};

use super::{ResolvedThread, ThreadHydration, WantedThread};
use crate::filesystem_service::thread_record_path;
use crate::history_search::external_thread_record;
use crate::{
    AcceptInboundMessageRequest, EnsureThreadRequest, ExternalThreadSummary,
    ExternalTranscriptMessage, ExternalTranscriptSource, FilesystemSessionThreadService,
    MessageContent, SearchHitRole, SearchThreadMessagesRequest, SearchThreadMessagesResponse,
    SessionThreadRecord, SessionThreadService, ThreadMessageId, ThreadScope, ThreadSearchTiering,
    UpsertExternalTranscriptRequest,
};

type Recorder = FaultInjecting<InMemoryBackend>;
type Service = FilesystemSessionThreadService<Recorder>;

struct Harness {
    backend: Arc<Recorder>,
    fs: Arc<ScopedFilesystem<Recorder>>,
    service: Service,
    scope: ThreadScope,
}

fn harness() -> Harness {
    let backend = Arc::new(FaultInjecting::new(InMemoryBackend::new()));
    let mounts = MountView::new(vec![MountGrant::new(
        MountAlias::new("/threads").unwrap(),
        VirtualPath::new("/tenants/tenant-hydration/users/alice/threads").unwrap(),
        MountPermissions::read_write_list_delete(),
    )])
    .unwrap();
    let fs = Arc::new(ScopedFilesystem::with_fixed_view(
        Arc::clone(&backend),
        mounts,
    ));
    Harness {
        backend,
        service: FilesystemSessionThreadService::new(Arc::clone(&fs)),
        fs,
        scope: ThreadScope {
            tenant_id: TenantId::new("tenant-hydration").unwrap(),
            agent_id: AgentId::new("agent-hydration").unwrap(),
            project_id: Some(ProjectId::new("project-hydration").unwrap()),
            owner_user_id: Some(UserId::new("alice").unwrap()),
            mission_id: None,
        },
    }
}

/// Threads named `auto-*` are automation runs in these scenarios.
struct AutoLast;

impl ThreadSearchTiering for AutoLast {
    fn tier(&self, thread: &SessionThreadRecord) -> u8 {
        u8::from(thread.thread_id.as_str().starts_with("auto-"))
    }
}

impl Harness {
    async fn thread(&self, id: &str) -> ThreadId {
        let thread_id = ThreadId::new(id).unwrap();
        self.service
            .ensure_thread(EnsureThreadRequest {
                scope: self.scope.clone(),
                thread_id: Some(thread_id.clone()),
                created_by_actor_id: "person".into(),
                title: None,
                metadata_json: None,
            })
            .await
            .unwrap();
        thread_id
    }

    async fn say(&self, thread: &ThreadId, text: &str) {
        self.service
            .accept_inbound_message(AcceptInboundMessageRequest {
                scope: self.scope.clone(),
                thread_id: thread.clone(),
                actor_id: "person".into(),
                source_binding_id: None,
                reply_target_binding_id: None,
                external_event_id: None,
                content: MessageContent::text(text),
            })
            .await
            .unwrap();
    }

    /// Ingest CLI transcript rows for `thread` under a summary titled `title`.
    async fn cli(&self, thread: &str, title: &str, texts: &[&str]) {
        let messages = texts
            .iter()
            .zip(0u64..)
            .map(|(text, ordinal)| ExternalTranscriptMessage {
                ordinal,
                navigation_message_id: ThreadMessageId::new(),
                role: SearchHitRole::User,
                text: (*text).into(),
                created_at: None,
                run_id: None,
            })
            .collect();
        self.service
            .upsert_external_transcript(UpsertExternalTranscriptRequest {
                scope: self.scope.clone(),
                thread: ExternalThreadSummary {
                    thread_id: ThreadId::new(thread).unwrap(),
                    title: Some(title.into()),
                    created_at: None,
                    updated_at: None,
                    source_version: None,
                },
                source: ExternalTranscriptSource {
                    segment: 0,
                    runtime_id: "claude".into(),
                    session_id: Some("session-1".into()),
                },
                messages,
                replace: false,
                anchor: None,
                source_complete: false,
            })
            .await
            .unwrap();
    }

    async fn index_all(&self) {
        for _ in 0..500 {
            if self
                .service
                .advance_message_search_index(&self.scope, 64)
                .await
                .unwrap()
                .complete
            {
                return;
            }
        }
        panic!("indexing did not complete");
    }

    /// Run one tiered search and return its answer with the storage traffic
    /// that search alone produced.
    async fn search(
        &self,
        query: &str,
        max_threads: usize,
    ) -> (SearchThreadMessagesResponse, Vec<RecordedOp>) {
        let before = self.backend.recorded().len();
        let response = self
            .service
            .search_thread_messages(SearchThreadMessagesRequest {
                max_threads,
                tiering: Some(Arc::new(AutoLast)),
                ..SearchThreadMessagesRequest::new(self.scope.clone(), query)
            })
            .await
            .unwrap();
        let traffic = self.backend.recorded().split_off(before);
        (response, traffic)
    }
}

fn reads_ending(traffic: &[RecordedOp], suffix: &str) -> usize {
    traffic
        .iter()
        .filter(|op| {
            op.operation == FilesystemOperation::ReadFile && op.path.as_str().ends_with(suffix)
        })
        .count()
}

/// Session-record reads of `thread` in `traffic`.
fn record_reads(traffic: &[RecordedOp], thread: &str) -> usize {
    reads_ending(traffic, &format!("/threads/{thread}/thread.json"))
}

/// Projection-summary reads of `thread` in `traffic`.
fn summary_reads(traffic: &[RecordedOp], thread: &str) -> usize {
    reads_ending(
        traffic,
        &format!("/search-projections/{thread}/summary.json"),
    )
}

/// Ranked index queries over the scope's whole canonical message tree.
fn scope_wide_fetches(traffic: &[RecordedOp]) -> usize {
    traffic
        .iter()
        .filter(|op| {
            op.operation == FilesystemOperation::Query
                && op.path.as_str().ends_with("/owners/alice/threads")
        })
        .count()
}

fn ids(response: &SearchThreadMessagesResponse) -> Vec<&str> {
    response
        .threads
        .iter()
        .map(|group| group.thread.thread_id.as_str())
        .collect()
}

/// A saturated first fetch that widens must not read again the threads the
/// first fetch already resolved, whether they resolved to a session record,
/// to an external summary, or to nothing.
#[tokio::test]
async fn widened_search_hydrates_each_thread_once_across_both_fetches() {
    let h = harness();
    let autos: Vec<String> = (0..30).map(|n| format!("auto-{n:02}")).collect();
    for auto in &autos {
        let thread = h.thread(auto).await;
        for k in 0..15 {
            h.say(&thread, &format!("invoice report summary run {k}"))
                .await;
        }
    }
    let own = h.thread("thread-own").await;
    h.say(&own, "where did the invoice go").await;
    h.cli(
        "cli-only",
        "Terminal session",
        &["invoice report summary from the terminal"],
    )
    .await;
    // A thread whose session record is gone while its message rows remain.
    let orphan = h.thread("auto-orphan").await;
    for k in 0..15 {
        h.say(&orphan, &format!("invoice report summary orphan {k}"))
            .await;
    }
    h.index_all().await;
    h.fs.delete(
        &h.scope.to_resource_scope(),
        &thread_record_path(&h.scope, &orphan).unwrap(),
    )
    .await
    .unwrap();

    let (found, traffic) = h.search("invoice report summary", 5).await;

    assert_eq!(
        scope_wide_fetches(&traffic),
        2,
        "the scenario must take the narrow and the widened fetch"
    );
    for auto in &autos {
        assert_eq!(record_reads(&traffic, auto), 1, "{auto} was read again");
        assert_eq!(summary_reads(&traffic, auto), 0);
    }
    assert_eq!(record_reads(&traffic, "thread-own"), 1);
    // Confirmed-missing threads are remembered too.
    assert_eq!(record_reads(&traffic, "auto-orphan"), 1);
    assert_eq!(summary_reads(&traffic, "auto-orphan"), 0);
    assert_eq!(record_reads(&traffic, "cli-only"), 1);
    assert_eq!(summary_reads(&traffic, "cli-only"), 1);

    // Ranking is unchanged: tier 0 first, then term coverage; the external
    // thread groups under its summary; the orphan is not a result.
    let found_ids = ids(&found);
    assert_eq!(found_ids.len(), 5);
    assert_eq!(found_ids[..2], ["cli-only", "thread-own"]);
    assert_eq!(
        found.threads[0].thread.title.as_deref(),
        Some("Terminal session")
    );
    assert_eq!(found.threads[0].matched_terms, 3);
    for id in &found_ids[2..] {
        assert!(autos.iter().any(|auto| auto == id), "unexpected group {id}");
    }
}

/// Many candidate rows of one thread, from both sources, hydrate it once;
/// the summary is read only when there is no session record.
#[tokio::test]
async fn duplicate_candidate_rows_hydrate_their_thread_once() {
    let h = harness();
    let both = h.thread("thread-both").await;
    for k in 0..20 {
        h.say(&both, &format!("pelican migration note {k}")).await;
    }
    h.cli(
        "thread-both",
        "Mirrored",
        &["pelican terminal one", "pelican terminal two"],
    )
    .await;
    h.cli(
        "cli-only",
        "Terminal session",
        &["pelican a", "pelican b", "pelican c", "pelican d"],
    )
    .await;
    h.index_all().await;

    let (found, traffic) = h.search("pelican", 10).await;

    assert_eq!(scope_wide_fetches(&traffic), 1);
    assert_eq!(record_reads(&traffic, "thread-both"), 1);
    assert_eq!(summary_reads(&traffic, "thread-both"), 0);
    assert_eq!(record_reads(&traffic, "cli-only"), 1);
    assert_eq!(summary_reads(&traffic, "cli-only"), 1);
    let mut found_ids = ids(&found);
    found_ids.sort_unstable();
    assert_eq!(found_ids, ["cli-only", "thread-both"]);
    for group in &found.threads {
        assert!(group.hits.len() >= 2, "hits of both rows are kept");
    }
}

/// The own-thread scan past the widest fetch answers exactly what the
/// one-by-one scan did (newest own threads first, stopping once enough
/// matched) and reads no thread record twice in the whole request.
#[tokio::test]
async fn own_thread_scan_keeps_serial_order_and_hydrates_each_thread_once() {
    let h = harness();
    for n in 0..2 {
        let auto = h.thread(&format!("auto-sat-{n}")).await;
        for k in 0..600 {
            h.say(
                &auto,
                &format!("invoice report summary {k} for the invoice report run"),
            )
            .await;
        }
    }
    // An own thread with no match sits between the matching ones.
    for n in 0..6 {
        let own = h.thread(&format!("thread-own-{n}")).await;
        h.say(&own, "where did the invoice go").await;
        tokio::time::sleep(Duration::from_millis(3)).await;
        if n == 4 {
            let quiet = h.thread("thread-quiet").await;
            h.say(&quiet, "nothing relevant here").await;
            tokio::time::sleep(Duration::from_millis(3)).await;
        }
    }
    h.index_all().await;

    let (found, traffic) = h.search("invoice report summary", 3).await;

    assert_eq!(
        ids(&found),
        ["thread-own-5", "thread-own-4", "thread-own-3"],
        "the scan stops at the newest three matching own threads, in order"
    );
    assert_eq!(scope_wide_fetches(&traffic), 2);
    for auto in ["auto-sat-0", "auto-sat-1"] {
        assert_eq!(record_reads(&traffic, auto), 1, "{auto} was read again");
    }
    for own in ["thread-own-5", "thread-own-4", "thread-own-3"] {
        assert_eq!(record_reads(&traffic, own), 1);
    }
    // A thread without candidates is never hydrated.
    assert_eq!(record_reads(&traffic, "thread-quiet"), 0);
    for n in 0..6 {
        assert!(record_reads(&traffic, &format!("thread-own-{n}")) <= 1);
    }
}

/// A thread first seen through canonical rows only and found to have no
/// session record owes just its summary once an external projection names
/// it; the summary's record is a result only for fetches that named it so.
#[test]
fn a_confirmed_miss_owes_only_the_summary_when_later_named_externally() {
    let h = harness();
    let thread_id = ThreadId::new("cli-late").unwrap();
    let want = |external| {
        [WantedThread {
            thread_id: thread_id.clone(),
            external,
        }]
    };
    let hydration = ThreadHydration::default();

    let first = hydration.pending(&want(false));
    assert_eq!(first.len(), 1);
    assert!(first[0].session && !first[0].summary);
    hydration.remember(vec![ResolvedThread {
        thread_id: thread_id.clone(),
        session: Some(None),
        external: None,
    }]);
    assert!(hydration.pending(&want(false)).is_empty());
    assert!(hydration.records(&want(false)).is_empty());

    let second = hydration.pending(&want(true));
    assert_eq!(second.len(), 1);
    assert!(!second[0].session && second[0].summary);
    let summary = ExternalThreadSummary {
        thread_id: thread_id.clone(),
        title: Some("Late".into()),
        created_at: None,
        updated_at: None,
        source_version: None,
    };
    hydration.remember(vec![ResolvedThread {
        thread_id: thread_id.clone(),
        session: None,
        external: Some(Some(external_thread_record(&h.scope, &summary))),
    }]);
    assert!(hydration.pending(&want(true)).is_empty());
    assert_eq!(
        hydration.records(&want(true))[&thread_id].title.as_deref(),
        Some("Late")
    );
    assert!(hydration.records(&want(false)).is_empty());
}
