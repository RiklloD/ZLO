//! Settings → Computers: the Mesh Map hero card.
//!
//! Shows at a glance how this computer, Tailscale, your other computers,
//! clouds and phones fit together: this computer on the left, Tailscale in
//! the middle, and on the right one chip per computer (with its agent-link
//! mark), one per cloud or agent-only link, and one for phones. A single
//! status strip underneath names the next missing Tailscale step (if any)
//! and fixes it in one click.

use rune::{Color, El, col, el, row};
use rune_kit::Kit;
use zlo_client::environments::{RouteKind, SavedEnvironment, THIS_MAC, host_of};
use zlo_client::peer::PeerLinkSummary;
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

use super::roles::LinkMark;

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
        .min_w(18.)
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
        .shrink()
        .min_w(80.)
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
    if super::roles::is_mobile(&lower) {
        &crate::icons::SMARTPHONE
    } else if lower.contains("mac") || lower.contains("darwin") {
        &crate::icons::LAPTOP
    } else if lower.contains("linux") {
        &crate::icons::SERVER
    } else {
        &crate::icons::MONITOR
    }
}

/// A chip in the map's right column: `lead` (a status dot), an icon, the
/// name with a quiet second word, and `trail` (the link mark) at the far
/// edge.
fn far_chip(
    p: &Palette,
    lead: Option<El>,
    icon: &'static rune::Icon,
    name: &str,
    kind: Option<&str>,
    trail: Option<El>,
) -> El {
    row()
        .w_full()
        .h(28.)
        .px(8.)
        .gap(6.)
        .center_y()
        .radius(CONTROL_RADIUS)
        .continuous_corners()
        .fill(block_fill(p))
        .children(lead)
        .child(glyph(icon, 14., p.text_muted))
        .child(
            label(name.to_string(), XS, 500., p.text)
                .single_line()
                .truncate()
                .min_w(0.),
        )
        .children(kind.map(|kind| label(format!("· {kind}"), XS, 400., p.text_faint).single_line()))
        .child(el().grow(1.))
        .children(trail)
}

/// The agent-link mark at a computer chip's far edge: ⇄ both ways, → or ←
/// one way, an amber or red dot when a direction is blocked or revoked.
fn link_mark_el(p: &Palette, mark: LinkMark) -> El {
    let el = match mark {
        LinkMark::TwoWay => glyph(&crate::icons::ARROW_LEFT_RIGHT, 13., p.success),
        LinkMark::Outbound => glyph(&crate::icons::ARROW_RIGHT, 13., p.text_muted),
        LinkMark::Inbound => glyph(&crate::icons::ARROW_LEFT, 13., p.text_muted),
        LinkMark::Blocked => dot(p, Tone::Warning, false),
        LinkMark::Revoked => dot(p, Tone::Danger, false),
    };
    row().center().w(14.).h(14.).label(mark.words()).child(el)
}

/// The agent-link mark of saved computer `env`, once both directions
/// were checked.
pub(super) fn peer_link_mark(s: &State, env: &SavedEnvironment) -> Option<LinkMark> {
    let model = super::sync::agent_model(s, &env.environment_id, &env.label)?;
    let [(_, out), (_, back)] = model.rows?;
    super::roles::link_mark(&out, &back)
}

fn peer_chip(s: &State, env: &SavedEnvironment, active: bool) -> El {
    let p = &s.palette;
    let st = remote::state_of(s, &env.environment_id);
    let (tone, breathing) = match st {
        EnvState::Connected => (Tone::Success, false),
        EnvState::Connecting => (Tone::Secondary, true),
        EnvState::Silent | EnvState::Asleep | EnvState::Saved => (Tone::Secondary, false),
        EnvState::Blocked(_) => (Tone::Danger, false),
    };
    let ssh_only = !env.routes.is_empty() && env.routes.iter().all(|r| r.kind == RouteKind::Ssh);
    let os = peer_os(s, env);
    let rim = if active {
        p.border_strong
    } else {
        Color::TRANSPARENT
    };
    let id = env.environment_id.clone();
    far_chip(
        p,
        Some(dot(p, tone, breathing)),
        os_icon(os, ssh_only),
        &env.label,
        super::roles::os_badge(os),
        peer_link_mark(s, env).map(|mark| link_mark_el(p, mark)),
    )
    .key(format!("mesh-peer-{id}"))
    .border(1., rim)
    .press_scale(motion::press_card())
    .on_press(move |s: &mut State| {
        if s.onboarding.computer.key() != id {
            remote::peers::focus(s, &id);
        }
    })
}

