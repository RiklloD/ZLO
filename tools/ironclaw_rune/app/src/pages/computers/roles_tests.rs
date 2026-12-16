use chrono::Utc;
use zlo_client::environment_access::{DevicePairedBy, DeviceScope, DeviceSummary, PeerLinkAccess};
use zlo_client::environments::{Route, RouteKind, SavedEnvironment};
use zlo_client::os_words::{THIS_COMPUTER, THIS_COMPUTER_UPPER};
use zlo_client::peer::PeerLinkSummary;
use zlo_client::peer_link_pair::{Blocker, BothWays, LinkState};

use super::*;
use crate::onboarding::gateway::Computer;
use crate::pages::computers::qr::{arm_revoke, cancel_revoke, confirm_revoke};
use crate::pages::computers::sync::{agent_model, operator_hints};
use crate::remote::agent_links::{Phase, set_phase_for_test};
use crate::remote::peers::{Peer, PeerConn};
use crate::state::State;

fn device(id: &str, label: &str, os: &str, peer_link: Option<PeerLinkAccess>) -> DeviceSummary {
    DeviceSummary {
        device_id: id.into(),
        label: label.into(),
        os: os.into(),
        app_version: "1.0.0".into(),
        paired_by: DevicePairedBy::TailnetIdentity,
        created_at: Utc::now(),
        last_seen_at: None,
        revoked_at: None,
        current: false,
        scopes: DeviceScope::all(),
        peer_link,
        expires_at: None,
        environment_id: peer_link.map(|_| "env-b".to_string()),
    }
}

fn state() -> State {
    let mut s = crate::chat::fixtures::test_state();
    s.fixture = true;
    s.remote.peers.insert_fixture(Peer::fixture(
        Computer::remote("env-b", "fedora"),
        PeerConn::Ready,
    ));
    s
}

fn checked(s: &mut State, out: LinkState, back: LinkState) {
    set_phase_for_test(
        s,
        "env-b",
        Phase::Done(BothWays {
            here_to_there: out,
            there_to_here: back,
        }),
    );
}

/// The bug report: two "fedora" rows, one the desktop app and one the
/// agent link, read the same. Each now wears its own badge and sentence.
#[test]
fn two_fedora_devices_say_what_each_one_is() {
    let app = DeviceRole::of(&device("d1", "fedora", "linux", None));
    let agent = DeviceRole::of(&device(
        "d2",
        "fedora",
        "linux",
        Some(PeerLinkAccess::Operate),
    ));
    let phone = DeviceRole::of(&device("d3", "Pixel", "Android", None));
    let iphone = DeviceRole::of(&device("d4", "iPhone", "iOS", None));

    assert_eq!(app.badge(), "Desktop app");
    assert_eq!(agent.badge(), "Agent link · Supervised");
    assert_eq!(phone.badge(), "Mobile app");
    assert_eq!(iphone, DeviceRole::Mobile);
    assert_eq!(
        DeviceRole::AgentLink(PeerLinkAccess::Full).badge(),
        "Agent link · Full access"
    );
    assert_eq!(
        DeviceRole::AgentLink(PeerLinkAccess::ReadOnly).badge(),
        "Agent link · Read only"
    );

    assert_eq!(
        agent.subtitle("fedora", "this Mac"),
        "Lets fedora's agents start, message & stop their own threads on this Mac"
    );
    assert_eq!(
        app.subtitle("fedora", "this Mac"),
        "Lets you open & start threads from fedora's ZLO app"
    );
    assert_eq!(
        phone.subtitle("Pixel", "this Mac"),
        "Lets the ZLO phone app on Pixel open & start threads on this Mac"
    );
    assert_ne!(app.badge(), agent.badge());
    assert_ne!(app.subtitle("fedora", "x"), agent.subtitle("fedora", "x"));

    assert_eq!(agent.revoke_label(), "Revoke agent");
    assert_eq!(app.revoke_label(), "Revoke app");
    assert!(
        agent
            .revoke_warning("fedora", "this computer")
            .starts_with("Agents on fedora will stop working on this computer"),
        "{}",
        agent.revoke_warning("fedora", "this computer")
    );
}

/// One press never revokes: it arms. Cancel disarms; only "Confirm
/// revoke" on the armed device revokes.
#[test]
fn revoke_takes_two_presses() {
    let mut s = state();
    arm_revoke(&mut s, "d2");
    assert_eq!(s.remote.page.confirm_revoke.as_deref(), Some("d2"));
    assert_eq!(s.remote.page.revoking, None, "the first press revoked");

    cancel_revoke(&mut s);
    assert_eq!(s.remote.page.confirm_revoke, None);
    assert_eq!(s.remote.page.revoking, None);

    // A confirm for a device that was not armed does nothing.
    confirm_revoke(&mut s, "d2");
    assert_eq!(s.remote.page.revoking, None);
    arm_revoke(&mut s, "d1");
    confirm_revoke(&mut s, "d2");
    assert_eq!(s.remote.page.revoking, None);

    arm_revoke(&mut s, "d2");
    confirm_revoke(&mut s, "d2");
    assert_eq!(s.remote.page.revoking.as_deref(), Some("d2"));
    assert_eq!(s.remote.page.confirm_revoke, None);
}

