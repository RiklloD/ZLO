// arch-exempt: large_file, one fake-CLI suite for the Claude driver (turns, steering, skill listing) awaits a split by concern, plan #25
//! The Claude driver against a fake `claude` script: arguments (fail-closed
//! tool flags, session start then resume), stream folding into outcome,
//! usage and telemetry, Stop killing the whole process group, and the
//! approval bridge (hook registration, allow and timeout-deny answers, live
//! text, the per-turn MCP token).
// The agent CLIs here are stand-ins written in `sh`, which Windows cannot
// start as programs.
#![cfg(unix)]
#![deny(clippy::let_underscore_must_use)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use async_trait::async_trait;
use ironclaw_cli_providers::bridge::{CliBridge, GateAnswer, LiveEvent, SessionGrant};
use ironclaw_cli_providers::claude::{ClaudeCliConfig, ClaudeCliRuntime, SkillListing};
use ironclaw_cli_providers::skill_listing::CliSkillUsage;
use ironclaw_filesystem::{InMemoryBackend, ScopedFilesystem};
use ironclaw_host_api::ids::{TenantId, ThreadId, UserId};
use ironclaw_host_api::mount::{MountGrant, MountPermissions, MountView};
use ironclaw_host_api::path::{MountAlias, VirtualPath};
use ironclaw_host_api::turn::DenialFeedback;
use ironclaw_orchestrator::model::{Millis, RuntimeId, ThreadRecord, ThreadScope};
use ironclaw_orchestrator::runtime::*;
use ironclaw_orchestrator::telemetry::TurnTelemetry;
use ironclaw_skills::usage::{
    FilesystemSkillUsageStore, SkillPin, SkillUsageName, SkillUsageObservation, SkillUsageOwner,
    SkillUsageSource, SkillUsageStore,
};

#[derive(Default)]
struct Recorder {
    finished: Mutex<Vec<TurnOutcome>>,
    unread: Mutex<Vec<String>>,
    /// Report every unread steer back as not kept (a failing queue).
    refuse_steers: std::sync::atomic::AtomicBool,
    telemetry: Mutex<Vec<TurnTelemetry>>,
    /// `Settings::idle_compact_claude` as the engine would read it.
    idle_compact: std::sync::atomic::AtomicBool,
}

#[async_trait]
impl TurnEventSink for Recorder {
    async fn turn_started(&self, _: &ThreadId, _: Option<String>, _: Millis) {}
    async fn turn_finished(
        &self,
        _: &ThreadId,
        _: Option<String>,
        outcome: TurnOutcome,
        _: Millis,
    ) {
        self.finished.lock().unwrap().push(outcome);
    }
    async fn turn_telemetry(&self, _: &ThreadId, telemetry: TurnTelemetry, _: Millis) {
        self.telemetry.lock().unwrap().push(telemetry);
    }
    async fn idle_compact_enabled(&self) -> bool {
        self.idle_compact.load(std::sync::atomic::Ordering::SeqCst)
    }
    async fn steers_unread(
        &self,
        _: &ThreadId,
        run_id: &str,
        steers: Vec<UnreadSteer>,
    ) -> SteerRecovery {
        assert!(
            self.finished.lock().unwrap().is_empty(),
            "reported before the turn ends"
        );
        assert!(!run_id.is_empty());
        self.unread
            .lock()
            .unwrap()
            .extend(steers.iter().map(|s| s.text.clone()));
        let refuse = self.refuse_steers.load(std::sync::atomic::Ordering::SeqCst);
        SteerRecovery {
            undelivered: if refuse { steers } else { Vec::new() },
        }
    }
}

const ANSWER: &str = r#"#!/bin/sh
{ echo "$@" | tr '\n' ' '; echo; } >> "$ARGS_LOG"
read -r _line
mkdir -p "$TRANSCRIPT_DIR" && echo '{"type":"user","message":{"role":"user","content":"hi"}}' > "$TRANSCRIPT_DIR/$SESSION.jsonl"
echo '{"type":"system","subtype":"init","cwd":"/w","session_id":"s","tools":[],"mcp_servers":[],"model":"claude-haiku-5-5","permissionMode":"default"}'
echo '{"type":"stream_event","event":{"type":"message_start","message":{"model":"claude-haiku-5-5","usage":{"input_tokens":10,"cache_read_input_tokens":600,"cache_creation_input_tokens":390,"output_tokens":1}}},"session_id":"s","uuid":"u1"}'
echo '{"type":"rate_limit_event","rate_limit_info":{"status":"allowed","unifiedWindows":{"five_hour":{"utilization":0.42,"resetsAt":1900000000}}},"session_id":"s"}'
echo '{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hel"}},"session_id":"s","uuid":"u2"}'
sleep 0.5
echo '{"type":"stream_event","event":{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":50}},"session_id":"s","uuid":"u3"}'
echo '{"type":"stream_event","event":{"type":"message_stop"},"session_id":"s","uuid":"u4"}'
echo '{"type":"assistant","message":{"id":"m","type":"message","role":"assistant","model":"claude-haiku-5-5","content":[{"type":"text","text":"Hello"}],"usage":{"input_tokens":10,"cache_read_input_tokens":600,"cache_creation_input_tokens":390,"output_tokens":50}},"session_id":"s","uuid":"u5"}'
echo '{"type":"result","subtype":"success","is_error":false,"duration_ms":600,"duration_api_ms":500,"num_turns":1,"result":"Hello","session_id":"s","total_cost_usd":0.01,"usage":{"input_tokens":10,"cache_read_input_tokens":600,"cache_creation_input_tokens":390,"output_tokens":50},"modelUsage":{"claude-haiku-5-5":{"inputTokens":10,"outputTokens":50,"cacheReadInputTokens":600,"cacheCreationInputTokens":390,"webSearchRequests":0,"costUSD":0.01,"contextWindow":200000,"maxOutputTokens":32000}}}'
"#;

/// `/compact` sent as a turn: the summarizing call reads the whole context,
/// then the boundary says what it left.
const COMPACT: &str = r#"#!/bin/sh
read -r _line
echo '{"type":"assistant","message":{"id":"m","type":"message","role":"assistant","model":"claude-haiku-5-5","content":[{"type":"text","text":"summary"}],"usage":{"input_tokens":10,"cache_read_input_tokens":170000,"cache_creation_input_tokens":0,"output_tokens":900}},"session_id":"s","uuid":"a1"}'
echo '{"type":"system","subtype":"compact_boundary","session_id":"s","uuid":"b","compact_metadata":{"pre_tokens":170010,"post_tokens":9000,"trigger":"manual"}}'
echo '{"type":"result","subtype":"success","is_error":false,"duration_ms":600,"duration_api_ms":500,"num_turns":1,"result":"","session_id":"s","total_cost_usd":0.01,"usage":{"input_tokens":10,"cache_read_input_tokens":170000,"cache_creation_input_tokens":0,"output_tokens":900},"modelUsage":{"claude-haiku-5-5":{"inputTokens":10,"outputTokens":900,"cacheReadInputTokens":170000,"cacheCreationInputTokens":0,"webSearchRequests":0,"costUSD":0.01,"contextWindow":200000,"maxOutputTokens":32000}}}'
"#;

const HANG: &str = r#"#!/bin/sh
read -r _line
sleep 30 &
echo $! > "$CHILD_PID"
wait
"#;

fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, body).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

fn runtime(dir: &Path, binary: PathBuf, sink: &Arc<Recorder>) -> ClaudeCliRuntime {
    bridged_runtime(dir, binary, sink, None)
}

fn bridged_runtime(
    dir: &Path,
    binary: PathBuf,
    sink: &Arc<Recorder>,
    bridge: Option<Arc<CliBridge>>,
) -> ClaudeCliRuntime {
    configured_runtime(dir, binary, sink, bridge, None)
}

/// A runtime that asks its binary whether it knows the thinking flag, as
/// production does.
fn configured_runtime_probing(
    dir: &Path,
    binary: PathBuf,
    sink: &Arc<Recorder>,
) -> ClaudeCliRuntime {
    let sink: Weak<dyn TurnEventSink> = Arc::downgrade(sink) as Weak<dyn TurnEventSink>;
    ClaudeCliRuntime::new(claude_config(dir, binary, None), sink, None).unwrap()
}

fn configured_runtime(
    dir: &Path,
    binary: PathBuf,
    sink: &Arc<Recorder>,
    bridge: Option<Arc<CliBridge>>,
    autocompact: Option<u64>,
) -> ClaudeCliRuntime {
    let sink: Weak<dyn TurnEventSink> = Arc::downgrade(sink) as Weak<dyn TurnEventSink>;
    ClaudeCliRuntime::new(claude_config(dir, binary, autocompact), sink, bridge)
        .unwrap()
        .with_thinking_summaries(false)
}

fn claude_config(dir: &Path, binary: PathBuf, autocompact: Option<u64>) -> ClaudeCliConfig {
    ClaudeCliConfig {
        runtime_id: "claude-cli".into(),
        display_name: "Claude CLI".into(),
        binary,
        config_dir: None,
        work_dir: dir.join("work"),
        login_file: dir.join(".claude.json"),
        projects_dir: dir.join("projects"),
        usage_file: Some(dir.join("usage").join("claude-cli.json")),
        autocompact,
        artifacts: false,
        skills: SkillListing::default(),
    }
}

async fn thread(rt: &ClaudeCliRuntime) -> ThreadRecord {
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
            model: Some("claude-haiku-5-5".into()),
            idempotency_key: "k".into(),
        })
        .await
        .unwrap();
    let mut record = ThreadRecord::new(
        created.thread_id,
        scope,
        RuntimeId::new("claude-cli").unwrap(),
    );
    record.native_session_id = created.native_session_id;
    record.model = created.model;
    record
}

fn input() -> TurnInput {
    TurnInput {
        text: "hi".into(),
        memory: None,
        origin: TurnOrigin::DelegatedBrief,
        model: None,
        goal: None,
        effort: None,
        profile: None,
        files: Vec::new(),
        work_dir: None,
        linked_machines: None,
        holds: None,
        briefing: None,
    }
}

async fn wait_for(cond: impl Fn() -> bool) {
    for _ in 0..200 {
        if cond() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("condition not reached");
}

/// A CLI that knows `--thinking-display` (it refuses an invalid value and
/// names the choices) is asked for thinking summaries once the background
/// probe has answered; one that only exits 0 for `--version` (2.1.70) is
/// never handed the flag, and its turns still run. No turn waits for the
/// probe, and each binary is asked once.
#[tokio::test]
async fn thinking_summaries_are_asked_for_only_where_the_cli_knows_the_flag() {
    for knows in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let sink = Arc::new(Recorder::default());
        let log = dir.path().join("args.log");
        let probes = dir.path().join("probes.log");
        let refuse = if knows {
            "case \"$1\" in --thinking-display=summarized) ;; --thinking-display=*) echo \"error: option '--thinking-display <display>' argument is invalid. Allowed choices are summarized, omitted, highlights.\" >&2; exit 1;; esac; "
        } else {
            ""
        };
        let body = ANSWER
            .replacen(
                "#!/bin/sh\n",
                &format!(
                    "#!/bin/sh\nif [ \"$2\" = \"--version\" ]; then echo \"$1\" >> {probes}; {refuse}exit 0; fi\n",
                    probes = probes.display()
                ),
                1,
            )
            .replace("\"$ARGS_LOG\"", &log.display().to_string())
            .replace("mkdir -p \"$TRANSCRIPT_DIR\" && ", "")
            .replace(
                "echo '{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"hi\"}}' > \"$TRANSCRIPT_DIR/$SESSION.jsonl\"\n",
                "",
            );
        let rt = configured_runtime_probing(dir.path(), script(dir.path(), "claude", &body), &sink);
        rt.start_thinking_probe();
        let thread = thread(&rt).await;
        let flagged = |n: usize| {
            std::fs::read_to_string(&log)
                .unwrap()
                .lines()
                .nth(n)
                .is_some_and(|l| l.contains("--thinking-display=summarized"))
        };
        // The probe answers in tens of milliseconds; a turn takes ~0.5 s.
        let turns = if knows { 10 } else { 4 };
        for n in 0..turns {
            rt.start_turn(&thread, input()).await.unwrap();
            wait_for(|| sink.finished.lock().unwrap().len() == n + 1).await;
            if knows && flagged(n) {
                break;
            }
        }
        let args = std::fs::read_to_string(&log).unwrap();
        let turns: Vec<&str> = args.lines().collect();
        assert_eq!(
            turns
                .last()
                .is_some_and(|l| l.contains("--thinking-display=summarized")),
            knows,
            "knows: {knows}: {args}"
        );
        if !knows {
            assert_eq!(turns.len(), 4, "every turn ran");
        }
        let asked = std::fs::read_to_string(&probes).unwrap();
        assert_eq!(
            asked.lines().collect::<Vec<_>>(),
            ["--thinking-display=zlo-probe"]
        );
    }
}

