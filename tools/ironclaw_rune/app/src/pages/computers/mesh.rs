//! Settings → Computers: the Mesh Map hero card.
//!
//! Shows at a glance how This Mac, Tailscale, your other computers and paired
//! devices fit together, with a single status strip underneath that names the
//! next missing Tailscale step (if any) and fixes it in one click.

use rune::{Color, El, col, el, row};
use rune_kit::Kit;
use zlo_client::environment_access::DeviceSummary;
use zlo_client::environments::{RouteKind, SavedEnvironment, THIS_MAC};
use zlo_client::tailnet::TailscaleState;

use crate::design::kit::loops;
use crate::design::{CONTROL_RADIUS, Palette, motion};
use crate::pages::common::controls::{open_url, styled};
use crate::pages::common::ts::{MONO_XS, xs};
use crate::pages::common::{
    Btn, SM, Tone, XS, block_fill, button, card, glyph, label, loading, para, pressable,
};
use crate::pages::flash;
use crate::remote::pairing;
use crate::remote::{self, EnvState};
use crate::state::State;

pub(super) const TAILSCALE_DOWNLOAD_URL: &str = "https://tailscale.com/download";
pub(super) const TAILSCALE_DNS_ADMIN_URL: &str = "https://login.tailscale.com/admin/dns";

/// The single next step needed to make Tailscale + phone/remote access ready.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum NextStep {
    InstallTailscale,
    TurnOnTailscale,
    SignInTailscale,
    Starting,
    EnableMagicDns,
    EnableHttps,
    TurnOnAccess,
    Ready {
        tailnet_name: String,
        login_name: Option<String>,
        version: String,
        tailnet_url: Option<String>,
    },
}

/// Derive the single next Tailscale setup step from live state.
pub(super) fn next_step(s: &State) -> NextStep {
    let access_on = pairing::remote_access_on(s);
    let active_tailnet_url = pairing::tailnet_link_origin(s);
    match s.remote.page.tailscale_state.as_ref() {
        Some(TailscaleState::NotInstalled) => NextStep::InstallTailscale,
        Some(TailscaleState::Stopped { .. }) => NextStep::TurnOnTailscale,
        Some(TailscaleState::NeedsLogin) => NextStep::SignInTailscale,
        Some(TailscaleState::Starting) => NextStep::Starting,
        Some(TailscaleState::Running(info)) => {
            if info.dns_name.is_empty() || info.tailnet_name.is_empty() {
                NextStep::EnableMagicDns
            } else if !info.https_ready {
                NextStep::EnableHttps
            } else if !s.remote.app_only
                && !remote::backend_is_remote(s)
                && s.remote.registry.run_local_backend
                && !access_on
            {
                NextStep::TurnOnAccess
            } else {
                NextStep::Ready {
                    tailnet_name: info.tailnet_name.clone(),
                    login_name: info.login_name.clone(),
                    version: info.version.clone(),
                    tailnet_url: active_tailnet_url,
                }
            }
        }
        None => {
            if s.remote.page.tailscale == Some(false) {
                NextStep::InstallTailscale
            } else if access_on || active_tailnet_url.is_some() {
                NextStep::Ready {
                    tailnet_name: "tailnet".into(),
                    login_name: None,
                    version: String::new(),
                    tailnet_url: active_tailnet_url,
                }
            } else {
                NextStep::Starting
            }
        }
    }
}

