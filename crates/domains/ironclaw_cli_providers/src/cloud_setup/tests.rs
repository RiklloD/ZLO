//! The switch as the app uses it, over real folders, real Git and a stand-in
//! for `zlo hosted worker`: what it writes is what the lane then runs by.

use super::*;
use crate::hosted::Provider;
use ironclaw_host_api::ids::{TenantId, UserId};
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;
use std::process::Command;

struct Desk {
    dir: tempfile::TempDir,
    setup: CloudSetup,
}

fn who(user: &str) -> ThreadScope {
    ThreadScope {
        tenant_id: TenantId::new("t").unwrap(),
        user_id: UserId::new(user).unwrap(),
        agent_id: None,
        project_id: None,
    }
}

fn git(at: &Path, args: &[&str]) {
    let done = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(["-c", "commit.gpgsign=false", "-C"])
        .arg(at)
        .args(args)
        .output()
        .unwrap();
    assert!(done.status.success(), "{args:?}: {done:?}");
}

impl Desk {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap();
        let login = json!({"oauthAccount": {"accountUuid": "a"}, "numStartups": 7,
                           "projects": {"/other": {"hasTrustDialogAccepted": false, "x": 1}}});
        std::fs::write(home.join(".claude.json"), login.to_string()).unwrap();
        let mut setup = CloudSetup::new(&home, home.join("worker"));
        setup.claude_login = home.join(".claude.json");
        setup.codex_login = home.join("no-codex.json");
        let desk = Self { dir, setup };
        desk.sign_in('a');
        desk
    }

    fn home(&self) -> PathBuf {
        self.dir.path().canonicalize().unwrap()
    }

    fn worker(&self, body: &str) {
        let next = self.home().join("worker.next");
        std::fs::write(&next, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&next, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::rename(&next, self.home().join("worker")).unwrap();
        self.setup.checked.lock().unwrap().clear();
    }

    fn sign_in(&self, account: char) {
        let account = account.to_string().repeat(64);
        self.worker(&format!(
            r#"echo '{{"account":"{account}","remote_plans":["Google AI Pro"]}}'"#
        ));
    }

    /// A repository with one commit and an origin.
    fn repo(&self, name: &str) -> PathBuf {
        let root = self.home().join(name);
        std::fs::create_dir_all(&root).unwrap();
        git(&root, &["init", "--quiet", "--initial-branch=main"]);
        std::fs::write(root.join("README.md"), "hi").unwrap();
        git(&root, &["add", "."]);
        git(&root, &["commit", "--quiet", "-m", "one"]);
        let origin = "https://example.com/o/r.git";
        git(&root, &["remote", "add", "origin", origin]);
        root
    }

    fn ask(&self, profile: &str, provider: &str, folder: &Path) -> CloudAsk {
        CloudAsk {
            scope: who("u"),
            profile_id: ProfileId::new(profile).unwrap(),
            provider: provider.into(),
            folder: folder.into(),
        }
    }

    async fn look(&self, ask: &CloudAsk) -> (bool, Option<String>) {
        let look = self.setup.look(ask).await.unwrap();
        (look.allowed, look.blocked)
    }

    fn login(&self) -> Value {
        serde_json::from_slice(&std::fs::read(self.home().join(".claude.json")).unwrap()).unwrap()
    }

    /// What the lane that runs the work goes by.
    fn lane(&self, provider: Provider) -> Option<GardenPolicy> {
        let state = self.setup.state(Lane::Managed(provider));
        hosted::config::Settings::read(provider, &state)
            .unwrap()
            .map(|s| GardenPolicy::clone(&s.garden))
    }
}

#[tokio::test]
async fn one_switch_does_everything_claude_needs_and_takes_it_back() {
    let desk = Desk::new();
    let root = desk.repo("My app");
    let ask = desk.ask("builder", "claude-cli", &root);
    assert_eq!(desk.look(&ask).await, (false, None), "it can be allowed");
    assert!(
        desk.lane(Provider::Claude).is_none(),
        "looking allows nothing"
    );
    assert_eq!(desk.login()["projects"].as_object().unwrap().len(), 1);

    desk.setup.allow(&ask, None).await.unwrap();
    assert_eq!(desk.look(&ask).await, (true, None));
    let lane = desk.lane(Provider::Claude).unwrap();
    assert!(lane.owns(&who("u")) && !lane.owns(&who("other")));
    assert!(lane.allows("builder", &root) && !lane.allows("thesis", &root));

    // Claude Code asks nothing again, and nothing else of its file changed.
    let reader = desk
        .setup
        .state(Lane::Managed(Provider::Claude))
        .join("readers")
        .join(reader_name(&root));
    let login = desk.login();
    for folder in [&root, &reader] {
        assert_eq!(
            login["projects"][folder.to_str().unwrap()]["hasTrustDialogAccepted"],
            true
        );
    }
    assert_eq!(login["numStartups"], 7);
    assert_eq!(login["oauthAccount"]["accountUuid"], "a");
    assert_eq!(
        login["projects"]["/other"],
        json!({"hasTrustDialogAccepted": false, "x": 1})
    );
    assert!(!desk.home().join(".claude.json.lock").exists());

    // The clone results are read in is a repository of its own, clean, with
    // the origin the cloud pushes to.
    hosted::reader::ensure(&root, &reader).await.unwrap();
    let said = |args: &[&str]| {
        let out = Command::new("git")
            .arg("-C")
            .arg(&reader)
            .args(args)
            .output();
        String::from_utf8(out.unwrap().stdout).unwrap()
    };
    assert_eq!(said(&["status", "--porcelain"]), "");
    let origin = said(&["remote", "get-url", "origin"]);
    assert_eq!(origin.trim(), "https://example.com/o/r.git");

    let mode = |p: PathBuf| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    let state = desk.setup.state(Lane::Managed(Provider::Claude));
    assert_eq!(mode(state.clone()), 0o700);
    assert_eq!(mode(state.join("config.json")), 0o600);

    // A second profile, then the first one's permission taken back.
    let second = desk.repo("second");
    let other = desk.ask("thesis", "claude-cli", &second);
    desk.setup.allow(&other, None).await.unwrap();
    desk.setup.forbid(&who("u"), &ask.profile_id).await.unwrap();
    assert_eq!(desk.look(&ask).await, (false, None));
    assert_eq!(desk.look(&other).await, (true, None));
    let raw = std::fs::read_to_string(state.join("config.json")).unwrap();
    assert!(!raw.contains("My app"), "the upload is no longer agreed to");
}

