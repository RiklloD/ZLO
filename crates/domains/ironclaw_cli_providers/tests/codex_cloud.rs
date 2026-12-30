//! The Codex Cloud runtime against a fake `codex` that replays the
//! `codex exec --cloud --json` stream (shapes from codex-cli 0.180.0). No
//! test reaches the network or a real account. Pinned here:
//!
//! - what leaves this computer: the prompt on stdin and nothing else;
//! - who may start a run: a garden profile, in its mapped repository, on a
//!   ChatGPT subscription;
//! - a run ZLO lost sight of is never sent again by itself, across restarts;
//! - Stop is reported as a stop only when Codex confirmed it.
#![cfg(unix)]
#![deny(clippy::let_underscore_must_use)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine as _;
use ironclaw_cli_providers::codex_cloud::{CodexCloudConfig, CodexCloudRuntime, load_settings};
use ironclaw_host_api::ids::{TenantId, ThreadId, UserId};
use ironclaw_orchestrator::model::{Millis, ProfileId, RuntimeId, ThreadRecord, ThreadScope};
use ironclaw_orchestrator::runtime::*;
use serde_json::{Value, json};

const CLOUD: &str = "0199a213-81c0-7800-8aa1-bbab2a035a53";
const ENV: &str = "asenvcfg_test";

#[derive(Default)]
struct Recorder(Mutex<Vec<TurnOutcome>>);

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
        self.0.lock().unwrap().push(outcome);
    }
}

const PRELUDE: &str = r#"#!/bin/sh
D='__DIR__'
printf '%s\n' "$*" >> "$D/args"
env > "$D/env"
pwd > "$D/cwd"
cat > "$D/stdin"
started() { printf '{"type":"thread.started","thread_id":"%s"}\n' "$1"; }
turn() { printf '{"type":"turn.started"}\n'; }
say() { printf '{"type":"item.completed","item":{"id":"item_1","type":"agent_message","text":"%s"}}\n' "$1"; }
done_() { printf '{"type":"turn.completed","usage":{"input_tokens":1500,"cached_input_tokens":500,"output_tokens":40,"reasoning_output_tokens":0}}\n'; }
C=0199a213-81c0-7800-8aa1-bbab2a035a53
"#;
const GOOD: &str = "started $C; turn; say 'Opened the change.'; done_";

struct Bench {
    dir: tempfile::TempDir,
    recorder: Arc<Recorder>,
    rt: CodexCloudRuntime,
}

fn jwt(account: &str, user: &str, plan: &str) -> String {
    let claims = json!({"https://api.openai.com/auth": {
        "chatgpt_account_id": account, "chatgpt_user_id": user, "chatgpt_plan_type": plan}});
    let body = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(claims.to_string());
    format!("e30.{body}.sig")
}

fn sign_in(dir: &Path, account: &str, user: &str, plan: &str) {
    let auth = json!({"auth_mode": "chatgpt", "OPENAI_API_KEY": null,
        "tokens": {"account_id": account, "id_token": jwt(account, user, plan),
                   "access_token": "a", "refresh_token": "r"}});
    std::fs::write(dir.join("codex-home/auth.json"), auth.to_string()).unwrap();
}

