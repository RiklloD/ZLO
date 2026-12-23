//! Fixture maps for the headless scenes and the tests: a believable day
//! across seven profiles, an empty first run, and twenty profiles at every
//! ceiling. The clock is fixed, so a scene renders the same every time.

use zlo_client::approval_prompt::ApprovalAsk;
use zlo_client::inbox::InboxEngine;
use zlo_client::mission::{
    AttentionChoice, AttentionItem, AttentionKind, MadeFile, MapProfile, MapProject,
    MapProjectState, MapTask, MapTaskState, MissionMap, MissionPendingStart, OutcomeSource,
    SettledQuestion, TaskHeat,
};
use zlo_client::transcript::Row;

use crate::state::{Conn, Page, State};

/// The fixtures' "now" (2025-12-17 19:33 UTC), in Unix milliseconds.
pub const NOW: i64 = 1_766_000_000_000;
const MINUTE: i64 = 60_000;
const DAY: i64 = 24 * 60 * MINUTE;

fn engine() -> InboxEngine {
    InboxEngine {
        runtime_id: "claude-cli".into(),
        provider: Some("anthropic".into()),
        model: Some("claude-opus-5-5".into()),
    }
}

pub fn task(id: &str, title: &str, state: MapTaskState) -> MapTask {
    MapTask {
        thread_id: id.into(),
        title: title.into(),
        state,
        working_since: (state == MapTaskState::Working).then_some(NOW - 7 * MINUTE),
        last_activity_at: NOW - 3 * MINUTE,
        limit_reset_at: None,
        outcome: None,
        outcome_source: None,
        made: Vec::new(),
        changed: None,
        live_verb: None,
        engine: engine(),
        runs_on: None,
        worktree_branch: None,
        live_subagents: 0,
        total_subagents: 0,
        activity_seq: 1,
        heat: None,
    }
}

fn verb(mut t: MapTask, verb: &str, subagents: u32) -> MapTask {
    t.live_verb = Some(verb.into());
    t.live_subagents = subagents;
    t.total_subagents = subagents;
    t
}

/// A document an agent made.
pub fn file(name: &str) -> MadeFile {
    MadeFile {
        name: name.into(),
        path: format!("/home/sam/Documents/{name}"),
    }
}

fn outcome(mut t: MapTask, text: &str) -> MapTask {
    t.outcome = Some(text.into());
    t
}

pub fn project(id: &str, title: &str, state: MapProjectState, tasks: Vec<MapTask>) -> MapProject {
    MapProject {
        project_id: id.into(),
        lead_thread_id: id.into(),
        title: title.into(),
        goal: None,
        keep: false,
        state,
        outcome: None,
        outcome_source: None,
        next: Vec::new(),
        decided: Vec::new(),
        made: Vec::new(),
        changed: None,
        live_verb: None,
        working_since: None,
        last_activity_at: NOW - 5 * MINUTE,
        last_ended_at: None,
        visited_at: None,
        limit_reset_at: None,
        engine: engine(),
        runs_on: None,
        worktree_branch: None,
        live_subagents: 0,
        total_subagents: 0,
        activity_seq: 1,
        heat: None,
        tasks,
    }
}

/// What the profiles of the working day are for.
fn about(id: &str) -> Option<&'static str> {
    Some(match id {
        "zlo" => "Building ZLO itself: the desktop app, the map, the engine",
        "mobile" => "The Android app that follows agents from the phone",
        "club" => "The Tech Club: events, website, sponsors, members",
        "research" => "Load forecasts for the grid, and whether they hold",
        "thesis" => "The master's thesis on demand response, chapter by chapter",
        "finance" => "Taxes and money owed: how much, to whom, by when",
        _ => return None,
    })
}

pub fn profile(id: &str, name: &str, settled: u64, projects: Vec<MapProject>) -> MapProfile {
    MapProfile {
        profile_id: id.into(),
        display_name: name.into(),
        icon_revision: None,
        section: None,
        standing: None,
        dates: Vec::new(),
        holds: Vec::new(),
        git_branch: None,
        folder: None,
        last_activity_at: Some(NOW - 5 * MINUTE),
        settled_count: settled,
        last_settled_at: (settled > 0).then_some(NOW - DAY),
        recent_settled_notches: (0..settled.min(18) as i64)
            .map(|i| NOW - DAY - i * 6 * 60 * MINUTE)
            .collect(),
        private_to_nova: false,
        about: about(id).map(str::to_string),
        projects,
        parked_projects: Vec::new(),
    }
}