/// Render the action button for a `NextStep` (used as Primary in the hero and
/// Secondary in the QR fallback card).
pub(super) fn step_button(
    s: &State,
    k: &Kit,
    step: &NextStep,
    kind: Btn,
    key_prefix: &str,
) -> Option<El> {
    let busy = s.remote.page.remote_access.busy;
    match step {
        NextStep::InstallTailscale => Some(
            pressable(
                button("Install Tailscale", kind)
                    .icon(&crate::icons::EXTERNAL_LINK)
                    .on_press(|_: &mut State, tx: &mut rune::Tx| {
                        open_url(tx, TAILSCALE_DOWNLOAD_URL)
                    })
                    .build(k),
            )
            .key(format!("{key_prefix}-install-ts")),
        ),
        NextStep::TurnOnTailscale => Some(
            pressable(
                loading(
                    button(
                        if busy {
                            "Starting…"
                        } else {
                            "Turn on Tailscale"
                        },
                        kind,
                    )
                    .on_press(pairing::start_tailscale),
                    busy,
                )
                .build(k),
            )
            .key(format!("{key_prefix}-start-ts")),
        ),
        NextStep::SignInTailscale => Some(
            pressable(
                button("Sign in", kind)
                    .icon(&crate::icons::EXTERNAL_LINK)
                    .on_press(|s: &mut State, tx: &mut rune::Tx| {
                        pairing::start_tailscale(s);
                        open_url(tx, TAILSCALE_DNS_ADMIN_URL);
                    })
                    .build(k),
            )
            .key(format!("{key_prefix}-signin-ts")),
        ),
        NextStep::Starting => None,
        NextStep::EnableMagicDns | NextStep::EnableHttps => Some(
            pressable(
                button("Open Tailscale admin", kind)
                    .icon(&crate::icons::EXTERNAL_LINK)
                    .on_press(|_: &mut State, tx: &mut rune::Tx| {
                        open_url(tx, TAILSCALE_DNS_ADMIN_URL)
                    })
                    .build(k),
            )
            .key(format!("{key_prefix}-ts-admin")),
        ),
        NextStep::TurnOnAccess => Some(
            pressable(
                loading(
                    button(
                        if busy {
                            "Enabling…"
                        } else {
                            "Turn on access"
                        },
                        kind,
                    )
                    .on_press(|s: &mut State| pairing::set_remote_access(s, true)),
                    busy,
                )
                .build(k),
            )
            .key(format!("{key_prefix}-enable-access")),
        ),
        NextStep::Ready { .. } => None,
    }
}

#[derive(Clone, Copy)]
enum WireState {
    Live,
    Degraded,
    Down,
}

fn tone_ink(p: &Palette, tone: Tone) -> Color {
    match tone {
        Tone::Success => p.success,
        Tone::Warning => p.warning,
        Tone::Danger => p.danger,
        Tone::Secondary => p.text_muted,
    }
}

fn dot(p: &Palette, tone: Tone, breathing: bool) -> El {
    let mut d = el()
        .w(6.)
        .h(6.)
        .radius(3.)
        .fill(tone_ink(p, tone))
        .a11y_hidden();
    if breathing {
        d = d
            .key("mesh-dot-breathe")
            .cycle(loops::breathe(1.2, 0., &loops::BREATH_55));
    }
    d
}

fn wire(p: &Palette, state: WireState) -> El {
    let (line_color, midpoint) = match state {
        WireState::Live => (p.success.alpha(0.55), Some(p.success)),
        WireState::Degraded => (p.warning.alpha(0.55), Some(p.warning)),
        WireState::Down => (p.text_faint.alpha(0.35), None),
    };
    let mut r = row()
        .grow(1.)
        .min_w(24.)
        .center_y()
        .a11y_hidden()
        .child(el().h(1.).grow(1.).fill(line_color));
    if let Some(mid) = midpoint {
        r = r
            .child(el().w(4.).h(4.).radius(2.).fill(mid))
            .child(el().h(1.).grow(1.).fill(line_color));
    }
    r
}

fn map_node(
    p: &Palette,
    icon: &'static rune::Icon,
    title: &str,
    caption: &str,
    tone: Tone,
    breathing: bool,
    active_ring: bool,
) -> El {
    let rim = if active_ring {
        p.border_strong
    } else {
        Color::TRANSPARENT
    };
    col()
        .w(148.)
        .center_y()
        .gap(6.)
        .child(
            row()
                .w(44.)
                .h(44.)
                .center()
                .radius(12.)
                .continuous_corners()
                .fill(block_fill(p))
                .border(1., rim)
                .child(glyph(icon, 20., p.text)),
        )
        .child(
            row()
                .gap(6.)
                .center_y()
                .child(dot(p, tone, breathing))
                .child(label(title, XS, 500., p.text).single_line().truncate()),
        )
        .child(
            styled(caption.to_string(), MONO_XS, p.text_muted)
                .truncate()
                .max_w(148.),
        )
}

