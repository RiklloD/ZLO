//! The inbox read model, driven through the surface that serves it.

use std::sync::atomic::AtomicUsize;

use async_trait::async_trait;
use ironclaw_host_api::ids::{ActivityId, CapabilityId, ThreadId};
use ironclaw_orchestrator::engine::Engine;
use ironclaw_orchestrator::model::ThreadScope;
use ironclaw_product_contracts::inbox::{
    INBOX_MUTATE_COMMAND_ID, INBOX_VIEW, InboxAction, InboxListResponse, InboxState,
};
use ironclaw_product_contracts::surface::{
    ProductSurface, ProductSurfaceInvokeRequest, ProductSurfaceInvokeResponse,
    ProductSurfaceQueryPage, ProductSurfaceQueryRequest, ProductSurfaceStreamRequest,
    ProductSurfaceStreamResponse,
};
use serde_json::{Value, json};

use super::*;
use crate::orchestration::OrchestratedProductSurface;
use crate::reborn_services::THREADS_VIEW;

/// The undecorated surface: one session thread, no automations. It counts
/// the session reads, one per rebuild of the inbox.
#[derive(Default)]
struct Sessions {
    reads: AtomicUsize,
    /// How long one session read takes.
    latency: Duration,
}

#[async_trait]
impl ProductSurface for Sessions {
    async fn invoke(
        &self,
        _caller: ProductSurfaceCaller,
        _request: ProductSurfaceInvokeRequest,
    ) -> Result<ProductSurfaceInvokeResponse, ProductSurfaceError> {
        Err(ProductSurfaceError::not_found())
    }

    async fn query(
        &self,
        _caller: ProductSurfaceCaller,
        request: ProductSurfaceQueryRequest,
    ) -> Result<ProductSurfaceQueryPage, ProductSurfaceError> {
        if request.view_id != THREADS_VIEW.id {
            return Err(ProductSurfaceError::not_found());
        }
        self.reads.fetch_add(1, Ordering::SeqCst);
        if !self.latency.is_zero() {
            tokio::time::sleep(self.latency).await;
        }
        Ok(ProductSurfaceQueryPage {
            items: vec![json!({"threads": [{
                "scope": {"tenant_id": "t1", "agent_id": "a1", "owner_user_id": "u1"},
                "thread_id": "chat", "created_by_actor_id": "u1",
                "title": "Plan the inbox", "metadata_json": null,
                "created_at": "2026-01-02T08:00:00Z", "updated_at": "2026-01-02T09:00:00Z"
            }]})],
            next_cursor: None,
        })
    }

    async fn stream_events(
        &self,
        _caller: ProductSurfaceCaller,
        _request: ProductSurfaceStreamRequest,
    ) -> Result<ProductSurfaceStreamResponse, ProductSurfaceError> {
        Err(ProductSurfaceError::not_found())
    }
}

fn caller(user: &str) -> ProductSurfaceCaller {
    ProductSurfaceCaller::new(
        TenantId::new("t1").unwrap(),
        UserId::new(user).unwrap(),
        None,
        None,
    )
}

fn scope(user: &str) -> ThreadScope {
    ThreadScope {
        tenant_id: TenantId::new("t1").unwrap(),
        user_id: UserId::new(user).unwrap(),
        agent_id: None,
        project_id: None,
    }
}

struct Rig {
    dir: tempfile::TempDir,
    engine: Arc<Engine>,
    sessions: Arc<Sessions>,
    hints: Arc<InboxHintBus>,
    surface: OrchestratedProductSurface,
}

impl Rig {
    /// An engine with `threads` threads of u1's beside the session thread.
    async fn new(threads: usize, latency: Duration) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let db = libsql::Builder::new_local(dir.path().join("o.db"))
            .build()
            .await
            .unwrap();
        let runtime = Arc::new(ironclaw_libsql_runtime::LibSqlRuntime::new(Arc::new(db)).unwrap());
        let engine = Engine::open_libsql(runtime, "ironclaw").await.unwrap();
        for n in 0..threads {
            let id = ThreadId::new(format!("thread-{n}")).unwrap();
            engine.ensure_thread(&id, &scope("u1"), None).await.unwrap();
        }
        let sessions = Arc::new(Sessions {
            latency,
            ..Sessions::default()
        });
        let hints = Arc::new(InboxHintBus::new());
        let inner: Arc<dyn ProductSurface> = sessions.clone();
        let surface = OrchestratedProductSurface::new(inner, Arc::clone(&engine), None)
            .with_inbox_hints(Arc::clone(&hints));
        Self {
            dir,
            engine,
            sessions,
            hints,
            surface,
        }
    }

    fn rebuilds(&self) -> usize {
        self.sessions.reads.load(Ordering::SeqCst)
    }

    async fn list(&self, user: &str) -> InboxListResponse {
        let request = ProductSurfaceQueryRequest {
            view_id: INBOX_VIEW.id.into(),
            input: json!({}),
            cursor: None,
            limit: None,
        };
        // safety: a ProductSurface read in a test, not a DB statement
        let page = self.surface.query(caller(user), request).await.unwrap();
        serde_json::from_value(page.items[0].clone()).unwrap()
    }

    async fn invoke(&self, operation: &str, input: Value) -> Result<Value, ProductSurfaceError> {
        let request = ProductSurfaceInvokeRequest {
            operation_id: CapabilityId::new(operation).unwrap(),
            input,
            activity_id: ActivityId::new(),
        };
        let answer = self.surface.invoke(caller("u1"), request).await?;
        Ok(answer.output)
    }
}

