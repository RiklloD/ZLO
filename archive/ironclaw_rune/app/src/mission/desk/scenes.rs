//! Scenes of the desk: a working day on two computers (and a third asleep)
//! in every place, the same places with nothing in them, and what the foot
//! opens. The clock stands at the fixtures' hour.

use chrono::{DateTime, Utc};
use serde_json::json;
use zlo_client::environments::{Route, RouteKind, SavedEnvironment, THIS_MAC};
use zlo_client::inbox::{InboxEngine, InboxListResponse, InboxRow, InboxState, InboxStatus};
use zlo_client::mission::{MapEnvironment, MissionDate};
use zlo_client::notification_inbox::ProductNotification;
use zlo_client::peer::EnvironmentResources;

use super::browser::Server;
use super::routines::List;
use super::{Over, Place};
use crate::chat::side::computer::{self, GB, GIB, STRIP};
use crate::mission::fixtures::{NOW, day_busy, empty, scene};
use crate::onboarding::gateway::Computer;
use crate::remote::peers::{Peer, PeerConn};
use crate::state::State;

const MINUTE: i64 = 60_000;
const HOUR: i64 = 60 * MINUTE;
pub const FEDORA: &str = "fedora-0001";
pub const MINI: &str = "mini-0002";

/// A thread: its id, title, profile, who sent it, its engine, how it stands
/// and how many minutes ago that began.
type Thread = (
    &'static str,
    &'static str,
    &'static str,
    Option<&'static str>,
    &'static str,
    Option<InboxStatus>,
    i64,
);

fn row((id, title, profile, parent, engine, status, ago): Thread) -> InboxRow {
    let runs = matches!(
        status,
        Some(InboxStatus::Working | InboxStatus::Background | InboxStatus::NeedsInput)
    );
    let (runtime, provider) = match engine {
        "codex" => ("codex", "openai"),
        "gemini" => ("antigravity", "gemini"),
        _ => ("claude-cli", "anthropic"),
    };
    let mut row = crate::workspace::fixtures::row(id, title, profile, InboxState::Working, 0);
    row.status = status;
    row.last_activity_at = NOW - ago * MINUTE;
    row.working_since = runs.then_some(NOW - ago * MINUTE);
    row.parent_thread_id = parent.map(Into::into);
    row.engines = vec![InboxEngine {
        runtime_id: runtime.into(),
        provider: Some(provider.into()),
        model: None,
    }];
    row
}

fn saved(id: &str, label: &str) -> SavedEnvironment {
    SavedEnvironment {
        environment_id: id.into(),
        label: label.into(),
        routes: vec![Route {
            kind: RouteKind::Tailnet,
            url: format!("https://{}.tail0000.ts.net", label.replace(' ', "-")),
            remote_port: None,
            learned: false,
        }],
        legacy_token: false,
    }
}

/// `cpu` 0..=1 now, after two minutes that led up to it.
fn load(s: &mut State, key: &str, cores: u32, cpu: f32, memory: (f64, f64), disk: (f64, f64)) {
    let strip: Vec<f32> = (0..STRIP)
        .map(|i| {
            let t = i as f32 / (STRIP - 1) as f32;
            let swell = (t * 9.).sin() * 0.5 + (t * 23.).sin() * 0.3 + (t * 51.).sin() * 0.2;
            let lift = t * t * (3. - 2. * t);
            (cpu * (0.45 + 0.55 * lift) + swell * 0.10 * (0.3 + cpu)).clamp(0.01, 1.)
        })
        .collect();
    let now = EnvironmentResources {
        cpu_count: cores,
        load_1m: f64::from(cpu) * f64::from(cores),
        memory_total_bytes: (memory.1 * GIB) as u64,
        memory_available_bytes: ((memory.1 - memory.0) * GIB) as u64,
        active_turns: 0,
        cpu_usage: Some(f64::from(cpu)),
        disk_total_bytes: (disk.1 * GB) as u64,
        disk_available_bytes: ((disk.1 - disk.0) * GB) as u64,
        cpu_temperature_c: Some(f64::from(40. + 46. * cpu)),
    };
    computer::fixture(s, key, now, &strip, &[]);
}