pub(super) fn os_icon(os: &str, ssh_only: bool) -> &'static rune::Icon {
    if ssh_only {
        return &crate::icons::SQUARE_TERMINAL;
    }
    let lower = os.to_ascii_lowercase();
    if lower.contains("ios") || lower.contains("android") || lower.contains("iphone") {
        &crate::icons::SMARTPHONE
    } else if lower.contains("mac") || lower.contains("darwin") {
        &crate::icons::LAPTOP
    } else if lower.contains("linux") {
        &crate::icons::SERVER
    } else {
        &crate::icons::MONITOR
    }
}

fn peer_chip(s: &State, env: &SavedEnvironment, active: bool) -> El {
    let p = &s.palette;
    let st = remote::state_of(s, &env.environment_id);
    let (tone, breathing) = match st {
        EnvState::Connected => (Tone::Success, false),
        EnvState::Connecting => (Tone::Secondary, true),
        EnvState::Asleep | EnvState::Saved => (Tone::Secondary, false),
        EnvState::Blocked(_) => (Tone::Danger, false),
    };
    let ssh_only = !env.routes.is_empty() && env.routes.iter().all(|r| r.kind == RouteKind::Ssh);
    let icon = os_icon(peer_os(s, env), ssh_only);
    let rim = if active {
        p.border_strong
    } else {
        Color::TRANSPARENT
    };
    let id = env.environment_id.clone();
    row()
        .key(format!("mesh-peer-{id}"))
        .w_full()
        .h(28.)
        .px(8.)
        .gap(6.)
        .center_y()
        .radius(CONTROL_RADIUS)
        .continuous_corners()
        .fill(block_fill(p))
        .border(1., rim)
        .press_scale(motion::press_card())
        .on_press(move |s: &mut State| {
            if s.onboarding.computer.key() != id {
                remote::peers::focus(s, &id);
            }
        })
        .child(dot(p, tone, breathing))
        .child(glyph(icon, 14., p.text_muted))
        .child(
            label(env.label.clone(), XS, 500., p.text)
                .single_line()
                .truncate()
                .min_w(0.),
        )
}

fn peer_os<'a>(s: &'a State, env: &SavedEnvironment) -> &'a str {
    let host = env
        .routes
        .first()
        .map(|r| zlo_client::environments::host_of(&r.url).to_ascii_lowercase())
        .unwrap_or_default();
    s.remote
        .page
        .discovery
        .as_ref()
        .and_then(|d| {
            d.peers
                .iter()
                .find(|p| p.dns_name.eq_ignore_ascii_case(&host))
        })
        .map(|p| p.os.as_str())
        .unwrap_or("")
}

fn devices_chip_label(devices: &[DeviceSummary]) -> Option<String> {
    let active: Vec<&DeviceSummary> = devices.iter().filter(|d| d.revoked_at.is_none()).collect();
    if active.is_empty() {
        return None;
    }
    let phones = active
        .iter()
        .filter(|d| {
            let os = d.os.to_ascii_lowercase();
            os.contains("ios") || os.contains("android") || os.contains("iphone")
        })
        .count();
    let others = active.len() - phones;
    Some(match (phones, others) {
        (1, 0) => "1 phone".into(),
        (p, 0) => format!("{p} phones"),
        (0, 1) => "1 paired device".into(),
        (0, o) => format!("{o} paired devices"),
        (p, o) => format!(
            "{p} {} · {o} {}",
            if p == 1 { "phone" } else { "phones" },
            if o == 1 { "computer" } else { "computers" }
        ),
    })
}

