//! Fixture states for the side pane's headless scenes (`scenes.rs`). The
//! docks sit beside area A's real chat column, filled with the scene's rows.

use std::path::PathBuf;
use std::process::Command;

use zlo_client::transcript::{GateState, Row, ToolStatus};

use super::{
    Dock, SideChat, SideState, Tab, changes, console, git, history, outputs, project, routines,
};
use crate::state::{Conn, Page, State};

/// The scene's conversation rows and orchestrator tasks, set before
/// [`base`] puts them into the open chat.
#[derive(Default)]
pub struct FixtureData {
    pub rows: Vec<Row>,
    pub tasks: Vec<zlo_client::orchestration::TaskView>,
}

thread_local! {
    static DATA: std::cell::RefCell<Option<FixtureData>> = const { std::cell::RefCell::new(None) };
}

fn set_data(data: FixtureData) {
    DATA.with(|d| *d.borrow_mut() = Some(data));
}

/// The window with a thread open; `edit` fills its side state. Preferences
/// change in memory only (a scene must not save the prefs file).
fn base(s: &mut State, side: Option<Tab>, work: Option<Tab>, edit: impl FnOnce(&mut SideState)) {
    s.fixture = true;
    s.conn = Conn::Ready;
    s.page = Page::Chat;
    s.workspace
        .titles
        .remember("t1", "Port the frontend to Rune");
    s.workspace
        .titles
        .remember("t2", "Fix the flaky integration test");
    let mut chat = crate::chat::ChatState::new("t1".into());
    let data = DATA.with(|d| d.borrow_mut().take()).unwrap_or_default();
    // A running tool means a live turn, as the stream would report it.
    let live = data.rows.iter().any(|r| {
        matches!(
            r,
            Row::Tool {
                status: ToolStatus::Running,
                ..
            }
        )
    });
    crate::chat::fixtures::fill(&mut chat, data.rows, live);
    chat.orchestration.tasks = data.tasks;
    edit(&mut chat.side);
    s.chat = Some(chat);
    s.prefs.side_open = side.is_some();
    s.prefs.side_tab = side.map(|t| t.id().to_string()).unwrap_or_default();
    s.prefs.side_width = 0.;
    s.prefs.work_open = work.is_some();
    s.prefs.work_tab = work.map(|t| t.id().to_string()).unwrap_or_default();
    s.prefs.work_width = 0.;
    s.prefs.last_project = Some(PathBuf::from("/Users/you/code/zlo"));
    // Scenes must not show the real Mac's folders from saved prefs.
    s.prefs.project_folders.clear();
}

/// A small repository with a merge, a modified and a new file, made once in
/// the temp folder so scenes read real `git` output. Made once per process,
/// so tests running in parallel never remake it under each other.
fn repo() -> Option<PathBuf> {
    static REPO: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    REPO.get_or_init(make_repo).clone()
}

fn make_repo() -> Option<PathBuf> {
    let tmp = std::env::temp_dir();
    let dir = std::fs::canonicalize(&tmp)
        .unwrap_or(tmp)
        .join("zlo-rune-side-fixture");
    // Reuse the last run's repository only while git can still read it: a
    // half-written `.git` (an interrupted run) is made again, not kept.
    if git::root(&dir).is_ok_and(|root| root == dir) {
        return Some(dir);
    }
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src")).ok()?;
    let git = |args: &[&str]| {
        Command::new("git")
            .current_dir(&dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "Ada")
            .env("GIT_AUTHOR_EMAIL", "ada@example.com")
            .env("GIT_COMMITTER_NAME", "Ada")
            .env("GIT_COMMITTER_EMAIL", "ada@example.com")
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(drop)
    };
    let write = |p: &str, text: &str| std::fs::write(dir.join(p), text).ok();
    git(&["init", "-q", "-b", "main"])?;
    write("README.md", "# Fixture\n\nA small project.\n")?;
    write("src/main.rs", "fn main() {\n    println!(\"hello\");\n}\n")?;
    write(".gitignore", "target/\n")?;
    git(&["add", "-A"])?;
    git(&["commit", "-q", "-m", "Start the project"])?;
    git(&["checkout", "-q", "-b", "feature"])?;
    write(
        "src/lib.rs",
        "pub fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n",
    )?;
    git(&["add", "-A"])?;
    git(&["commit", "-q", "-m", "Add the library"])?;
    git(&["checkout", "-q", "main"])?;
    write("README.md", "# Fixture\n\nA small project, with docs.\n")?;
    git(&["commit", "-q", "-am", "Document the project"])?;
    git(&[
        "merge",
        "-q",
        "--no-ff",
        "feature",
        "-m",
        "Merge the library",
    ])?;
    write(
        "src/main.rs",
        "fn main() {\n    let sum = fixture::add(2, 3);\n    println!(\"hello, {sum}\");\n}\n",
    )?;
    write("notes.md", "Ideas for the next turn.\n")?;
    std::fs::create_dir_all(dir.join("target")).ok()?;
    write("target/build.log", "ignored\n")?;
    Some(dir)
}

fn with_repo(x: &mut SideState) {
    if let Some(dir) = repo() {
        x.repo = git::root(&dir).ok();
        x.folder = Some(dir);
    }
}

