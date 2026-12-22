//! Catching up: what reading a project clears, and history across profiles.

use ironclaw_host_api::ids::ThreadId;
use ironclaw_orchestrator::inbox::SavedTitle;
use ironclaw_orchestrator::model::{ProfileId, now_ms};
use ironclaw_orchestrator::profiles::ProfileOwner;
use ironclaw_product_contracts::inbox::InboxAction;
use ironclaw_product_contracts::mission::*;
use ironclaw_product_contracts::profiles::ProfileSettings;
use ironclaw_product_contracts::surface::{ProductSurface, ProductSurfaceQueryRequest};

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