/// A question on a task. `ids` are the source ref, the profile, the project
/// (its root thread) and the task's thread.
fn question(
    ids: [&str; 4],
    titles: (&str, &str),
    ask: (&str, &str),
    choices: [&str; 2],
    waited: i64,
) -> AttentionItem {
    let [source, profile, root, thread] = ids;
    AttentionItem {
        kind: AttentionKind::Question,
        source_ref: source.into(),
        thread_id: thread.into(),
        root_thread_id: root.into(),
        profile_id: profile.into(),
        project_title: titles.0.into(),
        task_title: Some(titles.1.into()),
        subagent_title: None,
        tool_name: None,
        question: ask.0.into(),
        why: Some(ask.1.into()),
        choices: choices
            .iter()
            .enumerate()
            .map(|(i, label)| AttentionChoice {
                id: format!("c{i}"),
                label: (*label).into(),
                description: None,
                recommended: i == 0,
            })
            .collect(),
        nova_suggestion: None,
        raised_at: NOW - waited,
        blocks: 2,
        seen_at: None,
        nudged_at: None,
        run_id: None,
        question_field_id: Some("q1".into()),
        question_open: true,
        approval: None,
    }
}

/// A task that stopped on an error, as the gateway lists it when it is the
/// person's to look at.
pub(super) fn stop(
    profile: &str,
    root: &str,
    titles: (&str, &str),
    task: &MapTask,
) -> AttentionItem {
    let ids = ["", profile, root, task.thread_id.as_str()];
    let mut item = question(
        ids,
        titles,
        ("It stopped before it was done", ""),
        ["Retry", "Inspect"],
        0,
    );
    item.kind = AttentionKind::Broken;
    item.source_ref = format!("broken:{}", task.thread_id);
    item.why = task.outcome.clone();
    item.choices[0].id = "continue".into();
    item.choices[1].id = "open_sheet".into();
    item.raised_at = task.last_activity_at;
    item.blocks = 0;
    item.question_field_id = None;
    item.question_open = false;
    item
}