const PATCH: &str = "diff --git a/src/main.rs b/src/main.rs
index 3b18e51..a1b2c3d 100644
--- a/src/main.rs
+++ b/src/main.rs
@@ -1,3 +1,4 @@
 fn main() {
-    println!(\"hello\");
+    let sum = fixture::add(2, 3);
+    println!(\"hello, {sum}\");
 }
diff --git a/notes.md b/notes.md
new file mode 100644
index 0000000..5e1c309
--- /dev/null
+++ b/notes.md
@@ -0,0 +1 @@
+Ideas for the next turn.
";

pub fn changes(s: &mut State) {
    base(s, None, Some(Tab::Changes), |x| {
        with_repo(x);
        let changes = vec![
            git::Change {
                path: "src/main.rs".into(),
                from: None,
                index: ' ',
                worktree: 'M',
            },
            git::Change {
                path: "notes.md".into(),
                from: None,
                index: '?',
                worktree: '?',
            },
        ];
        changes::fixture(x, "main", changes, PATCH, Some(PATCH));
        changes::fixture_comment(
            x,
            2,
            "Name this `total`; `sum` shadows the iterator method.",
        );
    });
}

/// A clean working tree: nothing to commit, two commits to push.
pub fn changes_clean(s: &mut State) {
    base(s, None, Some(Tab::Changes), |x| {
        with_repo(x);
        changes::fixture(x, "feat/spawn-fleet", Vec::new(), "", None);
    });
}

/// The work panel expanded over the conversation, the right pane open
/// beside it.
pub fn work_expanded(s: &mut State) {
    base(s, Some(Tab::Agents), Some(Tab::Changes), |x| {
        with_repo(x);
        changes::fixture(x, "feat/spawn-fleet", Vec::new(), "", None);
        x.wide[Dock::Work.ix()] = true;
    });
}

/// The right pane expanded over the conversation, the work panel shut.
pub fn side_expanded(s: &mut State) {
    base(s, Some(Tab::Agents), None, |x| {
        x.wide[Dock::Side.ix()] = true;
    });
}

/// The console before any command: the quick-command card.
pub fn console_empty(s: &mut State) {
    base(s, None, Some(Tab::Console), |x| {
        x.folder = Some(PathBuf::from("/Users/you/Dev/verpin"));
    });
}

pub fn files(s: &mut State) {
    base(s, None, Some(Tab::Files), |x| {
        with_repo(x);
        project::fixture_load(x, &["src"]);
    });
}

pub fn history(s: &mut State) {
    base(s, None, Some(Tab::History), |x| {
        with_repo(x);
        history::fixture_load(x);
    });
}

/// A thread in its own git worktree, docks closed: the composer's place
/// line names the worktree folder and its branch.
pub fn worktree_place(s: &mut State) {
    base(s, None, None, |x| {
        let path = "/Users/you/.zlo/worktrees/3f9a/port-the-frontend-60f1b999";
        x.worktree = Some(zlo_client::orchestration::WorktreeView {
            path: path.into(),
            branch: "zlo/port-the-frontend-60f1b999".into(),
            state: "active".into(),
            exists: true,
            ..Default::default()
        });
        x.folder = Some(PathBuf::from(path));
        x.head = Some("zlo/port-the-frontend-60f1b999".into());
    });
    s.prefs.work_open = false;
}

/// A thread working in its project folder itself, on `main`.
pub fn local_place(s: &mut State) {
    base(s, None, None, |x| {
        x.folder = Some(PathBuf::from("/Users/you/code/zlo"));
        x.head = Some("main".into());
    });
    s.prefs.work_open = false;
}

pub fn no_folder(s: &mut State) {
    base(s, None, Some(Tab::Console), |_| {});
}

/// The backend on another computer: Console says where it runs, Computer
/// shows the computer in use.
pub fn remote(s: &mut State) {
    base(s, Some(Tab::Computer), Some(Tab::Console), |x| {
        project::fixture_remote(
            x,
            &[("src", true), ("README.md", false), ("Cargo.toml", false)],
        );
    });
    s.onboarding.computer = crate::onboarding::gateway::Computer::remote("env-studio", "Studio");
}

pub fn console(s: &mut State) {
    base(s, None, Some(Tab::Console), |x| {
        x.folder = Some(PathBuf::from("/Users/you/code/zlo"));
        x.console.lines = vec![
            (console::Kind::Command, "git log --oneline -3".into()),
            (console::Kind::Out, "7ac5538 ZLO on Rune: foundation".into()),
            (
                console::Kind::Out,
                "89a6065 fix(claude): identify headless runs".into(),
            ),
            (
                console::Kind::Out,
                "18c3b01 Voice: push-to-talk on by default".into(),
            ),
            (console::Kind::Info, "Done in 0.1 s".into()),
            (console::Kind::Command, "cargo test -q".into()),
            (
                console::Kind::Err,
                "error[E0425]: cannot find value `sum` in this scope".into(),
            ),
            (console::Kind::Info, "Exited with 101 after 4.2 s".into()),
        ];
    });
}

fn gate(key: &str, headline: &str, state: GateState) -> Row {
    Row::Gate {
        key: key.into(),
        run_id: "run-1".into(),
        gate_ref: key.into(),
        kind: zlo_client::contract::ProductGateKind::Approval,
        headline: headline.into(),
        body: Some("rm -rf target/ && cargo build --release".into()),
        allow_always: true,
        state,
        reason: None,
        auth: None,
    }
}

fn tool(key: &str, title: &str, status: ToolStatus, detail: Option<&str>) -> Row {
    Row::Tool {
        key: key.into(),
        title: title.into(),
        detail: detail.map(str::to_string),
        status,
        reason: None,
    }
}

fn user(key: &str, text: &str) -> Row {
    Row::User {
        key: key.into(),
        text: text.into(),
        pending: false,
        attachments: Vec::new(),
        steer: None,
        scheduled: None,
    }
}

pub fn activity(s: &mut State) {
    set_data(FixtureData {
        rows: vec![
            user("u1", "Find why the integration test is flaky"),
            tool(
                "t1",
                "Read tests/integration/turns.rs",
                ToolStatus::Completed,
                None,
            ),
            tool(
                "t2",
                "Run cargo test -p ironclaw_turns",
                ToolStatus::Failed,
                Some("exit 101"),
            ),
            Row::RunNotice {
                key: "n1".into(),
                run_id: "run-0".into(),
                text: "Retried after a provider timeout".into(),
                failed: false,
                retryable: false,
            },
            user("u2", "Clean the build and rerun it"),
            tool(
                "t3",
                "Search for `wait_for_status`",
                ToolStatus::Completed,
                None,
            ),
            gate("g1", "Run a shell command", GateState::Open),
            tool("t4", "Write src/fix.rs", ToolStatus::Running, None),
        ],
        tasks: Vec::new(),
    });
    base(s, Some(Tab::Activity), None, |x| {
        x.activity_open("t2");
    });
}

pub fn agents(s: &mut State) {
    let task = |json: serde_json::Value| serde_json::from_value(json).ok();
    let now = chrono::Utc::now().timestamp_millis();
    set_data(FixtureData {
        rows: vec![user("u1", "Split the port into areas")],
        tasks: [
            task(serde_json::json!({
                "taskId": "a1", "title": "Port the side pane", "status": "running",
                "provider": "anthropic", "model": "claude-opus-5-5", "childThreadId": "c1",
                "createdAt": now - 420_000, "startedAt": now - 400_000,
                "progress": {"lastTool": "Edit", "latestOutput": "Reworking the dock header so the tabs keep their place while it slides."}
            })),
            task(serde_json::json!({
                "taskId": "a4", "title": "Port the composer", "status": "running",
                "provider": "openai", "model": "gpt-6.1", "childThreadId": "c4",
                "createdAt": now - 200_000, "startedAt": now - 190_000,
                "progress": {"latestOutput": "Reading the attachment strip before touching the send button."}
            })),
            task(serde_json::json!({
                "taskId": "a2", "title": "Port the settings pages", "status": "completed",
                "provider": "anthropic", "model": "claude-sonnet-5-5", "childThreadId": "c2",
                "createdAt": now - 900_000, "startedAt": now - 880_000,
                "finishedAt": now - 300_000,
                "summary": "All twelve pages ported and their scenes render. Appearance keeps its live preview; Keys and Memory moved under one group. Two follow-ups are left: the search field loses focus after a page change, and the Threads page still needs its empty state."
            })),
            task(serde_json::json!({
                "taskId": "a3", "title": "Port voice", "status": "failed",
                "provider": "google", "model": "gemini-4-neon",
                "createdAt": now - 1_200_000, "error": "Usage limit reached before the first turn."
            })),
        ]
        .into_iter()
        .flatten()
        .collect(),
    });
    base(s, Some(Tab::Agents), None, |_| {});
    // The side pane's own helper, under it on a rail.
    super::agents::fixture_tasks(
        s,
        "c1",
        task(serde_json::json!({
            "taskId": "a5", "title": "Check the tab switcher at narrow widths", "status": "completed",
            "provider": "anthropic", "model": "claude-haiku-5-5", "parentThreadId": "c1",
            "childThreadId": "c5", "createdAt": now - 300_000, "startedAt": now - 290_000,
            "finishedAt": now - 200_000, "summary": "Pills keep their labels down to 260 pt."
        }))
        .into_iter()
        .collect(),
    );
    crate::design::brands::preload(s, &["anthropic", "openai", "google"], 12.);
    super::agents::fixture_beats(
        s,
        "a1",
        &[
            (
                380,
                "Read",
                "Reading side.rs to see how the docks are laid out.",
            ),
            (310, "Grep", "Looking for every caller of the tab switcher."),
            (240, "Edit", "Moved the tab actions into the title row."),
            (150, "Bash", "cargo check: two errors in dock/header.rs."),
            (
                40,
                "Edit",
                "Reworking the dock header so the tabs keep their place while it slides.",
            ),
        ],
    );
    super::agents::fixture_beats(
        s,
        "a4",
        &[
            (170, "Read", "Reading composer.rs."),
            (
                130,
                "Read",
                "Reading the attachment strip before touching the send button.",
            ),
        ],
    );
}

/// A lane's drawer open: its result or steps, and the line to write to it.
pub fn agents_drawer(s: &mut State) {
    agents(s);
    super::agents::fixture_open(s, Some("c1"), false);
}

/// The right pane expanded on Agents: lanes with the inspector beside them.
pub fn agents_wide(s: &mut State) {
    agents(s);
    if let Some(c) = s.chat.as_mut() {
        c.side.wide[Dock::Side.ix()] = true;
    }
}

/// The finished agents' results as one readout.
pub fn agents_results(s: &mut State) {
    agents(s);
    super::agents::fixture_open(s, None, true);
}

/// A conversation that delegated nothing.
pub fn agents_empty(s: &mut State) {
    base(s, Some(Tab::Agents), None, |_| {});
}

pub fn routines(s: &mut State) {
    let now = chrono::Utc::now();
    let schedule: Option<zlo_client::schedules::ScheduleInfo> =
        serde_json::from_value(serde_json::json!({
            "id": "s1", "title": "Morning inbox digest", "prompt": "Summarize my inbox",
            "schedule": {"type": "cron", "cron": "0 8 * * *"}, "describe": "Every day at 08:00",
            "enabled": true, "threadId": "t1",
            "nextRunAt": (now + chrono::Duration::minutes(95)).timestamp_millis(),
            "lastRunAt": (now - chrono::Duration::hours(22)).timestamp_millis()
        }))
        .map_err(|e| tracing::warn!(error = %e, "fixture schedule"))
        .ok();
    let automation: Option<zlo_client::product_wire::RebornAutomationInfo> =
        serde_json::from_value(serde_json::json!({
            "automation_id": "r1", "name": "Weekly dependency audit",
            "source": {"type": "schedule", "cron": "0 9 * * 1", "timezone": "Europe/Berlin"},
            "state": "paused",
            "recent_runs": [{"status": "error", "submitted_at": (now - chrono::Duration::days(3)).to_rfc3339(), "thread_id": "t2"}]
        }))
        .map_err(|e| tracing::warn!(error = %e, "fixture automation"))
        .ok();
    base(s, Some(Tab::Routines), None, |x| {
        routines::fixture(
            x,
            schedule.into_iter().collect(),
            automation.into_iter().collect(),
        );
    });
}

/// Both docks open: Work on Changes (with quick-connect folders) and Side on
/// Browser (with thread links and local dev server launchpad).
pub fn browser(s: &mut State) {
    set_data(FixtureData {
        rows: vec![
            user("u1", "Check the preview docs and Notion archive"),
            Row::Assistant {
                key: "a1".into(),
                text: "Open the archive at https://app.notion.com/p/events-trips-archive or test locally on http://localhost:3000/dashboard."
                    .into(),
                streaming: false,
            },
        ],
        tasks: Vec::new(),
    });
    base(s, Some(Tab::Browser), Some(Tab::Changes), |_| {});
    s.prefs
        .project_folders
        .insert("t2".into(), PathBuf::from("/Users/you/Dev/verpin"));
}

/// Side on Agents, Everywhere: This Mac in use with threads running (a
/// main thread with two subagents under it, one subagent whose main
/// thread is idle), three saved computers (online, asleep, refused) and
/// one linked environment.
pub fn machines(s: &mut State) {
    use zlo_client::inbox::{InboxState, InboxStatus};
    base(s, Some(Tab::Agents), None, |_| {});
    s.workspace.agents.scope = Some(super::agents::Scope::Everywhere);
    crate::pages::computers::fixtures::base(s);
    let now = chrono::Utc::now().timestamp_millis();
    let mut a = crate::workspace::fixtures::row(
        "m1",
        "Port the frontend to Rune",
        "default",
        InboxState::Working,
        1,
    );
    a.status = Some(InboxStatus::Background);
    a.working_since = Some(now - 7 * 60_000);
    let engine = |runtime: &str, provider: &str| zlo_client::inbox::InboxEngine {
        runtime_id: runtime.into(),
        provider: Some(provider.into()),
        model: None,
    };
    let kid = |id: &str, title: &str, parent: &str, mins: i64, runtime: &str, provider: &str| {
        let mut k = crate::workspace::fixtures::row(id, title, "default", InboxState::Working, 1);
        k.status = Some(InboxStatus::Working);
        k.working_since = Some(now - mins * 60_000);
        k.parent_thread_id = Some(parent.into());
        k.engines = vec![engine(runtime, provider)];
        k
    };
    let k1 = kid("k1", "Port the sidebar list", "m1", 5, "codex", "openai");
    let k2 = kid(
        "k2",
        "Port the composer",
        "m1",
        4,
        "claude-cli",
        "anthropic",
    );
    let k3 = kid(
        "k3",
        "Collect thesis material",
        "m3",
        2,
        "antigravity",
        "gemini",
    );
    let mut b = crate::workspace::fixtures::row(
        "m2",
        "Verpin peer-link smoke test",
        "verpin",
        InboxState::Working,
        3,
    );
    b.status = Some(InboxStatus::NeedsInput);
    b.working_since = Some(now - 42 * 60_000);
    let c = crate::workspace::fixtures::row(
        "m3",
        "Friendly conversation opener",
        "default",
        InboxState::Inbox,
        90,
    );
    b.engines = vec![engine("codex", "openai")];
    // Older threads, so the day strip has a shape.
    let mut rows = vec![a, b, c, k1, k2, k3];
    for (ix, mins) in [38, 95, 130, 150, 300, 310, 325, 700, 1180, 1200]
        .into_iter()
        .enumerate()
    {
        rows.push(crate::workspace::fixtures::row(
            &format!("old-{ix}"),
            [
                "Tidy the release notes",
                "Why is the nightly red?",
                "Draft the Linux install guide",
            ][ix % 3],
            "default",
            InboxState::Inbox,
            mins,
        ));
    }
    s.workspace.inbox.list.rows = rows;
    s.remote.descriptor = Some(zlo_client::environment_access::EnvironmentDescriptor {
        environment_id: "11111111-2222-4333-8444-555555555555".into(),
        label: "This Mac".into(),
        server_version: "0.41.0".into(),
        protocol_version: 1,
        pairing: Vec::new(),
        tailnet_url: Some("https://macbook.tailabc123.ts.net".into()),
        build_commit: Some("8943602ecaa0".into()),
        self_update: false,
        addresses: Vec::new(),
        peer_links: true,
        device: Default::default(),
    });
    machine_peers(s, now);
    s.remote.linked.links = Some(Ok(vec![zlo_client::peer::PeerLinkSummary {
        environment_id: "verpin-cloud".into(),
        label: "Verpin cloud".into(),
        urls: vec!["https://verpin-cloud.tailabc123.ts.net".into()],
        access: zlo_client::environment_access::PeerLinkAccess::Full,
        linked_at: chrono::Utc::now(),
        expires_at: chrono::Utc::now() + chrono::Duration::days(30),
        preference: zlo_client::peer::BalancePreference::Normal,
        revoked: false,
        device: Default::default(),
    }]));
}

/// Studio answers as a peer with work of its own; Mac mini is asleep.
fn machine_peers(s: &mut State, now: i64) {
    use crate::onboarding::gateway::Computer;
    use crate::pages::computers::fixtures::{MINI, STUDIO};
    use crate::remote::peers::{Peer, PeerConn};
    use zlo_client::inbox::{InboxListResponse, InboxState, InboxStatus};
    let mut work = crate::workspace::fixtures::row(
        "s-work",
        "Index the monorepo symbols",
        "infra",
        InboxState::Working,
        1,
    );
    work.status = Some(InboxStatus::Working);
    work.working_since = Some(now - 92_000);
    let mut rows = vec![work];
    for (ix, mins) in [20, 64, 70, 400, 410, 415, 430].into_iter().enumerate() {
        rows.push(crate::workspace::fixtures::row(
            &format!("s-old-{ix}"),
            [
                "Run the nightly fuzz targets",
                "Benchmark the CUDA runner",
                "Upgrade the staging Postgres image",
            ][ix % 3],
            "infra",
            InboxState::Inbox,
            mins,
        ));
    }
    let mut studio = Peer::fixture(Computer::remote(STUDIO, "Studio"), PeerConn::Ready);
    studio.inbox = Some(InboxListResponse {
        rows,
        profiles: Vec::new(),
        ..Default::default()
    });
    studio.unread_count = 2;
    s.remote.peers.insert_fixture(studio);
    s.remote.peers.insert_fixture(Peer::fixture(
        Computer::remote(MINI, "Mac mini"),
        PeerConn::Asleep,
    ));
}

/// Machines as most people meet it: one Mac, nothing running, a few
/// threads from earlier and one linked environment.
pub fn machines_solo(s: &mut State) {
    machines(s);
    s.remote.registry.environments.clear();
    s.remote.problems.clear();
    s.remote.page.discovery = None;
    s.remote.peers = Default::default();
    s.workspace
        .inbox
        .list
        .rows
        .retain(|r| r.thread_id.starts_with("old-"));
    if let Some(Ok(links)) = &mut s.remote.linked.links {
        links[0].access = zlo_client::environment_access::PeerLinkAccess::Operate;
    }
}

/// Machines in an expanded pane: the map beside Studio, picked by hand.
pub fn machines_wide(s: &mut State) {
    machines(s);
    s.workspace.machines.picked = Some(crate::pages::computers::fixtures::STUDIO.into());
    if let Some(c) = s.chat.as_mut() {
        c.side.wide[Dock::Side.ix()] = true;
    }
}

/// Machines with a computer that needs fixing opened in place.
pub fn machines_blocked(s: &mut State) {
    machines(s);
    s.workspace.machines.picked = Some(crate::pages::computers::fixtures::OLD.into());
}

/// A reading for the Computer tab's scenes: `cpu` 0..=1 now, after a
/// strip that climbs to it.
fn reading(
    s: &mut State,
    key: &str,
    cores: u32,
    cpu: f32,
    memory_gib: (f64, f64),
    disk_gb: (f64, f64),
) {
    const GIB: f64 = 1024. * 1024. * 1024.;
    // A CPU warms with its load: 40 °C idle, 90 °C flat out.
    let heat = |cpu: f32| 40. + 50. * cpu;
    let strip: Vec<f32> = (0..super::computer::STRIP)
        .map(|ix| {
            let t = ix as f32 / (super::computer::STRIP - 1) as f32;
            let wave = ((ix * 7 % 11) as f32 / 11. - 0.5) * 0.18;
            (cpu * (0.35 + 0.65 * t * t) + wave * (0.4 + t)).clamp(0.02, 1.)
        })
        .chain([cpu])
        .skip(1)
        .collect();
    super::computer::fixture(
        s,
        key,
        zlo_client::peer::EnvironmentResources {
            cpu_count: cores,
            load_1m: f64::from(cpu) * f64::from(cores),
            memory_total_bytes: (memory_gib.1 * GIB) as u64,
            memory_available_bytes: ((memory_gib.1 - memory_gib.0) * GIB) as u64,
            active_turns: 0,
            cpu_usage: Some(f64::from(cpu)),
            disk_total_bytes: (disk_gb.1 * 1e9) as u64,
            disk_available_bytes: ((disk_gb.1 - disk_gb.0) * 1e9) as u64,
            cpu_temperature_c: Some(f64::from(heat(cpu))),
        },
        &strip,
        &strip.iter().map(|c| heat(*c)).collect::<Vec<_>>(),
    );
}

/// Side on Computer: This Mac working hard, Studio calm, the others not
/// connected.
pub fn computer(s: &mut State) {
    machines(s);
    s.prefs.side_tab = Tab::Computer.id().into();
    reading(
        s,
        zlo_client::environments::THIS_MAC,
        12,
        0.84,
        (14.7, 30.9),
        (103., 929.),
    );
    reading(
        s,
        crate::pages::computers::fixtures::STUDIO,
        24,
        0.22,
        (41.2, 128.),
        (1210., 2000.),
    );
}

/// Computer as most people meet it: one Mac, at rest.
pub fn computer_solo(s: &mut State) {
    machines_solo(s);
    s.prefs.side_tab = Tab::Computer.id().into();
    reading(
        s,
        zlo_client::environments::THIS_MAC,
        10,
        0.12,
        (9.8, 16.),
        (212., 494.),
    );
}

/// One Mac out of everything: CPU pinned, memory short, disk nearly full.
pub fn computer_pressed(s: &mut State) {
    machines_solo(s);
    s.prefs.side_tab = Tab::Computer.id().into();
    reading(
        s,
        zlo_client::environments::THIS_MAC,
        8,
        0.97,
        (14.4, 16.),
        (243., 251.),
    );
}

/// Computer in an expanded pane: the computers side by side.
pub fn computer_wide(s: &mut State) {
    computer(s);
    if let Some(c) = s.chat.as_mut() {
        c.side.wide[Dock::Side.ix()] = true;
    }
}

/// The conversation's files as the gateway lists them: two written by the
/// latest turn, older ones under their day headings, one folder open.
fn output_files(x: &mut SideState) {
    use zlo_client::workspace_views::{ProjectFsEntry, ProjectFsEntryKind};
    let now = chrono::Utc::now().timestamp_millis();
    const MIN: i64 = 60_000;
    const DAY: i64 = 86_400_000;
    let entry = |dir: &str, name: &str, size: u64, ago: i64| ProjectFsEntry {
        name: name.into(),
        path: format!("/workspace/{dir}{name}"),
        kind: if size == 0 {
            ProjectFsEntryKind::Directory
        } else {
            ProjectFsEntryKind::File
        },
        size_bytes: (size > 0).then_some(size),
        modified_at: Some(now - ago),
    };
    outputs::fixture(
        x,
        vec![
            entry("", "launch_report.md", 18_400, 2 * MIN),
            entry("", "signups_by_week.png", 412_000, 3 * MIN),
            entry("", "reports", 0, 40 * MIN),
            entry("", "cohort_export.csv", 2_300_000, 5 * 60 * MIN),
            entry("", "pricing_page.html", 9_100, DAY + 2 * 60 * MIN),
            entry("", "scratch", 0, 3 * DAY),
            entry("", "build_charts.py", 3_200, 3 * DAY),
            entry("", "interview_notes.docx", 61_000, 12 * DAY),
            entry("", "ten_words.pdf", 148_000, 30 * DAY),
        ],
        vec![(
            "/workspace/reports",
            vec![
                entry("reports/", "q3_summary.md", 7_800, 40 * MIN),
                entry("reports/", "q3_tables.xlsx", 96_000, 2 * 60 * MIN),
            ],
        )],
        4 * MIN,
    );
}

/// The story around [`output_files`]: three prompts, the files the replies
/// named, and what the cards show of them.
fn output_story(x: &mut SideState) {
    const MIN: i64 = 60_000;
    const DAY: i64 = 86_400_000;
    output_files(x);
    outputs::fixture_story(
        x,
        &[
            (
                "m1",
                "Draft interview notes from the three calls",
                12 * DAY + MIN,
            ),
            (
                "m2",
                "Build the pricing page and export the cohorts",
                DAY + 3 * 60 * MIN,
            ),
            (
                "m3",
                "Write the launch report with a chart of sign-ups by week",
                4 * MIN,
            ),
        ],
        &[
            "/workspace/launch_report.md",
            "/workspace/signups_by_week.png",
            "/workspace/pricing_page.html",
            "/workspace/cohort_export.csv",
            "/workspace/interview_notes.docx",
        ],
    );
    outputs::fixture_peek(x, "/workspace/launch_report.md", OUTPUT_REPORT);
    outputs::fixture_peek(
        x,
        "/workspace/cohort_export.csv",
        "cohort,users,day_7,day_30\n2026-W44,412,61%,38%\n2026-W45,455,63%,41%\n2026-W46,538,66%,44%\n",
    );
    outputs::fixture_peek(
        x,
        "/workspace/pricing_page.html",
        "<html><head><title>Pricing — annual by default</title></head>",
    );
}

/// A bar chart as raw pixels, for the image card.
fn chart_pixels(light: bool) -> (u32, u32, Vec<u8>) {
    let (w, h) = (480u32, 280u32);
    let (bg, bar, axis) = if light {
        ([250u8, 250, 250], [60u8, 110, 220], [200u8, 200, 200])
    } else {
        ([18u8, 18, 18], [90u8, 140, 245], [60u8, 60, 60])
    };
    let heights = [0.32f32, 0.4, 0.38, 0.52, 0.61, 0.58, 0.74, 0.88];
    let mut px = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            let slot = (x as f32 - 40.) / 52.;
            let ix = slot.floor() as i32;
            let within = slot - slot.floor() < 0.62;
            let color = if y == h - 36 && x >= 32 {
                axis
            } else if (0..heights.len() as i32).contains(&ix)
                && within
                && y < h - 36
                && (h - 36 - y) as f32 <= heights[ix as usize] * (h - 76) as f32
            {
                bar
            } else {
                bg
            };
            px.extend_from_slice(&[color[0], color[1], color[2], 255]);
        }
    }
    (w, h, px)
}

