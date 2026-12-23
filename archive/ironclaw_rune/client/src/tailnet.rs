//! Finding IronClaw on the user's tailnet: `tailscale status --json` lists
//! this machine's Tailscale state and peers, and each online peer's descriptor
//! is probed at `https://<MagicDNS name>[:port]/.well-known/ironclaw/environment`
//! on every port `zlo remote enable` may pick ([`SERVE_HTTPS_PORTS`]): when
//! another program (T3 Code, say) already serves 443, ZLO sits on 8443.
//!
//! On macOS the CLI may be the app's own binary
//! (`/Applications/Tailscale.app/Contents/MacOS/Tailscale`) or a Homebrew
//! binary (`/opt/homebrew/bin/tailscale`, `/usr/local/bin/tailscale`) that is
//! not on a GUI app's minimal `PATH`. Tailscale missing or stopped is not an
//! error: discovery is simply empty, and [`TailscaleState`] explains why.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use ironclaw_product_contracts::environment_access::EnvironmentDescriptor;
use serde::Deserialize;

use crate::environment_calls::{PROBE_TIMEOUT, fetch_descriptor};

const MAC_APP_CLI: &str = "/Applications/Tailscale.app/Contents/MacOS/Tailscale";

/// Standard fallback paths checked when `tailscale` is not on `PATH` (for
/// example, when a macOS GUI app launches from Finder/Dock with a minimal
/// `PATH`).
const FALLBACK_CLIS: &[&str] = &[
    MAC_APP_CLI,
    "/opt/homebrew/bin/tailscale",
    "/usr/local/bin/tailscale",
    "/usr/bin/tailscale",
];

/// A `Command` for the Tailscale CLI at `cli`. `TAILSCALE_BE_CLI=1` makes the
/// macOS app's binary act as the CLI when started from a GUI app (ZLO): without
/// it, it tries to open the Tailscale GUI, prints nothing and fails, and a
/// running Tailscale read as stopped.
pub fn command(cli: &Path) -> std::process::Command {
    let mut cmd = std::process::Command::new(cli);
    cmd.env("TAILSCALE_BE_CLI", "1");
    cmd
}

/// This machine's Tailscale identity and capabilities when running.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TailnetSelfInfo {
    /// MagicDNS name without the trailing dot (`studio.tailabc123.ts.net`),
    /// empty when MagicDNS is disabled.
    pub dns_name: String,
    pub host_name: String,
    /// Tailnet DNS suffix (`tailabc123.ts.net`), empty when MagicDNS is off.
    pub tailnet_name: String,
    /// Signed-in Tailscale login (`owner@example.com`), when reported.
    pub login_name: Option<String>,
    /// This machine's tailnet IP addresses.
    pub ips: Vec<std::net::IpAddr>,
    /// True when Tailscale HTTPS certificates are enabled (`CertDomains` is
    /// non-empty), which `tailscale serve --https=...` requires.
    pub https_ready: bool,
    pub version: String,
}

/// Live state of Tailscale on this machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TailscaleState {
    /// No `tailscale` CLI found on `PATH`, the macOS app bundle, or Homebrew.
    NotInstalled,
    /// Installed, but not signed in (`NeedsLogin` / `NeedsMachineAuth`).
    NeedsLogin,
    /// Starting up (`Starting`).
    Starting,
    /// Stopped or in another non-running state.
    Stopped { state: String },
    /// Running and connected to a tailnet.
    Running(TailnetSelfInfo),
}

impl TailscaleState {
    pub fn is_running(&self) -> bool {
        matches!(self, Self::Running(_))
    }

    pub fn self_info(&self) -> Option<&TailnetSelfInfo> {
        match self {
            Self::Running(info) => Some(info),
            _ => None,
        }
    }
}

/// Complete snapshot from one `tailscale status --json` call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TailnetSnapshot {
    pub state: TailscaleState,
    pub peers: Vec<Peer>,
}

/// One machine on the tailnet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Peer {
    /// MagicDNS name without the trailing dot (`studio.tailabc123.ts.net`).
    pub dns_name: String,
    pub host_name: String,
    pub online: bool,
    /// Its tailnet addresses (`TailscaleIPs`).
    pub addresses: Vec<std::net::IpAddr>,
    /// Reported OS (`macOS`, `linux`, `iOS`, `android`, `windows`, …).
    pub os: String,
    /// True when this peer belongs to the same Tailscale user as `Self`.
    pub is_self_owner: bool,
}

