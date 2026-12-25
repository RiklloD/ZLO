//! History page conformance: every page of a thread is what cutting the whole
//! history gives, on the in-memory, libSQL and PostgreSQL backends. The
//! PostgreSQL leg runs when `IRONCLAW_THREADS_HISTORY_POSTGRES_URL` names a
//! server and skips with a notice otherwise.

#![deny(clippy::let_underscore_must_use)]
use std::sync::Arc;

use ironclaw_filesystem::{
    InMemoryBackend, IsolatedPostgresProvisioner, LibSqlRootFilesystem, PostgresRootFilesystem,
    PostgresUnreachable, RootFilesystem, ScopedFilesystem,
};
use ironclaw_host_api::{
    ids::{AgentId, TenantId, ThreadId, UserId},
    mount::{MountGrant, MountPermissions, MountView},
    path::{MountAlias, VirtualPath},
};
use ironclaw_threads::{
    AcceptInboundMessageRequest, AppendFinalizedAssistantMessageRequest,
    CreateSummaryArtifactRequest, EnsureThreadRequest, FilesystemSessionThreadService,
    GuardedDelivery, MessageContent, MessageDelivery, MessageDeliveryChange, RedactMessageRequest,
    SessionThreadError, SessionThreadService, SummaryKind, ThreadHistoryPage,
    ThreadHistoryPageRequest, ThreadHistoryRequest, ThreadMessageId, ThreadScope,
};

fn scope() -> ThreadScope {
    ThreadScope {
        tenant_id: TenantId::new("tenant-pages").unwrap(),
        agent_id: AgentId::new("agent-pages").unwrap(),
        project_id: None,
        owner_user_id: Some(UserId::new("person").unwrap()),
        mission_id: None,
    }
}

struct Talk<F: RootFilesystem> {
    service: FilesystemSessionThreadService<F>,
    thread: ThreadId,
}

impl<F: RootFilesystem + 'static> Talk<F> {
    async fn new(backend: Arc<F>, id: &str) -> Self {
        let mounts = MountView::new(vec![MountGrant::new(
            MountAlias::new("/threads").unwrap(),
            VirtualPath::new("/tenants/tenant-pages/users/person/threads").unwrap(),
            MountPermissions::read_write_list_delete(),
        )])
        .unwrap();
        let service = FilesystemSessionThreadService::new(Arc::new(
            ScopedFilesystem::with_fixed_view(backend, mounts),
        ));
        let thread = ThreadId::new(id).unwrap();
        service
            .ensure_thread(EnsureThreadRequest {
                scope: scope(),
                thread_id: Some(thread.clone()),
                created_by_actor_id: "person".into(),
                title: None,
                metadata_json: None,
            })
            .await
            .unwrap();
        Self { service, thread }
    }

    async fn accept(&self, text: &str) -> ThreadMessageId {
        self.service
            .accept_inbound_message(AcceptInboundMessageRequest {
                scope: scope(),
                thread_id: self.thread.clone(),
                actor_id: "person".into(),
                source_binding_id: None,
                reply_target_binding_id: None,
                external_event_id: None,
                content: MessageContent::text(text),
            })
            .await
            .unwrap()
            .message_id
    }

    async fn submit(&self, id: ThreadMessageId, run: &str) {
        self.service
            .mark_message_submitted(&scope(), &self.thread, id, "turn".into(), run.into())
            .await
            .unwrap();
    }

    async fn queue(&self, id: ThreadMessageId, run: &str) {
        self.service
            .mark_message_queued(&scope(), &self.thread, id, run.into())
            .await
            .unwrap();
    }

    async fn prompt(&self, run: &str) -> ThreadMessageId {
        let id = self.accept(&format!("prompt of {run}")).await;
        self.submit(id, run).await;
        id
    }

    async fn reply(&self, run: &str, text: &str) {
        self.service
            .append_finalized_assistant_message(AppendFinalizedAssistantMessageRequest {
                scope: scope(),
                thread_id: self.thread.clone(),
                turn_run_id: run.into(),
                content: MessageContent::text(format!("{text} of {run}")),
            })
            .await
            .unwrap();
    }

    async fn redact(&self, id: ThreadMessageId) {
        self.service
            .redact_message(RedactMessageRequest {
                scope: scope(),
                thread_id: self.thread.clone(),
                message_id: id,
                redaction_ref: "removed".into(),
            })
            .await
            .unwrap();
    }

    async fn summarize(&self, start_sequence: u64, end_sequence: u64) {
        self.service
            .create_summary_artifact(CreateSummaryArtifactRequest {
                scope: scope(),
                thread_id: self.thread.clone(),
                start_sequence,
                end_sequence,
                summary_kind: SummaryKind::Compaction,
                content: MessageContent::text(format!("{start_sequence} to {end_sequence}")),
                model_context_policy: None,
                context_mode: None,
            })
            .await
            .unwrap();
    }

    async fn page(&self, before_sequence: Option<u64>, limit: usize) -> ThreadHistoryPage {
        self.service
            .list_thread_history_page(ThreadHistoryPageRequest {
                scope: scope(),
                thread_id: self.thread.clone(),
                before_sequence,
                limit,
            })
            .await
            .unwrap()
    }
}

