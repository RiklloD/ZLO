//! How hard a project Nova starts thinks, and where it works: on a branch of
//! its own in a repository, until it is brought into main.

use std::path::{Path, PathBuf};

use ironclaw_orchestrator::error::OrchestratorError;
use ironclaw_orchestrator::model::{RuntimeId, ThreadRecord};
use ironclaw_orchestrator::profiles::ProfileRecord;
use ironclaw_orchestrator::runtime::{
    CatalogProvider, CreateThread, CreatedThread, HistoryMessage, ProfileContextSource,
    RuntimeCapabilities, RuntimeError, SteerHow, SteerOutcome, TurnAdmission, TurnEventSink,
    TurnInput, TurnProfile, TurnRuntime,
};
use ironclaw_orchestrator::worktree::{
    HookApproval, HookApprover, HookDecision, HostCommand, HostCommandOutput, HostCommandRunner,
    WorktreeHost,
};

use super::*;

/// An agent program that keeps what each turn was started with.
struct Agent {
    name: &'static str,
    work_dirs: bool,
    turns: Mutex<Vec<TurnInput>>,
}

impl Agent {
    fn new(name: &'static str, work_dirs: bool) -> Arc<Self> {
        Arc::new(Self {
            name,
            work_dirs,
            turns: Mutex::default(),
        })
    }

    fn last(&self) -> TurnInput {
        self.turns.lock().unwrap().last().cloned().unwrap()
    }
}

#[async_trait]
impl TurnRuntime for Agent {
    fn id(&self) -> RuntimeId {
        RuntimeId::new(self.name).unwrap()
    }
    fn capabilities(&self) -> RuntimeCapabilities {
        RuntimeCapabilities::default()
    }
    fn supports_work_dir(&self) -> bool {
        self.work_dirs
    }
    async fn catalog(&self, _: &ThreadScope) -> Result<Vec<CatalogProvider>, RuntimeError> {
        let levels = |all: &[&str]| all.iter().map(|l| l.to_string()).collect::<Vec<_>>();
        Ok(vec![CatalogProvider {
            provider: self.name.into(),
            name: self.name.into(),
            authenticated: true,
            current: false,
            models: vec!["big".into(), "small".into(), "plain".into()],
            efforts: levels(&["low", "medium", "high", "xhigh", "max"]),
            model_efforts: [
                ("small".to_string(), levels(&["low", "medium", "high"])),
                ("plain".to_string(), Vec::new()),
            ]
            .into(),
            brand: None,
            launch: None,
        }])
    }
    async fn create_thread(&self, _: CreateThread) -> Result<CreatedThread, RuntimeError> {
        Ok(CreatedThread {
            thread_id: tid("unused"),
            native_session_id: Some("session".into()),
            provider: None,
            model: None,
        })
    }
    async fn start_turn(
        &self,
        _: &ThreadRecord,
        input: TurnInput,
    ) -> Result<TurnAdmission, RuntimeError> {
        let mut turns = self.turns.lock().unwrap();
        turns.push(input);
        Ok(TurnAdmission::Started {
            run_id: Some(format!("turn-{}", turns.len())),
        })
    }
    async fn steer(
        &self,
        _: &ThreadRecord,
        _: &str,
        _: SteerHow,
    ) -> Result<SteerOutcome, RuntimeError> {
        Ok(SteerOutcome::Steered)
    }
    async fn cancel(&self, _: &ThreadRecord, _: &str) -> Result<(), RuntimeError> {
        Ok(())
    }
    async fn history(
        &self,
        _: &ThreadRecord,
        _: usize,
    ) -> Result<Vec<HistoryMessage>, RuntimeError> {
        Ok(Vec::new())
    }
}

struct Shell;

#[async_trait]
impl HostCommandRunner for Shell {
    async fn run(&self, c: HostCommand) -> Result<HostCommandOutput, OrchestratorError> {
        let out = tokio::process::Command::new("sh")
            .args(["-c", &c.line])
            .current_dir(&c.workdir)
            .output()
            .await
            .unwrap();
        Ok(HostCommandOutput {
            exit_code: i64::from(out.status.code().unwrap_or(-1)),
            output: String::from_utf8_lossy(&out.stdout).into_owned(),
        })
    }
}

struct Nobody;

#[async_trait]
impl HookApprover for Nobody {
    async fn approve(&self, _: &HookApproval) -> HookDecision {
        HookDecision::Unavailable
    }
}

/// A profile's folder, as the host tells the engine.
struct Folders;

#[async_trait]
impl ProfileContextSource for Folders {
    async fn turn_profile(
        &self,
        profile: &ProfileRecord,
    ) -> Result<TurnProfile, OrchestratorError> {
        Ok(TurnProfile {
            folder: profile.settings.working_folder.clone().map(PathBuf::from),
            ..Default::default()
        })
    }
}