impl Peer {
    pub fn origin(&self) -> String {
        format!("https://{}", self.dns_name)
    }
}

/// HTTPS ports `zlo remote enable` picks from, in its order
/// (`AUTO_HTTPS_PORTS` in `crates/app/ironclaw_cli/src/commands/remote.rs`;
/// keep the two lists the same).
pub const SERVE_HTTPS_PORTS: [u16; 6] = [443, 8443, 10000, 8444, 9443, 3443];

/// The addresses a peer's ZLO may answer at, in [`SERVE_HTTPS_PORTS`] order.
pub fn peer_origins(peer: &Peer) -> Vec<String> {
    SERVE_HTTPS_PORTS
        .iter()
        .map(|&port| match port {
            443 => peer.origin(),
            port => format!("{}:{port}", peer.origin()),
        })
        .collect()
}

/// An online peer that answered as an IronClaw environment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub peer: Peer,
    pub descriptor: EnvironmentDescriptor,
    /// Where it answered (`https://studio.ts.net:8443` when another program
    /// holds 443): pair and connect here.
    pub origin: String,
}

/// What discovery learned.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Discovery {
    /// Every peer, online or not (offline ones mark saved computers asleep).
    pub peers: Vec<Peer>,
    pub found: Vec<Found>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Status {
    #[serde(default)]
    version: String,
    #[serde(default)]
    backend_state: String,
    #[serde(default, rename = "MagicDNSSuffix")]
    magic_dns_suffix: String,
    #[serde(default)]
    cert_domains: Vec<String>,
    #[serde(default, rename = "Self")]
    self_node: Option<StatusPeer>,
    #[serde(default)]
    peer: Option<HashMap<String, StatusPeer>>,
    #[serde(default)]
    user: Option<HashMap<String, StatusUser>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct StatusPeer {
    #[serde(default, rename = "DNSName")]
    dns_name: String,
    #[serde(default)]
    host_name: String,
    #[serde(default, rename = "OS")]
    os: String,
    #[serde(default)]
    online: bool,
    #[serde(default, rename = "UserID")]
    user_id: Option<i64>,
    #[serde(default, rename = "TailscaleIPs")]
    tailscale_ips: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct StatusUser {
    #[serde(default)]
    login_name: Option<String>,
}

/// Parse a `tailscale status --json` document into a full [`TailnetSnapshot`].
pub fn parse_snapshot(json: &[u8]) -> Result<TailnetSnapshot, serde_json::Error> {
    let status: Status = serde_json::from_slice(json)?;
    match status.backend_state.as_str() {
        "Running" => {
            let self_node = status.self_node.as_ref();
            let self_user_id = self_node.and_then(|n| n.user_id);
            let login_name = self_user_id
                .and_then(|id| {
                    status
                        .user
                        .as_ref()
                        .and_then(|users| users.get(&id.to_string()))
                })
                .and_then(|u| u.login_name.clone())
                .filter(|s| !s.is_empty());
            let self_info = TailnetSelfInfo {
                dns_name: self_node
                    .map(|n| n.dns_name.trim_end_matches('.').to_ascii_lowercase())
                    .unwrap_or_default(),
                host_name: self_node.map(|n| n.host_name.clone()).unwrap_or_default(),
                tailnet_name: status
                    .magic_dns_suffix
                    .trim_end_matches('.')
                    .to_ascii_lowercase(),
                login_name,
                ips: self_node
                    .map(|n| {
                        n.tailscale_ips
                            .iter()
                            .filter_map(|ip| ip.parse().ok())
                            .collect()
                    })
                    .unwrap_or_default(),
                https_ready: status.cert_domains.iter().any(|d| !d.trim().is_empty()),
                version: status.version,
            };
            let mut peers: Vec<Peer> = status
                .peer
                .unwrap_or_default()
                .into_values()
                .filter_map(|p| {
                    let dns = p.dns_name.trim_end_matches('.').to_ascii_lowercase();
                    (!dns.is_empty()).then_some(Peer {
                        dns_name: dns,
                        host_name: p.host_name,
                        online: p.online,
                        addresses: p
                            .tailscale_ips
                            .iter()
                            .filter_map(|ip| ip.parse().ok())
                            .collect(),
                        os: p.os,
                        is_self_owner: self_user_id.is_some() && p.user_id == self_user_id,
                    })
                })
                .collect();
            peers.sort_by(|a, b| a.dns_name.cmp(&b.dns_name));
            Ok(TailnetSnapshot {
                state: TailscaleState::Running(self_info),
                peers,
            })
        }
        "NeedsLogin" | "NeedsMachineAuth" => Ok(TailnetSnapshot {
            state: TailscaleState::NeedsLogin,
            peers: Vec::new(),
        }),
        "Starting" => Ok(TailnetSnapshot {
            state: TailscaleState::Starting,
            peers: Vec::new(),
        }),
        other => Ok(TailnetSnapshot {
            state: TailscaleState::Stopped {
                state: if other.is_empty() {
                    "Stopped".into()
                } else {
                    other.into()
                },
            },
            peers: Vec::new(),
        }),
    }
}

/// The peers of a `tailscale status --json` document; `None` when
/// Tailscale is not running (`BackendState` other than `Running`).
pub fn parse_status(json: &[u8]) -> Result<Option<Vec<Peer>>, serde_json::Error> {
    let snap = parse_snapshot(json)?;
    Ok(snap.state.is_running().then_some(snap.peers))
}

/// `tailscale` on `PATH`, else the macOS app's binary or standard Homebrew /
/// system paths.
pub fn find_cli() -> Option<PathBuf> {
    let fallbacks: Vec<&Path> = FALLBACK_CLIS.iter().map(Path::new).collect();
    find_cli_in_paths(std::env::var_os("PATH").as_deref(), &fallbacks)
}

fn find_cli_in_paths(path: Option<&std::ffi::OsStr>, fallbacks: &[&Path]) -> Option<PathBuf> {
    if let Some(path) = path {
        for dir in std::env::split_paths(path) {
            let candidate = dir.join("tailscale");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    fallbacks
        .iter()
        .find(|p| p.is_file())
        .map(|p| p.to_path_buf())
}

#[cfg(test)]
fn find_cli_in(path: Option<&std::ffi::OsStr>, app: &Path) -> Option<PathBuf> {
    find_cli_in_paths(path, &[app])
}

/// Run `tailscale status --json` (blocking: call off the UI thread) and return
/// the full [`TailnetSnapshot`] including why Tailscale is unavailable if not
/// running.
pub fn status_snapshot() -> TailnetSnapshot {
    let Some(cli) = find_cli() else {
        return TailnetSnapshot {
            state: TailscaleState::NotInstalled,
            peers: Vec::new(),
        };
    };
    let out = match command(&cli)
        .args(["status", "--json"])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
    {
        Ok(out) => out,
        Err(e) => {
            tracing::debug!(error = %e, "tailscale status did not run");
            return TailnetSnapshot {
                state: TailscaleState::Stopped {
                    state: "Unavailable".into(),
                },
                peers: Vec::new(),
            };
        }
    };
    // A stopped Tailscale exits non-zero but still prints its state JSON.
    match parse_snapshot(&out.stdout) {
        Ok(snap) => snap,
        Err(e) => {
            tracing::debug!(error = %e, "tailscale status unreadable");
            TailnetSnapshot {
                state: TailscaleState::Stopped {
                    state: "Stopped".into(),
                },
                peers: Vec::new(),
            }
        }
    }
}

/// Run `tailscale status --json` (blocking: call off the UI thread).
/// `None` when Tailscale is missing, stopped, or its answer unreadable.
pub fn status_peers() -> Option<Vec<Peer>> {
    let snap = status_snapshot();
    snap.state.is_running().then_some(snap.peers)
}

/// Every address of every peer on this Mac's tailnet right now (blocking).
/// Empty when Tailscale is off: learned plain-http routes are then skipped.
pub fn peer_addresses() -> Vec<std::net::IpAddr> {
    status_peers()
        .unwrap_or_default()
        .into_iter()
        .flat_map(|p| p.addresses)
        .collect()
}

/// Peers probed at the same time.
const PROBE_CONCURRENCY: usize = 8;

/// Probe the online peers, [`PROBE_CONCURRENCY`] at a time, each within
/// [`PROBE_TIMEOUT`].
pub async fn probe(peers: Vec<Peer>) -> Discovery {
    use futures::StreamExt;
    let online: Vec<Peer> = peers.iter().filter(|p| p.online).cloned().collect();
    let probes: Vec<_> = online
        .into_iter()
        .map(|peer| async move {
            let (origin, descriptor) = first_answering(peer_origins(&peer)).await?;
            Some(Found {
                peer,
                descriptor,
                origin,
            })
        })
        .collect();
    let found = futures::stream::iter(probes)
        .buffered(PROBE_CONCURRENCY)
        .collect::<Vec<_>>()
        .await
        .into_iter()
        .flatten()
        .collect();
    Discovery { peers, found }
}

/// The first of `origins` to answer as an IronClaw environment. All are
/// asked at once and the rest are dropped on the first answer, so a dead or
/// filtered port never holds a peer for the full [`PROBE_TIMEOUT`].
async fn first_answering(origins: Vec<String>) -> Option<(String, EnvironmentDescriptor)> {
    use futures::StreamExt;
    let mut probes: futures::stream::FuturesUnordered<_> = origins
        .into_iter()
        .map(|origin| async move {
            // silent-ok: a port without IronClaw (or another program) is simply skipped
            let descriptor = fetch_descriptor(&origin, PROBE_TIMEOUT).await.ok()?;
            Some((origin, descriptor))
        })
        .collect();
    while let Some(answer) = probes.next().await {
        if answer.is_some() {
            return answer;
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Shaped like the dev Mac's output (plan, Phase 0 item 4).
    const STATUS: &str = r#"{
      "Version": "1.104.1",
      "BackendState": "Running",
      "MagicDNSSuffix": "tailabc123.ts.net",
      "CertDomains": ["loriks-macbook-pro.tailabc123.ts.net"],
      "Self": {"DNSName": "loriks-macbook-pro.tailabc123.ts.net.", "HostName": "Loriks-MacBook-Pro",
               "OS": "macOS", "Online": true, "UserID": 1, "TailscaleIPs": ["100.101.2.3"]},
      "Peer": {
        "nodekey:aa": {"DNSName": "studio.tailabc123.ts.net.", "HostName": "studio", "OS": "macOS", "Online": true, "UserID": 1},
        "nodekey:bb": {"DNSName": "mini.tailabc123.ts.net.", "HostName": "mini", "OS": "linux", "Online": false, "UserID": 2},
        "nodekey:cc": {"DNSName": "", "HostName": "phone", "OS": "iOS", "Online": true, "UserID": 1}
      },
      "User": {"1": {"LoginName": "you@example.com"}}
    }"#;

    #[test]
    fn status_lists_peers_with_the_trailing_dot_stripped() {
        let snap = parse_snapshot(STATUS.as_bytes()).unwrap();
        assert_eq!(
            snap.state,
            TailscaleState::Running(TailnetSelfInfo {
                dns_name: "loriks-macbook-pro.tailabc123.ts.net".into(),
                host_name: "Loriks-MacBook-Pro".into(),
                tailnet_name: "tailabc123.ts.net".into(),
                login_name: Some("you@example.com".into()),
                ips: vec!["100.101.2.3".parse().unwrap()],
                https_ready: true,
                version: "1.104.1".into(),
            })
        );
        assert_eq!(
            snap.peers,
            vec![
                Peer {
                    dns_name: "mini.tailabc123.ts.net".into(),
                    host_name: "mini".into(),
                    online: false,
                    addresses: Vec::new(),
                    os: "linux".into(),
                    is_self_owner: false,
                },
                Peer {
                    dns_name: "studio.tailabc123.ts.net".into(),
                    host_name: "studio".into(),
                    online: true,
                    addresses: Vec::new(),
                    os: "macOS".into(),
                    is_self_owner: true,
                },
            ]
        );
        assert_eq!(snap.peers[1].origin(), "https://studio.tailabc123.ts.net");
    }

    #[test]
    fn non_running_states_classify_cleanly() {
        let stopped = r#"{"BackendState": "Stopped", "Peer": null}"#;
        assert_eq!(
            parse_snapshot(stopped.as_bytes()).unwrap().state,
            TailscaleState::Stopped {
                state: "Stopped".into()
            }
        );
        assert_eq!(parse_status(stopped.as_bytes()).unwrap(), None);

        let needs_login = r#"{"BackendState": "NeedsLogin"}"#;
        assert_eq!(
            parse_snapshot(needs_login.as_bytes()).unwrap().state,
            TailscaleState::NeedsLogin
        );

        let starting = r#"{"BackendState": "Starting"}"#;
        assert_eq!(
            parse_snapshot(starting.as_bytes()).unwrap().state,
            TailscaleState::Starting
        );

        let no_peers = r#"{"BackendState": "Running"}"#;
        assert_eq!(parse_status(no_peers.as_bytes()).unwrap(), Some(vec![]));
        assert!(parse_status(b"not json").is_err());
    }

    #[test]
    fn the_cli_runs_in_cli_mode() {
        let cmd = command(Path::new(MAC_APP_CLI));
        assert!(
            cmd.get_envs()
                .any(|(k, v)| k == "TAILSCALE_BE_CLI" && v == Some(std::ffi::OsStr::new("1")))
        );
    }

    #[test]
    fn the_cli_is_found_on_path_before_the_app() {
        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().join("Tailscale");
        assert_eq!(find_cli_in(None, &app), None);
        std::fs::write(&app, b"").unwrap();
        assert_eq!(find_cli_in(None, &app), Some(app.clone()));
        let bin = dir.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        std::fs::write(bin.join("tailscale"), b"").unwrap();
        let path = std::env::join_paths([&bin]).unwrap();
        assert_eq!(find_cli_in(Some(&path), &app), Some(bin.join("tailscale")));
    }

    #[test]
    fn every_port_remote_enable_picks_is_probed() {
        let peer = Peer {
            dns_name: "loriks-macbook-pro.tail1.ts.net".into(),
            host_name: "loriks-macbook-pro".into(),
            online: true,
            addresses: Vec::new(),
            os: "macOS".into(),
            is_self_owner: true,
        };
        let origins = peer_origins(&peer);
        assert_eq!(origins[0], "https://loriks-macbook-pro.tail1.ts.net");
        assert_eq!(origins[1], "https://loriks-macbook-pro.tail1.ts.net:8443");
        assert_eq!(origins.len(), SERVE_HTTPS_PORTS.len());
    }

    /// 2026-12-15: T3 Code served 443 on the Mac, ZLO sat on 8443, and the
    /// Fedora box never saw the Mac (only 443 was probed).
    #[tokio::test]
    async fn another_program_on_443_does_not_hide_zlo_on_the_next_port() {
        use crate::test_http::serve;
        let (other, _) = serve(200, "<!doctype html><html>T3 Code</html>").await;
        let (zlo, _) = serve(
            200,
            r#"{"environment_id":"e","label":"Mac","server_version":"1.2.0","protocol_version":1,"pairing":["tailnet_identity"],"tailnet_url":null}"#,
        )
        .await;
        let (origin, d) = first_answering(vec![other, zlo.clone()]).await.unwrap();
        assert_eq!(origin, zlo);
        assert_eq!(d.label, "Mac");
    }

    /// A filtered port (accepts, never answers) listed first must not hold
    /// the probe for the full [`PROBE_TIMEOUT`] once another port answers.
    #[tokio::test]
    async fn a_silent_port_does_not_delay_the_one_that_answers() {
        use crate::test_http::serve;
        let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let silent_origin = format!("http://{}", silent.local_addr().unwrap());
        tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((sock, _)) = silent.accept().await {
                held.push(sock);
            }
        });
        let (zlo, _) = serve(
            200,
            r#"{"environment_id":"e","label":"Mac","server_version":"1.2.0","protocol_version":1,"pairing":["tailnet_identity"],"tailnet_url":null}"#,
        )
        .await;
        let started = std::time::Instant::now();
        let (origin, _) = first_answering(vec![silent_origin, zlo.clone()])
            .await
            .unwrap();
        assert_eq!(origin, zlo);
        assert!(
            started.elapsed() < PROBE_TIMEOUT / 2,
            "{:?}",
            started.elapsed()
        );
    }

    #[tokio::test]
    async fn offline_peers_are_never_probed() {
        let peers = vec![Peer {
            dns_name: "mini.invalid".into(),
            host_name: "mini".into(),
            online: false,
            addresses: Vec::new(),
            os: "linux".into(),
            is_self_owner: true,
        }];
        let d = probe(peers.clone()).await;
        assert_eq!(d.peers, peers);
        assert!(d.found.is_empty());
    }
}