/// A thread with everything that moves, joins or hides a message.
async fn eventful<F: RootFilesystem + 'static>(backend: Arc<F>) -> Talk<F> {
    let talk = Talk::new(backend, "eventful").await;
    talk.prompt("plain").await;
    talk.reply("plain", "answer").await;
    // Accepted now, sent on much later from this old place, then joined.
    let waited = talk.accept("waited").await;
    // One steer read, one read later in the same run.
    talk.prompt("steered").await;
    talk.reply("steered", "step").await;
    let steer = talk.accept("steer").await;
    talk.queue(steer, "steered").await;
    talk.reply("steered", "second step").await;
    talk.submit(steer, "steered").await;
    talk.reply("steered", "third step").await;
    let late = talk.accept("late steer").await;
    talk.queue(late, "steered").await;
    talk.submit(late, "steered").await;
    talk.reply("steered", "answer").await;
    for n in 0..6 {
        let id = talk.prompt(&format!("short-{n}")).await;
        talk.reply(&format!("short-{n}"), "answer").await;
        if n == 4 {
            talk.redact(id).await;
        }
    }
    // A steer the run never read opens the next turn, which is steered too.
    talk.prompt("ended").await;
    let unread = talk.accept("unread").await;
    talk.queue(unread, "ended").await;
    talk.reply("ended", "answer").await;
    for (expected, change) in [
        (
            "ended",
            MessageDeliveryChange::Queue {
                run_id: "successor".into(),
            },
        ),
        (
            "successor",
            MessageDeliveryChange::Submit {
                turn_id: "turn".into(),
                run_id: "successor".into(),
            },
        ),
    ] {
        let expected = MessageDelivery::Queued {
            run_id: expected.into(),
        };
        let changed = talk
            .service
            .change_message_delivery(&scope(), &talk.thread, unread, &expected, change)
            .await
            .unwrap();
        assert!(matches!(changed, GuardedDelivery::Applied(_)));
    }
    talk.reply("successor", "step").await;
    let joined = talk.accept("joined").await;
    talk.queue(joined, "successor").await;
    talk.submit(joined, "successor").await;
    talk.reply("successor", "answer").await;
    // Two prompts without an answer between them, and one refused.
    talk.prompt("failed").await;
    let refused = talk.accept("refused").await;
    talk.service
        .mark_message_rejected_busy(&scope(), &talk.thread, refused)
        .await
        .unwrap();
    talk.submit(waited, "waited").await;
    talk.reply("waited", "step").await;
    let after = talk.accept("joins the one that waited").await;
    talk.queue(after, "waited").await;
    talk.submit(after, "waited").await;
    talk.reply("waited", "answer").await;
    // A run whose first message is gone: the next one counts as its first.
    let gone = talk.prompt("headless").await;
    talk.reply("headless", "step").await;
    let heir = talk.accept("heir").await;
    talk.queue(heir, "headless").await;
    talk.submit(heir, "headless").await;
    talk.redact(gone).await;
    talk.reply("headless", "answer").await;
    let waiting = talk.accept("still waiting").await;
    talk.queue(waiting, "headless").await;
    talk
}

