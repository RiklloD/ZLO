//! Drive the actual CLI conversation through a pseudo-terminal. Live probes
//! are deliberately opt-in and require a separate operator-owned scratch repo.
use super::*;
use ironclaw_host_api::ids::{TenantId, UserId};
use ironclaw_orchestrator::model::{Millis, ProfileId, ThreadScope};
use serde_json::json;
use std::os::unix::fs::PermissionsExt;
use tokio::sync::mpsc;

struct Sink(mpsc::Sender<TurnOutcome>);
#[async_trait]
impl TurnEventSink for Sink {
    async fn turn_started(&self, _: &ThreadId, _: Option<String>, _: Millis) {}
    async fn turn_finished(
        &self,
        _: &ThreadId,
        _: Option<String>,
        outcome: TurnOutcome,
        _: Millis,
    ) {
        self.0.send(outcome).await.unwrap();
    }
}

async fn run(
    provider: Provider,
    state: &Path,
    repo: &Path,
    worker: PathBuf,
    brief: &str,
) -> TurnOutcome {
    let (tx, mut rx) = mpsc::channel(1);
    let sink: Arc<dyn TurnEventSink> = Arc::new(Sink(tx));
    let runtime = Hosted::new(provider, state.into(), worker, Arc::downgrade(&sink), None).unwrap();
    assert!(runtime.garden_subscription().await.unwrap());
    let scope = ThreadScope {
        tenant_id: TenantId::new("t").unwrap(),
        user_id: UserId::new("u").unwrap(),
        agent_id: None,
        project_id: None,
    };
    let created = runtime
        .create_thread(CreateThread {
            scope: scope.clone(),
            title: None,
            provider: None,
            model: None,
            idempotency_key: "probe".into(),
        })
        .await
        .unwrap();
    let mut thread = ThreadRecord::new(created.thread_id, scope, runtime.id());
    thread.native_session_id = created.native_session_id;
    thread.profile_id = Some(ProfileId::new("probe").unwrap());
    let input = TurnInput {
        text: brief.into(),
        memory: None,
        origin: TurnOrigin::DelegatedBrief,
        model: None,
        goal: Some("never send the goal".into()),
        effort: None,
        profile: Some(TurnProfile {
            soul: "never send the soul".into(),
            folder: Some(repo.into()),
            skills: None,
        }),
        files: vec![],
        work_dir: None,
        linked_machines: None,
        holds: None,
        briefing: None,
    };
    let mut invalid = input.clone();
    invalid.files.push(repo.join("private"));
    assert!(runtime.start_turn(&thread, invalid).await.is_err());
    let mut invalid = input.clone();
    invalid.text.push_str("\x1b[201~\r");
    assert!(runtime.start_turn(&thread, invalid).await.is_err());
    let mut other = thread.clone();
    other.scope.user_id = UserId::new("other").unwrap();
    assert!(runtime.start_turn(&other, input.clone()).await.is_err());
    let admission = runtime.start_turn(&thread, input.clone()).await.unwrap();
    assert!(matches!(admission, TurnAdmission::Started { .. }));
    let outcome = rx.recv().await.unwrap();
    assert!(
        runtime
            .history(&thread, 10)
            .await
            .unwrap()
            .iter()
            .all(|m| !m.text.contains("never send"))
    );
    assert!(
        runtime.start_turn(&thread, input).await.is_err(),
        "never start a second session"
    );
    let mode = std::fs::metadata(state.join("transcripts"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o077, 0, "only the host owner can read a brief");
    let history = runtime.history(&thread, 10).await.unwrap();
    assert!(history.iter().any(|m| m.text == brief));
    outcome
}

const ACCOUNT: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
async fn simulate(provider: Provider, script: &str) -> TurnOutcome {
    let temp = tempfile::tempdir().unwrap();
    let state = temp.path().canonicalize().unwrap();
    let repo = state.join("repo");
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    std::fs::create_dir_all(state.join("readers/probe/.git")).unwrap();
    let entry = match provider {
        Provider::Claude => json!({"root":repo,"allow_repository_upload":true,"reader":"probe"}),
        Provider::Antigravity => json!({"root":repo,"project":"Demo"}),
    };
    let config = json!({"account":ACCOUNT, "repositories":[entry],"garden":{"tenant_id":"t","user_id":"u","local_slots":1,"cloud_slots":1,"profiles":[{"profile_id":"probe","root":repo}]}});
    std::fs::write(state.join("config.json"), config.to_string()).unwrap();
    let worker = state.join("worker");
    std::fs::write(
        &worker,
        format!(
            r#"#!/bin/sh
set -eu
case "$*" in
  *--check*) echo '{{"account":"{ACCOUNT}","remote_plans":["Google AI Pro","Google AI Ultra"]}}'; exit;;
  *'never send'*) exit 1;;
esac
test -t 0 && test -t 1 || exit 1
{script}
"#
        ),
    )
    .unwrap();
    std::fs::set_permissions(&worker, std::fs::Permissions::from_mode(0o700)).unwrap();
    let result = tokio::time::timeout(
        Duration::from_secs(12),
        run(provider, &state, &repo, worker, "tiny brief"),
    )
    .await
    .unwrap();
    assert!(!state.join("leaked").exists());
    result
}