/// A working day: seven profiles, two decisions waiting, unread results, a
/// planning project, a runaway task, parked work and two quiet profiles.
pub fn day() -> MissionMap {
    use MapProjectState as P;
    use MapTaskState as T;
    let mut zlo = profile(
        "zlo",
        "ZLO",
        9,
        vec![
            project(
                "zlo-start",
                "Cut cold start under 1.5 s",
                P::Open,
                vec![
                    outcome(
                        task("zlo-trace", "Trace startup", T::Done),
                        "Cold start is 2.8 s. 1.1 s of it is the skill index rebuilt on every launch.",
                    ),
                    outcome(
                        task("zlo-bench", "Benchmark two cache strategies", T::Done),
                        "A warm index on disk gets to 1.9 s. Lazy loading gets to 1.4 s.",
                    ),
                    task("zlo-build", "Choose the release build", T::NeedsYou),
                    task("zlo-verify", "Verify the rollout", T::Queued),
                    task("zlo-writeup", "Write up the result", T::Queued),
                ],
            ),
            project(
                "zlo-map",
                "Mission control map",
                P::Open,
                vec![
                    verb(
                        task("zlo-layout", "Map layout engine", T::Working),
                        "Running cargo test",
                        2,
                    ),
                    verb(
                        task("zlo-feed", "Live event feed", T::Working),
                        "Reading 3 files",
                        1,
                    ),
                ],
            ),
            project(
                "zlo-ledger",
                "Port the settled ledger",
                P::Planning,
                Vec::new(),
            ),
        ],
    );
    zlo.projects[2].live_verb = Some("Working out the tasks".into());
    zlo.projects[2].working_since = Some(NOW - 2 * MINUTE);
    zlo.parked_projects = vec![
        project(
            "zlo-old-1",
            "Try the frosted sidebar",
            P::Parked,
            Vec::new(),
        ),
        project(
            "zlo-old-2",
            "Benchmark the Linux build",
            P::Parked,
            Vec::new(),
        ),
    ];

    let mobile = profile(
        "mobile",
        "ZLO Mobile",
        4,
        vec![project(
            "mob-rel",
            "Android 0.7 release",
            P::Open,
            vec![
                outcome(
                    task("mob-pair", "Pairing over the tailnet", T::NewResult),
                    "Pairing works both ways on two phones. The APK is 14.2 MB.",
                ),
                verb(
                    task("mob-push", "Push notifications", T::Working),
                    "Editing FcmService.kt",
                    1,
                ),
                task("mob-sign", "Sign and publish", T::Queued),
            ],
        )],
    );

    let club = profile(
        "club",
        "Tech Club",
        5,
        vec![
            project(
                "club-page",
                "Spring launch page",
                P::Open,
                vec![
                    task("club-portraits", "Update board portraits", T::Done),
                    outcome(
                        task("club-mobile", "Mobile layout", T::NewResult),
                        "All six portraits fit at 360 px. The preview is up.",
                    ),
                    task("club-event", "List the undated event", T::NeedsYou),
                    task("club-publish", "Publish the preview", T::Queued),
                ],
            ),
            project(
                "club-sponsors",
                "Sponsor outreach",
                P::Open,
                vec![verb(
                    task("club-drafts", "Draft 12 first emails", T::Working),
                    "Writing draft 8 of 12",
                    2,
                )],
            ),
        ],
    );

    let mut backtest = verb(
        task("res-backtest", "Backtest 12 months", T::Working),
        "Running backtest.py",
        6,
    );
    backtest.heat = Some(TaskHeat {
        tool_calls: 412,
        cost_usd_cents: Some(960),
        reason: "It has rerun the same backtest 31 times.".into(),
    });
    backtest.working_since = Some(NOW - 96 * MINUTE);
    let research = profile(
        "research",
        "Research",
        2,
        vec![project(
            "res-forecast",
            "Validate the load forecast",
            P::Open,
            vec![
                task("res-clean", "Clean the meter readings", T::Done),
                verb(
                    task("res-coverage", "Check coverage", T::Working),
                    "Reading march.parquet",
                    1,
                ),
                backtest,
            ],
        )],
    );

    let mut chapter = project(
        "thesis-ch3",
        "Chapter 3 draft",
        P::CompleteUnread,
        vec![
            task("thesis-outline", "Outline", T::Done),
            outcome(
                task("thesis-related", "Related work", T::NewResult),
                "22 papers summarised, 9 worth citing. The draft is 1,400 words.",
            ),
            task("thesis-figures", "Figures", T::Done),
        ],
    );
    chapter.outcome = Some("Chapter 3 is drafted at 4,100 words with three figures.".into());
    chapter.made = vec![file("Chapter 3.docx"), file("Figures 3.1 to 3.3.pdf")];
    chapter.decided = vec![SettledQuestion {
        question: "Which style for the references?".into(),
        answer: "APA 7".into(),
        at: NOW - 40 * MINUTE,
    }];
    chapter.next = vec![
        "Add the page numbers to the two citations".into(),
        "Write a mail to the supervisor with the draft".into(),
    ];
    let thesis = profile("thesis", "Thesis", 3, vec![chapter]);

    let mut homelab = profile("homelab", "Homelab", 6, Vec::new());
    homelab.last_activity_at = Some(NOW - 3 * DAY);
    let mut finance = profile("finance", "Finance", 3, Vec::new());
    finance.last_activity_at = Some(NOW - 20 * DAY);
    finance.last_settled_at = Some(NOW - 20 * DAY);
    finance.recent_settled_notches.clear();

    MissionMap {
        revision: 1,
        profiles: vec![zlo, mobile, club, research, thesis, homelab, finance],
        attention: vec![
            question(
                ["ask-event", "club", "club-page", "club-event"],
                ("Spring launch page", "List the undated event"),
                (
                    "Show the event without a date?",
                    "The venue is confirmed, the date is not. I would mark it Planned so the page is not empty.",
                ),
                ["Mark it Planned", "Keep it hidden"],
                41 * MINUTE,
            ),
            question(
                ["ask-build", "zlo", "zlo-start", "zlo-build"],
                ("Cut cold start under 1.5 s", "Choose the release build"),
                (
                    "Ship the compact sidebar build?",
                    "Compact passed all 18 checks. The wide build clips under 900 pt. Two tasks are waiting on this.",
                ),
                ["Ship compact", "Hold both"],
                14 * MINUTE,
            ),
        ],
        nova_thread_id: None,
    }
}

