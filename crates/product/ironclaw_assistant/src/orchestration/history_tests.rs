//! History search through the production decorator with a real engine and
//! a scripted CLI runtime: CLI threads (no session record, longer than the
//! timeline's history cap) become searchable by the background sweep and
//! after each completed turn, hits carry the id the thread timeline renders,
//! scaffolding never matches, CLI threads read from their runtime
//! transcript, and forks collapse into their lineage root.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use ironclaw_host_api::ids::{AgentId, TenantId, ThreadId, UserId};
use ironclaw_orchestrator::engine::Engine;
use ironclaw_orchestrator::model::{
    Author, RuntimeId, ThreadRecord, TransferDelivery, TransferId, TransferKind, TransferRecord,
    TransferStatus, TransferStrategy, now_ms,
};
use ironclaw_orchestrator::runtime::{
    CreateThread, CreatedThread, HistoryMessage, HistoryRole, RuntimeCapabilities, RuntimeError,
    SteerHow, SteerOutcome, TurnAdmission, TurnEventSink, TurnInput, TurnOutcome, TurnRuntime,
};
use ironclaw_product_contracts::history::{
    HISTORY_SEARCH_VIEW, HistorySearchMode, HistorySearchResponse, HistoryThreadOrigin,
};
use ironclaw_product_contracts::surface::{
    ProductSurface, ProductSurfaceCaller, ProductSurfaceError, ProductSurfaceInvokeRequest,
    ProductSurfaceInvokeResponse, ProductSurfaceQueryPage, ProductSurfaceQueryRequest,
    ProductSurfaceStreamRequest, ProductSurfaceStreamResponse,
};
use ironclaw_threads::{
    AcceptInboundMessageRequest, EnsureThreadRequest, InMemorySessionThreadService, MessageContent,
    SessionThreadService, ThreadScope,
};
use serde_json::{Value, json};

use super::history::wrap_surface;
use super::surface::{OrchestratedProductSurface, scope_of};

/// IronClaw's own surface stand-in: it holds no CLI thread.
struct Inner;

#[async_trait]
impl ProductSurface for Inner {
    async fn invoke(
        &self,
        _: ProductSurfaceCaller,
        _: ProductSurfaceInvokeRequest,
    ) -> Result<ProductSurfaceInvokeResponse, ProductSurfaceError> {
        Err(ProductSurfaceError::not_found())
    }
    async fn query(
        &self,
        _: ProductSurfaceCaller,
        _: ProductSurfaceQueryRequest,
    ) -> Result<ProductSurfaceQueryPage, ProductSurfaceError> {
        Err(ProductSurfaceError::not_found())
    }
    async fn stream_events(
        &self,
        _: ProductSurfaceCaller,
        _: ProductSurfaceStreamRequest,
    ) -> Result<ProductSurfaceStreamResponse, ProductSurfaceError> {
        Err(ProductSurfaceError::not_found())
    }
}

/// A CLI runtime whose sessions are scripted per thread; `history` honors
/// the "last `limit` messages" contract, as the real readers do.
#[derive(Default)]
struct ScriptedCli {
    history: Mutex<std::collections::HashMap<ThreadId, Vec<HistoryMessage>>>,
    /// Transcript reads, to prove what ingestion skips.
    reads: std::sync::atomic::AtomicUsize,
}

impl ScriptedCli {
    fn set(&self, thread: &ThreadId, messages: Vec<HistoryMessage>) {
        self.history
            .lock()
            .unwrap()
            .insert(thread.clone(), messages);
    }
}

#[async_trait]
impl TurnRuntime for ScriptedCli {
    fn id(&self) -> RuntimeId {
        RuntimeId::new("claude-cli").unwrap()
    }
    fn capabilities(&self) -> RuntimeCapabilities {
        RuntimeCapabilities::default()
    }
    async fn create_thread(&self, _: CreateThread) -> Result<CreatedThread, RuntimeError> {
        Err(RuntimeError::Unsupported("create"))
    }
    async fn start_turn(
        &self,
        _: &ThreadRecord,
        _: TurnInput,
    ) -> Result<TurnAdmission, RuntimeError> {
        Err(RuntimeError::Unsupported("turns"))
    }
    async fn steer(
        &self,
        _: &ThreadRecord,
        _: &str,
        _: SteerHow,
    ) -> Result<SteerOutcome, RuntimeError> {
        Err(RuntimeError::Unsupported("steer"))
    }
    async fn cancel(&self, _: &ThreadRecord, _: &str) -> Result<(), RuntimeError> {
        Ok(())
    }
    async fn history(
        &self,
        thread: &ThreadRecord,
        limit: usize,
    ) -> Result<Vec<HistoryMessage>, RuntimeError> {
        self.reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let all = self
            .history
            .lock()
            .unwrap()
            .get(&thread.thread_id)
            .cloned()
            .unwrap_or_default();
        let skip = all.len().saturating_sub(limit);
        Ok(all.into_iter().skip(skip).collect())
    }
}

