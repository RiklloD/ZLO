use std::time::{Duration, Instant};

use chrono::Utc;
use zlo_client::environment_access::{
    DevicePairedBy, DeviceScope, DeviceSummary, EnvironmentDescriptor, PairingMethod,
    PeerLinkAccess,
};
use zlo_client::environments::{Active, Route, RouteKind, SavedEnvironment};
use zlo_client::pairing::{PairError, Paired};
use zlo_client::tailnet::{Discovery, Found, Peer, TailnetSelfInfo, TailscaleState};

use super::*;

fn state() -> State {
    let mut s = crate::chat::fixtures::test_state();
    // Pairing stops before the network.
    s.fixture = true;
    s
}

fn descriptor(id: &str, label: &str, one_click: bool) -> EnvironmentDescriptor {
    let mut pairing = vec![PairingMethod::OneTimeCode];
    if one_click {
        pairing.push(PairingMethod::TailnetIdentity);
    }
    EnvironmentDescriptor {
        environment_id: id.into(),
        label: label.into(),
        server_version: "0.1.0".into(),
        protocol_version: 1,
        pairing,
        tailnet_url: Some(format!("https://{}.tail1.ts.net", label.to_lowercase())),
        build_commit: None,
        self_update: false,
        addresses: Vec::new(),
        peer_links: true,
        device: Default::default(),
    }
}

fn found(id: &str, label: &str, own: bool, one_click: bool) -> Found {
    Found {
        peer: Peer {
            dns_name: format!("{}.tail1.ts.net", label.to_lowercase()),
            host_name: label.to_lowercase(),
            online: true,
            addresses: Vec::new(),
            os: "macOS".into(),
            is_self_owner: own,
        },
        descriptor: descriptor(id, label, one_click),
        origin: format!("https://{}.tail1.ts.net", label.to_lowercase()),
    }
}

fn on_tailnet(s: &mut State, found: Vec<Found>) {
    s.remote.page.discovery = Some(Discovery {
        peers: found.iter().map(|f| f.peer.clone()).collect(),
        found,
    });
}

fn saved(id: &str, label: &str) -> SavedEnvironment {
    SavedEnvironment {
        environment_id: id.into(),
        label: label.into(),
        routes: vec![Route {
            kind: RouteKind::Tailnet,
            url: format!("https://{}.tail1.ts.net", label.to_lowercase()),
            remote_port: None,
            learned: false,
        }],
        legacy_token: false,
    }
}

fn device(environment: Option<&str>, by: DevicePairedBy) -> DeviceSummary {
    DeviceSummary {
        device_id: "d".repeat(32),
        label: "Studio".into(),
        os: "macOS".into(),
        app_version: "0.1.0".into(),
        paired_by: by,
        created_at: Utc::now(),
        last_seen_at: None,
        revoked_at: None,
        current: false,
        scopes: DeviceScope::all(),
        peer_link: None,
        expires_at: None,
        environment_id: environment.map(str::to_string),
    }
}

fn offered(s: &State) -> Option<String> {
    offer(s).map(|o| o.environment_id)
}

#[test]
fn the_offer_is_one_own_one_click_computer_until_saved_or_dismissed() {
    let mut s = state();
    on_tailnet(
        &mut s,
        vec![
            // A shared node and a code-only computer are never offered.
            found("env-shared", "Shared", false, true),
            found("env-code", "Codeonly", true, false),
            found("env-studio", "Studio", true, true),
            found("env-mini", "Mini", true, true),
        ],
    );
    assert_eq!(offered(&s).as_deref(), Some("env-studio"));
    let o = offer(&s).expect("offer");
    assert_eq!(o.label, "Studio");
    assert_eq!(o.origin, "https://studio.tail1.ts.net");

    // Settings → Computers lists them itself; setup is over everything.
    s.page = Page::Computers;
    assert_eq!(offered(&s), None);
    s.page = Page::Chat;
    // While This Mac's devices are read, a pair-back may be coming.
    s.remote.offer.checking = true;
    assert_eq!(offered(&s), None);
    s.remote.offer.checking = false;

    // Dismissed: remembered per computer, the next one is offered.
    dismiss(&mut s, "env-studio");
    assert_eq!(
        s.prefs.tailnet_offer_dismissed,
        vec!["env-studio".to_string()]
    );
    assert_eq!(offered(&s).as_deref(), Some("env-mini"));
    // Saved: no longer offered.
    s.remote.registry.upsert(saved("env-mini", "Mini"));
    assert_eq!(offered(&s), None);
}