fn output_chart(s: &mut State) {
    let (w, h, px) = chart_pixels(false);
    outputs::fixture_image(s, "/workspace/signups_by_week.png", w, h, px);
}

pub fn outputs(s: &mut State) {
    base(s, Some(Tab::Browser), Some(Tab::Outputs), output_story);
    output_chart(s);
}

/// Outputs alone and narrow, as beside a long conversation.
pub fn outputs_narrow(s: &mut State) {
    base(s, None, Some(Tab::Outputs), output_story);
    s.prefs.work_width = 280.;
    output_chart(s);
}

/// The folders as a tree.
pub fn outputs_files(s: &mut State) {
    base(s, None, Some(Tab::Outputs), |x| {
        output_story(x);
        outputs::fixture_files_mode(x);
    });
}

/// Outputs with nothing written yet.
pub fn outputs_empty(s: &mut State) {
    base(s, None, Some(Tab::Outputs), outputs::fixture_empty);
}

/// The filter typed in: matches from every folder, the first one ready
/// for Return.
pub fn outputs_filter(s: &mut State) {
    base(s, None, Some(Tab::Outputs), |x| {
        output_story(x);
        outputs::fixture_filter(x, "q3");
    });
}

/// A file open in a narrow pane: the stage takes the shelf's place.
pub fn outputs_open(s: &mut State) {
    base(s, None, Some(Tab::Outputs), |x| {
        output_story(x);
        outputs::fixture_open(x, "/workspace/launch_report.md", OUTPUT_REPORT);
    });
}