fn msg(role: HistoryRole, text: &str) -> HistoryMessage {
    HistoryMessage {
        role,
        text: text.into(),
        tool_calls: Vec::new(),
        run_id: None,
        hidden: false,
        at: None,
        steer_id: None,
    }
}

fn owner() -> ProductSurfaceCaller {
    ProductSurfaceCaller::new(
        TenantId::new("t").unwrap(),
        UserId::new("owner").unwrap(),
        Some(AgentId::new("agent").unwrap()),
        None,
    )
}

fn transcript_scope() -> ThreadScope {
    crate::history_search::caller_thread_scope(&owner()).unwrap()
}

async fn engine() -> (tempfile::TempDir, Arc<Engine>) {
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(
        libsql::Builder::new_local(dir.path().join("o.db"))
            .build()
            .await
            .unwrap(),
    );
    let runtime = Arc::new(ironclaw_libsql_runtime::LibSqlRuntime::new(db).unwrap());
    (dir, Engine::open_libsql(runtime, "ironclaw").await.unwrap())
}

async fn cli_thread(engine: &Engine, id: &str, title: &str) -> ThreadId {
    let thread = ThreadId::new(id).unwrap();
    let mut record = ThreadRecord::new(
        thread.clone(),
        scope_of(&owner()),
        RuntimeId::new("claude-cli").unwrap(),
    );
    record.title = Some(title.into());
    engine.store().ensure_thread(&record).await.unwrap();
    thread
}

async fn history(surface: &dyn ProductSurface, input: Value) -> HistorySearchResponse {
    let page = surface
        .query(
            owner(),
            ProductSurfaceQueryRequest {
                view_id: HISTORY_SEARCH_VIEW.id.into(),
                input,
                cursor: None,
                limit: None,
            },
        )
        .await
        .unwrap();
    serde_json::from_value(page.items[0].clone()).unwrap()
}

/// Run the background indexing to completion in the foreground — the owner
/// sweep (which records the owner as swept) and the caller's index
/// catch-up — then search once: the index must report complete with
/// `thread` among the hits. No timing: each loop is a bounded progress
/// loop whose bound only guards against a hang.
async fn search_until(
    surface: &dyn ProductSurface,
    engine: &Arc<Engine>,
    threads: &Arc<dyn SessionThreadService>,
    query: &str,
    thread: &str,
) -> HistorySearchResponse {
    let owner = ironclaw_orchestrator::profiles::ProfileOwner::from(&scope_of(&owner()));
    let weak = Arc::downgrade(engine);
    let mut swept = false;
    for _ in 0..1_000 {
        if super::history_ingest::sweep(&weak, threads.as_ref(), &owner).await {
            swept = true;
            break;
        }
    }
    assert!(swept, "the owner sweep never completed");
    let mut indexed = false;
    for _ in 0..10_000 {
        if threads
            .advance_message_search_index(&transcript_scope(), 500)
            .await
            .unwrap()
            .complete
        {
            indexed = true;
            break;
        }
    }
    assert!(indexed, "the search index never caught up");
    let found = history(surface, json!({"query": query})).await;
    assert!(found.index_complete, "{query}: index incomplete: {found:?}");
    assert!(
        found.threads.iter().any(|t| t.thread_id == thread),
        "{query} not found in {thread}: {found:?}"
    );
    found
}

/// Hang guard for waits on background work: generous, never a budget the
/// work is expected to meet.
const HANG_GUARD: Duration = Duration::from_secs(60);

/// Wait until `done` holds, letting spawned tasks run; panics only if the
/// background work hangs.
async fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = std::time::Instant::now() + HANG_GUARD;
    while !done() {
        assert!(
            std::time::Instant::now() < deadline,
            "{what}: background work hung"
        );
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
}

