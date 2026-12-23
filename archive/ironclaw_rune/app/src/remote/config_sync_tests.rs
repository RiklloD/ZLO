use std::time::Duration;

use zlo_client::environment_access::ENVIRONMENT_PROTOCOL_VERSION;
use zlo_client::environments::{Active, Route, SavedEnvironment};

use super::*;
use crate::jobs::harness::Pump;
use crate::onboarding::gateway::Computer;
use crate::remote::peers::{self, PeerConn};
use crate::remote::{config_sync, connect};
use crate::test_gateway::{Answer, Gateway};

const INBOX: &str = r#"{"rows":[],"profiles":[],"last_used_profile_id":null}"#;
const SESSION: &str = r#"{"tenant_id":"t","user_id":"u"}"#;

fn descriptor_json(id: &str, label: &str) -> String {
    serde_json::json!({
        "environment_id": id,
        "label": label,
        "server_version": "0.41.0",
        "protocol_version": ENVIRONMENT_PROTOCOL_VERSION,
        "pairing": ["one_time_code"],
        "tailnet_url": null,
        "addresses": [],
        "peer_links": false
    })
    .to_string()
}

fn manifest(id: &str, config: &str, prompts: &str) -> Answer {
    Answer::ok(
        serde_json::json!({
            "schema_version": 1,
            "environment_id": id,
            "os": "macos",
            "domains": {
                "config": {"hash": config, "item_count": 1},
                "prompts": {"hash": prompts, "item_count": 1}
            }
        })
        .to_string(),
    )
}

fn export() -> Answer {
    Answer::ok(
        serde_json::json!({
            "outcome": "exported",
            "schema_version": 1,
            "source_environment_id": "mac",
            "source_os": "macos",
            "generated_at": "2026-11-26T00:00:00Z",
            "domains": {
                "prompts": {"kind": "prompts", "hash": "p1", "system_md": "Be brief."}
            }
        })
        .to_string(),
    )
}

fn applied(restart: &[&str]) -> Answer {
    Answer::ok(
        serde_json::json!({
            "outcome": "completed",
            "schema_version": 1,
            "target_environment_id": "env-b",
            "domains": {
                "prompts": {"status": "applied", "applied_count": 1, "skipped_count": 0}
            },
            "restart_required": restart
        })
        .to_string(),
    )
}

/// `focused` has the focus on gateway A; Box B is a ready peer on gateway B.
pub(in crate::remote) fn two_computers(focused: Computer) -> (State, Pump, Gateway, Gateway) {
    let gw_a = Gateway::start(vec![Answer::ok(INBOX)]);
    let gw_b = Gateway::start(vec![
        Answer::ok(descriptor_json("env-b", "Box B")),
        Answer::ok(SESSION),
        Answer::ok(INBOX),
    ]);
    let mut s = crate::chat::fixtures::test_state();
    s.fixture = false;
    s.workspace.window_active = true;
    let mut pump = Pump::install(&mut s);
    s.remote.registry.run_local_backend = false;
    s.remote.registry.upsert(SavedEnvironment {
        environment_id: "env-b".into(),
        label: "Box B".into(),
        routes: vec![Route::for_origin(&gw_b.base_url)],
        legacy_token: false,
    });
    s.remote.tokens.set("env-b", "tok-b").expect("token b");
    s.remote.registry.active = match &focused {
        Computer::ThisMac => Active::ThisMac,
        other => Active::Environment(other.key()),
    };
    connect::adopt(&mut s, focused, None);
    s.rt.backend = Some(gw_a.backend());
    s.session = serde_json::from_str(SESSION).ok();
    s.conn = Conn::Ready;
    peers::sync(&mut s);
    assert!(pump.until(&mut s, Duration::from_secs(5), |s| {
        peers::get(s, "env-b").is_some_and(|p| p.conn == PeerConn::Ready)
    }));
    (s, pump, gw_a, gw_b)
}

pub(in crate::remote) fn settle(s: &mut State, pump: &mut Pump) {
    pump.run_for(s, Duration::from_millis(400));
}

fn text(s: &State) -> String {
    config_sync::line(s, "env-b", "Box B")
        .map(|l| l.text)
        .unwrap_or_default()
}