/// The Mesh Map hero card at the top of Settings → Computers.
pub(super) fn hero(s: &State, k: &Kit) -> El {
    let p = &s.palette;
    let step = next_step(s);
    let access_on = pairing::remote_access_on(s);
    let local_active = !s.remote.app_only && !remote::backend_is_remote(s);
    let active_key = s.onboarding.computer.key();

    // Hub node (left)
    let local_state = remote::state_of(s, THIS_MAC);
    let (hub_tone, hub_breathing) = if s.remote.app_only {
        match remote::state_of(s, &active_key) {
            EnvState::Connected => (Tone::Success, false),
            EnvState::Connecting => (Tone::Secondary, true),
            EnvState::Blocked(_) => (Tone::Danger, false),
            _ => (Tone::Secondary, false),
        }
    } else {
        match local_state {
            EnvState::Connected => (Tone::Success, false),
            EnvState::Connecting => (Tone::Secondary, true),
            EnvState::Blocked(_) => (Tone::Danger, false),
            _ => (Tone::Secondary, false),
        }
    };
    let hub_caption = if s.remote.app_only {
        "App only".to_string()
    } else if !s.remote.registry.run_local_backend {
        "Local off".to_string()
    } else if let Some(url) = s
        .remote
        .descriptor
        .as_ref()
        .and_then(|d| d.tailnet_url.as_ref())
    {
        url.strip_prefix("https://").unwrap_or(url).to_string()
    } else if matches!(step, NextStep::TurnOnAccess) {
        "Local only".to_string()
    } else {
        "127.0.0.1".to_string()
    };

    // Center Tailscale node + wires
    let (ts_caption, ts_tone, ts_breathing, left_wire, right_wire) = match &step {
        NextStep::Ready { tailnet_name, .. } => (
            tailnet_name.as_str(),
            Tone::Success,
            false,
            if s.remote.app_only || access_on {
                WireState::Live
            } else {
                WireState::Down
            },
            WireState::Live,
        ),
        NextStep::TurnOnAccess => (
            s.remote
                .page
                .tailscale_state
                .as_ref()
                .and_then(|st| st.self_info())
                .map(|i| i.tailnet_name.as_str())
                .unwrap_or("Ready"),
            Tone::Success,
            false,
            WireState::Down,
            WireState::Live,
        ),
        NextStep::EnableHttps => (
            "HTTPS off",
            Tone::Warning,
            false,
            WireState::Degraded,
            WireState::Down,
        ),
        NextStep::EnableMagicDns => (
            "MagicDNS off",
            Tone::Warning,
            false,
            WireState::Degraded,
            WireState::Down,
        ),
        NextStep::Starting => (
            "Starting…",
            Tone::Warning,
            true,
            WireState::Down,
            WireState::Down,
        ),
        NextStep::SignInTailscale => (
            "Signed out",
            Tone::Warning,
            false,
            WireState::Down,
            WireState::Down,
        ),
        NextStep::TurnOnTailscale => (
            "Stopped",
            Tone::Warning,
            false,
            WireState::Down,
            WireState::Down,
        ),
        NextStep::InstallTailscale => (
            "Not installed",
            Tone::Secondary,
            false,
            WireState::Down,
            WireState::Down,
        ),
    };

    // Far column (right): saved computers + paired devices summary
    let saved = remote::saved(s);
    let mut far = col().w(196.).gap(6.);
    let visible: Vec<&SavedEnvironment> = if matches!(step, NextStep::InstallTailscale) {
        saved
            .iter()
            .filter(|e| e.routes.iter().any(|r| r.kind == RouteKind::Ssh))
            .collect()
    } else {
        saved.iter().collect()
    };
    for env in visible.iter().take(3) {
        let is_active = active_key == env.environment_id;
        far = far.child(peer_chip(s, env, is_active));
    }
    if visible.len() > 3 {
        let extra = visible.len() - 3;
        far = far.child(
            row()
                .h(24.)
                .px(8.)
                .center_y()
                .radius(CONTROL_RADIUS)
                .fill(block_fill(p))
                .child(styled(format!("+{extra} more"), xs(), p.text_muted)),
        );
    }
    if let Some(Ok(list)) = &s.remote.page.devices
        && let Some(summary) = devices_chip_label(list)
    {
        far = far.child(
            row()
                .key("mesh-devices-chip")
                .w_full()
                .h(28.)
                .px(8.)
                .gap(6.)
                .center_y()
                .radius(CONTROL_RADIUS)
                .continuous_corners()
                .fill(block_fill(p))
                .child(dot(p, Tone::Success, false))
                .child(glyph(&crate::icons::SMARTPHONE, 14., p.text_muted))
                .child(
                    label(summary, XS, 500., p.text)
                        .single_line()
                        .truncate()
                        .min_w(0.),
                ),
        );
    } else if visible.is_empty() {
        far = far.child(
            row()
                .key("mesh-empty-far")
                .w_full()
                .h(28.)
                .px(8.)
                .gap(6.)
                .center_y()
                .radius(CONTROL_RADIUS)
                .continuous_corners()
                .fill(block_fill(p))
                .child(glyph(&crate::icons::PLUS, 13., p.text_faint))
                .child(styled("No other devices yet", xs(), p.text_muted)),
        );
    }

    let map_row = row()
        .w_full()
        .min_h(104.)
        .center_y()
        .gap(0.)
        .child(map_node(
            p,
            &crate::icons::LAPTOP,
            &crate::system::this_computer_label(),
            &hub_caption,
            hub_tone,
            hub_breathing,
            local_active,
        ))
        .child(wire(p, left_wire))
        .child(map_node(
            p,
            &crate::icons::NETWORK,
            "Tailscale",
            ts_caption,
            ts_tone,
            ts_breathing,
            false,
        ))
        .child(wire(p, right_wire))
        .child(far);

    let strip = status_strip(s, k, &step);

    card(p)
        .key("mesh")
        .padding(16.)
        .gap(0.)
        .child(map_row)
        .child(
            el().h(1.)
                .fill(p.border.alpha(p.border.a * 0.6))
                .mx(-16.)
                .mt(12.)
                .a11y_hidden(),
        )
        .child(strip)
}