#[test]
fn scans_once_at_launch_and_on_coming_back_after_a_gap() {
    let mut s = state();
    connected(&mut s);
    connected(&mut s);
    assert_eq!(s.remote.offer.scans, 1, "a reconnect is not a launch");
    window_active(&mut s);
    assert_eq!(s.remote.offer.scans, 1, "just scanned");
    s.remote.offer.scanned_at = Instant::now().checked_sub(ACTIVATION_GAP);
    window_active(&mut s);
    assert_eq!(s.remote.offer.scans, 2);
    // A scan landing (Settings → Computers opened) resets the gap.
    discovered(&mut s);
    window_active(&mut s);
    assert_eq!(s.remote.offer.scans, 2);
}

#[test]
fn pairs_back_with_an_own_computer_whose_app_paired_here() {
    let mut s = state();
    on_tailnet(&mut s, vec![found("env-studio", "Studio", true, true)]);
    let by_tailnet = device(Some("env-studio"), DevicePairedBy::TailnetIdentity);
    let target = pair_back_target(&s, std::slice::from_ref(&by_tailnet));
    assert_eq!(
        target.map(|t| t.environment_id).as_deref(),
        Some("env-studio")
    );

    // An app that paired with a full-scope code (or link, or SSH) is paired
    // back too.
    let by_code = device(Some("env-studio"), DevicePairedBy::OneTimeCode);
    assert_eq!(
        pair_back_target(&s, &[by_code])
            .map(|t| t.environment_id)
            .as_deref(),
        Some("env-studio")
    );
    // A revoked device, a peer link, an expired grant, no environment named.
    let revoked = DeviceSummary {
        revoked_at: Some(Utc::now()),
        ..by_tailnet.clone()
    };
    let link = DeviceSummary {
        peer_link: Some(PeerLinkAccess::Full),
        ..by_tailnet.clone()
    };
    let expired = DeviceSummary {
        expires_at: Some(Utc::now() - chrono::Duration::days(1)),
        ..by_tailnet.clone()
    };
    let anonymous = device(None, DevicePairedBy::TailnetIdentity);
    // A code with fewer than every scope claims its environment id without
    // the owner's authority: it never triggers a pair-back.
    let low_scope = DeviceSummary {
        scopes: vec![
            DeviceScope::OrchestrationRead,
            DeviceScope::OrchestrationOperate,
        ],
        ..device(Some("env-studio"), DevicePairedBy::OneTimeCode)
    };
    let no_manage = DeviceSummary {
        scopes: DeviceScope::all()
            .into_iter()
            .filter(|s| *s != DeviceScope::AccessManage)
            .collect(),
        ..device(Some("env-studio"), DevicePairedBy::OneTimeCode)
    };
    for d in [revoked, link, expired, anonymous, low_scope, no_manage] {
        assert_eq!(pair_back_target(&s, &[d]), None);
    }
    // Another owner's node, even one that paired here.
    on_tailnet(&mut s, vec![found("env-studio", "Studio", false, true)]);
    assert_eq!(
        pair_back_target(&s, std::slice::from_ref(&by_tailnet)),
        None
    );
    // Already saved here.
    on_tailnet(&mut s, vec![found("env-studio", "Studio", true, true)]);
    s.remote.registry.upsert(saved("env-studio", "Studio"));
    assert_eq!(pair_back_target(&s, &[by_tailnet]), None);
}

#[test]
fn pairing_back_runs_quietly_retries_later_and_keeps_the_focus() {
    let mut s = state();
    on_tailnet(&mut s, vec![found("env-studio", "Studio", true, true)]);
    let devices = [device(Some("env-studio"), DevicePairedBy::TailnetIdentity)];
    devices_read(&mut s, &devices);
    assert_eq!(s.remote.page.busy.as_deref(), Some("Studio"));
    assert_eq!(s.remote.page.pair_target, None, "no code field is aimed");
    // Being paired back, it is not offered.
    assert_eq!(offered(&s), None);

    // A failure goes to the log, and waits before it is tried again.
    pairing::paired_with(
        &mut s,
        Err(PairError::Other("unreachable".into())),
        After::Back,
    );
    assert_eq!(s.remote.page.busy, None);
    assert_eq!(s.remote.page.error, None);
    assert_eq!(s.remote.offer.error, None);
    let first = s.remote.offer.back_off["env-studio"];
    assert_eq!(first.failures, 1);
    devices_read(&mut s, &devices);
    assert_eq!(s.remote.page.busy, None, "not before its wait is over");
    // Not paired back right now, so the person may connect it themselves.
    assert_eq!(offered(&s).as_deref(), Some("env-studio"));

    // The wait is over: the next scan tries again, and a second failure
    // waits twice as long.
    s.remote
        .offer
        .back_off
        .get_mut("env-studio")
        .unwrap()
        .retry_at = Instant::now();
    devices_read(&mut s, &devices);
    assert_eq!(s.remote.page.busy.as_deref(), Some("Studio"));
    pairing::paired_with(
        &mut s,
        Err(PairError::Other("unreachable".into())),
        After::Back,
    );
    let second = s.remote.offer.back_off["env-studio"];
    assert_eq!(second.failures, 2);
    assert!(second.retry_at - Instant::now() > BACK_OFF_FIRST + Duration::from_secs(20));
    s.remote
        .offer
        .back_off
        .get_mut("env-studio")
        .unwrap()
        .retry_at = Instant::now();
    devices_read(&mut s, &devices);

    // A success saves it and keeps This Mac in focus.
    pairing::paired_with(
        &mut s,
        Ok(Paired {
            environment: saved("env-studio", "Studio"),
            token: "icd_x_y".into(),
        }),
        After::Back,
    );
    assert!(s.remote.registry.get("env-studio").is_some());
    assert_eq!(s.remote.registry.active, Active::ThisMac);
    assert!(
        s.remote.offer.back_off.is_empty(),
        "a success clears the wait"
    );
    assert_eq!(s.remote.offer.backing, None);
}

