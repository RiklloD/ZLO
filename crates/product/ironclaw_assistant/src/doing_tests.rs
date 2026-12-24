use super::*;
use ironclaw_cli_providers::bridge::GateAnswer;
use ironclaw_orchestrator::engine::Engine;
use ironclaw_orchestrator::model::{RuntimeId, ThreadRecord, ThreadScope};

#[test]
fn a_step_is_said_in_plain_words() {
    let said = [
        (
            "builtin.shell",
            Some("command: cd app && cargo test --lib"),
            "Running the tests",
        ),
        (
            "cli.bash",
            Some("npm run build\nnpm test"),
            "Running the tests",
        ),
        ("Bash", None, "Running a command"),
        (
            "Bash",
            Some("cat [redacted] | head"),
            "Looking through files",
        ),
        (
            "builtin.read_file",
            Some("path: /workspace/src/flow.rs\noffset: 40"),
            "Reading flow.rs",
        ),
        ("Read", Some("src/flow.rs"), "Reading flow.rs"),
        (
            "builtin.read_file",
            Some("path: [REDACTED_HOST_PATH]"),
            "Reading a file",
        ),
        ("Read", Some("[redacted]"), "Reading a file"),
        (
            "builtin.write_file",
            Some("path: /project/After.md\ncontent_bytes: 8"),
            "Writing After.md",
        ),
        (
            "builtin.apply_patch",
            Some("path: notes.md"),
            "Editing notes.md",
        ),
        ("MultiEdit", Some("src/app.rs"), "Editing app.rs"),
        (
            "builtin.list_dir",
            Some("path: /project/docs/"),
            "Looking through docs",
        ),
        (
            "builtin.grep",
            Some("pattern: TODO\npath: src"),
            "Looking for TODO",
        ),
        ("Glob", Some("**/*.md"), "Looking through files"),
        (
            "WebSearch",
            Some("tide tables 2027"),
            "Searching the web for tide tables 2027",
        ),
        (
            "web-access.search",
            Some("query: tide tables"),
            "Searching the web for tide tables",
        ),
        (
            "WebFetch",
            Some("https://www.example.com/a?b=c"),
            "Reading example.com",
        ),
        (
            "builtin.http",
            Some("method: GET\nurl: https://example.com/a"),
            "Reading example.com",
        ),
        ("TodoWrite", None, "Planning its steps"),
        ("builtin.plan_update", None, "Planning its steps"),
        ("t3_delegate", None, "Handing over a task"),
        ("mcp__zlo__t3_delegate", None, "Handing over a task"),
        ("Task", Some("Read the tests"), "Handing over a task"),
        ("tool_search", Some("query: calendar"), "Looking for a tool"),
        (
            "ironclaw.memory.search",
            Some("query: boats"),
            "Looking in its memory",
        ),
        ("ironclaw.memory.write", None, "Writing to its memory"),
        ("mcp__playwright__browser_click", None, "Using the browser"),
        (
            "mcp__claude_notion__search",
            Some("query: boats"),
            "Using Claude Notion",
        ),
        ("gmail.send_message", None, "Using Gmail"),
        ("somethingelse", None, "Working"),
    ];
    for (tool, about, words) in said {
        assert_eq!(with_tool(tool, about), words, "{tool}");
    }
}

#[test]
fn what_an_agent_asks_for_again_is_known_by_what_it_asks() {
    use crate::mission_hints::AgentCallKind::{Asks, Changes};
    let kind = |name: &str, about: Option<&str>| call_of("1", name, about).map(|call| call.kind);
    let tests = kind("Bash", Some("cargo test"));
    assert!(matches!(tests, Some(Asks(_))));
    assert_eq!(tests, kind("Bash", Some("cargo test")));
    assert_ne!(tests, kind("Bash", Some("cargo test -p b")));
    assert_eq!(kind("Edit", Some("src/a.rs")), Some(Changes));
    // One file in parts, a tool that does not say what about, and waiting on
    // purpose are no repeats.
    for (name, about) in [
        ("Read", Some("src/a.rs")),
        ("Bash", None),
        ("mcp__notes__find", Some("boats")),
        ("Bash", Some("sleep 30; gh run view 41")),
    ] {
        assert_eq!(kind(name, about), None, "{name} {about:?}");
    }
}