/// A first run: the profiles exist and nothing has ever been asked.
pub fn empty() -> MissionMap {
    let fresh = |id: &str, name: &str| {
        let mut p = profile(id, name, 0, Vec::new());
        p.last_activity_at = None;
        p
    };
    MissionMap {
        revision: 1,
        profiles: vec![
            fresh("zlo", "ZLO"),
            fresh("personal", "Personal"),
            fresh("research", "Research"),
        ],
        attention: Vec::new(),
        nova_thread_id: None,
    }
}

/// Twenty profiles in three sections, every one past every ceiling: ten
/// open projects, nine tasks each, six subagents on a task, thirty settled.
pub fn many() -> MissionMap {
    many_of(20)
}

pub fn many_of(count: usize) -> MissionMap {
    use MapTaskState as T;
    const STATES: [MapTaskState; 9] = [
        T::Done,
        T::Done,
        T::Working,
        T::Queued,
        T::NewResult,
        T::Done,
        T::Working,
        T::Queued,
        T::Done,
    ];
    let sections = ["Work", "Study", "Home"];
    let profiles = (0..count)
        .map(|n| {
            let id = format!("p{n:02}");
            let projects = (0..10)
                .map(|j| {
                    let pid = format!("{id}-j{j}");
                    let tasks = STATES
                        .iter()
                        .enumerate()
                        .map(|(t, state)| {
                            let mut one =
                                task(&format!("{pid}-t{t}"), &format!("Task {}", t + 1), *state);
                            one.last_activity_at = NOW - (t as i64 + 1) * MINUTE;
                            if *state == T::Working {
                                one.live_subagents = 6;
                            }
                            one
                        })
                        .collect();
                    let mut one = project(
                        &pid,
                        &format!("Project {}", j + 1),
                        MapProjectState::Open,
                        tasks,
                    );
                    one.last_activity_at = NOW - (j as i64 + 1) * 10 * MINUTE;
                    one
                })
                .collect();
            let mut one = profile(&id, &format!("Profile {}", n + 1), 30, projects);
            one.section = Some(sections[n % 3].to_string());
            one
        })
        .collect();
    MissionMap {
        revision: 1,
        profiles,
        attention: Vec::new(),
        nova_thread_id: None,
    }
}

/// The working day with a stack on top: three shell approvals from one
/// project, which the queue shows as one card.
pub fn day_busy() -> MissionMap {
    let mut map = day();
    for (n, command) in [
        "python backtest.py --year 2024",
        "python backtest.py --year 2025",
        "python plot.py",
    ]
    .iter()
    .enumerate()
    {
        map.attention.push(AttentionItem {
            kind: AttentionKind::CliApproval,
            source_ref: format!("gate-bash-{n}"),
            thread_id: "res-backtest".into(),
            root_thread_id: "res-forecast".into(),
            profile_id: "research".into(),
            project_title: "Validate the load forecast".into(),
            task_title: Some("Backtest 12 months".into()),
            subagent_title: None,
            tool_name: Some("Bash".into()),
            question: format!("Run {command}"),
            why: None,
            choices: ["allow", "deny"]
                .iter()
                .map(|id| AttentionChoice {
                    id: (*id).into(),
                    label: if *id == "allow" { "Approve" } else { "Decline" }.into(),
                    description: None,
                    recommended: false,
                })
                .collect(),
            nova_suggestion: None,
            raised_at: NOW - (3 - n as i64) * MINUTE,
            blocks: 0,
            seen_at: None,
            nudged_at: None,
            run_id: Some("run-backtest".into()),
            question_field_id: None,
            question_open: false,
            approval: Some(ApprovalAsk {
                question: "Run this command?".into(),
                exactly: Some((*command).into()),
                change: None,
            }),
        });
    }
    map
}