fn status_strip(s: &State, k: &Kit, step: &NextStep) -> El {
    let p = &s.palette;
    let computer_count = remote::saved(s).len() + usize::from(!s.remote.app_only);
    let active_device_count = s
        .remote
        .page
        .devices
        .as_ref()
        .and_then(|r| r.as_ref().ok())
        .map(|list| list.iter().filter(|d| d.revoked_at.is_none()).count())
        .unwrap_or(0);

    let (icon, ink, breathing, title, detail): (&'static rune::Icon, Color, bool, String, String) =
        match step {
            NextStep::InstallTailscale => (
                &crate::icons::CIRCLE_ALERT,
                p.text_muted,
                false,
                "Tailscale isn't installed".into(),
                "It connects your computers and phone privately, from anywhere.".into(),
            ),
            NextStep::TurnOnTailscale => (
                &crate::icons::TRIANGLE_ALERT,
                p.warning,
                false,
                zlo_client::mac_or!("Tailscale is off on this Mac", "Tailscale is off on this computer").into(),
                "Your other computers and phone can't reach it until it's on.".into(),
            ),
            NextStep::SignInTailscale => (
                &crate::icons::TRIANGLE_ALERT,
                p.warning,
                false,
                "Sign in to Tailscale".into(),
                "Use the account your other computers use.".into(),
            ),
            NextStep::Starting => (
                &crate::icons::LOADER_CIRCLE,
                p.text_muted,
                true,
                "Starting Tailscale…".into(),
                "Checking your tailnet status.".into(),
            ),
            NextStep::EnableMagicDns => (
                &crate::icons::TRIANGLE_ALERT,
                p.warning,
                false,
                "Turn on MagicDNS".into(),
                zlo_client::mac_or!("So your devices find this Mac by name.", "So your devices find this computer by name.").into(),
            ),
            NextStep::EnableHttps => (
                &crate::icons::TRIANGLE_ALERT,
                p.warning,
                false,
                "Turn on HTTPS certificates".into(),
                "One switch in the Tailscale admin, under DNS → HTTPS.".into(),
            ),
            NextStep::TurnOnAccess => (
                &crate::icons::NETWORK,
                p.text_muted,
                false,
                "Tailscale is ready".into(),
                zlo_client::mac_or!("Turn on Tailscale access so your phone and other computers can use this Mac.", "Turn on Tailscale access so your phone and other computers can use this computer.")
                    .into(),
            ),
            NextStep::Ready {
                tailnet_name,
                login_name,
                version,
                ..
            } => {
                let mut parts = Vec::new();
                if let Some(login) = login_name {
                    parts.push(login.clone());
                }
                parts.push(format!(
                    "{computer_count} {}",
                    if computer_count == 1 {
                        "computer"
                    } else {
                        "computers"
                    }
                ));
                if active_device_count > 0 {
                    parts.push(format!(
                        "{active_device_count} {}",
                        if active_device_count == 1 {
                            "device"
                        } else {
                            "devices"
                        }
                    ));
                }
                if !version.is_empty() {
                    parts.push(format!("Tailscale {version}"));
                }
                (
                    &crate::icons::SHIELD_CHECK,
                    p.success,
                    false,
                    format!("Connected on {tailnet_name}"),
                    parts.join(" · "),
                )
            }
        };

    let mut icon_el = glyph(icon, 16., ink);
    if breathing {
        icon_el =
            icon_el
                .key("mesh-strip-breathe")
                .cycle(loops::breathe(1.2, 0., &loops::BREATH_55));
    }

    let mut copy_col = col()
        .grow(1.)
        .min_w(0.)
        .gap(2.)
        .child(label(title, SM, 500., p.text))
        .child(para(detail, XS, p.text_muted));
    if let Some(err) = &s.remote.page.remote_access.error {
        copy_col = copy_col.child(styled(err.clone(), xs(), p.danger).wrap());
    }

    let right_action = if let NextStep::Ready {
        tailnet_url: Some(url),
        ..
    } = step
    {
        let copied = flash::shows(s, "copy-tailnet-url");
        let url_clone = url.clone();
        Some(
            pressable(
                button(if copied { "Copied" } else { "Copy address" }, Btn::Quiet)
                    .icon(if copied {
                        &crate::icons::CHECK
                    } else {
                        &crate::icons::COPY
                    })
                    .rolling("copy-tailnet-url-label")
                    .on_press(move |s: &mut State, tx: &mut rune::Tx| {
                        tx.copy(url_clone.clone());
                        flash::flash(s, "copy-tailnet-url", tx);
                    })
                    .build(k),
            )
            .key("mesh-copy-address"),
        )
    } else {
        step_button(s, k, step, Btn::Primary, "hero")
    };

    row()
        .key("mesh-status-strip")
        .transition(motion::fade())
        .w_full()
        .pt(12.)
        .gap(12.)
        .center_y()
        .child(icon_el)
        .child(copy_col)
        .children(right_action)
}

#[cfg(test)]
mod tests {
    use super::*;
    use zlo_client::environment_access::{EnvironmentDescriptor, PairingMethod};
    use zlo_client::tailnet::TailnetSelfInfo;

    fn running_info(dns: &str, suffix: &str, https_ready: bool) -> TailnetSelfInfo {
        TailnetSelfInfo {
            dns_name: dns.into(),
            host_name: "mac".into(),
            tailnet_name: suffix.into(),
            login_name: Some("owner@example.com".into()),
            ips: Vec::new(),
            https_ready,
            version: "1.104.1".into(),
        }
    }

    #[test]
    fn next_step_tracks_every_tailscale_state() {
        let mut s = crate::chat::fixtures::test_state();
        s.remote.page.tailscale_state = Some(TailscaleState::NotInstalled);
        assert_eq!(next_step(&s), NextStep::InstallTailscale);

        s.remote.page.tailscale_state = Some(TailscaleState::Stopped {
            state: "Stopped".into(),
        });
        assert_eq!(next_step(&s), NextStep::TurnOnTailscale);

        s.remote.page.tailscale_state = Some(TailscaleState::NeedsLogin);
        assert_eq!(next_step(&s), NextStep::SignInTailscale);

        s.remote.page.tailscale_state = Some(TailscaleState::Starting);
        assert_eq!(next_step(&s), NextStep::Starting);

        s.remote.page.tailscale_state = Some(TailscaleState::Running(running_info("", "", false)));
        assert_eq!(next_step(&s), NextStep::EnableMagicDns);

        s.remote.page.tailscale_state = Some(TailscaleState::Running(running_info(
            "mac.tail1.ts.net",
            "tail1.ts.net",
            false,
        )));
        assert_eq!(next_step(&s), NextStep::EnableHttps);

        s.remote.page.tailscale_state = Some(TailscaleState::Running(running_info(
            "mac.tail1.ts.net",
            "tail1.ts.net",
            true,
        )));
        assert_eq!(next_step(&s), NextStep::TurnOnAccess);

        s.remote.descriptor = Some(EnvironmentDescriptor {
            environment_id: "env-1".into(),
            label: "Mac".into(),
            server_version: "0.41.0".into(),
            protocol_version: 1,
            pairing: vec![PairingMethod::OneTimeCode, PairingMethod::TailnetIdentity],
            tailnet_url: Some("https://mac.tail1.ts.net".into()),
            build_commit: None,
            self_update: false,
            addresses: Vec::new(),
            peer_links: false,
        });
        assert!(matches!(next_step(&s), NextStep::Ready { .. }));
    }
}
