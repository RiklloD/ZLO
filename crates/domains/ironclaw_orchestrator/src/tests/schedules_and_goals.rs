use super::*;

#[tokio::test]
async fn profiles_run_on_their_providers_runtime() {
    use crate::profile_runtime::UserTurn;
    use crate::profiles::{ProfileOwner, parse_profile_slug};
    use ironclaw_product_contracts::profiles::ProfileSettings;

    let h = harness().await;
    let cli = Arc::new(FakeRuntime {
        name: Some("cli"),
        ..FakeRuntime::default()
    });
    h.engine.register_runtime(cli.clone());
    let store = h.engine.store();
    let owner = ProfileOwner::from(&scope());
    let coder = parse_profile_slug("coder").unwrap();
    let settings = ProfileSettings {
        display_name: "Coder".into(),
        default_provider: Some("cli".into()),
        default_model: Some("m2".into()),
        ..ProfileSettings::default()
    };
    store
        .create_profile(&owner, &coder, &settings)
        .await
        .unwrap();

    // Delegating to the profile without naming a provider uses its engine.
    let p = tid("p");
    h.engine.ensure_thread(&p, &scope(), None).await.unwrap();
    let task = h
        .engine
        .delegate(
            &ctx("p"),
            serde_json::from_value(json!({"task": "x", "target": {"profile": "coder"}})).unwrap(),
        )
        .await
        .unwrap();
    let child = store
        .thread(&tid(task["childThreadId"].as_str().unwrap()))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(child.runtime_id.as_str(), "cli");
    assert_eq!(child.model.as_deref(), Some("m2"));
    assert_eq!(cli.starts_on(&child.thread_id).len(), 1);
    assert!(h.rt.starts_on(&child.thread_id).is_empty());

    // A subagent that inherits this conversation keeps this thread's profile.
    let err = h
        .engine
        .delegate(
            &ctx("p"),
            serde_json::from_value(
                json!({"task": "x", "context": "inherit", "target": {"profile": "coder"}}),
            )
            .unwrap(),
        )
        .await
        .unwrap_err();
    assert_eq!(err.code(), "profile_unavailable");

    // A new thread on the profile moves to that runtime; user turns go there.
    let t = tid("t");
    h.engine.ensure_thread(&t, &scope(), None).await.unwrap();
    store.set_thread_profile(&t, &coder).await.unwrap();
    let profile = store.thread_profile(&t).await.unwrap().unwrap();
    assert!(h.engine.bind_profile_runtime(&t, &profile).await.unwrap());
    let bound = h.engine.external_thread(&t).await.unwrap().unwrap();
    assert_eq!(bound.native_session_id.as_deref(), Some("session-2"));

    // A profile whose provider lives on the thread's runtime still pins its
    // model (the Default profile on a provider of IronClaw's own loop).
    let same = tid("same");
    h.engine.ensure_thread(&same, &scope(), None).await.unwrap();
    store.set_thread_profile(&same, &coder).await.unwrap();
    assert!(
        h.engine
            .bind_profile_runtime(&same, &profile)
            .await
            .unwrap()
    );
    let mut on_m1 = profile.clone();
    on_m1.settings.default_model = Some("m1".into());
    assert!(h.engine.bind_profile_runtime(&same, &on_m1).await.unwrap());
    let pinned = store.thread(&same).await.unwrap().unwrap();
    assert_eq!(pinned.runtime_id.as_str(), "cli");
    assert_eq!(pinned.provider.as_deref(), Some("cli"));
    assert_eq!(pinned.model.as_deref(), Some("m1"));

    let turn = h.engine.user_turn(&bound, "hello").await.unwrap();
    assert!(matches!(turn, UserTurn::Started { .. }));
    assert_eq!(cli.starts_on(&t), vec!["hello".to_string()]);
    assert!(
        h.rt.starts_on(&t).is_empty(),
        "IronClaw's loop never sees it"
    );
    // Busy: the next message steers the running turn instead of restarting it.
    let busy = h.engine.user_turn(&bound, "again").await.unwrap();
    assert!(matches!(busy, UserTurn::Steered { .. }));
    assert_eq!(cli.starts_on(&t), vec!["hello".to_string()]);
}

/// Fires as soon as it is created, then hourly; refuses prompts containing "evil".
pub(super) struct FakePlanner;

impl crate::schedules::SchedulePlanner for FakePlanner {
    fn normalize(
        &self,
        raw: &serde_json::Value,
    ) -> Result<serde_json::Value, crate::error::OrchestratorError> {
        Ok(raw.clone())
    }
    fn next_after(
        &self,
        _spec: &serde_json::Value,
        last_slot: Option<Millis>,
        now: Millis,
    ) -> Result<Option<Millis>, crate::error::OrchestratorError> {
        Ok(Some(if last_slot.is_some() {
            now + 3_600_000
        } else {
            now
        }))
    }
    fn describe(&self, _spec: &serde_json::Value) -> String {
        "test".into()
    }
    fn check_prompt(&self, prompt: &str) -> Result<(), crate::error::OrchestratorError> {
        if prompt.contains("evil") {
            return Err(crate::error::OrchestratorError::invalid("unsafe prompt"));
        }
        Ok(())
    }
}

