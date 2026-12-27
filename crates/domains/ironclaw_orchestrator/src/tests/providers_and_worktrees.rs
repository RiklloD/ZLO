use super::*;

#[tokio::test]
async fn cli_context_reports_sum_to_the_provider_count_and_reuse_the_turns_estimate() {
    use crate::telemetry::TurnTelemetry;
    use ironclaw_product_contracts::orchestration::{
        ContextCategory, ContextLevel, ContextSource, ContextToolOwner,
    };
    let h = harness().await;
    let cli = Arc::new(FakeRuntime {
        name: Some("cli"),
        ..Default::default()
    });
    h.engine.register_runtime(cli.clone());
    let a = tid("a");
    let thread = h
        .engine
        .ensure_thread(&a, &scope(), Some(&RuntimeId::new("cli").unwrap()))
        .await
        .unwrap();
    cli.history.lock().unwrap().insert(
        a.clone(),
        vec![
            msg(HistoryRole::User, &"question ".repeat(200)),
            msg(HistoryRole::Assistant, &"answer ".repeat(100)),
        ],
    );

    // Before any turn reports, the whole report is an estimate.
    let r = h.engine.context_report(&thread).await.unwrap();
    assert_eq!(r.source, ContextSource::Estimated);
    assert_eq!(r.categories.iter().map(|c| c.tokens).sum::<u64>(), r.used);
    assert_eq!(r.compact_prompt.as_deref(), Some("/compact"));
    assert!(!r.auto_compacts);

    let report = |used: u64| TurnTelemetry {
        context_used: Some(used),
        context_max: Some(10_000),
        ..TurnTelemetry::default()
    };
    h.engine.turn_telemetry(&a, report(8_500), 1_000).await;
    let r = h.engine.context_report(&thread).await.unwrap();
    assert_eq!((r.used, r.max), (8_500, Some(10_000)));
    assert_eq!(r.source, ContextSource::Provider);
    assert_eq!(r.level, ContextLevel::Warning);
    assert_eq!(r.categories.iter().map(|c| c.tokens).sum::<u64>(), 8_500);
    assert!(
        r.categories
            .iter()
            .any(|c| c.category == ContextCategory::Unattributed)
    );
    assert_eq!(
        r.tool_owners[0].owner,
        ContextToolOwner::Mcp("ironclaw".into())
    );
    let reads = *cli.history_reads.lock().unwrap();

    // The same turn: the stored estimate is reused, not recomputed.
    h.engine.context_report(&thread).await.unwrap();
    assert_eq!(*cli.history_reads.lock().unwrap(), reads);

    // A new turn reports: estimated again, and over the window.
    h.engine.turn_telemetry(&a, report(12_000), 2_000).await;
    let r = h.engine.context_report(&thread).await.unwrap();
    assert_eq!(*cli.history_reads.lock().unwrap(), reads + 1);
    assert_eq!(r.level, ContextLevel::Exceeded);
    assert_eq!(r.categories.iter().map(|c| c.tokens).sum::<u64>(), 12_000);
}

#[tokio::test]
async fn native_context_reports_use_the_recorded_prompt_sample() {
    use crate::context_report::ContextSample;
    use crate::telemetry::TurnTelemetry;
    use ironclaw_product_contracts::orchestration::{ContextCategory, ContextSource};
    let h = harness().await;
    let a = tid("a");
    let thread = h.engine.ensure_thread(&a, &scope(), None).await.unwrap();
    let mut sample = ContextSample {
        window: Some(200_000),
        ..ContextSample::default()
    };
    sample.add(ContextCategory::SystemPrompt, 4_000);
    sample.add(ContextCategory::UserMessages, 1_000);
    sample.add_tool("builtin.shell", 8_000);
    h.engine
        .store()
        .put_context_sample(&a, &sample, 10)
        .await
        .unwrap();
    h.engine
        .turn_telemetry(
            &a,
            TurnTelemetry {
                context_used: Some(6_000),
                ..TurnTelemetry::default()
            },
            20,
        )
        .await;
    let r = h.engine.context_report(&thread).await.unwrap();
    assert_eq!(r.source, ContextSource::Provider);
    assert_eq!(r.max, Some(200_000));
    assert_eq!(r.used, 6_000);
    assert_eq!(r.categories.iter().map(|c| c.tokens).sum::<u64>(), 6_000);
    assert!(r.auto_compacts);
    assert_eq!(r.compact_prompt, None);
    // The transcript is not re-read for native threads.
    assert_eq!(*h.rt.history_reads.lock().unwrap(), 0);
}

