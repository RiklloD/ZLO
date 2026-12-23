//! `zlo remote enable|status|disable` — reach this backend from the
//! owner's other machines over their tailnet.
//!
//! `enable` checks Tailscale, refuses Funnel and a port someone else
//! serves, records the owner's tailnet login, writes `[remote]`, and runs
//! `tailscale serve --bg --https=<port> http://127.0.0.1:<identity_port>`.
//! `disable` turns off only that one port (`serve --https=<port> off`, never
//! `serve reset`) and sets `enabled = false`. The backend itself stays on
//! loopback; `zlo serve` starts the identity listener on its next
//! start.

use std::net::{Ipv4Addr, SocketAddrV4, TcpStream};
use std::path::Path;
use std::time::Duration;

use anyhow::Context as _;
use clap::{Args, Subcommand};
use ironclaw_config::{
    DEFAULT_REMOTE_HTTPS_PORT, DEFAULT_REMOTE_IDENTITY_PORT, RebornConfigFile, RemoteSection,
    write_remote_section,
};
use serde::Serialize;

use crate::context::RebornCliContext;
use crate::tailscale::{self, SystemTailscale, TailscaleCli};

#[derive(Debug, Args)]
pub(crate) struct RemoteCommand {
    #[command(subcommand)]
    action: RemoteAction,
}