fn state_of(list: &InboxListResponse, thread: &str) -> InboxState {
    list.rows
        .iter()
        .find(|r| r.thread_id == thread)
        .unwrap()
        .state
}

#[tokio::test]
async fn reads_with_no_change_between_them_share_one_build() {
    let rig = Rig::new(3, Duration::ZERO).await;
    let first = rig.list("u1").await;
    assert_eq!(first.rows.len(), 4, "three engine threads and the session");
    for _ in 0..5 {
        assert_eq!(rig.list("u1").await, first);
    }
    assert_eq!(rig.rebuilds(), 1, "five more reads, no more scans");
    // Another user's list is their own: built once, and not u1's rows.
    let other = rig.list("u2").await;
    assert!(
        other
            .rows
            .iter()
            .all(|r| !r.thread_id.starts_with("thread-"))
    );
    assert_eq!(rig.rebuilds(), 2);
}

#[tokio::test]
async fn a_change_is_in_the_very_next_read() {
    let rig = Rig::new(1, Duration::ZERO).await;
    assert_eq!(state_of(&rig.list("u1").await, "chat"), InboxState::Inbox);
    rig.list("u2").await;
    let built = rig.rebuilds();

    // A mark through the surface answers with the list read back.
    let settled = rig
        .invoke(
            INBOX_MUTATE_COMMAND_ID,
            json!({"thread_id": "chat", "action": "settle"}),
        )
        .await
        .unwrap();
    let settled: InboxListResponse = serde_json::from_value(settled).unwrap();
    assert_eq!(state_of(&settled, "chat"), InboxState::Settled);
    assert_eq!(state_of(&rig.list("u1").await, "chat"), InboxState::Settled);

    // A change made elsewhere in the backend (a run, a title, another
    // surface) is announced on the hint bus: the read after the hint has it.
    rig.list("u1").await;
    let built_before_hint = rig.rebuilds();
    let owner = ProfileOwner::from(&scope("u1"));
    let thread = ThreadId::new("thread-0").unwrap();
    let store = rig.engine.store();
    store
        .inbox_mark(&owner, &thread, InboxAction::Pin, None, now_ms())
        .await
        .unwrap();
    rig.hints
        .notify_caller(&caller("u1"), Some("thread-0".into()));
    assert_eq!(
        state_of(&rig.list("u1").await, "thread-0"),
        InboxState::Pinned
    );
    assert_eq!(rig.rebuilds(), built_before_hint + 1);

    // Any command of the owner's stales their list, hint or no hint, even
    // one that fails. (This one reaches the inner surface, which has none.)
    store
        .inbox_mark(&owner, &thread, InboxAction::Unpin, None, now_ms())
        .await
        .unwrap();
    assert!(rig.invoke("some.command", json!({})).await.is_err());
    assert_eq!(
        state_of(&rig.list("u1").await, "thread-0"),
        InboxState::Inbox
    );

    // u1's commands stale u1's list only.
    rig.list("u2").await;
    let before = rig.rebuilds();
    assert!(rig.invoke("some.command", json!({})).await.is_err());
    rig.list("u2").await;
    assert_eq!(rig.rebuilds(), before, "u2 kept its snapshot");
    rig.list("u1").await;
    assert_eq!(rig.rebuilds(), before + 1);
    assert!(built < before);
}

#[tokio::test]
async fn a_snooze_coming_due_ends_the_snapshot_it_is_in() {
    let rig = Rig::new(0, Duration::ZERO).await;
    rig.list("u1").await;
    let until = now_ms() + 400;
    rig.invoke(
        INBOX_MUTATE_COMMAND_ID,
        json!({"thread_id": "chat", "action": "snooze", "until": until}),
    )
    .await
    .unwrap();
    assert_eq!(state_of(&rig.list("u1").await, "chat"), InboxState::Snoozed);
    let built = rig.rebuilds();
    assert_eq!(state_of(&rig.list("u1").await, "chat"), InboxState::Snoozed);
    assert_eq!(rig.rebuilds(), built, "still snoozed: the snapshot serves");

    // Past the wake time, well inside MAX_AGE, with no hint and no command.
    tokio::time::sleep(Duration::from_millis(450)).await;
    assert_ne!(state_of(&rig.list("u1").await, "chat"), InboxState::Snoozed);
    assert_eq!(rig.rebuilds(), built + 1);
}