#[test]
fn the_offers_connect_pairs_in_one_click_without_switching() {
    let mut s = state();
    on_tailnet(&mut s, vec![found("env-studio", "Studio", true, true)]);
    connect(&mut s, "env-studio");
    assert_eq!(s.remote.offer.connecting.as_deref(), Some("env-studio"));
    assert_eq!(s.remote.page.busy.as_deref(), Some("Studio"));
    assert_eq!(
        offered(&s).as_deref(),
        Some("env-studio"),
        "shows Connecting…"
    );
    // Its close does nothing while it connects.
    dismiss(&mut s, "env-studio");
    assert!(s.prefs.tailnet_offer_dismissed.is_empty());

    // Refused: the toast says why; Settings' error line is untouched.
    pairing::paired_with(
        &mut s,
        Err(PairError::TailnetDisabled("Studio".into())),
        After::Stay,
    );
    assert_eq!(s.remote.offer.connecting, None);
    let (on, _) = s.remote.offer.error.clone().expect("offer error");
    assert_eq!(on, "env-studio");
    assert_eq!(s.remote.page.error, None);
    assert!(
        !s.remote.page.manual_open,
        "no code field opens behind the toast"
    );

    connect(&mut s, "env-studio");
    assert_eq!(s.remote.offer.error, None);
    pairing::paired_with(
        &mut s,
        Ok(Paired {
            environment: saved("env-studio", "Studio"),
            token: "icd_x_y".into(),
        }),
        After::Stay,
    );
    assert!(s.remote.registry.get("env-studio").is_some());
    assert_eq!(s.remote.registry.active, Active::ThisMac);
    assert_eq!(s.remote.offer.connecting, None);
    assert_eq!(offered(&s), None);
}

#[test]
fn pairing_names_this_macs_own_environment_and_never_offers_it() {
    let mut s = state();
    assert_eq!(this_mac_environment_id(&s), None);
    s.remote.descriptor = Some(descriptor("env-me", "Me", true));
    assert_eq!(this_mac_environment_id(&s).as_deref(), Some("env-me"));
    on_tailnet(&mut s, vec![found("env-me", "Me", true, true)]);
    assert_eq!(offered(&s), None);
    // Another computer in focus: its descriptor is not This Mac's.
    s.remote.registry.upsert(saved("env-studio", "Studio"));
    s.onboarding.computer = crate::onboarding::gateway::Computer::remote("env-studio", "Studio");
    s.remote.descriptor = Some(descriptor("env-studio", "Studio", true));
    assert_eq!(this_mac_environment_id(&s), None);
}

#[test]
fn tailscale_access_is_offered_in_one_click_only_when_it_would_work() {
    let mut s = state();
    let running = |https_ready: bool| {
        TailscaleState::Running(TailnetSelfInfo {
            dns_name: "me.tail1.ts.net".into(),
            host_name: "me".into(),
            tailnet_name: "tail1.ts.net".into(),
            login_name: Some("you@example.com".into()),
            ips: Vec::new(),
            https_ready,
            version: "1.90.0".into(),
        })
    };
    // Not scanned yet, or Tailscale missing: the status strip's job.
    assert!(!access_offer(&s));
    s.remote.page.tailscale_state = Some(TailscaleState::NeedsLogin);
    assert!(!access_offer(&s));
    s.remote.page.tailscale_state = Some(running(false));
    assert!(!access_offer(&s), "HTTPS off in the tailnet");
    s.remote.page.tailscale_state = Some(running(true));
    assert!(access_offer(&s));
    // Already on.
    let mut on = descriptor("env-me", "Me", true);
    on.tailnet_url = Some("https://me.tail1.ts.net".into());
    s.remote.descriptor = Some(on);
    assert!(!access_offer(&s));
    s.remote.descriptor = None;
    // No backend here: a Light install, or the switch off.
    s.remote.app_only = true;
    assert!(!access_offer(&s));
    s.remote.app_only = false;
    s.remote.registry.run_local_backend = false;
    assert!(!access_offer(&s));
}

