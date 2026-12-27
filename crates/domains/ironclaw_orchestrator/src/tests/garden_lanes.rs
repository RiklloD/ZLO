//! Several hosted runtimes for one person: each takes the work of its own
//! provider only, and has its own room and quota (`placement`).

use super::*;
use crate::placement::{CloudModel, GardenCapacity};
use crate::profile_runtime::UserTurn;
use crate::profiles::{ProfileOwner, parse_profile_slug};
use ironclaw_product_contracts::mission::MissionWork;
use ironclaw_product_contracts::profiles::{ApprovalMode, ProfileSettings};

const PLANETS: [&str; 4] = ["cody", "clara", "clio", "andy"];

/// A local CLI and the cloud paired with it, mapped to `planets`.
fn pair(
    h: &Harness,
    local: &'static str,
    cloud: &'static str,
    garden_model: CloudModel,
    planets: &[&str],
) -> Arc<FakeRuntime> {
    let profiles: Vec<_> = planets
        .iter()
        .map(|id| {
            json!({"profile_id": id, "root": h._dir.path(), "code_model": "m1",
                   "cloud_slots": if *id == "clara" { 1 } else { 9 }})
        })
        .collect();
    let policy = json!({"tenant_id": "t1", "user_id": "u1", "local_slots": 2, "cloud_slots": 3,
                        "profiles": profiles});
    let hosted = Arc::new(FakeRuntime {
        name: Some(cloud),
        garden: Some(serde_json::from_value(policy).unwrap()),
        pair: Some(local),
        garden_model,
        ..FakeRuntime::default()
    });
    h.engine.register_runtime(hosted.clone());
    h.engine.register_runtime(Arc::new(FakeRuntime {
        name: Some(local),
        ..FakeRuntime::default()
    }));
    hosted
}

async fn planet(h: &Harness, id: &str, provider: &str) {
    let settings = ProfileSettings {
        display_name: id.into(),
        default_provider: Some(provider.into()),
        default_model: Some("m2".into()),
        approval_mode: Some(ApprovalMode::FullAccess),
        working_folder: Some(h._dir.path().to_str().unwrap().into()),
        ..ProfileSettings::default()
    };
    let owner = ProfileOwner::from(&scope());
    let id = parse_profile_slug(id).unwrap();
    let store = h.engine.store();
    store.create_profile(&owner, &id, &settings).await.unwrap();
}

/// A new thread of `profile`, on its own provider.
async fn project(h: &Harness, id: &str, profile: &str) -> ThreadId {
    let t = tid(id);
    h.engine.ensure_thread(&t, &scope(), None).await.unwrap();
    let store = h.engine.store();
    store
        .set_thread_profile(&t, &parse_profile_slug(profile).unwrap())
        .await
        .unwrap();
    h.engine.bind_thread_profile_route(&t).await.unwrap();
    t
}

/// A turn that runs on `runtime` already.
async fn runs_on(h: &Harness, id: &str, runtime: &str) {
    let t = tid(id);
    h.engine.ensure_thread(&t, &scope(), None).await.unwrap();
    let store = h.engine.store();
    store
        .set_thread_runtime(&t, &RuntimeId::new(runtime).unwrap(), None, None, None)
        .await
        .unwrap();
    store
        .set_turn_running(&t, Some(id), now_ms())
        .await
        .unwrap();
}

async fn capacity(h: &Harness) -> GardenCapacity {
    h.engine
        .garden_capacity(&scope(), &Default::default())
        .await
        .unwrap()
        .unwrap()
}

/// Place new code work of `profile` and send it: the runtime, the model and
/// whether it waits.
async fn send(h: &Harness, id: &str, profile: &str) -> (String, Option<String>, bool) {
    let t = project(h, id, profile).await;
    let placed = h
        .engine
        .place_project(&t, &scope(), MissionWork::Code)
        .await
        .unwrap()
        .unwrap();
    assert!(placed.cloud, "{placed:?}");
    let thread = h.engine.store().thread(&t).await.unwrap().unwrap();
    assert_eq!(thread.runtime_id.as_str(), placed.runtime);
    assert_eq!(thread.model, placed.model);
    let turn = h.engine.user_turn(&thread, "brief").await.unwrap();
    let waits = matches!(turn, UserTurn::Queued { .. });
    (placed.runtime, placed.model, waits)
}

fn gemini() -> CloudModel {
    CloudModel::Provider {
        configured: Some("set-there".into()),
    }
}