#[test]
fn a_connected_computer_gets_what_differs_once_and_says_what_is_left() {
    let (mut s, mut pump, gw_a, gw_b) = two_computers(Computer::ThisMac);
    gw_a.route("/config-sync/manifest", manifest("mac", "c1", "p1"));
    gw_a.route("/config-sync/export", export());
    gw_a.route("/config-sync/apply", applied(&[]));
    gw_b.route("/config-sync/manifest", manifest("env-b", "c1", "p0"));
    gw_b.route("/config-sync/export", export());
    gw_b.route("/config-sync/apply", applied(&["budget"]));

    config_sync::sync(&mut s);
    assert_eq!(text(&s), "Syncing settings with Box B…");
    settle(&mut s, &mut pump);
    // Both ways: each side read once and written once (the box's later
    // changes come back after the Mac's reached it).
    assert_eq!(gw_a.requests_to("/config-sync/export"), 1);
    assert_eq!(gw_b.requests_to("/config-sync/apply"), 1);
    assert_eq!(gw_b.requests_to("/config-sync/export"), 1);
    assert_eq!(gw_a.requests_to("/config-sync/apply"), 1);
    assert_eq!(
        text(&s),
        "Settings synced. Restart ZLO's backend on Box B to finish (budget)"
    );

    // Nothing is due: the poll's call sends nothing.
    config_sync::sync(&mut s);
    settle(&mut s, &mut pump);
    assert_eq!(gw_b.requests_to("/config-sync/manifest"), 1);

    // "Sync now" checks again; it matches now and the restart note stays.
    gw_b.route("/config-sync/manifest", manifest("env-b", "c1", "p1"));
    config_sync::sync_now(&mut s, "env-b");
    settle(&mut s, &mut pump);
    assert_eq!(gw_b.requests_to("/config-sync/manifest"), 2);
    assert_eq!(gw_b.requests_to("/config-sync/apply"), 1);
    assert_eq!(
        text(&s),
        "Settings synced. Restart ZLO's backend on Box B to finish (budget)"
    );
}

#[test]
fn profiles_that_arrive_show_in_the_pickers_at_once() {
    let (mut s, mut pump, gw_a, gw_b) = two_computers(Computer::ThisMac);
    let manifest = |id: &str, hash: &str| {
        Answer::ok(
            serde_json::json!({"schema_version": 1, "environment_id": id, "os": "linux",
                "domains": {"profiles": {"hash": hash, "item_count": 1}}})
            .to_string(),
        )
    };
    let wrote = Answer::ok(
        serde_json::json!({"outcome": "completed", "schema_version": 1,
            "target_environment_id": "mac", "restart_required": [],
            "domains": {"profiles": {"status": "applied", "applied_count": 19, "skipped_count": 0}}})
        .to_string(),
    );
    gw_a.route("/config-sync/manifest", manifest("mac", "p0"));
    gw_a.route("/config-sync/export", export());
    gw_a.route("/config-sync/apply", wrote);
    gw_a.route("/inbox", Answer::ok(INBOX));
    gw_b.route("/config-sync/manifest", manifest("env-b", "p1"));
    gw_b.route("/config-sync/export", export());
    gw_b.route("/config-sync/apply", applied(&[]));
    let before = gw_a.requests_to("/inbox");

    config_sync::sync(&mut s);
    settle(&mut s, &mut pump);
    assert_eq!(gw_a.requests_to("/inbox"), before + 1);
}

