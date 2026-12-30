//! Terminal session import through its production caller: a real engine on
//! a libSQL file with the Claude and Codex drivers registered (fake binaries),
//! fixture session folders in a temp home (never the person's own), then the
//! importer. Covers what is imported and skipped, the Settled shelf, history
//! through the drivers, idempotent reruns, growth, and a message sent to an
//! imported thread resuming the CLI's own session from its folder.
// The agent CLIs here are stand-ins written in `sh`, which Windows cannot
// start as programs.
#![cfg(unix)]
#![deny(clippy::let_underscore_must_use)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ironclaw_cli_providers::claude::{ClaudeCliConfig, ClaudeCliRuntime};
use ironclaw_cli_providers::codex::{CodexConfig, CodexRuntime};
use ironclaw_cli_providers::session_import::{CLAUDE_CODE, CODEX, ImportPaths, SessionImporter};
use ironclaw_host_api::ids::{TenantId, ThreadId, UserId};
use ironclaw_orchestrator::engine::Engine;
use ironclaw_orchestrator::inbox::classify;
use ironclaw_orchestrator::model::{RuntimeId, ThreadRecord, ThreadScope, now_ms};
use ironclaw_orchestrator::profiles::ProfileOwner;
use ironclaw_orchestrator::runtime::{HistoryRole, TurnEventSink};
use ironclaw_orchestrator::store::Store;
use ironclaw_product_contracts::inbox::{InboxState, InboxStatus};
use ironclaw_product_contracts::session_import::{
    ImportTrigger, ImportedApp, ProjectSelection, SessionImportCounts, SessionImportRequest,
};

const CLAUDE_SESSION: &str = "5b1d2c3e-1111-4222-8333-444455556666";
const CODEX_SESSION: &str = "01a19dc0-9936-7d50-8808-84fea8a23fa6";

fn scope() -> ThreadScope {
    ThreadScope {
        tenant_id: TenantId::new("t").unwrap(),
        user_id: UserId::new("u").unwrap(),
        agent_id: None,
        project_id: None,
    }
}

fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, body).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

/// Logs its argv and physical working directory, then answers one turn.
const CLAUDE: &str = r#"#!/bin/sh
{ echo "argv $*"; echo "cwd $(pwd -P)"; } >> __LOG__
read -r _line
echo '{"type":"result","subtype":"success","is_error":false,"duration_ms":1,"duration_api_ms":1,"num_turns":1,"result":"ok","session_id":"s","total_cost_usd":0,"usage":{"input_tokens":1,"output_tokens":1}}'
"#;

const CODEX_SCRIPT: &str = r#"#!/bin/sh
id_of() { printf '%s' "$1" | sed -n 's/^{"id":\([0-9]*\),.*/\1/p'; }
reply() { printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$1" "$2"; }
emit() { printf '{"jsonrpc":"2.0","method":"%s","params":%s}\n' "$1" "$2"; }
while IFS= read -r line; do
  printf '%s\n' "$line" >> __LOG__
  id=$(id_of "$line")
  case "$line" in
    *'"method":"initialize"'*) reply "$id" '{"userAgent":"codex"}' ;;
    *'"method":"initialized"'*) ;;
    *'"method":"config/read"'*) reply "$id" '{"config":{}}' ;;
    *'"method":"thread/resume"'*) reply "$id" '{"thread":{"id":"__THREAD__"},"model":"gpt-b"}' ;;
    *'"method":"thread/start"'*) reply "$id" '{"thread":{"id":"fresh"},"model":"gpt-b"}' ;;
    *'"method":"turn/start"'*)
      reply "$id" '{"turn":{"id":"tu-1","status":"inProgress"}}'
      emit item/agentMessage/delta '{"threadId":"__THREAD__","turnId":"tu-1","itemId":"m1","delta":"On it"}'
      emit turn/completed '{"threadId":"__THREAD__","turn":{"id":"tu-1","status":"completed","error":null}}' ;;
  esac
done
"#;

struct Home {
    _dir: tempfile::TempDir,
    root: PathBuf,
    app: PathBuf,
    claude_log: PathBuf,
    codex_log: PathBuf,
    claude_transcript: PathBuf,
    codex_rollout: PathBuf,
}

fn write_lines(path: &Path, lines: &[String]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut body = lines.join("\n");
    body.push('\n');
    std::fs::write(path, body).unwrap();
}

fn append_lines(path: &Path, lines: &[String]) {
    let mut body = std::fs::read_to_string(path).unwrap();
    for l in lines {
        body.push_str(l);
        body.push('\n');
    }
    std::fs::write(path, body).unwrap();
}

fn claude_row(kind: &str, session: &str, cwd: &Path, at: &str, content: &str) -> String {
    serde_json::json!({
        "type": kind, "uuid": format!("{kind}-{at}"), "sessionId": session,
        "cwd": cwd, "timestamp": at, "entrypoint": "t3-code",
        "message": {"role": kind, "content": [{"type": "text", "text": content}]},
    })
    .to_string()
}

