//! Fixture states for the Computers scenes (`--scene computers`,
//! `computers-remote`, `computers-pairing`, `computers-light`,
//! `computers-light-paired`, `computers-linked`).

use chrono::{Duration, Utc};
use zlo_client::environment_access::{
    DevicePairedBy, DeviceSummary, EnvironmentDescriptor, PairingMethod,
};
use zlo_client::environments::{Active, Route, RouteKind, SavedEnvironment};
use zlo_client::tailnet::{Discovery, Found, Peer, TailnetSelfInfo, TailscaleState};

use crate::onboarding::gateway::Computer;
use crate::remote::pairing::{Issued, PairingScope};
use crate::state::State;

pub const STUDIO: &str = "0f6c2d0e-3b0a-4a51-9b7e-6b1c8f1f2a10";
pub const MINI: &str = "6a1d3c4b-0000-4a51-9b7e-6b1c8f1f2a11";
pub const OLD: &str = "7b2e4d5c-0000-4a51-9b7e-6b1c8f1f2a12";

fn env(id: &str, label: &str, dns: &str, legacy: bool) -> SavedEnvironment {
    SavedEnvironment {
        environment_id: id.into(),
        label: label.into(),
        routes: vec![Route {
            kind: RouteKind::Tailnet,
            url: format!("https://{dns}"),
            remote_port: None,
            learned: false,
        }],
        legacy_token: legacy,
    }
}

fn descriptor(id: &str, label: &str, tailnet: Option<&str>) -> EnvironmentDescriptor {
    EnvironmentDescriptor {
        environment_id: id.into(),
        label: label.into(),
        server_version: "0.41.0".into(),
        protocol_version: 1,
        pairing: vec![PairingMethod::OneTimeCode, PairingMethod::TailnetIdentity],
        tailnet_url: tailnet.map(str::to_string),
        build_commit: None,
        self_update: false,
        addresses: Vec::new(),
        peer_links: false,
        device: Default::default(),
    }
}

fn peer(dns: &str, online: bool) -> Peer {
    Peer {
        dns_name: dns.into(),
        host_name: dns.split('.').next().unwrap_or(dns).into(),
        online,
        addresses: Vec::new(),
        os: "macOS".into(),
        is_self_owner: true,
    }
}

fn device(
    id: &str,
    label: &str,
    by: DevicePairedBy,
    current: bool,
    revoked: bool,
) -> DeviceSummary {
    DeviceSummary {
        device_id: id.into(),
        label: label.into(),
        os: "macOS".into(),
        app_version: "0.1.0".into(),
        paired_by: by,
        created_at: Utc::now() - Duration::days(3),
        last_seen_at: Some(Utc::now() - Duration::minutes(5)),
        revoked_at: revoked.then(|| Utc::now() - Duration::days(1)),
        current,
        scopes: zlo_client::environment_access::DeviceScope::all(),
        peer_link: None,
        expires_at: None,
        environment_id: None,
    }
}

pub(crate) fn base(s: &mut State) {
    let r = &mut s.remote;
    r.registry.environments = vec![
        env(STUDIO, "Studio", "studio.tailabc123.ts.net", false),
        env(MINI, "Mac mini", "mini.tailabc123.ts.net", false),
        env(OLD, "Old laptop", "old.tailabc123.ts.net", true),
    ];
    r.problems.insert(
        OLD.into(),
        "Old laptop turned this Mac's token down (it may have been revoked). Pair it again in Settings → Computers."
            .into(),
    );
    r.page.tailscale = Some(true);
    r.page.tailscale_state = Some(TailscaleState::Running(TailnetSelfInfo {
        dns_name: "loriks-macbook-pro.tailabc123.ts.net".into(),
        host_name: "Loriks-MacBook-Pro".into(),
        tailnet_name: "tailabc123.ts.net".into(),
        login_name: Some("lorik@example.com".into()),
        ips: vec![std::net::IpAddr::V4(std::net::Ipv4Addr::new(
            100, 101, 2, 3,
        ))],
        https_ready: true,
        version: "1.104.1".into(),
    }));
    r.page.discovery = Some(Discovery {
        peers: vec![
            peer("studio.tailabc123.ts.net", true),
            peer("mini.tailabc123.ts.net", false),
            peer("office.tailabc123.ts.net", true),
        ],
        found: vec![Found {
            peer: peer("office.tailabc123.ts.net", true),
            descriptor: descriptor(
                "9c3f5e6d-0000-4a51-9b7e-6b1c8f1f2a13",
                "Office",
                Some("https://office.tailabc123.ts.net"),
            ),
            origin: "https://office.tailabc123.ts.net".into(),
        }],
    });
    r.page.devices = Some(Ok(vec![
        device(
            "0123456789abcdef0123456789abcdef",
            "Lorik's MacBook Air",
            DevicePairedBy::TailnetIdentity,
            false,
            false,
        ),
        device(
            "fedcba9876543210fedcba9876543210",
            "Old laptop",
            DevicePairedBy::OneTimeCode,
            false,
            true,
        ),
    ]));
}