/// What was allowed for one account, folder or person is not for another.
#[tokio::test]
async fn a_permission_never_moves_to_another_account_folder_or_person() {
    let desk = Desk::new();
    let (one, two) = (desk.repo("one"), desk.repo("two"));
    let first = desk.ask("first", "claude-cli", &one);
    let second = desk.ask("second", "claude-cli", &two);
    desk.setup.allow(&first, None).await.unwrap();
    desk.setup.allow(&second, None).await.unwrap();
    // The profile moved: it is asked about again.
    let moved = desk.ask("first", "claude-cli", &two);
    assert_eq!(desk.look(&moved).await, (false, None));

    desk.sign_in('b');
    let (allowed, blocked) = desk.look(&first).await;
    assert!(allowed && blocked.unwrap().contains("another account"));
    desk.setup.allow(&first, None).await.unwrap();
    assert_eq!(desk.look(&first).await, (true, None));
    assert_eq!(desk.look(&second).await, (false, None), "asked again");

    let mut stranger = desk.ask("first", "claude-cli", &one);
    stranger.scope = who("other");
    let refused = desk.setup.allow(&stranger, None).await.unwrap_err();
    assert!(refused.to_string().contains("Another user"));
    desk.setup
        .forbid(&who("other"), &first.profile_id)
        .await
        .unwrap();
    assert_eq!(desk.look(&first).await, (true, None));
}

#[tokio::test]
async fn what_stands_in_the_way_is_said_and_nothing_is_written() {
    let desk = Desk::new();
    let root = desk.repo("app");
    let inside = root.join("src");
    let plain = desk.home().join("notes");
    std::fs::create_dir_all(&inside).unwrap();
    std::fs::create_dir_all(&plain).unwrap();
    git(&root, &["worktree", "add", "--quiet", "../linked"]);
    let why = |folder: PathBuf| {
        let ask = desk.ask("p", "claude-cli", &folder);
        let desk = &desk;
        async move {
            let refused = desk.setup.allow(&ask, None).await.unwrap_err().to_string();
            let (allowed, blocked) = desk.look(&ask).await;
            assert!(!allowed && refused.contains(&blocked.clone().unwrap()));
            blocked.unwrap()
        }
    };
    assert!(why(plain).await.contains("not a Git repository"));
    assert!(why(inside).await.contains("part of the repository"));
    assert!(why(desk.home().join("linked")).await.contains("worktree"));
    assert!(why(desk.home().join("gone")).await.contains("not on this"));

    // The worker's own words, not a guess at them.
    desk.worker("echo 'Error: Claude Code is not signed in with a plan.' >&2; exit 1");
    assert_eq!(
        why(root.clone()).await,
        "Claude Code is not signed in with a plan."
    );
    assert!(desk.lane(Provider::Claude).is_none());
    assert_eq!(desk.login()["projects"].as_object().unwrap().len(), 1);

    // A record someone else can write is neither used nor written over.
    desk.sign_in('a');
    let ask = desk.ask("p", "claude-cli", &root);
    desk.setup.allow(&ask, None).await.unwrap();
    let file = desk.setup.file(Lane::Managed(Provider::Claude));
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o666)).unwrap();
    assert!(!desk.look(&ask).await.0);
    assert!(desk.setup.allow(&ask, None).await.is_err());
    assert!(desk.setup.forbid(&who("u"), &ask.profile_id).await.is_err());
}

/// Google's cloud works on a project only the person can name.
#[tokio::test]
async fn antigravity_is_allowed_with_the_project_it_works_on() {
    let desk = Desk::new();
    let root = desk.repo("Demo");
    let ask = desk.ask("p", "antigravity", &root);
    let guess = desk.setup.look(&ask).await.unwrap().destination.unwrap();
    assert_eq!(guess.value, "Demo");
    for bad in [None, Some("--sandbox"), Some("a\nb")] {
        assert!(desk.setup.allow(&ask, bad).await.is_err(), "{bad:?}");
    }
    desk.setup.allow(&ask, Some("Demo 2")).await.unwrap();
    let look = desk.setup.look(&ask).await.unwrap();
    assert!(look.allowed);
    assert_eq!(look.destination.unwrap().value, "Demo 2");
    let lane = desk.lane(Provider::Antigravity).unwrap();
    assert!(lane.allows("p", &root));
    assert!(desk.lane(Provider::Claude).is_none(), "only this cloud");
    // A repository that is gone takes itself off the lane.
    std::fs::rename(&root, desk.home().join("away")).unwrap();
    let lane = desk.lane(Provider::Antigravity).unwrap();
    assert!(!lane.allows("p", &root));
}