#[derive(Debug, Subcommand)]
enum RemoteAction {
    /// Publish this backend on your tailnet with `tailscale serve` (never Funnel).
    Enable {
        /// HTTPS port `tailscale serve` publishes. Left out, ZLO keeps the
        /// port it already serves on, or takes the first free one.
        #[arg(long)]
        https_port: Option<u16>,
        /// Allow one-click pairing even though other people have login
        /// accounts on this machine.
        #[arg(long)]
        trust_local_users: bool,
        /// Also answer tailnet and LAN peers directly on this port (every
        /// IPv4 interface; public addresses stay closed). For headless
        /// machines and linked environments.
        #[arg(long)]
        private_port: Option<u16>,
        /// Output `{"tailnet_url", "one_click", "restart_required"}` as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Show the remote-access configuration and serve state.
    Status {
        /// Output as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Stop publishing this backend on the tailnet.
    Disable,
}

impl RemoteCommand {
    pub(crate) fn execute(self, context: RebornCliContext) -> anyhow::Result<()> {
        let config_path = context.boot_config().home().config_file_path();
        match self.action {
            RemoteAction::Enable {
                https_port,
                trust_local_users,
                private_port,
                json,
            } => {
                let cli = locate()?;
                let other_accounts = crate::host_info::detect_other_login_accounts()?;
                let outcome = enable(
                    &cli,
                    &config_path,
                    EnableOptions {
                        https_port,
                        trust_local_users,
                        private_port,
                    },
                    &other_accounts,
                    identity_port_holder,
                )?;
                if json {
                    println!("{}", serde_json::to_string_pretty(&outcome)?);
                } else {
                    println!("Remote access enabled: {}", outcome.tailnet_url);
                    if outcome.one_click {
                        println!("One-click pairing is on for your tailnet login.");
                    } else if !other_accounts.is_empty() {
                        println!(
                            "One-click pairing is off: other login accounts exist on this machine \
                             ({}). Pair with `zlo pair`, or re-run with --trust-local-users.",
                            other_accounts.join(", ")
                        );
                    }
                    if outcome.restart_required {
                        println!("Restart `zlo serve` to start the identity listener.");
                    }
                }
                Ok(())
            }
            RemoteAction::Status { json } => {
                let cli = SystemTailscale::locate();
                let status = status(
                    cli.as_ref().map(|cli| cli as &dyn TailscaleCli),
                    &config_path,
                    &context,
                )?;
                if json {
                    println!("{}", serde_json::to_string_pretty(&status)?);
                } else {
                    print_status(&status);
                }
                Ok(())
            }
            RemoteAction::Disable => {
                let cli = locate()?;
                let turned_off = disable(&cli, &config_path)?;
                if turned_off {
                    println!("Remote access disabled; the tailnet port is no longer served.");
                } else {
                    println!("Remote access disabled.");
                }
                println!("Restart `zlo serve` to stop the identity listener.");
                Ok(())
            }
        }
    }
}

fn locate() -> anyhow::Result<SystemTailscale> {
    SystemTailscale::locate().ok_or_else(|| {
        anyhow::anyhow!(
            "Tailscale is not installed: no `tailscale` on PATH and no {}",
            tailscale::MACOS_APP_TAILSCALE
        )
    })
}

/// Who holds a loopback port.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PortHolder {
    /// Nothing listens.
    Free,
    /// A ZLO backend answers the environment descriptor there.
    Zlo,
    /// Another program listens.
    Other,
}

/// Ask `127.0.0.1:<port>` for the environment descriptor: only a ZLO
/// listener answers it with an `environment_id`.
fn identity_port_holder(port: u16) -> PortHolder {
    use std::io::{Read, Write};
    let timeout = Duration::from_millis(500);
    let Ok(mut stream) = TcpStream::connect_timeout(
        &SocketAddrV4::new(Ipv4Addr::LOCALHOST, port).into(),
        timeout,
    ) else {
        return PortHolder::Free;
    };
    let request = format!(
        "GET /.well-known/ironclaw/environment HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\
         Connection: close\r\n\r\n"
    );
    let mut answer = Vec::new();
    let asked = stream
        .set_read_timeout(Some(timeout))
        .and_then(|()| stream.set_write_timeout(Some(timeout)))
        .and_then(|()| stream.write_all(request.as_bytes()));
    if asked.is_ok() {
        // silent-ok: a listener that answers nothing readable is simply not ZLO
        stream.take(64 * 1024).read_to_end(&mut answer).ok();
    }
    if String::from_utf8_lossy(&answer).contains("\"environment_id\"") {
        PortHolder::Zlo
    } else {
        PortHolder::Other
    }
}

/// How many ports past the configured identity port are tried when another
/// program holds it.
const IDENTITY_PORT_SPAN: u16 = 20;

/// HTTPS ports tried in order when none is named. The phone app probes the
/// same list when a computer moves port, and so does the desktop app's
/// tailnet scan (`SERVE_HTTPS_PORTS` in `tools/ironclaw_blood/client/tailnet.blood`).
const AUTO_HTTPS_PORTS: [u16; 6] = [DEFAULT_REMOTE_HTTPS_PORT, 8443, 10000, 8444, 9443, 3443];

struct EnableOptions {
    /// `None` picks a port: see [`choose_https_port`].
    https_port: Option<u16>,
    trust_local_users: bool,
    private_port: Option<u16>,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
struct EnableOutcome {
    tailnet_url: String,
    one_click: bool,
    restart_required: bool,
}

fn load_remote(config_path: &Path) -> anyhow::Result<RemoteSection> {
    Ok(RebornConfigFile::load(config_path)
        .map_err(anyhow::Error::from)?
        .and_then(|file| file.remote)
        .unwrap_or_default())
}

fn enable(
    cli: &dyn TailscaleCli,
    config_path: &Path,
    options: EnableOptions,
    other_accounts: &[String],
    port_holder: impl Fn(u16) -> PortHolder,
) -> anyhow::Result<EnableOutcome> {
    if options.https_port == Some(0) {
        anyhow::bail!("--https-port must be greater than 0");
    }
    let me = tailscale::status(cli)?;
    if me.backend_state != "Running" {
        anyhow::bail!(
            "Tailscale is not running (state: {}). Start Tailscale and sign in, then retry.",
            me.backend_state
        );
    }
    if me.dns_name.is_empty() {
        anyhow::bail!(
            "Tailscale reports no MagicDNS name for this machine. Enable MagicDNS in your \
             Tailscale admin console (https://login.tailscale.com/admin/dns) and retry."
        );
    }
    if !me.https_ready {
        anyhow::bail!(
            "Tailscale HTTPS certificates are not enabled on your tailnet yet. Enable HTTPS \
             Certificates in your Tailscale admin console (https://login.tailscale.com/admin/dns) \
             and retry."
        );
    }
    let owner = me.login_name.ok_or_else(|| {
        anyhow::anyhow!("Tailscale reports no user login for this machine (tagged node?)")
    })?;

    let existing = load_remote(config_path)?;
    // `zlo serve` refuses to start when another program holds the identity
    // port, and the tailnet URL would reach that program: move past it.
    let configured_identity = existing
        .identity_port
        .unwrap_or(DEFAULT_REMOTE_IDENTITY_PORT);
    let (identity_port, holder) = (configured_identity
        ..=configured_identity.saturating_add(IDENTITY_PORT_SPAN))
        .map(|port| (port, port_holder(port)))
        .find(|(_, holder)| *holder != PortHolder::Other)
        .ok_or_else(|| {
            anyhow::anyhow!(
                "Other programs hold every port from {configured_identity} to {} on this \
                 machine; set [remote].identity_port to a free one and retry.",
                configured_identity.saturating_add(IDENTITY_PORT_SPAN)
            )
        })?;
    let target = tailscale::identity_target(identity_port);
    if identity_port != configured_identity
        && let Some(old) = existing.https_port.filter(|old| *old != 0)
        && tailscale::serve_port(cli, old)?
            .serves_only(&tailscale::identity_target(configured_identity))
    {
        // Our entry for the port we are leaving would point at that program.
        tailscale::serve_off(cli, old)?;
    }
    let (https_port, already_ours) = match options.https_port {
        Some(https_port) => {
            let port = tailscale::serve_port(cli, https_port)?;
            if port.funnel {
                anyhow::bail!(
                    "Funnel is on for HTTPS port {https_port}; IronClaw never publishes to the \
                     internet. Turn Funnel off for that port or choose another --https-port."
                );
            }
            let already_ours = port.serves_only(&target);
            if port.in_use && !already_ours {
                let holder = if port.proxies.is_empty() {
                    "another Tailscale serve handler".to_string()
                } else {
                    port.proxies.join(", ")
                };
                anyhow::bail!(
                    "HTTPS port {https_port} is already served by {holder} on this machine; stop \
                     that handler or choose another --https-port"
                );
            }
            (https_port, already_ours)
        }
        None => choose_https_port(cli, existing.https_port, &target)?,
    };

    let tailnet_url = tailscale::tailnet_url(&me.dns_name, https_port);
    let section = RemoteSection {
        enabled: Some(true),
        identity_port: Some(identity_port),
        owner_logins: Some(vec![owner]),
        trust_local_users: Some(options.trust_local_users),
        tailnet_url: Some(tailnet_url.clone()),
        https_port: Some(https_port),
        private_port: options.private_port,
    };
    if !already_ours {
        tailscale::serve_on(cli, https_port, &target)?;
    }
    if let Err(error) = write_remote_section(config_path, &section) {
        // Do not leave the tailnet port published without the config that
        // says so: undo our own serve entry, then report the write failure.
        if !already_ours && let Err(undo) = tailscale::serve_off(cli, https_port) {
            return Err(anyhow::Error::from(error)
                .context(format!("and undoing `tailscale serve` failed too: {undo}")));
        }
        return Err(anyhow::Error::from(error).context("could not write [remote] to config.toml"));
    }
    // A move to another port must not leave our old entry published where
    // `disable` and `status` no longer look.
    if let Some(old) = existing
        .https_port
        .filter(|old| *old != 0 && *old != https_port)
        && tailscale::serve_port(cli, old)?.serves_only(&target)
    {
        tailscale::serve_off(cli, old)?;
    }
    let settings = section
        .resolve()
        .context("[remote] did not resolve after enabling")?;
    Ok(EnableOutcome {
        tailnet_url,
        one_click: settings.one_click(!other_accounts.is_empty()),
        restart_required: holder != PortHolder::Zlo,
    })
}

/// The port to serve on when the caller named none, and whether it already
/// serves `target`: the configured port and then [`AUTO_HTTPS_PORTS`], taking
/// one that is already ours before the first free one. Ports another handler
/// or Funnel holds are left alone.
fn choose_https_port(
    cli: &dyn TailscaleCli,
    configured: Option<u16>,
    target: &str,
) -> anyhow::Result<(u16, bool)> {
    let mut candidates: Vec<u16> = configured.filter(|port| *port != 0).into_iter().collect();
    for port in AUTO_HTTPS_PORTS {
        if !candidates.contains(&port) {
            candidates.push(port);
        }
    }
    let mut free = None;
    for https_port in &candidates {
        let port = tailscale::serve_port(cli, *https_port)?;
        if port.funnel {
            if port.serves_only(target) {
                anyhow::bail!(
                    "Funnel is on for HTTPS port {https_port}, which serves ZLO; IronClaw never \
                     publishes to the internet. Turn Funnel off for that port and retry."
                );
            }
            continue;
        }
        if port.serves_only(target) {
            return Ok((*https_port, true));
        }
        if !port.in_use && free.is_none() {
            free = Some(*https_port);
        }
    }
    free.map(|port| (port, false)).ok_or_else(|| {
        anyhow::anyhow!(
            "Every HTTPS port ZLO tries ({}) is already served by something else on this \
             machine; free one with `tailscale serve --https=<port> off` or name another with \
             --https-port",
            candidates
                .iter()
                .map(u16::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        )
    })
}

/// Turn off our serve entry (only when the port still points at our
/// identity target) and set `enabled = false`. Returns whether a serve
/// entry was removed.
fn disable(cli: &dyn TailscaleCli, config_path: &Path) -> anyhow::Result<bool> {
    let existing = load_remote(config_path)?;
    let https_port = existing.https_port.unwrap_or(DEFAULT_REMOTE_HTTPS_PORT);
    let target = tailscale::identity_target(
        existing
            .identity_port
            .unwrap_or(DEFAULT_REMOTE_IDENTITY_PORT),
    );
    let port = tailscale::serve_port(cli, https_port)?;
    let ours = port.serves_only(&target);
    if ours {
        tailscale::serve_off(cli, https_port)?;
    }
    write_remote_section(
        config_path,
        &RemoteSection {
            enabled: Some(false),
            ..existing
        },
    )
    .context("could not write [remote] to config.toml")?;
    Ok(ours)
}

#[derive(Debug, Serialize)]
struct RemoteStatus {
    enabled: bool,
    tailnet_url: Option<String>,
    owner_logins: Vec<String>,
    identity_port: u16,
    https_port: u16,
    /// `serving`, `not_serving`, `served_by_other`, `funnel_on`, or
    /// `tailscale_missing`.
    serve_state: &'static str,
    /// Paired devices that are not revoked, when the backend answered.
    active_devices: Option<usize>,
}

fn status(
    cli: Option<&dyn TailscaleCli>,
    config_path: &Path,
    context: &RebornCliContext,
) -> anyhow::Result<RemoteStatus> {
    let section = load_remote(config_path)?;
    let identity_port = section
        .identity_port
        .unwrap_or(DEFAULT_REMOTE_IDENTITY_PORT);
    let https_port = section.https_port.unwrap_or(DEFAULT_REMOTE_HTTPS_PORT);
    let serve_state = match cli {
        None => "tailscale_missing",
        Some(cli) => {
            let port = tailscale::serve_port(cli, https_port)?;
            serve_state(&port, &tailscale::identity_target(identity_port))
        }
    };
    let active_devices = crate::backend_client::RunningBackend::from_context(context)
        .ok()
        .and_then(|backend| {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .ok()?;
            runtime.block_on(backend.list_devices()).ok()
        })
        .map(|list| {
            list.devices
                .iter()
                .filter(|d| d.revoked_at.is_none())
                .count()
        }); // silent-ok: device count is optional context; the backend may simply not be running
    Ok(RemoteStatus {
        enabled: section.enabled == Some(true),
        tailnet_url: section.tailnet_url,
        owner_logins: section.owner_logins.unwrap_or_default(),
        identity_port,
        https_port,
        serve_state,
        active_devices,
    })
}

fn serve_state(port: &tailscale::ServePort, target: &str) -> &'static str {
    if port.funnel {
        "funnel_on"
    } else if port.serves_only(target) {
        "serving"
    } else if port.in_use {
        "served_by_other"
    } else {
        "not_serving"
    }
}

fn print_status(status: &RemoteStatus) {
    println!(
        "Remote access: {}",
        if status.enabled {
            "enabled"
        } else {
            "disabled"
        }
    );
    if let Some(url) = &status.tailnet_url {
        println!("Tailnet URL:   {url}");
    }
    if !status.owner_logins.is_empty() {
        println!("Owner:         {}", status.owner_logins.join(", "));
    }
    println!(
        "Serve:         {} (https {} -> 127.0.0.1:{})",
        status.serve_state, status.https_port, status.identity_port
    );
    match status.active_devices {
        Some(count) => println!("Devices:       {count} paired"),
        None => println!("Devices:       backend not reachable"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tailscale::tests::{FakeTailscale, SERVE_EMPTY, STATUS_RUNNING};

    fn config(dir: &tempfile::TempDir) -> std::path::PathBuf {
        dir.path().join("config.toml")
    }

    fn options() -> EnableOptions {
        EnableOptions {
            https_port: Some(443),
            trust_local_users: false,
            private_port: None,
        }
    }

    #[test]
    fn enable_records_the_owner_writes_remote_and_serves_the_identity_port() {
        let dir = tempfile::tempdir().expect("tempdir");
        let fake = FakeTailscale::new(STATUS_RUNNING, SERVE_EMPTY);
        let outcome =
            enable(&fake, &config(&dir), options(), &[], |_| PortHolder::Free).expect("enable");
        assert_eq!(
            outcome,
            EnableOutcome {
                tailnet_url: "https://studio.tailabc123.ts.net".into(),
                one_click: true,
                restart_required: true,
            }
        );
        let calls = fake.calls();
        assert!(
            calls.contains(&vec![
                "serve".into(),
                "--bg".into(),
                "--https=443".into(),
                "http://127.0.0.1:3001".into()
            ]),
            "{calls:?}"
        );
        assert!(
            calls.iter().all(|call| !call.contains(&"reset".to_string())
                && !call.contains(&"funnel".to_string())),
            "{calls:?}"
        );
        let remote = load_remote(&config(&dir)).expect("load");
        assert_eq!(remote.enabled, Some(true));
        assert_eq!(
            remote.owner_logins,
            Some(vec!["owner@example.com".to_string()])
        );
        assert_eq!(remote.identity_port, Some(3001));
    }

    #[test]
    fn enable_without_a_port_moves_past_a_port_another_handler_holds() {
        let dir = tempfile::tempdir().expect("tempdir");
        let auto = || EnableOptions {
            https_port: None,
            trust_local_users: false,
            private_port: None,
        };
        // Another app serves 443, Funnel is on for 8443: ZLO takes 10000.
        let taken = r#"{"TCP":{"443":{"HTTPS":true},"8443":{"HTTPS":true}},
            "Web":{"studio.tailabc123.ts.net:443":{"Handlers":{"/":{"Proxy":"http://127.0.0.1:3773"}}},
                   "studio.tailabc123.ts.net:8443":{"Handlers":{"/":{"Proxy":"http://127.0.0.1:9000"}}}},
            "AllowFunnel":{"studio.tailabc123.ts.net:8443":true}}"#;
        let fake = FakeTailscale::new(STATUS_RUNNING, taken);
        let outcome =
            enable(&fake, &config(&dir), auto(), &[], |_| PortHolder::Free).expect("enable");
        assert_eq!(
            outcome.tailnet_url,
            "https://studio.tailabc123.ts.net:10000"
        );
        assert!(
            fake.calls().contains(&vec![
                "serve".into(),
                "--bg".into(),
                "--https=10000".into(),
                "http://127.0.0.1:3001".into()
            ]),
            "{:?}",
            fake.calls()
        );
        assert_eq!(
            load_remote(&config(&dir)).expect("load").https_port,
            Some(10000)
        );

        // Named 443 once it is free: the entry on 10000 is turned off.
        let fake = FakeTailscale::new(
            STATUS_RUNNING,
            r#"{"TCP":{"10000":{"HTTPS":true}},
            "Web":{"studio.tailabc123.ts.net:10000":{"Handlers":{"/":{"Proxy":"http://127.0.0.1:3001"}}}}}"#,
        );
        let dir_moved = tempfile::tempdir().expect("tempdir");
        std::fs::copy(config(&dir), config(&dir_moved)).expect("copy config");
        enable(&fake, &config(&dir_moved), options(), &[], |_| {
            PortHolder::Zlo
        })
        .expect("enable");
        assert!(
            fake.calls()
                .contains(&vec!["serve".into(), "--https=10000".into(), "off".into()]),
            "{:?}",
            fake.calls()
        );

        // Asked again once 10000 is ours (443 is free now): it stays on 10000
        // and serves nothing new.
        let ours = r#"{"TCP":{"10000":{"HTTPS":true}},
            "Web":{"studio.tailabc123.ts.net:10000":{"Handlers":{"/":{"Proxy":"http://127.0.0.1:3001"}}}}}"#;
        let fake = FakeTailscale::new(STATUS_RUNNING, ours);
        let outcome =
            enable(&fake, &config(&dir), auto(), &[], |_| PortHolder::Zlo).expect("enable");
        assert_eq!(
            outcome.tailnet_url,
            "https://studio.tailabc123.ts.net:10000"
        );
        assert!(
            fake.calls()
                .iter()
                .all(|call| !call.contains(&"--bg".to_string())),
            "{:?}",
            fake.calls()
        );
    }