fn codex_meta(id: &str, cwd: &Path, originator: &str, source: serde_json::Value) -> String {
    serde_json::json!({
        "timestamp": "2026-10-02T09:00:00.000Z", "type": "session_meta",
        "payload": {"id": id, "timestamp": "2026-10-02T09:00:00.000Z", "cwd": cwd,
                    "originator": originator, "source": source},
    })
    .to_string()
}

fn codex_message(role: &str, at: &str, text: &str) -> String {
    let kind = if role == "user" {
        "input_text"
    } else {
        "output_text"
    };
    serde_json::json!({
        "timestamp": at, "type": "response_item",
        "payload": {"type": "message", "role": role, "content": [{"type": kind, "text": text}]},
    })
    .to_string()
}

/// A home with: a terminal Claude session, one this app started, one with
/// nothing but malformed lines, one under the app's own folder and a
/// subagent file; a terminal Codex rollout, one this app started and a
/// spawned one.
fn home() -> Home {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let app = root.join("work").join("app");
    std::fs::create_dir_all(&app).unwrap();
    let projects = root.join(".claude").join("projects");
    let app_dir = projects.join(ironclaw_cli_providers::claude::project_dir_name(&app));

    let claude_transcript = app_dir.join(format!("{CLAUDE_SESSION}.jsonl"));
    write_lines(
        &claude_transcript,
        &[
            claude_row(
                "user",
                CLAUDE_SESSION,
                &app,
                "2026-10-01T10:00:00.000Z",
                "Fix the flaky login test",
            ),
            "{torn json".to_string(),
            claude_row(
                "assistant",
                CLAUDE_SESSION,
                &app,
                "2026-10-01T10:00:30.000Z",
                "Fixed: a race in the fixture.",
            ),
        ],
    );
    write_lines(
        &app_dir.join("zlo-own.jsonl"),
        &[claude_row(
            "user",
            "zlo-own",
            &app,
            "2026-10-01T09:00:00.000Z",
            "mine",
        )],
    );
    write_lines(
        &app_dir.join("empty-1.jsonl"),
        &["not json".into(), "{}".into()],
    );
    write_lines(
        &app_dir.join("agent-a1b2.jsonl"),
        &[claude_row(
            "user",
            "agent-a1b2",
            &app,
            "2026-10-01T09:00:00.000Z",
            "subtask",
        )],
    );
    let own = root.join(".ironclaw").join("profiles").join("default");
    write_lines(
        &projects
            .join(ironclaw_cli_providers::claude::project_dir_name(&own))
            .join("own-2.jsonl"),
        &[claude_row(
            "user",
            "own-2",
            &own,
            "2026-10-01T09:00:00.000Z",
            "profile turn",
        )],
    );

    let day = root
        .join(".codex")
        .join("sessions")
        .join("2026")
        .join("10")
        .join("02");
    let codex_rollout = day.join(format!("rollout-2026-10-02T09-00-00-{CODEX_SESSION}.jsonl"));
    write_lines(
        &codex_rollout,
        &[
            codex_meta(
                CODEX_SESSION,
                &app,
                "codex_cli_rs",
                serde_json::json!("cli"),
            ),
            codex_message(
                "user",
                "2026-10-02T09:00:01.000Z",
                "<environment_context>\n<cwd>x</cwd>\n</environment_context>",
            ),
            codex_message("user", "2026-10-02T09:00:02.000Z", "Why is CI red?"),
            "garbage".to_string(),
            codex_message(
                "assistant",
                "2026-10-02T09:00:09.000Z",
                "A snapshot drifted.",
            ),
        ],
    );
    let ours = "01a19dc0-0000-7000-8000-000000000001";
    write_lines(
        &day.join(format!("rollout-2026-10-02T08-00-00-{ours}.jsonl")),
        &[
            codex_meta(ours, &app, "ironclaw", serde_json::json!("vscode")),
            codex_message("user", "2026-10-02T08:00:02.000Z", "from the app"),
        ],
    );
    let spawned = "01a19dc0-0000-7000-8000-000000000002";
    write_lines(
        &day.join(format!("rollout-2026-10-02T08-30-00-{spawned}.jsonl")),
        &[
            codex_meta(
                spawned,
                &app,
                "codex_cli_rs",
                serde_json::json!({"subagent": {}}),
            ),
            codex_message("user", "2026-10-02T08:30:02.000Z", "child task"),
        ],
    );
    Home {
        claude_log: root.join("claude.log"),
        codex_log: root.join("codex.log"),
        claude_transcript,
        codex_rollout,
        app,
        root,
        _dir: dir,
    }
}