async fn pages_equal_the_cut_history<F: RootFilesystem + 'static>(backend: Arc<F>) {
    let talk = eventful(backend).await;
    let read = || async {
        talk.service
            .list_thread_history(ThreadHistoryRequest {
                scope: scope(),
                thread_id: talk.thread.clone(),
            })
            .await
            .unwrap()
    };
    // One summary covers a removed message, one does not.
    talk.summarize(1, 2).await;
    let removed = read()
        .await
        .messages
        .iter()
        .find(|message| message.redaction_ref.is_some())
        .unwrap()
        .sequence;
    talk.summarize(removed - 1, removed + 1).await;

    let whole = read().await;
    let summaries: Vec<&str> = whole
        .summary_artifacts
        .iter()
        .map(|summary| summary.content.as_str())
        .collect();
    assert_eq!(summaries.len(), 2);
    assert_eq!(summaries[0], "1 to 2");
    assert_ne!(summaries[1], format!("{} to {}", removed - 1, removed + 1));

    let last = whole.messages.last().unwrap().sequence;
    let mut joined = std::collections::BTreeSet::new();
    let bounds = (0..=last + 2)
        .map(Some)
        .chain([None, Some(i64::MAX as u64), Some(u64::MAX)]);
    for before in bounds {
        for limit in [1, 2, 5, 13, 200] {
            let page = talk.page(before, limit).await;
            let mut cut = ThreadHistoryPage::from_history(whole.clone(), before, limit);
            // The activity time follows the last write a moment later.
            cut.thread.updated_at = page.thread.updated_at;
            assert_eq!(page, cut, "before {before:?}, limit {limit}");
            joined.extend(page.runs_submitted_earlier);
        }
    }
    assert_eq!(
        joined.into_iter().collect::<Vec<_>>(),
        ["steered", "successor", "waited"],
        "every joined run was cut by some page"
    );

    let unknown = talk
        .service
        .list_thread_history_page(ThreadHistoryPageRequest {
            scope: ThreadScope {
                agent_id: AgentId::new("someone-else").unwrap(),
                ..scope()
            },
            thread_id: talk.thread.clone(),
            before_sequence: None,
            limit: 5,
        })
        .await;
    assert!(matches!(
        unknown,
        Err(SessionThreadError::UnknownThread { .. })
    ));
}

#[tokio::test]
async fn history_pages_equal_the_cut_history_in_memory() {
    pages_equal_the_cut_history(Arc::new(InMemoryBackend::new())).await;
}

#[tokio::test]
async fn history_pages_equal_the_cut_history_libsql() {
    let dir = tempfile::tempdir().unwrap();
    let database = libsql::Builder::new_local(dir.path().join("threads.db"))
        .build()
        .await
        .unwrap();
    let backend = Arc::new(LibSqlRootFilesystem::new(Arc::new(database)).unwrap());
    backend.run_migrations().await.unwrap();
    pages_equal_the_cut_history(backend).await;
}

static POSTGRES: IsolatedPostgresProvisioner = IsolatedPostgresProvisioner::new(
    "postgres history page contract",
    "IRONCLAW_THREADS_HISTORY_POSTGRES_URL",
    "threads_pages_isolated_",
    PostgresUnreachable::Skip,
);

#[tokio::test]
async fn history_pages_equal_the_cut_history_postgres() {
    let Some(db) = POSTGRES.provision().await else {
        return;
    };
    let manager = deadpool_postgres::Manager::new(db.config().clone(), tokio_postgres::NoTls);
    let pool = deadpool_postgres::Pool::builder(manager)
        .max_size(4)
        .build()
        .unwrap();
    let backend = Arc::new(PostgresRootFilesystem::new(pool));
    backend.run_migrations().await.unwrap();
    pages_equal_the_cut_history(Arc::clone(&backend)).await;
}
