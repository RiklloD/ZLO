//! Agents on two computers linked both ways, by the app that is signed in
//! to both (t3code's `linkBackOffer` / `linkUnlessLinked`).
//!
//! A peer link lets one computer's agents work on another. The app holds an
//! operator session on This Mac's backend and on the other computer's, so it
//! can make the link in each direction without the person copying addresses
//! and codes: for "A's agents work on B" it asks B for a one-time peer-link
//! code and has A redeem it at B's own advertised address (its tailnet HTTPS
//! name, with its real port). A direction that already holds a live link is
//! left as it is: a working link is never replaced.

use chrono::{DateTime, Duration, Utc};
use ironclaw_product_contracts::environment_access::{
    DevicePairedBy, EnvironmentDescriptor, PairingCodeRequest, PeerLinkAccess,
};
use ironclaw_product_contracts::peer::{LinkEnvironmentRequest, PeerLinkSummary};

use crate::api::Client;
use crate::error::ClientError;

/// A link with less than this left is linked again.
const RENEW_MARGIN: Duration = Duration::days(1);

/// One direction's outcome.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkState {
    /// A live link was there already and was left as it is.
    Kept,
    /// This pass made the link.
    Linked,
    /// Not linked, and why.
    Blocked(Blocker),
}

impl LinkState {
    pub fn is_linked(&self) -> bool {
        matches!(self, Self::Kept | Self::Linked)
    }
}

/// Why a direction could not be linked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Blocker {
    /// The computer that would hold the link runs an IronClaw too old for
    /// linked computers.
    HolderNeedsUpdate,
    /// The computer it would link to runs one too old.
    TargetNeedsUpdate,
    /// The computer it would link to advertises no https address the other
    /// can reach: Tailscale access is off there.
    TargetUnreachableAddress,
    /// The link was tried and failed: the backend's own words.
    Failed(String),
    /// No live link, and none was made: this pass only checked (the
    /// computer is not the owner's own, or the person unlinked it).
    NotLinked,
}

/// Both directions, seen from the app: `here` is This Mac's backend.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BothWays {
    /// This Mac's agents can work on the other computer.
    pub here_to_there: LinkState,
    /// The other computer's agents can work on This Mac.
    pub there_to_here: LinkState,
}

/// Make sure each side holds a live link to the other. `access` is what a
/// new link may do. Fails only when a side's descriptor cannot be read or
/// both connections are the same computer.
pub async fn link_both_ways(
    here: &Client,
    there: &Client,
    access: PeerLinkAccess,
) -> Result<BothWays, ClientError> {
    both_ways(here, there, Some(access)).await
}

/// What [`link_both_ways`] would find, making nothing: a direction without a
/// live link is [`Blocker::NotLinked`].
pub async fn check_both_ways(here: &Client, there: &Client) -> Result<BothWays, ClientError> {
    both_ways(here, there, None).await
}

/// Whether the app's own session on `there` was paired by tailnet identity:
/// `there` checked that this app runs as its owner's tailnet login. A code
/// pairing (a friend's box, a VPS) or an unreadable device list is `false`.
pub async fn owner_paired(there: &Client) -> bool {
    match there.devices().await {
        Ok(list) => list.devices.iter().any(|d| {
            d.current && d.revoked_at.is_none() && d.paired_by == DevicePairedBy::TailnetIdentity
        }),
        Err(_) => false,
    }
}

/// Both directions; `access` is `None` to only check.
async fn both_ways(
    here: &Client,
    there: &Client,
    access: Option<PeerLinkAccess>,
) -> Result<BothWays, ClientError> {
    let here_d = here.descriptor().await?;
    let there_d = there.descriptor().await?;
    if here_d.environment_id == there_d.environment_id {
        return Err(ClientError::Config(
            "both connections reach the same computer".into(),
        ));
    }
    let now = Utc::now();
    let here_to_there = ensure(here, there, &there_d, access, now).await;
    let there_to_here = ensure(there, here, &here_d, access, now).await;
    Ok(BothWays {
        here_to_there,
        there_to_here,
    })
}

/// Whether `link` still works for a while.
pub fn live(link: &PeerLinkSummary, now: DateTime<Utc>) -> bool {
    !link.revoked && link.expires_at > now + RENEW_MARGIN
}

/// The https addresses a computer advertises for others: its tailnet name
/// first (with its port), then any other https address.
pub fn reachable_urls(d: &EnvironmentDescriptor) -> Vec<String> {
    let mut urls: Vec<String> = Vec::new();
    for raw in d.tailnet_url.iter().chain(d.addresses.iter()) {
        let url = raw.trim().trim_end_matches('/').to_string();
        let https = url
            .split_once("://")
            .is_some_and(|(scheme, _)| scheme.eq_ignore_ascii_case("https"));
        if https && !urls.contains(&url) {
            urls.push(url);
        }
    }
    urls
}