/// The production path with no foreground help: each search starts the
/// background sweep and catch-up, and the desktop asks again once that work
/// is idle. More CLI threads than one sweep pass takes, so completion needs
/// a second pass started by a later search.
#[tokio::test]
async fn background_indexing_alone_completes_through_repeated_searches() {
    let (_dir, engine) = engine().await;
    let cli = Arc::new(ScriptedCli::default());
    engine.register_runtime(cli.clone());
    let threads: Arc<dyn SessionThreadService> = Arc::new(InMemorySessionThreadService::default());
    for n in 0..30 {
        let thread = cli_thread(&engine, &format!("cli-bg-{n:02}"), "Background").await;
        cli.set(
            &thread,
            vec![msg(HistoryRole::User, &format!("item wombat{n:02}"))],
        );
    }
    let surface = wrap_surface(
        Arc::new(Inner),
        Some(Arc::clone(&engine)),
        Arc::clone(&threads),
    );
    let owner = ironclaw_orchestrator::profiles::ProfileOwner::from(&scope_of(&owner()));
    let scope = transcript_scope();

    let deadline = std::time::Instant::now() + HANG_GUARD;
    let mut searches = 0;
    loop {
        let found = history(surface.as_ref(), json!({"query": "wombat00"})).await;
        searches += 1;
        if found.index_complete {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the index never completed after {searches} searches"
        );
        // The explicit completion signal: the work this search started is
        // idle (both single-flight slots released). Then ask again.
        wait_until("background indexing", || {
            !super::history_ingest::owner_sweeping(&engine, &owner)
                && !crate::history_search::index_catch_up_running(&scope)
        })
        .await;
    }
    assert!(searches >= 2, "the first search only starts the work");
    for n in 0..30 {
        let found = history(surface.as_ref(), json!({"query": format!("wombat{n:02}")})).await;
        let ids: Vec<&str> = found.threads.iter().map(|t| t.thread_id.as_str()).collect();
        assert_eq!(
            ids,
            [format!("cli-bg-{n:02}")],
            "every CLI thread was indexed in the background"
        );
    }
}

/// A sweep dropped before it finishes (its runtime shut down, or it
/// panicked) frees the owner, so the next search starts another pass.
#[test]
fn an_unfinished_sweep_frees_its_owner() {
    let setup = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let (_dir, engine) = setup.block_on(engine());
    let threads: Arc<dyn SessionThreadService> = Arc::new(InMemorySessionThreadService::default());
    let owner = ironclaw_orchestrator::profiles::ProfileOwner::from(&scope_of(&owner()));
    let sweeping = || super::history_ingest::owner_sweeping(&engine, &owner);

    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    {
        let _entered = runtime.enter();
        super::history_ingest::spawn_owner_sweep(&engine, &threads, owner.clone());
    }
    assert!(sweeping(), "sweep claimed");

    // Never driven: shutting the runtime down drops the task unfinished.
    drop(runtime);

    assert!(
        !sweeping(),
        "a dropped sweep must not hold its owner forever"
    );
    assert!(!super::history_ingest::owner_swept(&engine, &owner));
}