fn script(dir: &Path, body: &str) {
    let text = format!("{PRELUDE}{body}\n").replace("__DIR__", &dir.display().to_string());
    // A new file each time: a running script is never rewritten in place.
    let next = dir.join("codex.next");
    std::fs::write(&next, text).unwrap();
    std::fs::set_permissions(&next, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::rename(&next, dir.join("codex")).unwrap();
}

fn repo(dir: &Path) -> PathBuf {
    dir.join("repo")
}

fn write_config(dir: &Path, doc: &Value) -> PathBuf {
    let path = dir.join("state/config.json");
    std::fs::write(&path, doc.to_string()).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    path
}

fn config_doc(dir: &Path) -> Value {
    json!({
        "repositories": [{"root": repo(dir), "environment_id": ENV}],
        "garden": {"tenant_id": "t", "user_id": "u", "local_slots": 2, "cloud_slots": 3,
                   "profiles": [{"profile_id": "garden", "root": repo(dir)}]}
    })
}

fn runtime(dir: &Path, recorder: &Arc<Recorder>) -> CodexCloudRuntime {
    let sink: Weak<dyn TurnEventSink> = Arc::downgrade(recorder) as Weak<dyn TurnEventSink>;
    CodexCloudRuntime::new(
        CodexCloudConfig {
            binary: dir.join("codex"),
            state_dir: dir.join("state"),
            codex_home: dir.join("codex-home"),
            stop_grace: Duration::from_secs(3),
        },
        sink,
        None,
    )
    .unwrap()
}

fn bench(body: &str) -> Bench {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path();
    std::fs::create_dir_all(repo(path).join(".git")).unwrap();
    std::fs::create_dir_all(path.join("codex-home")).unwrap();
    std::fs::create_dir_all(path.join("state")).unwrap();
    std::fs::set_permissions(path.join("state"), std::fs::Permissions::from_mode(0o700)).unwrap();
    write_config(path, &config_doc(path));
    sign_in(path, "acct", "user", "plus");
    script(path, body);
    let recorder = Arc::new(Recorder::default());
    let rt = runtime(path, &recorder);
    Bench { dir, recorder, rt }
}

impl Bench {
    fn path(&self) -> &Path {
        self.dir.path()
    }

    /// The backend started again over the same state.
    fn restart(&mut self) {
        self.rt = runtime(self.dir.path(), &self.recorder);
    }

    async fn thread(&self) -> ThreadRecord {
        let scope = ThreadScope {
            tenant_id: TenantId::new("t").unwrap(),
            user_id: UserId::new("u").unwrap(),
            agent_id: None,
            project_id: None,
        };
        let created = self
            .rt
            .create_thread(CreateThread {
                scope: scope.clone(),
                title: None,
                provider: None,
                model: None,
                idempotency_key: "k".into(),
            })
            .await
            .unwrap();
        let mut thread = ThreadRecord::new(
            created.thread_id,
            scope,
            RuntimeId::new("codex-cloud").unwrap(),
        );
        thread.native_session_id = created.native_session_id;
        thread.profile_id = Some(ProfileId::new("garden").unwrap());
        thread
    }

    fn input(&self, text: &str, origin: TurnOrigin) -> TurnInput {
        TurnInput {
            text: text.into(),
            memory: Some(RecalledMemory {
                guidance: "SECRET-guidance".into(),
                recalled: Some("SECRET-recalled".into()),
            }),
            origin,
            model: None,
            goal: Some("SECRET-goal".into()),
            effort: None,
            profile: Some(TurnProfile {
                soul: "SECRET-soul".into(),
                folder: Some(repo(self.path())),
                skills: None,
            }),
            files: Vec::new(),
            work_dir: None,
            linked_machines: Some("SECRET-machines".into()),
            holds: Some("SECRET-holds".into()),
            briefing: Some("SECRET-briefing".into()),
        }
    }

    async fn send(&self, thread: &ThreadRecord, origin: TurnOrigin) -> TurnOutcome {
        let admitted = self
            .rt
            .start_turn(thread, self.input("Do the work", origin))
            .await
            .unwrap();
        assert!(matches!(admitted, TurnAdmission::Started { .. }));
        self.outcome().await
    }

    async fn outcome(&self) -> TurnOutcome {
        for _ in 0..600 {
            if let Some(outcome) = self.recorder.0.lock().unwrap().pop() {
                return outcome;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("the turn never ended");
    }

    async fn refusal(&self, thread: &ThreadRecord, input: TurnInput) -> String {
        let error = self.rt.start_turn(thread, input).await.unwrap_err();
        let text = error.to_string();
        assert!(
            !text.contains(self.path().to_str().unwrap()),
            "no host path"
        );
        text
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.path().join(name)).unwrap_or_default()
    }

    /// The command line of each launch, oldest first.
    fn runs(&self) -> Vec<String> {
        self.read("args").lines().map(str::to_string).collect()
    }

    async fn until(&self, name: &str) {
        for _ in 0..400 {
            if self.path().join(name).exists() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("{name} never appeared");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_sends_only_the_prompt_and_later_turns_resume_the_same_cloud_thread() {
    let mut b = bench(GOOD);
    let thread = b.thread().await;
    let mut first = b.input("Do the work", TurnOrigin::DelegatedBrief);
    first.model = Some("gpt-x".into());
    first.effort = Some("high".into());
    b.rt.start_turn(&thread, first).await.unwrap();
    let out = b.outcome().await;
    assert_eq!(out.status, TurnEndStatus::Completed, "{:?}", out.error);
    assert_eq!(out.final_text.as_deref(), Some("Opened the change."));
    let usage = out.usage.unwrap();
    assert_eq!((usage.input_tokens, usage.cache_read_tokens), (1000, 500));

    let run = b.runs().remove(0);
    assert!(
        run.starts_with("exec --cloud --env=asenvcfg_test --json "),
        "{run}"
    );
    assert!(run.contains("--model=gpt-x") && run.contains("--effort=high"));
    assert!(run.ends_with(" -") && !run.contains("Do the work"), "{run}");
    assert!(!run.contains("dangerously") && !run.contains("approve"));
    // The words alone: no memory, goal, soul, rules, files or folders.
    assert_eq!(b.read("stdin"), "Do the work");
    assert!(!b.read("cwd").contains("/repo"));

    b.restart();
    b.send(&thread, TurnOrigin::UserPrompt).await;
    let run = b.runs().remove(1);
    assert!(run.starts_with("exec resume --cloud --json "), "{run}");
    assert!(run.ends_with(&format!(" {CLOUD} -")), "{run}");
    assert!(!run.contains("--env") && !run.contains("--model"));

    let rows = b.rt.history(&thread, 10).await.unwrap();
    let said: Vec<&str> = rows.iter().map(|r| r.text.as_str()).collect();
    assert_eq!(said[..2], ["Do the work", "Opened the change."]);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_cli_never_sees_paid_keys_or_zlo_secrets() {
    let b = bench(GOOD);
    let thread = b.thread().await;
    b.send(&thread, TurnOrigin::UserPrompt).await;
    let env = b.read("env");
    // An allowlist, so a paid key or token of any name stays here. (What
    // the shell of the fake adds itself is let through.)
    let names: Vec<&str> = env
        .lines()
        .filter_map(|l| l.split_once('='))
        .map(|(n, _)| n)
        .collect();
    for name in names {
        assert!(
            [
                "PATH",
                "HOME",
                "CODEX_HOME",
                "LANG",
                "LC_ALL",
                "TMPDIR",
                "PWD",
                "OLDPWD",
                "SHLVL",
                "_"
            ]
            .contains(&name)
                || name.to_ascii_lowercase().ends_with("_proxy")
                || name.starts_with("SSL_CERT_")
                || name == "CODEX_CA_CERTIFICATE",
            "{name} reached the CLI"
        );
    }
    assert!(!env.contains("CARGO"), "the test's own environment did not");
    assert!(env.contains(&format!(
        "CODEX_HOME={}",
        b.path().join("codex-home").display()
    )));
    assert!(b.runs()[0].contains("forced_login_method=\"chatgpt\""));
}

#[tokio::test(flavor = "multi_thread")]
async fn only_a_garden_profile_in_its_mapped_repository_starts_a_run() {
    let b = bench(GOOD);
    let thread = b.thread().await;
    let ask = || b.input("Do the work", TurnOrigin::DelegatedBrief);

    let mut other = thread.clone();
    other.profile_id = Some(ProfileId::new("other").unwrap());
    b.refusal(&other, ask()).await;
    other.profile_id = None;
    b.refusal(&other, ask()).await;
    // The right profile, but another person's thread.
    let mut foreign = thread.clone();
    foreign.scope.user_id = UserId::new("someone").unwrap();
    b.refusal(&foreign, ask()).await;
    // Nova: ZLO's own tools only.
    other.profile_id =
        Some(ProfileId::new(ironclaw_product_contracts::profiles::NOVA_PROFILE_ID).unwrap());
    b.refusal(&other, ask()).await;

    let mut elsewhere = ask();
    elsewhere.profile.as_mut().unwrap().folder = Some(b.path().join("codex-home"));
    b.refusal(&thread, elsewhere).await;
    let mut no_folder = ask();
    no_folder.profile = None;
    b.refusal(&thread, no_folder).await;
    let mut worktree = ask();
    worktree.work_dir = Some(repo(b.path()));
    b.refusal(&thread, worktree).await;
    let mut files = ask();
    files.files = vec![repo(b.path()).join("notes.md")];
    b.refusal(&thread, files).await;
    // Another conversation's transcript never leaves this computer.
    let mut handoff = ask();
    handoff.text = "Context handoff (x)\n\n[End of context handoff]\n\n---\n\ngo".into();
    b.refusal(&thread, handoff).await;
    b.refusal(&thread, b.input("x", TurnOrigin::ContextHandoff))
        .await;
    b.refusal(&thread, b.input("x", TurnOrigin::ResultDelivery))
        .await;
    assert!(b.rt.adopt_thread(&thread).await.is_err());
    let mut effort = ask();
    effort.effort = Some("xhigh".into());
    b.refusal(&thread, effort).await;

    assert!(b.runs().is_empty(), "nothing was launched");
    // A refusal holds nothing: the next good turn runs.
    let out = b.send(&thread, TurnOrigin::DelegatedBrief).await;
    assert_eq!(out.status, TurnEndStatus::Completed);
}

#[tokio::test(flavor = "multi_thread")]
async fn only_a_chatgpt_subscription_runs_and_a_session_stays_with_its_account() {
    let b = bench(GOOD);
    let thread = b.thread().await;
    let ask = || b.input("Do the work", TurnOrigin::UserPrompt);
    let auth = b.path().join("codex-home/auth.json");
    let api_key = json!({"auth_mode": "apikey", "OPENAI_API_KEY": "sk-x"}).to_string();
    for body in [
        api_key.as_str(),
        "{\"OPENAI_API_KEY\":\"sk-x\"}",
        "{}",
        "not json",
    ] {
        std::fs::write(&auth, body).unwrap();
        b.refusal(&thread, ask()).await;
    }
    std::fs::remove_file(&auth).unwrap();
    b.refusal(&thread, ask()).await;
    for plan in [
        "free",
        "enterprise_cbp_usage_based",
        "hc_consumption",
        "enterprise_cbp_automation",
        "unrecognized",
        "",
    ] {
        sign_in(b.path(), "acct", "user", plan);
        b.refusal(&thread, ask()).await;
    }
    for (account, user) in [("", "user"), ("acct", "")] {
        sign_in(b.path(), account, user, "plus");
        b.refusal(&thread, ask()).await;
    }
    // An API key saved beside a good ChatGPT sign-in.
    sign_in(b.path(), "acct", "user", "plus");
    let saved = std::fs::read_to_string(&auth).unwrap();
    let mut both: Value = serde_json::from_str(&saved).unwrap();
    both["OPENAI_API_KEY"] = json!("sk-x");
    std::fs::write(&auth, both.to_string()).unwrap();
    b.refusal(&thread, ask()).await;
    assert!(b.rt.garden_subscription().await.is_err());
    assert!(b.runs().is_empty());

    sign_in(b.path(), "acct", "user", "plus");
    assert!(b.rt.garden_subscription().await.unwrap());
    b.send(&thread, TurnOrigin::UserPrompt).await;
    // The same workspace under another person is another account too.
    for (account, user) in [("acct2", "user"), ("acct", "user2")] {
        sign_in(b.path(), account, user, "plus");
        b.refusal(&thread, ask()).await;
    }
    assert_eq!(b.runs().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_stays_with_its_thread_environment_and_model() {
    let mut b = bench(GOOD);
    let thread = b.thread().await;
    b.send(&thread, TurnOrigin::UserPrompt).await;
    let ask = || b.input("Do the work", TurnOrigin::UserPrompt);

    let mut stolen = b.thread().await;
    stolen.native_session_id = thread.native_session_id.clone();
    b.refusal(&stolen, ask()).await;
    let mut path = thread.clone();
    path.native_session_id = Some("../../escape".into());
    b.refusal(&path, ask()).await;
    let mut model = ask();
    model.model = Some("gpt-other".into());
    b.refusal(&thread, model).await;

    let mut doc = config_doc(b.path());
    doc["repositories"][0]["environment_id"] = json!("asenvcfg_other");
    write_config(b.path(), &doc);
    b.restart();
    b.refusal(&thread, b.input("Do the work", TurnOrigin::UserPrompt))
        .await;
    assert_eq!(b.runs().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unverified_end_fails_and_is_never_sent_again_by_itself() {
    for body in [
        // The stream ends with no terminal event, whatever the exit code.
        "started $C; turn; say 'All done.'; exit 0",
        "started $C; turn; echo 'Error: app-server disconnected' >&2; exit 1",
        // Submitted or not: the CLI itself does not know.
        "started $C; echo \"Error: Check Cloud thread $C (message m) before retrying submission\" >&2; exit 1",
        "started $C; turn; echo 'not json'; done_",
        "started $C; turn; kill -KILL $$",
        "started $C; turn; echo \"Error: Cloud thread $C is waiting for approval or user input.\" >&2; exit 1",
    ] {
        let mut b = bench(body);
        let thread = b.thread().await;
        let out = b.send(&thread, TurnOrigin::DelegatedBrief).await;
        assert_eq!(out.status, TurnEndStatus::Failed, "{body}");
        assert!(out.final_text.is_none(), "{body}");
        assert!(out.error.unwrap().contains(CLOUD), "{body}");
        assert!(!out.cut_by_restart && out.usage_limit_resets_at.is_none());

        script(b.path(), GOOD);
        for restarted in [false, true] {
            if restarted {
                b.restart();
            }
            for origin in [
                TurnOrigin::DelegatedBrief,
                TurnOrigin::QueueDrain,
                TurnOrigin::AgentSend,
                TurnOrigin::Schedule,
            ] {
                b.refusal(&thread, b.input("Do the work", origin)).await;
            }
            // The engine's own "continue" settles as a failure, unsent.
            let out = b.send(&thread, TurnOrigin::AutoContinue).await;
            assert_eq!(out.status, TurnEndStatus::Failed);
        }
        assert_eq!(b.runs().len(), 1, "{body}");
        // The person looked and goes on: the same Cloud thread.
        let out = b.send(&thread, TurnOrigin::UserPrompt).await;
        assert_eq!(out.status, TurnEndStatus::Completed);
        assert!(b.runs()[1].starts_with("exec resume --cloud"), "{body}");
        b.send(&thread, TurnOrigin::DelegatedBrief).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_backend_that_died_mid_run_leaves_the_session_closed_to_resends() {
    let mut b = bench("started $C; turn; touch \"$D/up\"; sleep 30");
    let thread = b.thread().await;
    b.rt.start_turn(&thread, b.input("Do the work", TurnOrigin::DelegatedBrief))
        .await
        .unwrap();
    b.until("up").await;
    b.restart();
    script(b.path(), GOOD);
    let told = b
        .refusal(&thread, b.input("Do the work", TurnOrigin::QueueDrain))
        .await;
    assert!(told.contains(CLOUD), "{told}");
    assert_eq!(b.runs().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_that_never_reached_cloud_may_be_sent_again() {
    let b = bench("echo 'Error: Sign in with ChatGPT and reopen Codex to use Cloud.' >&2; exit 1");
    let thread = b.thread().await;
    let out = b.send(&thread, TurnOrigin::DelegatedBrief).await;
    assert_eq!(out.status, TurnEndStatus::Failed);
    assert!(out.error.unwrap().contains("codex login"));
    script(b.path(), GOOD);
    let out = b.send(&thread, TurnOrigin::DelegatedBrief).await;
    assert_eq!(out.status, TurnEndStatus::Completed);
    assert!(b.runs()[1].starts_with("exec --cloud --env="));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_start_that_vanished_before_it_named_its_thread_closes_the_session() {
    let b = bench("kill -KILL $$");
    let thread = b.thread().await;
    b.send(&thread, TurnOrigin::DelegatedBrief).await;
    script(b.path(), GOOD);
    // Nothing to resume: not even the person's word sends it twice here.
    b.refusal(&thread, b.input("Do the work", TurnOrigin::UserPrompt))
        .await;
    assert_eq!(b.runs().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_turn_or_an_unproven_answer_is_a_failure_that_may_go_on() {
    for (body, says) in [
        (
            "started $C; turn; printf '{\"type\":\"turn.failed\",\"error\":{\"message\":\"usage limit SECRET-body\"}}\\n'; exit 1",
            "usage limit",
        ),
        ("started $C; turn; done_", "no answer"),
        (
            "started $C; turn; say 'Half'; done_; exit 1",
            "not verified",
        ),
    ] {
        let b = bench(body);
        let thread = b.thread().await;
        let out = b.send(&thread, TurnOrigin::DelegatedBrief).await;
        assert_eq!(out.status, TurnEndStatus::Failed, "{body}");
        let error = out.error.unwrap();
        assert!(error.contains(says), "{error}");
        assert!(!error.contains("SECRET"), "no provider body");
        assert!(out.usage_limit_resets_at.is_none(), "no automatic resume");
        script(b.path(), GOOD);
        let out = b.send(&thread, TurnOrigin::AgentSend).await;
        assert_eq!(out.status, TurnEndStatus::Completed);
        assert!(b.runs()[1].starts_with("exec resume"));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn stop_is_cancelled_only_when_codex_confirmed_it() {
    // SIGINT makes the CLI interrupt the Cloud turn, then exit 1. Short
    // sleeps in the foreground: whenever the signal lands, nothing is left
    // that holds the output open.
    let confirmed =
        "started $C; turn; trap 'exit 1' INT; touch \"$D/up\"; while :; do sleep 0.05; done";
    let b = bench(confirmed);
    let thread = b.thread().await;
    b.rt.start_turn(&thread, b.input("Do the work", TurnOrigin::UserPrompt))
        .await
        .unwrap();
    b.until("up").await;
    // One run at a time, and no steer into it.
    let busy = b.input("again", TurnOrigin::UserPrompt);
    assert_eq!(
        b.rt.start_turn(&thread, busy).await.unwrap(),
        TurnAdmission::Busy
    );
    let steer =
        b.rt.steer(&thread, "also", SteerHow::Restart)
            .await
            .unwrap();
    assert_eq!(steer, SteerOutcome::Rejected);
    b.rt.cancel(&thread, "stop").await.unwrap();
    assert_eq!(b.outcome().await.status, TurnEndStatus::Cancelled);
    script(b.path(), GOOD);
    b.send(&thread, TurnOrigin::AgentSend).await;
    assert!(b.runs()[1].starts_with("exec resume"));

    // A CLI that does not answer the interrupt: ended here, unknown there.
    let b = bench("started $C; turn; trap '' INT; touch \"$D/up\"; sleep 30");
    let thread = b.thread().await;
    b.rt.start_turn(&thread, b.input("Do the work", TurnOrigin::UserPrompt))
        .await
        .unwrap();
    b.until("up").await;
    b.rt.cancel(&thread, "stop").await.unwrap();
    let out = b.outcome().await;
    assert_eq!(out.status, TurnEndStatus::Interrupted);
    assert!(out.error.unwrap().contains("may still be running"));
    b.refusal(&thread, b.input("more", TurnOrigin::QueueDrain))
        .await;
    // Idempotent on an idle thread.
    b.rt.cancel(&thread, "stop").await.unwrap();
}

#[tokio::test]
async fn the_lane_is_hidden_from_pickers_and_couples_to_local_codex() {
    let b = bench(GOOD);
    let scope = b.thread().await.scope;
    assert!(b.rt.catalog(&scope).await.unwrap().is_empty());
    assert!(b.rt.garden_policy().is_some());
    assert_eq!(b.rt.garden_local_provider(), Some("codex"));
    assert!(!b.rt.supports_work_dir() && !b.rt.runs_host_tools_only());
    let caps = b.rt.capabilities();
    assert!(!caps.steer_in_turn && !caps.host_files && !caps.native_fork);
}

#[test]
fn only_a_private_complete_config_registers_the_lane() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path();
    let state = path.join("state");
    std::fs::create_dir_all(repo(path).join(".git")).unwrap();
    std::fs::create_dir_all(&state).unwrap();
    std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o700)).unwrap();
    let file = state.join("config.json");
    assert!(load_settings(&file).unwrap().is_none(), "opt-in");

    let good = config_doc(path);
    write_config(path, &good);
    assert!(load_settings(&file).unwrap().is_some());
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o666)).unwrap();
    assert!(load_settings(&file).is_err(), "others can write it");
    write_config(path, &good);
    std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o777)).unwrap();
    assert!(load_settings(&file).is_err(), "others can replace it");
    std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o700)).unwrap();

    let broken = |change: &dyn Fn(&mut Value)| {
        let mut doc = good.clone();
        change(&mut doc);
        write_config(path, &doc);
        assert!(load_settings(&file).is_err(), "{doc}");
    };
    broken(&|d| d["repositories"][0]["environment_id"] = json!("--oops x"));
    broken(&|d| d["repositories"][0]["root"] = json!("relative"));
    broken(&|d| d["extra"] = json!(true));
    broken(&|d| {
        d.as_object_mut().unwrap().remove("garden");
    });
    broken(&|d| {
        let twice = d["repositories"][0].clone();
        d["repositories"].as_array_mut().unwrap().push(twice);
    });
    // A profile without its repository or environment is off the lane, and
    // leaves the lane to the others.
    for change in [
        (|d, _| d["repositories"] = json!([])) as fn(&mut Value, &Path),
        |d, state| d["repositories"][0]["root"] = json!(state),
        |d, state| d["garden"]["profiles"][0]["root"] = json!(state),
    ] {
        let mut doc = good.clone();
        change(&mut doc, &state);
        write_config(path, &doc);
        let policy = runtime(path, &Arc::new(Recorder::default())).garden_policy();
        assert_eq!(policy.expect("readable").roots().count(), 0, "{doc}");
    }

    std::fs::remove_file(&file).unwrap();
    std::fs::write(path.join("real.json"), good.to_string()).unwrap();
    std::os::unix::fs::symlink(path.join("real.json"), &file).unwrap();
    assert!(load_settings(&file).is_err(), "never through a link");
}
