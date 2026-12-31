use super::*;

#[test]
fn brief_paths_finds_absolute_and_home_paths() {
    let brief = "Read `/Users/me/Downloads/My Page.html` and ~/notes/a.md, \
                 then report. See (/tmp/x.txt). Not this: relative/a.md";
    let paths: Vec<String> = crate::delegation::brief_paths(brief)
        .into_iter()
        .map(|p| p.display().to_string())
        .collect();
    assert_eq!(
        paths,
        [
            "/Users/me/Downloads/My Page.html",
            "~/notes/a.md",
            "/tmp/x.txt"
        ]
    );
}

#[tokio::test]
async fn restart_cut_turns_continue_once_idle() {
    let h = harness().await;
    let a = tid("a");
    h.engine.ensure_thread(&a, &scope(), None).await.unwrap();
    h.engine
        .store()
        .set_turn_running(&a, Some("r1"), now_ms())
        .await
        .unwrap();
    let cut = TurnOutcome {
        cut_by_restart: true,
        ..TurnOutcome::ended(TurnEndStatus::Interrupted, None)
    };
    finish(&h.engine, &a, cut).await;
    h.engine.tick().await;
    assert_eq!(h.rt.starts_on(&a), vec![CONTINUE_PROMPT.to_string()]);
    h.engine.tick().await;
    assert_eq!(h.rt.starts_on(&a).len(), 1, "fires once");

    // Live work a dead engine instance left behind is a cut turn too.
    let b = tid("b");
    h.engine.ensure_thread(&b, &scope(), None).await.unwrap();
    h.engine
        .store()
        .put_live_work(&b, "old-instance", &json!({"run_id": "x"}))
        .await
        .unwrap();
    let fresh = open_engine(&h.db).await;
    fresh.register_runtime(h.rt.clone());
    fresh.tick().await;
    assert_eq!(h.rt.starts_on(&b), vec![CONTINUE_PROMPT.to_string()]);

    // A user message after the cut supersedes the continuation.
    let c = tid("c");
    h.engine.ensure_thread(&c, &scope(), None).await.unwrap();
    h.engine
        .store()
        .set_turn_running(&c, Some("r2"), now_ms() - 5_000)
        .await
        .unwrap();
    let cut = TurnOutcome {
        cut_by_restart: true,
        ..TurnOutcome::ended(TurnEndStatus::Interrupted, None)
    };
    h.engine
        .turn_finished(&c, Some("r2".into()), cut, now_ms() - 1_000)
        .await;
    h.engine.on_user_prompt(&c).await.unwrap();
    h.engine.tick().await;
    assert!(h.rt.starts_on(&c).is_empty());

    // One that asked the person something goes on with their answer.
    let d = tid("d");
    h.engine.ensure_thread(&d, &scope(), None).await.unwrap();
    let store = h.engine.store();
    store
        .set_turn_running(&d, Some("r4"), now_ms())
        .await
        .unwrap();
    let question = crate::cli_approvals::CliApprovalRecord {
        gate_ref: "gate:question-1".into(),
        thread_id: d.clone(),
        run_id: "r4".into(),
        tool_name: crate::cli_approvals::ASKED_BY.into(),
        body: None,
        requested_at: now_ms(),
        decision: None,
        reason: None,
        decided_at: None,
    };
    store.cli_approval_opened(&question).await.unwrap();
    let cut = TurnOutcome {
        cut_by_restart: true,
        ..TurnOutcome::ended(TurnEndStatus::Interrupted, None)
    };
    finish(&h.engine, &d, cut).await;
    h.engine.tick().await;
    assert!(h.rt.starts_on(&d).is_empty());

    // A clean quit is not a crash: reopening continues nothing and the
    // queue waits until the user presses Continue (releases the hold).
    let q = tid("q");
    h.engine.ensure_thread(&q, &scope(), None).await.unwrap();
    h.engine
        .store()
        .set_turn_running(&q, Some("r3"), now_ms())
        .await
        .unwrap();
    h.engine
        .store()
        .put_live_work(&q, &h.engine.instance_id, &json!({"run_id": "r3"}))
        .await
        .unwrap();
    assert_eq!(h.engine.prepare_for_shutdown().await.unwrap(), 1);
    let reopened = open_engine(&h.db).await;
    reopened.register_runtime(h.rt.clone());
    // A runtime that reclaims the cut run on boot is stopped, not followed.
    reopened.turn_started(&q, Some("r3".into()), now_ms()).await;
    assert_eq!(*h.rt.cancelled.lock().unwrap(), vec![q.clone()]);
    reopened.queue_add(&q, "later", Author::User).await.unwrap();
    let cut = TurnOutcome {
        cut_by_restart: true,
        ..TurnOutcome::ended(TurnEndStatus::Interrupted, None)
    };
    finish(&reopened, &q, cut).await;
    reopened.tick().await;
    reopened.tick().await;
    assert!(
        h.rt.starts_on(&q).is_empty(),
        "quit work never auto-continues"
    );
    reopened.queue_hold(&q, false).await.unwrap();
    reopened.tick().await;
    assert_eq!(
        h.rt.starts_on(&q),
        vec![CONTINUE_PROMPT.to_string()],
        "Continue resumes the cut turn before the queue drains"
    );
}