/// `holder` holds a live link to `target`, making one (when `access` is
/// given) if it does not.
async fn ensure(
    holder: &Client,
    target: &Client,
    target_d: &EnvironmentDescriptor,
    access: Option<PeerLinkAccess>,
    now: DateTime<Utc>,
) -> LinkState {
    let links = match holder.peer_links().await {
        Ok(list) => list.links,
        Err(e) if e.is_not_found() => return LinkState::Blocked(Blocker::HolderNeedsUpdate),
        Err(e) => return LinkState::Blocked(Blocker::Failed(e.to_string())),
    };
    if links
        .iter()
        .any(|l| l.environment_id == target_d.environment_id && live(l, now))
    {
        return LinkState::Kept;
    }
    let Some(access) = access else {
        return LinkState::Blocked(Blocker::NotLinked);
    };
    if !target_d.peer_links {
        return LinkState::Blocked(Blocker::TargetNeedsUpdate);
    }
    let urls = reachable_urls(target_d);
    if urls.is_empty() {
        return LinkState::Blocked(Blocker::TargetUnreachableAddress);
    }
    let request = PairingCodeRequest {
        scopes: None,
        peer_link: Some(access),
    };
    let mut last = Blocker::TargetUnreachableAddress;
    for url in urls {
        // A code is single use: one per attempt.
        let code = match target.issue_scoped_code(&request).await {
            Ok(issued) => issued.code,
            Err(e) if e.is_not_found() => return LinkState::Blocked(Blocker::TargetNeedsUpdate),
            Err(e) => return LinkState::Blocked(Blocker::Failed(e.to_string())),
        };
        let link = LinkEnvironmentRequest {
            url,
            pairing_code: code,
            access,
        };
        match holder.link_environment(&link).await {
            Ok(_) => return LinkState::Linked,
            // The holder could not reach that address: try the next one.
            Err(ClientError::Api { status: 502, .. }) => {
                last = Blocker::TargetUnreachableAddress;
            }
            Err(e) if e.is_not_found() => return LinkState::Blocked(Blocker::HolderNeedsUpdate),
            Err(e) => last = Blocker::Failed(e.to_string()),
        }
    }
    LinkState::Blocked(last)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connection::{Connection, Token};
    use crate::test_http::{Seen, serve_scripted};

    fn client(base: &str) -> Client {
        Client::new(Connection {
            base_url: base.to_string(),
            token: Token::new("icd_test").unwrap(),
            token_source: "test".into(),
        })
        .unwrap()
    }

    const MAC: &str = r#"{"environment_id":"env-mac","label":"Mac","server_version":"1","protocol_version":1,"pairing":["one_time_code","tailnet_identity"],"tailnet_url":"https://mac.tail1.ts.net:8443","peer_links":true}"#;
    const MAC_NO_TAILNET: &str = r#"{"environment_id":"env-mac","label":"Mac","server_version":"1","protocol_version":1,"pairing":["one_time_code"],"tailnet_url":null,"addresses":["http://192.168.1.4:3000"],"peer_links":true}"#;
    const FEDORA: &str = r#"{"environment_id":"env-fedora","label":"Fedora","server_version":"1","protocol_version":1,"pairing":["tailnet_identity"],"tailnet_url":"https://fedora.tail1.ts.net","peer_links":true}"#;
    const NO_LINKS: &str = r#"{"links":[]}"#;
    const CODE: &str = r#"{"code":"7KQ2-M9XD-4TRA","expires_at":"2099-01-01T00:00:00Z","scopes":[],"peer_link":"operate"}"#;

    fn link_to(env: &'static str, expires: &str) -> String {
        format!(
            r#"{{"links":[{{"environment_id":"{env}","label":"x","urls":["https://x"],"access":"operate","linked_at":"2026-01-01T00:00:00Z","expires_at":"{expires}","preference":"normal","revoked":false}}]}}"#
        )
    }

    const LINKED_FEDORA: &str = r#"{"environment_id":"env-fedora","label":"Fedora","urls":["https://fedora.tail1.ts.net"],"access":"operate","linked_at":"2026-01-01T00:00:00Z","expires_at":"2099-01-01T00:00:00Z"}"#;
    const LINKED_MAC: &str = r#"{"environment_id":"env-mac","label":"Mac","urls":["https://mac.tail1.ts.net:8443"],"access":"operate","linked_at":"2026-01-01T00:00:00Z","expires_at":"2099-01-01T00:00:00Z"}"#;

    fn leak(s: String) -> &'static str {
        Box::leak(s.into_boxed_str())
    }

    fn link_posts(seen: &[Seen]) -> Vec<serde_json::Value> {
        seen.iter()
            .filter(|s| s.line.starts_with("POST /api/peer-links"))
            .map(|s| serde_json::from_str(&s.body).unwrap())
            .collect()
    }

    /// Neither side is linked: each redeems a code made on the other, at the
    /// other's advertised address with its real port.
    #[tokio::test]
    async fn both_directions_are_linked_at_each_others_tailnet_address() {
        let (mac, mac_seen) = serve_scripted(vec![
            ("/.well-known/ironclaw/environment", vec![(200, MAC)]),
            (
                "/api/peer-links",
                vec![(200, NO_LINKS), (200, LINKED_FEDORA)],
            ),
            ("/api/auth/pairing-codes", vec![(200, CODE)]),
        ])
        .await;
        let (fedora, fedora_seen) = serve_scripted(vec![
            ("/.well-known/ironclaw/environment", vec![(200, FEDORA)]),
            ("/api/peer-links", vec![(200, NO_LINKS), (200, LINKED_MAC)]),
            ("/api/auth/pairing-codes", vec![(200, CODE)]),
        ])
        .await;
        let both = link_both_ways(&client(&mac), &client(&fedora), PeerLinkAccess::Operate)
            .await
            .unwrap();
        assert_eq!(both.here_to_there, LinkState::Linked);
        assert_eq!(both.there_to_here, LinkState::Linked);

        let mac_posts = link_posts(&mac_seen.lock().unwrap());
        assert_eq!(mac_posts.len(), 1);
        assert_eq!(mac_posts[0]["url"], "https://fedora.tail1.ts.net");
        assert_eq!(mac_posts[0]["pairing_code"], "7KQ2-M9XD-4TRA");
        let fedora_posts = link_posts(&fedora_seen.lock().unwrap());
        assert_eq!(
            fedora_posts[0]["url"], "https://mac.tail1.ts.net:8443",
            "the Mac's tailnet address keeps its port"
        );
        // Each code was made for a peer link, not a device.
        let code_ask = fedora_seen
            .lock()
            .unwrap()
            .iter()
            .find(|s| s.line.starts_with("POST /api/auth/pairing-codes"))
            .map(|s| serde_json::from_str::<serde_json::Value>(&s.body).unwrap())
            .unwrap();
        assert_eq!(code_ask["peer_link"], "operate");
    }

    /// A live link is kept as it is; one about to lapse is linked again.
    #[tokio::test]
    async fn a_working_link_is_never_replaced() {
        let (mac, mac_seen) = serve_scripted(vec![
            ("/.well-known/ironclaw/environment", vec![(200, MAC)]),
            (
                "/api/peer-links",
                vec![(200, leak(link_to("env-fedora", "2099-01-01T00:00:00Z")))],
            ),
            ("/api/auth/pairing-codes", vec![(200, CODE)]),
        ])
        .await;
        let soon = (Utc::now() + Duration::hours(2)).to_rfc3339();
        let (fedora, _) = serve_scripted(vec![
            ("/.well-known/ironclaw/environment", vec![(200, FEDORA)]),
            (
                "/api/peer-links",
                vec![(200, leak(link_to("env-mac", &soon))), (200, LINKED_MAC)],
            ),
            ("/api/auth/pairing-codes", vec![(200, CODE)]),
        ])
        .await;
        let both = link_both_ways(&client(&mac), &client(&fedora), PeerLinkAccess::Operate)
            .await
            .unwrap();
        assert_eq!(both.here_to_there, LinkState::Kept);
        assert_eq!(
            both.there_to_here,
            LinkState::Linked,
            "renewed before it lapses"
        );
        assert!(link_posts(&mac_seen.lock().unwrap()).is_empty());
    }

    /// A Mac without Tailscale access advertises no address the other can
    /// reach: that direction says so instead of failing silently, and the
    /// other direction still links.
    #[tokio::test]
    async fn a_side_without_tailscale_access_blocks_only_its_direction() {
        let (mac, _) = serve_scripted(vec![
            (
                "/.well-known/ironclaw/environment",
                vec![(200, MAC_NO_TAILNET)],
            ),
            (
                "/api/peer-links",
                vec![(200, NO_LINKS), (200, LINKED_FEDORA)],
            ),
            ("/api/auth/pairing-codes", vec![(200, CODE)]),
        ])
        .await;
        let (fedora, fedora_seen) = serve_scripted(vec![
            ("/.well-known/ironclaw/environment", vec![(200, FEDORA)]),
            ("/api/peer-links", vec![(200, NO_LINKS)]),
            ("/api/auth/pairing-codes", vec![(200, CODE)]),
        ])
        .await;
        let both = link_both_ways(&client(&mac), &client(&fedora), PeerLinkAccess::Operate)
            .await
            .unwrap();
        assert_eq!(both.here_to_there, LinkState::Linked);
        assert_eq!(
            both.there_to_here,
            LinkState::Blocked(Blocker::TargetUnreachableAddress)
        );
        assert!(link_posts(&fedora_seen.lock().unwrap()).is_empty());
    }

    /// An older backend on either side says it needs an update.
    #[tokio::test]
    async fn an_older_backend_is_named() {
        let (mac, _) = serve_scripted(vec![
            ("/.well-known/ironclaw/environment", vec![(200, MAC)]),
            ("/api/peer-links", vec![(404, r#"{"error":"not_found"}"#)]),
        ])
        .await;
        let (fedora, _) = serve_scripted(vec![
            ("/.well-known/ironclaw/environment", vec![(200, FEDORA)]),
            ("/api/peer-links", vec![(200, NO_LINKS)]),
            (
                "/api/auth/pairing-codes",
                vec![(404, r#"{"error":"not_found"}"#)],
            ),
        ])
        .await;
        let both = link_both_ways(&client(&mac), &client(&fedora), PeerLinkAccess::Operate)
            .await
            .unwrap();
        assert_eq!(
            both.here_to_there,
            LinkState::Blocked(Blocker::HolderNeedsUpdate)
        );
        assert_eq!(
            both.there_to_here,
            LinkState::Blocked(Blocker::TargetNeedsUpdate)
        );
    }

    /// A check makes nothing: a live link is kept, a missing one is
    /// `NotLinked`, and no code is asked for on either side.
    #[tokio::test]
    async fn a_check_never_makes_a_link() {
        let (mac, mac_seen) = serve_scripted(vec![
            ("/.well-known/ironclaw/environment", vec![(200, MAC)]),
            (
                "/api/peer-links",
                vec![(200, leak(link_to("env-fedora", "2099-01-01T00:00:00Z")))],
            ),
        ])
        .await;
        let (fedora, fedora_seen) = serve_scripted(vec![
            ("/.well-known/ironclaw/environment", vec![(200, FEDORA)]),
            ("/api/peer-links", vec![(200, NO_LINKS)]),
        ])
        .await;
        let both = check_both_ways(&client(&mac), &client(&fedora))
            .await
            .unwrap();
        assert_eq!(both.here_to_there, LinkState::Kept);
        assert_eq!(both.there_to_here, LinkState::Blocked(Blocker::NotLinked));
        for seen in [&mac_seen, &fedora_seen] {
            assert!(
                seen.lock()
                    .unwrap()
                    .iter()
                    .all(|s| !s.line.starts_with("POST")),
                "nothing was asked for or made"
            );
        }
    }

    /// Only a session the other computer paired by tailnet identity counts
    /// as the owner's own computer.
    #[tokio::test]
    async fn owner_paired_reads_how_this_app_paired_there() {
        let device = |by: &str, current: bool| {
            leak(format!(
                r#"{{"devices":[{{"device_id":"{}","label":"Mac","os":"macOS","app_version":"1","paired_by":"{by}","created_at":"2026-01-01T00:00:00Z","last_seen_at":null,"revoked_at":null,"current":{current}}}]}}"#,
                "d".repeat(32)
            ))
        };
        for (body, own) in [
            (device("tailnet_identity", true), true),
            (device("one_time_code", true), false),
            (device("tailnet_identity", false), false),
        ] {
            let (there, _) = serve_scripted(vec![("/api/auth/devices", vec![(200, body)])]).await;
            assert_eq!(owner_paired(&client(&there)).await, own, "{body}");
        }
        let (refused, _) = serve_scripted(vec![(
            "/api/auth/devices",
            vec![(403, r#"{"error":"forbidden"}"#)],
        )])
        .await;
        assert!(!owner_paired(&client(&refused)).await);
    }

    #[test]
    fn only_https_addresses_are_offered_tailnet_first() {
        let d: EnvironmentDescriptor = serde_json::from_str(
            r#"{"environment_id":"e","label":"x","server_version":"1","protocol_version":1,"pairing":[],"tailnet_url":"https://a.ts.net:8443/","addresses":["http://100.64.0.2:3000","https://a.ts.net:8443","https://lan.example"],"peer_links":true}"#,
        )
        .unwrap();
        assert_eq!(
            reachable_urls(&d),
            vec!["https://a.ts.net:8443", "https://lan.example"]
        );
    }
}
