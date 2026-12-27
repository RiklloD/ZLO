//! Threads whose own route cannot run on this computer (`standin_route`).

use super::*;
use crate::profiles::{ProfileOwner, parse_profile_slug};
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