pub(super) fn peer_os<'a>(s: &'a State, env: &SavedEnvironment) -> &'a str {
    let host = env
        .routes
        .first()
        .map(|r| host_of(&r.url).to_ascii_lowercase())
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

/// What the map's right column holds, as plain words (the view draws it;
/// tests read it).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct FarModel {
    /// One chip per saved computer: `(environment id, label)`.
    pub computers: Vec<(String, String)>,
    /// Live agent links that are no saved computer: `(label, is a cloud)`.
    pub links: Vec<(String, bool)>,
    /// "1 phone" / "3 phones": phones only, never apps on a computer or
    /// agent links (those computers have their own chip).
    pub phones: Option<String>,
}

pub(crate) fn far_model(s: &State) -> FarModel {
    let computers = remote::saved(s)
        .iter()
        .map(|e| (e.environment_id.clone(), e.label.clone()))
        .collect();
    let links = agent_only_links(s)
        .into_iter()
        .filter(|l| !l.revoked)
        .map(|l| (l.label.clone(), super::roles::is_cloud_link(&l.urls)))
        .collect();
    let phones = match &s.remote.page.devices {
        Some(Ok(list)) => super::roles::phones_label(list),
        _ => None,
    };
    FarModel {
        computers,
        links,
        phones,
    }
}

/// This computer's agent links that reach no saved computer (a cloud, a
/// computer linked by code only): the ones the page lists under "Cloud &
/// agent-only links". A saved computer's link lives on its own card.
pub(crate) fn agent_only_links(s: &State) -> Vec<&PeerLinkSummary> {
    let Some(Ok(links)) = &s.remote.linked.links else {
        return Vec::new();
    };
    let saved = remote::saved(s);
    links
        .iter()
        .filter(|l| !saved.iter().any(|e| e.environment_id == l.environment_id))
        .collect()
}