    #[test]
    fn enable_moves_the_identity_port_past_another_program() {
        let dir = tempfile::tempdir().expect("tempdir");
        let fake = FakeTailscale::new(STATUS_RUNNING, SERVE_EMPTY);
        let holder = |port| match port {
            3001 => PortHolder::Other,
            _ => PortHolder::Free,
        };
        let outcome = enable(&fake, &config(&dir), options(), &[], holder).expect("enable");
        assert!(outcome.restart_required);
        assert!(
            fake.calls().contains(&vec![
                "serve".into(),
                "--bg".into(),
                "--https=443".into(),
                "http://127.0.0.1:3002".into()
            ]),
            "{:?}",
            fake.calls()
        );
        assert_eq!(
            load_remote(&config(&dir)).expect("load").identity_port,
            Some(3002)
        );
    }

    #[test]
    fn other_local_accounts_turn_one_click_off_unless_trusted() {
        let dir = tempfile::tempdir().expect("tempdir");
        let others = vec!["guest".to_string()];
        let fake = FakeTailscale::new(STATUS_RUNNING, SERVE_EMPTY);
        let off = enable(&fake, &config(&dir), options(), &others, |_| {
            PortHolder::Zlo
        })
        .expect("enable");
        assert!(!off.one_click);
        assert!(!off.restart_required, "identity listener already up");
        let trusted = enable(
            &FakeTailscale::new(STATUS_RUNNING, SERVE_EMPTY),
            &config(&dir),
            EnableOptions {
                https_port: Some(443),
                trust_local_users: true,
                private_port: None,
            },
            &others,
            |_| PortHolder::Zlo,
        )
        .expect("enable");
        assert!(trusted.one_click);
    }