async fn engine(home: &Home) -> Arc<Engine> {
    let db = Arc::new(
        libsql::Builder::new_local(home.root.join("o.db"))
            .build()
            .await
            .unwrap(),
    );
    let runtime = Arc::new(ironclaw_libsql_runtime::LibSqlRuntime::new(db).unwrap());
    let engine = Engine::open(Store::new(runtime), RuntimeId::new("ironclaw").unwrap())
        .await
        .unwrap();
    let sink = Arc::downgrade(&engine) as std::sync::Weak<dyn TurnEventSink>;
    let claude_bin = script(
        &home.root,
        "claude",
        &CLAUDE.replace("__LOG__", &home.claude_log.display().to_string()),
    );
    let claude = ClaudeCliRuntime::new(
        ClaudeCliConfig {
            runtime_id: "claude-cli".into(),
            display_name: "Claude CLI".into(),
            binary: claude_bin,
            config_dir: None,
            work_dir: home.root.join(".ironclaw").join("claude-cli"),
            login_file: home.root.join(".claude.json"),
            projects_dir: home.root.join(".claude").join("projects"),
            usage_file: None,
            autocompact: None,
            artifacts: false,
            skills: Default::default(),
        },
        sink.clone(),
        None,
    )
    .unwrap()
    .with_thinking_summaries(false);
    engine.register_runtime(Arc::new(claude));
    let codex_bin = script(
        &home.root,
        "codex",
        &CODEX_SCRIPT
            .replace("__LOG__", &home.codex_log.display().to_string())
            .replace("__THREAD__", CODEX_SESSION),
    );
    let codex = CodexRuntime::new(
        CodexConfig {
            runtime_id: "codex".into(),
            display_name: "Codex CLI".into(),
            binary: codex_bin,
            work_dir: home.root.join(".ironclaw").join("codex").join("work"),
            state_dir: home.root.join(".ironclaw").join("codex"),
            login_file: home.root.join("auth.json"),
            reasoning_effort: None,
        },
        sink,
        None,
    )
    .unwrap();
    engine.register_runtime(Arc::new(codex));
    engine
}

fn importer(home: &Home) -> Arc<SessionImporter> {
    Arc::new(SessionImporter::new(ImportPaths {
        claude_projects: home.root.join(".claude").join("projects"),
        codex_sessions: home.root.join(".codex").join("sessions"),
        codex_state: home.root.join(".ironclaw").join("codex"),
        claude_imports: ironclaw_cli_providers::claude::imports_dir(
            &home.root.join(".ironclaw").join("claude-cli"),
        ),
        own_roots: vec![home.root.join(".ironclaw")],
        t3_home: home.root.join(".t3"),
        antigravity_conversations: home.root.join(".gemini/antigravity-cli/conversations"),
        antigravity_state: home.root.join(".ironclaw").join("antigravity"),
    }))
}

async fn imported_thread(engine: &Engine, native: &str) -> ThreadRecord {
    let owner = ProfileOwner::from(&scope());
    let sources = engine
        .store()
        .imported_thread_sources(&owner)
        .await
        .unwrap();
    for id in sources.keys() {
        let t = engine
            .store()
            .thread(&ThreadId::new(id.as_str()).unwrap())
            .await
            .unwrap()
            .unwrap();
        if t.native_session_id.as_deref() == Some(native) {
            return t;
        }
    }
    panic!("no imported thread for {native}");
}

async fn inbox(engine: &Engine, thread: &ThreadId) -> (InboxState, Option<InboxStatus>) {
    let owner = ProfileOwner::from(&scope());
    let store = engine.store();
    let threads = store.inbox_threads(&owner).await.unwrap();
    let t = threads.iter().find(|t| &t.thread_id == thread).unwrap();
    let records = store.inbox_records(&owner).await.unwrap();
    classify(
        &t.facts,
        records.get(thread.as_str()),
        store.inbox_epoch().await.unwrap(),
        now_ms(),
    )
}