/// Wait until the bus says `words` of `thread`.
async fn says(hints: &MissionHintBus, thread: &ThreadId, words: Option<&str>) {
    let held = async {
        while hints.live_verb(thread.as_str()).map(|(verb, _)| verb) != words.map(String::from) {
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
    };
    let told = tokio::time::timeout(std::time::Duration::from_secs(5), held).await;
    let now = hints.live_verb(thread.as_str());
    assert!(told.is_ok(), "expected {words:?}, it says {now:?}");
}

#[tokio::test]
async fn what_a_coding_agent_does_reaches_its_moon() {
    let dir = tempfile::tempdir().unwrap();
    let db = libsql::Builder::new_local(dir.path().join("o.db"));
    let db = Arc::new(db.build().await.unwrap());
    let runtime = Arc::new(ironclaw_libsql_runtime::LibSqlRuntime::new(db).unwrap());
    let engine = Engine::open_libsql(runtime, "ironclaw").await.unwrap();
    let thread = ThreadId::new("coding").unwrap();
    let scope = ThreadScope {
        tenant_id: TenantId::new("t").unwrap(),
        user_id: UserId::new("u").unwrap(),
        agent_id: None,
        project_id: None,
    };
    let record = ThreadRecord::new(thread.clone(), scope, RuntimeId::new("claude-cli").unwrap());
    engine.store().ensure_thread(&record).await.unwrap();
    let bridge = CliBridge::new(std::time::Duration::from_secs(10));
    let hints = Arc::new(MissionHintBus::new());
    let inbox = Arc::new(InboxHintBus::new());
    let store = engine.store().clone();
    follow_cli_turns(&bridge, store, Arc::clone(&hints), Arc::clone(&inbox));
    let told = |lists: u64| {
        let inbox = Arc::clone(&inbox);
        async move {
            while inbox.revision() < lists {
                tokio::time::sleep(std::time::Duration::from_millis(2)).await;
            }
            assert_eq!(inbox.revision(), lists);
        }
    };

    let run = uuid::Uuid::new_v4().to_string();
    bridge.turn_started(&thread, &run);
    says(&hints, &thread, Some("Thinking")).await;
    // The lists of work hear that it began, and of every question: a turn
    // nobody here pressed for (a schedule, another device) shows up at once.
    told(1).await;
    bridge.text_delta(&thread, &run, "Let me look.", true);
    says(&hints, &thread, Some("Writing to you")).await;
    let input = serde_json::json!({"command": "cargo test"});
    let asked = bridge.request_approval(&thread, &run, "Bash", &input);
    let answered = async {
        says(&hints, &thread, Some("Waiting for approval")).await;
        told(2).await;
        let gate = bridge.snapshot(&thread).unwrap().gates.remove(0);
        bridge.resolve_gate(&thread, &gate.gate_ref, GateAnswer::Approve);
        says(&hints, &thread, Some("Running the tests")).await;
        told(3).await;
    };
    tokio::join!(asked, answered);

    // The steps it set itself are told with what it does.
    use ironclaw_host_api::agent_plan::{AgentPlan, PlanEntry, PlanEntryStatus};
    let steps = [
        PlanEntry::new("Read", PlanEntryStatus::Completed),
        PlanEntry::new("Write", PlanEntryStatus::InProgress),
    ];
    bridge.plan_updated(
        &thread,
        &run,
        AgentPlan::new(steps, None, chrono::Utc::now()),
    );
    let far = async {
        loop {
            if let Some(plan) = hints.live_plan(thread.as_str()) {
                break (plan.done, plan.total, plan.now);
            }
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
    };
    let far = tokio::time::timeout(std::time::Duration::from_secs(5), far).await;
    assert_eq!(far.unwrap(), (1, 2, Some("Write".into())));
    says(&hints, &thread, Some("Running the tests")).await;

    bridge.turn_ended(&thread, &run, "completed", None);
    says(&hints, &thread, None).await;
    assert_eq!(hints.live_plan(thread.as_str()), None);
}