/// Twenty profiles in three sections as a real week leaves them: some
/// busy, some waiting on the person, some with new results, some quiet.
pub fn crowd() -> MissionMap {
    use MapProjectState as P;
    use MapTaskState as T;
    const NAMES: [(&str, &str); 20] = [
        ("ZLO", "Work"),
        ("Thesis", "Study"),
        ("Homelab", "Home"),
        ("ZLO Mobile", "Work"),
        ("Research", "Study"),
        ("Finance", "Home"),
        ("Website", "Work"),
        ("Tech Club", "Study"),
        ("Travel", "Home"),
        ("Infrastructure", "Work"),
        ("Statistics", "Study"),
        ("Garden", "Home"),
        ("Billing", "Work"),
        ("Reading list", "Study"),
        ("Recipes", "Home"),
        ("Support", "Work"),
        ("Seminar", "Study"),
        ("Photos", "Home"),
        ("Hiring", "Work"),
        ("Language", "Study"),
    ];
    let mut attention = Vec::new();
    let profiles = NAMES
        .iter()
        .enumerate()
        .map(|(n, (name, section))| {
            let id = format!("c{n:02}");
            let one = |j: usize, title: &str, state: P, tasks: &[T]| {
                let pid = format!("{id}-j{j}");
                let tasks = tasks
                    .iter()
                    .enumerate()
                    .map(|(t, state)| {
                        let mut one =
                            task(&format!("{pid}-t{t}"), &format!("Step {}", t + 1), *state);
                        if *state == T::Working {
                            one.live_subagents = (t as u32 + n as u32) % 3;
                        }
                        one
                    })
                    .collect();
                let mut one = project(&pid, title, state, tasks);
                one.last_activity_at = NOW - (j as i64 + 1) * 9 * MINUTE;
                one
            };
            // Five kinds of week, in turn.
            let (settled, projects): (u64, Vec<MapProject>) = match n % 5 {
                0 => (
                    14,
                    vec![
                        one(0, "Ship the release", P::Open, &[T::Done, T::Working, T::Working, T::Queued]),
                        one(1, "Fix the flaky test", P::Open, &[T::Done, T::NeedsYou, T::Queued]),
                        one(2, "Draft the changelog", P::CompleteUnread, &[T::Done, T::NewResult]),
                    ],
                ),
                1 => (
                    6,
                    vec![
                        one(0, "Chapter draft", P::Open, &[T::Done, T::Done, T::Working]),
                        one(1, "Collect sources", P::CompleteRead, &[T::Done, T::Done]),
                    ],
                ),
                2 => (9, Vec::new()),
                3 => (
                    22,
                    vec![
                        one(0, "Weekly review", P::CompleteUnread, &[T::NewResult, T::Done, T::Done]),
                        one(1, "Plan next week", P::Planning, &[]),
                        one(2, "Clean the backlog", P::Open, &[T::Working, T::Queued, T::Queued, T::Queued]),
                        one(3, "Answer the open threads", P::Open, &[T::Limited, T::Done]),
                    ],
                ),
                _ => (3, vec![one(0, "Look into the idea", P::Open, &[T::Working])]),
            };
            for project in &projects {
                for t in project.tasks.iter().filter(|t| t.state == T::NeedsYou) {
                    attention.push(question(
                        [
                            &format!("ask-{}", t.thread_id),
                            &id,
                            &project.project_id,
                            &t.thread_id,
                        ],
                        (&project.title, &t.title),
                        (
                            "Skip the test on CI for now?",
                            "It fails one run in twelve on a timing check. I would quarantine it and open an issue.",
                        ),
                        ["Quarantine it", "Keep it failing"],
                        (n as i64 + 3) * MINUTE,
                    ));
                }
            }
            let mut one = profile(&id, name, settled, projects);
            one.section = Some((*section).to_string());
            if n % 5 == 2 {
                // Quiet: nothing open, the last thing settled a while ago.
                let ago = if n == 17 { 20 * DAY } else { 2 * DAY };
                one.last_activity_at = Some(NOW - ago);
                one.last_settled_at = Some(NOW - ago);
                if n == 17 {
                    one.recent_settled_notches.clear();
                }
            }
            one
        })
        .collect();
    MissionMap {
        revision: 1,
        profiles,
        attention,
        nova_thread_id: None,
    }
}