#[tokio::test]
async fn cli_threads_become_searchable_and_navigable() {
    let (_dir, engine) = engine().await;
    let cli = Arc::new(ScriptedCli::default());
    engine.register_runtime(cli.clone());
    let threads: Arc<dyn SessionThreadService> = Arc::new(InMemorySessionThreadService::default());

    // A CLI-only thread (no session record) longer than the timeline's
    // history cap, whose oldest message carries the word.
    let long = cli_thread(&engine, "cli-long", "Long terminal session").await;
    let mut long_history = vec![msg(HistoryRole::User, "the porcupine migration plan")];
    long_history.extend((0..2_100).map(|n| msg(HistoryRole::Assistant, &format!("step {n}"))));
    cli.set(&long, long_history);
    // A short one, with engine scaffolding the person never typed.
    let short = cli_thread(&engine, "cli-short", "Terminal").await;
    cli.set(
        &short,
        vec![
            msg(HistoryRole::User, "rename the heron module"),
            msg(HistoryRole::Assistant, "renamed heron to egret"),
            HistoryMessage {
                run_id: Some("r-result".into()),
                ..msg(
                    HistoryRole::User,
                    "Delegated work finished. Use these results to continue.\n\nkestrel",
                )
            },
        ],
    );
    // The engine delivered that result itself: provenance, not text.
    engine
        .store()
        .record_scaffolding_run(
            &short,
            "r-result",
            ironclaw_orchestrator::runtime::TurnOrigin::ResultDelivery,
        )
        .await
        .unwrap();

    let orchestrated: Arc<dyn ProductSurface> = Arc::new(OrchestratedProductSurface::new(
        Arc::new(Inner),
        Arc::clone(&engine),
        None,
    ));
    let surface = wrap_surface(
        Arc::clone(&orchestrated),
        Some(Arc::clone(&engine)),
        Arc::clone(&threads),
    );

    // The first search starts the sweep and says the index is incomplete.
    let first = history(surface.as_ref(), json!({"query": "porcupine"})).await;
    assert!(!first.index_complete);

    let found = search_until(surface.as_ref(), &engine, &threads, "porcupine", "cli-long").await;
    assert_eq!(
        found.threads[0].title.as_deref(),
        Some("Long terminal session")
    );

    // A hit carries the id the thread's own timeline renders for it.
    let hit = search_until(surface.as_ref(), &engine, &threads, "heron", "cli-short")
        .await
        .threads[0]
        .hits[0]
        .clone();
    let timeline = orchestrated
        .query(
            owner(),
            ProductSurfaceQueryRequest {
                view_id: crate::reborn_services::TIMELINE_VIEW.id.to_string(),
                input: json!({"thread_id": "cli-short", "limit": 50}),
                cursor: None,
                limit: None,
            },
        )
        .await
        .unwrap();
    let rendered: Vec<String> = timeline.items[0]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["message_id"].as_str().unwrap().to_string())
        .collect();
    assert!(
        rendered.contains(&hit.message_id),
        "hit opens a rendered row"
    );

    // Engine scaffolding (by provenance) never matches.
    assert!(
        history(surface.as_ref(), json!({"query": "kestrel"}))
            .await
            .threads
            .is_empty()
    );

    // A CLI thread reads from its runtime transcript, visible rows only.
    let read = history(surface.as_ref(), json!({"thread_id": "cli-short"})).await;
    assert_eq!(read.mode, HistorySearchMode::Read);
    let texts: Vec<&str> = read.messages.iter().map(|m| m.text.as_str()).collect();
    assert_eq!(texts, ["rename the heron module", "renamed heron to egret"]);
    let scroll = history(
        surface.as_ref(),
        json!({"thread_id": "cli-short", "around_message_id": hit.message_id, "window": 1}),
    )
    .await;
    assert_eq!(scroll.mode, HistorySearchMode::Scroll);
    assert!(
        scroll
            .messages
            .iter()
            .any(|m| m.message_id == hit.message_id)
    );

    // A CLI run reaches the same search through the bridge's MCP route,
    // as its session thread.
    let bridge = ironclaw_cli_providers::bridge::CliBridge::new(Duration::from_secs(10));
    super::history::register_history_bridge_tool(&bridge, &engine, Arc::clone(&threads));
    let token = bridge.mint_token(
        ironclaw_cli_providers::bridge::SessionGrant {
            thread_id: short.clone(),
            run_id: "r".into(),
        },
        Duration::from_secs(60),
    );
    let body = json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call",
        "params": {"name": "history_search", "arguments": {"query": "heron"}}});
    let answer = ironclaw_cli_providers::bridge::serve_mcp(
        &bridge,
        &engine,
        true,
        Some(&format!("Bearer {token}")),
        body.to_string().as_bytes(),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(answer["result"]["isError"], false);
    let text = answer["result"]["content"][0]["text"].as_str().unwrap();
    let via_mcp: HistorySearchResponse = serde_json::from_str(text).unwrap();
    assert_eq!(via_mcp.threads[0].thread_id, "cli-short");
    // `history_search` is a pure owner-scoped read, so it is auto-allowed
    // on both ZLO-started and outside MCP sessions.
    let grant = ironclaw_cli_providers::bridge::SessionGrant {
        thread_id: short.clone(),
        run_id: "r".into(),
    };
    let provider = super::history::HistoryBridgeTool {
        engine: Arc::downgrade(&engine),
        threads: Arc::clone(&threads),
    };
    assert_eq!(
        ironclaw_cli_providers::bridge_tools::BridgeToolProvider::call_approval(
            &provider,
            &grant,
            "history_search",
        )
        .await,
        ironclaw_cli_providers::bridge_tools::BridgeCallApproval::Allow,
    );

    // A completed turn re-indexes the thread.
    let mut grown = cli.history.lock().unwrap().get(&short).cloned().unwrap();
    grown.push(msg(HistoryRole::Assistant, "the toucan follow-up landed"));
    cli.set(&short, grown);
    engine
        .store()
        .set_turn_running(&short, Some("run-2"), now_ms())
        .await
        .unwrap();
    engine
        .turn_finished(
            &short,
            Some("run-2".into()),
            TurnOutcome::completed(None),
            now_ms(),
        )
        .await;
    search_until(surface.as_ref(), &engine, &threads, "toucan", "cli-short").await;
}

