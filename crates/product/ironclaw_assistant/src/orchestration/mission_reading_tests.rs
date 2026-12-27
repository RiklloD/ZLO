//! Catching up: what reading a project clears, and history across profiles.

use std::sync::Arc;

use async_trait::async_trait;
use ironclaw_host_api::ids::ThreadId;
use ironclaw_orchestrator::inbox::SavedTitle;
use ironclaw_orchestrator::model::{ProfileId, TurnLogId, TurnLogRecord, TurnState, now_ms};
use ironclaw_orchestrator::profiles::ProfileOwner;
use ironclaw_orchestrator::runtime::{TurnEndStatus, TurnEventSink, TurnOutcome};
use ironclaw_product_contracts::inbox::InboxAction;
use ironclaw_product_contracts::mission::*;
use ironclaw_product_contracts::profiles::{PROFILE_VIEW, PROFILES_VIEW, ProfileSettings};
use ironclaw_product_contracts::surface::{
    ProductSurface, ProductSurfaceCaller, ProductSurfaceError, ProductSurfaceInvokeRequest,
    ProductSurfaceInvokeResponse, ProductSurfaceQueryPage, ProductSurfaceQueryRequest,
    ProductSurfaceStreamRequest, ProductSurfaceStreamResponse,
};
use serde_json::json;

use super::mission_tests::{caller, invoke_cmd, query_map, scope, setup};

/// A task handed to another computer, or run without a thread, has nothing
/// here to stamp as visited: reading its project is what reads it.
#[tokio::test]
async fn reading_a_project_reads_its_tasks_that_have_no_thread_here() {
    let (_dir, db, engine, _catalog, _hints, surface) = setup().await;
    let now = now_ms();
    for id in ["root", "kid"] {
        let id = ThreadId::new(id).unwrap();
        engine.ensure_thread(&id, &scope(), None).await.unwrap();
    }
    db.connect()
        .unwrap()
        // safety: single test-fixture INSERT statement
        .execute(
            "INSERT INTO orch_tasks (id, parent_thread, child_thread, root_thread, depth, title, role, runtime_id, prompt, status, created_at, finished_at) \
             VALUES ('t1', 'root', 'kid', 'root', 1, 'Here', 'worker', 'ironclaw', 'p', 'completed', ?1, ?1), \
                    ('t2', 'root', NULL, 'root', 1, 'Without a thread', 'worker', 'ironclaw', 'p', 'completed', ?1, ?1)",
            [libsql::Value::Integer(now)],
        )
        .await
        .unwrap();
    let states = |map: &MissionMap| -> Vec<(String, MapTaskState)> {
        map.profiles
            .iter()
            .flat_map(|p| &p.projects)
            .flat_map(|p| &p.tasks)
            .map(|t| (t.title.clone(), t.state))
            .collect()
    };
    let news = MapTaskState::NewResult;
    assert_eq!(
        states(&query_map(&surface).await),
        [("Here".into(), news), ("Without a thread".into(), news)]
    );

    let _: MissionAck = invoke_cmd(
        &surface,
        MISSION_MARK_READ_COMMAND_ID,
        MissionMarkReadRequest {
            thread_id: "root".into(),
        },
    )
    .await;
    let map = query_map(&surface).await;
    let done = MapTaskState::Done;
    assert_eq!(
        states(&map),
        [("Here".into(), done), ("Without a thread".into(), done)]
    );
    let project = &map.profiles.iter().find(|p| !p.projects.is_empty());
    let project = &project.expect("a project").projects[0];
    assert_eq!(project.state, MapProjectState::CompleteRead);
    assert_eq!(
        project.title, "Here",
        "unnamed, it is called by its first task"
    );

    // What such a task brings later is news again.
    db.connect()
        .unwrap()
        // safety: single test-fixture UPDATE statement
        .execute(
            "UPDATE orch_tasks SET finished_at = ?1 WHERE id = 't2'",
            [libsql::Value::Integer(now + 60_000)],
        )
        .await
        .unwrap();
    let map = query_map(&surface).await;
    assert_eq!(states(&map)[1].1, news);
}