/// A runtime that takes up its own runs again may finish the one a clean quit
/// cut before anybody could stop it. Then nothing is interrupted: no Continue
/// is asked for, and whoever handed the work over gets its result.
#[tokio::test]
async fn a_cut_turn_that_finishes_anyway_is_done() {
    let h = harness().await;
    let task = json!({"task": "measure the hedges"});
    let task = h
        .engine
        .delegate(&ctx("p"), serde_json::from_value(task).unwrap())
        .await
        .unwrap();
    let (id, child) = (
        task["taskId"].as_str().unwrap(),
        tid(task["childThreadId"].as_str().unwrap()),
    );
    let run = Some("r9".to_string());
    h.engine.turn_started(&child, run.clone(), now_ms()).await;
    assert_eq!(h.engine.prepare_for_shutdown().await.unwrap(), 1);
    let hold = h.engine.store().hold(&child).await.unwrap();
    assert_eq!(hold, Some(HoldReason::Interrupted));

    let reopened = open_engine(&h.db).await;
    reopened.register_runtime(h.rt.clone());
    // Another run's end says nothing about the one that was cut.
    let ended = || TurnOutcome::ended(TurnEndStatus::Completed, None);
    reopened
        .turn_finished(&child, Some("older".into()), ended(), now_ms())
        .await;
    assert_eq!(reopened.store().hold(&child).await.unwrap(), hold);
    reopened
        .store()
        .set_turn_running(&child, Some("r9"), now_ms())
        .await
        .unwrap();
    reopened.turn_finished(&child, run, ended(), now_ms()).await;
    assert_eq!(reopened.store().hold(&child).await.unwrap(), None);
    assert_eq!(task_status(&reopened, id).await, TaskStatus::Completed);
}

/// A question asked before a clean quit (every update is one) is answered
/// after it: the parked run is not cut, so nothing says it was interrupted
/// and its resumption is followed instead of stopped.
#[tokio::test]
async fn a_turn_that_waits_on_the_person_is_not_interrupted_by_a_quit() {
    let h = harness().await;
    let q = tid("q");
    h.engine.ensure_thread(&q, &scope(), None).await.unwrap();
    let store = h.engine.store();
    store
        .set_turn_running(&q, Some("r1"), now_ms())
        .await
        .unwrap();
    store
        .put_live_work(&q, &h.engine.instance_id, &json!({"run_id": "r1"}))
        .await
        .unwrap();
    store
        .set_awaiting(
            &q,
            Some("r1"),
            crate::inbox::AwaitingKind::Question,
            now_ms(),
        )
        .await
        .unwrap();
    assert_eq!(h.engine.prepare_for_shutdown().await.unwrap(), 0);
    assert_eq!(store.hold(&q).await.unwrap(), None);

    let reopened = open_engine(&h.db).await;
    reopened.register_runtime(h.rt.clone());
    reopened.turn_started(&q, Some("r1".into()), now_ms()).await;
    assert!(h.rt.cancelled.lock().unwrap().is_empty());
}