/// Agents at work end the snapshot all the time, and that is when somebody
/// writes: the rebuild answers although another connection holds the lock.
#[tokio::test]
async fn a_rebuild_does_not_wait_for_a_writer() {
    let rig = Rig::new(1, Duration::ZERO).await;
    // The very first read makes the default profile.
    rig.list("u1").await;
    let path = rig.dir.path().join("o.db");
    let db = libsql::Builder::new_local(path).build().await.unwrap();
    let writer = db.connect().unwrap();
    // safety: takes the write lock of a test database; nothing is written
    writer.execute("BEGIN IMMEDIATE", ()).await.unwrap();
    rig.hints.notify_caller(&caller("u1"), None);
    assert_eq!(rig.list("u1").await.profiles.len(), 1);
    assert_eq!(rig.rebuilds(), 2, "the second read built the inbox anew");
    writer.execute("ROLLBACK", ()).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_reads_wait_for_one_build() {
    let rig = Rig::new(3, Duration::from_millis(50)).await;
    let lists = futures::future::join_all((0..16).map(|_| rig.list("u1"))).await;
    assert_eq!(rig.rebuilds(), 1, "sixteen readers, one scan");
    assert!(lists.iter().all(|list| list == &lists[0]));
}

fn built(marker: &'static str) -> Built<&'static str> {
    Built {
        joined: marker,
        wakes_at: None,
    }
}

#[tokio::test(start_paused = true)]
async fn a_snapshot_ages_out_and_a_failed_build_is_not_kept() {
    let (cache, hints, who) = (InboxCache::default(), InboxHintBus::new(), caller("u1"));
    let read = |marker: &'static str| {
        let (cache, hints, who) = (&cache, &hints, &who);
        async move {
            let joined = cache.get_or_build(who, hints, || async { Ok(built(marker)) });
            *joined.await.unwrap()
        }
    };
    assert_eq!(read("first").await, "first");
    tokio::time::advance(MAX_AGE - Duration::from_millis(1)).await;
    assert_eq!(read("second").await, "first", "young enough to serve");
    tokio::time::advance(Duration::from_millis(1)).await;
    assert_eq!(
        read("second").await,
        "second",
        "an unannounced change costs MAX_AGE at most"
    );

    // A build that fails answers its error and leaves nothing to serve.
    let owner = ProfileOwner::from(&scope("u1"));
    cache.invalidate(&owner);
    let failed = cache
        .get_or_build(&who, &hints, || async {
            Err(ProductSurfaceError::not_found())
        })
        .await;
    assert!(failed.is_err());
    assert_eq!(read("third").await, "third");

    // A reader that was waiting when the list went stale builds its own:
    // the build it waited for began before the change.
    cache.invalidate(&owner);
    let slow = cache.get_or_build(&who, &hints, || async {
        tokio::time::sleep(Duration::from_millis(10)).await;
        Ok(built("before the change"))
    });
    let late = async {
        tokio::time::sleep(Duration::from_millis(5)).await;
        hints.notify_caller(&who, None);
        read("after the change").await
    };
    let (slow, late) = tokio::join!(slow, late);
    assert_eq!(*slow.unwrap(), "before the change");
    assert_eq!(late, "after the change");
}

/// Cold (every read rebuilds) against warm (the snapshot serves), 300
/// threads. Prints the medians; `--nocapture` shows them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_warm_read_is_faster_than_a_cold_one() {
    let rig = Rig::new(300, Duration::ZERO).await;
    let median = |mut samples: Vec<Duration>| {
        samples.sort();
        samples[samples.len() / 2]
    };
    let mut cold = Vec::new();
    for _ in 0..30 {
        rig.hints.notify_caller(&caller("u1"), None);
        let at = std::time::Instant::now();
        rig.list("u1").await;
        cold.push(at.elapsed());
    }
    let mut warm = Vec::new();
    for _ in 0..30 {
        let at = std::time::Instant::now();
        rig.list("u1").await;
        warm.push(at.elapsed());
    }
    assert_eq!(rig.rebuilds(), 30, "the warm reads built nothing");
    rig.hints.notify_caller(&caller("u1"), None);
    let at = std::time::Instant::now();
    futures::future::join_all((0..16).map(|_| rig.list("u1"))).await;
    let burst = at.elapsed();
    assert_eq!(rig.rebuilds(), 31);
    let (cold, warm) = (median(cold), median(warm));
    eprintln!("inbox.list, 300 threads: cold {cold:?}, warm {warm:?}, 16 at once {burst:?}");
    assert!(
        warm < cold,
        "warm {warm:?} is not faster than cold {cold:?}"
    );
}
