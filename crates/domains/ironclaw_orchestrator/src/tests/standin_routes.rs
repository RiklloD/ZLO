//! Threads whose own route cannot run on this computer (`standin_route`).

use super::*;
use crate::profiles::{ProfileOwner, parse_profile_slug};
use ironclaw_product_contracts::nova_model::NovaModelChoice;
use ironclaw_product_contracts::profiles::ProfileSettings;

/// IronClaw's loop on a provider nobody signed in to here.
fn signed_out_loop() -> FakeRuntime {
    FakeRuntime {
        name: Some("fake"),
        signed_out: true,
        closes: true,
        ..FakeRuntime::default()
    }
}

fn cli(name: &'static str, closes: bool) -> Arc<FakeRuntime> {
    Arc::new(FakeRuntime {
        name: Some(name),
        closes,
        ..FakeRuntime::default()
    })
}

async fn default_profile_on(h: &Harness, provider: &str) {
    let owner = ProfileOwner::from(&scope());
    let store = h.engine.store();
    store.ensure_default_profile(&owner).await.unwrap();
    let id = parse_profile_slug("default").unwrap();
    let mut settings = store
        .profile(&owner, &id, false)
        .await
        .unwrap()
        .unwrap()
        .settings;
    settings.default_provider = Some(provider.into());
    settings.default_model = Some("m2".into());
    store.update_profile(&owner, &id, &settings).await.unwrap();
}

/// (runtime, provider, model) of `thread` now.
async fn route_of(h: &Harness, thread: &ThreadId) -> (String, Option<String>, Option<String>) {
    let t = h.engine.store().thread(thread).await.unwrap().unwrap();
    (t.runtime_id.as_str().to_string(), t.provider, t.model)
}

/// A project started from the home screen names no model: in a profile that
/// names none either, on a computer whose own default is signed out, it runs
/// on what the person's default profile runs on instead of failing.
#[tokio::test]
async fn a_new_thread_with_no_usable_default_runs_where_the_default_profile_does() {
    let h = harness_with(signed_out_loop()).await;
    let cli = cli("cli", false);
    h.engine.register_runtime(cli.clone());
    default_profile_on(&h, "cli").await;
    let store = h.engine.store();
    let bare = parse_profile_slug("bare").unwrap();
    store
        .create_profile(
            &ProfileOwner::from(&scope()),
            &bare,
            &ProfileSettings {
                display_name: "Bare".into(),
                ..ProfileSettings::default()
            },
        )
        .await
        .unwrap();
    let t = tid("t");
    h.engine.ensure_thread(&t, &scope(), None).await.unwrap();
    store.set_thread_profile(&t, &bare).await.unwrap();
    assert!(h.engine.bind_thread_profile_route(&t).await.unwrap());
    assert_eq!(
        route_of(&h, &t).await,
        ("cli".into(), Some("cli".into()), Some("m2".into()))
    );
}

/// Nova's thread ran (and failed) on the signed-out default. The next
/// message moves it to a program that can hold its agent to ZLO's own
/// tools, even though the default profile runs on one that cannot; and it
/// stays there from then on.
#[tokio::test]
async fn novas_thread_leaves_a_route_that_stopped_working() {
    let h = harness_with(signed_out_loop()).await;
    let (open, closed) = (cli("open", false), cli("shut", true));
    h.engine.register_runtime(open.clone());
    h.engine.register_runtime(closed.clone());
    default_profile_on(&h, "open").await;
    let store = h.engine.store();
    let nova = store
        .ensure_nova_profile(&ProfileOwner::from(&scope()))
        .await
        .unwrap();
    let t = tid("nova-thread");
    h.engine.ensure_thread(&t, &scope(), None).await.unwrap();
    store
        .set_thread_profile(&t, &nova.profile_id)
        .await
        .unwrap();
    let thread = store.thread(&t).await.unwrap().unwrap();
    h.engine.user_turn(&thread, "what waits?").await.unwrap();
    finish(&h.engine, &t, TurnOutcome::completed(None)).await;

    assert!(h.engine.bind_thread_profile_route(&t).await.unwrap());
    let moved = route_of(&h, &t).await;
    assert_eq!(
        moved,
        ("shut".into(), Some("shut".into()), Some("m1".into()))
    );
    assert!(!h.engine.bind_thread_profile_route(&t).await.unwrap());
    assert_eq!(route_of(&h, &t).await, moved);

    // Removed in Settings, it is no longer one to run on; the next that can
    // hold Nova's agent takes over, and the open one still never does.
    let other = cli("tight", true);
    h.engine.register_runtime(other);
    let removed = json!({"hiddenProviders": ["shut"]});
    h.engine.set_model_picker(removed).await.unwrap();
    assert!(h.engine.bind_thread_profile_route(&t).await.unwrap());
    assert_eq!(route_of(&h, &t).await.0, "tight");
    let thread = store.thread(&t).await.unwrap().unwrap();
    let target = serde_json::from_value(json!({"provider": "open"})).unwrap();
    let refused = h.engine.set_route(&thread, &target).await.unwrap_err();
    assert_eq!(refused.code(), "tools_not_closed");
}