#[tokio::test]
async fn schedule_fires_into_a_busy_thread_as_a_queued_item() {
    let h = harness().await;
    let a = tid("a");
    h.engine.ensure_thread(&a, &scope(), None).await.unwrap();
    let off = h
        .engine
        .call_tool(
            "t3_schedule",
            &ctx("a"),
            &json!({"action": "create", "prompt": "x", "schedule": {}}),
        )
        .await;
    assert_eq!(off["error"], "schedules_unavailable");
    h.engine.set_schedule_planner(Arc::new(FakePlanner));

    let bad = json!({"action": "create", "prompt": "evil plan", "schedule": {"type": "interval"}});
    assert_eq!(
        h.engine.call_tool("t3_schedule", &ctx("a"), &bad).await["ok"],
        false
    );

    h.engine
        .store()
        .set_turn_running(&a, Some("r0"), now_ms())
        .await
        .unwrap();
    let create = json!({"action": "create", "prompt": "check mail", "title": "Mail",
                        "schedule": {"type": "interval", "everyMs": 3600000}});
    let created = h.engine.call_tool("t3_schedule", &ctx("a"), &create).await;
    assert_eq!(created["ok"], true, "{created}");
    assert!(created["schedule"]["nextRunAt"].is_i64());

    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    h.engine.tick().await;
    h.engine.tick().await; // next slot is an hour away: no second fire
    assert!(h.rt.starts_on(&a).is_empty(), "busy thread must not start");
    let queue = h.engine.store().queue(&a, false).await.unwrap();
    assert_eq!(queue.len(), 1);
    assert_eq!(queue[0].created_by, Author::Schedule);
    assert!(queue[0].text.contains("check mail"));

    finish(&h.engine, &a, TurnOutcome::completed(None)).await;
    h.engine.tick().await;
    let started = h.rt.starts_on(&a);
    assert_eq!(started.len(), 1);
    assert_eq!(crate::schedules::run_title(&started[0]), Some("Mail"));

    let list = h
        .engine
        .call_tool("t3_schedule", &ctx("a"), &json!({"action": "list"}))
        .await;
    assert_eq!(list["schedules"][0]["runCount"], 1);
    // Another user's thread cannot touch it.
    let id = list["schedules"][0]["id"].as_str().unwrap().to_string();
    let mut other = ctx("a");
    other.scope.user_id = UserId::new("u2").unwrap();
    let denied = h
        .engine
        .call_tool(
            "t3_schedule",
            &other,
            &json!({"action": "delete", "id": id}),
        )
        .await;
    assert_eq!(denied["error"], "schedule_not_found");
}