#[tokio::test]
async fn turns_start_then_resume_fail_closed_and_report_telemetry() {
    let dir = tempfile::tempdir().unwrap();
    let sink = Arc::new(Recorder::default());
    let body = ANSWER.replacen(
        "{ echo",
        "{ printf 'entrypoint=%s ' \"$CLAUDE_CODE_ENTRYPOINT\"; echo",
        1,
    );
    let rt = runtime(dir.path(), script(dir.path(), "claude", &body), &sink);
    let thread = thread(&rt).await;
    let session = thread.native_session_id.clone().unwrap();
    let args_log = dir.path().join("args.log");
    let transcript_dir =
        dir.path()
            .join("projects")
            .join(ironclaw_cli_providers::claude::project_dir_name(
                &dir.path().join("work"),
            ));
    // SAFETY: only this test reads these variables, and they are set before its first spawn.
    unsafe {
        std::env::set_var("ARGS_LOG", &args_log);
        std::env::set_var("TRANSCRIPT_DIR", &transcript_dir);
        std::env::set_var("SESSION", &session);
    }

    for n in 1..=2 {
        // The second turn carries the thread's goal and recalled memory.
        let mut turn = input();
        turn.goal = (n == 2).then(|| "Ship stage 5".to_string());
        turn.memory = (n == 2).then(|| RecalledMemory {
            guidance: "Supermemory guidance".into(),
            recalled: Some("Recalled: the deploy key is in 1Password".into()),
        });
        let admission = rt.start_turn(&thread, turn).await.unwrap();
        assert!(matches!(
            admission,
            TurnAdmission::Started { run_id: Some(_) }
        ));
        wait_for(|| sink.finished.lock().unwrap().len() == n).await;
    }

    let args = std::fs::read_to_string(&args_log).unwrap();
    let lines: Vec<&str> = args.lines().collect();
    assert!(
        lines[0].contains(&format!("--session-id {session}")),
        "{}",
        lines[0]
    );
    assert!(
        lines[1].contains(&format!("--resume {session}")),
        "{}",
        lines[1]
    );
    // Every turn carries the orchestrator's subagent rules and the
    // tool-failure section; only the second carries the goal.
    assert!(
        lines[0].contains("--append-system-prompt")
            && lines[0].contains("## Subagents (T3 orchestrator)")
            && lines[0].contains("## When a Tool Fails"),
        "{}",
        lines[0]
    );
    assert!(!lines[0].contains("Ship stage 5"), "{}", lines[0]);
    assert!(!lines[0].contains("deploy key"), "{}", lines[0]);
    assert!(
        lines[1].contains("--append-system-prompt")
            && lines[1].contains("Ship stage 5")
            && lines[1].contains("Supermemory guidance"),
        "{}",
        lines[1]
    );
    // Recalled memories are data: never in the system prompt.
    assert!(!lines[1].contains("deploy key"), "{}", lines[1]);
    for line in &lines {
        assert!(line.starts_with("entrypoint=ironclaw "), "{line}");
        assert!(line.contains("--tools  --strict-mcp-config"), "{line}");
        assert!(line.contains("--permission-prompts none"), "{line}");
        assert!(line.contains("--model claude-haiku-5-5"), "{line}");
        // The CLI's own subagents are off: subagents are t3_delegate threads.
        // So are its artifact tools (about 12k tokens a turn).
        assert!(
            line.contains(
                "--disallowedTools Agent,Task,Workflow,SendMessage,ListAgents,TaskStop,\
                 Artifact,ArtifactComments,ArtifactData,ArtifactCheck,DesignSync"
            ),
            "{line}"
        );
        assert!(
            !line.contains("dangerously") && !line.contains("--allowedTools"),
            "{line}"
        );
    }

    let outcome = sink.finished.lock().unwrap()[1].clone();
    assert_eq!(outcome.status, TurnEndStatus::Completed);
    assert_eq!(outcome.final_text.as_deref(), Some("Hello"));
    let usage = outcome.usage.unwrap();
    assert_eq!(
        (usage.output_tokens, usage.context_window),
        (50, Some(200_000))
    );

    let t = sink.telemetry.lock().unwrap()[1].clone();
    assert_eq!(t.provider.as_deref(), Some("claude-cli"));
    assert_eq!(t.context_used, Some(1000));
    assert_eq!(t.context_max, Some(200_000));
    assert_eq!(t.context_pct(), Some(0.5));
    assert_eq!(t.cache_hit_rate, Some(0.6));
    // 50 tokens over ~0.5 s of streaming.
    let tps = t.tps.unwrap();
    assert!((40.0..=110.0).contains(&tps), "tps {tps}");

    // The CLI's own limit reading is kept for the Usage page.
    let saved: serde_json::Value = serde_json::from_slice(
        &std::fs::read(dir.path().join("usage").join("claude-cli.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(saved["windows"]["five_hour"]["utilization"], 0.42);

    let history = rt.history(&thread, 10).await.unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].role, HistoryRole::User);
}

/// The profile reaches the CLI: the session runs in the profile folder with
/// SOUL.md and the goal in its system prompt and the skills as a plugin; a
/// Stop restart keeps it; a session that began in the shared folder stays
/// there; a worktree-bound thread runs in its worktree; history finds a
/// transcript in either folder.
/// Ready means signed in: the CLI writes `.claude.json` either way.
#[tokio::test]
async fn the_catalog_is_ready_only_for_a_signed_in_login() {
    let dir = tempfile::tempdir().unwrap();
    let recorder = Arc::new(Recorder::default());
    let sink: Weak<dyn TurnEventSink> = Arc::downgrade(&recorder) as Weak<dyn TurnEventSink>;
    let scope = ThreadScope {
        tenant_id: TenantId::new("t").unwrap(),
        user_id: UserId::new("u").unwrap(),
        agent_id: None,
        project_id: None,
    };
    let rt = ClaudeCliRuntime::new(
        claude_config(dir.path(), dir.path().join("claude"), None),
        sink,
        None,
    )
    .unwrap();
    let login = dir.path().join(".claude.json");
    if std::env::var_os("ANTHROPIC_API_KEY").is_none() {
        std::fs::write(&login, r#"{"numStartups":1}"#).unwrap();
        assert!(
            !rt.catalog(&scope).await.unwrap()[0].authenticated,
            "a file is not a sign-in"
        );
    }
    std::fs::write(&login, r#"{"oauthAccount":{"accountUuid":"a"}}"#).unwrap();
    assert!(rt.catalog(&scope).await.unwrap()[0].authenticated);
}

#[tokio::test]
async fn a_compact_turn_reports_the_context_it_left() {
    let dir = tempfile::tempdir().unwrap();
    let sink = Arc::new(Recorder::default());
    let rt = runtime(dir.path(), script(dir.path(), "claude", COMPACT), &sink);
    let thread = thread(&rt).await;
    let mut turn = input();
    turn.text = "/compact".into();
    turn.origin = TurnOrigin::UserPrompt;
    rt.start_turn(&thread, turn).await.unwrap();
    wait_for(|| !sink.telemetry.lock().unwrap().is_empty()).await;
    let t = sink.telemetry.lock().unwrap()[0].clone();
    // Not the 170k the summarizing call read: the meter drops at once.
    assert_eq!(
        (t.context_used, t.context_max),
        (Some(9_000), Some(200_000))
    );
}

/// What the CLI prints for a login that expired: an ordinary result,
/// `subtype: success`, flagged `is_error`.
const SIGNED_OUT: &str = r#"#!/bin/sh
read -r _line
echo '{"type":"result","subtype":"success","is_error":true,"duration_ms":5,"duration_api_ms":0,"num_turns":1,"result":"Failed to authenticate: this login reached its time limit and cannot be renewed. Run `claude auth login` to sign in again","session_id":"s","total_cost_usd":0}'
"#;

/// A turn on an expired login fails naming the sign-in and how to renew
/// it, not "claude cli error (success)".
#[tokio::test]
async fn an_expired_login_fails_the_turn_naming_its_sign_in() {
    let dir = tempfile::tempdir().unwrap();
    let sink = Arc::new(Recorder::default());
    let rt = runtime(dir.path(), script(dir.path(), "claude", SIGNED_OUT), &sink);
    let thread = thread(&rt).await;
    rt.start_turn(&thread, input()).await.unwrap();
    wait_for(|| !sink.finished.lock().unwrap().is_empty()).await;
    let outcome = sink.finished.lock().unwrap()[0].clone();
    assert_eq!(outcome.status, TurnEndStatus::Failed);
    let error = outcome.error.unwrap_or_default();
    assert!(
        error.starts_with("claude cli: sign-in required") && error.contains("`claude auth login`"),
        "{error}"
    );
}

/// A turn that leaves a large context, then the idle `/compact` run on the
/// same session. The real CLI compacts, prints its result and then does not
/// exit on closed input; before the post-result grace every idle compaction
/// waited out its 4-minute timeout, was killed and logged as failed, and
/// the context meter never learned what it left. `@DIR@` is the test dir.
const IDLE_COMPACTS_THEN_LINGERS: &str = r#"#!/bin/sh
trap '' TERM
read -r prompt
case "$prompt" in
*/compact*)
  set -m
  sleep 600 &
  echo $! > @DIR@/background.pid
  set +m
  echo '{"type":"system","subtype":"compact_boundary","session_id":"s","uuid":"b","compact_metadata":{"pre_tokens":170010,"post_tokens":9000,"trigger":"manual"}}'
  echo '{"type":"result","subtype":"success","is_error":false,"duration_ms":600,"duration_api_ms":500,"num_turns":1,"result":"","session_id":"s","total_cost_usd":0.01,"usage":{"input_tokens":10,"cache_read_input_tokens":170000,"cache_creation_input_tokens":0,"output_tokens":900},"modelUsage":{"claude-haiku-5-5":{"inputTokens":10,"outputTokens":900,"cacheReadInputTokens":170000,"cacheCreationInputTokens":0,"webSearchRequests":0,"costUSD":0.01,"contextWindow":200000,"maxOutputTokens":32000}}}'
  while :; do sleep 1; done
  ;;
*)
  echo '{"type":"assistant","message":{"id":"m","type":"message","role":"assistant","model":"claude-haiku-5-5","content":[{"type":"text","text":"Done"}],"usage":{"input_tokens":10,"cache_read_input_tokens":170000,"cache_creation_input_tokens":0,"output_tokens":50}},"session_id":"s","uuid":"a1"}'
  echo '{"type":"result","subtype":"success","is_error":false,"duration_ms":600,"duration_api_ms":500,"num_turns":1,"result":"Done","session_id":"s","total_cost_usd":0.01,"usage":{"input_tokens":10,"cache_read_input_tokens":170000,"cache_creation_input_tokens":0,"output_tokens":50},"modelUsage":{"claude-haiku-5-5":{"inputTokens":10,"outputTokens":50,"cacheReadInputTokens":170000,"cacheCreationInputTokens":0,"webSearchRequests":0,"costUSD":0.01,"contextWindow":200000,"maxOutputTokens":32000}}}'
  ;;
esac
"#;

#[tokio::test]
async fn an_idle_compaction_whose_cli_outlives_its_result_still_succeeds() {
    let dir = tempfile::tempdir().unwrap();
    let sink = Arc::new(Recorder::default());
    sink.idle_compact
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let binary = script(
        dir.path(),
        "claude",
        &IDLE_COMPACTS_THEN_LINGERS.replace("@DIR@", &dir.path().display().to_string()),
    );
    let rt = runtime(dir.path(), binary, &sink)
        .with_idle_delay(Duration::from_millis(200))
        .with_exit_grace(Duration::from_millis(500));
    let thread = thread(&rt).await;
    rt.start_turn(&thread, input()).await.unwrap();
    wait_for(|| sink.finished.lock().unwrap().len() == 1).await;

    let log = dir.path().join("usage").join("compactions.jsonl");
    let started = std::time::Instant::now();
    wait_for(|| log.exists()).await;
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "compaction logged only after {:?}",
        started.elapsed()
    );
    let rows: Vec<serde_json::Value> = std::fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["ok"], true, "{:?}", rows[0]);
    assert_eq!(rows[0]["error"], serde_json::Value::Null);
    assert_eq!(rows[0]["tokensBefore"], 170_010);
    assert_eq!(rows[0]["tokensAfter"], 9_000);
    // The meter drops to what the compaction left, without a new turn.
    let last = sink.telemetry.lock().unwrap().last().cloned().unwrap();
    assert_eq!(last.context_used, Some(9_000));
    // No turn reports the compaction.
    assert_eq!(sink.finished.lock().unwrap().len(), 1);
    // The lingering CLI and its detached work were ended.
    let pid = std::fs::read_to_string(dir.path().join("background.pid")).unwrap();
    let pgid = std::process::Command::new("ps")
        .args(["-o", "pgid=", "-p", pid.trim()])
        .output()
        .unwrap();
    assert!(
        String::from_utf8_lossy(&pgid.stdout).trim().is_empty(),
        "detached background process {} survived the compaction",
        pid.trim()
    );
}

#[tokio::test]
async fn profile_soul_skills_and_folder_reach_the_cli() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("profile-args.log");
    let body = ANSWER
        .replace(
            "{ echo \"$@\" | tr '\\n' ' '; echo; } >> \"$ARGS_LOG\"",
            "{ printf 'PWD=%s ' \"$PWD\"; echo \"$@\" | tr '\\n' ' '; echo; } >> @LOG@",
        )
        .replace(
            "mkdir -p \"$TRANSCRIPT_DIR\" && echo '{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"hi\"}}' > \"$TRANSCRIPT_DIR/$SESSION.jsonl\"\n",
            "",
        )
        .replace("@LOG@", &log.display().to_string());
    let sink = Arc::new(Recorder::default());
    let rt = runtime(dir.path(), script(dir.path(), "claude", &body), &sink);
    let folder = dir.path().join("profile-folder");
    std::fs::create_dir_all(&folder).unwrap();
    let plugin = dir.path().join("cli-skills").join("builder");
    let profile = TurnProfile {
        soul: "You are the builder.".into(),
        folder: Some(folder.clone()),
        skills: Some(ProfileSkills {
            plugin_dir: plugin.clone(),
            index: String::new(),
            entries: Vec::new(),
        }),
    };

    let fresh = thread(&rt).await;
    let mut turn = input();
    turn.goal = Some("Ship it".into());
    turn.profile = Some(profile.clone());
    rt.start_turn(&fresh, turn).await.unwrap();
    wait_for(|| sink.finished.lock().unwrap().len() == 1).await;
    rt.steer(&fresh, "again", SteerHow::Restart).await.unwrap();
    wait_for(|| sink.finished.lock().unwrap().len() == 2).await;

    // A session already started in the shared work dir keeps running there.
    let legacy = thread(&rt).await;
    let session = legacy.native_session_id.clone().unwrap();
    let shared =
        dir.path()
            .join("projects")
            .join(ironclaw_cli_providers::claude::project_dir_name(
                &dir.path().join("work"),
            ));
    std::fs::create_dir_all(&shared).unwrap();
    std::fs::write(
        shared.join(format!("{session}.jsonl")),
        "{\"type\":\"user\",\"message\":{\"content\":\"hi\"}}\n",
    )
    .unwrap();
    let profile_for_worktree = profile.clone();
    let mut turn = input();
    turn.profile = Some(profile);
    rt.start_turn(&legacy, turn).await.unwrap();
    wait_for(|| sink.finished.lock().unwrap().len() == 3).await;

    // A thread bound to a worktree runs there (over the profile folder),
    // resuming its session, whose transcript follows it; a Stop restart
    // stays there too.
    let worktree = dir.path().join("worktree");
    std::fs::create_dir_all(&worktree).unwrap();
    let mut turn = input();
    turn.profile = Some(profile_for_worktree);
    turn.work_dir = Some(worktree.clone());
    rt.start_turn(&legacy, turn).await.unwrap();
    wait_for(|| sink.finished.lock().unwrap().len() == 4).await;
    rt.steer(&legacy, "again", SteerHow::Restart).await.unwrap();
    wait_for(|| sink.finished.lock().unwrap().len() == 5).await;
    assert!(
        dir.path()
            .join("projects")
            .join(ironclaw_cli_providers::claude::project_dir_name(&worktree))
            .join(format!("{session}.jsonl"))
            .is_file()
    );

    let args = std::fs::read_to_string(&log).unwrap();
    let lines: Vec<&str> = args.lines().collect();
    let in_worktree = format!(
        "PWD={} ",
        ironclaw_host_os::file::real_path(&worktree)
            .unwrap()
            .display()
    );
    for line in &lines[3..5] {
        assert!(line.starts_with(&in_worktree), "{line}");
        assert!(line.contains(&format!("--resume {session}")), "{line}");
    }
    let in_folder = format!(
        "PWD={} ",
        ironclaw_host_os::file::real_path(&folder)
            .unwrap()
            .display()
    );
    let plugin_arg = format!("--plugin-dir {}", plugin.display());
    for line in &lines[..2] {
        assert!(line.starts_with(&in_folder), "{line}");
        assert!(line.contains("You are the builder."), "{line}");
        assert!(line.contains(&plugin_arg), "{line}");
    }
    assert!(lines[0].contains("Ship it"), "{}", lines[0]);
    assert!(
        lines[2].starts_with(&format!(
            "PWD={} ",
            dir.path().join("work").canonicalize().unwrap().display()
        )),
        "{}",
        lines[2]
    );
    assert!(
        lines[2].contains(&format!("--resume {session}")),
        "{}",
        lines[2]
    );

    // History reads a transcript filed under the profile folder's project.
    let fresh_session = fresh.native_session_id.clone().unwrap();
    let theirs = dir
        .path()
        .join("projects")
        .join(ironclaw_cli_providers::claude::project_dir_name(&folder));
    std::fs::create_dir_all(&theirs).unwrap();
    std::fs::write(
        theirs.join(format!("{fresh_session}.jsonl")),
        "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"hi\"}}\n",
    )
    .unwrap();
    assert_eq!(rt.history(&fresh, 10).await.unwrap().len(), 1);
}

/// A session moved into its thread's worktree and back keeps one
/// transcript: the old copy goes, and history and the next resume read
/// every message written in either folder.
#[tokio::test]
async fn a_session_follows_its_worktree_and_back_with_every_message() {
    let dir = tempfile::tempdir().unwrap();
    // Writes neither the shared args log nor a transcript of its own (the
    // other tests' process-wide variables must not reach this one).
    let body = ANSWER
        .replace(
            "{ echo \"$@\" | tr '\\n' ' '; echo; } >> \"$ARGS_LOG\"",
            "true",
        )
        .replace(
            "mkdir -p \"$TRANSCRIPT_DIR\" && echo '{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"hi\"}}' > \"$TRANSCRIPT_DIR/$SESSION.jsonl\"\n",
            "",
        );
    assert!(!body.contains("ARGS_LOG") && !body.contains("TRANSCRIPT_DIR"));
    let sink = Arc::new(Recorder::default());
    let rt = runtime(dir.path(), script(dir.path(), "claude", &body), &sink);
    let t = thread(&rt).await;
    let session = t.native_session_id.clone().unwrap();
    let file = format!("{session}.jsonl");
    let project = |folder: &Path| {
        dir.path()
            .join("projects")
            .join(ironclaw_cli_providers::claude::project_dir_name(folder))
            .join(&file)
    };
    let line = |text: &str| {
        format!("{{\"type\":\"user\",\"message\":{{\"role\":\"user\",\"content\":\"{text}\"}}}}\n")
    };
    let shared = project(&dir.path().join("work"));
    std::fs::create_dir_all(shared.parent().unwrap()).unwrap();
    std::fs::write(&shared, line("before the worktree")).unwrap();

    let worktree = dir.path().join("worktree");
    std::fs::create_dir_all(&worktree).unwrap();
    let mut turn = input();
    turn.work_dir = Some(worktree.clone());
    rt.start_turn(&t, turn).await.unwrap();
    wait_for(|| sink.finished.lock().unwrap().len() == 1).await;
    let inside = project(&worktree);
    assert!(inside.is_file());
    assert!(!shared.exists(), "the old copy would shadow later turns");
    // The CLI writes this turn into the worktree's transcript.
    let mut text = std::fs::read_to_string(&inside).unwrap();
    text.push_str(&line("in the worktree"));
    std::fs::write(&inside, text).unwrap();
    assert_eq!(rt.history(&t, 10).await.unwrap().len(), 2);

    // The worktree is gone: the next turn runs back in the shared folder.
    rt.start_turn(&t, input()).await.unwrap();
    wait_for(|| sink.finished.lock().unwrap().len() == 2).await;
    assert!(!inside.exists());
    let back = std::fs::read_to_string(&shared).unwrap();
    assert!(back.contains("before the worktree") && back.contains("in the worktree"));
    assert_eq!(rt.history(&t, 10).await.unwrap().len(), 2);
}