#[tokio::test]
async fn each_provider_has_its_own_cloud_room_and_quota() {
    let h = harness().await;
    let codex = pair(&h, "codex", "codex-cloud", CloudModel::PerTask, &PLANETS);
    let own = CloudModel::Provider { configured: None };
    let claude = pair(&h, "claude-cli", "claude-cloud", own.clone(), &PLANETS);
    let agy = pair(&h, "antigravity", "antigravity-cloud", gemini(), &PLANETS);
    for (id, provider) in [
        ("cody", "codex"),
        ("clara", "claude-cli"),
        ("clio", "claude-cli"),
        ("andy", "antigravity"),
    ] {
        planet(&h, id, provider).await;
    }

    // What runs in any cloud is no load here, whichever cloud it is.
    for cloud in ["codex-cloud", "claude-cloud", "antigravity-cloud"] {
        runs_on(&h, &format!("up-{cloud}"), cloud).await;
    }
    runs_on(&h, "here-1", "codex").await;
    let seen = capacity(&h).await;
    assert_eq!(seen.local_active, 1);
    assert_eq!(h.engine.local_resources().await.active_turns, 1);
    let lanes: Vec<_> = seen
        .lanes
        .iter()
        .map(|l| {
            (
                l.runtime.as_str(),
                l.local_provider.as_str(),
                l.cloud_active,
            )
        })
        .collect();
    assert_eq!(
        lanes,
        [
            ("antigravity-cloud", "antigravity", 1),
            ("claude-cloud", "claude-cli", 1),
            ("codex-cloud", "codex", 1),
        ]
    );
    assert!(seen.lanes.iter().all(|l| !l.pressure && !l.quota_wait));

    // One count for all: a turn of any provider here fills the computer.
    runs_on(&h, "here-2", "antigravity").await;
    assert!(capacity(&h).await.lanes.iter().all(|l| l.pressure));

    // Every cloud is mapped to every profile; the profile's own provider
    // decides. Only a cloud that takes a model is said to run the task's.
    let is = |runtime: &str, model: Option<&str>, waits| {
        (runtime.to_string(), model.map(String::from), waits)
    };
    assert_eq!(
        send(&h, "c-1", "cody").await,
        is("codex-cloud", Some("m1"), false)
    );
    assert_eq!(
        send(&h, "a-1", "andy").await,
        is("antigravity-cloud", Some("set-there"), false)
    );
    assert_eq!(
        send(&h, "l-1", "clara").await,
        is("claude-cloud", None, false)
    );
    // Clara's one slot is in use; the cloud has room for another planet's.
    assert_eq!(
        send(&h, "l-2", "clara").await,
        is("claude-cloud", None, true)
    );
    assert_eq!(
        send(&h, "l-3", "clio").await,
        is("claude-cloud", None, false)
    );
    // Now the cloud itself is full. The others have room and get nothing.
    assert_eq!(
        send(&h, "l-4", "clio").await,
        is("claude-cloud", None, true)
    );
    assert_eq!(claude.started.lock().unwrap().len(), 2);
    assert_eq!(codex.started.lock().unwrap().len(), 1);
    assert_eq!(agy.started.lock().unwrap().len(), 1);

    // An agent offering work of its own gets the same cloud, told the same.
    let lead = project(&h, "lead", "andy").await;
    let ask = json!({"task": "Run the tests", "role": "test", "remote_checkout": true});
    let child = h
        .engine
        .delegate(&ctx("lead"), serde_json::from_value(ask).unwrap())
        .await
        .unwrap();
    assert_eq!(child["runtime"], "antigravity-cloud", "{child}");
    let child = h
        .engine
        .store()
        .tasks_for_parent(&lead, false)
        .await
        .unwrap();
    assert_eq!(child[0].model.as_deref(), Some("set-there"));
    let store = h.engine.store();
    let owner = ProfileOwner::from(&scope());
    let clara = parse_profile_slug("clara").unwrap();
    let clara = store.profile(&owner, &clara, false).await.unwrap().unwrap();
    let reach = h.engine.profile_reach(&clara, &scope()).await.unwrap();
    let offer = reach.garden.unwrap();
    assert_eq!(
        (offer.runtime.as_str(), offer.cloud_model),
        ("claude-cloud", own)
    );

    // Claude's limit, met here, stops Claude in both places and no one else.
    let spare = project(&h, "spare", "clio").await;
    h.engine
        .arm_usage_limit(&spare, now_ms() + 60_000, None)
        .await
        .unwrap();
    for lane in capacity(&h).await.lanes {
        assert_eq!(lane.quota_wait, lane.runtime == "claude-cloud", "{lane:?}");
    }
    let limited = project(&h, "l-5", "clio").await;
    let refused = h
        .engine
        .place_project(&limited, &scope(), MissionWork::Code)
        .await;
    assert_eq!(refused.unwrap_err().code(), "garden_placement");
    let still = h.engine.store().thread(&limited).await.unwrap().unwrap();
    assert_eq!(still.runtime_id.as_str(), "claude-cli");
    assert_eq!(
        send(&h, "c-2", "cody").await,
        is("codex-cloud", Some("m1"), false)
    );
}

/// No cloud of the profile's own provider, or two that claim to be: the work
/// goes to none, although others are mapped to the profile and have room.
#[tokio::test]
async fn work_never_borrows_another_providers_cloud() {
    let h = harness().await;
    let codex = pair(&h, "codex", "codex-cloud", CloudModel::PerTask, &PLANETS);
    let claude = pair(&h, "claude-cli", "claude-cloud", gemini(), &["clio"]);
    planet(&h, "clara", "claude-cli").await;
    planet(&h, "clio", "claude-cli").await;
    runs_on(&h, "here-1", "codex").await;
    runs_on(&h, "here-2", "codex").await;

    let refused = |id: &'static str, profile: &'static str| {
        let h = &h;
        async move {
            let t = project(h, id, profile).await;
            let e = &h.engine;
            let answer = e.place_project(&t, &scope(), MissionWork::Code).await;
            assert_eq!(answer.unwrap_err().code(), "garden_placement");
            let kept = e.store().thread(&t).await.unwrap().unwrap();
            assert_eq!(kept.runtime_id.as_str(), "claude-cli");
        }
    };
    // Claude's cloud is not mapped to Clara; Codex's is, and is not hers.
    refused("unmapped", "clara").await;
    assert_eq!(send(&h, "own", "clio").await.0, "claude-cloud");

    let second = pair(&h, "claude-cli", "claude-other", gemini(), &["clio"]);
    refused("twice", "clio").await;
    for cloud in [&codex, &second] {
        assert!(cloud.started.lock().unwrap().is_empty());
        assert_eq!(*cloud.created.lock().unwrap(), 0);
    }
    assert_eq!(claude.started.lock().unwrap().len(), 1);
}