#[tokio::test]
async fn forks_collapse_into_their_lineage_root() {
    let (_dir, engine) = engine().await;
    let threads: Arc<dyn SessionThreadService> = Arc::new(InMemorySessionThreadService::default());
    let scope = transcript_scope();
    for id in ["root", "fork", "other"] {
        let thread = ThreadId::new(id).unwrap();
        threads
            .ensure_thread(EnsureThreadRequest {
                scope: scope.clone(),
                thread_id: Some(thread.clone()),
                created_by_actor_id: "owner".into(),
                title: None,
                metadata_json: None,
            })
            .await
            .unwrap();
        threads
            .accept_inbound_message(AcceptInboundMessageRequest {
                scope: scope.clone(),
                thread_id: thread,
                actor_id: "owner".into(),
                source_binding_id: None,
                reply_target_binding_id: None,
                external_event_id: None,
                content: MessageContent::text(format!("deploy notes from {id}")),
            })
            .await
            .unwrap();
    }
    engine
        .store()
        .insert_transfer(&TransferRecord {
            id: TransferId::generate(),
            kind: TransferKind::Fork,
            source_thread: ThreadId::new("root").unwrap(),
            target_thread: Some(ThreadId::new("fork").unwrap()),
            source_point: None,
            base_point: None,
            strategy: TransferStrategy::PortableContext,
            status: TransferStatus::Consumed,
            delivery: TransferDelivery::NextMessage,
            handoff: None,
            created_by: Author::User,
            created_at: now_ms(),
            consumed_at: Some(now_ms()),
            unattended: false,
        })
        .await
        .unwrap();
    let surface = wrap_surface(Arc::new(Inner), Some(engine), threads);
    let found = history(surface.as_ref(), json!({"query": "deploy"})).await;
    assert_eq!(
        found.threads.len(),
        2,
        "the fork and its root are one result"
    );
    let forked = found
        .threads
        .iter()
        .find(|t| t.thread_id == "fork" || t.thread_id == "root")
        .unwrap();
    assert_eq!(forked.origin, HistoryThreadOrigin::Own);
    assert_eq!(forked.related_thread_ids.len(), 1);
}

/// The carried-context rule in `ironclaw_threads` strips exactly the
/// context the orchestrator prepends (it cannot name that crate, so this
/// pins it). Whole engine turns are not text-matched at all: they are left
/// out by provenance (`scaffolding_runs`), so these read as typed text.
#[test]
fn carried_context_rule_matches_the_orchestrator_format() {
    use ironclaw_orchestrator::handoff::{delta_context, portable_context};
    use ironclaw_threads::visible_user_text;

    let messages = vec![msg(HistoryRole::User, "earlier question")];
    let portable = portable_context(&messages, "Title", "src", "claude", "fork", 10_000);
    assert_eq!(visible_user_text(&portable), None);
    assert_eq!(
        visible_user_text(&format!("{portable}\n\n---\n\nmy typed text")),
        Some("my typed text")
    );
    let delta = delta_context(&messages, "Fork", "f", 0, 10_000);
    assert_eq!(visible_user_text(&delta), None);
    let continue_prompt = ironclaw_orchestrator::restart::CONTINUE_PROMPT;
    assert_eq!(visible_user_text(continue_prompt), Some(continue_prompt));
}

/// Engine turns are left out by provenance: the engine's continue prompt
/// (a recorded scaffolding run) is not a result nor a read row, while the
/// person typing the same opening words is both.
#[tokio::test]
async fn engine_turns_are_excluded_by_provenance_not_text() {
    let (_dir, engine) = engine().await;
    let cli = Arc::new(ScriptedCli::default());
    engine.register_runtime(cli.clone());
    let threads: Arc<dyn SessionThreadService> = Arc::new(InMemorySessionThreadService::default());
    let thread = cli_thread(&engine, "cli-prov", "Provenance").await;
    let in_run = |role, text: &str, run: &str| HistoryMessage {
        run_id: Some(run.into()),
        ..msg(role, text)
    };
    cli.set(
        &thread,
        vec![
            in_run(
                HistoryRole::User,
                "Continue where you left off.",
                "r-engine",
            ),
            in_run(
                HistoryRole::Assistant,
                "resuming the quokka count",
                "r-engine",
            ),
            in_run(
                HistoryRole::User,
                "Continue where you left off. Then explain the failure.",
                "r-person",
            ),
            in_run(
                HistoryRole::Assistant,
                "the failure was a timeout",
                "r-person",
            ),
        ],
    );
    engine
        .store()
        .record_scaffolding_run(
            &thread,
            "r-engine",
            ironclaw_orchestrator::runtime::TurnOrigin::AutoContinue,
        )
        .await
        .unwrap();
    let surface = wrap_surface(
        Arc::new(Inner),
        Some(Arc::clone(&engine)),
        Arc::clone(&threads),
    );
    let found = search_until(surface.as_ref(), &engine, &threads, "continue", "cli-prov").await;
    let snippets: Vec<&str> = found.threads[0]
        .hits
        .iter()
        .map(|h| h.snippet.as_str())
        .collect();
    assert_eq!(
        snippets,
        ["Continue where you left off. Then explain the failure."],
        "only the person's turn matches"
    );
    // The engine run's reply is still the assistant's text, and searchable.
    search_until(surface.as_ref(), &engine, &threads, "quokka", "cli-prov").await;
    let read = history(surface.as_ref(), json!({"thread_id": "cli-prov"})).await;
    let texts: Vec<&str> = read.messages.iter().map(|m| m.text.as_str()).collect();
    assert_eq!(
        texts,
        [
            "resuming the quokka count",
            "Continue where you left off. Then explain the failure.",
            "the failure was a timeout"
        ]
    );
}