#[test]
fn matching_computers_exchange_two_reads_and_nothing_else() {
    let (mut s, mut pump, gw_a, gw_b) = two_computers(Computer::ThisMac);
    gw_a.route("/config-sync/manifest", manifest("mac", "c1", "p1"));
    gw_b.route("/config-sync/manifest", manifest("env-b", "c1", "p1"));
    config_sync::sync(&mut s);
    settle(&mut s, &mut pump);
    assert_eq!(gw_a.requests_to("/config-sync/manifest"), 1);
    assert_eq!(gw_b.requests_to("/config-sync/manifest"), 1);
    assert_eq!(gw_a.requests_to("/config-sync/export"), 0);
    assert_eq!(gw_b.requests_to("/config-sync/apply"), 0);
    let line = config_sync::line(&s, "env-b", "Box B").expect("line");
    assert_eq!(
        line.text,
        "In sync with Box B. Sign in to coding CLIs and plugins, and connect channels, on each computer"
    );
    assert_eq!(line.tone, config_sync::Tone::Good);

    // Leaving a page too soon after a check does not ask again; the
    // window coming back later does.
    s.page = crate::state::Page::Notifications;
    config_sync::sync(&mut s);
    settle(&mut s, &mut pump);
    assert_eq!(gw_b.requests_to("/config-sync/manifest"), 1);
    if let Some(row) = s.remote.config_sync.rows.get_mut("env-b") {
        row.checked_at = Instant::now().checked_sub(Duration::from_secs(120));
    }
    config_sync::window_active(&mut s);
    config_sync::sync(&mut s);
    settle(&mut s, &mut pump);
    assert_eq!(gw_b.requests_to("/config-sync/manifest"), 2);
}

#[test]
fn an_older_backend_is_named_and_a_switched_off_computer_is_left_alone() {
    let (mut s, mut pump, gw_a, gw_b) = two_computers(Computer::ThisMac);
    gw_a.route("/config-sync/manifest", manifest("mac", "c1", "p1"));
    // Box B has no such routes (404).
    config_sync::sync(&mut s);
    settle(&mut s, &mut pump);
    assert_eq!(text(&s), "Update ZLO on Box B to sync settings");
    assert_eq!(gw_a.requests_to("/config-sync/export"), 0);

    let before = gw_b.requests_to("/config-sync/manifest");
    config_sync::set_enabled(&mut s, "env-b", false);
    config_sync::sync_now(&mut s, "env-b");
    settle(&mut s, &mut pump);
    assert_eq!(gw_b.requests_to("/config-sync/manifest"), before);
    let line = config_sync::line(&s, "env-b", "Box B").expect("line");
    assert_eq!(line.text, "Settings sync with Box B is off");
    assert!(!line.on && !line.can_sync);

    // Back on: it is checked at once.
    config_sync::set_enabled(&mut s, "env-b", true);
    settle(&mut s, &mut pump);
    assert_eq!(gw_b.requests_to("/config-sync/manifest"), before + 1);
}

#[test]
fn nothing_is_sent_between_two_other_computers() {
    let (mut s, mut pump, gw_a, gw_b) = two_computers(Computer::remote("env-a", "Box A"));
    gw_a.route("/config-sync/manifest", manifest("env-a", "c1", "p1"));
    gw_b.route("/config-sync/manifest", manifest("env-b", "c0", "p0"));
    config_sync::sync(&mut s);
    config_sync::sync_now(&mut s, "env-b");
    settle(&mut s, &mut pump);
    assert_eq!(gw_a.requests_to("/config-sync/manifest"), 0);
    assert_eq!(gw_b.requests_to("/config-sync/manifest"), 0);
}

#[test]
fn the_main_computer_is_read_on_the_computers_page_chosen_here_and_named_on_a_mirror_pair() {
    let (mut s, mut pump, gw_a, gw_b) = two_computers(Computer::ThisMac);
    let with_main = |id: &str, main: Option<&str>, set_at: i64| {
        Answer::ok(
            serde_json::json!({"schema_version": 1, "environment_id": id, "os": "macos",
                "domains": {"config": {"hash": "c1", "item_count": 1}},
                "primary": {"environment_id": main, "set_at": set_at}})
            .to_string(),
        )
    };
    gw_a.route("/config-sync/manifest", with_main("mac", None, 0));
    gw_b.route("/config-sync/manifest", with_main("env-b", None, 0));
    gw_a.route("/config-sync/apply", applied(&[]));
    gw_b.route("/config-sync/apply", applied(&[]));
    config_sync::sync(&mut s);
    settle(&mut s, &mut pump);
    // Not on the Computers page: not read.
    assert!(s.remote.config_sync.main.here.is_none());

    s.page = crate::state::Page::Computers;
    config_sync::sync(&mut s);
    settle(&mut s, &mut pump);
    assert_eq!(s.remote.config_sync.main.here.as_deref(), Some("mac"));
    assert_eq!(config_sync::main_id(&s), None);

    // Choosing this computer tells its backend, then Box B at once.
    let applies = gw_b.requests_to("/config-sync/apply");
    // This computer's backend keeps it, as a real one does.
    gw_a.route("/config-sync/manifest", with_main("mac", Some("mac"), 99));
    config_sync::choose_main(&mut s, Some("mac".into()));
    settle(&mut s, &mut pump);
    assert_eq!(config_sync::main_id(&s), Some("mac"));
    assert_eq!(gw_a.requests_to("/config-sync/apply"), 1);
    // Box B still says none: the pass hands the choice on.
    assert!(gw_b.requests_to("/config-sync/apply") > applies);

    // A main computer that is neither end: the pass carries nothing, and
    // the line says why.
    gw_a.route("/config-sync/manifest", with_main("mac", Some("env-c"), 50));
    gw_b.route(
        "/config-sync/manifest",
        with_main("env-b", Some("env-c"), 50),
    );
    let exports = gw_a.requests_to("/config-sync/export");
    config_sync::sync_now(&mut s, "env-b");
    settle(&mut s, &mut pump);
    assert_eq!(gw_a.requests_to("/config-sync/export"), exports);
    assert_eq!(
        text(&s),
        "Box B and this computer each sync with the main computer, a computer not saved here"
    );
}