/// An earlier build copied a moving session: the shared folder kept an
/// older copy while the worktree copy grew. The longer copy is the
/// session; the older one is set aside (kept, not deleted) and never
/// shadows history or the next resume.
#[tokio::test]
async fn an_older_duplicate_transcript_never_shadows_the_session() {
    let dir = tempfile::tempdir().unwrap();
    let body = ANSWER
        .replace(
            "{ echo \"$@\" | tr '\\n' ' '; echo; } >> \"$ARGS_LOG\"",
            "true",
        )
        .replace(
            "mkdir -p \"$TRANSCRIPT_DIR\" && echo '{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"hi\"}}' > \"$TRANSCRIPT_DIR/$SESSION.jsonl\"\n",
            "",
        );
    assert!(!body.contains("ARGS_LOG") && !body.contains("TRANSCRIPT_DIR"));
    let sink = Arc::new(Recorder::default());
    let rt = runtime(dir.path(), script(dir.path(), "claude", &body), &sink);
    let t = thread(&rt).await;
    let session = t.native_session_id.clone().unwrap();
    let file = format!("{session}.jsonl");
    let project = |folder: &Path| {
        dir.path()
            .join("projects")
            .join(ironclaw_cli_providers::claude::project_dir_name(folder))
    };
    let line = |text: &str| {
        format!("{{\"type\":\"user\",\"message\":{{\"role\":\"user\",\"content\":\"{text}\"}}}}\n")
    };
    let shared = project(&dir.path().join("work"));
    let worktree = dir.path().join("worktree");
    std::fs::create_dir_all(&worktree).unwrap();
    let inside = project(&worktree);
    std::fs::create_dir_all(&shared).unwrap();
    std::fs::create_dir_all(&inside).unwrap();
    std::fs::write(shared.join(&file), line("one")).unwrap();
    std::fs::write(
        inside.join(&file),
        format!("{}{}", line("one"), line("two")),
    )
    .unwrap();

    assert_eq!(rt.history(&t, 10).await.unwrap().len(), 2);
    assert!(!shared.join(&file).exists());
    let aside: Vec<_> = std::fs::read_dir(&shared)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        aside
            .iter()
            .any(|n| n.starts_with(&format!("{file}.superseded-"))),
        "{aside:?}"
    );

    // The next turn, back in the shared folder, resumes the whole session.
    rt.start_turn(&t, input()).await.unwrap();
    wait_for(|| sink.finished.lock().unwrap().len() == 1).await;
    let back = std::fs::read_to_string(shared.join(&file)).unwrap();
    assert!(back.contains("one") && back.contains("two"), "{back}");
    assert!(!inside.join(&file).exists());
}

#[tokio::test]
async fn stop_kills_the_process_group_and_reports_cancelled() {
    let dir = tempfile::tempdir().unwrap();
    let sink = Arc::new(Recorder::default());
    let pid_file = dir.path().join("child.pid");
    let body = HANG.replace("$CHILD_PID", &pid_file.display().to_string());
    let rt = runtime(dir.path(), script(dir.path(), "claude", &body), &sink);
    let thread = thread(&rt).await;

    rt.start_turn(&thread, input()).await.unwrap();
    wait_for(|| pid_file.is_file() && !std::fs::read_to_string(&pid_file).unwrap().is_empty())
        .await;
    assert_eq!(
        rt.start_turn(&thread, input()).await.unwrap(),
        TurnAdmission::Busy
    );

    rt.cancel(&thread, "stop").await.unwrap();
    let outcome = sink.finished.lock().unwrap()[0].clone();
    assert_eq!(outcome.status, TurnEndStatus::Cancelled);
    let grandchild = std::fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .to_string();
    // Killed already; its number stays until init collects it.
    wait_for(|| {
        let alive = std::process::Command::new("kill")
            .args(["-0", &grandchild])
            .status()
            .unwrap()
            .success();
        !alive
    })
    .await;
}

/// Speaks the control side: acks the hook registration, takes the prompt,
/// asks the hook about one Bash call, logs the answer, streams, finishes.
const BRIDGED: &str = r#"#!/bin/sh
echo "$@" >> @DIR@/args.log
prev=""
for a in "$@"; do
  if [ "$prev" = "--mcp-config" ]; then cat "$a" >> @DIR@/mcp.log; fi
  prev="$a"
done
read -r init
echo "$init" >> @DIR@/input.log
echo '{"type":"control_response","response":{"subtype":"success","request_id":"ironclaw-init","response":{}}}'
read -r prompt
echo "$prompt" >> @DIR@/input.log
echo '{"type":"control_request","request_id":"h1","request":{"subtype":"hook_callback","callback_id":"ironclaw-approval","input":{"hook_event_name":"PreToolUse","tool_name":"Bash","tool_input":{"command":"ls -la"},"tool_use_id":"tu1"}}}'
read -r answer
echo "$answer" >> @DIR@/answer.log
echo '{"type":"stream_event","event":{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}},"parent_tool_use_id":null,"session_id":"s","uuid":"e1"}'
echo '{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hel"}},"parent_tool_use_id":null,"session_id":"s","uuid":"e2"}'
echo '{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"lo"}},"parent_tool_use_id":null,"session_id":"s","uuid":"e3"}'
echo '{"type":"result","subtype":"success","is_error":false,"duration_ms":5,"duration_api_ms":5,"num_turns":1,"result":"Hello","session_id":"s","total_cost_usd":0}'
read -r _eof
"#;

fn bridged_script(dir: &Path) -> PathBuf {
    script(
        dir,
        "claude",
        &BRIDGED.replace("@DIR@", &dir.display().to_string()),
    )
}

/// Nova's thread on Claude: the CLI's own tools and the profile's skills are
/// off, ZLO's route is still there, and the agent reads who it is without
/// the rules for tools it does not have. The next turn of an ordinary thread
/// is not affected.
#[tokio::test]
async fn a_closed_thread_runs_with_none_of_the_clis_own_tools() {
    let dir = tempfile::tempdir().unwrap();
    let sink = Arc::new(Recorder::default());
    let bridge = CliBridge::new(Duration::from_secs(10));
    bridge.set_mcp_url("http://127.0.0.1:9/api/cli-bridge/mcp".into());
    let rt = bridged_runtime(
        dir.path(),
        bridged_script(dir.path()),
        &sink,
        Some(Arc::clone(&bridge)),
    );
    assert!(rt.runs_host_tools_only());
    let mut events = bridge.subscribe();
    let ordinary = thread(&rt).await;
    let mut nova = thread(&rt).await;
    nova.profile_id = Some(
        ironclaw_orchestrator::model::ProfileId::new(
            ironclaw_product_contracts::profiles::NOVA_PROFILE_ID,
        )
        .unwrap(),
    );
    for thread in [&nova, &ordinary] {
        let mut turn = input();
        turn.goal = Some("Ship it".into());
        turn.briefing = Some("THREE THINGS WAIT".into());
        turn.profile = Some(TurnProfile {
            soul: "You are Nova.".into(),
            folder: None,
            skills: Some(ProfileSkills {
                plugin_dir: dir.path().join("skills"),
                index: String::new(),
                entries: Vec::new(),
            }),
        });
        rt.start_turn(thread, turn).await.unwrap();
        follow_turn(
            &bridge,
            &mut events,
            &thread.thread_id,
            Some(GateAnswer::Decline { feedback: None }),
        )
        .await;
    }

    // One `--tools` flag: Nova's launch, not the ordinary thread's.
    let args = std::fs::read_to_string(dir.path().join("args.log")).unwrap();
    let (closed, open) = args.split_once("--session-id").unwrap();
    assert!(
        closed.contains("--tools  --setting-sources  --mcp-config"),
        "{closed}"
    );
    // Who she is and how things stand is the whole system prompt: she is no
    // coding agent, and the state never enters the conversation.
    assert!(closed.contains("--system-prompt You are Nova."), "{closed}");
    assert!(closed.contains("THREE THINGS WAIT"), "{closed}");
    assert!(!closed.contains("--append-system-prompt"), "{closed}");
    assert!(!open.contains("THREE THINGS WAIT"), "{open}");
    assert!(!closed.contains("Subagents"), "{closed}");
    assert!(!closed.contains("--plugin-dir"), "{closed}");
    assert!(!open.contains("--tools"), "{open}");
    assert!(open.contains("## Subagents (T3 orchestrator)"), "{open}");
    assert!(open.contains("--plugin-dir"), "{open}");
}

/// Waits for the turn's gate on the live stream, answering it with
/// `answer` (`None` leaves it to the timeout); returns every event seen.
async fn follow_turn(
    bridge: &CliBridge,
    events: &mut tokio::sync::broadcast::Receiver<LiveEvent>,
    thread: &ThreadId,
    answer: Option<GateAnswer>,
) -> Vec<LiveEvent> {
    let mut seen = Vec::new();
    loop {
        let event = tokio::time::timeout(Duration::from_secs(10), events.recv())
            .await
            .expect("live event")
            .unwrap();
        if let (LiveEvent::GateOpened { gate, .. }, Some(answer)) = (&event, answer.clone()) {
            assert!(bridge.resolve_gate(thread, &gate.gate_ref, answer));
        }
        let ended = matches!(event, LiveEvent::Ended { .. });
        seen.push(event);
        if ended {
            return seen;
        }
    }
}