#[tokio::test]
async fn a_summary_fork_carries_a_digest_even_where_sessions_branch_natively() {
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
        .fork_from_summary(&ctx("src"), &source, None, Author::User)
        .await
        .unwrap();
    assert_eq!(fork["strategy"], "portable_context");
    assert!(fork["title"].as_str().unwrap().ends_with("(from summary)"));
    let fork_id = tid(fork["forkThreadId"].as_str().unwrap());
    let context = h
        .engine
        .take_next_message_context(&fork_id)
        .await
        .unwrap()
        .unwrap();
    assert!(context.contains("the plan"));
}

#[tokio::test]
async fn summary_fork_chains_stay_inside_one_handoff_budget() {
    let h = harness().await;
    let budget = 6_000;
    h.engine
        .store()
        .set_settings(&json!({ "handoff_bytes": budget }))
        .await
        .unwrap();
    let long = |tag: &str| format!("{tag} {}", "detail ".repeat(300));
    let mut source_id = tid("gen0");
    h.engine
        .ensure_thread(&source_id, &scope(), None)
        .await
        .unwrap();
    for generation in 0..4 {
        h.rt.history.lock().unwrap().insert(
            source_id.clone(),
            (0..6)
                .flat_map(|i| {
                    [
                        msg(HistoryRole::User, &long(&format!("g{generation} ask {i}"))),
                        msg(
                            HistoryRole::Assistant,
                            &long(&format!("g{generation} answer {i}")),
                        ),
                    ]
                })
                .collect(),
        );
        let source = h.engine.store().thread(&source_id).await.unwrap().unwrap();
        let fork = h
            .engine
            .fork_from_summary(&ctx(source_id.as_str()), &source, None, Author::User)
            .await
            .unwrap();
        let fork_id = tid(fork["forkThreadId"].as_str().unwrap());
        let injected = h
            .engine
            .take_next_message_context(&fork_id)
            .await
            .unwrap()
            .unwrap();
        assert!(
            injected.len() <= budget,
            "generation {generation}: {} bytes over a {budget}-byte budget",
            injected.len()
        );
        // The newest conversation is always carried.
        assert!(injected.contains(&format!("g{generation} answer 5")));
        source_id = fork_id;
    }
}

#[tokio::test]
async fn the_final_reply_is_not_split_into_the_input_it_followed() {
    use crate::context_report::estimate_tokens;
    use crate::telemetry::TurnTelemetry;
    use ironclaw_product_contracts::orchestration::{ContextCategory, ContextSource};
    let h = harness().await;
    let cli = Arc::new(FakeRuntime {
        name: Some("cli"),
        ..Default::default()
    });
    h.engine.register_runtime(cli.clone());
    let a = tid("a");
    let thread = h
        .engine
        .ensure_thread(&a, &scope(), Some(&RuntimeId::new("cli").unwrap()))
        .await
        .unwrap();
    let question = "a short question";
    let reply = "a very long final answer ".repeat(2_000);
    cli.history.lock().unwrap().insert(
        a.clone(),
        vec![
            msg(HistoryRole::User, question),
            msg(HistoryRole::Assistant, &reply),
        ],
    );
    let tokens = |r: &ironclaw_product_contracts::orchestration::ThreadContextReport,
                  c: ContextCategory| {
        r.categories
            .iter()
            .find(|x| x.category == c)
            .map_or(0, |x| x.tokens)
    };

    // No provider count yet: the estimate is the thread's occupancy, reply
    // included.
    let r = h.engine.context_report(&thread).await.unwrap();
    assert_eq!(r.source, ContextSource::Estimated);
    assert_eq!(
        tokens(&r, ContextCategory::AssistantMessages),
        estimate_tokens(&reply)
    );

    // The provider counted the last call's input: the reply was its output,
    // so it neither shows as input nor squeezes the categories that were.
    h.engine
        .turn_telemetry(
            &a,
            TurnTelemetry {
                context_used: Some(2_000),
                context_max: Some(200_000),
                ..TurnTelemetry::default()
            },
            1_000,
        )
        .await;
    let r = h.engine.context_report(&thread).await.unwrap();
    assert_eq!(r.source, ContextSource::Provider);
    assert_eq!(r.used, 2_000);
    assert_eq!(tokens(&r, ContextCategory::AssistantMessages), 0);
    assert_eq!(
        tokens(&r, ContextCategory::UserMessages),
        estimate_tokens(question)
    );
    assert_eq!(r.categories.iter().map(|c| c.tokens).sum::<u64>(), 2_000);
}