/// `https://loriks-mac.tail1.ts.net:8443` → `loriks-mac`: the tailnet's
/// own name is said once, under the Tailscale node.
fn short_host(url: &str) -> String {
    let host = host_of(url);
    match host.split_once('.') {
        Some((first, _)) if host.ends_with(".ts.net") => first.to_string(),
        _ => host.to_string(),
    }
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
        short_host(url)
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

    // Far column (right): computers, then clouds & agent-only links, then
    // phones. Each thing is on the map once.
    let saved = remote::saved(s);
    let model = far_model(s);
    let mut far = col().w(216.).shrink().min_w(120.).gap(6.);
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
    for (ix, (name, cloud)) in model.links.iter().enumerate().take(2) {
        far = far.child(
            far_chip(
                p,
                None,
                if *cloud {
                    &crate::icons::CLOUD
                } else {
                    &crate::icons::BOT
                },
                name,
                (!*cloud).then_some("Agents only"),
                Some(link_mark_el(p, LinkMark::Outbound)),
            )
            .key(format!("mesh-link-{ix}")),
        );
    }
    if let Some(phones) = &model.phones {
        far = far.child(
            far_chip(p, None, &crate::icons::SMARTPHONE, phones, None, None)
                .key("mesh-devices-chip"),
        );
    }
    if visible.is_empty() && model.links.is_empty() && model.phones.is_none() {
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
            os_icon(std::env::consts::OS, false),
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
                if !version.is_empty() {
                    // "1.104.7-tfb3b9b296-g0651cc45e" → "1.104.7".
                    let short = version.split('-').next().unwrap_or(version);
                    parts.push(format!("Tailscale {short}"));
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
    use zlo_client::environment_access::{
        DevicePairedBy, DeviceScope, DeviceSummary, EnvironmentDescriptor, PairingMethod,
        PeerLinkAccess,
    };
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
            device: Default::default(),
        });
        assert!(matches!(next_step(&s), NextStep::Ready { .. }));
    }

    fn device(label: &str, os: &str, peer_link: Option<PeerLinkAccess>) -> DeviceSummary {
        DeviceSummary {
            device_id: format!("{label}-{os}-{}", peer_link.is_some()),
            label: label.into(),
            os: os.into(),
            app_version: "1.0.0".into(),
            paired_by: DevicePairedBy::OneTimeCode,
            created_at: chrono::Utc::now(),
            last_seen_at: None,
            revoked_at: None,
            current: false,
            scopes: DeviceScope::all(),
            peer_link,
            expires_at: None,
            environment_id: None,
        }
    }

    /// The bug report: the chip said "1 phone · 2 computers" for one phone
    /// plus fedora's app and fedora's agent link. Only phones are counted;
    /// fedora is on the map once, as its own chip.
    #[test]
    fn far_column_counts_phones_only_and_each_thing_once() {
        let mut s = crate::chat::fixtures::test_state();
        s.fixture = true;
        s.remote.registry.environments = vec![SavedEnvironment {
            environment_id: "env-b".into(),
            label: "fedora".into(),
            routes: Vec::new(),
            legacy_token: false,
        }];
        s.remote.page.devices = Some(Ok(vec![
            device("Xiaomi", "Android", None),
            device("fedora", "linux", None),
            device("fedora", "linux", Some(PeerLinkAccess::Operate)),
        ]));
        let link = |env: &str, label: &str, url: &str, revoked| PeerLinkSummary {
            environment_id: env.into(),
            label: label.into(),
            urls: vec![url.into()],
            access: PeerLinkAccess::Operate,
            linked_at: chrono::Utc::now(),
            expires_at: chrono::Utc::now(),
            preference: Default::default(),
            revoked,
            device: Default::default(),
        };
        s.remote.linked.links = Some(Ok(vec![
            link("cloud", "Verpin cloud", "https://x.convex.site/zlo", false),
            link("env-b", "fedora", "https://fedora.tail1.ts.net", false),
            link("vps", "vps", "https://vps.tail1.ts.net", false),
            link("gone", "Old cloud", "https://old.example.com", true),
        ]));

        let far = far_model(&s);
        assert_eq!(far.computers, [("env-b".to_string(), "fedora".to_string())]);
        assert_eq!(
            far.links,
            [
                ("Verpin cloud".to_string(), true),
                ("vps".to_string(), false)
            ]
        );
        assert_eq!(far.phones.as_deref(), Some("1 phone"));

        // An agent link on a phone-like OS is still no phone; a revoked
        // phone is gone; two phones say so.
        let mut revoked = device("Old phone", "iOS", None);
        revoked.revoked_at = Some(chrono::Utc::now());
        s.remote.page.devices = Some(Ok(vec![
            device("fedora", "linux", None),
            device("tablet-agents", "Android", Some(PeerLinkAccess::Full)),
            revoked,
        ]));
        assert_eq!(far_model(&s).phones, None);
        s.remote.page.devices = Some(Ok(vec![
            device("Pixel", "Android", None),
            device("iPhone", "iOS", None),
        ]));
        assert_eq!(far_model(&s).phones.as_deref(), Some("2 phones"));
    }

    #[test]
    fn hub_address_drops_the_tailnet_name() {
        assert_eq!(
            short_host("https://loriks-mac.tail1.ts.net:8443"),
            "loriks-mac"
        );
        assert_eq!(short_host("http://192.168.1.4:3000"), "192.168.1.4");
    }
}