/// A page of a profile's ledger: what settled over the last days.
pub fn ledger_rows(profile_id: &str) -> Vec<zlo_client::mission::MissionLedgerRow> {
    let row = |n: i64, ago: i64, title: &str, goal: Option<&str>, outcome: &str, tasks: u32| {
        zlo_client::mission::MissionLedgerRow {
            thread_id: format!("{profile_id}-settled-{n}"),
            profile_id: profile_id.into(),
            title: title.into(),
            goal_objective: goal.map(str::to_string),
            outcome: Some(outcome.into()),
            outcome_source: None,
            made: Vec::new(),
            changed: None,
            settled_at: NOW - ago,
            last_activity_at: NOW - ago - 20 * MINUTE,
            task_count: tasks,
        }
    };
    vec![
        row(
            1,
            50 * MINUTE,
            "Fix the reconnect band flicker",
            None,
            "The band is gone for good. Streams retry quietly and the lanes keep their state.",
            2,
        ),
        row(
            2,
            3 * 60 * MINUTE,
            "Move the update button to the footer",
            Some("Download first, then restart to install"),
            "The footer shows the download and a restart button. A race on quit is fixed. All 14 checks pass.",
            4,
        ),
        row(
            3,
            DAY + 2 * 60 * MINUTE,
            "Trace the 16 s restart",
            Some("Restart in under 2 s"),
            "Restart takes 1.1 s now. 850 ms before exec is still unexplained.",
            3,
        ),
        row(
            4,
            DAY + 5 * 60 * MINUTE,
            "Port the secret card",
            None,
            "The card asks for a key in the transcript and takes several fields.",
            1,
        ),
        row(
            5,
            3 * DAY,
            "Usage limits panel",
            Some("One panel, one row per provider"),
            "One panel with a row per provider and big figures. Antigravity shows Gemini's two windows.",
            5,
        ),
        row(
            6,
            3 * DAY + 4 * 60 * MINUTE,
            "Linux build check",
            None,
            "The app builds, tests and renders on Fedora. linux-check.sh guards it before each merge.",
            2,
        ),
    ]
}

/// The headless window's size: `--size WxH` when given, else 1280 by 820.
fn window_size() -> [f32; 2] {
    let args: Vec<String> = std::env::args().collect();
    args.iter()
        .position(|a| a == "--size")
        .and_then(|i| args.get(i + 1))
        .and_then(|size| {
            let (w, h) = size.split_once('x')?;
            Some([w.parse().ok()?, h.parse().ok()?])
        })
        .unwrap_or([1280., 820.])
}

/// The page with `map` on it, the sidebar folded so the map has the window.
pub(super) fn scene(s: &mut State, map: MissionMap) {
    s.fixture = true;
    s.conn = Conn::Ready;
    s.prefs = Default::default();
    s.prefs.sidebar_hidden = true;
    s.workspace.sidebar = crate::workspace::sidebar_pane(&s.prefs);
    s.set_palette(crate::design::resolve(&s.prefs, true));
    s.page = Page::Mission;
    s.mission = Default::default();
    s.mission.clock_ms = Some(NOW);
    // The scene's window (`--size WxH`, else the default), less the titlebar
    // band and the status bar: a snapshot is one frame, so the page must
    // know its size before its own layout reports it.
    let [w, h] = window_size();
    s.mission.size = [w, h - 52.];
    super::set_map(s, map);
}

/// `mission-overview`: the working day from the default distance, with the
/// bar and the decisions stacked above it.
pub fn overview(s: &mut State) {
    scene(s, day_busy());
}

/// `mission-live`: the working day, breathing. A fixture is a still, so
/// nothing in it moves by itself; this one asks to, so a walkthrough can
/// record the optic turning, the sheens and the light on the sightline.
pub fn live(s: &mut State) {
    overview(s);
    s.mission.demo_motion = true;
}

