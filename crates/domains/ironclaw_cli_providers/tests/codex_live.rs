//! A live canary of the Codex driver: three short real turns on the signed-in
//! `codex`. Ignored by default (it spends the person's plan):
//!
//! ```sh
//! cargo test -p ironclaw_cli_providers --test codex_live -- --ignored --nocapture
//! ```
//!
//! State and work go to a temp dir. Codex keeps the rollouts in its own home;
//! the test prints their thread ids.
#![deny(clippy::let_underscore_must_use)]

use std::path::PathBuf;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use async_trait::async_trait;
use ironclaw_cli_providers::bridge::{CliBridge, GateAnswer, LiveEvent};
use ironclaw_cli_providers::codex;
use ironclaw_host_api::ids::{TenantId, ThreadId, UserId};
use ironclaw_orchestrator::model::{Millis, RuntimeId, ThreadRecord, ThreadScope};
use ironclaw_orchestrator::runtime::*;

#[derive(Default)]
struct Recorder(Mutex<Vec<TurnOutcome>>);

#[async_trait]
impl TurnEventSink for Recorder {
    async fn turn_started(&self, _: &ThreadId, _: Option<String>, _: Millis) {}
    async fn turn_finished(&self, _: &ThreadId, _: Option<String>, o: TurnOutcome, _: Millis) {
        self.0.lock().unwrap().push(o);
    }
}

#[tokio::test]
#[ignore = "calls the real Codex with the machine's own login"]
async fn codex_live_asks_shows_and_starts_over() {
    let home = PathBuf::from(std::env::var_os("HOME").unwrap());
    let Some(binary) = codex::find_binary(&home) else {
        eprintln!("codex is not installed; skipped");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let recorder = Arc::new(Recorder::default());
    let sink: Weak<dyn TurnEventSink> = Arc::downgrade(&recorder) as Weak<dyn TurnEventSink>;
    let bridge = CliBridge::new(Duration::from_secs(60));
    let config = codex::CodexConfig {
        work_dir: dir.path().join("work"),
        state_dir: dir.path().join("state"),
        ..codex::default_config(&home, &binary)
    };
    let rt = codex::CodexRuntime::new(config, sink, Some(Arc::clone(&bridge))).unwrap();
    let scope = ThreadScope {
        tenant_id: TenantId::new("t").unwrap(),
        user_id: UserId::new("u").unwrap(),
        agent_id: None,
        project_id: None,
    };
    let created = rt
        .create_thread(CreateThread {
            scope: scope.clone(),
            title: None,
            provider: None,
            model: Some("gpt-6-luna".into()),
            idempotency_key: "live".into(),
        })
        .await
        .unwrap();
    let mut thread = ThreadRecord::new(created.thread_id, scope, RuntimeId::new("codex").unwrap());
    thread.native_session_id = created.native_session_id;
    thread.model = created.model;

    // Allow what it asks, and keep what a person would see.
    let events = Arc::new(Mutex::new(Vec::new()));
    let mut rx = bridge.subscribe();
    let (seen, allow) = (Arc::clone(&events), Arc::clone(&bridge));
    tokio::spawn(async move {
        while let Ok(event) = rx.recv().await {
            if let LiveEvent::GateOpened { thread, gate } = &event {
                allow.resolve_gate(thread, &gate.gate_ref, GateAnswer::Approve);
            }
            seen.lock().unwrap().push(event);
        }
    });
    let turn = async |text: &str| {
        let input = TurnInput {
            text: text.into(),
            memory: None,
            origin: TurnOrigin::UserPrompt,
            model: None,
            goal: None,
            effort: Some("medium".into()),
            profile: None,
            files: Vec::new(),
            work_dir: None,
            linked_machines: None,
            holds: None,
            briefing: None,
        };
        rt.start_turn(&thread, input).await.unwrap();
        for _ in 0..900 {
            if let Some(outcome) = recorder.0.lock().unwrap().pop() {
                return outcome;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        panic!("the turn never ended");
    };

    let first = turn(
        "My lucky number is 4711. Make a plan with your plan tool: count the primes between 100 \
         and 150, write that number into primes.txt with your patch tool, run `wc -c primes.txt`, \
         search the web once for the rust 1.90 release date. Do it. End with one short line.",
    )
    .await;
    println!("first: {:?} {:?}", first.status, first.final_text);
    assert_eq!(first.status, TurnEndStatus::Completed, "{:?}", first.error);
    let mut thought = false;
    let mut planned = false;
    let mut asked = Vec::new();
    let mut searched = None;
    for event in events.lock().unwrap().iter() {
        match event {
            LiveEvent::Thinking { .. } => thought = true,
            LiveEvent::Plan { .. } => planned = true,
            LiveEvent::GateOpened { gate, .. } => asked.push(gate.body.clone()),
            LiveEvent::Tool { tool, .. } if tool.tool_name == "web_search" => {
                searched = tool.subject.clone();
            }
            _ => {}
        }
    }
    let plan = bridge.plan_of(&thread.thread_id);
    // Whether Codex tells its thinking depends on the account.
    println!("thought: {thought}\nasked: {asked:?}\nsearched: {searched:?}\nplan: {plan:?}");
    assert!(planned, "Codex's plan shows");
    assert!(
        !asked.iter().flatten().any(|body| body.contains(" -lc ")),
        "a command reads as itself: {asked:?}"
    );
    assert!(
        asked
            .iter()
            .flatten()
            .any(|body| body.starts_with("primes.txt\n\n+ ")),
        "the ask names the file and its change: {asked:?}"
    );
    assert!(
        searched.is_some_and(|q| !q.is_empty()),
        "the search is named"
    );

    // Codex no longer has the thread: it starts over, and still knows.
    let threads = dir.path().join("state/threads");
    let saved = std::fs::read_dir(&threads)
        .unwrap()
        .next()
        .unwrap()
        .unwrap();
    println!(
        "rollout: {}",
        std::fs::read_to_string(saved.path()).unwrap()
    );
    std::fs::write(saved.path(), "01a2c6d1-93b9-75d0-8f93-f14b119b42d0").unwrap();
    let second = turn("What is my lucky number? Answer with the number only.").await;
    println!("second: {:?} {:?}", second.final_text, second.error);
    println!(
        "rollout: {}",
        std::fs::read_to_string(saved.path()).unwrap()
    );
    assert!(second.final_text.unwrap().contains("4711"));

    // And goes on in the new one.
    let third = turn("Add one to it. Answer with the number only.").await;
    println!("third: {:?} {:?}", third.final_text, third.error);
    assert!(third.final_text.unwrap().contains("4712"));
}