/// The work panel expanded: the shelf beside the stage, which shows the
/// latest deliverable without being asked.
pub fn outputs_wide(s: &mut State) {
    base(s, None, Some(Tab::Outputs), |x| {
        output_story(x);
        outputs::fixture_lead(x, "/workspace/launch_report.md", OUTPUT_REPORT);
        x.wide[Dock::Work.ix()] = true;
    });
    output_chart(s);
}

/// The report on stage after the agent rewrote it, showing what changed.
pub fn outputs_diff(s: &mut State) {
    base(s, None, Some(Tab::Outputs), |x| {
        output_story(x);
        outputs::fixture_open(x, "/workspace/launch_report.md", OUTPUT_REPORT);
        outputs::fixture_before(x, "/workspace/launch_report.md", OUTPUT_REPORT_BEFORE, true);
        x.wide[Dock::Work.ix()] = true;
    });
    output_chart(s);
}

/// The chart on stage: a picture that zooms and pans where it stands.
pub fn outputs_picture(s: &mut State) {
    base(s, None, Some(Tab::Outputs), |x| {
        output_story(x);
        x.wide[Dock::Work.ix()] = true;
    });
    output_chart(s);
    let (w, h, px) = chart_pixels(false);
    if let Some(c) = s.chat.as_mut() {
        outputs::fixture_picture(&mut c.side, "/workspace/signups_by_week.png", w, h, px);
    }
}