    #[test]
    fn enable_refuses_funnel_a_foreign_port_and_a_stopped_tailscale() {
        let dir = tempfile::tempdir().expect("tempdir");
        let funnel = r#"{"TCP":{"443":{"HTTPS":true}},"Web":{"studio.tailabc123.ts.net:443":{"Handlers":{"/":{"Proxy":"http://127.0.0.1:3001"}}}},"AllowFunnel":{"studio.tailabc123.ts.net:443":true}}"#;
        let error = enable(
            &FakeTailscale::new(STATUS_RUNNING, funnel),
            &config(&dir),
            options(),
            &[],
            |_| PortHolder::Free,
        )
        .expect_err("funnel");
        assert!(error.to_string().contains("Funnel"), "{error}");

        let foreign = r#"{"TCP":{"443":{"HTTPS":true}},"Web":{"studio.tailabc123.ts.net:443":{"Handlers":{"/":{"Proxy":"http://127.0.0.1:8080"}}}}}"#;
        let fake = FakeTailscale::new(STATUS_RUNNING, foreign);
        let error = enable(&fake, &config(&dir), options(), &[], |_| PortHolder::Free)
            .expect_err("foreign");
        assert!(error.to_string().contains("already served"), "{error}");
        assert!(
            fake.calls()
                .iter()
                .all(|call| call.first().map(String::as_str) != Some("serve")
                    || call.get(1).map(String::as_str) == Some("status")),
            "nothing was served: {:?}",
            fake.calls()
        );

        let stopped = r#"{"BackendState":"Stopped"}"#;
        let error = enable(
            &FakeTailscale::new(stopped, SERVE_EMPTY),
            &config(&dir),
            options(),
            &[],
            |_| PortHolder::Free,
        )
        .expect_err("stopped");
        assert!(error.to_string().contains("not running"), "{error}");
        assert!(!config(&dir).exists(), "no config written on refusal");
    }