/// `mission-live-profile`: ZLO up close, breathing: light runs down the
/// links of its working tasks.
pub fn live_profile(s: &mut State) {
    focused(s);
    s.mission.demo_motion = true;
}

/// The working day with its two questions and nothing stacked (tests).
#[cfg(test)]
pub fn overview_plain(s: &mut State) {
    scene(s, day());
}

/// `mission-profile`: ZLO fills the stage, its nodes real elements.
pub fn focused(s: &mut State) {
    focused_on(s, "zlo");
}

/// The working day with `profile_id` filling the stage.
pub fn focused_on(s: &mut State, profile_id: &str) {
    scene(s, day());
    super::focus_profile(s, profile_id);
    // Rest where the fly lands: a scene has no frames to spring through.
    s.mission.rig.still();
}

pub(super) fn said(key: &str, text: &str) -> Row {
    Row::User {
        key: key.into(),
        text: text.into(),
        pending: false,
        attachments: Vec::new(),
        steer: None,
        scheduled: None,
    }
}

pub(super) fn answered(key: &str, text: &str) -> Row {
    Row::Assistant {
        key: key.into(),
        text: text.into(),
        streaming: false,
    }
}

/// Open `id`'s sheet with `rows` as its thread's transcript.
pub(super) fn sheet_on(s: &mut State, id: super::NodeId, rows: Vec<Row>) {
    let mut tx = rune::Tx::default();
    super::open_node(s, &id, &mut tx);
    if let Some(chat) = s.chat.as_mut() {
        crate::chat::fixtures::fill(chat, rows, false);
    }
    s.mission.rig.still();
}

/// `mission-sheet-decision`: a task that needs the person, opened. Its
/// question is the first thing in the brief, with its buttons.
pub fn sheet_decision(s: &mut State) {
    scene(s, day());
    sheet_on(
        s,
        super::NodeId::Task("zlo-build".into()),
        vec![
            said(
                "msg:1",
                "Compare the compact and the wide sidebar builds and tell me which one to ship.",
            ),
            answered(
                "msg:2",
                "Both builds are ready.\n\n- **Compact** passed all 18 checks and starts in 1.4 s.\n- **Wide** clips the thread list under 900 pt.\n\nI would ship compact. Verifying the rollout and the write-up are waiting on your call.",
            ),
        ],
    );
    s.mission.walked = Some("ask-build".into());
}

/// `mission-sheet-result`: a finished project, opened: what was asked, the
/// outcome, the answer and its subagents.
pub fn sheet_result(s: &mut State) {
    scene(s, day());
    sheet_on(
        s,
        super::NodeId::Project("thesis-ch3".into()),
        vec![
            said(
                "msg:1",
                "Draft chapter 3 from the outline: related work first, then the method, with the three figures.",
            ),
            answered(
                "msg:2",
                "Chapter 3 is drafted.\n\n1. **Related work** covers 22 papers; 9 are cited.\n2. **Method** follows the outline, with the sampling step moved before the model.\n3. **Figures** 3.1 to 3.3 are in `figures/` and referenced in the text.\n\nThe draft is 4,100 words. Two citations need page numbers, marked `TODO`.",
            ),
        ],
    );
    if let Some(chat) = s.chat.as_mut() {
        let lane = |id: &str, title: &str, status: &str| {
            serde_json::from_value::<zlo_client::orchestration::TaskView>(serde_json::json!({
                "taskId": id, "title": title, "status": status,
            }))
            .ok()
        };
        chat.orchestration.tasks = [
            lane("t1", "Outline", "completed"),
            lane("t2", "Related work", "completed"),
            lane("t3", "Figures", "completed"),
        ]
        .into_iter()
        .flatten()
        .collect();
    }
}