#[test]
fn direction_pills_and_fix() {
    let kept = |r| dir_status(&LinkState::Kept, r, "fedora", "this Mac");
    assert_eq!(
        kept(Some((PeerLinkAccess::Operate, false))).pill(),
        "✓ Supervised"
    );
    assert_eq!(
        kept(Some((PeerLinkAccess::Full, false))).pill(),
        "✓ Full access"
    );
    assert_eq!(
        kept(Some((PeerLinkAccess::ReadOnly, false))).pill(),
        "✓ Read only"
    );
    assert_eq!(kept(None).pill(), "✓ Linked");
    assert_eq!(
        kept(Some((PeerLinkAccess::Operate, true))).pill(),
        "✗ Revoked"
    );
    // A link made on this pass replaces the revoked one.
    assert_eq!(
        dir_status(
            &LinkState::Linked,
            Some((PeerLinkAccess::Operate, true)),
            "fedora",
            "this Mac"
        ),
        DirStatus::Linked(Some(PeerLinkAccess::Operate))
    );
    let none = dir_status(
        &LinkState::Blocked(Blocker::NotLinked),
        None,
        "fedora",
        "this Mac",
    );
    assert_eq!(none.pill(), "— Not linked");
    let blocked = dir_status(
        &LinkState::Blocked(Blocker::TargetUnreachableAddress),
        None,
        "this computer",
        "fedora",
    );
    // The pill stays short; the reason goes on its own wrapping line.
    assert_eq!(blocked.pill(), "✗ Blocked");
    assert_eq!(
        blocked.reason(),
        Some("turn on Tailscale access on this computer")
    );
    assert_eq!(none.reason(), None);

    let ok = DirStatus::Linked(Some(PeerLinkAccess::Operate));
    assert_eq!(agent_fix(&ok, &ok), None);
    assert_eq!(agent_fix(&ok, &DirStatus::Revoked), Some(AgentFix::Relink));
    assert_eq!(
        agent_fix(&none, &DirStatus::Revoked),
        Some(AgentFix::Relink)
    );
    assert_eq!(agent_fix(&none, &ok), Some(AgentFix::LinkBoth));
    assert_eq!(agent_fix(&ok, &blocked), Some(AgentFix::LinkBoth));
    // The buttons say what pressing grants.
    assert_eq!(AgentFix::Relink.label(), "Re-link agents (Supervised)");
    assert_eq!(AgentFix::LinkBoth.label(), "Link both ways (Supervised)");
}

/// The card reads the link records: an outbound link revoked on fedora
/// shows "✗ Revoked" and offers "Re-link agents"; the inbound link's
/// access comes from fedora's peer-link device here.
#[test]
fn a_revoked_direction_offers_relink_on_the_card() {
    let mut s = state();
    checked(&mut s, LinkState::Kept, LinkState::Kept);
    s.remote.linked.links = Some(Ok(vec![PeerLinkSummary {
        environment_id: "env-b".into(),
        label: "fedora".into(),
        urls: vec![],
        access: PeerLinkAccess::Operate,
        linked_at: Utc::now(),
        expires_at: Utc::now(),
        preference: Default::default(),
        revoked: true,
    }]));
    s.remote.page.devices = Some(Ok(vec![device(
        "d2",
        "fedora",
        "linux",
        Some(PeerLinkAccess::Full),
    )]));

    let m = agent_model(&s, "env-b", "fedora").expect("agents section");
    let [(out_title, out), (back_title, back)] = m.rows.expect("two rows");
    assert_eq!(out_title, format!("{THIS_COMPUTER_UPPER} → fedora"));
    assert_eq!(back_title, format!("fedora → {THIS_COMPUTER_UPPER}"));
    assert_eq!(out.pill(), "✗ Revoked");
    assert_eq!(back.pill(), "✓ Full access");
    assert_eq!(m.fix, Some(AgentFix::Relink));

    // Revoked here too: the inbound row says so.
    if let Some(Ok(list)) = &mut s.remote.page.devices {
        list[0].revoked_at = Some(Utc::now());
    }
    let m = agent_model(&s, "env-b", "fedora").expect("agents section");
    assert_eq!(m.rows.expect("rows")[1].1, DirStatus::Revoked);

    // Not linked at all: "Link both ways", which also clears the decline.
    s.remote.linked.links = Some(Ok(vec![]));
    s.remote.page.devices = Some(Ok(vec![]));
    checked(
        &mut s,
        LinkState::Blocked(Blocker::NotLinked),
        LinkState::Blocked(Blocker::NotLinked),
    );
    let m = agent_model(&s, "env-b", "fedora").expect("agents section");
    assert_eq!(m.fix, Some(AgentFix::LinkBoth));
    s.update_prefs(|p| p.agent_links_declined.push("env-b".into()));
    crate::remote::agent_links::link_now(&mut s, "env-b");
    assert!(!s.prefs.agent_links_declined.iter().any(|d| d == "env-b"));
}