/// Ingestion re-keys segment rows exactly as the stitched timeline does.
#[test]
fn segment_ids_match_the_stitched_timeline() {
    let thread = ThreadId::new("t").unwrap();
    let base = super::external::timeline_message_id(&thread, 3);
    let old = json!(base).to_string();
    let stitched = uuid::Uuid::new_v5(
        &uuid::Uuid::NAMESPACE_OID,
        format!("{thread}:2:{old}").as_bytes(),
    );
    assert_eq!(
        super::external::segment_message_id(&thread, 2, base),
        stitched
    );
}

/// Every mode of the model tool's answer (`answer_history`) is a pure read:
/// before the scope is ready it refuses without touching storage writes,
/// and once ready it answers from a fresh service over a backend that
/// rejects every write.
#[tokio::test]
async fn tool_answers_are_pure_reads_ready_or_not() {
    use ironclaw_filesystem::{
        Fault, FaultInjecting, FilesystemOperation as Op, InMemoryBackend, ScopedFilesystem,
    };
    use ironclaw_host_api::mount::{MountGrant, MountPermissions, MountView};
    use ironclaw_host_api::path::{MountAlias, VirtualPath};
    use ironclaw_threads::FilesystemSessionThreadService;

    const WRITES: [Op; 7] = [
        Op::WriteFile,
        Op::Delete,
        Op::EnsureIndex,
        Op::BeginTxn,
        Op::Append,
        Op::ReserveSeq,
        Op::CreateSubtreeAtomic,
    ];
    let guarded = Arc::new(FaultInjecting::new(InMemoryBackend::new()));
    let service = || {
        let mounts = MountView::new(vec![MountGrant::new(
            MountAlias::new("/threads").unwrap(),
            VirtualPath::new("/tenants/t/users/owner/threads").unwrap(),
            MountPermissions::read_write_list_delete(),
        )])
        .unwrap();
        Arc::new(FilesystemSessionThreadService::new(Arc::new(
            ScopedFilesystem::with_fixed_view(Arc::clone(&guarded), mounts),
        )))
    };
    let writes = || WRITES.iter().map(|op| guarded.count(*op)).sum::<usize>();
    let scope = transcript_scope();
    let orch_scope = scope_of(&owner());
    let writer = service();
    let thread = ThreadId::new("thread-tool").unwrap();
    writer
        .ensure_thread(EnsureThreadRequest {
            scope: scope.clone(),
            thread_id: Some(thread.clone()),
            created_by_actor_id: "owner".into(),
            title: None,
            metadata_json: None,
        })
        .await
        .unwrap();
    let accepted = writer
        .accept_inbound_message(AcceptInboundMessageRequest {
            scope: scope.clone(),
            thread_id: thread.clone(),
            actor_id: "owner".into(),
            source_binding_id: None,
            reply_target_binding_id: None,
            external_event_id: None,
            content: MessageContent::text("the albatross route"),
        })
        .await
        .unwrap();
    let modes = [
        json!({"query": "albatross"}),
        json!({"thread_id": "thread-tool"}),
        json!({"thread_id": "thread-tool", "around_message_id": accepted.message_id.to_string()}),
        json!({}),
    ];
    let ask = |svc: Arc<FilesystemSessionThreadService<_>>, input: Value| {
        let (scope, orch_scope) = (scope.clone(), orch_scope.clone());
        async move {
            let request = serde_json::from_value(input).unwrap();
            super::history::answer_history(None, svc.as_ref(), &scope, &orch_scope, &request).await
        }
    };

    // Not ready: every mode refuses, and nothing is written.
    let before = writes();
    for input in &modes {
        let answer = ask(service(), input.clone()).await;
        assert!(
            matches!(
                answer,
                Err(crate::history_search::HistorySearchError::NotReady)
            ),
            "{input}"
        );
    }
    assert_eq!(writes(), before, "an unready answer wrote");

    // The background step makes the scope ready (writes allowed here).
    while !writer
        .advance_message_search_index(&scope, 100)
        .await
        .unwrap()
        .complete
    {}
    for op in WRITES {
        guarded.add_fault(Fault::on(op));
    }
    let before = writes();
    for input in &modes {
        let answer = ask(service(), input.clone()).await;
        assert!(answer.is_ok(), "{input}: {answer:?}");
    }
    let found = ask(service(), modes[0].clone()).await.unwrap();
    assert_eq!(found.threads[0].thread_id, "thread-tool");
    assert_eq!(writes(), before, "a ready answer wrote");
}