/// The cohort export on stage: a table file as a table.
pub fn outputs_table(s: &mut State) {
    base(s, None, Some(Tab::Outputs), |x| {
        output_story(x);
        outputs::fixture_open(x, "/workspace/cohort_export.csv", OUTPUT_COHORTS);
        x.wide[Dock::Work.ix()] = true;
    });
    output_chart(s);
}

const OUTPUT_COHORTS: &str = "cohort,users,day_7,day_30,plan\n2026-W40,301,54%,31%,monthly\n2026-W41,340,57%,33%,monthly\n2026-W42,362,58%,35%,monthly\n2026-W43,389,60%,36%,annual\n2026-W44,412,61%,38%,annual\n2026-W45,455,63%,41%,annual\n2026-W46,538,66%,44%,annual\n2026-W47,\"1,204\",68%,,annual\n";

const OUTPUT_REPORT_BEFORE: &str = "# Launch report\n\nSign-ups rose **12%** week over week after the pricing page went live.\n\n## What changed\n\n- The annual plan is now the default\n- Checkout dropped from four steps to two\n\n## Next\n\nRun the cohort export again next month.\n";

const OUTPUT_REPORT: &str = "# Launch report\n\nSign-ups rose **18%** week over week after the pricing page went live.\n\n## What changed\n\n- The annual plan is now the default\n- The comparison table moved above the fold\n- Checkout dropped from four steps to two\n\n## Next\n\nRun the cohort export again on Friday and compare retention at day 7.\n";