    #[test]
    fn enable_is_idempotent_when_the_port_already_serves_us() {
        let dir = tempfile::tempdir().expect("tempdir");
        let ours = r#"{"TCP":{"443":{"HTTPS":true}},"Web":{"studio.tailabc123.ts.net:443":{"Handlers":{"/":{"Proxy":"http://127.0.0.1:3001"}}}}}"#;
        let fake = FakeTailscale::new(STATUS_RUNNING, ours);
        enable(&fake, &config(&dir), options(), &[], |_| PortHolder::Free).expect("enable");
        assert!(
            !fake
                .calls()
                .iter()
                .any(|call| call.contains(&"--bg".to_string())),
            "{:?}",
            fake.calls()
        );
    }

    #[test]
    fn disable_turns_off_only_our_port_and_never_resets() {
        let dir = tempfile::tempdir().expect("tempdir");
        enable(
            &FakeTailscale::new(STATUS_RUNNING, SERVE_EMPTY),
            &config(&dir),
            options(),
            &[],
            |_| PortHolder::Free,
        )
        .expect("enable");
        let ours = r#"{"TCP":{"443":{"HTTPS":true}},"Web":{"studio.tailabc123.ts.net:443":{"Handlers":{"/":{"Proxy":"http://127.0.0.1:3001"}}}}}"#;
        let fake = FakeTailscale::new(STATUS_RUNNING, ours);
        assert!(disable(&fake, &config(&dir)).expect("disable"));
        assert!(
            fake.calls()
                .contains(&vec!["serve".into(), "--https=443".into(), "off".into()])
        );
        assert!(
            fake.calls()
                .iter()
                .all(|call| !call.contains(&"reset".to_string()))
        );
        assert_eq!(
            load_remote(&config(&dir)).expect("load").enabled,
            Some(false)
        );

        // Someone else took the port since: leave it alone.
        let foreign = r#"{"TCP":{"443":{"HTTPS":true}},"Web":{"x:443":{"Handlers":{"/":{"Proxy":"http://127.0.0.1:8080"}}}}}"#;
        let fake = FakeTailscale::new(STATUS_RUNNING, foreign);
        assert!(!disable(&fake, &config(&dir)).expect("disable"));
        assert!(
            !fake
                .calls()
                .iter()
                .any(|call| call.contains(&"off".to_string()))
        );
    }

    #[test]
    fn serve_state_names_each_case() {
        let target = "http://127.0.0.1:3001";
        let parse = |json: &str| tailscale::parse_serve_port(json, 443).expect("parse");
        assert_eq!(serve_state(&parse("{}"), target), "not_serving");
        assert_eq!(
            serve_state(
                &parse(
                    r#"{"TCP":{"443":{}},"Web":{"h:443":{"Handlers":{"/":{"Proxy":"http://127.0.0.1:3001"}}}}}"#
                ),
                target
            ),
            "serving"
        );
        assert_eq!(
            serve_state(&parse(r#"{"TCP":{"443":{}}}"#), target),
            "served_by_other"
        );
        assert_eq!(
            serve_state(&parse(r#"{"AllowFunnel":{"h:443":true}}"#), target),
            "funnel_on"
        );
    }
}
