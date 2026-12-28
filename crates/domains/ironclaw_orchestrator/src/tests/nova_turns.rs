//! What a turn of Nova's thread starts with (`crate::mission_desk`): the
//! state of things, on no other thread; and the effort of any turn.

use super::*;
use crate::mission_desk::MissionDesk;
use crate::profiles::{ProfileOwner, parse_profile_slug};
use ironclaw_product_contracts::profiles::ProfileSettings;
use serde_json::Value;

struct Desk;

#[async_trait]
impl MissionDesk for Desk {
    async fn briefing(&self, _: &ThreadRecord, unattended: bool) -> Option<String> {
        Some(format!("all quiet, unattended {unattended}"))
    }
    async fn answer(&self, _: &ThreadScope, _: bool, _: Value) -> crate::engine::Result<Value> {
        Ok(json!({}))
    }
}

/// Nova's thread and an ordinary one, on a CLI that offers efforts.
async fn threads(h: &Harness) -> (ThreadId, ThreadId) {
    let store = h.engine.store();
    let nova = store
        .ensure_nova_profile(&ProfileOwner::from(&scope()))
        .await
        .unwrap();
    let (hers, other) = (tid("nova-thread"), tid("ordinary"));
    for thread in [&hers, &other] {
        h.engine
            .ensure_thread(thread, &scope(), None)
            .await
            .unwrap();
        store
            .set_thread_runtime(
                thread,
                &RuntimeId::new("shut").unwrap(),
                Some("shut"),
                Some("m1"),
                Some("s"),
            )
            .await
            .unwrap();
    }
    store
        .set_thread_profile(&hers, &nova.profile_id)
        .await
        .unwrap();
    (hers, other)
}

#[tokio::test]
async fn novas_turns_start_knowing_and_every_turn_at_medium() {
    let h = harness().await;
    let cli = Arc::new(FakeRuntime {
        name: Some("shut"),
        closes: true,
        ..FakeRuntime::default()
    });
    h.engine.register_runtime(cli.clone());
    h.engine.set_mission_desk(Arc::new(Desk));
    let (hers, other) = threads(&h).await;
    let store = h.engine.store();
    for thread in [&hers, &other] {
        let record = store.thread(thread).await.unwrap().unwrap();
        h.engine.user_turn(&record, "what's new?").await.unwrap();
        finish(&h.engine, thread, TurnOutcome::completed(None)).await;
    }
    // What another agent leaves her is not the person's word; an effort the
    // person picked is kept.
    store.set_thread_effort(&hers, Some("high")).await.unwrap();
    store
        .queue_add(&hers, "from an agent", Author::Agent)
        .await
        .unwrap();
    h.engine.tick().await;
    let given = cli.given.lock().unwrap().clone();
    let word = |s: &str| Some(s.to_string());
    assert_eq!(
        given,
        [
            (word("medium"), word("all quiet, unattended false")),
            (word("medium"), None),
            (word("high"), word("all quiet, unattended true")),
        ]
    );
    // The words of the turn stay the person's own.
    assert_eq!(cli.starts_on(&hers)[0], "what's new?");
}

#[tokio::test]
async fn what_a_profile_is_for_is_one_short_line() {
    let h = harness().await;
    let store = h.engine.store();
    let owner = ProfileOwner::from(&scope());
    let id = parse_profile_slug("uni").unwrap();
    let settings = |about: Option<&str>| ProfileSettings {
        display_name: "Uni".into(),
        about: about.map(str::to_string),
        ..ProfileSettings::default()
    };
    store
        .create_profile(&owner, &id, &settings(Some("Thèse et examens")))
        .await
        .unwrap();
    for bad in ["", " x", "two\nlines", &"é".repeat(161)] {
        let refused = store
            .update_profile(&owner, &id, &settings(Some(bad)))
            .await;
        assert_eq!(refused.unwrap_err().code(), "invalid_request", "{bad:?}");
    }
    let longest = "é".repeat(160);
    let saved = store
        .update_profile(&owner, &id, &settings(Some(&longest)))
        .await
        .unwrap();
    assert_eq!(saved.settings.about, Some(longest));
}