/// The computer's own name follows the OS: never "Mac" on Linux.
#[test]
fn local_computer_words_follow_the_os() {
    assert_eq!(direction_title("This Mac", "fedora"), "This Mac → fedora");
    assert_eq!(
        direction_title("This computer", "fedora"),
        "This computer → fedora"
    );
    assert_eq!(
        devices_heading("this computer"),
        "Paired devices on this computer"
    );
    assert_eq!(
        DeviceRole::AgentLink(PeerLinkAccess::Operate).subtitle("studio", "this computer"),
        "Lets studio's agents start, message & stop their own threads on this computer"
    );
    assert_eq!(
        devices_explainer("fedora"),
        "Apps and agent links allowed to reach fedora."
    );

    let mut s = state();
    checked(&mut s, LinkState::Kept, LinkState::Kept);
    let m = agent_model(&s, "env-b", "fedora").expect("agents section");
    let rows = m.rows.expect("rows");
    let words = format!("{} {} {THIS_COMPUTER}", rows[0].0, rows[1].0);
    if cfg!(target_os = "macos") {
        assert!(words.contains("This Mac"), "{words}");
    } else {
        assert!(!words.contains("Mac"), "{words}");
        assert!(words.contains("This computer"), "{words}");
    }
}

#[test]
fn threads_and_os_badges() {
    use crate::remote::EnvState;
    let pill = |st: &EnvState| threads_row(st, false).pill;
    assert_eq!(
        pill(&EnvState::Connected),
        "Connected — open & start threads there"
    );
    assert_eq!(pill(&EnvState::Asleep), "Offline");
    assert_eq!(pill(&EnvState::Saved), "Offline");
    assert_eq!(
        pill(&EnvState::Blocked(
            "fedora turned this Mac's token down".into()
        )),
        "Needs pairing"
    );
    assert_eq!(os_badge("linux"), Some("Linux"));
    assert_eq!(os_badge("macOS"), Some("macOS"));
    assert_eq!(os_badge(""), None);
}

/// P1 #1: what each access level allows, in one line.
#[test]
fn access_legend_names_every_level() {
    assert_eq!(
        ACCESS_LEGEND,
        "Read only: see tasks & threads · Supervised: start, message & stop its own threads \
         · Full access: everything local agents can do"
    );
    for level in [
        PeerLinkAccess::ReadOnly,
        PeerLinkAccess::Operate,
        PeerLinkAccess::Full,
    ] {
        let name = crate::remote::linked::access_label(level);
        assert!(ACCESS_LEGEND.contains(&format!("{name}:")), "{name}");
    }
}

/// P1 #2: an agent link's sentence follows its access level.
#[test]
fn agent_link_subtitle_follows_access() {
    let say = |a| DeviceRole::AgentLink(a).subtitle("fedora", "this Mac");
    assert_eq!(
        say(PeerLinkAccess::ReadOnly),
        "Lets fedora's agents see tasks & threads on this Mac"
    );
    assert_eq!(
        say(PeerLinkAccess::Operate),
        "Lets fedora's agents start, message & stop their own threads on this Mac"
    );
    assert_eq!(
        say(PeerLinkAccess::Full),
        "Lets fedora's agents do everything local agents can on this Mac"
    );
}

/// P1 #3: a read-only desktop app is its own role, never "open & start
/// threads"; phones are detected like the mesh map does.
#[test]
fn read_only_app_and_phones_are_their_own_roles() {
    let mut ro = device("d1", "studio", "macOS", None);
    ro.scopes = vec![DeviceScope::OrchestrationRead];
    let role = DeviceRole::of(&ro);
    assert_eq!(role, DeviceRole::DesktopReadOnly);
    assert_eq!(role.badge(), "Desktop app · Read only");
    assert_eq!(
        role.subtitle("studio", "this Mac"),
        "Lets studio view threads on this Mac (read only)"
    );
    assert!(!role.subtitle("studio", "this Mac").contains("start"));
    assert_eq!(role.revoke_label(), "Revoke app");

    // Full scopes stay a plain desktop app.
    assert_eq!(
        DeviceRole::of(&device("d2", "studio", "macOS", None)),
        DeviceRole::Desktop
    );
    for os in ["Android 15", "iOS", "iPhone", "iPadOS", "ipados"] {
        assert!(is_mobile(os), "{os}");
        assert_eq!(
            DeviceRole::of(&device("p", "phone", os, None)),
            DeviceRole::Mobile,
            "{os}"
        );
    }
    for os in ["macOS", "linux", "windows", ""] {
        assert!(!is_mobile(os), "{os}");
    }
}