/// A CLI transcript longer than the old 2,000-message window: a recent hit
/// opens the row with that text in the newest timeline page, and an old hit
/// is reachable by paging the timeline back with its cursor.
#[tokio::test]
async fn long_cli_thread_hits_open_their_own_timeline_rows() {
    let (_dir, engine) = engine().await;
    let cli = Arc::new(ScriptedCli::default());
    engine.register_runtime(cli.clone());
    let threads: Arc<dyn SessionThreadService> = Arc::new(InMemorySessionThreadService::default());
    let big = cli_thread(&engine, "cli-big", "Big").await;
    let history: Vec<HistoryMessage> = (0..2_600)
        .map(|n| {
            let word = match n {
                10 => " oldword",
                2_590 => " newword",
                _ => "",
            };
            let role = if n % 2 == 0 {
                HistoryRole::User
            } else {
                HistoryRole::Assistant
            };
            msg(role, &format!("line {n}{word}"))
        })
        .collect();
    cli.set(&big, history);
    let orchestrated: Arc<dyn ProductSurface> = Arc::new(OrchestratedProductSurface::new(
        Arc::new(Inner),
        Arc::clone(&engine),
        None,
    ));
    let surface = wrap_surface(
        Arc::clone(&orchestrated),
        Some(Arc::clone(&engine)),
        Arc::clone(&threads),
    );
    let timeline = |cursor: Option<String>| {
        let orchestrated = Arc::clone(&orchestrated);
        async move {
            let page = orchestrated
                .query(
                    owner(),
                    ProductSurfaceQueryRequest {
                        view_id: crate::reborn_services::TIMELINE_VIEW.id.to_string(),
                        input: json!({"thread_id": "cli-big", "limit": 200}),
                        cursor,
                        limit: None,
                    },
                )
                .await
                .unwrap();
            let item = page.items[0].clone();
            (
                item["messages"].as_array().unwrap().clone(),
                page.next_cursor,
            )
        }
    };
    let row_text = |rows: &[Value], id: &str| {
        rows.iter()
            .find(|r| r["message_id"].as_str() == Some(id))
            .and_then(|r| r["content"].as_str().map(str::to_string))
    };

    let recent = search_until(surface.as_ref(), &engine, &threads, "newword", "cli-big")
        .await
        .threads[0]
        .hits[0]
        .clone();
    let (newest, mut cursor) = timeline(None).await;
    assert_eq!(
        row_text(&newest, &recent.message_id).as_deref(),
        Some("line 2590 newword"),
        "a recent hit opens its own row in the newest page"
    );

    let old = search_until(surface.as_ref(), &engine, &threads, "oldword", "cli-big")
        .await
        .threads[0]
        .hits[0]
        .clone();
    let mut found = None;
    while let Some(c) = cursor.take() {
        let (rows, next) = timeline(Some(c)).await;
        if let Some(text) = row_text(&rows, &old.message_id) {
            found = Some(text);
            break;
        }
        cursor = next;
    }
    assert_eq!(
        found.as_deref(),
        Some("line 10 oldword"),
        "paging reaches an old hit"
    );
}