/// This Mac in use, its backend shared on the tailnet.
pub fn computers(s: &mut State) {
    base(s);
    s.remote.descriptor = Some(descriptor(
        "11111111-2222-4333-8444-555555555555",
        "Lorik's MacBook Pro",
        Some("https://loriks-macbook-pro.tailabc123.ts.net"),
    ));
    s.remote.page.issued = Some(Issued::new(
        "7KQ2-M9XD-4TRA".into(),
        Utc::now() + Duration::minutes(5),
        "https://loriks-macbook-pro.tailabc123.ts.net/pair#code=7KQ2-M9XD-4TRA".into(),
        PairingScope::Full,
    ));
}

/// The Computers page with a Verpin cloud linked: a task under way and a
/// machine kept between sends, each with its cost and a button.
pub fn agent_links(s: &mut State) {
    computers(s);
    crate::chat::fixtures::cloud_link(s);
    let list = serde_json::from_value(serde_json::json!({
        "items": [
            {
                "taskId": "k17a", "kind": "task", "title": "Port the lexer to nom",
                "label": "Working (12 min)", "state": "running", "live": true,
                "repo": "lorik/zlo", "branch": "verpin/port-lexer",
                "machineLabel": "8 vCPU / 16 GB", "machineWhy": "asked for max, capped at xlarge (this link's largest size)",
                "costUSD": 0.14, "usdPerMinute": 0.0059
            },
            {
                "taskId": "k09c", "kind": "session", "title": "Fix the flaky sync test",
                "label": "Idle, sleeps in 6 min", "state": "idle", "live": false,
                "repo": "lorik/zlo", "machineLabel": "4 vCPU / 8 GB", "machineWhy": "Rust folder",
                "costUSD": 0.41, "usdPerMinute": 0.0039
            }
        ],
        "spentUSD": 1.92
    }));
    // silent-ok: a fixture; a list that does not decode shows the link alone.
    if let Ok(list) = list {
        s.remote
            .link_tasks
            .lists
            .insert("9b7c1f6e-1a2b-4c3d-8e9f-001122334455".into(), Ok(list));
    }
    let limits: Result<zlo_client::peer::PeerLinkLimits, _> =
        serde_json::from_value(serde_json::json!({
            "maxMachine": "xlarge", "maxMachineLabel": "8 vCPU / 16 GB", "capUSD": 10.0,
            "spentUSD": 1.92, "machines": ["standard", "large", "xlarge", "max"]
        }));
    // silent-ok: a fixture; limits that do not decode show the link without them.
    if let Ok(limits) = limits {
        let env = "9b7c1f6e-1a2b-4c3d-8e9f-001122334455".to_string();
        s.remote
            .link_tasks
            .cap_inputs
            .insert(env.clone(), rune::TextEdit::new("10.00"));
        s.remote.link_tasks.limits.insert(env, limits);
    }
}

pub const FEDORA: &str = "5d0c2b3a-0000-4a51-9b7e-6b1c8f1f2a14";

/// One Linux computer linked both ways, a phone, and a cloud: every kind
/// of thing the page draws, each exactly once. fedora's agent link here
/// is an old record (no environment id), found by its name.
pub fn linked(s: &mut State) {
    use crate::remote::agent_links::Phase;
    use crate::remote::peers::{Peer as LivePeer, PeerConn};
    use zlo_client::environment_access::PeerLinkAccess;
    use zlo_client::peer_link_pair::{BothWays, LinkState};

    computers(s);
    agent_links(s);
    let r = &mut s.remote;
    r.registry.environments = vec![env(FEDORA, "fedora", "fedora.tailabc123.ts.net", false)];
    r.problems.clear();
    let mut fedora = peer("fedora.tailabc123.ts.net", true);
    fedora.os = "linux".into();
    r.page.discovery = Some(Discovery {
        peers: vec![fedora],
        found: Vec::new(),
    });
    let mut phone = device(
        "00000000000000000000000000000001",
        "Xiaomi 2602EPTC0G",
        DevicePairedBy::OneTimeCode,
        false,
        false,
    );
    phone.os = "Android".into();
    let mut app = device(
        "00000000000000000000000000000002",
        "fedora",
        DevicePairedBy::OneTimeCode,
        false,
        false,
    );
    app.os = "linux".into();
    let mut agent = app.clone();
    agent.device_id = "00000000000000000000000000000003".into();
    agent.peer_link = Some(PeerLinkAccess::Operate);
    r.page.devices = Some(Ok(vec![phone, app, agent]));
    r.page.issued = None;
    if let Some(Ok(links)) = &mut r.linked.links
        && let Some(cloud) = links.first().cloned()
    {
        let mut to_fedora = cloud;
        to_fedora.environment_id = FEDORA.into();
        to_fedora.label = "fedora".into();
        to_fedora.urls = vec!["https://fedora.tailabc123.ts.net".into()];
        links.push(to_fedora);
    }
    r.peers.insert_fixture(LivePeer::fixture(
        Computer::remote(FEDORA, "fedora"),
        PeerConn::Ready,
    ));
    r.agent_links.set_fixture(
        FEDORA,
        Phase::Done(BothWays {
            here_to_there: LinkState::Kept,
            there_to_here: LinkState::Kept,
        }),
    );
}

