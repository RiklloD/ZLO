//! Remote-environment wiring for `zlo serve`: the environment-access
//! routes, the device-token authenticator, and — while `[remote]` is
//! enabled — the loopback identity listener `tailscale serve` targets.
//!
//! `serve.rs` calls these in order; the routes and authenticator are
//! always mounted (one-time-code pairing needs no Tailscale), the identity
//! listener only when `[remote] enabled = true`. Both listeners are
//! loopback: the identity listener always binds `127.0.0.1`, and the main
//! listener keeps `serve`'s own loopback rule unchanged.

use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Context as _;
use ironclaw_composition::host_api::UserId;
use ironclaw_config::{RebornConfigFile, RemoteSettings};
use ironclaw_product_contracts::environment_access::EnvironmentAccessService;
use ironclaw_webui::{
    BoundWebuiListener, DeviceTokenAuthenticator, EnvironmentAccessRouteConfig,
    RebornWebuiServeError, RemoteAccessPolicy, SplitRouteMount, WebuiAuthenticator, bind_webui_v2,
    environment_access_route_mount,
};

/// `[remote]` resolved for this start, with the local-account check done.
#[derive(Clone)]
pub(crate) struct RemoteServePlan {
    settings: RemoteSettings,
    other_accounts: bool,
    /// Where `[remote]` is read again: `remote disable` and `remote enable`
    /// write it while this backend runs.
    config_path: PathBuf,
}

impl RemoteServePlan {
    /// `None` unless `[remote] enabled = true`. Other OS login accounts are
    /// checked on every start (one created after `remote enable` still turns
    /// one-click pairing off); when the check itself fails, one-click stays
    /// off rather than trusting an unknown machine.
    pub(crate) fn from_config(
        config_file: Option<&RebornConfigFile>,
        config_path: &Path,
    ) -> Option<Self> {
        let settings = config_file
            .and_then(|file| file.remote.as_ref())
            .and_then(|remote| remote.resolve())?;
        let other_accounts = match crate::host_info::detect_other_login_accounts() {
            Ok(accounts) => !accounts.is_empty(),
            Err(error) => {
                tracing::warn!(
                    target: "ironclaw::reborn::cli::serve",
                    %error,
                    "could not check for other local login accounts; one-click tailnet pairing stays off"
                );
                true
            }
        };
        Some(Self {
            settings,
            other_accounts,
            config_path: config_path.to_path_buf(),
        })
    }

    /// How `[remote]` stands now. `None` once it was turned off, and while it
    /// names another identity port than the one this backend listens on: the
    /// tailnet address leads nowhere then until the next start.
    fn policy(&self) -> Option<RemoteAccessPolicy> {
        let file = match RebornConfigFile::load(&self.config_path) {
            Ok(file) => file,
            Err(error) => {
                tracing::debug!(
                    target: "ironclaw::reborn::cli::serve",
                    %error,
                    "config.toml unreadable; remote access reads as off"
                );
                None
            }
        };
        let settings = file?.remote?.resolve()?;
        (settings.identity_port == self.settings.identity_port).then(|| RemoteAccessPolicy {
            one_click: settings.one_click(self.other_accounts),
            tailnet_url: settings.tailnet_url,
            owner_logins: settings.owner_logins,
        })
    }

    fn identity_addr(&self) -> SocketAddr {
        SocketAddr::from((Ipv4Addr::LOCALHOST, self.settings.identity_port))
    }
}

/// The device-token authenticator in front of `fallback` (the master token
/// and session chain). A live `icd_` token is the operator, like the master
/// token.
pub(crate) fn device_token_authenticator(
    service: Arc<dyn EnvironmentAccessService>,
    operator: UserId,
    fallback: Arc<dyn WebuiAuthenticator>,
) -> Arc<dyn WebuiAuthenticator> {
    Arc::new(DeviceTokenAuthenticator::new(service, operator, fallback))
}

/// The descriptor, pairing and device routes. The descriptor also says
/// which commit this build is, whether `[update]` is set up, the private
/// listener's tailnet addresses, and whether peer links are answered.
/// Without a `plan` nothing listens for the tailnet until the next start,
/// whatever `[remote]` says meanwhile.
pub(crate) fn route_mount(
    service: Arc<dyn EnvironmentAccessService>,
    plan: Option<&RemoteServePlan>,
    self_update: &Arc<crate::commands::update::SourceSelfUpdate>,
    addresses: AdvertisedAddresses,
    peer_links: bool,
) -> SplitRouteMount {
    let plan = plan.cloned();
    let policy = Arc::new(move || plan.as_ref().and_then(RemoteServePlan::policy));
    environment_access_route_mount(EnvironmentAccessRouteConfig {
        service,
        server_version: env!("CARGO_PKG_VERSION").to_string(),
        remote: Arc::clone(&policy) as _,
        build_commit: crate::commands::update::current_build().commit,
        self_update: {
            let self_update = Arc::clone(self_update);
            Arc::new(move || self_update.configured())
        },
        // Turned off, the private listener ends with this backend too: no
        // client is to learn an address that is about to go.
        addresses: Arc::new(move || match policy() {
            Some(_) => addresses.current(),
            None => Vec::new(),
        }),
        peer_links,
    })
}