#[tokio::test]
async fn a_compaction_without_a_new_user_turn_refreshes_the_report() {
    use crate::telemetry::TurnTelemetry;
    use ironclaw_product_contracts::orchestration::{ContextLevel, ContextSource};
    let h = harness().await;
    let cli = Arc::new(FakeRuntime {
        name: Some("cli"),
        ..Default::default()
    });
    h.engine.register_runtime(cli.clone());
    let a = tid("a");
    let thread = h
        .engine
        .ensure_thread(&a, &scope(), Some(&RuntimeId::new("cli").unwrap()))
        .await
        .unwrap();
    let old = "old exchange ".repeat(4_000);
    cli.history.lock().unwrap().insert(
        a.clone(),
        vec![
            msg(HistoryRole::User, &old),
            msg(HistoryRole::Assistant, "done"),
        ],
    );
    let telemetry = |used: Option<u64>| TurnTelemetry {
        context_used: used,
        context_max: Some(10_000),
        ..TurnTelemetry::default()
    };
    h.engine
        .turn_telemetry(&a, telemetry(Some(9_000)), 1_000)
        .await;
    let r = h.engine.context_report(&thread).await.unwrap();
    assert_eq!(r.level, ContextLevel::Warning);

    // The idle compactor runs: the transcript gains its marker and summary,
    // and the driver reports what the compaction left. No user turn.
    cli.history.lock().unwrap().get_mut(&a).unwrap().extend([
        msg(HistoryRole::System, "Compacted"),
        HistoryMessage {
            hidden: true,
            ..msg(HistoryRole::Assistant, "summary of the old exchange")
        },
    ]);
    h.engine
        .turn_telemetry(&a, telemetry(Some(900)), 2_000)
        .await;
    let r = h.engine.context_report(&thread).await.unwrap();
    assert_eq!((r.used, r.level), (900, ContextLevel::Normal));
    assert_eq!(r.categories.iter().map(|c| c.tokens).sum::<u64>(), 900);

    // When the CLI gives no post-compaction count the report is an estimate
    // of what is left, labelled so, never the stale exact figure.
    h.engine.turn_telemetry(&a, telemetry(None), 3_000).await;
    let r = h.engine.context_report(&thread).await.unwrap();
    assert_eq!(r.source, ContextSource::Estimated);
    // The fake runtime injects ~800 tokens; the compacted-away exchange
    // alone was ~13k.
    assert!(r.used < 1_000, "estimate after compaction: {}", r.used);
    assert_eq!(r.level, ContextLevel::Normal);
}