/// The instructions ZLO ships reach a Nova made by an earlier version.
#[tokio::test]
async fn an_update_rewrites_novas_profile() {
    let h = harness_with(signed_out_loop()).await;
    let owner = ProfileOwner::from(&scope());
    let store = h.engine.store();
    let shipped = store.ensure_nova_profile(&owner).await.unwrap();
    let hers = NovaModelChoice {
        provider: "fake".into(),
        model: Some("m2".into()),
    };
    store.set_nova_model(&owner, &hers).await.unwrap();
    let mut old = shipped.settings.clone();
    old.soul = "You are an older Nova.".into();
    let id = &shipped.profile_id;
    store.update_profile(&owner, id, &old).await.unwrap();
    // Nothing asks for the profile again: the thread is already there.
    let restarted = open_engine(&h.db).await;
    let now = restarted
        .store()
        .profile(&owner, id, false)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(now.settings, shipped.settings);
    // The model is the person's, and outlives it.
    assert_eq!(
        restarted.store().nova_model(&owner).await.unwrap(),
        Some(hers)
    );
}

/// However it got there, a program that cannot switch its own tools off
/// never runs Nova.
#[tokio::test]
async fn a_program_that_keeps_its_own_tools_is_refused_novas_thread() {
    let h = harness_with(signed_out_loop()).await;
    let open = cli("open", false);
    h.engine.register_runtime(open.clone());
    let store = h.engine.store();
    let nova = store
        .ensure_nova_profile(&ProfileOwner::from(&scope()))
        .await
        .unwrap();
    let t = tid("nova-thread");
    h.engine.ensure_thread(&t, &scope(), None).await.unwrap();
    store
        .set_thread_profile(&t, &nova.profile_id)
        .await
        .unwrap();
    let runtime = RuntimeId::new("open").unwrap();
    store
        .set_thread_runtime(&t, &runtime, Some("open"), Some("m1"), Some("s"))
        .await
        .unwrap();
    let thread = store.thread(&t).await.unwrap().unwrap();
    let refused = h.engine.user_turn(&thread, "hello").await.unwrap_err();
    assert_eq!(refused.code(), "tools_not_closed");
    assert!(open.starts_on(&t).is_empty());
}

