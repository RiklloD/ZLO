use super::*;

#[tokio::test]
async fn room_lifecycle_list_read_exclusion_and_reply_routing() {
    let h = harness().await;
    let s = scope();

    let draft_a = tid("draft-a");
    let draft_b = tid("draft-b");
    let lead = tid("room-lead");
    h.engine.ensure_thread(&draft_a, &s, None).await.unwrap();
    h.engine.ensure_thread(&draft_b, &s, None).await.unwrap();
    h.engine.ensure_thread(&lead, &s, None).await.unwrap();
    h.engine
        .store()
        .exec(
            "UPDATE orch_threads SET title = ?1 WHERE thread_id = ?2",
            vec!["Draft A".into(), draft_a.as_str().into()],
        )
        .await
        .unwrap();
    h.engine
        .store()
        .exec(
            "UPDATE orch_threads SET title = ?1 WHERE thread_id = ?2",
            vec!["Draft B".into(), draft_b.as_str().into()],
        )
        .await
        .unwrap();

    // Seed transcript history for Draft A and Draft B.
    {
        let mut hist = h.rt.history.lock().unwrap();
        hist.insert(
            draft_a.clone(),
            vec![
                msg(HistoryRole::User, "write hero copy"),
                msg(HistoryRole::Assistant, "Hero copy: Build faster with ZLO."),
            ],
        );
        hist.insert(
            draft_b.clone(),
            vec![
                msg(HistoryRole::User, "private notes"),
                msg(HistoryRole::Assistant, "Private scratchpad content."),
            ],
        );
    }

    // Create a room and attach both drafts; lead stays dormant until bound.
    let room = h
        .engine
        .room_create(&s, Some("Landing drafts"))
        .await
        .unwrap();
    assert_eq!(room.lead_state, "dormant");
    assert!(room.lead_thread_id.is_none());

    h.engine
        .room_attach_thread(&room.room_id, &draft_a, &s)
        .await
        .unwrap();
    h.engine
        .room_attach_thread(&room.room_id, &draft_b, &s)
        .await
        .unwrap();
    // Exclude draft B from the Main Bot.
    let detail = h
        .engine
        .room_update_draft(&room.room_id, &draft_b, &s, Some(true), None)
        .await
        .unwrap();
    assert_eq!(detail.draft_count, 2);
    assert!(detail.drafts[1].bot_excluded);

    // Bind Main Bot thread.
    let bound = h
        .engine
        .room_bind_lead(&room.room_id, &lead, &s)
        .await
        .unwrap();
    assert_eq!(bound.lead_thread_id.as_ref(), Some(&lead));
    assert_eq!(bound.lead_state, "idle");

    let lead_ctx = ctx("room-lead");

    // 1. t3_thread(action="list") returns only non-excluded drafts with preview.
    let listed = h
        .engine
        .call_tool("t3_thread", &lead_ctx, &json!({ "action": "list" }))
        .await;
    assert_eq!(listed["ok"], true, "{listed}");
    let threads = listed["threads"].as_array().unwrap();
    assert_eq!(
        threads.len(),
        1,
        "excluded draft B must not appear: {listed}"
    );
    assert_eq!(threads[0]["threadId"], draft_a.as_str());
    assert!(
        threads[0]["lastMessagePreview"]
            .as_str()
            .unwrap()
            .contains("Hero copy")
    );

    // 2. t3_thread(action="read") reads draft A, refuses excluded draft B.
    let read_a = h
        .engine
        .call_tool(
            "t3_thread",
            &lead_ctx,
            &json!({ "action": "read", "thread": draft_a.as_str(), "limit": 5 }),
        )
        .await;
    assert_eq!(read_a["ok"], true, "{read_a}");
    assert_eq!(read_a["returnedMessages"], 2);

    let read_b = h
        .engine
        .call_tool(
            "t3_thread",
            &lead_ctx,
            &json!({ "action": "read", "thread": draft_b.as_str() }),
        )
        .await;
    assert_eq!(read_b["ok"], false, "{read_b}");
    assert_eq!(read_b["error"], "draft_excluded");

    // 3. t3_thread(action="send") refuses excluded draft B.
    let send_b = h
        .engine
        .call_tool(
            "t3_thread",
            &lead_ctx,
            &json!({ "action": "send", "thread": draft_b.as_str(), "message": "hi" }),
        )
        .await;
    assert_eq!(send_b["ok"], false, "{send_b}");
    assert_eq!(send_b["error"], "draft_excluded");

    // 4. t3_thread(action="send") to draft A starts it and records a dispatch.
    let send_a = h
        .engine
        .call_tool(
            "t3_thread",
            &lead_ctx,
            &json!({ "action": "send", "thread": draft_a.as_str(), "message": "shorten the hero" }),
        )
        .await;
    assert_eq!(send_a["ok"], true, "{send_a}");
    assert_eq!(send_a["delivery"], "started");
    assert_eq!(h.rt.starts_on(&draft_a), vec!["shorten the hero".to_string()]);

    // When draft A finishes its turn, the reply wakes the Main Bot on tick.
    finish(
        &h.engine,
        &draft_a,
        TurnOutcome::completed(Some("Short hero: Build faster.".into())),
    )
    .await;
    h.engine.tick().await;
    let lead_starts = h.rt.starts_on(&lead);
    assert_eq!(
        lead_starts.len(),
        1,
        "Main Bot must wake with draft A's reply"
    );
    assert!(lead_starts[0].contains("Short hero: Build faster."));
    assert!(lead_starts[0].contains("Draft A"));

    // Finish the Main Bot turn, then simulate a manual user turn on draft A:
    // manual turns have no pending dispatch and must NOT wake the Main Bot.
    finish(
        &h.engine,
        &lead,
        TurnOutcome::completed(Some("Got it".into())),
    )
    .await;
    h.engine
        .store()
        .set_turn_running(&draft_a, Some("manual-1"), now_ms())
        .await
        .unwrap();
    finish(
        &h.engine,
        &draft_a,
        TurnOutcome::completed(Some("Manual reply".into())),
    )
    .await;
    h.engine.tick().await;
    assert_eq!(
        h.rt.starts_on(&lead).len(),
        1,
        "manual turn on a draft must not wake the Main Bot"
    );

    // Detaching draft A removes it from the room without deleting the thread.
    let after_detach = h
        .engine
        .room_detach_draft(&room.room_id, &draft_a, &s)
        .await
        .unwrap();
    assert_eq!(after_detach.draft_count, 1);
    assert!(
        h.engine.store().thread(&draft_a).await.unwrap().is_some(),
        "detached thread must still exist"
    );
}

#[tokio::test]
async fn delegated_child_from_room_lead_joins_room_automatically() {
    let h = harness().await;
    let s = scope();
    let lead = tid("lead-del");
    h.engine.ensure_thread(&lead, &s, None).await.unwrap();
    let room = h
        .engine
        .room_create(&s, Some("Auto-attach"))
        .await
        .unwrap();
    h.engine
        .room_bind_lead(&room.room_id, &lead, &s)
        .await
        .unwrap();

    let (_task_id, child_id) = delegate_from(&h, "lead-del", "write tests").await;

    let detail = h.engine.room_detail(&room.room_id, &s).await.unwrap();
    assert!(
        detail.drafts.iter().any(|d| d.thread_id == child_id),
        "delegated child must automatically appear in room drafts: {detail:?}"
    );
}