#[tokio::test]
async fn bridged_turn_asks_before_each_tool_and_streams_text() {
    let dir = tempfile::tempdir().unwrap();
    let sink = Arc::new(Recorder::default());
    let bridge = CliBridge::new(Duration::from_secs(10));
    bridge.set_mcp_url("http://127.0.0.1:9/api/cli-bridge/mcp".into());
    let rt = bridged_runtime(
        dir.path(),
        bridged_script(dir.path()),
        &sink,
        Some(Arc::clone(&bridge)),
    );
    let thread = thread(&rt).await;
    let mut events = bridge.subscribe();

    let TurnAdmission::Started { run_id: Some(run) } =
        rt.start_turn(&thread, input()).await.unwrap()
    else {
        panic!("turn not started");
    };
    let seen = follow_turn(
        &bridge,
        &mut events,
        &thread.thread_id,
        Some(GateAnswer::Approve),
    )
    .await;
    wait_for(|| sink.finished.lock().unwrap().len() == 1).await;

    // The person's allow reached the CLI as the hook's decision.
    let answer = std::fs::read_to_string(dir.path().join("answer.log")).unwrap();
    assert!(
        answer.contains(r#""permissionDecision":"allow""#),
        "{answer}"
    );
    assert!(answer.contains(r#""request_id":"h1""#), "{answer}");
    let gate = seen
        .iter()
        .find_map(|e| match e {
            LiveEvent::GateOpened { gate, .. } => Some(gate.clone()),
            _ => None,
        })
        .unwrap();
    assert_eq!(
        (gate.tool_name.as_str(), gate.body.as_deref()),
        ("Bash", Some("ls -la"))
    );
    let texts: Vec<&str> = seen
        .iter()
        .filter_map(|e| match e {
            LiveEvent::Text { body, .. } => Some(body.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(texts, ["Hel", "Hello"]);
    assert!(matches!(
        seen.last(),
        Some(LiveEvent::Ended { end, .. }) if end.status == "completed"
    ));
    let outcome = sink.finished.lock().unwrap()[0].clone();
    assert_eq!(outcome.status, TurnEndStatus::Completed);

    // Hook registered first; the prompt carries the run id as its uuid.
    let input_log = std::fs::read_to_string(dir.path().join("input.log")).unwrap();
    let lines: Vec<&str> = input_log.lines().collect();
    assert!(lines[0].contains(r#""subtype":"initialize""#) && lines[0].contains("PreToolUse"));
    // The CLI drops a hook after ten minutes unless told how long it may take.
    let init: serde_json::Value = serde_json::from_str(lines[0]).unwrap();
    let patience = &init["request"]["hooks"]["PreToolUse"][0]["timeout"];
    assert!(patience.as_u64() > Some(bridge.approval_timeout().as_secs()));
    assert!(
        lines[1].contains(&format!(r#""uuid":"{run}""#)),
        "{}",
        lines[1]
    );

    // Tools on, only our MCP server, still no allow rules or bypass.
    let args = std::fs::read_to_string(dir.path().join("args.log")).unwrap();
    assert!(!args.contains("--tools"), "{args}");
    assert!(args.contains("--mcp-config") && args.contains("--strict-mcp-config"));
    assert!(args.contains("--permission-prompts none"), "{args}");
    assert!(
        args.contains("--disallowedTools Agent,Task,Workflow,SendMessage,ListAgents,TaskStop"),
        "{args}"
    );
    assert!(
        !args.contains("dangerously") && !args.contains("--allowedTools"),
        "{args}"
    );

    // The session token was this turn's only and died with it.
    let mcp: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dir.path().join("mcp.log")).unwrap())
            .unwrap();
    let server = &mcp["mcpServers"]["ironclaw"];
    assert_eq!(server["url"], "http://127.0.0.1:9/api/cli-bridge/mcp");
    let token = server["headers"]["Authorization"]
        .as_str()
        .unwrap()
        .strip_prefix("Bearer ")
        .unwrap();
    assert_eq!(bridge.resolve_token(token), None);
    let fresh = bridge.mint_token(
        SessionGrant {
            thread_id: thread.thread_id.clone(),
            run_id: run.clone(),
        },
        Duration::from_secs(60),
    );
    assert!(bridge.resolve_token(&fresh).is_some());
}

/// "No, do X instead" on Claude Code: the call is denied through the
/// PreToolUse hook and the person's words are the hook's reason, which the
/// CLI hands to the model as the denied call's result.
#[tokio::test]
async fn rejected_tool_call_carries_the_feedback_in_the_hook_reason() {
    let dir = tempfile::tempdir().unwrap();
    let sink = Arc::new(Recorder::default());
    let bridge = CliBridge::new(Duration::from_secs(10));
    bridge.set_mcp_url("http://127.0.0.1:9/api/cli-bridge/mcp".into());
    let rt = bridged_runtime(
        dir.path(),
        bridged_script(dir.path()),
        &sink,
        Some(Arc::clone(&bridge)),
    );
    let thread = thread(&rt).await;
    let mut events = bridge.subscribe();
    rt.start_turn(&thread, input()).await.unwrap();
    let feedback = DenialFeedback::new("list only the src folder").unwrap();
    follow_turn(
        &bridge,
        &mut events,
        &thread.thread_id,
        Some(GateAnswer::Decline {
            feedback: Some(feedback),
        }),
    )
    .await;
    wait_for(|| sink.finished.lock().unwrap().len() == 1).await;

    let answer = std::fs::read_to_string(dir.path().join("answer.log")).unwrap();
    assert!(
        answer.contains(r#""permissionDecision":"deny""#),
        "{answer}"
    );
    assert!(
        answer.contains(
            r#""permissionDecisionReason":"The user rejected this call: list only the src folder""#
        ),
        "{answer}"
    );
}

#[tokio::test]
async fn unanswered_tool_call_is_denied_on_timeout() {
    let dir = tempfile::tempdir().unwrap();
    let sink = Arc::new(Recorder::default());
    let bridge = CliBridge::new(Duration::from_millis(200));
    let rt = bridged_runtime(
        dir.path(),
        bridged_script(dir.path()),
        &sink,
        Some(Arc::clone(&bridge)),
    );
    let thread = thread(&rt).await;
    let mut events = bridge.subscribe();

    rt.start_turn(&thread, input()).await.unwrap();
    let seen = follow_turn(&bridge, &mut events, &thread.thread_id, None).await;
    wait_for(|| sink.finished.lock().unwrap().len() == 1).await;

    let answer = std::fs::read_to_string(dir.path().join("answer.log")).unwrap();
    assert!(
        answer.contains(r#""permissionDecision":"deny""#),
        "{answer}"
    );
    assert!(
        answer.contains(r#""subtype":"success""#),
        "never an error frame: {answer}"
    );
    assert!(
        seen.iter()
            .any(|e| matches!(e, LiveEvent::GateClosed { .. }))
    );
    // No gateway URL yet: no MCP config, the hook still guards every call.
    let args = std::fs::read_to_string(dir.path().join("args.log")).unwrap();
    assert!(
        !args.contains("--mcp-config") && !args.contains("--tools"),
        "{args}"
    );
}

/// The 2.1.328 steering protocol, plus the task-list tools. The prompt runs
/// a `TaskCreate` (allowed without a gate; the task store becomes the plan),
/// then two steers arrive: the first is queued, its first result comes in,
/// then Claude starts it and asks about a Bash call (so stdin must still be
/// open to answer); the second is discarded unread.
const STEERED: &str = r#"#!/bin/sh
{ printf 'todo=%s list=%s teams=%s ' "$CLAUDE_CODE_ENABLE_TODO_TOOLS" "$CLAUDE_CODE_TASK_LIST_ID" "$CLAUDE_CODE_EXPERIMENTAL_AGENT_TEAMS"; echo "$@"; } >> @DIR@/args.log
prev=""; sid=""
for a in "$@"; do
  if [ "$prev" = "--session-id" ] || [ "$prev" = "--resume" ]; then sid="$a"; fi
  prev="$a"
done
# 2.1.328's resolver: an inherited list id wins over the session.
list="${CLAUDE_CODE_TASK_LIST_ID:-$sid}"
uuid_of() { echo "$1" | sed 's/.*"uuid":"\([^"]*\)".*/\1/'; }
life() { echo "{\"type\":\"command_lifecycle\",\"command_uuid\":\"$1\",\"state\":\"$2\",\"uuid\":\"l$2\",\"session_id\":\"s\"}"; }
result() { echo "{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"duration_ms\":5,\"duration_api_ms\":5,\"num_turns\":1,\"result\":\"$2\",\"session_id\":\"s\",\"total_cost_usd\":0,\"user_message_uuids\":[\"$1\"]}"; }
read -r init
echo '{"type":"control_response","response":{"subtype":"success","request_id":"ironclaw-init","response":{}}}'
read -r prompt
a=$(uuid_of "$prompt")
life "$a" queued; life "$a" started
echo '{"type":"control_request","request_id":"h0","request":{"subtype":"hook_callback","callback_id":"ironclaw-approval","input":{"hook_event_name":"PreToolUse","tool_name":"TaskCreate","tool_input":{"subject":"Plan","description":"Plan"},"tool_use_id":"tk1"}}}'
read -r task_answer
echo "$task_answer" >> @DIR@/answer.log
mkdir -p "@DIR@/tasks/$list"
echo '{"id":"1","subject":"Plan","description":"Plan","status":"in_progress","blocks":[],"blockedBy":[]}' > "@DIR@/tasks/$list/1.json"
echo '{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"tk1","content":"Task #1 created successfully: Plan"}]},"parent_tool_use_id":null,"session_id":"s","uuid":"r0","tool_use_result":{"task":{"id":"1","subject":"Plan"}}}'
touch @DIR@/ready
read -r steer1
echo "$steer1" >> @DIR@/input.log
b=$(uuid_of "$steer1")
life "$b" queued
read -r steer2
c=$(uuid_of "$steer2")
life "$c" queued
result "$a" "Answer to the brief"
life "$a" completed
life "$b" started
echo '{"type":"control_request","request_id":"h2","request":{"subtype":"hook_callback","callback_id":"ironclaw-approval","input":{"hook_event_name":"PreToolUse","tool_name":"Bash","tool_input":{"command":"ls docs"},"tool_use_id":"tu2"}}}'
read -r answer
echo "$answer" >> @DIR@/answer.log
result "$b" "Steered"
life "$b" completed
life "$c" discarded
read -r _eof
"#;

#[tokio::test]
async fn a_steer_is_read_in_turn_and_a_dropped_one_comes_back_unread() {
    // Inherited from a parent Claude session or agent team: the task list
    // must still be this session's own (the hook lets task tools through
    // because they touch nothing else).
    // SAFETY: the runtime overrides or removes both in every child, so no
    // other test's child can observe them.
    unsafe {
        std::env::set_var("CLAUDE_CODE_TASK_LIST_ID", "shared-team-list");
        std::env::set_var("CLAUDE_CODE_EXPERIMENTAL_AGENT_TEAMS", "1");
    }
    let dir = tempfile::tempdir().unwrap();
    let sink = Arc::new(Recorder::default());
    let bridge = CliBridge::new(Duration::from_secs(10));
    let binary = script(
        dir.path(),
        "claude",
        &STEERED.replace("@DIR@", &dir.path().display().to_string()),
    );
    let rt = configured_runtime(
        dir.path(),
        binary,
        &sink,
        Some(Arc::clone(&bridge)),
        Some(300_000),
    );
    let thread = thread(&rt).await;
    let mut events = bridge.subscribe();
    rt.start_turn(&thread, input()).await.unwrap();
    wait_for(|| dir.path().join("ready").exists()).await;
    for text in ["also list the docs", "drop me"] {
        let mut outcome = SteerOutcome::Rejected;
        for _ in 0..100 {
            outcome = rt.steer(&thread, text, SteerHow::Steer).await.unwrap();
            if outcome == SteerOutcome::Steered {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(outcome, SteerOutcome::Steered, "{text}");
    }
    let seen = follow_turn(
        &bridge,
        &mut events,
        &thread.thread_id,
        Some(GateAnswer::Approve),
    )
    .await;
    wait_for(|| sink.finished.lock().unwrap().len() == 1).await;

    // TaskCreate ran without a gate; only the Bash call asked.
    let gates: Vec<String> = seen
        .iter()
        .filter_map(|e| match e {
            LiveEvent::GateOpened { gate, .. } => Some(gate.tool_name.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(gates, ["Bash"]);
    let (_, _, plan) = bridge.plan_of(&thread.thread_id).expect("task plan");
    assert_eq!(plan.entries[0].content, "Plan");
    // The steer's Bash call was answered after the first result: stdin
    // stayed open while the steer ran.
    let answers = std::fs::read_to_string(dir.path().join("answer.log")).unwrap();
    let answers: Vec<&str> = answers.lines().collect();
    assert_eq!(answers.len(), 2, "{answers:?}");
    assert!(answers[0].contains(r#""request_id":"h0""#) && answers[0].contains("allow"));
    assert!(answers[1].contains(r#""request_id":"h2""#) && answers[1].contains("allow"));
    // A steer waits for the calls in flight, and cancels none of them.
    let steer = std::fs::read_to_string(dir.path().join("input.log")).unwrap();
    assert!(steer.contains(r#""priority":"next""#), "{steer}");

    let outcome = sink.finished.lock().unwrap()[0].clone();
    assert_eq!(outcome.status, TurnEndStatus::Completed);
    assert_eq!(
        outcome.final_text.as_deref(),
        Some("Answer to the brief\n\nSteered")
    );
    assert_eq!(*sink.unread.lock().unwrap(), vec!["drop me".to_string()]);
    let args = std::fs::read_to_string(dir.path().join("args.log")).unwrap();
    let session = thread.native_session_id.as_deref().unwrap();
    assert!(
        args.starts_with(&format!("todo=1 list={session} teams= ")),
        "{args}"
    );
    assert!(args.contains("--autocompact 300000"), "{args}");
    assert!(!dir.path().join("tasks").join("shared-team-list").exists());
}

/// A steer written before the result that the CLI never acknowledges,
/// while unrelated frames keep streaming: stdin still closes once the
/// ack wait's absolute deadline passes (not that long after the last
/// frame). The steer comes back unread; the engine cannot keep it, so the
/// turn ends failed and says the message was not delivered.
const UNACKED_STEER: &str = r#"#!/bin/sh
uuid_of() { echo "$1" | sed 's/.*"uuid":"\([^"]*\)".*/\1/'; }
read -r init
echo '{"type":"control_response","response":{"subtype":"success","request_id":"ironclaw-init","response":{}}}'
read -r prompt
a=$(uuid_of "$prompt")
echo "{\"type\":\"command_lifecycle\",\"command_uuid\":\"$a\",\"state\":\"started\",\"session_id\":\"s\"}"
touch @DIR@/ready
read -r steer
( i=0; while [ $i -lt 100 ]; do echo '{"type":"stream_event","event":{"type":"ping"},"session_id":"s","uuid":"p"}'; sleep 0.1; i=$((i+1)); done ) &
echo "{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"duration_ms\":5,\"duration_api_ms\":5,\"num_turns\":1,\"result\":\"done\",\"session_id\":\"s\",\"total_cost_usd\":0,\"user_message_uuids\":[\"$a\"]}"
echo "{\"type\":\"command_lifecycle\",\"command_uuid\":\"$a\",\"state\":\"completed\",\"session_id\":\"s\"}"
read -r _eof
date +%s > @DIR@/closed
kill $! 2>/dev/null
"#;

#[tokio::test]
async fn an_unacknowledged_steer_closes_input_at_an_absolute_deadline_and_is_never_lost() {
    let dir = tempfile::tempdir().unwrap();
    let sink = Arc::new(Recorder::default());
    sink.refuse_steers
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let bridge = CliBridge::new(Duration::from_secs(10));
    let binary = script(
        dir.path(),
        "claude",
        &UNACKED_STEER.replace("@DIR@", &dir.path().display().to_string()),
    );
    let rt = bridged_runtime(dir.path(), binary, &sink, Some(Arc::clone(&bridge)))
        .with_steer_ack_timeout(Duration::from_secs(1));
    let thread = thread(&rt).await;
    rt.start_turn(&thread, input()).await.unwrap();
    wait_for(|| dir.path().join("ready").exists()).await;
    let mut outcome = SteerOutcome::Rejected;
    for _ in 0..100 {
        outcome = rt
            .steer(&thread, "also check the logs", SteerHow::Steer)
            .await
            .unwrap();
        if outcome == SteerOutcome::Steered {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(outcome, SteerOutcome::Steered);
    let sent = std::time::Instant::now();
    // The pings run for 10 s; an inactivity timeout would wait them out.
    wait_for(|| sink.finished.lock().unwrap().len() == 1).await;
    assert!(
        sent.elapsed() < Duration::from_secs(4),
        "input closed only after {:?}",
        sent.elapsed()
    );
    // Written, never a word from the CLI: unconfirmed (Rule 1), so it is
    // neither replayed nor reported lost.
    assert!(sink.unread.lock().unwrap().is_empty());
    let outcome = sink.finished.lock().unwrap()[0].clone();
    assert_eq!(outcome.status, TurnEndStatus::Completed);
}

/// The CLI answers, then outlives its input: a Bash call that hit its
/// timeout was moved to the background and the CLI waits for it before it
/// exits (seen live: a hung `ntn api` search held a finished turn on
/// "Working" for 15+ minutes). Its shell commands run detached, in their
/// own process group, and here it also ignores SIGTERM. The turn ends a
/// bounded grace after the result, with the answer; a frame streamed after
/// it changes nothing; the CLI and its detached work are killed. `@EOF@`
/// is whether the CLI also closes its output first (then the wait for its
/// exit is what must be bounded).
const OUTLIVES_INPUT: &str = r#"#!/bin/sh
trap '' TERM
read -r init
echo '{"type":"control_response","response":{"subtype":"success","request_id":"ironclaw-init","response":{}}}'
read -r prompt
echo '{"type":"result","subtype":"success","is_error":false,"duration_ms":5,"duration_api_ms":5,"num_turns":1,"result":"Here is the answer","session_id":"s","total_cost_usd":0}'
read -r _eof
set -m
sleep 600 &
echo $! > @DIR@/background.pid
set +m
touch @DIR@/input-closed
if [ "@EOF@" = yes ]; then
  exec >/dev/null
else
  echo '{"type":"result","subtype":"error_during_execution","is_error":true,"duration_ms":5,"duration_api_ms":5,"num_turns":1,"result":"woken up","session_id":"s","total_cost_usd":0}'
fi
while :; do sleep 1; done
"#;

#[tokio::test]
async fn a_cli_that_outlives_its_input_after_the_result_still_ends_the_turn() {
    for eof in ["no", "yes"] {
        let dir = tempfile::tempdir().unwrap();
        let sink = Arc::new(Recorder::default());
        let bridge = CliBridge::new(Duration::from_secs(10));
        let binary = script(
            dir.path(),
            "claude",
            &OUTLIVES_INPUT
                .replace("@DIR@", &dir.path().display().to_string())
                .replace("@EOF@", eof),
        );
        let rt = bridged_runtime(dir.path(), binary, &sink, Some(Arc::clone(&bridge)))
            .with_exit_grace(Duration::from_millis(500));
        let thread = thread(&rt).await;
        let started = std::time::Instant::now();
        rt.start_turn(&thread, input()).await.unwrap();
        wait_for(|| dir.path().join("input-closed").exists()).await;
        wait_for(|| sink.finished.lock().unwrap().len() == 1).await;
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "eof={eof}: turn ended only after {:?}",
            started.elapsed()
        );
        let outcome = sink.finished.lock().unwrap()[0].clone();
        assert_eq!(outcome.status, TurnEndStatus::Completed, "eof={eof}");
        assert_eq!(outcome.final_text.as_deref(), Some("Here is the answer"));
        // The detached background work went with the turn.
        let pid = std::fs::read_to_string(dir.path().join("background.pid")).unwrap();
        let pid = pid.trim();
        let pgid = std::process::Command::new("ps")
            .args(["-o", "pgid=", "-p", pid])
            .output()
            .unwrap();
        assert!(
            String::from_utf8_lossy(&pgid.stdout).trim().is_empty(),
            "eof={eof}: detached background process {pid} survived the turn"
        );
    }
}

/// Stop pressed after Claude already answered (the result is in, input is
/// closed, the CLI is only slow to exit) keeps the answer: the turn
/// completed, it was not stopped.
#[tokio::test]
async fn stop_after_the_result_keeps_the_answer() {
    let dir = tempfile::tempdir().unwrap();
    let sink = Arc::new(Recorder::default());
    let bridge = CliBridge::new(Duration::from_secs(10));
    let binary = script(
        dir.path(),
        "claude",
        &OUTLIVES_INPUT
            .replace("@DIR@", &dir.path().display().to_string())
            .replace("@EOF@", "yes")
            .replace("trap '' TERM\n", ""),
    );
    let rt = bridged_runtime(dir.path(), binary, &sink, Some(Arc::clone(&bridge)))
        .with_exit_grace(Duration::from_secs(3));
    let thread = thread(&rt).await;
    rt.start_turn(&thread, input()).await.unwrap();
    wait_for(|| dir.path().join("input-closed").exists()).await;
    rt.cancel(&thread, "stop").await.unwrap();
    wait_for(|| sink.finished.lock().unwrap().len() == 1).await;
    let outcome = sink.finished.lock().unwrap()[0].clone();
    assert_eq!(outcome.status, TurnEndStatus::Completed);
    assert_eq!(outcome.final_text.as_deref(), Some("Here is the answer"));
}

/// A steer the CLI acknowledged (queued) and then never works on: after the
/// result it streams a while (still working, so input stays open), then
/// goes silent with nothing running. Before the idle bound this held stdin
/// open forever and the turn sat on "Working". Now input closes after the
/// silence, the steer comes back unread for the engine to queue, and the
/// turn ends with its answer.
const ACKED_STEER_GOES_IDLE: &str = r#"#!/bin/sh
uuid_of() { echo "$1" | sed 's/.*"uuid":"\([^"]*\)".*/\1/'; }
life() { echo "{\"type\":\"command_lifecycle\",\"command_uuid\":\"$1\",\"state\":\"$2\",\"session_id\":\"s\"}"; }
read -r init
echo '{"type":"control_response","response":{"subtype":"success","request_id":"ironclaw-init","response":{}}}'
read -r prompt
a=$(uuid_of "$prompt")
life "$a" started
touch @DIR@/ready
read -r steer
b=$(uuid_of "$steer")
life "$b" queued
echo "{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"duration_ms\":5,\"duration_api_ms\":5,\"num_turns\":1,\"result\":\"done\",\"session_id\":\"s\",\"total_cost_usd\":0,\"user_message_uuids\":[\"$a\"]}"
life "$a" completed
i=0; while [ $i -lt 15 ]; do echo '{"type":"stream_event","event":{"type":"ping"},"session_id":"s","uuid":"p"}'; sleep 0.1; i=$((i+1)); done
date +%s > @DIR@/quiet
read -r _eof
"#;

#[tokio::test]
async fn an_acknowledged_steer_the_cli_never_works_on_ends_the_turn_after_silence() {
    let dir = tempfile::tempdir().unwrap();
    let sink = Arc::new(Recorder::default());
    let bridge = CliBridge::new(Duration::from_secs(10));
    let binary = script(
        dir.path(),
        "claude",
        &ACKED_STEER_GOES_IDLE.replace("@DIR@", &dir.path().display().to_string()),
    );
    let rt = bridged_runtime(dir.path(), binary, &sink, Some(Arc::clone(&bridge)))
        .with_steer_idle_timeout(Duration::from_millis(800))
        .with_exit_grace(Duration::from_millis(500));
    let thread = thread(&rt).await;
    rt.start_turn(&thread, input()).await.unwrap();
    wait_for(|| dir.path().join("ready").exists()).await;
    assert_eq!(
        rt.steer(&thread, "also check the logs", SteerHow::Steer)
            .await
            .unwrap(),
        SteerOutcome::Steered
    );
    wait_for(|| sink.finished.lock().unwrap().len() == 1).await;
    // The 1.5 s of output after the result kept input open: the silence
    // bound only counts from the last frame.
    assert!(
        dir.path().join("quiet").exists(),
        "closed while the CLI still streamed"
    );
    // Queued, never started, no word after: unconfirmed, not replayed.
    assert!(sink.unread.lock().unwrap().is_empty());
    let outcome = sink.finished.lock().unwrap()[0].clone();
    assert_eq!(outcome.status, TurnEndStatus::Completed);
    assert_eq!(outcome.final_text.as_deref(), Some("done"));
}

/// The hook registration is acknowledged only once `@DIR@/go` exists, so a
/// steer sent meanwhile arrives before the prompt is written. `@MODE@=ok`
/// acks and runs both; `refuse` refuses the registration.
const STEER_BEFORE_READY: &str = r#"#!/bin/sh
uuid_of() { echo "$1" | sed 's/.*"uuid":"\([^"]*\)".*/\1/'; }
life() { echo "{\"type\":\"command_lifecycle\",\"command_uuid\":\"$1\",\"state\":\"$2\",\"session_id\":\"s\"}"; }
read -r init
touch @DIR@/init
while [ ! -e @DIR@/go ]; do sleep 0.05; done
if [ "@MODE@" = refuse ]; then
  echo '{"type":"control_response","response":{"subtype":"error","request_id":"ironclaw-init","error":"no hooks"}}'
  read -r _eof
  exit 0
fi
echo '{"type":"control_response","response":{"subtype":"success","request_id":"ironclaw-init","response":{}}}'
read -r prompt
echo "$prompt" >> @DIR@/input.log
a=$(uuid_of "$prompt")
read -r steer
echo "$steer" >> @DIR@/input.log
b=$(uuid_of "$steer")
life "$a" started
life "$b" queued
echo "{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"duration_ms\":5,\"duration_api_ms\":5,\"num_turns\":1,\"result\":\"first\",\"session_id\":\"s\",\"total_cost_usd\":0,\"user_message_uuids\":[\"$a\"]}"
life "$a" completed
life "$b" started
echo "{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"duration_ms\":5,\"duration_api_ms\":5,\"num_turns\":1,\"result\":\"steered\",\"session_id\":\"s\",\"total_cost_usd\":0,\"user_message_uuids\":[\"$b\"]}"
life "$b" completed
read -r _eof
"#;

#[tokio::test]
async fn a_steer_before_the_prompt_is_written_joins_the_turn_or_comes_back_unread() {
    for mode in ["ok", "refuse"] {
        let dir = tempfile::tempdir().unwrap();
        let sink = Arc::new(Recorder::default());
        let bridge = CliBridge::new(Duration::from_secs(10));
        let binary = script(
            dir.path(),
            "claude",
            &STEER_BEFORE_READY
                .replace("@DIR@", &dir.path().display().to_string())
                .replace("@MODE@", mode),
        );
        let rt = bridged_runtime(dir.path(), binary, &sink, Some(Arc::clone(&bridge)));
        let thread = thread(&rt).await;
        rt.start_turn(&thread, input()).await.unwrap();
        wait_for(|| dir.path().join("init").exists()).await;
        // Not a separate later turn: the running one takes it.
        assert_eq!(
            rt.steer(&thread, "early words", SteerHow::Steer)
                .await
                .unwrap(),
            SteerOutcome::Steered,
            "{mode}"
        );
        std::fs::write(dir.path().join("go"), "").unwrap();
        wait_for(|| sink.finished.lock().unwrap().len() == 1).await;
        let outcome = sink.finished.lock().unwrap()[0].clone();
        if mode == "ok" {
            let log = std::fs::read_to_string(dir.path().join("input.log")).unwrap();
            let lines: Vec<&str> = log.lines().collect();
            assert_eq!(lines.len(), 2, "{log}");
            assert!(!lines[0].contains("early words"), "prompt first: {log}");
            assert!(lines[1].contains("early words"), "{log}");
            assert!(lines[1].contains(r#""priority":"next""#), "{log}");
            assert!(sink.unread.lock().unwrap().is_empty());
            assert_eq!(outcome.status, TurnEndStatus::Completed);
            assert_eq!(outcome.final_text.as_deref(), Some("first\n\nsteered"));
        } else {
            assert_eq!(
                *sink.unread.lock().unwrap(),
                vec!["early words".to_string()],
                "never written, so the engine queues it"
            );
            assert_eq!(outcome.status, TurnEndStatus::Failed);
        }
    }
}

/// A steer while a tool call waits for approval: the call is declined with
/// the person's words as the hook's reason, and no steer frame follows (the
/// model would read the words twice).
const STEER_AT_GATE: &str = r#"#!/bin/sh
uuid_of() { echo "$1" | sed 's/.*"uuid":"\([^"]*\)".*/\1/'; }
life() { echo "{\"type\":\"command_lifecycle\",\"command_uuid\":\"$1\",\"state\":\"$2\",\"session_id\":\"s\"}"; }
read -r init
echo '{"type":"control_response","response":{"subtype":"success","request_id":"ironclaw-init","response":{}}}'
read -r prompt
a=$(uuid_of "$prompt")
life "$a" started
echo '{"type":"control_request","request_id":"h1","request":{"subtype":"hook_callback","callback_id":"ironclaw-approval","input":{"hook_event_name":"PreToolUse","tool_name":"Bash","tool_input":{"command":"rm -rf build"},"tool_use_id":"tu1"}}}'
read -r answer
echo "$answer" >> @DIR@/answer.log
echo "{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"duration_ms\":5,\"duration_api_ms\":5,\"num_turns\":1,\"result\":\"ok\",\"session_id\":\"s\",\"total_cost_usd\":0,\"user_message_uuids\":[\"$a\"]}"
life "$a" completed
while IFS= read -r line; do echo "$line" >> @DIR@/input.log; done
"#;

#[tokio::test]
async fn a_steer_at_a_pending_approval_declines_it_with_the_words_and_writes_nothing_else() {
    let dir = tempfile::tempdir().unwrap();
    let sink = Arc::new(Recorder::default());
    let bridge = CliBridge::new(Duration::from_secs(10));
    let binary = script(
        dir.path(),
        "claude",
        &STEER_AT_GATE.replace("@DIR@", &dir.path().display().to_string()),
    );
    let rt = bridged_runtime(dir.path(), binary, &sink, Some(Arc::clone(&bridge)));
    let thread = thread(&rt).await;
    let mut events = bridge.subscribe();
    rt.start_turn(&thread, input()).await.unwrap();
    loop {
        let event = tokio::time::timeout(Duration::from_secs(10), events.recv())
            .await
            .expect("gate")
            .unwrap();
        if matches!(event, LiveEvent::GateOpened { .. }) {
            break;
        }
    }
    assert_eq!(
        rt.steer(&thread, "keep the build folder", SteerHow::Steer)
            .await
            .unwrap(),
        SteerOutcome::Steered
    );
    wait_for(|| sink.finished.lock().unwrap().len() == 1).await;
    let answer = std::fs::read_to_string(dir.path().join("answer.log")).unwrap();
    assert!(
        answer.contains(r#""permissionDecision":"deny""#)
            && answer.contains("keep the build folder"),
        "{answer}"
    );
    let after = std::fs::read_to_string(dir.path().join("input.log")).unwrap_or_default();
    assert!(
        !after.contains("keep the build folder"),
        "the words went twice: {after}"
    );
    assert!(sink.unread.lock().unwrap().is_empty());
    assert_eq!(
        sink.finished.lock().unwrap()[0].status,
        TurnEndStatus::Completed
    );
}

// ── Review (Sol) regressions ────────────────────────────────────────────────

/// Shell helpers every fixture below starts with.
const HEAD: &str = r#"#!/bin/sh
uuid_of() { echo "$1" | sed 's/.*"uuid":"\([^"]*\)".*/\1/'; }
life() { echo "{\"type\":\"command_lifecycle\",\"command_uuid\":\"$1\",\"state\":\"$2\",\"session_id\":\"s\"}"; }
result() { echo "{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"duration_ms\":5,\"duration_api_ms\":5,\"num_turns\":1,\"result\":\"$2\",\"session_id\":\"s\",\"total_cost_usd\":0,\"user_message_uuids\":[\"$1\"]}"; }
hook() { echo "{\"type\":\"control_request\",\"request_id\":\"$1\",\"request\":{\"subtype\":\"hook_callback\",\"callback_id\":\"ironclaw-approval\",\"input\":{\"hook_event_name\":\"PreToolUse\",\"tool_name\":\"Bash\",\"tool_input\":{\"command\":\"$2\"},\"tool_use_id\":\"$1\"}}}"; }
read -r init
echo '{"type":"control_response","response":{"subtype":"success","request_id":"ironclaw-init","response":{}}}'
read -r prompt
a=$(uuid_of "$prompt")
life "$a" started
touch @DIR@/ready
"#;

fn fixture(dir: &Path, body: &str) -> PathBuf {
    script(
        dir,
        "claude",
        &format!("{HEAD}{body}").replace("@DIR@", &dir.display().to_string()),
    )
}

async fn steer_when_ready(rt: &ClaudeCliRuntime, thread: &ThreadRecord, dir: &Path, text: &str) {
    wait_for(|| dir.join("ready").exists()).await;
    assert_eq!(
        rt.steer(thread, text, SteerHow::Steer).await.unwrap(),
        SteerOutcome::Steered
    );
}

async fn wait_event(
    events: &mut tokio::sync::broadcast::Receiver<LiveEvent>,
    matches: impl Fn(&LiveEvent) -> bool,
) {
    loop {
        let event = tokio::time::timeout(Duration::from_secs(10), events.recv())
            .await
            .expect("live event")
            .unwrap();
        if matches(&event) {
            return;
        }
    }
}

/// Sol 1: a hook waits on a person after the result (busy), then is answered
/// and the CLI goes silent without another frame. The answer must wake the
/// read loop so the silence bound starts; before, the loop sat in an
/// untimed read forever.
#[tokio::test]
async fn silence_after_a_hook_is_answered_still_ends_the_turn() {
    let dir = tempfile::tempdir().unwrap();
    let sink = Arc::new(Recorder::default());
    let bridge = CliBridge::new(Duration::from_secs(30));
    let binary = fixture(
        dir.path(),
        r#"read -r steer
b=$(uuid_of "$steer")
life "$b" queued
hook h1 "make"
result "$a" "done"
life "$a" completed
read -r answer
echo "$answer" >> @DIR@/answer.log
read -r _eof
"#,
    );
    let rt = bridged_runtime(dir.path(), binary, &sink, Some(Arc::clone(&bridge)))
        .with_steer_idle_timeout(Duration::from_millis(600))
        .with_exit_grace(Duration::from_millis(500));
    let thread = thread(&rt).await;
    let mut events = bridge.subscribe();
    rt.start_turn(&thread, input()).await.unwrap();
    steer_when_ready(&rt, &thread, dir.path(), "also lint").await;
    wait_event(&mut events, |e| matches!(e, LiveEvent::GateOpened { .. })).await;
    // Busy on the person: no silence bound while the hook waits.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(
        sink.finished.lock().unwrap().is_empty(),
        "closed while a hook waited"
    );
    let gate = bridge.snapshot(&thread.thread_id).unwrap().gates[0].clone();
    assert!(bridge.resolve_gate(&thread.thread_id, &gate.gate_ref, GateAnswer::Approve));
    wait_for(|| sink.finished.lock().unwrap().len() == 1).await;
    // Queued, never started: unconfirmed (never replayed).
    assert!(sink.unread.lock().unwrap().is_empty());
}

/// Sol 1: a tool call whose result never comes no longer counts as work
/// forever: past its bound, silence ends the turn.
#[tokio::test]
async fn a_tool_call_that_never_finishes_stops_counting_as_work() {
    let dir = tempfile::tempdir().unwrap();
    let sink = Arc::new(Recorder::default());
    let bridge = CliBridge::new(Duration::from_secs(10));
    let binary = fixture(
        dir.path(),
        r#"read -r steer
b=$(uuid_of "$steer")
life "$b" queued
result "$a" "done"
life "$a" completed
life "$b" started
echo '{"type":"assistant","parent_tool_use_id":null,"message":{"id":"m","type":"message","role":"assistant","content":[{"type":"tool_use","id":"t9","name":"Bash","input":{"command":"sleep 999"}}]},"session_id":"s"}'
read -r _eof
"#,
    );
    let rt = bridged_runtime(dir.path(), binary, &sink, Some(Arc::clone(&bridge)))
        .with_steer_idle_timeout(Duration::from_millis(500))
        .with_tool_busy_bound(Duration::from_millis(500))
        .with_exit_grace(Duration::from_millis(500));
    let thread = thread(&rt).await;
    rt.start_turn(&thread, input()).await.unwrap();
    steer_when_ready(&rt, &thread, dir.path(), "and then this").await;
    wait_for(|| sink.finished.lock().unwrap().len() == 1).await;
    assert!(sink.unread.lock().unwrap().is_empty(), "the CLI started it");
}

/// Sol 1: flushing a held steer the CLI is slow to read happens off the
/// output loop: the CLI's output after the hook ack is shown at once.
#[tokio::test]
async fn a_held_steer_flush_never_stalls_the_output() {
    let dir = tempfile::tempdir().unwrap();
    let sink = Arc::new(Recorder::default());
    let bridge = CliBridge::new(Duration::from_secs(10));
    let body = r#"#!/bin/sh
uuid_of() { echo "$1" | sed 's/.*"uuid":"\([^"]*\)".*/\1/' | cut -c1-36; }
read -r init
touch @DIR@/init
while [ ! -e @DIR@/go ]; do sleep 0.05; done
echo '{"type":"control_response","response":{"subtype":"success","request_id":"ironclaw-init","response":{}}}'
echo '{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hi"}},"parent_tool_use_id":null,"session_id":"s","uuid":"e1"}'
while [ ! -e @DIR@/release ]; do sleep 0.05; done
read -r prompt
read -r steer
echo '{"type":"result","subtype":"success","is_error":false,"duration_ms":5,"duration_api_ms":5,"num_turns":1,"result":"ok","session_id":"s","total_cost_usd":0}'
read -r _eof
"#;
    let binary = script(
        dir.path(),
        "claude",
        &body.replace("@DIR@", &dir.path().display().to_string()),
    );
    let rt = bridged_runtime(dir.path(), binary, &sink, Some(Arc::clone(&bridge)));
    let thread = thread(&rt).await;
    let mut events = bridge.subscribe();
    rt.start_turn(&thread, input()).await.unwrap();
    wait_for(|| dir.path().join("init").exists()).await;
    // Far bigger than a pipe buffer: its write blocks until the CLI reads.
    let big = "x".repeat(400_000);
    assert_eq!(
        rt.steer(&thread, &big, SteerHow::Steer).await.unwrap(),
        SteerOutcome::Steered
    );
    std::fs::write(dir.path().join("go"), "").unwrap();
    tokio::time::timeout(
        Duration::from_secs(3),
        wait_event(&mut events, |e| matches!(e, LiveEvent::Text { .. })),
    )
    .await
    .expect("output handled while the held steer was being written");
    std::fs::write(dir.path().join("release"), "").unwrap();
    wait_for(|| sink.finished.lock().unwrap().len() == 1).await;
}

/// Sol 3: the silence bound closed input, then the CLI starts the queued
/// steer: that read still counts (it is not sent again as a later turn).
#[tokio::test]
async fn a_steer_started_after_input_closed_is_not_sent_again() {
    let dir = tempfile::tempdir().unwrap();
    let sink = Arc::new(Recorder::default());
    let bridge = CliBridge::new(Duration::from_secs(10));
    let binary = fixture(
        dir.path(),
        r#"read -r steer
b=$(uuid_of "$steer")
life "$b" queued
result "$a" "done"
life "$a" completed
read -r _eof
life "$b" started
"#,
    );
    let rt = bridged_runtime(dir.path(), binary, &sink, Some(Arc::clone(&bridge)))
        .with_steer_idle_timeout(Duration::from_millis(500))
        .with_exit_grace(Duration::from_millis(800));
    let thread = thread(&rt).await;
    rt.start_turn(&thread, input()).await.unwrap();
    steer_when_ready(&rt, &thread, dir.path(), "read late").await;
    wait_for(|| sink.finished.lock().unwrap().len() == 1).await;
    assert!(
        sink.unread.lock().unwrap().is_empty(),
        "read during the exit grace: {:?}",
        sink.unread.lock().unwrap()
    );
}

/// Sol 3: Claude completes a command it never started; only `started` or
/// an echo proves a steer was read.
#[tokio::test]
async fn a_steer_completed_without_being_started_comes_back_unread() {
    let dir = tempfile::tempdir().unwrap();
    let sink = Arc::new(Recorder::default());
    let bridge = CliBridge::new(Duration::from_secs(10));
    let binary = fixture(
        dir.path(),
        r#"read -r steer
b=$(uuid_of "$steer")
life "$b" queued
result "$a" "done"
life "$a" completed
life "$b" completed
read -r _eof
"#,
    );
    let rt = bridged_runtime(dir.path(), binary, &sink, Some(Arc::clone(&bridge)));
    let thread = thread(&rt).await;
    rt.start_turn(&thread, input()).await.unwrap();
    steer_when_ready(&rt, &thread, dir.path(), "never started").await;
    wait_for(|| sink.finished.lock().unwrap().len() == 1).await;
    assert_eq!(
        *sink.unread.lock().unwrap(),
        vec!["never started".to_string()]
    );
}

/// Sol 4: with two calls waiting, the person's words go once, whole (past
/// the gate preview limit), as one denial's reason; the other is declined
/// plainly; no steer frame follows.
#[tokio::test]
async fn a_steer_at_two_gates_carries_its_whole_text_through_one_denial() {
    let dir = tempfile::tempdir().unwrap();
    let sink = Arc::new(Recorder::default());
    let bridge = CliBridge::new(Duration::from_secs(10));
    let binary = fixture(
        dir.path(),
        r#"hook h1 "rm -rf build"
hook h2 "rm -rf dist"
read -r one
echo "$one" >> @DIR@/answer.log
read -r two
echo "$two" >> @DIR@/answer.log
result "$a" "ok"
life "$a" completed
while IFS= read -r line; do echo "$line" >> @DIR@/input.log; done
"#,
    );
    let rt = bridged_runtime(dir.path(), binary, &sink, Some(Arc::clone(&bridge)));
    let thread = thread(&rt).await;
    let mut events = bridge.subscribe();
    rt.start_turn(&thread, input()).await.unwrap();
    for _ in 0..2 {
        wait_event(&mut events, |e| matches!(e, LiveEvent::GateOpened { .. })).await;
    }
    let text = format!("keep both folders {}", "and explain why ".repeat(200));
    assert!(text.chars().count() > 3_000);
    assert_eq!(
        rt.steer(&thread, &text, SteerHow::Steer).await.unwrap(),
        SteerOutcome::Steered
    );
    wait_for(|| sink.finished.lock().unwrap().len() == 1).await;
    let answers = std::fs::read_to_string(dir.path().join("answer.log")).unwrap();
    let answers: Vec<&str> = answers.lines().collect();
    assert_eq!(answers.len(), 2);
    assert!(
        answers
            .iter()
            .all(|a| a.contains(r#""permissionDecision":"deny""#))
    );
    let carrying: Vec<&&str> = answers
        .iter()
        .filter(|a| a.contains("keep both folders"))
        .collect();
    assert_eq!(carrying.len(), 1, "once: {answers:?}");
    assert!(carrying[0].contains(text.trim_end()), "whole text");
    let after = std::fs::read_to_string(dir.path().join("input.log")).unwrap_or_default();
    assert!(!after.contains("keep both folders"), "{after}");
}

/// Sol 6: a steer while Claude's own question waits answers the question
/// with the person's words as typed (no approval-denial sentence), and no
/// steer frame follows.
#[tokio::test]
async fn a_steer_at_a_pending_question_is_its_answer() {
    let dir = tempfile::tempdir().unwrap();
    let sink = Arc::new(Recorder::default());
    let bridge = CliBridge::new(Duration::from_secs(10));
    let binary = fixture(
        dir.path(),
        r#"echo '{"type":"control_request","request_id":"q1","request":{"subtype":"hook_callback","callback_id":"ironclaw-approval","input":{"hook_event_name":"PreToolUse","tool_name":"AskUserQuestion","tool_input":{"questions":[{"question":"Which database?","header":"DB","options":[{"label":"postgres"},{"label":"sqlite"}]}]},"tool_use_id":"q1"}}}'
read -r answer
echo "$answer" >> @DIR@/answer.log
result "$a" "ok"
life "$a" completed
while IFS= read -r line; do echo "$line" >> @DIR@/input.log; done
"#,
    );
    let rt = bridged_runtime(dir.path(), binary, &sink, Some(Arc::clone(&bridge)));
    let thread = thread(&rt).await;
    let mut events = bridge.subscribe();
    rt.start_turn(&thread, input()).await.unwrap();
    wait_event(&mut events, |e| {
        matches!(e, LiveEvent::QuestionOpened { .. })
    })
    .await;
    assert_eq!(
        rt.steer(&thread, "use sqlite", SteerHow::Steer)
            .await
            .unwrap(),
        SteerOutcome::Steered
    );
    wait_for(|| sink.finished.lock().unwrap().len() == 1).await;
    let answer = std::fs::read_to_string(dir.path().join("answer.log")).unwrap();
    assert!(answer.contains("wrote instead: use sqlite"), "{answer}");
    assert!(!answer.contains("declined this call"), "{answer}");
    let after = std::fs::read_to_string(dir.path().join("input.log")).unwrap_or_default();
    assert!(!after.contains("use sqlite"), "{after}");
}

// ── Review round 3 (Sol): one input owner per turn ─────────────────────────

/// The CLI acks the hook registration, then never reads its input again
/// while keeping its output open. `@AFTER@` runs after the ack.
const DEAF_AFTER_ACK: &str = r#"#!/bin/sh
read -r init
touch @DIR@/init
while [ ! -e @DIR@/go ]; do sleep 0.05; done
echo '{"type":"control_response","response":{"subtype":"success","request_id":"ironclaw-init","response":{}}}'
@AFTER@
"#;

fn deaf_fixture(dir: &Path, after: &str) -> PathBuf {
    script(
        dir,
        "claude",
        &DEAF_AFTER_ACK
            .replace("@AFTER@", after)
            .replace("@DIR@", &dir.display().to_string()),
    )
}

/// A steer bigger than any pipe buffer, held for the prompt: its write
/// stalls until the CLI reads.
async fn hold_a_big_steer(rt: &ClaudeCliRuntime, thread: &ThreadRecord, dir: &Path) -> String {
    wait_for(|| dir.join("init").exists()).await;
    let big = format!("big {}", "x".repeat(400_000));
    assert_eq!(
        rt.steer(thread, &big, SteerHow::Steer).await.unwrap(),
        SteerOutcome::Steered
    );
    std::fs::write(dir.join("go"), "").unwrap();
    big
}

/// Sol 1: the held-steer write times out while the CLI keeps its output
/// open with no result. Before, the writer only logged and the reader
/// waited forever; now the failed write closes input, wakes the reader, and
/// the turn ends after the exit grace, with the steer back unread.
#[tokio::test]
async fn a_write_that_times_out_ends_the_turn_even_without_a_result() {
    let dir = tempfile::tempdir().unwrap();
    let sink = Arc::new(Recorder::default());
    let bridge = CliBridge::new(Duration::from_secs(10));
    let binary = deaf_fixture(dir.path(), "while :; do sleep 1; done");
    let rt = bridged_runtime(dir.path(), binary, &sink, Some(Arc::clone(&bridge)))
        .with_write_timeout(Duration::from_millis(500))
        .with_exit_grace(Duration::from_millis(500));
    let thread = thread(&rt).await;
    rt.start_turn(&thread, input()).await.unwrap();
    let big = hold_a_big_steer(&rt, &thread, dir.path()).await;
    let started = std::time::Instant::now();
    wait_for(|| sink.finished.lock().unwrap().len() == 1).await;
    assert!(
        started.elapsed() < Duration::from_secs(4),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(
        sink.finished.lock().unwrap()[0].status,
        TurnEndStatus::Failed
    );
    assert_eq!(*sink.unread.lock().unwrap(), vec![big]);
}

/// Sol 1: while the held-steer write is stalled, the reader still handles
/// `command_lifecycle` and `result` frames and the output after them: it
/// never waits on stdin.
#[tokio::test]
async fn output_frames_are_handled_while_a_write_is_stalled() {
    let dir = tempfile::tempdir().unwrap();
    let sink = Arc::new(Recorder::default());
    let bridge = CliBridge::new(Duration::from_secs(10));
    let binary = deaf_fixture(
        dir.path(),
        r#"sleep 0.3
echo '{"type":"command_lifecycle","command_uuid":"other","state":"queued","session_id":"s"}'
echo '{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hi"}},"parent_tool_use_id":null,"session_id":"s","uuid":"e1"}'
while [ ! -e @DIR@/release ]; do sleep 0.05; done
read -r prompt
read -r steer
echo '{"type":"result","subtype":"success","is_error":false,"duration_ms":5,"duration_api_ms":5,"num_turns":1,"result":"ok","session_id":"s","total_cost_usd":0}'
read -r _eof"#,
    );
    let rt = bridged_runtime(dir.path(), binary, &sink, Some(Arc::clone(&bridge)))
        .with_steer_idle_timeout(Duration::from_millis(500))
        .with_steer_ack_timeout(Duration::from_millis(500))
        .with_exit_grace(Duration::from_millis(500));
    let thread = thread(&rt).await;
    let mut events = bridge.subscribe();
    rt.start_turn(&thread, input()).await.unwrap();
    hold_a_big_steer(&rt, &thread, dir.path()).await;
    tokio::time::timeout(
        Duration::from_secs(3),
        wait_event(&mut events, |e| matches!(e, LiveEvent::Text { .. })),
    )
    .await
    .expect("output after a lifecycle frame was held up by the stalled write");
    std::fs::write(dir.path().join("release"), "").unwrap();
    wait_for(|| sink.finished.lock().unwrap().len() == 1).await;
}

/// Sol 2: the reply that carries the steer's words is stuck behind a
/// stalled write past the receipt bound. It was already handed to the
/// writer, so it is waited for (not withdrawn) and the words reach the CLI
/// once, in the denial, never again as a steer frame.
#[tokio::test]
async fn a_gate_reply_stuck_behind_a_write_is_not_doubled_by_a_steer() {
    let dir = tempfile::tempdir().unwrap();
    let sink = Arc::new(Recorder::default());
    let bridge = CliBridge::new(Duration::from_secs(30));
    bridge.set_gate_receipt_timeout(Duration::from_millis(300));
    let binary = deaf_fixture(
        dir.path(),
        r#"echo '{"type":"control_request","request_id":"h1","request":{"subtype":"hook_callback","callback_id":"ironclaw-approval","input":{"hook_event_name":"PreToolUse","tool_name":"Bash","tool_input":{"command":"rm -rf build"},"tool_use_id":"h1"}}}'
while [ ! -e @DIR@/release ]; do sleep 0.05; done
read -r prompt
read -r steer
read -r answer
printf '%s\n' "$answer" >> @DIR@/input.log
echo '{"type":"result","subtype":"success","is_error":false,"duration_ms":5,"duration_api_ms":5,"num_turns":1,"result":"ok","session_id":"s","total_cost_usd":0}'
while IFS= read -r line; do printf '%s\n' "$line" | cut -c1-2000 >> @DIR@/input.log; done"#,
    );
    let rt = bridged_runtime(dir.path(), binary, &sink, Some(Arc::clone(&bridge)))
        .with_exit_grace(Duration::from_millis(500));
    let thread = thread(&rt).await;
    let mut events = bridge.subscribe();
    rt.start_turn(&thread, input()).await.unwrap();
    hold_a_big_steer(&rt, &thread, dir.path()).await;
    wait_event(&mut events, |e| matches!(e, LiveEvent::GateOpened { .. })).await;
    let steer = {
        let rt = &rt;
        let thread = thread.clone();
        async move {
            rt.steer(&thread, "use sqlite", SteerHow::Steer)
                .await
                .unwrap()
        }
    };
    let release = async {
        tokio::time::sleep(Duration::from_millis(1_000)).await;
        std::fs::write(dir.path().join("release"), "").unwrap();
    };
    let (outcome, ()) = tokio::join!(steer, release);
    assert_eq!(outcome, SteerOutcome::Steered);
    wait_for(|| sink.finished.lock().unwrap().len() == 1).await;
    let log = std::fs::read_to_string(dir.path().join("input.log")).unwrap();
    assert_eq!(log.matches("use sqlite").count(), 1, "{log}");
    assert!(
        log.lines().next().unwrap().contains("permissionDecision"),
        "{log}"
    );
}

// ── Round 4 (Sol): settlement from evidence, one Stop boundary ────────────

/// Sol 2 / Rule 1: the CLI took a steer and exited before saying whether it
/// started it. Missing evidence is not "unread": it is never replayed.
#[tokio::test]
async fn a_steer_the_cli_took_before_exiting_silently_is_not_replayed() {
    let dir = tempfile::tempdir().unwrap();
    let sink = Arc::new(Recorder::default());
    let bridge = CliBridge::new(Duration::from_secs(10));
    let binary = fixture(dir.path(), "read -r steer\nexit 0\n");
    let rt = bridged_runtime(dir.path(), binary, &sink, Some(Arc::clone(&bridge)));
    let thread = thread(&rt).await;
    rt.start_turn(&thread, input()).await.unwrap();
    steer_when_ready(&rt, &thread, dir.path(), "maybe read").await;
    wait_for(|| sink.finished.lock().unwrap().len() == 1).await;
    assert!(
        sink.unread.lock().unwrap().is_empty(),
        "replayed without evidence"
    );
}

/// Sol 4 / Rule 2: Stop is one boundary. While the CLI ignores SIGTERM for
/// the grace, a steer sent after Stop is not written to it; it is consumed
/// and handed to the engine (which shows the "not confirmed" notice).
#[tokio::test]
async fn a_steer_after_stop_is_never_written_during_the_signal_grace() {
    let dir = tempfile::tempdir().unwrap();
    let sink = Arc::new(Recorder::default());
    let bridge = CliBridge::new(Duration::from_secs(10));
    let binary = fixture(
        dir.path(),
        "trap '' TERM\nwhile IFS= read -r line; do printf '%s\\n' \"$line\" | cut -c1-300 >> @DIR@/input.log; done\n",
    );
    let rt = Arc::new(bridged_runtime(
        dir.path(),
        binary,
        &sink,
        Some(Arc::clone(&bridge)),
    ));
    let thread = thread(rt.as_ref()).await;
    rt.start_turn(&thread, input()).await.unwrap();
    wait_for(|| dir.path().join("ready").exists()).await;
    let stop = {
        let (rt, thread) = (Arc::clone(&rt), thread.clone());
        tokio::spawn(async move { rt.cancel(&thread, "stop").await.unwrap() })
    };
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        rt.steer(&thread, "after stop", SteerHow::Steer)
            .await
            .unwrap(),
        SteerOutcome::Steered
    );
    stop.await.unwrap();
    wait_for(|| sink.finished.lock().unwrap().len() == 1).await;
    let log = std::fs::read_to_string(dir.path().join("input.log")).unwrap_or_default();
    assert!(!log.contains("after stop"), "written after Stop: {log}");
    assert_eq!(*sink.unread.lock().unwrap(), vec!["after stop".to_string()]);
}

/// Init frame with a skill catalog, then one `Skill` call.
const SKILLS: &str = r#"#!/bin/sh
{ echo "$@" | tr '\n' ' '; echo; } >> "@ARGS@"
read -r _line
echo '{"type":"system","subtype":"init","cwd":"/w","session_id":"s","tools":[],"mcp_servers":[],"model":"claude-haiku-5-5","permissionMode":"default","skills":["hot","cold","fresh","pinned","ironclaw:mine","artifact-design","acme:cua-driver"]}'
echo '{"type":"assistant","message":{"id":"m","type":"message","role":"assistant","model":"claude-haiku-5-5","content":[{"type":"tool_use","id":"t1","name":"Skill","input":{"skill":"fresh"}}],"usage":{"input_tokens":1,"cache_read_input_tokens":0,"cache_creation_input_tokens":0,"output_tokens":1}},"session_id":"s","uuid":"u1"}'
echo '{"type":"result","subtype":"success","is_error":false,"duration_ms":1,"duration_api_ms":1,"num_turns":1,"result":"ok","session_id":"s","total_cost_usd":0,"usage":{"input_tokens":1,"cache_read_input_tokens":0,"cache_creation_input_tokens":0,"output_tokens":1}}'
"#;

/// The skill listing a turn launches with comes from the shared skill usage
/// store (this runtime's catalog, every source's uses, the person's pins)
/// merged with `.claude.json`'s `skillUsage`, which is never written; the
/// turn's init frame and `Skill` calls update the store. A pre-store state
/// file's ledger is imported once and set aside.
#[tokio::test]
async fn skill_listing_follows_the_shared_store() {
    let dir = tempfile::tempdir().unwrap();
    let sink = Arc::new(Recorder::default());
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let store = Arc::new(FilesystemSkillUsageStore::new(Arc::new(
        ScopedFilesystem::with_fixed_view(
            Arc::new(InMemoryBackend::new()),
            MountView::new(vec![MountGrant::new(
                MountAlias::new("/skill-usage").unwrap(),
                VirtualPath::new("/engine/tenants/t/users/u/skill-usage").unwrap(),
                MountPermissions::read_write(),
            )])
            .unwrap(),
        ),
    )));
    let owner = SkillUsageOwner {
        tenant_id: TenantId::new("t").unwrap(),
        user_id: UserId::new("u").unwrap(),
    };
    let source = SkillUsageSource::cli_runtime("claude-cli").unwrap();
    let name = |s: &str| SkillUsageName::new(s).unwrap();
    // The catalog of an earlier turn, and a pin set on the Skills page.
    store
        .record(
            &owner,
            &source,
            SkillUsageObservation {
                catalog: Some(vec![name("hot"), name("cold"), name("pinned")]),
                used: Vec::new(),
            },
            now,
        )
        .await
        .unwrap();
    store
        .set_pin(&owner, &name("pinned"), Some(SkillPin::AlwaysFull))
        .await
        .unwrap();
    // The pre-store state file: "hot" was used three times today.
    let legacy = dir.path().join("skills").join("claude-cli.json");
    std::fs::create_dir_all(legacy.parent().unwrap()).unwrap();
    std::fs::write(
        &legacy,
        serde_json::json!({
            "catalog": ["hot", "cold", "pinned"],
            "ledger": {"hot": {"count": 3, "last_used_ms": now}},
        })
        .to_string(),
    )
    .unwrap();
    // The account's own ranking: "cold" was used, but a year ago.
    let account = serde_json::json!({
        "skillUsage": {"cold": {"usageCount": 1, "lastUsedAt": now - 365 * 86_400_000}},
    })
    .to_string();
    std::fs::write(dir.path().join(".claude.json"), &account).unwrap();
    let profile_dir = dir.path().join("plugin");
    std::fs::create_dir_all(profile_dir.join(".claude-plugin")).unwrap();
    std::fs::write(
        profile_dir.join(".claude-plugin/plugin.json"),
        r#"{"name":"ironclaw"}"#,
    )
    .unwrap();
    let args_log = dir.path().join("args.log");
    let body = SKILLS.replace("@ARGS@", args_log.to_str().unwrap());
    let mut config = claude_config(dir.path(), script(dir.path(), "claude", &body), None);
    config.skills = SkillListing {
        usage: CliSkillUsage::new(
            ironclaw_skills::usage::SharedSkillUsage::new(store.clone()),
            owner.clone(),
        ),
        legacy_state_file: Some(legacy.clone()),
    };
    let weak: Weak<dyn TurnEventSink> = Arc::downgrade(&sink) as Weak<dyn TurnEventSink>;
    let rt = ClaudeCliRuntime::new(config, weak, None)
        .unwrap()
        .with_thinking_summaries(false);
    let thread = thread(&rt).await;
    let turn = || {
        let mut turn = input();
        turn.profile = Some(TurnProfile {
            skills: Some(ProfileSkills {
                plugin_dir: profile_dir.clone(),
                index: String::new(),
                entries: vec![ProfileSkillEntry {
                    name: "mine".into(),
                    description: "The profile's own".into(),
                    skill_md: profile_dir.join("skills/mine/SKILL.md"),
                }],
            }),
            ..TurnProfile::default()
        });
        turn
    };
    for n in 1..=2 {
        rt.start_turn(&thread, turn()).await.unwrap();
        wait_for(|| sink.finished.lock().unwrap().len() == n).await;
    }

    let args = std::fs::read_to_string(&args_log).unwrap();
    let settings: Vec<serde_json::Value> = args
        .lines()
        .map(|line| {
            let rest = line.split("--settings ").nth(1).expect(line);
            let json = rest.split(' ').next().unwrap();
            serde_json::from_str(json).expect(json)
        })
        .collect();
    let first = &settings[0]["skillOverrides"];
    assert_eq!(first["hot"], "on", "the imported ledger counts");
    assert_eq!(first["cold"], "name-only");
    assert_eq!(first["pinned"], "on");
    assert_eq!(first["artifact-design"], "off");
    // A computer use engine's skill is never listed: using it is refused
    // (`desktop_cli`), so the model is not offered it.
    assert_eq!(first["cua-driver"], "off");
    assert!(first.get("fresh").is_none(), "not in the catalog yet");
    // The init frame replaced the catalog; the `Skill` call made "fresh" hot.
    let second = &settings[1]["skillOverrides"];
    assert_eq!(second["fresh"], "on");
    assert_eq!(second["ironclaw:mine"], "on", "the profile plugin stays on");
    assert_eq!(second["cold"], "name-only");
    assert_eq!(second["artifact-design"], "off");
    assert_eq!(
        second["acme:cua-driver"], "off",
        "an engine skill another plugin serves is off too"
    );
    let document = store.load(&owner).await.unwrap().unwrap();
    let record = &document.sources[&source];
    assert_eq!(record.ledger[&name("fresh")].count, 2);
    assert_eq!(record.ledger[&name("hot")].count, 3);
    assert!(
        record.catalog.contains(&name("mine")),
        "plugin skills are kept under their bare name"
    );
    assert_eq!(record.catalog.len(), 7);
    assert!(
        !legacy.exists(),
        "the legacy file is set aside once imported"
    );
    assert!(legacy.with_extension("json.imported").exists());
    assert_eq!(
        std::fs::read_to_string(dir.path().join(".claude.json")).unwrap(),
        account,
        "the account's file is never written"
    );
}

fn skill_store() -> Arc<FilesystemSkillUsageStore<InMemoryBackend>> {
    Arc::new(FilesystemSkillUsageStore::new(Arc::new(
        ScopedFilesystem::with_fixed_view(
            Arc::new(InMemoryBackend::new()),
            MountView::new(vec![MountGrant::new(
                MountAlias::new("/skill-usage").unwrap(),
                VirtualPath::new("/engine/tenants/t/users/u/skill-usage").unwrap(),
                MountPermissions::read_write(),
            )])
            .unwrap(),
        ),
    )))
}

fn skill_owner() -> SkillUsageOwner {
    SkillUsageOwner {
        tenant_id: TenantId::new("t").unwrap(),
        user_id: UserId::new("u").unwrap(),
    }
}

/// The `skillOverrides` of every launch the SKILLS script logged.
fn logged_overrides(args_log: &Path) -> Vec<serde_json::Value> {
    std::fs::read_to_string(args_log)
        .unwrap()
        .lines()
        .map(|line| {
            let rest = line.split("--settings ").nth(1).expect(line);
            let json: serde_json::Value =
                serde_json::from_str(rest.split(' ').next().unwrap()).unwrap();
            json["skillOverrides"].clone()
        })
        .collect()
}

fn skills_runtime(
    dir: &Path,
    sink: &Arc<Recorder>,
    store: Arc<dyn SkillUsageStore>,
    legacy: Option<PathBuf>,
) -> (ClaudeCliRuntime, PathBuf) {
    let args_log = dir.join("args.log");
    let body = SKILLS.replace("@ARGS@", args_log.to_str().unwrap());
    let mut config = claude_config(dir, script(dir, "claude", &body), None);
    config.skills = SkillListing {
        usage: CliSkillUsage::new(
            ironclaw_skills::usage::SharedSkillUsage::new(store),
            skill_owner(),
        ),
        legacy_state_file: legacy,
    };
    let weak: Weak<dyn TurnEventSink> = Arc::downgrade(sink) as Weak<dyn TurnEventSink>;
    (
        ClaudeCliRuntime::new(config, weak, None)
            .unwrap()
            .with_thinking_summaries(false),
        args_log,
    )
}

/// A skill the message asks for (`$name`) launches on, even pinned off; the
/// other pinned-off skill stays off.
#[tokio::test]
async fn a_requested_skill_launches_on_over_an_off_pin() {
    let dir = tempfile::tempdir().unwrap();
    let sink = Arc::new(Recorder::default());
    let store = skill_store();
    let source = SkillUsageSource::cli_runtime("claude-cli").unwrap();
    let name = |s: &str| SkillUsageName::new(s).unwrap();
    store
        .record(
            &skill_owner(),
            &source,
            SkillUsageObservation {
                catalog: Some(vec![name("cold"), name("gone"), name("hidden")]),
                used: Vec::new(),
            },
            1,
        )
        .await
        .unwrap();
    for skill in ["gone", "hidden"] {
        store
            .set_pin(&skill_owner(), &name(skill), Some(SkillPin::Off))
            .await
            .unwrap();
    }
    let (rt, args_log) = skills_runtime(dir.path(), &sink, store, None);
    let thread = thread(&rt).await;
    let mut turn = input();
    // Expanded @-mention context (a mentioned profile's soul) is data: a
    // skill it names is not requested.
    turn.text = format!(
        "please use $gone on this{}use $hidden{}",
        ironclaw_product_contracts::mention::MENTION_CONTEXT_OPEN,
        ironclaw_product_contracts::mention::MENTION_CONTEXT_CLOSE,
    );
    rt.start_turn(&thread, turn).await.unwrap();
    wait_for(|| sink.finished.lock().unwrap().len() == 1).await;
    let overrides = &logged_overrides(&args_log)[0];
    assert_eq!(overrides["gone"], "on", "{overrides}");
    assert_eq!(overrides["hidden"], "off", "{overrides}");
    assert_eq!(overrides["cold"], "name-only", "{overrides}");
}

/// ZLO's context meter reports the profile skills as this turn listed them
/// to the CLI: a name-only skill costs its name, an off one nothing, so the
/// instruction tokens drop under the same profile; and without a bridge (no
/// MCP server) no orchestrator tools are counted.
#[tokio::test]
async fn the_context_meter_counts_the_skills_as_the_turn_listed_them() {
    use ironclaw_product_contracts::orchestration::ContextCategory;
    let name = |s: &str| SkillUsageName::new(s).unwrap();
    let long = "A very long description the model reads on every turn. ".repeat(60);
    let meter = |managed: bool| {
        let long = long.clone();
        async move {
            let dir = tempfile::tempdir().unwrap();
            let sink = Arc::new(Recorder::default());
            let store = skill_store();
            let source = SkillUsageSource::cli_runtime("claude-cli").unwrap();
            store
                .record(
                    &skill_owner(),
                    &source,
                    SkillUsageObservation {
                        catalog: Some(vec![name("kept"), name("slim"), name("gone")]),
                        used: Vec::new(),
                    },
                    1,
                )
                .await
                .unwrap();
            store
                .set_pin(&skill_owner(), &name("slim"), Some(SkillPin::NameOnly))
                .await
                .unwrap();
            store
                .set_pin(&skill_owner(), &name("gone"), Some(SkillPin::Off))
                .await
                .unwrap();
            let store: Arc<dyn SkillUsageStore> = if managed {
                store
            } else {
                Arc::new(ironclaw_skills::usage::UnmanagedSkillUsage)
            };
            let plugin = dir.path().join("plugin");
            std::fs::create_dir_all(plugin.join(".claude-plugin")).unwrap();
            std::fs::write(
                plugin.join(".claude-plugin/plugin.json"),
                r#"{"name":"ironclaw"}"#,
            )
            .unwrap();
            let (rt, args_log) = skills_runtime(dir.path(), &sink, store, None);
            let thread = thread(&rt).await;
            let entry = |n: &str| ProfileSkillEntry {
                name: n.into(),
                description: long.clone(),
                skill_md: plugin.join(format!("skills/{n}/SKILL.md")),
            };
            let mut turn = input();
            turn.profile = Some(TurnProfile {
                skills: Some(ProfileSkills {
                    plugin_dir: plugin.clone(),
                    index: String::new(),
                    entries: vec![entry("kept"), entry("slim"), entry("gone")],
                }),
                ..TurnProfile::default()
            });
            let profile = turn.profile.clone();
            rt.start_turn(&thread, turn).await.unwrap();
            wait_for(|| sink.finished.lock().unwrap().len() == 1).await;
            if managed {
                let overrides = &logged_overrides(&args_log)[0];
                assert_eq!(overrides["ironclaw:slim"], "name-only", "{overrides}");
                assert_eq!(overrides["ironclaw:gone"], "off", "{overrides}");
            }
            rt.injected_context(&thread.thread_id, profile.as_ref(), None)
        }
    };
    let managed = meter(true).await;
    let unmanaged = meter(false).await;
    let description = ironclaw_orchestrator::context_report::estimate_tokens(&long);
    let (m, u) = (
        managed.tokens(ContextCategory::Instructions),
        unmanaged.tokens(ContextCategory::Instructions),
    );
    // Unmanaged lists all three in full; managed keeps one description.
    assert!(u >= m + 2 * description - 20, "managed {m}, unmanaged {u}");
    assert!(m >= description, "the kept skill is still counted: {m}");
    assert!(
        managed.tools.is_empty() && unmanaged.tools.is_empty(),
        "no MCP server"
    );
}

/// The context meter reports what a launched turn sent: a turn whose CLI
/// never starts keeps the thread's earlier record, and a thread whose first
/// launch fails has none (the meter shows the runtime's estimate).
#[tokio::test]
async fn a_failed_launch_keeps_the_context_meter_record() {
    let dir = tempfile::tempdir().unwrap();
    let sink = Arc::new(Recorder::default());
    let (rt, _) = skills_runtime(dir.path(), &sink, skill_store(), None);
    let launched = thread(&rt).await;
    let mut turn = input();
    turn.goal = Some("ship it".into());
    rt.start_turn(&launched, turn).await.unwrap();
    wait_for(|| sink.finished.lock().unwrap().len() == 1).await;
    let delivered = rt.injected_context(&launched.thread_id, None, None);

    // The CLI is gone: the next launch fails before anything is sent.
    std::fs::remove_file(dir.path().join("claude")).unwrap();
    let mut failing = input();
    failing.goal = Some("a much longer goal that never reached the CLI ".repeat(100));
    assert!(rt.start_turn(&launched, failing.clone()).await.is_err());
    assert_eq!(
        rt.injected_context(&launched.thread_id, None, None),
        delivered,
        "the failed launch is not what the CLI holds"
    );

    let fresh = thread(&rt).await;
    assert!(rt.start_turn(&fresh, failing).await.is_err());
    let never = ThreadId::new("never-ran").unwrap();
    assert_eq!(
        rt.injected_context(&fresh.thread_id, None, None),
        rt.injected_context(&never, None, None),
        "no record: the estimate"
    );
}

/// The shared store, except its first `import_ledger` fails.
#[derive(Debug)]
struct FailFirstImport {
    inner: Arc<FilesystemSkillUsageStore<InMemoryBackend>>,
    failed: std::sync::atomic::AtomicBool,
}

#[async_trait]
impl SkillUsageStore for FailFirstImport {
    async fn load(
        &self,
        owner: &SkillUsageOwner,
    ) -> Result<
        Option<ironclaw_skills::usage::SkillUsageDocument>,
        ironclaw_skills::usage::SkillUsageError,
    > {
        self.inner.load(owner).await
    }

    async fn record(
        &self,
        owner: &SkillUsageOwner,
        source: &SkillUsageSource,
        observation: SkillUsageObservation,
        now_ms: u64,
    ) -> Result<(), ironclaw_skills::usage::SkillUsageError> {
        self.inner.record(owner, source, observation, now_ms).await
    }

    async fn import_ledger(
        &self,
        owner: &SkillUsageOwner,
        source: &SkillUsageSource,
        ledger: ironclaw_skills::usage::SkillLedger,
    ) -> Result<(), ironclaw_skills::usage::SkillUsageError> {
        if !self.failed.swap(true, std::sync::atomic::Ordering::SeqCst) {
            return Err(ironclaw_skills::usage::SkillUsageError::Conflict);
        }
        self.inner.import_ledger(owner, source, ledger).await
    }

    async fn set_pin(
        &self,
        owner: &SkillUsageOwner,
        name: &SkillUsageName,
        pin: Option<SkillPin>,
    ) -> Result<ironclaw_skills::usage::SkillUsageDocument, ironclaw_skills::usage::SkillUsageError>
    {
        self.inner.set_pin(owner, name, pin).await
    }
}

/// A legacy state file whose import failed is kept, and imported (then set
/// aside) on the next turn.
#[tokio::test]
async fn a_failed_legacy_import_is_retried_on_the_next_turn() {
    let dir = tempfile::tempdir().unwrap();
    let sink = Arc::new(Recorder::default());
    let inner = skill_store();
    let store = Arc::new(FailFirstImport {
        inner: inner.clone(),
        failed: std::sync::atomic::AtomicBool::new(false),
    });
    let legacy = dir.path().join("skills").join("claude-cli.json");
    std::fs::create_dir_all(legacy.parent().unwrap()).unwrap();
    std::fs::write(
        &legacy,
        serde_json::json!({"ledger": {"hot": {"count": 3, "last_used_ms": 1}}}).to_string(),
    )
    .unwrap();
    let (rt, _args) = skills_runtime(dir.path(), &sink, store, Some(legacy.clone()));
    let thread = thread(&rt).await;
    let source = SkillUsageSource::cli_runtime("claude-cli").unwrap();
    let hot = SkillUsageName::new("hot").unwrap();
    let hot_count = || async {
        inner
            .load(&skill_owner())
            .await
            .unwrap()
            .unwrap()
            .sources
            .get(&source)
            .and_then(|r| r.ledger.get(&hot).map(|u| u.count))
    };

    rt.start_turn(&thread, input()).await.unwrap();
    wait_for(|| sink.finished.lock().unwrap().len() == 1).await;
    assert!(legacy.exists(), "a failed import keeps the file");
    assert!(!legacy.with_extension("json.imported").exists());
    assert_eq!(hot_count().await, None);

    rt.start_turn(&thread, input()).await.unwrap();
    wait_for(|| sink.finished.lock().unwrap().len() == 2).await;
    assert!(!legacy.exists(), "the retried import sets the file aside");
    assert!(legacy.with_extension("json.imported").exists());
    assert_eq!(hot_count().await, Some(3));
}

/// A side chat branches its parent's session natively: the fork owns a copy
/// of the parent's transcript under its own session id (cut back past a tool
/// call still running), reads the parent's history from it, and its first
/// turn resumes that copy, so the CLI replays the same prefix. A parent
/// with nothing on disk yet is `Unsupported`, which the engine answers with
/// a portable handoff.
#[tokio::test]
async fn a_native_fork_resumes_a_copy_of_its_parents_session() {
    let dir = tempfile::tempdir().unwrap();
    let sink = Arc::new(Recorder::default());
    let log = dir.path().join("fork-args.log");
    let body = ANSWER
        .replace("\"$ARGS_LOG\"", &log.display().to_string())
        .replace("mkdir -p \"$TRANSCRIPT_DIR\" && ", "")
        .replace(
            "echo '{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"hi\"}}' > \"$TRANSCRIPT_DIR/$SESSION.jsonl\"\n",
            "",
        );
    let rt = runtime(dir.path(), script(dir.path(), "claude", &body), &sink);
    let parent = thread(&rt).await;
    let request = || CreateThread {
        scope: parent.scope.clone(),
        title: Some("Side chat".into()),
        provider: None,
        model: parent.model.clone(),
        idempotency_key: "fork".into(),
    };
    assert!(matches!(
        rt.fork_native(&parent, request()).await,
        Err(RuntimeError::Unsupported(_))
    ));

    let session = parent.native_session_id.clone().unwrap();
    let work = dir.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    let project = dir
        .path()
        .join("projects")
        .join(ironclaw_cli_providers::claude::project_dir_name(&work));
    std::fs::create_dir_all(&project).unwrap();
    let cwd = work.display();
    let rows = [
        format!(
            r#"{{"type":"user","sessionId":"{session}","cwd":"{cwd}","message":{{"role":"user","content":"parent question"}}}}"#
        ),
        format!(
            r#"{{"type":"assistant","sessionId":"{session}","cwd":"{cwd}","message":{{"id":"m1","role":"assistant","content":[{{"type":"text","text":"parent answer"}}]}}}}"#
        ),
        format!(
            r#"{{"type":"assistant","sessionId":"{session}","cwd":"{cwd}","message":{{"id":"m2","role":"assistant","content":[{{"type":"tool_use","id":"t1","name":"Bash","input":{{}}}}]}}}}"#
        ),
    ];
    std::fs::write(project.join(format!("{session}.jsonl")), rows.join("\n")).unwrap();

    let created = rt.fork_native(&parent, request()).await.unwrap();
    let fork_session = created.native_session_id.clone().unwrap();
    assert_ne!(fork_session, session);
    let mut fork = ThreadRecord::new(
        created.thread_id,
        parent.scope.clone(),
        RuntimeId::new("claude-cli").unwrap(),
    );
    fork.native_session_id = Some(fork_session.clone());
    fork.model = created.model;

    let history = rt.history(&fork, 50).await.unwrap();
    let texts: Vec<&str> = history.iter().map(|m| m.text.as_str()).collect();
    assert_eq!(texts, ["parent question", "parent answer"]);
    let copy = std::fs::read_to_string(project.join(format!("{fork_session}.jsonl"))).unwrap();
    assert!(
        !copy.contains(&session) && !copy.contains("tool_use"),
        "{copy}"
    );
    // The parent's own transcript is untouched.
    assert_eq!(rt.history(&parent, 50).await.unwrap().len(), 3);

    rt.start_turn(&fork, input()).await.unwrap();
    wait_for(|| sink.finished.lock().unwrap().len() == 1).await;
    let args = std::fs::read_to_string(&log).unwrap();
    assert!(args.contains(&format!("--resume {fork_session}")), "{args}");
}

// ── Background commands, steers and failures as T3 Code handles them ────────

/// The 2.1.358 frames around a command (its call and its task).
const TASKS: &str = r#"
call() { echo "{\"type\":\"assistant\",\"message\":{\"id\":\"m1\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-opus-5-6\",\"content\":[{\"type\":\"tool_use\",\"id\":\"$1\",\"name\":\"Bash\",\"input\":{\"command\":\"make\"}}]},\"parent_tool_use_id\":null,\"session_id\":\"s\",\"uuid\":\"u1\"}"; }
started() { echo "{\"type\":\"system\",\"subtype\":\"task_started\",\"task_id\":\"$1\",\"run_id\":\"r-$1\",\"tool_use_id\":\"$2\",\"description\":\"d\",\"is_backgrounded\":$3,\"task_type\":\"local_bash\",\"uuid\":\"u\",\"session_id\":\"s\"}"; }
running() { echo "{\"type\":\"system\",\"subtype\":\"background_tasks_changed\",\"tasks\":[$1],\"uuid\":\"u\",\"session_id\":\"s\"}"; }
returned() { echo "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"tool_result\",\"tool_use_id\":\"$1\",\"content\":\"In the background.\"}]},\"parent_tool_use_id\":null,\"session_id\":\"s\",\"uuid\":\"u\",\"tool_use_result\":{\"backgroundTaskId\":\"$2\",\"backgroundOutputPath\":\"@DIR@/$2.output\"}}"; }
ended() { echo "{\"type\":\"system\",\"subtype\":\"task_notification\",\"task_id\":\"$1\",\"run_id\":\"r-$1\",\"status\":\"completed\",\"output_file\":\"\",\"summary\":\"done\",\"uuid\":\"u\",\"session_id\":\"s\"}"; }
woke() { echo "{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"duration_ms\":5,\"duration_api_ms\":5,\"num_turns\":1,\"result\":\"$2\",\"session_id\":\"s\",\"total_cost_usd\":0,\"usage\":{\"input_tokens\":3,\"output_tokens\":4},\"origin\":{\"kind\":\"task-notification\",\"runId\":\"r-$1\"}}"; }
moved() { echo "{\"type\":\"control_response\",\"response\":{\"subtype\":\"success\",\"request_id\":\"ironclaw-move:$1\",\"response\":{\"backgrounded\":$2}}}"; }
"#;

/// A steer arrives while a command runs: the CLI is asked to move that
/// command aside (again when it cannot yet), Claude reads the steer, and the
/// turn stays open until the command ended and Claude answered that, with
/// its tool calls still approved.
#[tokio::test]
async fn a_steer_moves_the_running_command_aside_and_the_turn_waits_for_it() {
    let dir = tempfile::tempdir().unwrap();
    let sink = Arc::new(Recorder::default());
    let bridge = CliBridge::new(Duration::from_secs(10));
    let binary = fixture(
        dir.path(),
        &format!(
            r#"{TASKS}
call tu1; started t1 tu1 false
read -r steer; echo "$steer" >> @DIR@/input.log
b=$(uuid_of "$steer"); life "$b" queued
read -r move; echo "$move" >> @DIR@/input.log; moved tu1 false
read -r move; echo "$move" >> @DIR@/input.log
running '{{"task_id":"t1","run_id":"r-t1"}}'; moved tu1 true; returned tu1 t1
life "$b" started
result "$a" "Four, and the build runs on."
life "$a" completed; life "$b" completed
sleep 0.6
ended t1; running ""
sleep 0.3
hook h9 "ls out"
read -r answer; echo "$answer" >> @DIR@/input.log
returned h9 none
sleep 0.3
woke t1 "The build passed."
read -r _eof && echo open >> @DIR@/input.log
"#
        ),
    );
    let rt = bridged_runtime(dir.path(), binary, &sink, Some(Arc::clone(&bridge)));
    let thread = thread(&rt).await;
    let mut events = bridge.subscribe();
    rt.start_turn(&thread, input()).await.unwrap();
    steer_when_ready(&rt, &thread, dir.path(), "/usr/bin/env, what is it?").await;
    wait_for(|| {
        let log = std::fs::read_to_string(dir.path().join("input.log"));
        log.is_ok_and(|log| log.lines().count() == 3)
    })
    .await;
    follow_turn(
        &bridge,
        &mut events,
        &thread.thread_id,
        Some(GateAnswer::Approve),
    )
    .await;
    wait_for(|| sink.finished.lock().unwrap().len() == 1).await;

    let log = std::fs::read_to_string(dir.path().join("input.log")).unwrap();
    let sent: Vec<serde_json::Value> = log
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(sent.len(), 4, "{log}");
    assert_eq!(sent[0]["priority"], "next");
    assert_eq!(sent[0]["client_composed"], true, "a path is no command");
    for request in &sent[1..3] {
        assert_eq!(request["request"]["subtype"], "background_tasks");
        assert_eq!(request["request"]["tool_use_id"], "tu1");
    }
    assert!(
        sent[3]
            .to_string()
            .contains(r#""permissionDecision":"allow""#)
    );
    let outcome = sink.finished.lock().unwrap()[0].clone();
    assert_eq!(outcome.status, TurnEndStatus::Completed);
    assert_eq!(
        outcome.final_text.as_deref(),
        Some("Four, and the build runs on.\n\nThe build passed.")
    );
    assert!(sink.unread.lock().unwrap().is_empty());
}

/// A server never ends: once it has been quiet for the bound (its output
/// counts as life) the turn ends with its answer and says what it stopped.
/// A Stop while the turn only waits for it keeps the answer too.
#[tokio::test]
async fn a_background_server_holds_the_turn_only_so_long() {
    for stop in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let sink = Arc::new(Recorder::default());
        let bridge = CliBridge::new(Duration::from_secs(10));
        let binary = fixture(
            dir.path(),
            &format!(
                r#"{TASKS}
call tu1; running '{{"task_id":"t1"}}'; started t1 tu1 true; returned tu1 t1
result "$a" "The server is up."
life "$a" completed
touch @DIR@/answered
for i in 1 2 3 4 5; do echo line >> @DIR@/t1.output; sleep 0.3; done
touch @DIR@/silent
read -r _eof
sleep 20
"#
            ),
        );
        let quiet = Duration::from_millis(if stop { 30_000 } else { 800 });
        let rt = bridged_runtime(dir.path(), binary, &sink, Some(Arc::clone(&bridge)))
            .with_background_wait(quiet, Duration::from_secs(30))
            .with_exit_grace(Duration::from_millis(300));
        let thread = thread(&rt).await;
        rt.start_turn(&thread, input()).await.unwrap();
        wait_for(|| dir.path().join("answered").exists()).await;
        if stop {
            tokio::time::sleep(Duration::from_millis(300)).await;
            rt.cancel(&thread, "stop").await.unwrap();
        }
        wait_for(|| sink.finished.lock().unwrap().len() == 1).await;
        assert_eq!(dir.path().join("silent").exists(), !stop, "output is life");
        let outcome = sink.finished.lock().unwrap()[0].clone();
        assert_eq!(outcome.status, TurnEndStatus::Completed);
        let text = outcome.final_text.unwrap();
        assert!(text.starts_with("The server is up."), "{text}");
        assert_eq!(text.contains("was stopped"), !stop, "{text}");
    }
}

/// Claude took a steer into the conversation and was stopped before it said
/// so: its journal is the evidence, and the steer does not come back.
#[tokio::test]
async fn a_steer_the_journal_holds_was_read_although_the_turn_was_stopped() {
    let dir = tempfile::tempdir().unwrap();
    let sink = Arc::new(Recorder::default());
    let bridge = CliBridge::new(Duration::from_secs(10));
    let folder = ironclaw_cli_providers::claude::project_dir_name(&dir.path().join("work"));
    let projects = dir.path().join("projects").join(folder);
    std::fs::create_dir_all(&projects).unwrap();
    let binary = fixture(
        dir.path(),
        r#"read -r one; read -r two
b=$(uuid_of "$one")
echo "{\"type\":\"attachment\",\"attachment\":{\"type\":\"queued_command\",\"commandMode\":\"prompt\",\"prompt\":\"read me\",\"source_uuid\":\"$b\"}}" >> @DIR@/journal.jsonl
touch @DIR@/taken
sleep 20
"#,
    );
    let rt = bridged_runtime(dir.path(), binary, &sink, Some(Arc::clone(&bridge)));
    let thread = thread(&rt).await;
    let session = thread.native_session_id.clone().unwrap();
    std::os::unix::fs::symlink(
        dir.path().join("journal.jsonl"),
        projects.join(format!("{session}.jsonl")),
    )
    .unwrap();
    rt.start_turn(&thread, input()).await.unwrap();
    steer_when_ready(&rt, &thread, dir.path(), "read me").await;
    steer_when_ready(&rt, &thread, dir.path(), "never seen").await;
    wait_for(|| dir.path().join("taken").exists()).await;
    rt.cancel(&thread, "stop").await.unwrap();
    wait_for(|| sink.finished.lock().unwrap().len() == 1).await;
    assert_eq!(*sink.unread.lock().unwrap(), ["never seen"]);
}

/// A failed turn says why in Claude Code's own words, or in ours when only
/// the way it failed is known; what stderr holds is never shown. Only a
/// limit that resets arms a later try.
#[tokio::test]
async fn a_failed_turn_says_why() {
    let failed = |fields: &str| {
        format!(
            r#"echo '{{"type":"result","is_error":true,"duration_ms":5,"duration_api_ms":0,"num_turns":0,"session_id":"s","total_cost_usd":0,{fields}}}'"#
        )
    };
    let blocked = r#"echo '{"type":"rate_limit_event","rate_limit_info":{"status":"rejected","rateLimitType":"overage","overageDisabledReason":"org_level_disabled","resetsAt":4000000000},"session_id":"s","uuid":"u"}'
"#;
    let credits = failed(
        r#""subtype":"success","api_error_status":429,"result":"API Error: Usage credits required for 1M context""#,
    );
    let cases = [
        (
            failed(
                r#""subtype":"error_during_execution","errors":["Invalid settings in /home/ada/.claude/settings.json"]"#,
            ),
            "Claude Code: Invalid settings in a file",
            None,
        ),
        (
            failed(
                r#""subtype":"success","api_error_status":529,"result":"API Error: 529 {\"type\":\"error\"}""#,
            ),
            "Claude is overloaded right now. Try again in a few minutes.",
            None,
        ),
        (
            failed(
                r#""subtype":"error_during_execution","errors":["No conversation found with session ID: 5513404b"]"#,
            ),
            "Claude Code can no longer open this conversation. Start a new thread to go on.",
            None,
        ),
        (
            format!("{blocked}{credits}"),
            "Claude Code: API Error: Usage credits required for 1M context",
            None,
        ),
        (
            "echo 'rotate: refusing to start: usage limit reached, resets at 2096-10-02T07:06:40Z' >&2; exit 1".to_string(),
            "usage_limit: the Claude subscription limit is reached",
            Some(4_000_000_000_000),
        ),
        (
            "echo 'secret-host: boom' >&2; exit 3".to_string(),
            "claude cli exited without a result (exit 3)",
            None,
        ),
    ];
    for (body, error, resets_at) in cases {
        let dir = tempfile::tempdir().unwrap();
        let sink = Arc::new(Recorder::default());
        let binary = script(
            dir.path(),
            "claude",
            &format!("#!/bin/sh\nread -r _line\n{body}\n"),
        );
        let rt = runtime(dir.path(), binary, &sink);
        let thread = thread(&rt).await;
        rt.start_turn(&thread, input()).await.unwrap();
        wait_for(|| sink.finished.lock().unwrap().len() == 1).await;
        let outcome = sink.finished.lock().unwrap()[0].clone();
        assert_eq!(outcome.status, TurnEndStatus::Failed);
        assert_eq!(outcome.error.as_deref(), Some(error));
        assert_eq!(outcome.usage_limit_resets_at, resets_at, "{error}");
    }

    // A program that is gone, and a script whose interpreter is.
    let dir = tempfile::tempdir().unwrap();
    let orphan = script(dir.path(), "claude", "#!/no/such/node\n");
    for (binary, why) in [
        (dir.path().join("gone"), "no longer where ZLO found it"),
        (orphan, "such as node"),
    ] {
        let sink = Arc::new(Recorder::default());
        let rt = runtime(dir.path(), binary, &sink);
        let thread = thread(&rt).await;
        let error = rt.start_turn(&thread, input()).await.unwrap_err();
        assert!(error.to_string().contains(why), "{error}");
    }
}

/// The CLI ended before it took the first prompt and left a transcript with
/// only bookkeeping: it can be neither resumed nor started again, so the
/// next turn puts it aside and starts anew.
#[tokio::test]
async fn a_session_without_a_conversation_starts_anew() {
    let dir = tempfile::tempdir().unwrap();
    let sink = Arc::new(Recorder::default());
    let rt = runtime(
        dir.path(),
        script(
            dir.path(),
            "claude",
            &format!(
                "#!/bin/sh\necho \"$@\" > {}/args.log\nread -r _line\n",
                dir.path().display()
            ),
        ),
        &sink,
    );
    let thread = thread(&rt).await;
    let session = thread.native_session_id.clone().unwrap();
    let folder = ironclaw_cli_providers::claude::project_dir_name(&dir.path().join("work"));
    let projects = dir.path().join("projects").join(folder);
    std::fs::create_dir_all(&projects).unwrap();
    let transcript = projects.join(format!("{session}.jsonl"));
    std::fs::write(
        &transcript,
        "{\"type\":\"queue-operation\",\"operation\":\"enqueue\"}\n",
    )
    .unwrap();
    rt.start_turn(&thread, input()).await.unwrap();
    wait_for(|| sink.finished.lock().unwrap().len() == 1).await;
    let args = std::fs::read_to_string(dir.path().join("args.log")).unwrap();
    assert!(args.contains(&format!("--session-id {session}")), "{args}");
    assert!(!transcript.exists());
    assert_eq!(
        std::fs::read_dir(&projects).unwrap().count(),
        1,
        "put aside, not deleted"
    );
}

/// Newer models write what they say ahead of a tool call as a second
/// thinking block. It is shown as text, live and in the history; other
/// thinking stays thinking.
#[tokio::test]
async fn what_claude_says_ahead_of_a_tool_call_is_text() {
    let dir = tempfile::tempdir().unwrap();
    let sink = Arc::new(Recorder::default());
    let bridge = CliBridge::new(Duration::from_secs(10));
    let folder = ironclaw_cli_providers::claude::project_dir_name(&dir.path().join("work"));
    let projects = dir.path().join("projects").join(folder);
    std::fs::create_dir_all(&projects).unwrap();
    let binary = fixture(
        dir.path(),
        r#"ev() { echo "{\"type\":\"stream_event\",\"event\":$1,\"parent_tool_use_id\":null,\"session_id\":\"s\",\"uuid\":\"e\"}"; }
open() { ev "{\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"$1\"}}"; }
think() { open thinking; ev "{\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"$1\"}}"; }
start() { ev "{\"type\":\"message_start\",\"message\":{\"model\":\"claude-opus-5-6\"}}"; }
start; think "Weighing it."; think "Now the docs."; open tool_use; ev '{"type":"message_stop"}'
start; think "One."; think "Two."; open text; ev '{"type":"message_stop"}'
result "$a" "done"
life "$a" completed
read -r _eof
"#,
    );
    let rt = bridged_runtime(dir.path(), binary, &sink, Some(Arc::clone(&bridge)));
    let thread = thread(&rt).await;
    let mut events = bridge.subscribe();
    rt.start_turn(&thread, input()).await.unwrap();
    let seen = follow_turn(&bridge, &mut events, &thread.thread_id, None).await;
    let last = |pick: fn(&LiveEvent) -> Option<String>| {
        seen.iter().rev().find_map(pick).unwrap_or_default()
    };
    let text = last(|e| match e {
        LiveEvent::Text { body, .. } => Some(body.clone()),
        _ => None,
    });
    let thinking = last(|e| match e {
        LiveEvent::Thinking { body, .. } => Some(body.clone()),
        _ => None,
    });
    assert_eq!(text, "Now the docs.");
    assert!(
        thinking.contains("One.") && thinking.contains("Two.") && !thinking.contains("docs"),
        "{thinking}"
    );

    let row = |block: &str| {
        format!(
            r#"{{"type":"assistant","message":{{"id":"m1","model":"claude-opus-5-6","content":[{block}]}}}}"#
        )
    };
    let journal = [
        row(r#"{"type":"thinking","thinking":""}"#),
        row(r#"{"type":"thinking","thinking":"Now the docs.\n\n"}"#),
        row(r#"{"type":"tool_use","name":"Bash","input":{"command":"ls"}}"#),
    ];
    let session = thread.native_session_id.clone().unwrap();
    std::fs::write(
        projects.join(format!("{session}.jsonl")),
        journal.join("\n"),
    )
    .unwrap();
    let history = rt.history(&thread, 10).await.unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].text, "Now the docs.");
    assert_eq!(history[0].tool_calls, ["Bash(ls)"]);
}