#[test]
fn the_tailnet_list_says_what_to_do_on_the_other_computer() {
    let line = crate::pages::computers::NOTHING_FOUND;
    assert!(line.contains("on the other computer"), "{line}");
    assert!(line.contains("Tailscale access"), "{line}");
    assert!(!line.contains("zlo pair"), "{line}");
}

#[test]
fn a_removed_computer_is_not_offered_or_paired_back() {
    let mut s = state();
    s.remote
        .registry
        .environments
        .push(saved("env-b", "Studio"));
    on_tailnet(&mut s, vec![found("env-b", "Studio", true, true)]);
    pairing::remove(&mut s, "env-b".into());
    assert_eq!(offered(&s), None);
    let by_tailnet = device(Some("env-b"), DevicePairedBy::TailnetIdentity);
    assert_eq!(pair_back_target(&s, &[by_tailnet]), None);
}

/// Removing a computer is reversible: connecting it again by hand lifts the
/// removal, so it is offered and paired back as before.
#[test]
fn connecting_a_removed_computer_again_undoes_the_removal() {
    let mut s = state();
    s.remote
        .registry
        .environments
        .push(saved("env-b", "Studio"));
    on_tailnet(&mut s, vec![found("env-b", "Studio", true, true)]);
    pairing::remove(&mut s, "env-b".into());
    assert!(
        s.prefs
            .tailnet_offer_dismissed
            .contains(&"env-b".to_string())
    );
    pairing::paired_with(
        &mut s,
        Ok(Paired {
            environment: saved("env-b", "Studio"),
            token: "icd_x_y".into(),
        }),
        After::Switch,
    );
    assert!(s.prefs.tailnet_offer_dismissed.is_empty());
    assert!(s.remote.registry.get("env-b").is_some());
}

/// Pairing with a reinstalled computer (same MagicDNS name, new id) takes
/// its old entry's place: no dead duplicate is kept.
#[test]
fn pairing_a_reinstalled_computer_replaces_its_old_entry() {
    let mut s = state();
    s.remote
        .registry
        .environments
        .push(saved("env-old", "Studio"));
    s.remote.problems.insert("env-old".into(), "401".into());
    pairing::paired_with(
        &mut s,
        Ok(Paired {
            environment: saved("env-new", "Studio"),
            token: "icd_x_y".into(),
        }),
        After::Stay,
    );
    let ids: Vec<&str> = s
        .remote
        .registry
        .environments
        .iter()
        .map(|e| e.environment_id.as_str())
        .collect();
    assert_eq!(ids, vec!["env-new"]);
    assert!(!s.remote.problems.contains_key("env-old"));
    assert_eq!(s.remote.registry.active, Active::ThisMac);
}

/// A computer that turns its token down is re-paired quietly only when it
/// is the one it says it is and takes one-click pairing, once per launch.
#[test]
fn a_turned_down_token_is_re_paired_once_by_tailnet_identity() {
    use crate::onboarding::gateway::Computer;
    use crate::remote::connect::repair_plan;
    let s = state();
    let studio = Computer::remote("env-studio", "Studio");
    let one_click = descriptor("env-studio", "Studio", true);
    let origin = "https://studio.tail1.ts.net";
    assert!(repair_plan(&s, &studio, Some(&one_click), origin).is_some());
    // Code-only, another computer's answer, no descriptor, This Mac.
    let code_only = descriptor("env-studio", "Studio", false);
    assert!(repair_plan(&s, &studio, Some(&code_only), origin).is_none());
    let other = descriptor("env-other", "Studio", true);
    assert!(repair_plan(&s, &studio, Some(&other), origin).is_none());
    assert!(repair_plan(&s, &studio, None, origin).is_none());
    assert!(repair_plan(&s, &Computer::ThisMac, Some(&one_click), origin).is_none());
    // Already tried this launch: "Pair again" is shown instead.
    let mut s = s;
    s.remote.offer.repaired.insert("env-studio".into());
    assert!(repair_plan(&s, &studio, Some(&one_click), origin).is_none());
}