/// `mission-sheet-long`: a long report, and what it comes to before it.
pub fn sheet_long(s: &mut State) {
    let mut map = day();
    for profile in &mut map.profiles {
        for project in &mut profile.projects {
            if project.project_id == "thesis-ch3" {
                project.outcome = Some("Chapter 3 is drafted at 4,100 words. Two citations still need their page numbers, and the sampling step now stands before the model.".into());
                project.outcome_source = Some(OutcomeSource::TaskModel);
            }
        }
    }
    scene(s, map);
    let part = "The chapter keeps to the outline. It opens with the related work, in the order of what each paper measures, and then comes to the method.";
    let report = format!(
        "## Chapter 3\n\n{part}\n\n1. **Related work** covers 22 papers; 9 are cited.\n2. **Method** follows the outline, with the sampling step moved before the model, because the model needs its numbers.\n3. **Figures** 3.1 to 3.3 are referenced in the text.\n\n### What is open\n\nTwo citations need page numbers, marked in the text. {part}\n\n{part}"
    );
    sheet_on(
        s,
        super::NodeId::Project("thesis-ch3".into()),
        vec![
            said(
                "msg:1",
                "Draft chapter 3 from the outline, with the three figures.",
            ),
            answered("msg:2", &report),
        ],
    );
}

/// `mission-nova`: Nova's thread in the sheet, and a start it proposed
/// waiting above the bar for the person's word.
pub fn nova(s: &mut State) {
    let mut map = day();
    map.nova_thread_id = Some("nova-thread".into());
    scene(s, map);
    let mut tx = rune::Tx::default();
    super::talk::open(s, &mut tx);
    if let Some(chat) = s.chat.as_mut() {
        crate::chat::fixtures::fill(
            chat,
            vec![
                said("msg:1", "What happened while I was away?"),
                answered(
                    "msg:2",
                    "Three things since 14:00.\n\n- **ZLO** found the cold start: 1.1 s is the skill index. It needs your call on which build to ship.\n- **Thesis** finished the chapter 3 draft, 4,100 words.\n- **Research** has rerun the same backtest 31 times. You may want to look.\n\nTech Club's sponsor emails are due Friday and nobody is on them. I can start that.",
                ),
            ],
            false,
        );
        chat.composer.focused = false;
    }
    s.mission.queue.confirm = Some(super::queue::Confirm {
        start: MissionPendingStart {
            profile_id: "club".into(),
            prompt:
                "Send the 12 sponsor emails that are drafted, one per sponsor, and log the replies."
                    .into(),
            ..MissionPendingStart::default()
        },
        message: Some("Nova proposed this in its briefing; it starts only if you say so.".into()),
    });
    s.mission.rig.still();
}

/// `mission-ledger-all`: everybody's history, opened out in the garden.
pub fn ledger_all(s: &mut State) {
    scene(s, day());
    super::ledger::open(s, None, &mut rune::Tx::default());
    s.mission.rig.still();
}

/// `mission-ledger-past`: something settled, opened from it.
pub fn ledger_past(s: &mut State) {
    ledger_all(s);
    let row = s
        .mission
        .ledger
        .as_ref()
        .and_then(|l| l.rows.first())
        .cloned();
    if let Some(row) = row {
        super::sheet::open_past(s, row, &mut rune::Tx::default());
    }
}

/// `mission-ledger`: a profile's settled history, and the toast of a
/// project that settled a moment ago.
pub fn ledger(s: &mut State) {
    scene(s, day());
    let mut tx = rune::Tx::default();
    super::focus_profile(s, "zlo");
    super::ledger::open(s, Some("zlo"), &mut tx);
    s.mission.toast = Some(super::Toast {
        text: "Settled 'Fix the reconnect band flicker'".into(),
        undo: true,
        retry: None,
        until: None,
    });
    s.mission.rig.still();
}

/// `mission-empty`: the first run, the bar ready for the first goal.
pub fn first_run(s: &mut State) {
    scene(s, empty());
    s.mission.bar.input.focused = true;
    // The open command line has its room in the frame.
    s.mission.rig.still();
}

/// `mission-many`: twenty profiles in three sections, as a week leaves them.
pub fn crowded(s: &mut State) {
    scene(s, crowd());
}

/// `bench-mission`: twenty profiles past every ceiling, from the overview.
pub fn ceilings(s: &mut State) {
    scene(s, many());
}

/// `bench-mission-N`: the same with `count` profiles.
pub fn ceilings_of(s: &mut State, count: usize) {
    scene(s, many_of(count));
}