/// Who is at work: the garden's own day, on this computer and on fedora.
fn threads(s: &mut State) {
    use InboxStatus::{Background, Done, Failed, NeedsInput, Working};
    let here: Vec<Thread> = vec![
        (
            "zlo-map",
            "Mission control map",
            "zlo",
            None,
            "claude",
            Some(Background),
            26,
        ),
        (
            "zlo-layout",
            "Map layout engine",
            "zlo",
            Some("zlo-map"),
            "claude",
            Some(Working),
            7,
        ),
        (
            "zlo-feed",
            "Live event feed",
            "zlo",
            Some("zlo-map"),
            "codex",
            Some(Working),
            7,
        ),
        (
            "zlo-build",
            "Choose the release build",
            "zlo",
            None,
            "claude",
            Some(NeedsInput),
            14,
        ),
        (
            "mob-push",
            "Push notifications",
            "mobile",
            None,
            "gemini",
            Some(Working),
            7,
        ),
        (
            "thesis-ch3",
            "Chapter 3 draft",
            "thesis",
            None,
            "claude",
            Some(Done),
            5,
        ),
        (
            "club-page",
            "Spring launch page",
            "club",
            None,
            "claude",
            None,
            48,
        ),
    ];
    s.workspace.inbox.list.rows = here.into_iter().map(row).collect();
    let there: Vec<Thread> = vec![
        (
            "res-backtest",
            "Backtest 12 months",
            "research",
            None,
            "codex",
            Some(NeedsInput),
            96,
        ),
        (
            "res-coverage",
            "Check coverage",
            "research",
            None,
            "claude",
            Some(Working),
            7,
        ),
        (
            "club-drafts",
            "Draft 12 first emails",
            "club",
            None,
            "claude",
            Some(Working),
            7,
        ),
        (
            "fed-fuzz",
            "Run the nightly fuzz targets",
            "homelab",
            None,
            "codex",
            Some(Failed),
            190,
        ),
    ];
    let mut fedora = Peer::fixture(Computer::remote(FEDORA, "fedora"), PeerConn::Ready);
    fedora.inbox = Some(InboxListResponse {
        rows: there.into_iter().map(row).collect(),
        ..Default::default()
    });
    s.remote.peers.insert_fixture(fedora);
    s.remote.peers.insert_fixture(Peer::fixture(
        Computer::remote(MINI, "Mac mini"),
        PeerConn::Asleep,
    ));
    s.remote.registry.environments = vec![saved(FEDORA, "fedora"), saved(MINI, "Mac mini")];
}

/// A working day with the column docked on `place`.
pub fn day(s: &mut State, place: Place) {
    let mut map = day_busy();
    let fedora = MapEnvironment {
        environment_id: FEDORA.into(),
        label: "fedora".into(),
        reachable: true,
    };
    for profile in &mut map.profiles {
        for project in &mut profile.projects {
            for task in &mut project.tasks {
                if ["res-backtest", "res-coverage", "club-drafts"].contains(&&*task.thread_id) {
                    task.runs_on = Some(fedora.clone());
                }
                if task.thread_id == "club-mobile" {
                    task.outcome = Some(
                        "All six portraits fit at 360 px. The preview is up at https://spring.techclub.dev/preview."
                            .into(),
                    );
                }
                if task.thread_id == "mob-pair" {
                    task.outcome = Some(
                        "Pairing works both ways on two phones, as https://developer.android.com/training/articles/keystore asks."
                            .into(),
                    );
                }
            }
        }
    }
    scene(s, map);
    #[cfg(not(test))]
    crate::system::set_this_computer_label("MacBook Pro");
    threads(s);
    load(s, THIS_MAC, 10, 0.14, (17.1, 32.), (865., 993.));
    load(s, FEDORA, 20, 0.86, (14.7, 30.6), (128., 2000.));
    routines(s);
    let desk = &mut s.mission.desk;
    desk.browser.servers = Some(vec![
        Server {
            port: 5173,
            folder: "techclub-site".into(),
        },
        Server {
            port: 3000,
            folder: "verpin".into(),
        },
    ]);
    desk.browser.recent = vec!["https://docs.rs/wgpu/latest/wgpu/struct.Device.html".into()];
    dock(s, place);
    logos(s);
}

/// Have the engines' marks ready for the first frame, in this palette.
pub fn logos(s: &State) {
    const ALL: [&str; 6] = [
        "anthropic",
        "openai",
        "gemini",
        "claude_cli",
        "codex",
        "zai",
    ];
    let ink = Some(super::parts::engine_ink(s));
    for size in [15., 16.] {
        crate::design::brands::preload_in(s, &ALL, size, ink);
    }
}