/// Working on Studio from a Mac that runs no backend of its own.
pub fn remote(s: &mut State) {
    base(s);
    s.remote.registry.run_local_backend = false;
    s.remote.registry.active = Active::Environment(STUDIO.into());
    s.onboarding.computer = Computer::remote(STUDIO, "Studio");
    s.remote.descriptor = Some(descriptor(
        STUDIO,
        "Studio",
        Some("https://studio.tailabc123.ts.net"),
    ));
    if let Some(Ok(devices)) = &mut s.remote.page.devices {
        devices[0].current = true;
    }
    s.remote.page.issued = Some(Issued::new(
        "7KQ2-M9XD-4TRA".into(),
        Utc::now() + Duration::minutes(5),
        "https://studio.tailabc123.ts.net/pair#code=7KQ2-M9XD-4TRA".into(),
        PairingScope::Full,
    ));
}

/// A one-click refusal: the code field takes over for Office.
pub fn pairing(s: &mut State) {
    computers(s);
    let page = &mut s.remote.page;
    page.pair_target = Some(("https://office.tailabc123.ts.net".into(), "Office".into()));
    page.input = rune::TextEdit::new("7KQ2-M9XD");
    page.error = Some(
        "Office belongs to someone else on your tailnet. Ask its owner for a pairing code.".into(),
    );
}

/// A Light bundle's first launch: no IronClaw here, no computer yet, a
/// computer over SSH being typed.
pub fn light(s: &mut State) {
    s.remote.app_only = true;
    s.remote.registry.environments.clear();
    s.remote.registry.active = Active::ThisMac;
    s.remote.page.tailscale = Some(false);
    s.remote.page.tailscale_state = Some(TailscaleState::NotInstalled);
    s.remote.page.ssh_input = rune::TextEdit::new("lorik@studio.local");
    s.conn = crate::state::Conn::Failed {
        message: crate::remote::connect::NEEDS_COMPUTER.into(),
        retry_in: None,
    };
}

/// Settings → Computers in a Light bundle, Studio paired over SSH.
pub fn light_paired(s: &mut State) {
    remote(s);
    s.remote.app_only = true;
    if let Some(studio) = s
        .remote
        .registry
        .environments
        .iter_mut()
        .find(|e| e.environment_id == STUDIO)
        && let Ok(target) = zlo_client::ssh::parse_target("lorik@studio.local")
    {
        studio.routes = vec![Route::ssh(&target, 3000)];
    }
}

/// This Mac focused and Studio connected as a ready peer, Mac mini asleep,
/// Old laptop blocked.
pub fn both_connected(s: &mut State) {
    use crate::remote::peers::{Peer, PeerConn};
    computers(s);
    s.remote.peers.insert_fixture(Peer::fixture(
        Computer::remote(STUDIO, "Studio"),
        PeerConn::Ready,
    ));
    s.remote.peers.insert_fixture(Peer::fixture(
        Computer::remote(MINI, "Mac mini"),
        PeerConn::Asleep,
    ));
    s.remote.peers.insert_fixture(Peer::fixture(
        Computer::remote(OLD, "Old laptop"),
        PeerConn::Failed(
            "Old laptop turned this Mac's token down (it may have been revoked). Pair it again in Settings → Computers."
                .into(),
        ),
    ));
}

/// Both connected, and Studio has This Mac's settings (`restart`: some of
/// them wait for its IronClaw to restart).
pub fn synced(s: &mut State, restart: bool) {
    use crate::remote::config_sync::Phase;
    both_connected(s);
    let waiting: &[&str] = if restart { &["budget", "llm"] } else { &[] };
    s.remote
        .config_sync
        .set_fixture(STUDIO, Phase::Matches, waiting);
    s.prefs.config_sync_off = vec![MINI.into()];
}

/// Both connected, and the last pass left a few things for the person:
/// all of them listed.
pub fn synced_with_notes(s: &mut State) {
    use crate::remote::config_sync::Phase;
    use zlo_client::config_sync::SyncReport;
    both_connected(s);
    let report = SyncReport {
        warnings: [
            "GitHub is not on Studio yet: install it there, in Settings → Plugins, to use it on both",
            "provider local-llm points at the computer it runs on (localhost): set it up on Studio too to use it there",
            "routine “Morning digest” arrived paused on Studio: resume it there only if Studio should run it",
        ]
        .map(String::from)
        .to_vec(),
        ..SyncReport::default()
    };
    s.remote
        .config_sync
        .set_fixture(STUDIO, Phase::Synced(report), &[]);
    s.remote.page.sync_notes = Some(STUDIO.into());
}