/// The private listener's addresses a client may learn as routes:
/// `http://<tailnet ip>:<private_port>`, refreshed in the background (the
/// tailnet address of a machine can change). Plain-http LAN addresses are
/// not advertised: a token never travels unencrypted.
#[derive(Clone, Default)]
pub(crate) struct AdvertisedAddresses(Arc<std::sync::RwLock<Vec<String>>>);

impl AdvertisedAddresses {
    fn current(&self) -> Vec<String> {
        self.0.read().map(|list| list.clone()).unwrap_or_default()
    }

    /// Keep the list fresh while the private listener runs. Ends with the
    /// runtime (the returned task is aborted at shutdown).
    pub(crate) fn spawn_refresh(&self, port: u16) -> tokio::task::JoinHandle<()> {
        let list = Arc::clone(&self.0);
        tokio::spawn(async move {
            loop {
                let found = tokio::task::spawn_blocking(move || tailnet_addresses(port))
                    .await
                    .unwrap_or_default();
                if let Ok(mut current) = list.write() {
                    *current = found;
                }
                tokio::time::sleep(std::time::Duration::from_secs(120)).await;
            }
        })
    }
}

fn tailnet_addresses(port: u16) -> Vec<String> {
    use crate::tailscale::TailscaleCli as _;
    let Some(cli) = crate::tailscale::SystemTailscale::locate() else {
        return Vec::new();
    };
    match cli.run(&["ip", "-4"]) {
        Ok(output) if output.success => output
            .stdout
            .lines()
            .filter_map(|line| line.trim().parse::<std::net::Ipv4Addr>().ok())
            .map(|ip| format!("http://{ip}:{port}"))
            .collect(),
        _ => Vec::new(),
    }
}

impl RemoteServePlan {
    /// `[remote] private_port`, when set.
    pub(crate) fn private_port(&self) -> Option<u16> {
        self.settings.private_port
    }
}

/// Bind `0.0.0.0:<private_port>`; [`ironclaw_webui::serve_private_listener`]
/// answers only loopback, private and tailnet peers on it.
pub(crate) async fn bind_private_listener(port: u16) -> anyhow::Result<BoundWebuiListener> {
    let addr = SocketAddr::from((Ipv4Addr::UNSPECIFIED, port));
    bind_webui_v2(addr).await.with_context(|| {
        format!(
            "failed to bind the private listener on {addr} ([remote].private_port); free the \
             port or remove private_port"
        )
    })
}

/// Bind `127.0.0.1:<identity_port>`. Fails the start when the port is
/// taken: the tailnet URL would otherwise reach whatever holds it.
pub(crate) async fn bind_identity_listener(
    plan: &RemoteServePlan,
) -> anyhow::Result<BoundWebuiListener> {
    let addr = plan.identity_addr();
    bind_webui_v2(addr).await.with_context(|| {
        format!(
            "failed to bind the remote identity listener on {addr} ([remote].identity_port); \
             free the port or run `zlo remote disable`"
        )
    })
}

/// Wait for the identity listener after the main one stopped. When the main
/// listener failed, nothing will signal the identity listener's shutdown,
/// so it is aborted instead.
pub(crate) async fn finish_identity_listener(
    task: tokio::task::JoinHandle<Result<(), RebornWebuiServeError>>,
    main_failed: bool,
) -> anyhow::Result<()> {
    if main_failed {
        task.abort();
    }
    match task.await {
        Ok(result) => result.context("remote identity listener failed"),
        Err(join) if join.is_cancelled() => Ok(()),
        Err(join) => Err(anyhow::anyhow!(
            "remote identity listener task panicked: {join}"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ironclaw_config::{RemoteSection, write_remote_section};

    fn section(enabled: bool, identity_port: u16) -> RemoteSection {
        RemoteSection {
            enabled: Some(enabled),
            identity_port: Some(identity_port),
            owner_logins: Some(vec!["owner@example.com".into()]),
            trust_local_users: Some(true),
            tailnet_url: Some("https://studio.tailabc123.ts.net".into()),
            https_port: Some(443),
            private_port: None,
        }
    }

    /// `remote disable` and `remote enable` only write `config.toml`; the
    /// backend that runs has to say what stands there, not what stood there
    /// when it started.
    #[test]
    fn policy_follows_the_config_while_the_backend_runs() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[webui]\nlisten_port = 3000\n").expect("seed");
        write_remote_section(&path, &section(true, 3001)).expect("enable");
        let file = RebornConfigFile::load(&path).expect("load");
        let plan = RemoteServePlan::from_config(file.as_ref(), &path).expect("enabled at start");
        let policy = plan.policy().expect("on");
        assert_eq!(policy.tailnet_url, "https://studio.tailabc123.ts.net");
        assert!(policy.one_click);

        write_remote_section(&path, &section(false, 3001)).expect("disable");
        assert!(plan.policy().is_none(), "off without a restart");

        write_remote_section(&path, &section(true, 3001)).expect("enable again");
        assert!(plan.policy().is_some(), "on again without a restart");

        // Another port is served now, and nothing of this backend is behind it.
        write_remote_section(&path, &section(true, 3002)).expect("move");
        assert!(plan.policy().is_none());

        std::fs::write(&path, "[remote").expect("break");
        assert!(plan.policy().is_none(), "unreadable reads as off");
    }
}