#[tokio::test]
async fn garden_places_only_scoped_work_and_queues_without_duplicating_cloud_turns() {
    use crate::profile_runtime::UserTurn;
    use ironclaw_product_contracts::mission::MissionWork;

    let h = harness().await;
    let e = &h.engine;
    let store = e.store();
    let owner = ProfileOwner::from(&scope());
    let pid = parse_profile_slug("builder").unwrap();
    let local = cli("local", false);
    let policy = serde_json::from_value(json!({
        "tenant_id":"t1", "user_id":"u1", "local_slots":1, "cloud_slots":2,
        "profiles":[{"profile_id":"builder","cloud_slots":1,"root":h.root(),"code_model":"m1","review_model":"m2"}]
    })).unwrap();
    let cloud = Arc::new(FakeRuntime {
        name: Some("hosted"),
        garden: Some(policy),
        ..Default::default()
    });
    e.register_runtime(local.clone());
    e.register_runtime(cloud.clone());
    let mut settings = ProfileSettings {
        approval_mode: Some(ironclaw_product_contracts::profiles::ApprovalMode::FullAccess),
        display_name: "Builder".into(),
        default_provider: Some("local".into()),
        working_folder: Some(h._dir.path().to_str().unwrap().into()),
        ..Default::default()
    };
    store.create_profile(&owner, &pid, &settings).await.unwrap();
    let busy = tid("busy");
    e.ensure_thread(&busy, &scope(), None).await.unwrap();
    store
        .set_turn_running(&busy, Some("busy"), now_ms())
        .await
        .unwrap();
    for name in ["personal", "first", "second", "private"] {
        let t = tid(name);
        e.ensure_thread(&t, &scope(), None).await.unwrap();
        store.set_thread_profile(&t, &pid).await.unwrap();
        e.bind_thread_profile_route(&t).await.unwrap();
    }
    let personal = tid("personal");
    e.place_project(&personal, &scope(), MissionWork::Local)
        .await
        .unwrap();
    assert_eq!(route_of(&h, &personal).await.0, "local");
    let first = tid("first");
    let second = tid("second");
    for (t, work, m) in [
        (&first, MissionWork::Review, "m2"),
        (&second, MissionWork::Code, "m1"),
    ] {
        e.place_project(t, &scope(), work).await.unwrap();
        let thread = store.thread(t).await.unwrap().unwrap();
        assert_eq!(thread.runtime_id, cloud.id());
        assert_eq!(thread.model.as_deref(), Some(m));
        let turn = e
            .user_turn_once(&thread, "brief", Some("same"))
            .await
            .unwrap();
        assert_eq!(matches!(turn, UserTurn::Queued { .. }), t == &second);
        e.place_project(t, &scope(), MissionWork::Local)
            .await
            .unwrap();
        assert_eq!(
            e.user_turn_once(&thread, "brief", Some("same"))
                .await
                .unwrap(),
            turn
        );
    }
    assert_eq!(
        *cloud.started.lock().unwrap(),
        vec![(first, "brief".into())]
    );
    assert!(local.started.lock().unwrap().is_empty());
    // A profile's own delegated review uses the same policy. No inherited
    // history, parent title or synthetic delegation scaffolding goes up.
    store
        .set_turn_ended(&tid("first"), None, TurnState::Idle, None, now_ms())
        .await
        .unwrap();
    e.set_model_picker(json!({"hiddenModels":[{"provider":"local","model":"m1"}]}))
        .await
        .unwrap();
    assert!(e.drain_thread(&second).await.is_err());
    assert!(cloud.starts_on(&second).is_empty());
    e.set_model_picker(json!({})).await.unwrap();
    // The next message arrives before the next worker tick. It must not
    // start a fresh cloud session ahead of the original queued brief.
    let pending = store.thread(&second).await.unwrap().unwrap();
    let follow_up = e.user_turn(&pending, "also run tests").await.unwrap();
    assert!(matches!(follow_up, UserTurn::Queued { .. }));
    assert!(!e.drain_thread(&second).await.unwrap());
    assert_eq!(cloud.starts_on(&second), vec!["brief"]);
    store
        .set_turn_ended(&second, None, TurnState::Idle, None, now_ms())
        .await
        .unwrap();
    let req = json!({"task":"Review the pushed branch","role":"review","remote_checkout":true});
    let caps = e
        .call_tool("t3_capabilities", &ctx("personal"), &json!({}))
        .await;
    assert_eq!(caps["remoteCheckout"]["review"], "m2", "{caps}");
    let mut mixed = req.clone();
    mixed["environment"] = json!("auto");
    let denied = e.call_tool("t3_delegate", &ctx("personal"), &mixed).await;
    assert_eq!(denied["error"], "invalid_request", "{denied}");
    let mut unsafe_req = req.clone();
    unsafe_req["context"] = json!("inherit");
    assert!(
        e.delegate(
            &ctx("personal"),
            serde_json::from_value(unsafe_req).unwrap()
        )
        .await
        .is_err()
    );
    let result = e
        .delegate(&ctx("personal"), serde_json::from_value(req).unwrap())
        .await
        .unwrap();
    assert_eq!(result["runtime"], "hosted", "{result}");
    assert_eq!(
        cloud.started.lock().unwrap().last().unwrap().1,
        "Review the pushed branch"
    );
    let record = store.profile(&owner, &pid, false).await.unwrap().unwrap();
    let reach = e.profile_reach(&record, &scope()).await.unwrap();
    assert_eq!(reach.garden.unwrap().review.as_deref(), Some("m2"));
    // The hosted CLI can identify a quota failure without a reset time.
    // A bounded pause also covers the local half, with no automatic retry.
    for (age, paused) in [(0, true), (16 * 60_000, false)] {
        store
            .set_turn_ended(
                &second,
                None,
                TurnState::Error,
                Some("usage_limit: exhausted"),
                now_ms() - age,
            )
            .await
            .unwrap();
        let c = e
            .garden_capacity(&scope(), &Default::default())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(c.lanes[0].quota_wait, paused);
    }
    e.arm_usage_limit(&personal, now_ms() + 60_000, None)
        .await
        .unwrap();
    let reading = e
        .garden_capacity(&scope(), &Default::default())
        .await
        .unwrap()
        .unwrap();
    assert!(reading.lanes[0].quota_wait);
    assert!(
        e.place_project(&tid("private"), &scope(), MissionWork::Review)
            .await
            .is_err()
    );
    settings.private_to_nova = true;
    store.update_profile(&owner, &pid, &settings).await.unwrap();
    let private = tid("private");
    e.place_project(&private, &scope(), MissionWork::Review)
        .await
        .unwrap();
    assert_eq!(route_of(&h, &private).await.0, "local");
    let req = json!({"task":"Run tests","role":"test","remote_checkout":true});
    let blocked = e
        .delegate(&ctx("private"), serde_json::from_value(req).unwrap())
        .await
        .unwrap_err();
    assert_eq!(blocked.code(), "garden_placement");
    assert!(local.started.lock().unwrap().is_empty());
}