/// The app's main reads are asked for all the time, also while agents write:
/// they answer although another connection holds the database's write lock.
/// (The inbox: `inbox_cache_tests`.)
#[tokio::test]
async fn profile_and_mission_reads_answer_while_somebody_writes() {
    let (dir, db, engine, _catalog, _hints, surface) = setup().await;
    let home = crate::orchestration::ProfileHome::new(dir.path().to_path_buf());
    let surface = surface.with_home(home);
    let id = ThreadId::new("root").unwrap();
    engine.ensure_thread(&id, &scope(), None).await.unwrap();
    // The very first read makes the default profile.
    query_map(&surface).await;

    let writer = db.connect().unwrap();
    // safety: takes the write lock of a test database; nothing is written
    writer.execute("BEGIN IMMEDIATE", ()).await.unwrap();
    for (view_id, input) in [
        (PROFILES_VIEW.id, json!({})),
        (PROFILE_VIEW.id, json!({ "profile_id": "default" })),
        (MISSION_MAP_VIEW_ID, json!({})),
        (MISSION_ATTENTION_VIEW_ID, json!({})),
        (MISSION_LEDGER_VIEW_ID, json!({})),
    ] {
        let request = ProductSurfaceQueryRequest {
            view_id: view_id.to_string(),
            input,
            cursor: None,
            limit: None,
        };
        // safety: test read via ProductSurface::query
        let page = surface.query(caller(), request).await;
        let page = page.unwrap_or_else(|e| panic!("{view_id} with the write lock held: {e:?}"));
        let answer = &page.items[0];
        assert!(answer.get("error").is_none(), "{view_id}: {answer}");
    }
    writer.execute("ROLLBACK", ()).await.unwrap();
}

/// Asked for no profile, history is everybody's, newest first, and searched
/// as one.
#[tokio::test]
async fn history_without_a_profile_is_every_profiles() {
    let (_dir, _db, engine, _catalog, _hints, surface) = setup().await;
    let store = engine.store();
    let owner = ProfileOwner::from(&scope());
    let now = now_ms();
    for (i, name) in ["zlo", "thesis"].into_iter().enumerate() {
        let pid = ProfileId::new(name).unwrap();
        let settings = ProfileSettings {
            display_name: name.into(),
            ..ProfileSettings::default()
        };
        store.create_profile(&owner, &pid, &settings).await.unwrap();
        let tid = ThreadId::new(format!("settled-{name}")).unwrap();
        engine.ensure_thread(&tid, &scope(), None).await.unwrap();
        store.set_thread_profile(&tid, &pid).await.unwrap();
        let named = SavedTitle {
            title: format!("The {name} work"),
            replies: None,
        };
        let set = store.inbox_set_title(&owner, &tid, &named, None, now);
        set.await.unwrap();
        // Opened, never written in, and put away: no work to look back on.
        let blank = ThreadId::new(format!("blank-{name}")).unwrap();
        engine.ensure_thread(&blank, &scope(), None).await.unwrap();
        store.set_thread_profile(&blank, &pid).await.unwrap();
        store
            .inbox_mark(&owner, &blank, InboxAction::Settle, None, now + 9_000)
            .await
            .unwrap();
        let at = now + 5_000 + i as i64;
        store
            .inbox_mark(&owner, &tid, InboxAction::Settle, None, at)
            .await
            .unwrap();
    }
    let ledger = async |profile_id: Option<&str>| -> Vec<(String, String)> {
        let request = MissionLedgerRequest {
            profile_id: profile_id.map(str::to_string),
            ..MissionLedgerRequest::default()
        };
        let page = surface
            // safety: test read via ProductSurface::query
            .query(
                caller(),
                ProductSurfaceQueryRequest {
                    view_id: MISSION_LEDGER_VIEW_ID.to_string(),
                    input: serde_json::to_value(request).unwrap(),
                    cursor: None,
                    limit: None,
                },
            )
            .await
            .unwrap();
        let page: MissionLedgerPage = serde_json::from_value(page.items[0].clone()).unwrap();
        assert_eq!(page.total_count, page.rows.len() as u64);
        page.rows
            .into_iter()
            .map(|r| (r.profile_id, r.thread_id))
            .collect()
    };
    let zlo = ("zlo".to_string(), "settled-zlo".to_string());
    let thesis = ("thesis".to_string(), "settled-thesis".to_string());
    assert_eq!(ledger(None).await, [thesis, zlo.clone()]);
    assert_eq!(ledger(Some("zlo")).await, [zlo]);

    // Nor does one stand in the garden, or count as put away.
    let blank = ThreadId::new("blank-open").unwrap();
    engine.ensure_thread(&blank, &scope(), None).await.unwrap();
    let map = query_map(&surface).await;
    assert!(
        map.profiles
            .iter()
            .all(|p| p.projects.is_empty() && p.parked_projects.is_empty())
    );
    assert_eq!(map.profiles.iter().map(|p| p.settled_count).sum::<u64>(), 2);
}