#[test]
fn a_reply_for_a_computer_that_went_away_is_dropped() {
    let (mut s, mut pump, gw_a, gw_b) = two_computers(Computer::ThisMac);
    gw_a.route("/config-sync/manifest", manifest("mac", "c1", "p1"));
    gw_b.route(
        "/config-sync/manifest",
        manifest("env-b", "c1", "p1").after(Duration::from_millis(200)),
    );
    config_sync::sync(&mut s);
    // Sync is turned off while the pass is in flight.
    config_sync::set_enabled(&mut s, "env-b", false);
    settle(&mut s, &mut pump);
    assert!(s.remote.config_sync.rows.is_empty());
}

fn memory_manifest(id: &str, memory: &str) -> Answer {
    Answer::ok(
        serde_json::json!({
            "schema_version": 1,
            "environment_id": id,
            "os": "linux",
            "domains": {
                "memory": {"hash": memory, "item_count": 1},
                "a_domain_from_a_newer_backend": {"hash": "x", "item_count": 0}
            }
        })
        .to_string(),
    )
}

fn memory_page(id: &str) -> Answer {
    Answer::ok(
        serde_json::json!({
            "outcome": "exported",
            "schema_version": 1,
            "source_environment_id": id,
            "source_os": "macos",
            "generated_at": "2026-11-26T00:00:00Z",
            "domains": {
                "memory": {"hash": "m", "items": [{"key": "MEMORY.md", "hash": "h"}]}
            }
        })
        .to_string(),
    )
}

fn memory_applied(count: u64) -> Answer {
    Answer::ok(
        serde_json::json!({
            "outcome": "completed",
            "schema_version": 1,
            "target_environment_id": "x",
            "domains": {
                "memory": {"status": if count > 0 { "applied" } else { "skipped_unchanged" },
                           "applied_count": count, "skipped_count": 0}
            }
        })
        .to_string(),
    )
}

#[test]
fn memory_goes_there_and_comes_back_and_a_settled_difference_is_not_carried_again() {
    let (mut s, mut pump, gw_a, gw_b) = two_computers(Computer::ThisMac);
    gw_a.route("/config-sync/manifest", memory_manifest("mac", "m1"));
    gw_b.route("/config-sync/manifest", memory_manifest("env-b", "m2"));
    for gw in [&gw_a, &gw_b] {
        gw.route("/config-sync/export", memory_page("x"));
        gw.route("/config-sync/apply", memory_applied(0));
    }
    config_sync::sync(&mut s);
    settle(&mut s, &mut pump);
    // Leg 1 reads receiver B's index, then A's page, then B's apply. Leg 2
    // reuses A's index from leg 1, so A gets only one export call.
    assert_eq!(gw_a.requests_to("/config-sync/export"), 1);
    assert_eq!(gw_b.requests_to("/config-sync/export"), 2);
    assert_eq!(gw_b.requests_to("/config-sync/apply"), 1);
    assert_eq!(gw_a.requests_to("/config-sync/apply"), 1);
    assert_eq!(
        text(&s),
        "In sync with Box B. Sign in to coding CLIs and plugins, and connect channels, on each computer"
    );

    // Nothing was written and the hashes still differ (one side keeps a
    // document the other removed): the next check reads the two manifests
    // and carries nothing.
    if let Some(row) = s.remote.config_sync.rows.get_mut("env-b") {
        row.due = true;
    }
    config_sync::sync(&mut s);
    settle(&mut s, &mut pump);
    assert_eq!(gw_b.requests_to("/config-sync/manifest"), 2);
    assert_eq!(gw_a.requests_to("/config-sync/export"), 1);
    assert_eq!(gw_b.requests_to("/config-sync/apply"), 1);

    // "Sync now" compares everything again.
    config_sync::sync_now(&mut s, "env-b");
    settle(&mut s, &mut pump);
    assert_eq!(gw_b.requests_to("/config-sync/apply"), 2);
}

