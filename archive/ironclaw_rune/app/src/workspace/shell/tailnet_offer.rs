//! "Studio is on your tailnet · Connect": the quiet toast for one of your
//! own computers found on the tailnet (`remote::tailnet_offer`). Connect
//! pairs in that click; the close button dismisses it for good.

use rune::El;
use rune_kit::{Kit, Toast, ToastRegion};

use crate::icons;
use crate::remote::tailnet_offer;
use crate::state::State;

pub fn toast(s: &State, k: &Kit, layer: &mut Vec<El>) {
    let Some(offer) = tailnet_offer::offer(s) else {
        return;
    };
    let id = offer.environment_id.clone();
    let connecting = s.remote.offer.connecting.as_deref() == Some(id.as_str());
    let failed = s
        .remote
        .offer
        .error
        .as_ref()
        .filter(|(on, _)| *on == id)
        .map(|(_, why)| why.clone());
    let description = if connecting {
        "Connecting…".to_string()
    } else if let Some(why) = failed {
        why
    } else {
        "Connect to start threads on it from here too.".to_string()
    };
    let mut t = Toast::new(
        format!("tailnet-offer-{id}"),
        format!("{} is on your tailnet", offer.label),
    )
    .description(description)
    .icon(k, &icons::MONITOR);
    if !connecting {
        let (on_connect, on_close) = (id.clone(), id);
        t = t
            .action(k, "Connect", true, move |s: &mut State, _| {
                tailnet_offer::connect(s, &on_connect)
            })
            .closable()
            .on_close(move |s: &mut State| tailnet_offer::dismiss(s, &on_close));
    }
    layer.push(ToastRegion::new().toast(t.build(k)).build(k));
}

/// Scenes: `tailnet-offer` (Studio found, Connect waiting) and
/// `tailnet-offer-connecting`.
pub fn fixture(s: &mut State, connecting: bool) {
    use zlo_client::environment_access::{EnvironmentDescriptor, PairingMethod};
    use zlo_client::tailnet::{Discovery, Found, Peer};
    crate::workspace::fixtures::fixture_shell(s);
    let peer = Peer {
        dns_name: "studio.tailabc123.ts.net".into(),
        host_name: "studio".into(),
        online: true,
        addresses: Vec::new(),
        os: "macOS".into(),
        is_self_owner: true,
    };
    let descriptor = EnvironmentDescriptor {
        environment_id: "env-studio-offer".into(),
        label: "Studio".into(),
        server_version: env!("CARGO_PKG_VERSION").into(),
        protocol_version: 1,
        pairing: vec![PairingMethod::OneTimeCode, PairingMethod::TailnetIdentity],
        tailnet_url: Some("https://studio.tailabc123.ts.net".into()),
        build_commit: None,
        self_update: false,
        addresses: Vec::new(),
        peer_links: true,
        device: Default::default(),
    };
    s.remote.page.discovery = Some(Discovery {
        peers: vec![peer.clone()],
        found: vec![Found {
            origin: peer.origin(),
            peer,
            descriptor,
        }],
    });
    if connecting {
        tailnet_offer::connect(s, "env-studio-offer");
    }
}