/// Dock the column on `place`.
pub fn dock(s: &mut State, place: Place) {
    s.prefs.mission_place = place.id().into();
    s.prefs.sidebar_hidden = false;
    s.workspace.sidebar = crate::workspace::sidebar_pane(&s.prefs);
    s.mission.size[0] -= s.workspace.sidebar.width();
    s.mission.rig.still();
}

fn at(ms: i64) -> DateTime<Utc> {
    DateTime::from_timestamp_millis(ms).unwrap_or_default()
}

fn decoded<T: serde::de::DeserializeOwned>(value: serde_json::Value) -> Vec<T> {
    serde_json::from_value(value).unwrap_or_else(|e| {
        tracing::warn!(error = %e, "desk fixture does not decode");
        Vec::new()
    })
}

/// `mission-morning`: nothing goes on. What came of the last days' work, and
/// what runs next.
pub fn morning(s: &mut State) {
    crate::mission::nova_fixtures::rest_next(s);
    settled(s);
    dock(s, Place::Activity);
}

/// `mission-ahead`: the days that came up in the work of several profiles.
/// The fixture's now is a Wednesday.
pub fn ahead(s: &mut State) {
    for (profile, id, day, what, thread) in [
        (
            "thesis",
            "d-ch",
            "2025-12-22",
            "Chapter 3 to the supervisor",
            Some("thesis-ch3"),
        ),
        ("finance", "d-tax", "2026-01-15", "Tax return due", None),
        (
            "club",
            "d-party",
            "2025-12-18",
            "Sponsors' evening, 18:30",
            Some("club-page"),
        ),
        (
            "research",
            "d-talk",
            "2026-03-03",
            "Talk at the grid workshop",
            None,
        ),
        (
            "finance",
            "d-over",
            "2025-12-16",
            "Over since yesterday",
            None,
        ),
    ] {
        let mut profiles = s.mission.store.map.profiles.iter_mut();
        if let Some(of) = profiles.find(|p| p.profile_id == profile) {
            of.dates.push(MissionDate {
                date_id: id.into(),
                day: day.into(),
                what: what.into(),
                thread_id: thread.map(str::to_string),
            });
        }
    }
}

/// What was put away on the fixture's first computer.
pub fn settled(s: &mut State) {
    let mut rows = crate::mission::demo::ledger_page(None, "").rows;
    rows.truncate(12);
    let settled = &mut s.mission.desk.lately.settled;
    settled.insert(THIS_MAC.into(), rows);
}

/// What the fixture's two computers run by themselves.
pub fn routines(s: &mut State) {
    let schedule = |id: &str, title: &str, spec, next: i64, last: i64, thread: &str| {
        json!({
            "id": id, "title": title, "prompt": "", "schedule": spec, "enabled": true,
            "threadId": thread, "nextRunAt": NOW + next, "lastRunAt": NOW - last,
            "lastRunThreadId": thread
        })
    };
    let daily = |time: &str| json!({"type": "fixed_time", "timeOfDay": time});
    let here = List {
        schedules: decoded(json!([
            schedule(
                "s-mail",
                "Sum up my mail",
                daily("08:00"),
                11 * HOUR + 27 * MINUTE,
                12 * HOUR + 33 * MINUTE,
                "x-mail"
            ),
            schedule(
                "s-flats",
                "Zurich flats",
                json!({"type": "interval", "everyMs": 2 * HOUR}),
                35 * MINUTE,
                85 * MINUTE,
                "x-flats"
            ),
        ])),
        automations: decoded(json!([
            {
                "automation_id": "a-audit", "name": "Check dependencies for known holes",
                "source": {"type": "schedule", "cron": "0 9 * * 1", "timezone": "Europe/Zurich"},
                "state": "active", "next_run_at": at(NOW + 4 * 24 * HOUR + 12 * HOUR + 27 * MINUTE),
                "recent_runs": [{"status": "error", "submitted_at": at(NOW - 2 * 24 * HOUR), "thread_id": "x-audit"}]
            },
            {
                "automation_id": "a-club", "name": "Post the club\u{2019}s week",
                "source": {"type": "schedule", "cron": "0 18 * * 0", "timezone": "Europe/Zurich"},
                "state": "paused", "recent_runs": []
            }
        ])),
        read: true,
        ..List::default()
    };
    let there = List {
        schedules: decoded(json!([schedule(
            "s-fuzz",
            "Nightly fuzz targets",
            daily("02:00"),
            5 * HOUR + 27 * MINUTE,
            18 * HOUR,
            "fed-fuzz"
        )])),
        read: true,
        ..List::default()
    };
    let lists = &mut s.mission.desk.routines.lists;
    lists.insert(THIS_MAC.into(), here);
    lists.insert(FEDORA.into(), there);
}

