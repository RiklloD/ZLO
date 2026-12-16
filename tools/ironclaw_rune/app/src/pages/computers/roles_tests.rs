use chrono::Utc;
use zlo_client::environment_access::{DevicePairedBy, DeviceScope, DeviceSummary, PeerLinkAccess};
use zlo_client::os_words::{THIS_COMPUTER, THIS_COMPUTER_UPPER};
use zlo_client::peer::PeerLinkSummary;
use zlo_client::peer_link_pair::{Blocker, BothWays, LinkState};

use super::*;
use crate::onboarding::gateway::Computer;
use crate::pages::computers::qr::{arm_revoke, cancel_revoke, confirm_revoke};
use crate::pages::computers::sync::agent_model;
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
        "Lets fedora's agents run tasks on this Mac"
    );
    assert_eq!(
        app.subtitle("fedora", "this Mac"),
        "Lets you open & start threads from fedora's ZLO app"
    );
    assert_eq!(phone.subtitle("Pixel", "this Mac"), "Mobile app access");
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
    assert_eq!(
        blocked.pill(),
        "✗ Blocked: turn on Tailscale access on this computer"
    );

    let ok = DirStatus::Linked(Some(PeerLinkAccess::Operate));
    assert_eq!(agent_fix(&ok, &ok), None);
    assert_eq!(agent_fix(&ok, &DirStatus::Revoked), Some(AgentFix::Relink));
    assert_eq!(
        agent_fix(&none, &DirStatus::Revoked),
        Some(AgentFix::Relink)
    );
    assert_eq!(agent_fix(&none, &ok), Some(AgentFix::LinkBoth));
    assert_eq!(agent_fix(&ok, &blocked), Some(AgentFix::LinkBoth));
    assert_eq!(AgentFix::Relink.label(), "Re-link agents");
    assert_eq!(AgentFix::LinkBoth.label(), "Link both ways");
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
        "Lets studio's agents run tasks on this computer"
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
    assert_eq!(
        threads_status(&EnvState::Connected, false).0,
        "Connected — open & start threads there"
    );
    assert_eq!(threads_status(&EnvState::Asleep, false).0, "Offline");
    assert_eq!(threads_status(&EnvState::Saved, false).0, "Offline");
    assert_eq!(
        threads_status(
            &EnvState::Blocked("fedora turned this Mac's token down".into()),
            false
        )
        .0,
        "Needs pairing"
    );
    assert_eq!(os_badge("linux"), Some("Linux"));
    assert_eq!(os_badge("macOS"), Some("macOS"));
    assert_eq!(os_badge(""), None);
}
