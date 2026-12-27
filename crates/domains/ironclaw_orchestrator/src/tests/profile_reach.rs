//! What new work of a profile starts with here, as Nova is told it: the same
//! route and access a thread of that profile really gets.

use super::*;
use crate::profile_reach::ProfileReach;
use crate::profiles::{GlobalAutoApprove, ProfileOwner, parse_profile_slug};
use ironclaw_product_contracts::profiles::{ApprovalMode, ProfileSettings};

struct Global;

#[async_trait]
impl GlobalAutoApprove for Global {
    async fn enabled(&self, _: &ProfileOwner) -> bool {
        true
    }
}

/// A profile with `settings`, and what is said of it.
async fn reach(h: &Harness, id: &str, settings: ProfileSettings) -> ProfileReach {
    let profile = h
        .engine
        .store()
        .create_profile(
            &ProfileOwner::from(&scope()),
            &parse_profile_slug(id).unwrap(),
            &settings,
        )
        .await
        .unwrap();
    h.engine.profile_reach(&profile, &scope()).await.unwrap()
}

/// Where a new thread of profile `id` really goes.
async fn bound(h: &Harness, id: &str) -> (String, Option<String>) {
    let thread = tid(&format!("new-{id}"));
    let store = h.engine.store();
    h.engine
        .ensure_thread(&thread, &scope(), None)
        .await
        .unwrap();
    store
        .set_thread_profile(&thread, &parse_profile_slug(id).unwrap())
        .await
        .unwrap();
    h.engine.bind_thread_profile_route(&thread).await.unwrap();
    let thread = store.thread(&thread).await.unwrap().unwrap();
    (thread.runtime_id.to_string(), thread.model)
}

fn named(name: &str) -> ProfileSettings {
    ProfileSettings {
        display_name: name.into(),
        ..ProfileSettings::default()
    }
}

fn on(provider: &str, model: Option<&str>) -> ProfileSettings {
    ProfileSettings {
        default_provider: Some(provider.into()),
        default_model: model.map(Into::into),
        ..named(provider)
    }
}

#[tokio::test]
async fn a_profile_is_told_with_the_route_its_new_thread_takes() {
    let h = harness().await;
    h.engine.register_runtime(Arc::new(FakeRuntime {
        name: Some("cli"),
        work_dir: true,
        ..FakeRuntime::default()
    }));
    let said = reach(&h, "coder", on("cli", Some("m2"))).await;
    assert_eq!(said.provider.as_deref(), Some("cli"));
    assert_eq!(said.model.as_deref(), Some("m2"));
    assert_eq!(said.ready, Some(true));
    assert_eq!(said.stands_in_for, None);
    assert!(said.worktrees);
    assert_eq!(said.signed_in, ["cli"]);
    assert_eq!(bound(&h, "coder").await, ("cli".into(), said.model));
}

/// The profile's own provider is signed out here: what stands in for it is
/// named, and so is what it stands in for.
#[tokio::test]
async fn a_signed_out_provider_is_said_with_what_stands_in() {
    let h = harness_with(FakeRuntime {
        name: Some("fake"),
        ..FakeRuntime::default()
    })
    .await;
    h.engine.register_runtime(Arc::new(FakeRuntime {
        name: Some("cli"),
        signed_out: true,
        ..FakeRuntime::default()
    }));
    let said = reach(&h, "coder", on("cli", Some("m2"))).await;
    assert_eq!(said.stands_in_for.as_deref(), Some("cli"));
    assert_eq!(said.provider.as_deref(), Some("fake"));
    assert_eq!(said.model, None, "a model of cli says nothing of fake");
    assert_eq!(said.ready, Some(true));
    assert_eq!(said.signed_in, ["fake"]);

    // Nothing at all is signed in: work could not begin.
    let h = harness_with(FakeRuntime {
        name: Some("fake"),
        signed_out: true,
        ..FakeRuntime::default()
    })
    .await;
    let said = reach(&h, "coder", named("Coder")).await;
    assert_eq!(said.ready, Some(false));
    assert!(said.signed_in.is_empty());
}

/// No runtime answered: that is not known, and not said to be so.
#[tokio::test]
async fn what_no_runtime_says_stays_unknown() {
    let h = harness().await;
    let said = reach(&h, "coder", named("Coder")).await;
    assert_eq!((said.ready, said.provider), (None, None));
}

/// Its own mode counts, and the global switch only where it has none.
#[tokio::test]
async fn access_is_the_profiles_own_and_else_the_global_one() {
    let h = harness().await;
    let mode = |approval_mode| ProfileSettings {
        approval_mode,
        ..named("P")
    };
    assert!(!reach(&h, "a", mode(None)).await.full_access);
    h.engine.store().set_global_auto_approve(Arc::new(Global));
    assert!(reach(&h, "b", mode(None)).await.full_access);
    let asks = Some(ApprovalMode::AskFirst);
    assert!(!reach(&h, "c", mode(asks)).await.full_access);
    let open = Some(ApprovalMode::FullAccess);
    assert!(reach(&h, "d", mode(open)).await.full_access);
}