#[tokio::test]
async fn hosted_fallback_project_never_receives_task() {
    let result=simulate(Provider::Antigravity,r#"
printf '\033[?2004hremote workspace (Google AI Pro)\nProject Not Found\n> \n? for shortcuts    remote · Demo · model\n'
if read -r input; then touch ../leaked; fi"#).await;
    assert!(result.error.unwrap().contains("project"));
}

#[tokio::test]
async fn hosted_claude_receipt_alone_is_unverified() {
    let result=simulate(Provider::Claude,r#"
case "$*" in
 *--start*) printf 'Created cloud session: probe\nView: https://claude.ai/code/session_abc123?from=cli\nResume with: claude --teleport session_abc123\n';;
 *--teleport*) printf 'Trust this folder?\n'; read -r answer;;
esac"#).await;
    assert_eq!(result.status, TurnEndStatus::Failed);
    assert!(result.error.unwrap().contains("session_abc123"));
}

#[tokio::test]
#[ignore = "uses the signed-in subscription and a dedicated scratch configuration"]
async fn hosted_live() {
    let state = PathBuf::from(std::env::var_os("ZLO_PROBE_STATE").unwrap());
    let worker = PathBuf::from(std::env::var_os("ZLO_PROBE_BINARY").unwrap());
    let provider = match std::env::var("ZLO_PROBE_PROVIDER").unwrap().as_str() {
        "claude" => Provider::Claude,
        "antigravity" => Provider::Antigravity,
        _ => panic!(),
    };
    let outcome = run(
        provider, &state, &state.join("zlo-probe"), worker,
        "Reply with the word ZLO_PROBE_OK inside the requested final answer format. No tools, files or changes.",
    ).await;
    eprintln!("{outcome:?}");
    assert_eq!(outcome.status, TurnEndStatus::Completed);
    assert!(outcome.final_text.unwrap().contains("ZLO_PROBE_OK"));
}

#[tokio::test]
async fn hosted_claude_checks_the_answer_in_a_separate_reader() {
    let result = simulate(Provider::Claude, r#"
case "$*" in
  *--start*)
    test "$(basename "$PWD")" = repo
    echo "$*" | sed -n 's/.*occurrences of key with \([0-9a-f]*\).*/\1/p' > ../key
    printf 'View: https://claude.ai/code/session_abc123?from=cli\nResume with: claude --teleport session_abc123\n';;
  *--teleport*)
    test "$(basename "$PWD")" = probe
    key="$(cat ../../key)"
    printf '● BEGIN_%s actual answer END_%s\n∷ Session resumed\n' "$key" "$key"
    read -r unused;;
esac"#).await;
    assert_eq!(result.status, TurnEndStatus::Completed, "{result:?}");
    assert_eq!(
        result.final_text.unwrap(),
        "actual answer\n\nhttps://claude.ai/code/session_abc123"
    );
}

#[tokio::test]
async fn hosted_antigravity_waits_for_the_remote_composer_and_idle() {
    let result=simulate(Provider::Antigravity,r#"
stty echo
printf '\033[?2004hremote workspace (Google AI Pro)\n> \n? for shortcuts    remote · Demo · model'
IFS= read -r line
case "$line" in *'never send'*) touch ../leaked; exit 1;; *'tiny brief'*) ;; *) exit 1;; esac
key=$(echo "$line" | sed -n 's/.*occurrences of key with \([0-9a-f]*\).*/\1/p')
printf '\033[2J\033[Hesc to cancel'
sleep 0.2
printf '\033[2J\033[HBEGIN_%s actual answer END_%s\n? for shortcuts   remote · Demo · model\n' "$key" "$key"
sleep 1"#).await;
    assert_eq!(result.status, TurnEndStatus::Completed, "{result:?}");
    assert!(result.final_text.unwrap().starts_with("actual answer"));
}

#[tokio::test]
async fn hosted_trust_gate_receives_no_input() {
    let result = simulate(Provider::Antigravity,r#"
printf '\033[?2004hremote workspace (Google AI Pro)\nDo you trust the contents of this project?\n> \n? for shortcuts    remote · Demo · model'
if read -r input; then touch ../leaked; fi"#).await;
    assert!(result.error.unwrap().contains("approval"));
}

#[tokio::test]
async fn hosted_limit_is_reported_for_scheduler_cooldown() {
    let result = simulate(Provider::Claude, "echo 'Usage limit reached'").await;
    assert!(result.error.unwrap().starts_with("usage_limit:"));
}

/// The switch in the app works without a restart, both ways.
#[tokio::test]
async fn a_lane_follows_its_record() {
    let temp = tempfile::tempdir().unwrap();
    let state = temp.path().canonicalize().unwrap();
    let repo = state.join("repo");
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    let (tx, _rx) = mpsc::channel(1);
    let sink: Arc<dyn TurnEventSink> = Arc::new(Sink(tx));
    let sink = Arc::downgrade(&sink);
    let lane = Hosted::new(
        Provider::Claude,
        state.clone(),
        state.join("worker"),
        sink,
        None,
    )
    .unwrap();
    assert!(lane.is_hosted() && lane.garden_policy().is_none());
    assert!(!lane.garden_subscription().await.unwrap());
    let write = |profiles: serde_json::Value| {
        let doc = json!({"account": ACCOUNT, "repositories": [{"root": repo, "allow_repository_upload": true, "reader": "probe"}],
            "garden": {"tenant_id": "t", "user_id": "u", "local_slots": 1, "cloud_slots": 1, "profiles": profiles}});
        std::fs::write(state.join("config.json"), doc.to_string()).unwrap();
    };
    write(json!([{"profile_id": "probe", "root": repo}]));
    assert!(lane.garden_policy().unwrap().allows("probe", &repo));
    write(json!([]));
    assert!(!lane.garden_policy().unwrap().allows("probe", &repo));
    std::fs::remove_file(state.join("config.json")).unwrap();
    assert!(lane.garden_policy().is_none() && lane.is_hosted());
}