/// A CLI session rewritten shorter (1,000 rows become 100 different ones):
/// the next ingestion notices, re-indexes it as a new generation, and the
/// old rows stop matching while the new ones and later appends match.
#[tokio::test]
async fn rewritten_cli_transcripts_are_reindexed() {
    let (_dir, engine) = engine().await;
    let cli = Arc::new(ScriptedCli::default());
    engine.register_runtime(cli.clone());
    let threads: Arc<dyn SessionThreadService> = Arc::new(InMemorySessionThreadService::default());
    let thread = cli_thread(&engine, "cli-rw", "Rewritten").await;
    cli.set(
        &thread,
        (0..1_000)
            .map(|n| msg(HistoryRole::User, &format!("obsolete zephyr {n}")))
            .collect(),
    );
    let surface = wrap_surface(
        Arc::new(Inner),
        Some(Arc::clone(&engine)),
        Arc::clone(&threads),
    );
    search_until(surface.as_ref(), &engine, &threads, "zephyr", "cli-rw").await;

    cli.set(
        &thread,
        (0..100)
            .map(|n| msg(HistoryRole::User, &format!("fresh quasar {n}")))
            .collect(),
    );
    let record = engine.store().thread(&thread).await.unwrap().unwrap();
    super::history_ingest::ingest_thread(&engine, threads.as_ref(), &record)
        .await
        .unwrap();
    search_until(surface.as_ref(), &engine, &threads, "quasar", "cli-rw").await;
    assert!(
        history(surface.as_ref(), json!({"query": "zephyr"}))
            .await
            .threads
            .is_empty(),
        "rows the rewrite removed no longer match"
    );

    let mut grown = cli.history.lock().unwrap().get(&thread).cloned().unwrap();
    grown.push(msg(HistoryRole::Assistant, "the nebula follow-up"));
    cli.set(&thread, grown);
    super::history_ingest::ingest_thread(&engine, threads.as_ref(), &record)
        .await
        .unwrap();
    search_until(surface.as_ref(), &engine, &threads, "nebula", "cli-rw").await;
}

/// The owner sweep is bounded per pass and resumable: a pass stops at its
/// thread budget, the next pass reads only the threads not yet current, and
/// a thread whose activity did not change is never re-read.
#[tokio::test]
async fn sweeps_are_bounded_and_skip_current_threads() {
    use std::sync::atomic::Ordering::SeqCst;
    let (_dir, engine) = engine().await;
    let cli = Arc::new(ScriptedCli::default());
    engine.register_runtime(cli.clone());
    let threads: Arc<dyn SessionThreadService> = Arc::new(InMemorySessionThreadService::default());
    for n in 0..30 {
        let thread = cli_thread(&engine, &format!("cli-{n:02}"), "T").await;
        cli.set(
            &thread,
            vec![msg(HistoryRole::User, &format!("item {n} mongoose"))],
        );
    }
    let owner = ironclaw_orchestrator::profiles::ProfileOwner::from(&scope_of(&owner()));
    let weak = Arc::downgrade(&engine);

    assert!(
        !super::history_ingest::sweep(&weak, threads.as_ref(), &owner).await,
        "the first pass stops at its budget"
    );
    assert_eq!(cli.reads.load(SeqCst), 25);
    assert!(super::history_ingest::sweep(&weak, threads.as_ref(), &owner).await);
    assert_eq!(
        cli.reads.load(SeqCst),
        30,
        "the second pass reads only the rest"
    );
    assert!(super::history_ingest::sweep(&weak, threads.as_ref(), &owner).await);
    assert_eq!(
        cli.reads.load(SeqCst),
        30,
        "current threads are not re-read"
    );
}

/// A burst of completions for one thread runs one ingestion plus at most
/// one coalesced follow-up, not one per completion.
#[tokio::test]
async fn completion_bursts_coalesce_per_thread() {
    use ironclaw_orchestrator::engine::TurnCompletedListener;
    use std::sync::atomic::Ordering::SeqCst;
    let (_dir, engine) = engine().await;
    let cli = Arc::new(ScriptedCli::default());
    engine.register_runtime(cli.clone());
    let threads: Arc<dyn SessionThreadService> = Arc::new(InMemorySessionThreadService::default());
    let thread = cli_thread(&engine, "cli-burst", "Burst").await;
    cli.set(&thread, vec![msg(HistoryRole::User, "burst lemur")]);
    let listener = super::history_ingest::IngestOnCompletion::new(
        Arc::downgrade(&engine),
        Arc::clone(&threads),
    );
    let record = engine.store().thread(&thread).await.unwrap().unwrap();
    for _ in 0..10 {
        listener.turn_completed(&record);
    }
    // The listener's own completion signal: its per-thread entry is removed
    // when the last coalesced ingestion finishes.
    wait_until("completion ingestion", || {
        listener.running.lock().unwrap().is_empty()
    })
    .await;
    let reads = cli.reads.load(SeqCst);
    assert!(
        (1..=2).contains(&reads),
        "10 completions ran {reads} ingestions"
    );
}