#[tokio::test]
async fn history_sources_read_external_transcripts_whole_and_listeners_fan_out() {
    use crate::engine::TurnCompletedListener;
    use crate::profiles::ProfileOwner;

    #[derive(Default)]
    struct Count {
        done: Mutex<Vec<ThreadId>>,
        stopped: Mutex<Vec<ThreadId>>,
    }
    impl TurnCompletedListener for Count {
        fn turn_completed(&self, thread: &ThreadRecord) {
            self.done.lock().unwrap().push(thread.thread_id.clone());
        }
        fn turn_stopped(&self, thread: &ThreadRecord) {
            self.stopped.lock().unwrap().push(thread.thread_id.clone());
        }
        fn busy(&self, _thread: &ThreadId) -> bool {
            false
        }
    }

    let h = harness().await;
    let cli = Arc::new(FakeRuntime {
        name: Some("cli"),
        ..Default::default()
    });
    h.engine.register_runtime(cli.clone());
    let c = tid("c");
    h.engine.ensure_thread(&c, &scope(), None).await.unwrap();
    let thread = h.engine.store().thread(&c).await.unwrap().unwrap();
    h.engine
        .set_route(
            &thread,
            &crate::delegation::Target {
                provider: Some("cli".into()),
                model: Some("m1".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let loop_thread = tid("loop");
    h.engine
        .ensure_thread(&loop_thread, &scope(), None)
        .await
        .unwrap();

    // Longer than the timeline's history cap, with carried context.
    let mut history: Vec<HistoryMessage> = (0..2_500)
        .map(|n| msg(HistoryRole::Assistant, &format!("reply {n}")))
        .collect();
    history.push(msg(
        HistoryRole::User,
        "Context handoff (x). body\n\n[End of context handoff]\n\n---\n\ntyped tail",
    ));
    cli.history.lock().unwrap().insert(c.clone(), history);

    let bound = h.engine.store().thread(&c).await.unwrap().unwrap();
    let sources = h.engine.external_transcript_sources(&bound).await.unwrap();
    assert_eq!(sources.len(), 1);
    assert_eq!(sources[0].runtime_id.as_str(), "cli");
    assert_eq!(
        sources[0].messages.len(),
        2_501,
        "not capped at HISTORY_LIMIT"
    );
    assert_eq!(sources[0].messages[2_500].text, "typed tail");
    let loop_record = h
        .engine
        .store()
        .thread(&loop_thread)
        .await
        .unwrap()
        .unwrap();
    assert!(
        h.engine
            .external_transcript_sources(&loop_record)
            .await
            .unwrap()
            .is_empty(),
        "IronClaw-loop threads are the canonical transcript"
    );
    let external: Vec<String> = h
        .engine
        .owner_external_threads(&ProfileOwner::from(&scope()))
        .await
        .unwrap()
        .into_iter()
        .map(|t| t.thread_id.as_str().to_string())
        .collect();
    assert_eq!(external, ["c"]);

    let count = Arc::new(Count::default());
    h.engine.add_turn_listener(count.clone());
    h.engine
        .store()
        .set_turn_running(&loop_thread, Some("r1"), now_ms())
        .await
        .unwrap();
    finish(&h.engine, &loop_thread, TurnOutcome::completed(None)).await;
    assert_eq!(*count.done.lock().unwrap(), vec![loop_thread.clone()]);
    assert!(count.stopped.lock().unwrap().is_empty());

    // A turn that failed, or that somebody stopped, is told as well; one a
    // restart cut goes on by itself, so nobody hears that it is over.
    let ended = [
        (TurnEndStatus::Failed, false),
        (TurnEndStatus::Interrupted, false),
        (TurnEndStatus::Interrupted, true),
    ];
    for (n, (status, cut_by_restart)) in ended.into_iter().enumerate() {
        let run = format!("again-{n}");
        let store = h.engine.store();
        store
            .set_turn_running(&loop_thread, Some(&run), now_ms())
            .await
            .unwrap();
        let outcome = TurnOutcome {
            cut_by_restart,
            ..TurnOutcome::ended(status, Some("no credit left".into()))
        };
        finish(&h.engine, &loop_thread, outcome).await;
    }
    assert_eq!(count.stopped.lock().unwrap().len(), 2);
    assert_eq!(count.done.lock().unwrap().len(), 1);
}

/// A CLI installed after boot: the host's discovery registers it on a
/// rescan, the providers view lists it, and a second rescan (or a runtime
/// already running under that id) changes nothing.
#[tokio::test]
async fn a_rescan_registers_a_runtime_installed_after_boot_and_never_replaces_one() {
    struct LateInstall;
    #[async_trait]
    impl crate::engine::RuntimeDiscovery for LateInstall {
        async fn discover(&self, engine: &Arc<Engine>) -> crate::engine::DiscoveryReport {
            crate::engine::DiscoveryReport {
                added: usize::from(engine.register_runtime_if_absent(Arc::new(FakeRuntime {
                    name: Some("late-cli"),
                    ..Default::default()
                }))),
                restart_needed: Vec::new(),
            }
        }
    }
    let h = harness().await;
    let listed = |view: &serde_json::Value| {
        view["providers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["provider"] == "late-cli")
    };
    // Without a discovery wired, a rescan adds nothing.
    assert_eq!(h.engine.rediscover_runtimes().await.added, 0);
    h.engine.set_runtime_discovery(Arc::new(LateInstall));
    assert!(!listed(&h.engine.providers_view(&scope()).await.unwrap()));

    assert_eq!(h.engine.rediscover_runtimes().await.added, 1);
    assert!(listed(&h.engine.providers_view(&scope()).await.unwrap()));
    let first = h
        .engine
        .runtime(&RuntimeId::new("late-cli").unwrap())
        .unwrap();

    assert_eq!(
        h.engine.rediscover_runtimes().await.added,
        0,
        "already registered"
    );
    let still = h
        .engine
        .runtime(&RuntimeId::new("late-cli").unwrap())
        .unwrap();
    assert!(Arc::ptr_eq(&first, &still), "a running runtime is kept");
}

#[tokio::test]
async fn cli_turns_get_recalled_memory_and_their_exchange_is_captured() {
    use crate::turn_memory::TurnMemory;

    #[derive(Default)]
    struct Memory {
        recalled: Mutex<Vec<String>>,
        captured: Mutex<Vec<(ThreadId, String, String)>>,
    }
    #[async_trait]
    impl TurnMemory for Memory {
        async fn recall(&self, _thread: &ThreadRecord, text: &str) -> Option<RecalledMemory> {
            self.recalled.lock().unwrap().push(text.to_string());
            Some(RecalledMemory {
                guidance: "guidance".into(),
                recalled: Some(format!("recalled for: {text}")),
            })
        }
        async fn capture(&self, thread: &ThreadRecord, asked: &str, answer: &str) {
            self.captured.lock().unwrap().push((
                thread.thread_id.clone(),
                asked.to_string(),
                answer.to_string(),
            ));
        }
    }

    let h = harness().await;
    let memory = Arc::new(Memory::default());
    h.engine.set_turn_memory(memory.clone());
    let t = tid("t");
    h.engine.ensure_thread(&t, &scope(), None).await.unwrap();

    assert!(
        h.engine
            .deliver(
                &t,
                "where is the deploy key?".into(),
                TurnOrigin::UserPrompt,
                false
            )
            .await
            .unwrap()
    );
    assert_eq!(
        h.rt.memories
            .lock()
            .unwrap()
            .last()
            .cloned()
            .flatten()
            .and_then(|memory| memory.recalled),
        Some("recalled for: where is the deploy key?".to_string())
    );
    finish(
        &h.engine,
        &t,
        TurnOutcome::completed(Some("In 1Password.".into())),
    )
    .await;
    // Capture runs off the engine's path.
    for _ in 0..50 {
        if !memory.captured.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(
        memory.captured.lock().unwrap().clone(),
        vec![(
            t.clone(),
            "where is the deploy key?".to_string(),
            "In 1Password.".to_string()
        )]
    );

    // The engine's own text (a result delivery) is neither recalled for
    // nor captured.
    assert!(
        h.engine
            .deliver(&t, "child result".into(), TurnOrigin::ResultDelivery, false)
            .await
            .unwrap()
    );
    assert_eq!(
        h.rt.memories.lock().unwrap().last().cloned().flatten(),
        None
    );
    finish(&h.engine, &t, TurnOutcome::completed(Some("noted".into()))).await;
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert_eq!(memory.captured.lock().unwrap().len(), 1);
    assert_eq!(memory.recalled.lock().unwrap().len(), 1);

    // A failed turn is not captured.
    h.engine
        .deliver(&t, "try again".into(), TurnOrigin::UserPrompt, false)
        .await
        .unwrap();
    finish(
        &h.engine,
        &t,
        TurnOutcome::ended(TurnEndStatus::Failed, None),
    )
    .await;
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert_eq!(memory.captured.lock().unwrap().len(), 1);
}

/// Each provider in the catalog says whether its runtime can run a thread
/// in its own worktree, so the new-thread screen offers one only there
/// (a runtime that cannot is refused `worktree_unavailable` after the
/// thread exists).
#[tokio::test]
async fn the_catalog_says_which_providers_can_run_in_a_worktree() {
    let h = harness().await;
    h.engine.register_runtime(Arc::new(FakeRuntime {
        name: Some("cli"),
        work_dir: true,
        ..Default::default()
    }));
    h.engine.register_runtime(Arc::new(FakeRuntime {
        name: Some("plain"),
        ..Default::default()
    }));
    let view = h.engine.providers_view(&scope()).await.unwrap();
    let worktrees = |name: &str| {
        view["providers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["provider"] == name)
            .map(|p| p["worktrees"].clone())
    };
    assert_eq!(worktrees("cli"), Some(serde_json::json!(true)));
    assert_eq!(worktrees("plain"), Some(serde_json::json!(false)));
}