fn notifications(s: &mut State) {
    let one = |id: &str, kind: &str, thread: &str, ago: i64, read: bool| {
        json!({
            "id": id, "kind": kind,
            "severity": if kind == "run_failed" { "error" } else { "info" },
            "action": {"kind": "open_thread", "thread_id": thread},
            "thread_id": thread, "turn_run_id": null,
            "created_at": at(NOW - ago * MINUTE), "updated_at": at(NOW - ago * MINUTE),
            "read_at": read.then(|| at(NOW)), "resolved_at": null
        })
    };
    let here: Vec<ProductNotification> = decoded(json!([
        one("n1", "run_completed", "thesis-ch3", 5, false),
        one("n2", "authentication_required", "mob-push", 31, false),
        one("n3", "run_completed", "club-page", 48, true),
        one("n4", "run_completed", "zlo-build", 60 * 26, true),
    ]));
    let there: Vec<ProductNotification> = decoded(json!([
        one("f1", "approval_required", "res-backtest", 3, false),
        one("f2", "run_failed", "fed-fuzz", 190, false),
    ]));
    s.pages.notifications.items = here;
    s.pages.notifications.loaded = true;
    let rows = s.workspace.inbox.list.rows.clone();
    crate::titles::set_rows(s, &rows);
    s.remote.peers.notify_fixture(FEDORA, there);
    s.workspace.unread = 4;
}

fn usage(s: &mut State) {
    crate::pages::usage::fixture_limits(s);
    // Its times are the present ones: set them by the fixtures' clock.
    let off = NOW - Utc::now().timestamp_millis();
    if let Some(report) = &mut s.pages.usage.report {
        for window in report.providers.iter_mut().flat_map(|p| &mut p.windows) {
            window.resets_at = window.resets_at.map(|at| at + off);
        }
    }
}

/// The bell, open over Activity.
pub fn bell(s: &mut State) {
    day(s, Place::Activity);
    notifications(s);
    s.mission.desk.over = Some(Over::Bell);
}

/// The plans' limits, open over Activity.
pub fn limits(s: &mut State) {
    day(s, Place::Activity);
    usage(s);
    s.mission.desk.over = Some(Over::Usage);
}

/// `place` on a first day: one computer, nothing asked of it yet.
pub fn bare(s: &mut State, place: Place) {
    scene(s, empty());
    #[cfg(not(test))]
    crate::system::set_this_computer_label("MacBook Pro");
    s.workspace.inbox.list.rows.clear();
    s.remote.registry.environments.clear();
    if place == Place::Routines {
        let read = List {
            read: true,
            ..List::default()
        };
        s.mission.desk.routines.lists.insert(THIS_MAC.into(), read);
    }
    dock(s, place);
}

/// The working day with every other computer out of reach.
pub fn alone(s: &mut State, place: Place) {
    day(s, place);
    s.remote.peers.insert_fixture(Peer::fixture(
        Computer::remote(FEDORA, "fedora"),
        PeerConn::Failed("fedora did not answer. It may be off, or on another network.".into()),
    ));
    s.mission.desk.routines.lists.remove(FEDORA);
    for profile in &mut s.mission.store.map.profiles {
        for project in &mut profile.projects {
            for task in &mut project.tasks {
                if let Some(env) = &mut task.runs_on {
                    env.reachable = false;
                }
            }
        }
    }
}

/// The working day with the column at `width`, as a drag of its edge leaves
/// it.
pub fn wide(s: &mut State, place: Place, width: f32) {
    day(s, place);
    s.mission.size[0] += s.workspace.sidebar.width();
    s.prefs.sidebar_width = width;
    s.prefs.ui_font_size = 17.;
    dock(s, place);
}

/// A page open in the column.
pub fn page(s: &mut State) {
    day(s, Place::Browser);
    let url = "https://spring.techclub.dev/preview";
    let browser = &mut s.mission.desk.browser;
    browser.page = Some(url.into());
    browser.input.replace_text(url);
}