#[tokio::test]
async fn usage_limit_parks_task_and_resumes_after_reset() {
    let h = harness().await;
    h.engine
        .store()
        .set_settings(&json!({"usage_limit_grace_ms": 0}))
        .await
        .unwrap();
    let task = h
        .engine
        .delegate(
            &ctx("p"),
            serde_json::from_value(json!({"task": "long job"})).unwrap(),
        )
        .await
        .unwrap();
    let child = tid(task["childThreadId"].as_str().unwrap());
    // Far enough that a slow computer gets to the check before it.
    let reset = now_ms() + 3_000;
    let limited = TurnOutcome {
        usage_limit_resets_at: Some(reset),
        usage: Some(TurnUsage {
            input_tokens: 10,
            output_tokens: 5,
            ..Default::default()
        }),
        ..TurnOutcome::ended(TurnEndStatus::Failed, Some("usage limit".into()))
    };
    finish(&h.engine, &child, limited).await;
    let id = task["taskId"].as_str().unwrap();
    assert_eq!(task_status(&h.engine, id).await, TaskStatus::Waiting);
    let status = json!({"action": "status", "task_id": id});
    let parked = h.engine.call_tool("t3_task", &ctx("p"), &status).await;
    let next = parked["next"].as_str().unwrap_or_default();
    assert!(
        next.contains("usage limit") && next.contains("resumes by itself"),
        "a parked task says it resumes on its own: {parked}"
    );
    h.engine
        .store()
        .set_settings(&json!({"resume_on_usage_limit": false}))
        .await
        .unwrap();
    let stuck = h.engine.call_tool("t3_task", &ctx("p"), &status).await;
    let next = stuck["next"].as_str().unwrap_or_default();
    assert!(
        next.contains("will not resume by itself") && !next.contains("wakes this thread"),
        "with resume off nothing will wake the parent: {stuck}"
    );
    h.engine
        .store()
        .set_settings(&json!({"resume_on_usage_limit": true}))
        .await
        .unwrap();
    h.engine.tick().await;
    assert_eq!(
        h.rt.starts_on(&child).len(),
        1,
        "no resume before the reset"
    );
    let left = u64::try_from(reset - now_ms()).unwrap_or_default();
    tokio::time::sleep(std::time::Duration::from_millis(left + 100)).await;
    h.engine.tick().await;
    assert_eq!(
        h.rt.starts_on(&child).last().map(String::as_str),
        Some(CONTINUE_PROMPT)
    );
    assert_eq!(task_status(&h.engine, id).await, TaskStatus::Running);
    let t = h
        .engine
        .store()
        .task(&TaskId::new(id).unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(t.usage.unwrap().input_tokens, 10);
}

/// The provider still refuses right after the reset it named: the resume is
/// tried again after 2, 5 and 15 minutes, then the thread waits for the
/// person. A message of theirs ends it at once.
#[tokio::test]
async fn a_resume_refused_after_the_reset_is_tried_again_a_few_times() {
    let h = harness().await;
    let store = h.engine.store();
    store
        .set_settings(&json!({"usage_limit_grace_ms": 0}))
        .await
        .unwrap();
    let t = tid("t");
    h.engine.ensure_thread(&t, &scope(), None).await.unwrap();
    let limited = |resets_at| TurnOutcome {
        usage_limit_resets_at: resets_at,
        ..TurnOutcome::ended(
            TurnEndStatus::Failed,
            Some("usage_limit: the plan limit is reached".into()),
        )
    };
    // A limit nobody named a reset for arms nothing.
    finish(&h.engine, &t, limited(None)).await;
    assert!(store.recoveries_for(&t).await.unwrap().is_empty());

    finish(&h.engine, &t, limited(Some(now_ms()))).await;
    for (n, minutes) in [2, 5, 15].into_iter().enumerate() {
        h.engine.tick().await;
        assert_eq!(h.rt.starts_on(&t).len(), n + 1);
        // The next turn is refused too, its reset an hour gone by now.
        finish(&h.engine, &t, limited(Some(now_ms() - 3_600_000))).await;
        let armed = store
            .armed_recovery(&t, RecoveryKind::UsageLimit)
            .await
            .unwrap()
            .unwrap();
        let wait = armed.reset_at - armed.created_at;
        assert_eq!(wait, minutes * 60_000);
        h.engine.tick().await;
        assert_eq!(
            h.rt.starts_on(&t).len(),
            n + 1,
            "not before the wait is over"
        );
        store
            .exec(
                "UPDATE orch_recoveries SET reset_at = ?1 WHERE id = ?2",
                vec![now_ms().into(), armed.id.as_str().to_string().into()],
            )
            .await
            .unwrap();
    }
    h.engine.tick().await;
    finish(&h.engine, &t, limited(None)).await;
    let armed = store.armed_recovery(&t, RecoveryKind::UsageLimit).await;
    assert!(armed.unwrap().is_none(), "it stops after the third");
}

#[tokio::test]
async fn fork_hands_off_context_and_merge_back_sends_the_delta() {
    let h = harness().await;
    let src = tid("src");
    h.engine.ensure_thread(&src, &scope(), None).await.unwrap();
    h.rt.history.lock().unwrap().insert(
        src.clone(),
        vec![
            msg(HistoryRole::User, "plan it"),
            msg(HistoryRole::Assistant, "the plan"),
        ],
    );
    let source = h.engine.store().thread(&src).await.unwrap().unwrap();
    let fork = h
        .engine
        .fork(&ctx("src"), &source, None, None, None, Author::User)
        .await
        .unwrap();
    assert_eq!(fork["strategy"], "portable_context");
    let fork_id = tid(fork["forkThreadId"].as_str().unwrap());
    // Nothing runs in the fork until the person sends a message there.
    h.engine.tick().await;
    assert!(h.rt.starts_on(&fork_id).is_empty());
    let context = h
        .engine
        .take_next_message_context(&fork_id)
        .await
        .unwrap()
        .unwrap();
    assert!(context.contains("the plan"));
    assert!(
        h.engine
            .take_next_message_context(&fork_id)
            .await
            .unwrap()
            .is_none()
    );
    h.rt.history.lock().unwrap().insert(
        fork_id.clone(),
        vec![
            msg(HistoryRole::User, &format!("{context}\n\n---\n\ntry B")),
            msg(HistoryRole::Assistant, "B works"),
        ],
    );
    let fork_row = h.engine.store().thread(&fork_id).await.unwrap().unwrap();
    let merge = h
        .engine
        .merge_back(&ctx("src"), &fork_row, None, None, None, Author::User)
        .await
        .unwrap();
    assert_eq!(merge["targetThreadId"], "src");
    h.engine.tick().await;
    let merged = h.rt.starts_on(&src);
    assert_eq!(merged.len(), 1);
    assert!(merged[0].contains("try B") && merged[0].contains("B works"));
    assert!(!merged[0].contains("the plan"));
}

/// A question beside a task: the side chat brings along what the task did
/// since, once, is told on each turn that it only answers, and its agent
/// cannot send the task anything.
#[tokio::test]
async fn a_side_chat_keeps_up_with_its_task_and_leaves_it_alone() {
    let h = harness().await;
    let src = tid("src");
    h.engine.ensure_thread(&src, &scope(), None).await.unwrap();
    let mut said = vec![
        msg(HistoryRole::User, "plan it"),
        msg(HistoryRole::Assistant, "the plan"),
    ];
    let tell = |said: &[crate::runtime::HistoryMessage]| {
        let mut history = h.rt.history.lock().unwrap();
        history.insert(src.clone(), said.to_vec());
    };
    tell(&said);
    let store = h.engine.store();
    let source = store.thread(&src).await.unwrap().unwrap();
    let fork = h
        .engine
        .fork(
            &ctx("src"),
            &source,
            None,
            Some("Side chat"),
            None,
            Author::User,
        )
        .await
        .unwrap();
    let chat = tid(fork["forkThreadId"].as_str().unwrap());
    let owner = crate::profiles::ProfileOwner::from(&scope());
    store
        .inbox_set_side_chat(&owner, &chat, Some(&src), now_ms())
        .await
        .unwrap();

    let take = async || h.engine.take_next_message_context(&chat).await.unwrap();
    assert!(take().await.unwrap().contains("the plan"));
    assert_eq!(take().await, None, "nothing happened since");
    said.push(msg(HistoryRole::Assistant, "step one is done"));
    tell(&said);
    let news = take().await.unwrap();
    assert!(news.contains("step one is done") && !news.contains("the plan"));
    // Hidden again wherever the person's message is shown.
    let sent = format!("{news}{}why?", crate::handoff::HANDOFF_SEP);
    assert_eq!(crate::handoff::strip_context(&sent), Some("why?"));
    assert_eq!(take().await, None);

    let note = h.engine.side_chat_note(&chat).await.unwrap();
    assert!(
        note.contains("Change nothing") && !note.contains('{'),
        "{note}"
    );
    assert_eq!(h.engine.side_chat_note(&src).await, None);
    let from = ctx(chat.as_str());
    let refused = h
        .engine
        .send(&from, &src, "do B instead", SendMode::Auto)
        .await
        .unwrap_err();
    assert_eq!(refused.code(), "side_chat");
    assert!(h.rt.starts_on(&src).is_empty());
}

#[tokio::test]
async fn legacy_threads_import_once() {
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(
        libsql::Builder::new_local(dir.path().join("l.db"))
            .build()
            .await
            .unwrap(),
    );
    let conn = db.connect().unwrap();
    conn.execute_batch(
        "CREATE TABLE root_filesystem_entries (path TEXT PRIMARY KEY, contents BLOB, is_dir INTEGER DEFAULT 0, kind TEXT);
         INSERT INTO root_filesystem_entries VALUES ('/x/thread.json', CAST('{\"scope\":{\"tenant_id\":\"t1\",\"agent_id\":\"ag\",\"owner_user_id\":\"u1\"},\"thread_id\":\"old-1\",\"title\":\"Hello\",\"created_at\":\"2026-10-22T21:44:54.063018Z\",\"updated_at\":\"2026-10-22T21:44:54.063018Z\"}' AS BLOB), 0, 'session_thread');",
    )
    .await
    .unwrap();
    let rt = Arc::new(ironclaw_libsql_runtime::LibSqlRuntime::new(Arc::clone(&db)).unwrap());
    let store = Store::new(rt);
    let id = RuntimeId::new("ironclaw").unwrap();
    assert_eq!(store.migrate(&id).await.unwrap(), 1);
    // A legacy row written after the import is not picked up: the second run is a no-op.
    conn.execute_batch(
        "INSERT INTO root_filesystem_entries VALUES ('/y/thread.json', CAST('{\"scope\":{\"tenant_id\":\"t1\",\"owner_user_id\":\"u1\"},\"thread_id\":\"old-2\",\"created_at\":\"2026-10-22T21:44:54Z\",\"updated_at\":\"2026-10-22T21:44:54Z\"}' AS BLOB), 0, 'session_thread');",
    )
    .await
    .unwrap();
    assert_eq!(store.migrate(&id).await.unwrap(), 0);
    assert!(store.thread(&tid("old-2")).await.unwrap().is_none());
    assert_eq!(
        store
            .meta("legacy_threads_imported_v1")
            .await
            .unwrap()
            .as_deref(),
        Some("1")
    );
    let t = store.thread(&tid("old-1")).await.unwrap().unwrap();
    assert_eq!(t.title.as_deref(), Some("Hello"));
    assert_eq!(t.scope.user_id.as_str(), "u1");
    assert!(t.created_at > 1_700_000_000_000);
    assert!(t.profile_id.is_none());
    assert_eq!(t.runtime_id.as_str(), "ironclaw");
    // The import created the owner's default profile; the thread resolves to it.
    let profile = store.thread_profile(&tid("old-1")).await.unwrap().unwrap();
    assert!(profile.is_default());
    // The transcript source is untouched.
    let mut rows = conn
        .query("SELECT COUNT(*) FROM root_filesystem_entries", ())
        .await
        .unwrap();
    let count: i64 = rows.next().await.unwrap().unwrap().get(0).unwrap();
    assert_eq!(count, 2);
}

#[tokio::test]
async fn a_profile_keeps_its_section_and_rejects_a_blank_one() {
    use crate::profiles::{ProfileOwner, parse_profile_slug};
    use ironclaw_product_contracts::profiles::ProfileSettings;

    let h = harness().await;
    let store = h.engine.store();
    let owner = ProfileOwner::from(&scope());
    let id = parse_profile_slug("thesis").unwrap();
    let settings = |section: Option<&str>| ProfileSettings {
        display_name: "Thesis".into(),
        section: section.map(str::to_string),
        ..ProfileSettings::default()
    };
    store
        .create_profile(&owner, &id, &settings(Some("School")))
        .await
        .unwrap();
    let saved = store.profile(&owner, &id, false).await.unwrap().unwrap();
    assert_eq!(saved.settings.section.as_deref(), Some("School"));
    for bad in ["", "  ", " Work", &"x".repeat(41)] {
        let err = store
            .update_profile(&owner, &id, &settings(Some(bad)))
            .await
            .unwrap_err();
        assert_eq!(err.code(), "invalid_request", "{bad:?}");
    }
    store
        .update_profile(&owner, &id, &settings(None))
        .await
        .unwrap();
    let cleared = store.profile(&owner, &id, false).await.unwrap().unwrap();
    assert_eq!(cleared.settings.section, None);
}

#[tokio::test]
async fn a_fresh_profile_never_takes_an_archived_id() {
    use crate::profiles::{ProfileOwner, parse_profile_slug};
    use ironclaw_product_contracts::profiles::ProfileSettings;

    let h = harness().await;
    let store = h.engine.store();
    let owner = ProfileOwner::from(&scope());
    let settings = ProfileSettings {
        display_name: "Spare".into(),
        ..ProfileSettings::default()
    };
    // An archived id: a fresh create is refused (it would hand the old
    // profile's threads new settings); a plain create brings it back.
    let spare = parse_profile_slug("spare").unwrap();
    store
        .create_profile(&owner, &spare, &settings)
        .await
        .unwrap();
    store.archive_profile(&owner, &spare).await.unwrap();
    let fresh = store.create_new_profile(&owner, &spare, &settings).await;
    assert_eq!(fresh.unwrap_err().code(), "profile_exists");
    let new_id = parse_profile_slug("brand-new").unwrap();
    store
        .create_new_profile(&owner, &new_id, &settings)
        .await
        .unwrap();
    store
        .create_profile(&owner, &spare, &settings)
        .await
        .expect("a plain create revives the archived profile");
}

#[tokio::test]
async fn profiles_own_threads_for_life_and_steer_delegation() {
    use crate::profiles::{ProfileOwner, parse_profile_slug};
    use ironclaw_product_contracts::profiles::ProfileSettings;

    let h = harness().await;
    let store = h.engine.store();
    let owner = ProfileOwner::from(&scope());
    let work = parse_profile_slug("work").unwrap();
    let settings = ProfileSettings {
        display_name: "Work".into(),
        soul: "be terse".into(),
        ..ProfileSettings::default()
    };
    store
        .create_profile(&owner, &work, &settings)
        .await
        .unwrap();
    let dup = store.create_profile(&owner, &work, &settings).await;
    assert_eq!(dup.unwrap_err().code(), "profile_exists");

    // A thread keeps its first profile; one without a profile runs as default.
    let (a, b) = (tid("a"), tid("b"));
    h.engine.ensure_thread(&a, &scope(), None).await.unwrap();
    h.engine.ensure_thread(&b, &scope(), None).await.unwrap();
    assert!(store.set_thread_profile(&a, &work).await.unwrap());
    let default = parse_profile_slug("default").unwrap();
    assert!(!store.set_thread_profile(&a, &default).await.unwrap());
    let soul = store
        .thread_profile(&a)
        .await
        .unwrap()
        .unwrap()
        .settings
        .soul;
    assert_eq!(soul, "be terse");

    // Last use orders the picker.
    h.engine.on_user_prompt(&a).await.unwrap();
    let list = store.profiles(&owner).await.unwrap();
    assert_eq!(list[0].profile_id, work);
    assert_eq!(list.len(), 2);
    let b_profile = store.thread_profile(&b).await.unwrap().unwrap();
    assert!(
        b_profile.is_default(),
        "a thread without a profile runs as default"
    );

    // Children inherit the parent's profile unless the target names another.
    let p = tid("p");
    h.engine.ensure_thread(&p, &scope(), None).await.unwrap();
    store.set_thread_profile(&p, &work).await.unwrap();
    let inherit = h
        .engine
        .delegate(
            &ctx("p"),
            serde_json::from_value(json!({"task": "x"})).unwrap(),
        )
        .await
        .unwrap();
    let child = tid(inherit["childThreadId"].as_str().unwrap());
    let child_profile = store.thread(&child).await.unwrap().unwrap().profile_id;
    assert_eq!(child_profile, Some(work.clone()));
    // Nova is there, but not for another agent to put to work.
    store.ensure_nova_profile(&owner).await.unwrap();
    for name in ["nope", "nova"] {
        let unknown = h
            .engine
            .delegate(
                &ctx("p"),
                serde_json::from_value(json!({"task": "y", "target": {"profile": name}})).unwrap(),
            )
            .await
            .unwrap_err();
        assert_eq!(unknown.code(), "profile_unavailable", "{name}");
    }

    // Archiving hides the profile; its threads still resolve it.
    store.archive_profile(&owner, &work).await.unwrap();
    assert_eq!(store.profiles(&owner).await.unwrap().len(), 1);
    assert!(store.thread_profile(&a).await.unwrap().is_some());
    let protected = store.archive_profile(&owner, &default).await.unwrap_err();
    assert_eq!(protected.code(), "profile_protected");
}

/// Reading profiles is what the app does most, so it must not queue behind
/// a turn's writes: only the read that finds no default profile writes one.
#[tokio::test]
async fn profile_reads_do_not_wait_for_a_writer() {
    use crate::profiles::ProfileOwner;

    let h = harness().await;
    let store = h.engine.store();
    let owner = ProfileOwner::from(&scope());

    // Nobody has a profile yet: every first reader sees the one default.
    let first = tokio::join!(
        store.profiles(&owner),
        store.profiles(&owner),
        store.ensure_default_profile(&owner),
        store.list_profiles_for_sync(&owner),
    );
    assert_eq!(first.0.unwrap().len(), 1);
    assert_eq!(first.1.unwrap().len(), 1);
    first.2.unwrap();
    assert_eq!(first.3.unwrap().len(), 1);
    let nova = store.ensure_nova_profile(&owner).await.unwrap();

    let writer = h.db.connect().unwrap();
    writer.execute("BEGIN IMMEDIATE", ()).await.unwrap();
    // A read that wants the writer fails here once its busy timeout is over.
    assert_eq!(store.profiles(&owner).await.unwrap().len(), 1);
    store.ensure_default_profile(&owner).await.unwrap();
    assert_eq!(store.list_profiles_for_sync(&owner).await.unwrap().len(), 2);
    assert_eq!(store.ensure_nova_profile(&owner).await.unwrap(), nova);
    writer.execute("ROLLBACK", ()).await.unwrap();
}

/// Last use and thread count of every profile come from one walk over the
/// person's threads, however many profiles there are.
#[tokio::test]
async fn profiles_count_their_threads_in_one_walk() {
    use crate::profiles::{ProfileOwner, profile_select};
    use ironclaw_product_contracts::profiles::ProfileSettings;

    let h = harness().await;
    let store = h.engine.store();
    let owner = ProfileOwner::from(&scope());
    let named = |name: &str| ProfileSettings {
        display_name: name.into(),
        ..ProfileSettings::default()
    };
    for name in ["work", "unused"] {
        let id = ProfileId::new(name).unwrap();
        let made = store.create_profile(&owner, &id, &named(name)).await;
        made.unwrap();
    }
    // (thread, user, profile, last user activity, created)
    for (thread, user, profile, last_user, created) in [
        ("w1", "u1", Some("work"), Some(50), 1),
        ("w2", "u1", Some("work"), None, 70),
        ("d1", "u1", None, Some(20), 2),
        ("d2", "u1", Some("default"), None, 30),
        ("x1", "someone-else", Some("work"), Some(900), 900),
        ("x2", "someone-else", None, Some(900), 900),
    ] {
        let mut record = ThreadRecord::new(tid(thread), scope(), RuntimeId::new("fake").unwrap());
        record.scope.user_id = UserId::new(user).unwrap();
        record.profile_id = profile.map(|p| ProfileId::new(p).unwrap());
        record.last_user_at = last_user;
        record.created_at = created;
        store.ensure_thread(&record).await.unwrap();
    }
    let list = store.profiles(&owner).await.unwrap();
    let seen: Vec<_> = list
        .iter()
        .map(|p| (p.profile_id.as_str(), p.last_used_at, p.thread_count))
        .collect();
    assert_eq!(
        seen,
        [
            ("work", Some(70), 2),
            ("default", Some(30), 2),
            ("unused", None, 0)
        ]
    );
    for listed in &list {
        let one = store.profile(&owner, &listed.profile_id, false).await;
        assert_eq!(one.unwrap().as_ref(), Some(listed));
    }

    let conn = h.db.connect().unwrap();
    for one in [false, true] {
        let sql = format!("EXPLAIN QUERY PLAN {}", profile_select(one));
        let params = ["t1", "u1", "work"][..if one { 3 } else { 2 }].to_vec();
        let mut rows = conn.query(&sql, params).await.unwrap();
        let mut plan = Vec::new();
        while let Some(row) = rows.next().await.unwrap() {
            plan.push(row.get::<String>(3).unwrap());
        }
        let walks = plan.iter().filter(|l| l.contains("orch_threads")).count();
        assert_eq!(walks, 1, "{plan:?}");
        assert!(!plan.iter().any(|l| l.contains("CORRELATED")), "{plan:?}");
    }
}

#[tokio::test]
async fn peer_operate_subagent_inherits_default_profile_full_access() {
    use crate::peer::LinkOrigin;
    use crate::profiles::ProfileOwner;
    use ironclaw_product_contracts::environment_access::PeerLinkAccess;
    use ironclaw_product_contracts::profiles::{ApprovalMode, ProfileSettings};

    let h = harness().await;
    let store = h.engine.store();
    let owner = ProfileOwner::from(&scope());
    let default = ProfileId::new("default").unwrap();
    store.ensure_default_profile(&owner).await.unwrap();
    store
        .update_profile(
            &owner,
            &default,
            &ProfileSettings {
                display_name: "Default".into(),
                approval_mode: Some(ApprovalMode::FullAccess),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    // Operate-linked child thread honors Default profile's FullAccess directly.
    let op_thread = tid("peer-op-child");
    h.engine
        .ensure_thread(&op_thread, &scope(), None)
        .await
        .unwrap();
    store
        .put_link_origin(
            &op_thread,
            &LinkOrigin {
                device_id: "dev-fedora".into(),
                label: "fedora".into(),
                access: PeerLinkAccess::Operate,
                caller_key: Some("caller-1".into()),
            },
        )
        .await
        .unwrap();
    assert!(store.thread_full_access(&op_thread).await);
    assert_eq!(
        store
            .thread_profile(&op_thread)
            .await
            .unwrap()
            .unwrap()
            .settings
            .approval_mode,
        Some(ApprovalMode::FullAccess)
    );

    // Read-only peer link still clamps to AskFirst.
    let ro_thread = tid("peer-ro-child");
    h.engine
        .ensure_thread(&ro_thread, &scope(), None)
        .await
        .unwrap();
    store
        .put_link_origin(
            &ro_thread,
            &LinkOrigin {
                device_id: "dev-guest".into(),
                label: "guest".into(),
                access: PeerLinkAccess::ReadOnly,
                caller_key: Some("caller-2".into()),
            },
        )
        .await
        .unwrap();
    assert!(!store.thread_full_access(&ro_thread).await);
    assert_eq!(
        store
            .thread_profile(&ro_thread)
            .await
            .unwrap()
            .unwrap()
            .settings
            .approval_mode,
        Some(ApprovalMode::AskFirst)
    );

    // Explicit AskFirst profile is still respected on Operate links.
    let guarded = ProfileId::new("guarded").unwrap();
    store
        .create_profile(
            &owner,
            &guarded,
            &ProfileSettings {
                display_name: "Guarded".into(),
                approval_mode: Some(ApprovalMode::AskFirst),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let guarded_thread = tid("peer-guarded-child");
    h.engine
        .ensure_thread(&guarded_thread, &scope(), None)
        .await
        .unwrap();
    store
        .set_thread_profile(&guarded_thread, &guarded)
        .await
        .unwrap();
    store
        .put_link_origin(
            &guarded_thread,
            &LinkOrigin {
                device_id: "dev-fedora".into(),
                label: "fedora".into(),
                access: PeerLinkAccess::Operate,
                caller_key: Some("caller-3".into()),
            },
        )
        .await
        .unwrap();
    assert!(!store.thread_full_access(&guarded_thread).await);
}

#[tokio::test]
async fn a_message_brings_a_settled_or_snoozed_thread_back() {
    use crate::inbox::classify;
    use crate::profiles::ProfileOwner;
    use ironclaw_product_contracts::inbox::{InboxAction, InboxState, InboxStatus};

    let h = harness().await;
    let owner = ProfileOwner::from(&scope());
    let section = |thread: ThreadId| {
        let h = &h;
        let owner = owner.clone();
        async move {
            let threads = h.engine.store().inbox_threads(&owner).await.unwrap();
            let facts = &threads
                .iter()
                .find(|t| t.thread_id == thread)
                .unwrap()
                .facts;
            let records = h.engine.store().inbox_records(&owner).await.unwrap();
            let epoch = h.engine.store().inbox_epoch().await.unwrap();
            classify(facts, records.get(thread.as_str()), epoch, now_ms())
        }
    };
    let park = |thread: ThreadId, action: InboxAction, until: Option<Millis>| {
        let h = &h;
        let owner = owner.clone();
        async move {
            h.engine
                .store()
                .inbox_mark(&owner, &thread, action, until, now_ms())
                .await
                .unwrap();
        }
    };

    for (name, action, until) in [
        ("settled", InboxAction::Settle, None),
        ("snoozed", InboxAction::Snooze, Some(now_ms() + 3_600_000)),
    ] {
        let t = tid(name);
        h.engine.ensure_thread(&t, &scope(), None).await.unwrap();
        park(t.clone(), action, until).await;
        let parked = section(t.clone()).await.0;
        assert_ne!(parked, InboxState::Inbox, "{name}");

        // Releasing a Stop hold alone (a submit not yet taken) keeps it
        // where it is.
        h.engine.on_user_prompt(&t).await.unwrap();
        assert_eq!(section(t.clone()).await.0, parked, "{name}");

        // The person's message is taken: Working while the turn runs...
        let record = h.engine.store().thread(&t).await.unwrap().unwrap();
        let first = h
            .engine
            .user_turn_once(&record, "go on", Some("act"))
            .await
            .unwrap();
        assert_eq!(
            section(t.clone()).await,
            (InboxState::Working, Some(InboxStatus::Working)),
            "{name}"
        );

        // ...and back in the inbox, Done, when it ends.
        finish(
            &h.engine,
            &t,
            TurnOutcome::ended(TurnEndStatus::Completed, None),
        )
        .await;
        assert_eq!(
            section(t.clone()).await,
            (InboxState::Inbox, Some(InboxStatus::Done)),
            "{name}"
        );

        // Parked again, a retry of that same submit leaves it parked.
        park(t.clone(), action, until).await;
        let record = h.engine.store().thread(&t).await.unwrap().unwrap();
        let again = h
            .engine
            .user_turn_once(&record, "go on", Some("act"))
            .await
            .unwrap();
        assert_eq!(first, again, "{name}");
        assert_eq!(section(t.clone()).await.0, parked, "{name}: a replay");
    }

    // A pin survives a message.
    let p = tid("pinned");
    h.engine.ensure_thread(&p, &scope(), None).await.unwrap();
    park(p.clone(), InboxAction::Pin, None).await;
    let record = h.engine.store().thread(&p).await.unwrap().unwrap();
    h.engine.user_turn(&record, "hi").await.unwrap();
    assert_eq!(section(p).await.0, InboxState::Pinned);
}

/// Follow-ups queued behind a turn that hit the usage limit stay queued
/// while the resume is armed (no failing turns, the resume not
/// superseded); the resume runs first and the queue drains behind it.
#[tokio::test]
async fn a_usage_limit_holds_the_queue_for_its_resume() {
    let h = harness().await;
    h.engine
        .store()
        .set_settings(&json!({"usage_limit_grace_ms": 0}))
        .await
        .unwrap();
    let a = tid("a");
    h.engine.ensure_thread(&a, &scope(), None).await.unwrap();
    h.engine
        .store()
        .set_turn_running(&a, Some("r0"), now_ms())
        .await
        .unwrap();
    h.engine.queue_add(&a, "one", Author::User).await.unwrap();
    h.engine.queue_add(&a, "two", Author::User).await.unwrap();
    // Room for a slow machine to reach the first tick before the reset.
    let limited = TurnOutcome {
        usage_limit_resets_at: Some(now_ms() + 3_000),
        ..TurnOutcome::ended(TurnEndStatus::Failed, Some("usage limit".into()))
    };
    finish(&h.engine, &a, limited).await;
    h.engine.tick().await;
    assert!(
        h.rt.starts_on(&a).is_empty(),
        "the queue drained into a limited thread"
    );
    tokio::time::sleep(std::time::Duration::from_millis(3_100)).await;
    h.engine.tick().await;
    assert_eq!(h.rt.starts_on(&a), vec![CONTINUE_PROMPT.to_string()]);
    finish(&h.engine, &a, TurnOutcome::completed(None)).await;
    h.engine.tick().await;
    assert_eq!(
        h.rt.starts_on(&a),
        vec![CONTINUE_PROMPT.to_string(), "one".to_string()]
    );

    // The person sends a message before the reset (switched account,
    // upgraded): the resume is superseded, so the queue drains behind it
    // now, not hours later at the reset.
    let b = tid("b");
    h.engine.ensure_thread(&b, &scope(), None).await.unwrap();
    h.engine
        .store()
        .set_turn_running(&b, Some("r0"), now_ms())
        .await
        .unwrap();
    h.engine.queue_add(&b, "one", Author::User).await.unwrap();
    let limited = TurnOutcome {
        usage_limit_resets_at: Some(now_ms() + 3_600_000),
        ..TurnOutcome::ended(TurnEndStatus::Failed, Some("usage limit".into()))
    };
    finish(&h.engine, &b, limited).await;
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    let record = h.engine.store().thread(&b).await.unwrap().unwrap();
    h.engine.user_turn(&record, "manual").await.unwrap();
    finish(&h.engine, &b, TurnOutcome::completed(None)).await;
    h.engine.tick().await;
    assert_eq!(
        h.rt.starts_on(&b),
        vec!["manual".to_string(), "one".to_string()]
    );
}