/// Scene `side-session`: the session card over a side chat that has its
/// own extras: the compact model pill, a goal and a queued follow-up.
pub fn session(s: &mut State) {
    session_with(s, true, false);
}

/// Scene `side-session-picker`: the side chat's own model picker open.
pub fn session_picker(s: &mut State) {
    session_with(s, false, true);
}

fn session_with(s: &mut State, card: bool, picker: bool) {
    set_data(FixtureData {
        rows: vec![user("u1", "Port the side pane")],
        tasks: Vec::new(),
    });
    s.prefs
        .side_chats
        .insert("t1".into(), vec!["sc1".into(), "sc2".into()]);
    base(s, Some(Tab::SideChat), None, |x| {
        x.folder = Some(PathBuf::from("/Users/you/code/zlo"));
        let mut chat = crate::chat::ChatState::new("sc2".into());
        chat.embedded = true;
        chat.composer.focused = false;
        crate::chat::fixtures::fill(
            &mut chat,
            vec![
                user("sc2-u1", "Which test is flaky, in one line?"),
                Row::Assistant {
                    key: "sc2-a1".into(),
                    text: "`turns::resume_after_gate`: it races the approval lease timer.".into(),
                    streaming: false,
                },
            ],
            false,
        );
        // The side chat's own extras.
        chat.model_picker = crate::chat::model_picker::fixture();
        chat.model_picker.thread_id = Some("sc2".into());
        chat.model_picker.set_compact(true);
        if picker {
            chat.model_picker.toggle();
        }
        chat.goals = crate::chat::goals::fixture();
        let mut queue = crate::chat::orchestration::fixture();
        queue.queue.items.truncate(1);
        queue.queue.held = false;
        queue.tasks.clear();
        chat.orchestration = queue;
        x.chat = Some(SideChat {
            thread_id: "sc2".into(),
            state: Box::new(chat),
        });
        x.session_open = card;
    });
    crate::chat::fixtures::refold_chat(s, "sc2");
}