/// `bind_to_current_thread=false` gives every run its own thread on the
/// schedule thread's engine; webhook schedules run per request to their
/// URL, check the signature and the safety scan, and quote the request.
#[tokio::test]
async fn schedules_run_in_fresh_threads_and_on_webhooks() {
    use crate::schedule_webhooks::{WebhookRefusal, WebhookRequest};
    use hmac::{Hmac, KeyInit, Mac};

    let h = harness().await;
    let a = tid("a");
    h.engine.ensure_thread(&a, &scope(), None).await.unwrap();
    h.engine.set_schedule_planner(Arc::new(FakePlanner));
    h.engine.set_webhook_base("http://127.0.0.1:9".into());

    // Fresh thread per run.
    let fresh = h
        .engine
        .call_tool(
            "t3_schedule",
            &ctx("a"),
            &json!({"action": "create", "prompt": "daily digest", "title": "Digest",
                    "bind_to_current_thread": false,
                    "schedule": {"type": "interval", "everyMs": 3600000}}),
        )
        .await;
    assert_eq!(fresh["schedule"]["bindToCurrentThread"], false, "{fresh}");
    let id = fresh["schedule"]["id"].as_str().unwrap().to_string();
    let ran = h
        .engine
        .call_tool(
            "t3_schedule",
            &ctx("a"),
            &json!({"action": "run_now", "id": id}),
        )
        .await;
    let run_thread = tid(ran["runThreadId"].as_str().unwrap());
    assert_ne!(run_thread, a);
    let record = h.engine.store().thread(&run_thread).await.unwrap().unwrap();
    assert_eq!(record.title.as_deref(), Some("Digest"));
    assert_eq!(record.scope, scope());
    assert!(h.engine.store().queue(&a, false).await.unwrap().is_empty());
    h.engine.tick().await;
    assert!(h.rt.starts_on(&run_thread)[0].contains("daily digest"));

    // Webhook with a signature.
    let hook = h
        .engine
        .call_tool(
            "t3_schedule",
            &ctx("a"),
            &json!({"action": "create", "title": "Push",
                    "prompt": "New push to {{body.repo}} by {{headers.x-user}}",
                    "schedule": {"type": "webhook"},
                    "signature": {"header": "X-Sig", "prefix": "sha256=", "secret": "k"}}),
        )
        .await;
    assert_eq!(hook["ok"], true, "{hook}");
    assert!(hook["schedule"]["nextRunAt"].is_null());
    assert_eq!(hook["schedule"]["signature"]["hasSecret"], true);
    assert!(
        !hook.to_string().contains("\"k\""),
        "secret never shown: {hook}"
    );
    let url = hook["schedule"]["webhookUrl"].as_str().unwrap();
    let key = url
        .strip_prefix("http://127.0.0.1:9/api/orchestrator/webhooks/")
        .unwrap();

    let signed = |body: &str| {
        let mut mac = Hmac::<sha2::Sha256>::new_from_slice(b"k").unwrap();
        mac.update(body.as_bytes());
        WebhookRequest {
            method: "POST".into(),
            path: "/".into(),
            headers: vec![
                ("x-user".into(), "lorik".into()),
                (
                    "x-sig".into(),
                    format!("sha256={}", hex::encode(mac.finalize().into_bytes())),
                ),
            ],
            query: vec![],
            body: body.as_bytes().to_vec(),
        }
    };
    let good = signed(r#"{"repo":"ironclaw"}"#);
    let (hook_id, _) = key.split_once('.').unwrap();
    assert_eq!(
        h.engine
            .fire_webhook(&format!("{hook_id}.wrong"), &good)
            .await,
        Err(WebhookRefusal::NotFound)
    );
    let mut forged = good.clone();
    forged.body = br#"{"repo":"other"}"#.to_vec();
    assert_eq!(
        h.engine.fire_webhook(key, &forged).await,
        Err(WebhookRefusal::Unauthorized)
    );
    assert_eq!(
        h.engine
            .fire_webhook(key, &signed(r#"{"repo":"evil"}"#))
            .await,
        Err(WebhookRefusal::Rejected),
        "the rendered prompt goes through the safety scan"
    );
    let fired = h.engine.fire_webhook(key, &good).await.unwrap();
    assert_eq!(fired["threadId"], "a");
    let queue = h.engine.store().queue(&a, false).await.unwrap();
    assert!(
        queue[0].text.contains("New push to ironclaw by lorik"),
        "{}",
        queue[0].text
    );

    // Paused: refused, nothing queued.
    h.engine
        .call_tool(
            "t3_schedule",
            &ctx("a"),
            &json!({"action": "update", "id": hook_id, "enabled": false}),
        )
        .await;
    assert_eq!(
        h.engine.fire_webhook(key, &good).await,
        Err(WebhookRefusal::Paused)
    );
    assert_eq!(h.engine.store().queue(&a, false).await.unwrap().len(), 1);
}

/// A database from before the webhook/fresh-thread columns opens and works.
#[tokio::test]
async fn old_schedule_tables_gain_the_new_columns() {
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(
        libsql::Builder::new_local(dir.path().join("o.db"))
            .build()
            .await
            .unwrap(),
    );
    db.connect()
        .unwrap()
        .execute_batch(
            "CREATE TABLE orch_schedules (id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, \
             user_id TEXT NOT NULL, thread_id TEXT NOT NULL, title TEXT NOT NULL, \
             prompt TEXT NOT NULL, spec TEXT NOT NULL, enabled INTEGER NOT NULL DEFAULT 1, \
             next_run_at INTEGER, last_run_at INTEGER, run_count INTEGER NOT NULL DEFAULT 0, \
             last_error TEXT, client_request_id TEXT, created_at INTEGER NOT NULL, \
             updated_at INTEGER NOT NULL); \
             INSERT INTO orch_schedules (id, tenant_id, user_id, thread_id, title, prompt, spec, \
             created_at, updated_at) VALUES ('s1', 't1', 'u1', 'a', 'Old', 'p', '{}', 1, 1);",
        )
        .await
        .unwrap();
    let engine = open_engine(&db).await;
    let _again = open_engine(&db).await; // idempotent
    let old = engine
        .schedule(&ScheduleId::new("s1").unwrap())
        .await
        .unwrap()
        .unwrap();
    assert!(!old.new_thread && old.webhook_token.is_none());
}

#[tokio::test]
async fn route_switch_rebinds_or_switches_in_place_with_handoff() {
    let h = harness().await;
    let cli = Arc::new(FakeRuntime {
        name: Some("cli"),
        ..Default::default()
    });
    h.engine.register_runtime(cli.clone());
    let store = h.engine.store();
    let target = |provider: &str, model: &str| crate::delegation::Target {
        provider: Some(provider.into()),
        model: Some(model.into()),
        ..Default::default()
    };

    // An unused thread moves runtime; the same runtime switches in place.
    let a = tid("a");
    h.engine.ensure_thread(&a, &scope(), None).await.unwrap();
    let thread = store.thread(&a).await.unwrap().unwrap();
    let r = h
        .engine
        .set_route(&thread, &target("cli", "m1"))
        .await
        .unwrap();
    assert_eq!(r["moved"], "rebound");
    let thread = store.thread(&a).await.unwrap().unwrap();
    assert_eq!(thread.runtime_id.as_str(), "cli");
    let r = h
        .engine
        .set_route(&thread, &target("cli", "m2"))
        .await
        .unwrap();
    assert_eq!(r["moved"], "in_place");
    let thread = store.thread(&a).await.unwrap().unwrap();
    assert_eq!(thread.model.as_deref(), Some("m2"));
    assert_eq!(thread.native_session_id.as_deref(), Some("session-1"));

    // History on IronClaw's loop: the thread stays itself and moves to the
    // CLI, whose first turn gets the whole conversation.
    let b = tid("b");
    h.engine.ensure_thread(&b, &scope(), None).await.unwrap();
    h.engine.on_user_prompt(&b).await.unwrap();
    h.rt.history.lock().unwrap().insert(
        b.clone(),
        vec![
            msg(HistoryRole::User, "hello"),
            msg(HistoryRole::Assistant, "hi there"),
        ],
    );
    let thread = store.thread(&b).await.unwrap().unwrap();
    let r = h
        .engine
        .set_route(&thread, &target("cli", "m1"))
        .await
        .unwrap();
    assert_eq!(r["moved"], "switched", "{r}");
    assert!(r["forkThreadId"].is_null());
    let thread = store.thread(&b).await.unwrap().unwrap();
    assert_eq!(thread.runtime_id.as_str(), "cli");
    assert_eq!(thread.model.as_deref(), Some("m1"));
    let context = h
        .engine
        .take_next_message_context(&b)
        .await
        .unwrap()
        .unwrap();
    assert!(context.starts_with("Context handoff (provider switch)"));
    assert!(context.contains("hello") && context.contains("hi there"));

    // The CLI turn sees the handoff ahead of the typed text; the stitched
    // transcript shows only what the user typed.
    cli.history.lock().unwrap().insert(
        b.clone(),
        vec![
            msg(
                HistoryRole::User,
                &format!("{context}\n\n---\n\nnext question"),
            ),
            msg(HistoryRole::Assistant, "cli answer"),
        ],
    );
    let texts: Vec<String> = h
        .engine
        .history(&thread)
        .await
        .unwrap()
        .into_iter()
        .map(|m| m.text)
        .collect();
    assert_eq!(texts, ["hello", "hi there", "next question", "cli answer"]);

    // Back to the loop: it resumes its own transcript and gets the delta only.
    let back = crate::delegation::Target {
        model: Some("default".into()),
        ..Default::default()
    };
    let r = h.engine.set_route(&thread, &back).await.unwrap();
    assert_eq!(r["moved"], "switched", "{r}");
    assert_eq!(r["resumed"], true);
    let delta = h
        .engine
        .take_next_message_context(&b)
        .await
        .unwrap()
        .unwrap();
    assert!(delta.contains("next question") && delta.contains("cli answer"));
    assert!(
        !delta.contains("hello"),
        "the loop already holds its own turns"
    );
    let segments = h.engine.segments(&b).await.unwrap();
    assert_eq!(segments.len(), 3);
    assert_eq!(segments[2].runtime_id.as_str(), "fake");
    assert_eq!((segments[2].start, segments[1].end), (2, Some(2)));
    assert_eq!(segments[1].marker(), "Switched to m1 · cli");

    // A detour without a turn leaves no segment behind.
    let thread = store.thread(&b).await.unwrap().unwrap();
    h.engine
        .set_route(&thread, &target("cli", "m1"))
        .await
        .unwrap();
    let thread = store.thread(&b).await.unwrap().unwrap();
    h.engine.set_route(&thread, &back).await.unwrap();
    assert_eq!(h.engine.segments(&b).await.unwrap().len(), 3);
}

/// A thread born on a CLI runtime (a delegated child, or a main thread
/// started on a CLI) has no conversation in IronClaw's loop under its id.
/// Switching it to an API model (the loop) adopts the thread there first,
/// with history or without; before, the loop's history read answered
/// `thread_not_found` and the picker showed "Not found (HTTP 404)".
#[tokio::test]
async fn route_switch_onto_the_loop_adopts_a_cli_born_thread() {
    let h = harness().await;
    let cli = Arc::new(FakeRuntime {
        name: Some("cli"),
        ..Default::default()
    });
    h.engine.register_runtime(cli.clone());
    let store = h.engine.store();
    let cli_id = RuntimeId::new("cli").unwrap();
    let to_loop = crate::delegation::Target {
        model: Some("default".into()),
        ..Default::default()
    };

    // With history: switched in place, the CLI's turns handed over.
    let c = tid("c");
    h.engine
        .ensure_thread(&c, &scope(), Some(&cli_id))
        .await
        .unwrap();
    h.engine.on_user_prompt(&c).await.unwrap();
    cli.history.lock().unwrap().insert(
        c.clone(),
        vec![
            msg(HistoryRole::User, "write the proposal"),
            msg(HistoryRole::Assistant, "done"),
        ],
    );
    h.rt.strangers.lock().unwrap().push(c.clone());
    let thread = store.thread(&c).await.unwrap().unwrap();
    let r = h.engine.set_route(&thread, &to_loop).await.unwrap();
    assert_eq!(r["moved"], "switched", "{r}");
    assert_eq!(*h.rt.adopted.lock().unwrap(), vec![c.clone()]);
    let thread = store.thread(&c).await.unwrap().unwrap();
    assert_eq!(thread.runtime_id.as_str(), "fake");
    // A queued message is the loop's first turn: it carries the CLI's
    // conversation in front, as a typed one does, and only once.
    h.engine
        .queue_add(&c, "now in German", Author::User)
        .await
        .unwrap();
    h.engine.tick().await;
    let started = h.rt.starts_on(&c);
    assert_eq!(started.len(), 1, "{started:?}");
    assert!(started[0].starts_with("Context handoff (provider switch)"));
    assert!(started[0].contains("write the proposal") && started[0].contains("done"));
    assert!(started[0].ends_with("\n\n---\n\nnow in German"));
    assert!(
        h.engine
            .take_next_message_context(&c)
            .await
            .unwrap()
            .is_none()
    );

    // Unused: rebound onto the loop, adopted the same way.
    let d = tid("d");
    h.engine
        .ensure_thread(&d, &scope(), Some(&cli_id))
        .await
        .unwrap();
    h.rt.strangers.lock().unwrap().push(d.clone());
    let thread = store.thread(&d).await.unwrap().unwrap();
    let r = h.engine.set_route(&thread, &to_loop).await.unwrap();
    assert_eq!(r["moved"], "rebound", "{r}");
    assert!(h.rt.adopted.lock().unwrap().contains(&d));

    // Moves within a runtime adopt nothing.
    let thread = store.thread(&d).await.unwrap().unwrap();
    h.engine.set_route(&thread, &to_loop).await.unwrap();
    assert_eq!(h.rt.adopted.lock().unwrap().len(), 2);
    assert!(cli.adopted.lock().unwrap().is_empty());
}

/// A fresh CLI-born thread bound to a profile on IronClaw's loop is adopted
/// there under its own id; no second, empty loop thread is made beside it.
#[tokio::test]
async fn profile_bind_onto_the_loop_adopts_without_a_second_thread() {
    use crate::profiles::{ProfileOwner, parse_profile_slug};
    use ironclaw_product_contracts::profiles::ProfileSettings;

    // The loop (`fake`) lists a provider of its own, as IronClaw's does.
    let h = harness_with(FakeRuntime {
        name: Some("fake"),
        ..FakeRuntime::default()
    })
    .await;
    let cli = Arc::new(FakeRuntime {
        name: Some("cli"),
        ..FakeRuntime::default()
    });
    h.engine.register_runtime(cli.clone());
    let store = h.engine.store();
    let api = parse_profile_slug("api").unwrap();
    let settings = ProfileSettings {
        display_name: "API".into(),
        default_provider: Some("fake".into()),
        default_model: Some("m1".into()),
        ..ProfileSettings::default()
    };
    store
        .create_profile(&ProfileOwner::from(&scope()), &api, &settings)
        .await
        .unwrap();
    let t = tid("born-on-cli");
    h.engine
        .ensure_thread(&t, &scope(), Some(&RuntimeId::new("cli").unwrap()))
        .await
        .unwrap();
    h.rt.strangers.lock().unwrap().push(t.clone());
    store.set_thread_profile(&t, &api).await.unwrap();
    let profile = store.thread_profile(&t).await.unwrap().unwrap();

    assert!(h.engine.bind_profile_runtime(&t, &profile).await.unwrap());
    assert_eq!(*h.rt.adopted.lock().unwrap(), vec![t.clone()]);
    assert_eq!(*h.rt.created.lock().unwrap(), 0, "no empty loop thread");
    let bound = store.thread(&t).await.unwrap().unwrap();
    assert_eq!(bound.runtime_id.as_str(), "fake");
    assert_eq!(bound.model.as_deref(), Some("m1"));
    assert_eq!(bound.native_session_id, None);
}

#[tokio::test]
async fn model_picker_prefs_persist_deduplicated_and_ride_the_route_view() {
    let h = harness().await;
    let a = tid("a");
    h.engine.ensure_thread(&a, &scope(), None).await.unwrap();
    let thread = h.engine.store().thread(&a).await.unwrap().unwrap();
    let fav = json!({"provider": "glm", "model": "glm-5.3"});
    let r = h
        .engine
        .set_model_picker(json!({
            "hiddenProviders": ["inception", "inception"],
            "hiddenModels": [{"provider": "glm", "model": "glm-4.5"}],
            "favorites": [fav, fav],
        }))
        .await
        .unwrap();
    assert_eq!(r["picker"]["hiddenProviders"], json!(["inception"]));
    assert_eq!(r["picker"]["favorites"], json!([fav]));

    let view = h.engine.route_view(&thread).await.unwrap();
    assert_eq!(view["picker"], r["picker"]);
    // Screens without a thread get the same lists.
    let bare = h.engine.providers_view(&scope()).await.unwrap();
    assert_eq!(
        (&bare["providers"], &bare["picker"]),
        (&view["providers"], &view["picker"])
    );
    assert!(bare.get("threadId").is_none());
    assert!(
        h.engine
            .set_model_picker(json!({"hiddenProviders": [""]}))
            .await
            .is_err(),
        "empty ids are rejected"
    );
}

/// What a person calls an agent or a model names one, or says which it may be.
#[tokio::test]
async fn a_model_is_found_by_what_the_person_calls_it() {
    let h = harness().await;
    for name in ["cli-pro", "codex"] {
        h.engine.register_runtime(Arc::new(FakeRuntime {
            name: Some(name),
            ..Default::default()
        }));
    }
    let named = async |said: &str| h.engine.named_model(&scope(), said).await;
    let m2 = ("codex".to_string(), Some("m2".to_string()));
    assert_eq!(named("Codex M2").await.unwrap(), m2);
    assert_eq!(named("codex/m2").await.unwrap(), m2);
    assert_eq!(named("CLI").await.unwrap(), ("cli-pro".into(), None));
    let either = named("m2").await.unwrap_err().to_string();
    assert!(
        either.contains("cli-pro/m2") && either.contains("codex/m2"),
        "{either}"
    );
    assert!(named("gemini").await.is_err());
    assert!(named(" ").await.is_err());
}

#[tokio::test]
async fn profile_defaults_must_name_an_offered_provider_and_model() {
    use crate::profiles::{ProfileOwner, parse_profile_slug};
    use ironclaw_product_contracts::profiles::ProfileSettings;
    let h = harness().await;
    h.engine.register_runtime(Arc::new(FakeRuntime {
        name: Some("cli"),
        ..Default::default()
    }));
    let defaults = |p: &str, m: &str| ProfileSettings {
        default_provider: Some(p.into()),
        default_model: Some(m.into()),
        ..ProfileSettings::default()
    };
    let check = |s: ProfileSettings| {
        let engine = h.engine.clone();
        let id = parse_profile_slug("site").unwrap();
        async move { engine.check_profile_defaults(&id, &s, &scope()).await }
    };
    assert!(check(defaults("cli", "m2")).await.is_ok());
    assert!(check(ProfileSettings::default()).await.is_ok());
    assert!(check(defaults("openai-codex", "m1")).await.is_err());
    assert!(check(defaults("cli", "m9")).await.is_err());

    // Synced from a computer with a second account: its soul can still be
    // edited here, and a default picked here must still exist here.
    let synced = ProfileSettings {
        display_name: "Site".into(),
        ..defaults("cli-2", "m1")
    };
    let id = parse_profile_slug("site").unwrap();
    let owner = ProfileOwner::from(&scope());
    let store = h.engine.store();
    store.create_profile(&owner, &id, &synced).await.unwrap();
    let edited = ProfileSettings {
        soul: "Be kind.".into(),
        ..synced.clone()
    };
    assert!(check(edited).await.is_ok());
    assert!(check(defaults("cli-3", "m1")).await.is_err());
    assert!(check(defaults("cli-2", "m2")).await.is_err());
}

/// Review P2 (t3code #39413): a delegated `<model>-<level>` id is routed as
/// the advertised model at that level, not rejected; the child's first turn
/// runs on that model and level. A level the model does not offer, or an
/// unknown suffix, is still refused; an explicit level wins.
#[tokio::test]
async fn delegation_accepts_a_model_id_carrying_its_level() {
    let h = harness().await;
    let cli = Arc::new(FakeRuntime {
        name: Some("cli"),
        ..Default::default()
    });
    h.engine.register_runtime(cli.clone());
    h.engine
        .ensure_thread(&tid("p"), &scope(), None)
        .await
        .unwrap();
    let delegate = |target: serde_json::Value| {
        let engine = h.engine.clone();
        async move {
            engine
                .delegate(
                    &ctx("p"),
                    serde_json::from_value(json!({"task": "x", "target": target})).unwrap(),
                )
                .await
        }
    };
    let child_effort = |task: &serde_json::Value| {
        let engine = h.engine.clone();
        let child = tid(task["childThreadId"].as_str().unwrap());
        async move { engine.store().thread_effort(&child).await.unwrap() }
    };

    let task = delegate(json!({"provider": "cli", "model": "m1-high"}))
        .await
        .unwrap();
    assert_eq!(task["model"], "m1");
    assert_eq!(child_effort(&task).await.as_deref(), Some("high"));
    // Model only: routed to the provider that advertises it.
    let task = delegate(json!({"model": "m2-low"})).await.unwrap();
    assert_eq!(
        (task["provider"].as_str(), task["model"].as_str()),
        (Some("cli"), Some("m2"))
    );
    assert_eq!(child_effort(&task).await.as_deref(), Some("low"));
    // An explicit level wins over the suffix.
    let task = delegate(json!({"provider": "cli", "model": "m1-high", "reasoning_effort": "low"}))
        .await
        .unwrap();
    assert_eq!(child_effort(&task).await.as_deref(), Some("low"));
    // Review P3: `default` clears the level, the suffix's included.
    let task =
        delegate(json!({"provider": "cli", "model": "m1-high", "reasoning_effort": "default"}))
            .await
            .unwrap();
    assert_eq!(child_effort(&task).await, None);
    // m2 offers only `low`; `turbo` is no level at all.
    for model in ["m2-high", "m1-turbo", "m9-high"] {
        let err = delegate(json!({"provider": "cli", "model": model}))
            .await
            .unwrap_err();
        assert_eq!(err.code(), "model_unavailable", "{model}");
    }
}

#[tokio::test]
async fn an_effort_pick_rides_the_route_and_a_switch_keeps_only_its_own() {
    let h = harness().await;
    let cli = Arc::new(FakeRuntime {
        name: Some("cli"),
        ..Default::default()
    });
    h.engine.register_runtime(cli.clone());
    let store = h.engine.store();
    let a = tid("effort");
    h.engine.ensure_thread(&a, &scope(), None).await.unwrap();
    let thread = store.thread(&a).await.unwrap().unwrap();
    let effort = |e: &str| crate::delegation::Target {
        reasoning_effort: Some(e.into()),
        ..Default::default()
    };

    let r = h.engine.set_route(&thread, &effort("high")).await.unwrap();
    assert_eq!(
        (r["moved"].as_str(), r["effort"].as_str()),
        (Some("in_place"), Some("high"))
    );
    let view = h.engine.route_view(&thread).await.unwrap();
    assert_eq!(view["effort"], "high");
    let cli_row = view["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["provider"] == "cli")
        .unwrap();
    assert_eq!(
        cli_row["efforts"],
        serde_json::json!(["low", "medium", "high"])
    );
    // The new-thread screen offers a worktree only on a runtime that can
    // run there.
    assert_eq!(cli_row["worktrees"], false);
    assert_eq!(
        cli_row["modelEfforts"],
        serde_json::json!({ "m2": ["low"] })
    );

    // A switch without an effort clears it; `default` clears it too.
    let switch = crate::delegation::Target {
        provider: Some("cli".into()),
        model: Some("m1".into()),
        ..Default::default()
    };
    h.engine.set_route(&thread, &switch).await.unwrap();
    assert_eq!(store.thread_effort(&a).await.unwrap(), None);
    let thread = store.thread(&a).await.unwrap().unwrap();
    h.engine.set_route(&thread, &effort("low")).await.unwrap();
    assert_eq!(
        store.thread_effort(&a).await.unwrap().as_deref(),
        Some("low")
    );
    h.engine
        .set_route(&thread, &effort("default"))
        .await
        .unwrap();
    assert_eq!(store.thread_effort(&a).await.unwrap(), None);
    // Review P3: `default` beside a `<model>-<level>` switch clears the
    // level instead of taking the suffix's.
    let thread = store.thread(&a).await.unwrap().unwrap();
    let r = h
        .engine
        .set_route(
            &thread,
            &crate::delegation::Target {
                provider: Some("cli".into()),
                model: Some("m1-high".into()),
                reasoning_effort: Some("default".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["effort"], serde_json::Value::Null, "{r}");
    assert_eq!(store.thread_effort(&a).await.unwrap(), None);
}

/// A CLI the user removed in Settings → Providers is gone for agents:
/// `t3_capabilities` leaves it out, naming it in a delegation or a route
/// switch is refused, and a model-only target never lands on it. The
/// Settings view still lists it, marked removed, so it can be added back.
#[tokio::test]
async fn a_removed_provider_is_hidden_from_agents_and_refused() {
    let h = harness().await;
    h.engine.register_runtime(Arc::new(FakeRuntime {
        name: Some("cli"),
        ..Default::default()
    }));
    h.engine
        .ensure_thread(&tid("p"), &scope(), None)
        .await
        .unwrap();
    let delegate = |target: serde_json::Value| {
        let engine = h.engine.clone();
        async move {
            engine
                .delegate(
                    &ctx("p"),
                    serde_json::from_value(json!({"task": "x", "target": target})).unwrap(),
                )
                .await
        }
    };
    let caps = h.engine.capabilities(&ctx("p")).await.unwrap();
    assert!(caps["providers"].to_string().contains("\"cli\""));

    h.engine
        .set_model_picker(json!({"hiddenProviders": ["cli"]}))
        .await
        .unwrap();

    let caps = h.engine.capabilities(&ctx("p")).await.unwrap();
    assert!(!caps["providers"].to_string().contains("\"cli\""), "{caps}");
    let err = delegate(json!({"provider": "cli", "model": "m1"}))
        .await
        .unwrap_err();
    assert_eq!(err.code(), "provider_unavailable");
    assert!(err.to_string().contains("removed"), "{err}");
    let err = delegate(json!({"model": "m1"})).await.unwrap_err();
    assert_eq!(err.code(), "model_unavailable");
    let thread = h.engine.store().thread(&tid("p")).await.unwrap().unwrap();
    let switch = crate::delegation::Target {
        provider: Some("cli".into()),
        model: Some("m1".into()),
        ..Default::default()
    };
    assert!(h.engine.set_route(&thread, &switch).await.is_err());
    let to_default = crate::delegation::Target {
        provider: Some("cli".into()),
        model: Some("default".into()),
        ..Default::default()
    };
    assert!(h.engine.set_route(&thread, &to_default).await.is_err());
    // A thread already on the removed CLI keeps it, but its children
    // inherit nothing from it.
    h.engine
        .ensure_thread(
            &tid("on-cli"),
            &scope(),
            Some(&RuntimeId::new("cli").unwrap()),
        )
        .await
        .unwrap();
    let mut on_cli_ctx = ctx("on-cli");
    on_cli_ctx.provider = Some("cli".into());
    let err = h
        .engine
        .delegate(
            &on_cli_ctx,
            serde_json::from_value(json!({"task": "x"})).unwrap(),
        )
        .await
        .unwrap_err();
    assert_eq!(err.code(), "provider_unavailable", "{err}");

    let view = h.engine.providers_view(&scope()).await.unwrap();
    let cli = view["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["provider"] == "cli")
        .expect("Settings still lists a removed provider");
    assert_eq!(cli["removed"], true);

    // Added back: usable again.
    h.engine.set_model_picker(json!({})).await.unwrap();
    delegate(json!({"provider": "cli", "model": "m1"}))
        .await
        .unwrap();
}

/// A schedule synced from another computer names a thread that is not
/// here: an agent can no more switch it on or run it than the person can.
#[tokio::test]
async fn a_schedule_whose_thread_is_elsewhere_is_not_switched_on_or_run_by_an_agent() {
    let h = harness().await;
    h.engine.set_schedule_planner(Arc::new(FakePlanner));
    let id = ScheduleId::generate();
    let definition = crate::schedule_sync::ScheduleDefinition {
        title: "Mail".into(),
        prompt: "check mail".into(),
        spec: json!({"type": "interval", "everyMs": 3600000}),
        new_thread: false,
        thread_id: "thread-on-the-other-computer".into(),
    };
    let s = scope();
    h.engine
        .put_synced_schedule(&s.tenant_id, &s.user_id, &id, &definition)
        .await
        .unwrap();

    for call in [
        json!({"action": "update", "id": id.as_str(), "enabled": true}),
        json!({"action": "run_now", "id": id.as_str()}),
    ] {
        let out = h.engine.call_tool("t3_schedule", &ctx("a"), &call).await;
        assert_eq!(out["error"], "schedule_thread_elsewhere", "{out}");
    }
    // Editing its timing while it is off gives it no next run.
    let edit = json!({"action": "update", "id": id.as_str(),
                      "schedule": {"type": "interval", "everyMs": 7200000}});
    let out = h.engine.call_tool("t3_schedule", &ctx("a"), &edit).await;
    assert_eq!(out["ok"], true, "{out}");
    assert!(out["schedule"]["nextRunAt"].is_null(), "{out}");
    let record = h.engine.schedule(&id).await.unwrap().unwrap();
    assert!(!record.enabled);
    assert_eq!(record.run_count, 0);
}

/// A profile synced from a computer where its provider is signed in, on one
/// where it is not: its threads, delegations and scheduled runs take this
/// computer's own default instead of failing, and carry no model of the
/// signed-out provider.
#[tokio::test]
async fn a_profile_on_a_signed_out_provider_falls_back_to_this_computers_default() {
    use crate::profiles::{ProfileOwner, parse_profile_slug};
    use ironclaw_product_contracts::profiles::ProfileSettings;

    let h = harness().await;
    let cli = Arc::new(FakeRuntime {
        name: Some("cli"),
        signed_out: true,
        ..FakeRuntime::default()
    });
    h.engine.register_runtime(cli.clone());
    let store = h.engine.store();
    let coder = parse_profile_slug("coder").unwrap();
    let settings = ProfileSettings {
        display_name: "Coder".into(),
        default_provider: Some("cli".into()),
        default_model: Some("m2".into()),
        ..ProfileSettings::default()
    };
    store
        .create_profile(&ProfileOwner::from(&scope()), &coder, &settings)
        .await
        .unwrap();
    assert_eq!(
        h.engine.signed_out_provider(&settings, &scope()).await,
        Some("cli".to_string())
    );

    let t = tid("t");
    h.engine.ensure_thread(&t, &scope(), None).await.unwrap();
    store.set_thread_profile(&t, &coder).await.unwrap();
    let profile = store.thread_profile(&t).await.unwrap().unwrap();
    assert!(!h.engine.bind_profile_runtime(&t, &profile).await.unwrap());
    let kept = store.thread(&t).await.unwrap().unwrap();
    assert_eq!(kept.runtime_id.as_str(), "fake");
    assert_eq!(kept.provider, None);
    assert_eq!(kept.model, None);
    // The person sees why: the route says so.
    let route = h.engine.route_view(&kept).await.unwrap();
    assert_eq!(
        route["note"], "Using this computer's default; cli is not signed in on this computer.",
        "{route}"
    );

    let p = tid("p");
    h.engine.ensure_thread(&p, &scope(), None).await.unwrap();
    let task = h
        .engine
        .delegate(
            &ctx("p"),
            serde_json::from_value(json!({"task": "x", "target": {"profile": "coder"}})).unwrap(),
        )
        .await
        .unwrap();
    let child = store
        .thread(&tid(task["childThreadId"].as_str().unwrap()))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(child.runtime_id.as_str(), "fake");
    assert_ne!(
        child.model.as_deref(),
        Some("m2"),
        "no model of a signed-out provider"
    );
    assert!(cli.starts_on(&child.thread_id).is_empty());
}