/// P1 #4: the Threads row is the one place a card says its state; a
/// blocked reason or a legacy token folds into it.
#[test]
fn threads_row_folds_reasons_in() {
    use crate::remote::EnvState;
    let blocked = threads_row(&EnvState::Blocked("connection refused".into()), false);
    assert_eq!(blocked.pill, "Can't connect");
    assert_eq!(blocked.note.as_deref(), Some("connection refused"));

    let legacy = threads_row(&EnvState::Connected, true);
    assert_eq!(legacy.pill, "Connected — re-pair soon");
    assert_eq!(legacy.note.as_deref(), Some(LEGACY_TOKEN_NOTE));

    // Blocked wins: one note, never two.
    let both = threads_row(&EnvState::Blocked("connection refused".into()), true);
    assert_eq!(both.note.as_deref(), Some("connection refused"));

    assert!(threads_row(&EnvState::Connected, false).note.is_none());
    assert!(threads_row(&EnvState::Asleep, false).note.is_none());
}

/// P1 #5: an agent link to a saved computer is shown on that computer's
/// card; the bottom list does not repeat its tags.
#[test]
fn saved_computer_links_are_not_repeated_below() {
    let mut s = state();
    assert!(!crate::pages::agent_requests::shown_on_computer_card(
        &s, "env-b"
    ));
    s.remote.registry.environments.push(SavedEnvironment {
        environment_id: "env-b".into(),
        label: "fedora".into(),
        routes: vec![Route {
            kind: RouteKind::Tailnet,
            url: "https://fedora.tail1.ts.net".into(),
            remote_port: None,
            learned: false,
        }],
        legacy_token: false,
    });
    assert!(crate::pages::agent_requests::shown_on_computer_card(
        &s, "env-b"
    ));
    // A cloud-only link (no saved computer) keeps its full row.
    assert!(!crate::pages::agent_requests::shown_on_computer_card(
        &s,
        "verpin-cloud"
    ));
}

/// P1 #7: Linux needs the Tailscale operator step on whichever side
/// cannot be reached.
#[test]
fn operator_hint_both_directions() {
    let unreachable = LinkState::Blocked(Blocker::TargetUnreachableAddress);
    let both = BothWays {
        here_to_there: unreachable.clone(),
        there_to_here: unreachable.clone(),
    };
    let cmd = "run `sudo tailscale set --operator=$USER` first.";
    assert_eq!(
        operator_hints(&both, "fedora", true, true),
        vec![
            format!("On fedora, {cmd}"),
            format!("On {THIS_COMPUTER}, {cmd}"),
        ]
    );
    // Inbound only, this computer on Linux.
    let inbound = BothWays {
        here_to_there: LinkState::Kept,
        there_to_here: unreachable.clone(),
    };
    assert_eq!(
        operator_hints(&inbound, "fedora", true, true),
        vec![format!("On {THIS_COMPUTER}, {cmd}")]
    );
    // Not on Linux here: no hint for this computer.
    assert!(operator_hints(&inbound, "fedora", true, false).is_empty());
    // Outbound only, target on Linux.
    let outbound = BothWays {
        here_to_there: unreachable,
        there_to_here: LinkState::Kept,
    };
    assert_eq!(
        operator_hints(&outbound, "fedora", true, true),
        vec![format!("On fedora, {cmd}")]
    );
    assert!(operator_hints(&outbound, "fedora", false, true).is_empty());
}

/// P2 #12: a stale revoked record never hides a real blocker.
#[test]
fn revoked_record_never_hides_a_blocker() {
    let stale = Some((PeerLinkAccess::Operate, true));
    let blocked = dir_status(
        &LinkState::Blocked(Blocker::TargetNeedsUpdate),
        stale,
        "fedora",
        "this Mac",
    );
    assert_eq!(blocked, DirStatus::Blocked("update ZLO on fedora".into()));
    assert_eq!(
        dir_status(
            &LinkState::Blocked(Blocker::NotLinked),
            stale,
            "fedora",
            "this Mac"
        ),
        DirStatus::Revoked
    );
    assert_eq!(
        dir_status(&LinkState::Kept, stale, "fedora", "this Mac"),
        DirStatus::Revoked
    );
}

/// P2 #14: opening the page disarms a revoke left from the last visit.
#[test]
fn opening_the_page_disarms_revoke() {
    let mut s = state();
    arm_revoke(&mut s, "d2");
    crate::pages::computers::opened(&mut s);
    assert_eq!(s.remote.page.confirm_revoke, None);
}