/// Scene `side-details`: the thread details card with every section that
/// has data: workspace, branch and pull request, git, changes, a server, a
/// bound automation, lineage with running and previous agents, side chats,
/// and the usage and context rows turned on.
pub fn details(s: &mut State) {
    let now = chrono::Utc::now();
    let ms = now.timestamp_millis();
    let task = |json: serde_json::Value| serde_json::from_value(json).ok();
    set_data(FixtureData {
        rows: vec![user("u1", "Match the thread details card to t3code")],
        tasks: [
            task(serde_json::json!({
                "taskId": "a1", "title": "Port the servers panel", "status": "running",
                "childThreadId": "c1", "createdAt": ms - 420_000, "startedAt": ms - 400_000
            })),
            task(serde_json::json!({
                "taskId": "a2", "title": "Read t3code's usage logic", "status": "completed",
                "createdAt": ms - 900_000, "startedAt": ms - 880_000, "finishedAt": ms - 300_000
            })),
            task(serde_json::json!({
                "taskId": "a3", "title": "Port scripts", "status": "failed",
                "createdAt": ms - 1_200_000, "error": "No scripts store."
            })),
        ]
        .into_iter()
        .flatten()
        .collect(),
    });
    let schedule: Option<zlo_client::schedules::ScheduleInfo> =
        serde_json::from_value(serde_json::json!({
            "id": "s1", "title": "Nightly test run", "prompt": "Run the tests",
            "schedule": {"type": "cron", "cron": "0 2 * * *"}, "describe": "Every day at 02:00",
            "enabled": true, "threadId": "t1",
            "nextRunAt": (now + chrono::Duration::hours(7)).timestamp_millis(),
            "lastRunAt": (now - chrono::Duration::hours(17)).timestamp_millis()
        }))
        .map_err(|e| tracing::warn!(error = %e, "fixture schedule"))
        .ok();
    s.prefs
        .side_chats
        .insert("t1".into(), vec!["sc1".into(), "sc2".into()]);
    s.workspace.titles.remember("sc1", "Which test is flaky?");
    s.workspace
        .titles
        .remember("sc2", "Name for the density enum");
    s.workspace.titles.remember("f1", "Try a popover instead");
    s.workspace.titles.remember("p0", "Port t3code's UI to ZLO");
    base(s, None, None, |x| {
        with_repo(x);
        let changes = vec![git::Change {
            path: "src/main.rs".into(),
            from: None,
            index: ' ',
            worktree: 'M',
        }];
        changes::fixture(x, "thread-details", changes, PATCH, None);
        routines::fixture(x, schedule.into_iter().collect(), Vec::new());
        super::details::fixture(
            x,
            &[(5173, "node")],
            Some((812, "Match the thread details card")),
        );
        x.session_open = true;
    });
    if let Some(chat) = s.chat.as_mut() {
        chat.orchestration.lineage = serde_json::from_value(serde_json::json!({
            "forkedFrom": {"id": "x0", "kind": "fork", "sourceThread": "p0", "targetThread": "t1"},
            "forks": [
                {"id": "x1", "kind": "fork", "sourceThread": "t1", "targetThread": "f1"},
                {"id": "x2", "kind": "fork", "sourceThread": "t1", "targetThread": "sc1"}
            ]
        }))
        .unwrap_or_default();
    }
    s.prefs.thread_details_items = [("usage".to_string(), true), ("context".to_string(), true)]
        .into_iter()
        .collect();
    crate::pages::usage::fixture_limits(s);
    s.workspace.telemetry = serde_json::from_value(serde_json::json!({
        "threadId": "t1", "runtimeId": "claude_code", "provider": "anthropic",
        "contextUsed": 84_000, "contextMax": 200_000
    }))
    .ok();
}