#[tokio::test]
async fn garden_pressure_is_live_scoped_and_independent_of_quota() {
    use ironclaw_product_contracts::peer::EnvironmentResources;

    let h = harness().await;
    let e = &h.engine;
    let settings = json!({
        "tenant_id":"t1","user_id":"u1","local_slots":2,"cloud_slots":2,
        "profiles":[{"profile_id":"builder","root":h.root()}]
    });
    let mut broken = settings.clone();
    broken["cloud_slots"] = json!(0);
    assert!(serde_json::from_value::<crate::placement::GardenPolicy>(broken).is_err());
    e.register_runtime(Arc::new(FakeRuntime {
        name: Some("cloud"),
        garden: Some(serde_json::from_value(settings).unwrap()),
        ..Default::default()
    }));
    let other = ThreadScope {
        user_id: UserId::new("other").unwrap(),
        ..scope()
    };
    assert!(
        e.garden_capacity(&other, &Default::default())
            .await
            .unwrap()
            .is_none()
    );
    let base = EnvironmentResources::default();
    for reading in [
        EnvironmentResources {
            cpu_count: 4,
            load_1m: 4.0,
            ..base.clone()
        },
        EnvironmentResources {
            cpu_usage: Some(0.97),
            ..base.clone()
        },
        EnvironmentResources {
            cpu_temperature_c: Some(98.0),
            ..base.clone()
        },
        EnvironmentResources {
            disk_total_bytes: 10_000_000_000,
            disk_available_bytes: 1000,
            ..base.clone()
        },
        EnvironmentResources {
            memory_total_bytes: 100,
            memory_available_bytes: 3,
            ..base.clone()
        },
    ] {
        let report = e
            .garden_capacity(&scope(), &reading)
            .await
            .unwrap()
            .unwrap();
        assert!(report.pressure && report.lanes[0].pressure && !report.lanes[0].quota_wait);
    }
    let idle = e.garden_capacity(&scope(), &base).await.unwrap().unwrap();
    assert!(!idle.pressure && !idle.lanes[0].pressure && !idle.lanes[0].quota_wait);
    assert!(
        !e.catalog(&scope())
            .await
            .iter()
            .any(|(id, _)| id.as_str() == "cloud")
    );
}