fn sh(dir: &Path, line: &str) -> String {
    let out = std::process::Command::new("sh")
        .args(["-c", line])
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "{line}: {out:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

const COMMIT: &str =
    "git add -A && git -c user.name=t -c user.email=t@example.com commit -q -m work";

/// `code` works in a repository, `notes` in a plain folder, both on an agent
/// that can work elsewhere; `fixed` in the repository, on one that cannot.
async fn studio() -> (House, Arc<Agent>, Arc<Agent>, PathBuf) {
    let here = house().await;
    let repo = here._dir.path().join("repo");
    let plain = here._dir.path().join("plain");
    for dir in [&repo, &plain] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(repo.join("a.txt"), "one\n").unwrap();
    sh(&repo, &format!("git init -q -b main && {COMMIT}"));
    let (moves, stays) = (Agent::new("moves", true), Agent::new("stays", false));
    here.engine.register_runtime(moves.clone());
    here.engine.register_runtime(stays.clone());
    here.engine.set_profile_context(Arc::new(Folders));
    here.engine.set_worktree_host(WorktreeHost {
        runner: Arc::new(Shell),
        root: here._dir.path().join("worktrees"),
        approver: Arc::new(Nobody),
    });
    for (id, agent, model, folder) in [
        ("code", "moves", "big", &repo),
        ("small", "moves", "small", &plain),
        ("bare", "moves", "plain", &plain),
        ("notes", "moves", "big", &plain),
        ("fixed", "stays", "big", &repo),
    ] {
        here.profile(id, id, |s| {
            s.default_provider = Some(agent.into());
            s.default_model = Some(model.into());
            s.working_folder = Some(folder.to_string_lossy().into_owned());
        })
        .await;
    }
    (here, moves, stays, repo)
}

fn start(profile: &str, more: Value) -> Value {
    let mut start = json!({"profile": profile, "goal": "Search is fast", "prompt": "Do it."});
    for (key, value) in more.as_object().unwrap() {
        start[key] = value.clone();
    }
    start
}

/// Medium unless she names a level; the closest her model has when it lacks
/// that one; and never the lightest or the heaviest.
#[tokio::test]
async fn a_project_thinks_at_medium_or_at_the_level_nova_names() {
    let (here, agent, ..) = studio().await;
    for (profile, asked, runs) in [
        ("notes", json!({}), Some("medium")),
        ("notes", json!({"effort": "high"}), Some("high")),
        ("notes", json!({"effort": "xhigh"}), Some("xhigh")),
        ("small", json!({"effort": "xhigh"}), Some("high")),
        ("bare", json!({}), None),
        ("bare", json!({"effort": "high"}), None),
    ] {
        let said = here
            .said(MISSION_START_TOOL, start(profile, asked.clone()))
            .await;
        let turn = agent.last();
        assert_eq!(turn.effort.as_deref(), runs, "{profile} {asked}: {said}");
    }
    let before = agent.turns.lock().unwrap().len();
    for level in ["low", "max", "minimal", "none", "ultra"] {
        let refusal = here
            .refused(MISSION_START_TOOL, start("notes", json!({"effort": level})))
            .await;
        assert!(
            refusal.message.contains("medium, high, xhigh"),
            "{refusal:?}"
        );
        let routine = json!({"action": "create", "profile": "notes", "title": "x",
            "prompt": "y", "at": "08:00", "effort": level});
        here.refused(MISSION_SCHEDULE_TOOL, routine).await;
    }
    assert_eq!(agent.turns.lock().unwrap().len(), before);
    // Not by the way round her tool either.
    let mut request = start(
        "notes",
        json!({"origin": "nova", "confirmed": true, "effort": "max"}),
    );
    request["profile_id"] = json!("notes");
    let refused = here
        .surface
        .invoke(
            House::caller(),
            ProductSurfaceInvokeRequest {
                operation_id: ironclaw_host_api::ids::CapabilityId::new(MISSION_START_COMMAND_ID)
                    .unwrap(),
                input: request,
                activity_id: ironclaw_host_api::ids::ActivityId::new(),
            },
        )
        .await;
    assert_eq!(refused.unwrap_err().status_code, 400);

    // The person's own pick stands, whichever it is.
    let id = tid("picked");
    here.project("picked", "notes", "Picked").await;
    here.engine.bind_thread_profile_route(&id).await.unwrap();
    let store = here.engine.store();
    store.set_thread_effort(&id, Some("max")).await.unwrap();
    here.said(
        MISSION_TELL_TOOL,
        json!({"project": "picked", "message": "Go on."}),
    )
    .await;
    assert_eq!(agent.last().effort.as_deref(), Some("max"));

    let routine = json!({"action": "create", "profile": "notes", "title": "Digest",
        "prompt": "y", "at": "08:00", "effort": "high"});
    here.said(MISSION_SCHEDULE_TOOL, routine).await;
    let map = here.map().await;
    let notes = map.profiles.iter().find(|p| p.profile_id == "notes");
    let mut all = notes.unwrap().projects.iter();
    let digest = all.find(|p| p.title == "Digest").unwrap();
    let effort = store.thread_effort(&tid(&digest.project_id)).await.unwrap();
    assert_eq!(effort.as_deref(), Some("high"));
}

/// In a repository a project gets a worktree on its own branch, and a
/// follow-up stays there; elsewhere, with an agent that cannot, when the
/// person wants it in the folder, or with the setting off, it does not.
#[tokio::test]
async fn a_project_in_a_repository_works_on_a_branch_of_its_own() {
    let (here, moves, stays, repo) = studio().await;
    let said = here
        .said(MISSION_START_TOOL, start("code", json!({})))
        .await;
    assert!(
        said.contains("its own branch, zlo/search-is-fast-"),
        "{said}"
    );
    let turn = moves.last();
    let folder = turn.work_dir.clone().unwrap();
    assert_ne!(folder, repo);
    let note = turn.holds.unwrap();
    assert!(note.contains("## Your worktree"), "{note}");
    assert!(note.contains(folder.to_str().unwrap()), "{note}");

    let map = here.map().await;
    let seat = |id: &str| map.profiles.iter().find(|p| p.profile_id == id).unwrap();
    let own = ["code", "notes", "fixed"].map(|id| seat(id).own_worktree);
    assert_eq!(own, [Some(true), None, None]);
    let id = seat("code").projects[0].project_id.clone();
    here.engine
        .turn_finished(
            &tid(&id),
            Some("turn-1".into()),
            ironclaw_orchestrator::runtime::TurnOutcome::completed(None),
            now_ms(),
        )
        .await;
    here.said(
        MISSION_TELL_TOOL,
        json!({"project": id, "message": "More."}),
    )
    .await;
    assert_eq!(moves.last().work_dir, Some(folder));

    here.said(MISSION_START_TOOL, start("notes", json!({})))
        .await;
    assert_eq!(moves.last().work_dir, None);
    assert_eq!(moves.last().holds, None);
    here.said(MISSION_START_TOOL, start("fixed", json!({})))
        .await;
    assert_eq!(stays.last().work_dir, None);
    let in_place = start("code", json!({"own_worktree": false}));
    here.said(MISSION_START_TOOL, in_place).await;
    assert_eq!(moves.last().work_dir, None);

    here.engine.set_own_worktrees(false).await.unwrap();
    here.said(MISSION_START_TOOL, start("code", json!({})))
        .await;
    assert_eq!(moves.last().work_dir, None);
    // The person can still choose one, for this start alone.
    let request = json!({"profile_id": "code", "prompt": "Do it.", "own_worktree": true});
    let started = here.invoke(MISSION_START_COMMAND_ID, request).await;
    assert!(started["worktree_branch"].is_string(), "{started}");
    assert!(moves.last().work_dir.is_some());
}

/// What is over and only on its branch is before Nova with every message,
/// put away or not, until main has it.
#[tokio::test]
async fn nova_sees_what_is_not_in_main_yet() {
    let (here, moves, _, repo) = studio().await;
    let said = here
        .said(MISSION_START_TOOL, start("code", json!({})))
        .await;
    let folder = moves.last().work_dir.unwrap();
    let branch = sh(&folder, "git branch --show-current");
    assert!(said.contains(&branch), "{said}");
    std::fs::write(folder.join("b.txt"), "two\n").unwrap();
    sh(&folder, COMMIT);
    std::fs::write(folder.join("c.txt"), "three\n").unwrap();
    const PART: &str = "OVER, BUT NOT IN MAIN YET";
    let state = here.briefing(false).await;
    assert!(!state.contains(PART), "it still works: {state}");

    let map = here.map().await;
    let code = map.profiles.iter().find(|p| p.profile_id == "code");
    let id = code.unwrap().projects[0].project_id.clone();
    here.engine
        .turn_finished(
            &tid(&id),
            Some("turn-1".into()),
            ironclaw_orchestrator::runtime::TurnOutcome::completed(None),
            now_ms(),
        )
        .await;
    here.mark(&id, InboxAction::Settle).await;
    let state = here.briefing(false).await;
    let part = state
        .split(PART)
        .nth(1)
        .unwrap_or_else(|| panic!("{state}"));
    let listed = part.lines().nth(1).unwrap();
    assert!(listed.contains("Search is fast"), "{state}");
    assert!(listed.ends_with(&format!("branch {branch}")), "{state}");
    let read = json!({"what": "project", "project": id});
    let one = here.said(MISSION_READ_TOOL, read).await;
    let line = format!("Its branch: {branch}, not in main yet; 1 file changed but not committed.");
    assert!(one.contains(&line), "{one}");

    let merge =
        format!("git -c user.name=t -c user.email=t@example.com merge -q --no-ff -m in '{branch}'");
    sh(&repo, &merge);
    let state = here.briefing(false).await;
    assert!(!state.contains(PART), "{state}");
}