impl SideState {
    fn activity_open(&mut self, key: &str) {
        self.activity.open_step(key);
    }
}

/// Scenes `continue-on-menu*`: the details card's "Run on" menu with Studio
/// connected, so "Continue on Studio" is offered; `blocked` while the thread
/// works (off, with the reason), `failed` after a send to Studio failed
/// (the reason under the choice, and the toast).
pub fn continue_on(s: &mut State, blocked: bool, failed: bool) {
    use crate::onboarding::gateway::Computer;
    use crate::pages::computers::fixtures::STUDIO;
    use crate::remote::peers::{Peer, PeerConn};
    details(s);
    s.remote.peers.insert_fixture(Peer::fixture(
        Computer::remote(STUDIO, "Studio"),
        PeerConn::Ready,
    ));
    let mut row = crate::workspace::fixtures::row(
        "t1",
        "Match the thread details card to t3code",
        "default",
        zlo_client::inbox::InboxState::Inbox,
        2,
    );
    if blocked {
        row.state = zlo_client::inbox::InboxState::Working;
        row.status = Some(zlo_client::inbox::InboxStatus::Working);
    }
    s.workspace.inbox.list.rows.retain(|r| r.thread_id != "t1");
    s.workspace.inbox.list.rows.push(row);
    if failed {
        let here = s.onboarding.computer.key();
        crate::remote::thread_move::failed(
            s,
            &here,
            "t1",
            STUDIO,
            "Studio stopped answering half way. Nothing was lost: send it again.".into(),
        );
    }
    super::details::fixture_environment_open(s);
}

/// Scenes `continue-on-moved` (`card`) and `chat-moved`: the open thread
/// was sent to Studio. Its card offers "Open on Studio" instead of
/// "Continue on", and its composer is closed with the line saying where it
/// continues.
pub fn moved(s: &mut State, card: bool) {
    use crate::pages::computers::fixtures::STUDIO;
    continue_on(s, false, false);
    if let Some(row) = s
        .workspace
        .inbox
        .list
        .rows
        .iter_mut()
        .find(|r| r.thread_id == "t1")
    {
        row.state = zlo_client::inbox::InboxState::Settled;
        row.moved_to = Some(zlo_client::inbox::InboxMovedTo {
            environment_id: STUDIO.into(),
            label: "Studio".into(),
            thread_id: "s-t1".into(),
            moved_at: 1,
        });
    }
    if !card {
        super::details::close(s);
    }
}