#[test]
fn a_pass_on_a_replaced_connection_is_stopped_and_its_reply_dropped() {
    let (mut s, mut pump, gw_a, gw_b) = two_computers(Computer::ThisMac);
    gw_a.route("/config-sync/manifest", manifest("mac", "c1", "p1"));
    gw_b.route(
        "/config-sync/manifest",
        manifest("env-b", "c1", "p1").after(Duration::from_millis(250)),
    );
    config_sync::sync(&mut s);
    let first = s.remote.config_sync.rows["env-b"].running;
    assert!(first.is_some());
    // This Mac's connection is replaced under the same name while the
    // pass is in flight.
    s.remote.tag.generation = crate::jobs::Generation::unique();
    config_sync::sync(&mut s);
    let row = &s.remote.config_sync.rows["env-b"];
    assert_ne!(row.running, first, "a new pass on the new connection");
    assert!(row.running.is_some());
    settle(&mut s, &mut pump);
    pump.run_for(&mut s, Duration::from_millis(400));
    // Only the new pass's reply was taken.
    assert_eq!(
        text(&s),
        "In sync with Box B. Sign in to coding CLIs and plugins, and connect channels, on each computer"
    );
    assert!(s.remote.config_sync.rows["env-b"].running.is_none());
}

#[test]
fn a_removal_names_the_computers_it_reaches() {
    let mut s = crate::chat::fixtures::test_state();
    assert_eq!(removed_there_too(&s), None, "no other computer");
    crate::pages::computers::fixtures::synced(&mut s, false);
    assert_eq!(
        removed_there_too(&s).as_deref(),
        Some("It goes from Studio too, which keeps a copy.")
    );
    // Working on Studio, it goes from this computer.
    let studio = saved_named(&s, "Studio");
    s.onboarding.computer = Computer::remote(&studio, "Studio");
    let here = crate::system::this_computer_label();
    assert_eq!(
        removed_there_too(&s),
        Some(format!("It goes from {here} too, which keeps a copy."))
    );
    s.prefs.config_sync_off.push(studio);
    assert_eq!(removed_there_too(&s), None, "sync with it is off");
}

/// Several things to say: the line names the first, and all of them can be
/// read. One alone is said in full.
#[test]
fn every_note_of_a_pass_can_be_read() {
    let mut s = crate::chat::fixtures::test_state();
    s.fixture = true;
    crate::pages::computers::fixtures::synced_with_notes(&mut s);
    let studio = saved_named(&s, "Studio");
    let said = config_sync::line(&s, &studio, "Studio").expect("line");
    assert!(said.text.ends_with("(and 2 more)"), "{}", said.text);
    assert_eq!(said.notes.len(), 3);
    assert!(said.notes[2].contains("Morning digest"));
    if let Some(row) = s.remote.config_sync.rows.get_mut(&studio)
        && let Phase::Synced(report) = &mut row.phase
    {
        report.warnings.truncate(1);
    }
    let said = config_sync::line(&s, &studio, "Studio").expect("line");
    assert!(said.notes.is_empty() && said.text.contains("GitHub"));
}

fn saved_named(s: &State, label: &str) -> String {
    crate::remote::saved(s)
        .iter()
        .find(|env| env.label == label)
        .map(|env| env.environment_id.clone())
        .expect("saved")
}
