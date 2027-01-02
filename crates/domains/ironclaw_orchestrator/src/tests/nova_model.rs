//! Nova's own model (`nova_model`): apart from every profile's and from the
//! provider ZLO's loop is on, both ways; and what a Nova from before keeps.

use super::*;
use crate::profiles::{ProfileOwner, parse_profile_slug};
use ironclaw_product_contracts::nova_model::NovaModelChoice;
use ironclaw_product_contracts::profiles::ProfileSettings;

fn choice(provider: &str, model: &str) -> NovaModelChoice {
    NovaModelChoice {
        provider: provider.into(),
        model: Some(model.into()),
    }
}

/// ZLO's loop on `vendor`, and a program beside it; both can hold Nova.
async fn two(vendor: &'static str) -> (Harness, Arc<FakeRuntime>) {
    let h = harness_with(FakeRuntime {
        name: Some("fake"),
        closes: true,
        ..FakeRuntime::default()
    })
    .await;
    *h.rt.brand.lock().unwrap() = Some(vendor);
    let shut = Arc::new(FakeRuntime {
        name: Some("shut"),
        closes: true,
        ..FakeRuntime::default()
    });
    h.engine.register_runtime(shut.clone());
    (h, shut)
}

async fn nova_thread(h: &Harness) -> ThreadId {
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
    t
}

async fn everyday_on(h: &Harness, provider: &str, model: &str) {
    let id = parse_profile_slug("default").unwrap();
    let settings = ProfileSettings {
        display_name: "Default".into(),
        default_provider: Some(provider.into()),
        default_model: Some(model.into()),
        ..ProfileSettings::default()
    };
    let store = h.engine.store();
    let owner = ProfileOwner::from(&scope());
    store.ensure_default_profile(&owner).await.unwrap();
    store.update_profile(&owner, &id, &settings).await.unwrap();
}

async fn says(h: &Harness, thread: &ThreadId) {
    h.engine.bind_thread_profile_route(thread).await.unwrap();
    let record = h.engine.store().thread(thread).await.unwrap().unwrap();
    h.engine.user_turn(&record, "hello").await.unwrap();
    finish(&h.engine, thread, TurnOutcome::completed(None)).await;
}

async fn on(h: &Harness, thread: &ThreadId) -> (String, Option<String>) {
    let t = h.engine.store().thread(thread).await.unwrap().unwrap();
    (t.runtime_id.as_str().to_string(), t.model)
}

#[tokio::test]
async fn hers_and_the_everyday_model_change_apart() {
    let (h, _shut) = two("acme").await;
    let hers = nova_thread(&h).await;
    everyday_on(&h, "fake", "m1").await;
    let view = h
        .engine
        .choose_nova_model(&scope(), &choice("shut", "m2"))
        .await
        .unwrap();
    assert_eq!(view.chosen, Some(choice("shut", "m2")));
    let offered: Vec<&str> = view.options.iter().map(|o| o.provider.as_str()).collect();
    assert_eq!(offered, ["acme", "shut"]);
    says(&h, &hers).await;
    assert_eq!(on(&h, &hers).await, ("shut".into(), Some("m2".into())));

    // The everyday profile changes: she stays.
    everyday_on(&h, "fake", "m2").await;
    says(&h, &hers).await;
    assert_eq!(on(&h, &hers).await, ("shut".into(), Some("m2".into())));

    // She changes, in the middle of her conversation: the profile stays, and
    // a new thread of it runs where it did.
    h.engine
        .choose_nova_model(&scope(), &choice("acme", "m1"))
        .await
        .unwrap();
    says(&h, &hers).await;
    assert_eq!(on(&h, &hers).await, ("fake".into(), Some("m1".into())));
    let plain = tid("plain");
    h.engine
        .ensure_thread(&plain, &scope(), None)
        .await
        .unwrap();
    h.engine.bind_thread_profile_route(&plain).await.unwrap();
    assert_eq!(on(&h, &plain).await, ("fake".into(), Some("m2".into())));

    for (bad, code) in [
        (choice("nobody", "m1"), "unknown_provider"),
        (choice("shut", "m9"), "unknown_model"),
    ] {
        let refused = h.engine.choose_nova_model(&scope(), &bad).await;
        assert_eq!(refused.unwrap_err().code(), code);
    }
}

/// A Nova from before ran on whatever ZLO's loop was on, without a word of
/// it on her thread. An update keeps exactly that, also once the loop is set
/// to another vendor and her old one is out of reach for a while.
#[tokio::test]
async fn a_nova_from_before_keeps_what_she_runs_on() {
    let (h, _shut) = two("acme").await;
    let hers = nova_thread(&h).await;
    let store = h.engine.store();
    let owner = ProfileOwner::from(&scope());
    let record = store.thread(&hers).await.unwrap().unwrap();
    h.engine.user_turn(&record, "before").await.unwrap();
    finish(&h.engine, &hers, TurnOutcome::completed(None)).await;
    assert_eq!(store.nova_model(&owner).await.unwrap(), None);

    assert!(h.engine.keep_novas_models().await.unwrap());
    assert_eq!(
        store.nova_model(&owner).await.unwrap(),
        Some(choice("acme", "m1"))
    );
    says(&h, &hers).await;
    assert!(store.segments(&hers).await.unwrap().is_empty());

    *h.rt.brand.lock().unwrap() = Some("other");
    says(&h, &hers).await;
    let view = h.engine.nova_model_view(&scope()).await.unwrap();
    assert!(view.standing_in);
    assert_eq!(view.chosen, Some(choice("acme", "m1")));
    assert!(view.left_out.iter().any(|name| name == "Cursor"));

    *h.rt.brand.lock().unwrap() = Some("acme");
    says(&h, &hers).await;
    assert_eq!(on(&h, &hers).await, ("fake".into(), Some("m1".into())));
    assert!(
        !h.engine
            .nova_model_view(&scope())
            .await
            .unwrap()
            .standing_in
    );
}

/// Nobody chose: what her first message ran on is hers from then on. One
/// who was given a program before the update keeps that one.
#[tokio::test]
async fn her_first_message_settles_it() {
    let (h, _shut) = two("acme").await;
    everyday_on(&h, "shut", "m2").await;
    let hers = nova_thread(&h).await;
    says(&h, &hers).await;
    let owner = ProfileOwner::from(&scope());
    let store = h.engine.store();
    assert_eq!(
        store.nova_model(&owner).await.unwrap(),
        Some(choice("acme", "m1"))
    );
    // Picked on her chat (`/route`), it is the same setting.
    let record = store.thread(&hers).await.unwrap().unwrap();
    let target = serde_json::from_value(json!({"provider": "shut", "model": "m1"})).unwrap();
    h.engine.set_route(&record, &target).await.unwrap();
    assert_eq!(
        store.nova_model(&owner).await.unwrap(),
        Some(choice("shut", "m1"))
    );
    says(&h, &hers).await;
    assert_eq!(on(&h, &hers).await, ("shut".into(), Some("m1".into())));
}