async fn wait_for(cond: impl Fn() -> bool) {
    for _ in 0..400 {
        if cond() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("condition not reached");
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

#[tokio::test]
async fn terminal_sessions_import_settled_once_grow_and_resume_natively() {
    let home = home();
    let engine = engine(&home).await;
    // A Claude session this app started already has its thread.
    let mut own = ThreadRecord::new(
        ThreadId::new("own-thread").unwrap(),
        scope(),
        RuntimeId::new("claude-cli").unwrap(),
    );
    own.native_session_id = Some("zlo-own".into());
    engine.store().ensure_thread(&own).await.unwrap();

    // Codex named the session, and named it again.
    std::fs::write(
        home.root.join(".codex/session_index.jsonl"),
        format!(
            "{{\"id\":\"{CODEX_SESSION}\",\"thread_name\":\"CI\"}}\n\
             {{\"id\":\"{CODEX_SESSION}\",\"thread_name\":\"Red CI on main\"}}\n{{\"id\""
        ),
    )
    .unwrap();

    let importer = importer(&home);
    let counts = importer
        .run(&engine, &scope(), ImportTrigger::Manual)
        .await
        .unwrap();
    assert_eq!(
        counts[CLAUDE_CODE],
        SessionImportCounts {
            // The session under the app's own folder is listed, then skipped
            // by the folder it recorded (no name-prefix skip: that hid
            // siblings such as `~/.zlo-archive`).
            found: 4,
            imported: 1,
            skipped: 3,
            ..SessionImportCounts::default()
        },
        "the app's own sessions and the empty one are skipped"
    );
    assert_eq!(
        counts[CODEX],
        SessionImportCounts {
            found: 3,
            imported: 1,
            skipped: 2,
            ..SessionImportCounts::default()
        },
        "the app's own rollout and the spawned one are skipped"
    );

    // Real threads on the CLI runtimes, keyed by the native ids, original
    // times, and in the Settled shelf with nothing to see.
    let claude = imported_thread(&engine, CLAUDE_SESSION).await;
    assert_eq!(claude.runtime_id.as_str(), "claude-cli");
    assert_eq!(claude.title.as_deref(), Some("Fix the flaky login test"));
    assert_eq!(claude.created_at, 1_790_848_800_000);
    let codex = imported_thread(&engine, CODEX_SESSION).await;
    assert_eq!(codex.runtime_id.as_str(), "codex");
    assert_eq!(codex.title.as_deref(), Some("Red CI on main"));
    for t in [&claude, &codex] {
        assert_eq!(
            inbox(&engine, &t.thread_id).await,
            (InboxState::Settled, None)
        );
    }
    let sources = engine
        .store()
        .imported_thread_sources(&ProfileOwner::from(&scope()))
        .await
        .unwrap();
    // Each with the app it ran in, read from the file.
    let claude_source = &sources[claude.thread_id.as_str()];
    assert_eq!(
        (claude_source.source.as_str(), claude_source.app),
        (CLAUDE_CODE, Some(ImportedApp::T3Code))
    );
    let codex_source = &sources[codex.thread_id.as_str()];
    assert_eq!(
        (codex_source.source.as_str(), codex_source.app),
        (CODEX, Some(ImportedApp::Terminal))
    );

    // History through the drivers, original timestamps on each message.
    let history = engine.external_history(&claude).await.unwrap();
    assert_eq!(
        history.iter().map(|m| m.text.as_str()).collect::<Vec<_>>(),
        ["Fix the flaky login test", "Fixed: a race in the fixture."]
    );
    assert_eq!(history[0].at, Some(1_790_848_800_000));
    let history = engine.external_history(&codex).await.unwrap();
    let visible: Vec<_> = history
        .iter()
        .filter(|m| !m.hidden)
        .map(|m| (m.role, m.text.as_str()))
        .collect();
    assert_eq!(
        visible,
        [
            (HistoryRole::User, "Why is CI red?"),
            (HistoryRole::Assistant, "A snapshot drifted.")
        ]
    );
    assert!(history.iter().all(|m| m.at.is_some()));

    // A rerun changes nothing.
    let again = importer
        .run(&engine, &scope(), ImportTrigger::Manual)
        .await
        .unwrap();
    assert_eq!(again[CLAUDE_CODE].imported + again[CODEX].imported, 0);
    assert_eq!(again[CLAUDE_CODE].unchanged, 1);
    assert_eq!(again[CODEX].unchanged, 1);
    assert_eq!(engine.external_history(&codex).await.unwrap().len(), 3);

    // Both sessions went on in the terminal: new messages come in, the
    // threads stay settled.
    tokio::time::sleep(Duration::from_millis(20)).await;
    append_lines(
        &home.claude_transcript,
        &[claude_row(
            "user",
            CLAUDE_SESSION,
            &home.app,
            "2026-10-01T11:00:00.000Z",
            "and signup",
        )],
    );
    append_lines(
        &home.codex_rollout,
        &[
            codex_message("user", "2026-10-02T10:00:00.000Z", "Now the lint job"),
            codex_message("assistant", "2026-10-02T10:00:05.000Z", "Fixed too."),
        ],
    );
    let grown = importer
        .run(&engine, &scope(), ImportTrigger::Manual)
        .await
        .unwrap();
    assert_eq!((grown[CLAUDE_CODE].updated, grown[CODEX].updated), (1, 1));
    let history = engine.external_history(&codex).await.unwrap();
    assert_eq!(history.len(), 5, "growth appended once");
    assert_eq!(history[4].text, "Fixed too.");
    for t in [&claude, &codex] {
        assert_eq!(
            inbox(&engine, &t.thread_id).await,
            (InboxState::Settled, None)
        );
    }

    // A message sent here resumes the CLI's own session from its folder,
    // and the thread leaves the shelf like any thread.
    let app = ironclaw_host_os::file::real_path(&home.app).unwrap();
    let claude = imported_thread(&engine, CLAUDE_SESSION).await;
    engine.user_turn(&claude, "continue").await.unwrap();
    wait_for(|| read(&home.claude_log).contains("cwd ")).await;
    let log = read(&home.claude_log);
    assert!(log.contains(&format!("--resume {CLAUDE_SESSION}")), "{log}");
    assert!(log.contains(&format!("cwd {}", app.display())), "{log}");
    assert_ne!(
        inbox(&engine, &claude.thread_id).await.0,
        InboxState::Settled
    );

    let codex = imported_thread(&engine, CODEX_SESSION).await;
    engine.user_turn(&codex, "continue").await.unwrap();
    wait_for(|| read(&home.codex_log).contains("turn/start")).await;
    let log = read(&home.codex_log);
    assert!(log.contains(r#""method":"thread/resume""#), "{log}");
    assert!(
        log.contains(&format!(r#""threadId":"{CODEX_SESSION}""#)),
        "{log}"
    );
    assert!(
        log.contains(&format!(r#""cwd":"{}""#, app.display())),
        "{log}"
    );
    assert_ne!(
        inbox(&engine, &codex.thread_id).await.0,
        InboxState::Settled
    );
}

#[tokio::test]
async fn settings_and_triggers_decide_what_runs() {
    let home = home();
    let engine = engine(&home).await;
    let importer = importer(&home);
    // Codex off: only Claude sessions come in; the launch run happens once.
    let status = importer
        .request(
            &engine,
            &scope(),
            &SessionImportRequest {
                sources: [(CODEX.to_string(), false)].into(),
                run: Some(ImportTrigger::Launch),
                ..SessionImportRequest::default()
            },
        )
        .await
        .unwrap();
    assert!(
        !status
            .sources
            .iter()
            .find(|s| s.source == CODEX)
            .unwrap()
            .enabled
    );
    wait_for(|| !importer.is_running()).await;
    let status = importer
        .status(&engine, &ProfileOwner::from(&scope()))
        .await
        .unwrap();
    assert!(status.last_run_at.is_some());
    let claude = status
        .sources
        .iter()
        .find(|s| s.source == CLAUDE_CODE)
        .unwrap();
    assert!(claude.available && claude.enabled);
    // No thread owns `zlo-own` here, so it is a terminal session too.
    assert_eq!(claude.counts.unwrap().imported, 2);
    assert_eq!(
        status
            .sources
            .iter()
            .find(|s| s.source == CODEX)
            .unwrap()
            .counts,
        None
    );

    // A second launch is not due; a background run waits its interval.
    let before = status.last_run_at;
    for trigger in [ImportTrigger::Launch, ImportTrigger::Background] {
        importer
            .request(
                &engine,
                &scope(),
                &SessionImportRequest {
                    run: Some(trigger),
                    ..SessionImportRequest::default()
                },
            )
            .await
            .unwrap();
        wait_for(|| !importer.is_running()).await;
    }
    let status = importer
        .status(&engine, &ProfileOwner::from(&scope()))
        .await
        .unwrap();
    assert_eq!(status.last_run_at, before);

    // An unknown source is a correctable error.
    let bad = importer
        .request(
            &engine,
            &scope(),
            &SessionImportRequest {
                sources: [("cursor".to_string(), true)].into(),
                ..SessionImportRequest::default()
            },
        )
        .await;
    assert!(bad.is_err());
}

/// First-run setup: the folders sessions ran in, then an import limited to
/// the picked folders, then every folder again.
#[tokio::test]
async fn projects_list_session_folders_and_limit_what_is_imported() {
    let home = home();
    let lib = home.root.join("work").join("lib");
    std::fs::create_dir_all(lib.join(".git")).unwrap();
    std::fs::write(
        lib.join(".git").join("config"),
        "[remote \"origin\"]\n\turl = git@github.com:acme/lib.git\n",
    )
    .unwrap();
    let lib_session = "9c1d2c3e-1111-4222-8333-444455557777";
    write_lines(
        &home
            .root
            .join(".claude")
            .join("projects")
            .join(ironclaw_cli_providers::claude::project_dir_name(&lib))
            .join(format!("{lib_session}.jsonl")),
        &[claude_row(
            "user",
            lib_session,
            &lib,
            "2026-10-03T10:00:00.000Z",
            "Bump the version",
        )],
    );
    // A Codex session started in `lib` that moved on to another folder:
    // listed and imported by the folder it started in.
    let moved = "01a19dc0-0000-7000-8000-0000000000aa";
    let elsewhere = home.root.join("work").join("elsewhere");
    write_lines(
        &home
            .root
            .join(".codex")
            .join("sessions")
            .join("2026")
            .join("10")
            .join("03")
            .join(format!("rollout-2026-10-03T11-00-00-{moved}.jsonl")),
        &[
            codex_meta(moved, &lib, "codex_cli_rs", serde_json::json!("cli")),
            codex_message("user", "2026-10-03T11:00:02.000Z", "Release it"),
            serde_json::json!({
                "timestamp": "2026-10-03T11:00:03.000Z", "type": "turn_context",
                "payload": {"cwd": elsewhere, "model": "gpt-x"},
            })
            .to_string(),
            codex_message("assistant", "2026-10-03T11:00:09.000Z", "Released."),
        ],
    );
    let engine = engine(&home).await;
    let importer = importer(&home);
    let owner = ProfileOwner::from(&scope());

    let listed = importer.projects(&engine, &owner).await.unwrap();
    assert!(!listed.truncated);
    let app_path = home.app.to_str().unwrap();
    let lib_path = lib.to_str().unwrap();
    let paths: Vec<&str> = listed.projects.iter().map(|p| p.path.as_str()).collect();
    assert_eq!(paths.len(), 2, "only the two work folders: {paths:?}");
    let app = listed.projects.iter().find(|p| p.path == app_path).unwrap();
    assert_eq!(app.title, "app");
    assert_eq!(
        app.sources,
        vec![CLAUDE_CODE.to_string(), CODEX.to_string()]
    );
    // Two Claude sessions with a folder (the empty one names none) and one
    // terminal Codex rollout; the app's own and the spawned rollout are out.
    assert_eq!(app.thread_count, 3);
    assert_eq!(app.git, None, "not a checkout");
    assert!(!app.imported);
    let lib_row = listed.projects.iter().find(|p| p.path == lib_path).unwrap();
    assert_eq!(
        lib_row.sources,
        vec![CLAUDE_CODE.to_string(), CODEX.to_string()]
    );
    assert_eq!(lib_row.thread_count, 2);
    let git = lib_row.git.clone().unwrap();
    assert_eq!(git.repository.as_deref(), Some("acme/lib"));
    assert_eq!(git.remote_key.as_deref(), Some("github.com/acme/lib"));

    // Pick only `lib`: its session comes in, `app`'s do not.
    let status = importer
        .request(
            &engine,
            &scope(),
            &SessionImportRequest {
                projects: Some(ProjectSelection::Only([lib_path.to_string()].into())),
                run: Some(ImportTrigger::Manual),
                ..SessionImportRequest::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(status.projects, Some([lib_path.to_string()].into()));
    assert!(status.started, "this request started the run");
    wait_for(|| !importer.is_running()).await;
    let status = importer.status(&engine, &owner).await.unwrap();
    let counts = |source: &str| {
        status
            .sources
            .iter()
            .find(|s| s.source == source)
            .unwrap()
            .counts
            .unwrap()
    };
    assert_eq!(counts(CLAUDE_CODE).imported, 1);
    assert_eq!(counts(CODEX).imported, 1, "the session that moved on");
    let imported = imported_thread(&engine, lib_session).await;
    assert_eq!(imported.title.as_deref(), Some("Bump the version"));
    let listed = importer.projects(&engine, &owner).await.unwrap();
    let marked: Vec<(&str, bool)> = listed
        .projects
        .iter()
        .map(|p| (p.path.as_str(), p.imported))
        .collect();
    assert!(marked.contains(&(lib_path, true)) && marked.contains(&(app_path, false)));

    // Every folder again: what was left out for its folder comes in now.
    importer
        .request(
            &engine,
            &scope(),
            &SessionImportRequest {
                projects: Some(ProjectSelection::All),
                run: Some(ImportTrigger::Manual),
                ..SessionImportRequest::default()
            },
        )
        .await
        .unwrap();
    wait_for(|| !importer.is_running()).await;
    let status = importer.status(&engine, &owner).await.unwrap();
    assert_eq!(status.projects, None);
    let claude = status
        .sources
        .iter()
        .find(|s| s.source == CLAUDE_CODE)
        .unwrap()
        .counts
        .unwrap();
    assert_eq!(claude.imported, 2, "the two app sessions");
    imported_thread(&engine, CLAUDE_SESSION).await;
    imported_thread(&engine, CODEX_SESSION).await;
}

fn history_texts(history: &[ironclaw_orchestrator::runtime::HistoryMessage]) -> Vec<String> {
    history
        .iter()
        .filter(|m| !m.hidden)
        .map(|m| m.text.clone())
        .collect()
}

/// Replace `path` by a new file (new inode), as editors and log rotation do.
fn rotate(path: &Path, lines: &[String], newline_at_end: bool) {
    let tmp = path.with_extension("tmp");
    let mut body = lines.join("\n");
    if newline_at_end {
        body.push('\n');
    }
    std::fs::write(&tmp, body).unwrap();
    std::fs::rename(&tmp, path).unwrap();
}

fn rollout_lines(app: &Path, extra: &[String]) -> Vec<String> {
    let mut lines = vec![
        codex_meta(CODEX_SESSION, app, "codex_cli_rs", serde_json::json!("cli")),
        codex_message("user", "2026-10-02T09:00:02.000Z", "Why is CI red?"),
        codex_message(
            "assistant",
            "2026-10-02T09:00:09.000Z",
            "A snapshot drifted.",
        ),
    ];
    lines.extend(extra.iter().cloned());
    lines
}

#[tokio::test]
async fn rewritten_rotated_and_truncated_rollouts_keep_history_and_add_once() {
    let home = home();
    let engine = engine(&home).await;
    let importer = importer(&home);
    let caller = scope();
    let run = || importer.run(&engine, &caller, ImportTrigger::Manual);
    rotate(&home.codex_rollout, &rollout_lines(&home.app, &[]), true);
    run().await.unwrap();
    let codex = imported_thread(&engine, CODEX_SESSION).await;
    let texts = || async { history_texts(&engine.external_history(&codex).await.unwrap()) };
    assert_eq!(texts().await, ["Why is CI red?", "A snapshot drifted."]);

    // Rewritten in place with the same size and mtime: still noticed.
    let before = std::fs::metadata(&home.codex_rollout).unwrap();
    let body = std::fs::read_to_string(&home.codex_rollout)
        .unwrap()
        .replace("A snapshot drifted.", "A snapshot DRIFTED.");
    std::fs::write(&home.codex_rollout, body).unwrap();
    std::fs::File::options()
        .write(true)
        .open(&home.codex_rollout)
        .unwrap()
        .set_modified(before.modified().unwrap())
        .unwrap();
    let after = std::fs::metadata(&home.codex_rollout).unwrap();
    assert_eq!(
        (before.len(), before.modified().unwrap()),
        (after.len(), after.modified().unwrap())
    );
    assert_eq!(run().await.unwrap()[CODEX].updated, 1);
    assert_eq!(
        texts().await,
        [
            "Why is CI red?",
            "A snapshot drifted.",
            "A snapshot DRIFTED."
        ],
        "what was imported stays; the new text is added"
    );
    assert_eq!(run().await.unwrap()[CODEX].unchanged, 1);

    // Rotated to a new file holding the old turns plus a new one: only
    // the new turn is added.
    let turn = [
        codex_message("user", "2026-10-02T10:00:00.000Z", "Now the lint job"),
        codex_message("assistant", "2026-10-02T10:00:05.000Z", "Fixed too."),
    ];
    let mut rotated = rollout_lines(&home.app, &turn);
    rotated[2] = codex_message(
        "assistant",
        "2026-10-02T09:00:09.000Z",
        "A snapshot DRIFTED.",
    );
    rotate(&home.codex_rollout, &rotated, true);
    assert_eq!(run().await.unwrap()[CODEX].updated, 1);
    assert_eq!(
        texts().await,
        [
            "Why is CI red?",
            "A snapshot drifted.",
            "A snapshot DRIFTED.",
            "Now the lint job",
            "Fixed too."
        ]
    );

    // Truncated to its first prompt: nothing is lost, nothing repeated, and
    // the next growth is read from a line boundary.
    std::fs::write(
        &home.codex_rollout,
        format!("{}\n", rollout_lines(&home.app, &[])[..2].join("\n")),
    )
    .unwrap();
    run().await.unwrap();
    assert_eq!(texts().await.len(), 5);
    append_lines(
        &home.codex_rollout,
        &[codex_message(
            "user",
            "2026-10-02T11:00:00.000Z",
            "And the docs",
        )],
    );
    run().await.unwrap();
    assert_eq!(texts().await.len(), 6);
    assert_eq!(texts().await[5], "And the docs");

    // A replacement whose last line is still being written: that line
    // waits until it is complete, then comes in once.
    let mut torn = rollout_lines(&home.app, &[]);
    torn.push(codex_message(
        "user",
        "2026-10-02T11:00:00.000Z",
        "And the docs",
    ));
    torn.push(codex_message("user", "2026-10-02T12:00:00.000Z", "Ship it"));
    let last = torn.pop().unwrap();
    let cut = last.len() / 2;
    torn.push(last[..cut].to_string());
    rotate(&home.codex_rollout, &torn, false);
    run().await.unwrap();
    assert_eq!(texts().await.len(), 6, "a torn line is not read");
    let mut body = std::fs::read_to_string(&home.codex_rollout).unwrap();
    body.push_str(&last[cut..]);
    body.push('\n');
    std::fs::write(&home.codex_rollout, body).unwrap();
    run().await.unwrap();
    let all = texts().await;
    assert_eq!(all.len(), 7, "{all:?}");
    assert_eq!(all[6], "Ship it");
    assert_eq!(all.iter().filter(|t| *t == "And the docs").count(), 1);

    // A rotated Claude transcript is counted again from its start.
    let mut lines: Vec<String> = std::fs::read_to_string(&home.claude_transcript)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    lines.push(claude_row(
        "user",
        CLAUDE_SESSION,
        &home.app,
        "2026-10-01T12:00:00.000Z",
        "More",
    ));
    rotate(&home.claude_transcript, &lines, true);
    assert_eq!(run().await.unwrap()[CLAUDE_CODE].updated, 1);
}

#[tokio::test]
async fn imported_sessions_refuse_a_missing_or_replaced_folder() {
    let home = home();
    let engine = engine(&home).await;
    importer(&home)
        .run(&engine, &scope(), ImportTrigger::Manual)
        .await
        .unwrap();
    let claude = imported_thread(&engine, CLAUDE_SESSION).await;
    let codex = imported_thread(&engine, CODEX_SESSION).await;

    // The worktree is gone: the turn fails with a message the person can
    // act on, and no CLI starts anywhere else.
    std::fs::remove_dir_all(&home.app).unwrap();
    for thread in [&claude, &codex] {
        let error = engine.user_turn(thread, "continue").await.unwrap_err();
        let shown = error.to_string();
        assert!(shown.contains("no longer exists"), "{shown}");
        assert!(error.is_correctable(), "{error:?}");
        assert!(
            !shown.contains(home.root.to_str().unwrap()),
            "no host path: {shown}"
        );
    }
    // Another folder at the same path is not the session's folder.
    std::fs::create_dir_all(&home.app).unwrap();
    for thread in [&claude, &codex] {
        let error = engine.user_turn(thread, "continue").await.unwrap_err();
        assert!(error.to_string().contains("replaced"), "{error}");
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(read(&home.claude_log).is_empty(), "claude never started");
    assert!(
        !read(&home.codex_log).contains("thread/"),
        "codex never resumed"
    );
}

#[tokio::test]
async fn discovery_ignores_symlinks_and_special_files() {
    let home = home();
    let engine = engine(&home).await;
    let projects = home.root.join(".claude").join("projects");
    let app_dir = projects.join(ironclaw_cli_providers::claude::project_dir_name(&home.app));
    // A transcript outside the session folders, reached through a linked
    // project folder and a linked file.
    let outside = home.root.join("outside").join("proj");
    let stray = "9e9e9e9e-0000-4000-8000-000000000009";
    write_lines(
        &outside.join(format!("{stray}.jsonl")),
        &[claude_row(
            "user",
            stray,
            &home.app,
            "2026-10-01T08:00:00.000Z",
            "secret plans",
        )],
    );
    std::os::unix::fs::symlink(&outside, projects.join("-linked")).unwrap();
    std::os::unix::fs::symlink(
        outside.join(format!("{stray}.jsonl")),
        app_dir.join(format!("{stray}.jsonl")),
    )
    .unwrap();
    // A FIFO with a transcript's name: opening it for reading would block.
    let fifo = app_dir.join("fifo-0000.jsonl");
    let made = std::process::Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .unwrap();
    assert!(made.success());
    // A linked rollout.
    let day = home.codex_rollout.parent().unwrap();
    let linked = "01a19dc0-0000-7000-8000-00000000000a";
    let target = home.root.join("outside").join("rollout.jsonl");
    write_lines(
        &target,
        &[
            codex_meta(linked, &home.app, "codex_cli_rs", serde_json::json!("cli")),
            codex_message("user", "2026-10-02T07:00:00.000Z", "outside"),
        ],
    );
    std::os::unix::fs::symlink(
        &target,
        day.join(format!("rollout-2026-10-02T07-00-00-{linked}.jsonl")),
    )
    .unwrap();

    let counts = tokio::time::timeout(
        Duration::from_secs(30),
        importer(&home).run(&engine, &scope(), ImportTrigger::Manual),
    )
    .await
    .expect("a FIFO never blocks the scan")
    .unwrap();
    // Only the regular transcripts (four, the one under the app's own folder
    // included) and the three regular rollouts.
    assert_eq!(counts[CLAUDE_CODE].found, 4, "{counts:?}");
    assert_eq!(counts[CODEX].found, 3, "{counts:?}");
    let owner = ProfileOwner::from(&scope());
    let claude = engine
        .store()
        .import_ledger(&owner, CLAUDE_CODE)
        .await
        .unwrap();
    let codex = engine.store().import_ledger(&owner, CODEX).await.unwrap();
    assert!(!claude.contains_key(stray) && !codex.contains_key(linked));
    assert!(
        !claude.contains_key("own-2"),
        "never from the app's own folder"
    );
}