/// Transcripts to read, and nobody to ask for a summary.
#[derive(Default)]
struct Transcripts {
    /// What the last answers name.
    file: String,
}

#[async_trait]
impl ProductSurface for Transcripts {
    async fn invoke(
        &self,
        _caller: ProductSurfaceCaller,
        request: ProductSurfaceInvokeRequest,
    ) -> Result<ProductSurfaceInvokeResponse, ProductSurfaceError> {
        panic!("an old thread cost a call: {}", request.operation_id);
    }

    async fn query(
        &self,
        _caller: ProductSurfaceCaller,
        request: ProductSurfaceQueryRequest,
    ) -> Result<ProductSurfaceQueryPage, ProductSurfaceError> {
        let thread = request.input["thread_id"].as_str().unwrap_or_default();
        Ok(ProductSurfaceQueryPage {
            items: vec![json!({ "messages": [
                { "kind": "user", "content": "How did it go?" },
                { "kind": "assistant", "content": format!("The work of {thread} is done.{}", self.file) }
            ] })],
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

/// What ended before results were put in a line gets one after a start, from
/// its own last answer: the history then says what came of it.
#[tokio::test]
async fn old_work_gets_its_line_once_and_no_model_is_asked() {
    let (_dir, _db, engine, _catalog, hints, surface) = setup().await;
    let store = engine.store();
    let owner = ProfileOwner::from(&scope());
    let now = now_ms();
    for (id, status, error) in [
        ("old", TurnEndStatus::Completed, None),
        ("fell", TurnEndStatus::Failed, Some("The disk was full.")),
        ("unset", TurnEndStatus::Failed, Some("model_not_configured")),
        (
            "spent",
            TurnEndStatus::Failed,
            Some("usage_limit: the weekly limit is reached"),
        ),
        ("stopped", TurnEndStatus::Cancelled, None),
    ] {
        let id = ThreadId::new(id).unwrap();
        engine.ensure_thread(&id, &scope(), None).await.unwrap();
        let record = TurnLogRecord {
            id: TurnLogId::generate(),
            thread_id: id.clone(),
            run_id: Some(format!("run-{id}")),
            status,
            error: error.map(str::to_string),
            started_at: Some(now - 90_000),
            ended_at: now - 60_000,
            usage: None,
        };
        store.end_turn(&record, TurnState::Idle).await.unwrap();
        store
            .inbox_mark(&owner, &id, InboxAction::Settle, None, now_ms())
            .await
            .unwrap();
    }

    let transcripts: Arc<dyn ProductSurface> = Arc::new(Transcripts::default());
    let writer = super::outcomes::outcomes_on_completion(
        &engine,
        &transcripts,
        Arc::new(super::NoWorkspaceFolders),
        Some(hints),
    );
    assert_eq!(writer.fill_in().await, 4, "one that was stopped has none");
    assert_eq!(writer.fill_in().await, 0, "written once");

    let request = ProductSurfaceQueryRequest {
        view_id: MISSION_LEDGER_VIEW_ID.to_string(),
        input: json!({}),
        cursor: None,
        limit: None,
    };
    let page = surface.query(caller(), request).await.unwrap();
    let page: MissionLedgerPage = serde_json::from_value(page.items[0].clone()).unwrap();
    let said = |id: &str| {
        let row = page.rows.iter().find(|r| r.thread_id == id);
        row.and_then(|r| r.outcome.clone())
    };
    assert_eq!(said("old").as_deref(), Some("The work of old is done."));
    assert_eq!(said("fell").as_deref(), Some("The disk was full."));
    let unset = said("unset").unwrap_or_default();
    assert!(
        unset.starts_with("This thread has no model yet"),
        "a name for programs is not said: {unset}"
    );
    assert_eq!(
        said("spent").as_deref(),
        Some("The weekly limit is reached.")
    );
    let old = ThreadId::new("old").unwrap();
    let line = store.latest_outcome(&old).await.unwrap().unwrap();
    assert_eq!(line.created_at, now - 60_000, "it is as old as its turn");
}

/// "Stopped" said why only after ZLO had been started again: nobody was told
/// of a turn that did not finish.
#[tokio::test]
async fn why_a_turn_stopped_is_there_as_soon_as_it_stops() {
    let (_dir, _db, engine, _catalog, hints, _surface) = setup().await;
    let transcripts: Arc<dyn ProductSurface> = Arc::new(Transcripts::default());
    let _writer = super::outcomes::outcomes_on_completion(
        &engine,
        &transcripts,
        Arc::new(super::NoWorkspaceFolders),
        Some(hints),
    );
    let letter = ThreadId::new("letter").unwrap();
    engine.ensure_thread(&letter, &scope(), None).await.unwrap();
    let store = engine.store();
    let run = Some("r1");
    store
        .set_turn_running(&letter, run, now_ms())
        .await
        .unwrap();
    let failed = TurnOutcome::ended(TurnEndStatus::Failed, Some("The disk was full.".into()));
    engine
        .turn_finished(&letter, run.map(String::from), failed, now_ms())
        .await;
    let written = async {
        loop {
            if let Some(line) = store.latest_outcome(&letter).await.unwrap() {
                return line;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    };
    let line = tokio::time::timeout(std::time::Duration::from_secs(5), written)
        .await
        .expect("the reason is written at once");
    assert_eq!(
        (line.source, line.text.as_str()),
        (OutcomeSource::Error, "The disk was full.")
    );
}

/// `/workspace` is this folder, and `/project`.
struct Workspace(std::path::PathBuf);

#[async_trait::async_trait]
impl super::WorkspaceFolders for Workspace {
    fn host_folder(&self, _caller: &ProductSurfaceCaller) -> Option<std::path::PathBuf> {
        Some(self.0.clone())
    }

    async fn project_folder(&self, _thread: &ThreadId) -> Option<std::path::PathBuf> {
        self.0.canonicalize().ok()
    }
}

/// "The report is done" left the person to look for the report. A result now
/// says which documents it hands over, one from before that was kept too, and
/// the history finds the work by the name of its file.
#[tokio::test]
async fn what_a_result_made_is_on_the_map_and_in_the_history() {
    let (dir, _db, engine, _catalog, hints, surface) = setup().await;
    let store = engine.store();
    let owner = ProfileOwner::from(&scope());
    let now = now_ms();
    for id in ["fresh", "before", "bare"] {
        let id = ThreadId::new(id).unwrap();
        engine.ensure_thread(&id, &scope(), None).await.unwrap();
        let record = TurnLogRecord {
            id: TurnLogId::generate(),
            thread_id: id.clone(),
            run_id: Some(format!("run-{id}")),
            status: TurnEndStatus::Completed,
            error: None,
            started_at: Some(now - 90_000),
            ended_at: now - 60_000,
            usage: None,
        };
        store.end_turn(&record, TurnState::Idle).await.unwrap();
    }
    let line = |id: &str, made| ironclaw_orchestrator::outcomes::OutcomeRecord {
        thread_id: ThreadId::new(id).unwrap(),
        run_id: format!("run-{id}"),
        text: "It is done.".into(),
        source: OutcomeSource::TaskModel,
        created_at: now,
        made,
        changed: None,
        next: Vec::new(),
    };
    for record in [line("before", None), line("bare", Some(Vec::new()))] {
        assert!(store.record_outcome(&record).await.unwrap());
    }

    // What a turn changed in the code belongs to its own result.
    let change = CodeChange {
        files: 6,
        added: 120,
        removed: 40,
        mixed: false,
        undone: false,
    };
    for (id, run) in [("fresh", "run-fresh"), ("bare", "an older run")] {
        let (id, patch) = (ThreadId::new(id).unwrap(), Default::default());
        let kept = store.keep_change(&id, run, change, &patch, now).await;
        assert!(kept.unwrap());
    }

    let report = ironclaw_host_os::file::real_path(dir.path())
        .unwrap()
        .join("Yearly report.pdf");
    std::fs::write(&report, "%PDF").unwrap();
    let transcripts: Arc<dyn ProductSurface> = Arc::new(Transcripts {
        file: format!(" It is in `{}`.", report.display()),
    });
    let writer = super::outcomes::outcomes_on_completion(
        &engine,
        &transcripts,
        Arc::new(Workspace(dir.path().to_path_buf())),
        Some(hints),
    );
    assert_eq!(writer.fill_in().await, 1, "the one without a line");
    assert_eq!(writer.look_into_old().await, 1, "the one from before");
    assert_eq!(writer.look_into_old().await, 0, "looked into once");

    let map = query_map(&surface).await;
    let made = |id: &str| {
        let mut projects = map.profiles.iter().flat_map(|p| &p.projects);
        let project = projects.find(|p| p.project_id == id).unwrap();
        let made = super::made::handed_over(project).map_or(&[][..], |(_, made)| made);
        made.iter().map(|f| f.path.clone()).collect::<Vec<_>>()
    };
    let path = report.display().to_string();
    for id in ["fresh", "before"] {
        assert_eq!(made(id).as_slice(), std::slice::from_ref(&path));
    }
    assert_eq!(made("bare"), Vec::<String>::new());
    let changed = |id: &str| {
        let mut projects = map.profiles.iter().flat_map(|p| &p.projects);
        projects.find(|p| p.project_id == id).unwrap().changed
    };
    assert_eq!((changed("fresh"), changed("bare")), (Some(change), None));

    let folders = Workspace(dir.path().to_path_buf());
    // An agent on IronClaw's loop names it in its folder's own words.
    let as_named = std::path::Path::new("/project/Yearly report.pdf");
    let wanted = serde_json::from_value(json!({ "thread_id": "fresh", "path": as_named })).unwrap();
    let file = super::made::read(&engine, &folders, &scope(), &wanted).await;
    assert_eq!(file.unwrap().unwrap().bytes, b"%PDF");

    // An app on another computer reads it from here: this one, of a thread of
    // its own, and no other file.
    let asks = |thread: &str, path: &std::path::Path| json!({ "thread_id": thread, "path": path.to_str().unwrap() });
    let read = ProductSurfaceInvokeRequest {
        operation_id: ironclaw_host_api::ids::CapabilityId::new(
            crate::reborn_services::PROJECT_FS_READ_COMMAND_ID,
        )
        .unwrap(),
        input: asks("fresh", &report),
        activity_id: ironclaw_host_api::ids::ActivityId::new(),
    };
    let file = surface.invoke(caller(), read).await.unwrap().output;
    assert_eq!(file["bytes"], json!(b"%PDF"));
    assert_eq!(file["filename"], "Yearly report.pdf");
    let beside = report.with_file_name("Private.pdf");
    std::fs::write(&beside, "mine").unwrap();
    let stranger = ironclaw_orchestrator::model::ThreadScope {
        user_id: ironclaw_host_api::ids::UserId::new("u2").unwrap(),
        ..scope()
    };
    for (scope, thread, path) in [
        (scope(), "fresh", &beside),
        (scope(), "bare", &report),
        (stranger, "fresh", &report),
    ] {
        let wanted = serde_json::from_value(asks(thread, path)).unwrap();
        let file = super::made::read(&engine, &folders, &scope, &wanted)
            .await
            .unwrap();
        assert!(file.is_none(), "{thread} gave out {path:?}");
    }
    #[cfg(unix)]
    {
        // A link put in its place leads nowhere.
        std::fs::remove_file(&report).unwrap();
        std::os::unix::fs::symlink(&beside, &report).unwrap();
        let wanted = serde_json::from_value(asks("fresh", &report)).unwrap();
        assert!(
            super::made::read(&engine, &folders, &scope(), &wanted)
                .await
                .is_err()
        );
    }

    let id = ThreadId::new("fresh").unwrap();
    store
        .inbox_mark(&owner, &id, InboxAction::Settle, None, now)
        .await
        .unwrap();
    let request = ProductSurfaceQueryRequest {
        view_id: MISSION_LEDGER_VIEW_ID.to_string(),
        input: json!({"query": "YEARLY"}),
        cursor: None,
        limit: None,
    };
    let page = surface.query(caller(), request).await.unwrap();
    let page: MissionLedgerPage = serde_json::from_value(page.items[0].clone()).unwrap();
    assert_eq!(page.rows.len(), 1, "found by the name of its file");
    assert_eq!(page.rows[0].made[0].name, "Yearly report.pdf");
    assert_eq!(page.rows[0].changed, Some(change));
}
