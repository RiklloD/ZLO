//! Settings → Computers (T3 Code's environments page, on Tailscale):
//!
//! 1. **Mesh map** (`mesh::hero`): at-a-glance topology of This Mac, Tailscale,
//!    remote computers and paired devices, with one status strip for the next
//!    missing Tailscale step.
//! 2. **Computers**: one card per machine showing live state, exact route, and
//!    active function pills, plus the "New threads start on" row.
//! 3. **Pair a phone or computer** (`qr::pair_and_devices_card`): auto-generated
//!    QR code for the ZLO phone app, scope switcher, copyable link/code, and
//!    the active computer's paired devices list.
//! 4. **Add a computer**: Tailscale one-click discovery first, then "Other ways"
//!    (link/code or SSH) folded underneath.
//! 5. **Agent links** (`agent_requests::linked_section`): cross-machine agent
//!    delegation.
//!
//! Behaviour lives in `remote::pairing`; this file and its submodules only draw.

use rune::{Color, Cx, El, col, el, row, text};
use rune_kit::Kit;
use zlo_client::environment_access::{PairingMethod, PeerLinkAccess};
use zlo_client::environments::{Route, RouteKind, SavedEnvironment, THIS_MAC, host_of};
use zlo_client::peer::PeerLinkSummary;

use super::common::controls::{input, muted, press_button, styled};
use super::common::ts::{MONO_XS, sm_medium, xs};
use super::common::{
    Btn, SM, Tone, XS, block_fill, button, card, error_line, glyph, group_header, header, label,
    loading, notice_line, page_body, refresh_busy, rows_card, switch, tab_bar, tag,
};
use crate::design::kit::loops;
use crate::design::{CONTROL_RADIUS, Palette, motion};
use crate::remote::config_sync::{self, Tone as SyncTone};
use crate::remote::pairing::{self, AddVia};
use crate::remote::updates::{self, RowState};
use crate::remote::{self, EnvState};
use crate::state::State;
use crate::workspace::shell::update_button;

pub(crate) mod default_computer;
pub mod fixtures;
mod mesh;
pub(crate) mod qr;
mod sync;

pub fn opened(s: &mut State) {
    pairing::opened(s);
}

/// The person's Refresh: a tailnet scan it starts lands with motion (new
/// computers wipe in, gone ones fold away); scans on their own land at once.
fn refresh(s: &mut State) {
    let scanning = s.remote.page.discovering;
    pairing::opened(s);
    remote::peers::wake_asleep(s);
    if !scanning && s.remote.page.discovering {
        s.remote.page.scan_shown = true;
    }
}

#[cfg(test)]
pub(crate) fn refresh_for_test(s: &mut State) {
    refresh(s);
}

pub fn view(s: &State, _cx: &mut Cx<State>, k: &Kit, layer: &mut Vec<El>) -> El {
    let p = &s.palette;
    let page = &s.remote.page;
    let mut body = col().w_full().child(header(
        p,
        "Computers",
        refresh_busy(k, "computers-refresh", page.discovering, refresh),
    ));
    if let Some(e) = &page.error {
        body = body.child(error_line(p, e).key("computers-error"));
    }
    if let Some(n) = &page.notice {
        body = body.child(notice_line(n, p.success).key("computers-notice"));
    }

    // 1. Mesh map hero
    body = body.child(mesh::hero(s, k));

    // 2. Computers (individual cards + default-computer row)
    let mut computer_cards = col().w_full().gap(8.);
    if !s.remote.app_only {
        computer_cards = computer_cards.child(this_mac_card(s, k));
    }
    for env in remote::saved(s) {
        computer_cards = computer_cards.child(saved_computer_card(s, k, env));
    }
    body = body
        .child(group_header(p, "Computers", None))
        .child(computer_cards)
        .children(default_computer::row_card(s, k, layer));

    // 3. Pair a phone or computer (auto QR + paired devices)
    if s.rt.backend.is_some() || s.fixture {
        body = body
            .child(group_header(
                p,
                "Pair a phone or computer",
                Some("Scan with the ZLO phone app, or open the link on the other device. Each code works once."),
            ))
            .child(qr::pair_and_devices_card(s, k));
    }

    // 4. Add a computer (Tailscale peers + folded Other ways)
    body = body
        .child(group_header(
            p,
            "Add a computer",
            Some("Another computer running ZLO. Over Tailscale the connection stays private and encrypted end to end."),
        ))
        .child(add_computer_card(s, k));

    // 5. Agent links (power-user cross-machine delegation)
    if s.rt.backend.is_some() || s.fixture {
        let active_label = s.onboarding.computer.label();
        body = body
            .child(group_header(
                p,
                "Agent links",
                Some(&format!(
                    "Let agents on {active_label} hand work to your other computers."
                )),
            ))
            .child(super::agent_requests::linked_section(s, k));
    }

    page_body("computers-page", body)
}

// ── Shared card primitives ───────────────────────────────────────────────

fn computer_state_tag(
    s: &State,
    st: &EnvState,
    focused: bool,
    needs_attention: bool,
) -> Option<El> {
    let p = &s.palette;
    if needs_attention && !matches!(st, EnvState::Blocked(_)) {
        return Some(tag(p, "Needs attention", Tone::Warning));
    }
    Some(match st {
        EnvState::Connected if focused => tag(p, "In use", Tone::Success),
        EnvState::Connected => tag(p, "Connected", Tone::Secondary),
        EnvState::Connecting => tag(p, "Connecting…", Tone::Secondary)
            .key("connecting")
            .cycle(loops::breathe(1.2, 0., &loops::BREATH_55)),
        EnvState::Asleep => tag(p, "Asleep", Tone::Secondary),
        EnvState::Blocked(_) => tag(p, "Not connected", Tone::Danger),
        EnvState::Saved => return None,
    })
}

fn fn_pill(p: &Palette, icon: &'static rune::Icon, text_label: &str, ink: Option<Color>) -> El {
    row()
        .h(22.)
        .px(8.)
        .gap(5.)
        .center_y()
        .radius(CONTROL_RADIUS)
        .continuous_corners()
        .fill(block_fill(p))
        .child(glyph(icon, 12., ink.unwrap_or(p.text_muted)))
        .child(label(text_label, XS, 500., p.text).single_line())
}

fn route_line(
    p: &Palette,
    icon: &'static rune::Icon,
    kind: &str,
    addr: &str,
    extra_routes: usize,
) -> El {
    let mut r = row()
        .gap(6.)
        .center_y()
        .child(glyph(icon, 12., p.text_faint))
        .child(label(kind, XS, 500., p.text_muted).single_line())
        .child(label("·", XS, 400., p.text_faint))
        .child(
            styled(addr.to_string(), MONO_XS, p.text_muted)
                .selectable(true)
                .truncate()
                .min_w(0.),
        );
    if extra_routes > 0 {
        r = r.child(label("·", XS, 400., p.text_faint)).child(styled(
            format!("+{extra_routes} fallback"),
            xs(),
            p.text_faint,
        ));
    }
    r
}

fn describe_route(route: &Route) -> (&'static rune::Icon, &'static str, String) {
    match route.kind {
        RouteKind::Tailnet => (
            &crate::icons::SHIELD_CHECK,
            "Tailscale HTTPS",
            host_of(&route.url).to_string(),
        ),
        RouteKind::Ssh => (
            &crate::icons::SQUARE_TERMINAL,
            "SSH tunnel",
            route.caption(),
        ),
        RouteKind::Direct => {
            let host = host_of(&route.url);
            if host.starts_with("100.") || host.ends_with(".ts.net") {
                (&crate::icons::NETWORK, "Tailnet direct", host.to_string())
            } else {
                (&crate::icons::GLOBE, "Direct", host.to_string())
            }
        }
    }
}

fn card_hairline(p: &Palette) -> El {
    el().h(1.)
        .fill(p.border.alpha(p.border.a * 0.6))
        .mx(-12.)
        .a11y_hidden()
}

fn card_switch_row(p: &Palette, key: &str, title: &str, description: &str, control: El) -> El {
    row()
        .key(key.to_string())
        .w_full()
        .min_h(48.)
        .py(4.)
        .gap(12.)
        .center_y()
        .child(
            col()
                .grow(1.)
                .min_w(0.)
                .gap(2.)
                .child(label(title, SM, 500., p.text))
                .child(styled(description.to_string(), xs(), p.text_muted).wrap()),
        )
        .child(control)
}

fn active_device_count(s: &State) -> usize {
    s.remote
        .page
        .devices
        .as_ref()
        .and_then(|r| r.as_ref().ok())
        .map(|list| list.iter().filter(|d| d.revoked_at.is_none()).count())
        .unwrap_or(0)
}

fn linked_peer_for<'a>(s: &'a State, env_id: &str) -> Option<&'a PeerLinkSummary> {
    s.remote
        .linked
        .links
        .as_ref()
        .and_then(|r| r.as_ref().ok())
        .and_then(|list| {
            list.iter()
                .find(|l| !l.revoked && l.environment_id == env_id)
        })
}

fn update_carries_news(state: &RowState) -> bool {
    matches!(
        state,
        RowState::Behind(_)
            | RowState::Downloaded(_)
            | RowState::Downloading(_)
            | RowState::Updating(_)
            | RowState::Failed(_)
            | RowState::NotSetUp { can_enable: true }
    )
}

// ── This Mac card ────────────────────────────────────────────────────────

fn this_mac_card(s: &State, k: &Kit) -> El {
    let p = &s.palette;
    let st = remote::state_of(s, THIS_MAC);
    let focused = !remote::backend_is_remote(s) && s.remote.switching.is_none();
    let runs = s.remote.registry.run_local_backend;
    let access_on = pairing::remote_access_on(s);
    let update_warn = s
        .remote
        .updates
        .rows
        .get(THIS_MAC)
        .is_some_and(|r| matches!(r, RowState::Failed(_)));

    let mut actions = Vec::new();
    if !focused && !matches!(st, EnvState::Connecting) {
        actions.push(press_button(
            k,
            "use-this-mac",
            "Use",
            Btn::Secondary,
            None,
            false,
            |s| remote::peers::focus(s, THIS_MAC),
        ));
    }

    let route = if remote::env_override() {
        route_line(
            p,
            &crate::icons::GLOBE,
            "Override",
            "IRONCLAW_DESKTOP_URL",
            0,
        )
    } else if let Some(url) = s
        .remote
        .descriptor
        .as_ref()
        .and_then(|d| d.tailnet_url.as_ref())
        .filter(|_| !remote::backend_is_remote(s))
    {
        route_line(
            p,
            &crate::icons::SHIELD_CHECK,
            "Tailscale HTTPS",
            url.strip_prefix("https://").unwrap_or(url),
            1,
        )
    } else {
        let addr =
            s.rt.backend
                .as_ref()
                .filter(|_| !remote::backend_is_remote(s))
                .map(|b| {
                    let u = &b.client().connection().base_url;
                    u.strip_prefix("http://")
                        .or_else(|| u.strip_prefix("https://"))
                        .unwrap_or(u)
                        .to_string()
                })
                .unwrap_or_else(|| "127.0.0.1".into());
        route_line(p, &crate::icons::MONITOR, "Local", &addr, 0)
    };

    // Function pills (only what is on)
    let mut pills = Vec::new();
    if runs {
        pills.push(fn_pill(p, &crate::icons::SERVER, "Runs ZLO", None));
    }
    if access_on {
        pills.push(fn_pill(p, &crate::icons::GLOBE, "On tailnet", None));
    }
    if default_computer::effective(s).is_some_and(|(k, _)| k == THIS_MAC) {
        pills.push(fn_pill(p, &crate::icons::STAR, "New threads", None));
    }
    if focused
        && s.remote
            .focused_computer_readiness
            .as_ref()
            .is_some_and(|r| r.ready())
    {
        pills.push(fn_pill(p, &crate::icons::TARGET, "Computer use", None));
    }
    if focused {
        let count = active_device_count(s);
        if count > 0 {
            let text_label = if count == 1 {
                "1 device".to_string()
            } else {
                format!("{count} devices")
            };
            pills.push(fn_pill(p, &crate::icons::SMARTPHONE, &text_label, None));
        }
    }

    let head = row()
        .w_full()
        .gap(12.)
        .center_y()
        .child(
            row()
                .w(32.)
                .h(32.)
                .center()
                .radius(8.)
                .fill(block_fill(p))
                .child(glyph(&crate::icons::LAPTOP, 16., p.text_muted)),
        )
        .child(
            col()
                .grow(1.)
                .min_w(0.)
                .gap(2.)
                .child(
                    row()
                        .gap(8.)
                        .center_y()
                        .child(
                            text(crate::system::this_computer_label())
                                .font(sm_medium())
                                .color(p.text)
                                .truncate(),
                        )
                        .children(computer_state_tag(s, &st, focused, update_warn)),
                )
                .child(route),
        )
        .child(row().gap(6.).center_y().children(actions));

    let mut c = card(p).key("computer-this-mac");
    if focused {
        c = c.border(1., p.border_strong);
    }
    c = c.child(head);
    if !pills.is_empty() {
        c = c.child(row().w_full().gap(6.).flex_wrap().children(pills));
    }
    if let EnvState::Blocked(why) = &st {
        c = c.child(styled(why.clone(), xs(), p.danger).wrap());
    }

    // Switch 1: Run ZLO on this Mac
    c = c.child(card_hairline(p)).child(card_switch_row(
        p,
        "setting-run-local",
        zlo_client::mac_or!("Run ZLO on this Mac", "Run ZLO on this computer"),
        zlo_client::mac_or!(
            "Starts here, stops when you quit. Off: this Mac only connects to others.",
            "Starts here, stops when you quit. Off: this computer only connects to others."
        ),
        switch(
            k,
            runs,
            false,
            zlo_client::mac_or!("Run ZLO on this Mac", "Run ZLO on this computer"),
            move |s: &mut State| pairing::set_run_local(s, !runs),
        ),
    ));

    // Switch 2: Tailscale access (only when this Mac is active and running ZLO)
    if focused && runs && (s.rt.backend.is_some() || s.fixture) {
        let access = &s.remote.page.remote_access;
        let ts_step = mesh::next_step(s);
        let ts_ready = matches!(
            ts_step,
            mesh::NextStep::TurnOnAccess | mesh::NextStep::Ready { .. }
        );
        let desc = if access.busy {
            "Working…".to_string()
        } else if !ts_ready && !access_on {
            "Needs Tailscale running with HTTPS. Fix it above ↑".to_string()
        } else if let Some(url) = s
            .remote
            .descriptor
            .as_ref()
            .and_then(|d| d.tailnet_url.as_ref())
        {
            format!("Reachable at {url} on your tailnet.")
        } else {
            zlo_client::mac_or!(
                "Let your phone and other computers reach this Mac over Tailscale HTTPS.",
                "Let your phone and other computers reach this computer over Tailscale HTTPS."
            )
            .to_string()
        };
        c = c.child(card_hairline(p)).child(card_switch_row(
            p,
            "setting-tailscale-access",
            "Tailscale access",
            &desc,
            switch(
                k,
                access_on,
                access.busy || (!ts_ready && !access_on),
                "Tailscale access",
                move |s: &mut State| pairing::set_remote_access(s, !access_on),
            ),
        ));
        if let Some(n) = &access.note {
            c = c.child(styled(n.clone(), xs(), p.text_muted).wrap());
        }
    }

    if let Some(state) = s.remote.updates.rows.get(THIS_MAC)
        && update_carries_news(state)
        && let Some(u) = update_line_in_card(s, k, THIS_MAC)
    {
        c = c.child(card_hairline(p)).child(u);
    }

    c
}

// ── Saved remote computer card ───────────────────────────────────────────

fn saved_computer_card(s: &State, k: &Kit, env: &SavedEnvironment) -> El {
    let p = &s.palette;
    let id = env.environment_id.clone();
    let st = remote::state_of(s, &id);
    let focused = s.onboarding.computer.key() == id;
    let connected_focused = focused && matches!(st, EnvState::Connected);

    let ssh_only = !env.routes.is_empty() && env.routes.iter().all(|r| r.kind == RouteKind::Ssh);
    let peer_os = s
        .remote
        .page
        .discovery
        .as_ref()
        .and_then(|d| {
            let host = env
                .routes
                .first()
                .map(|r| host_of(&r.url).to_ascii_lowercase())
                .unwrap_or_default();
            d.peers
                .iter()
                .find(|peer| peer.dns_name.eq_ignore_ascii_case(&host))
        })
        .map(|peer| peer.os.as_str())
        .unwrap_or("");
    let icon = mesh::os_icon(peer_os, ssh_only);

    let sync_info = config_sync::line(s, &id, &env.label);
    let update_state = s.remote.updates.rows.get(&id);
    let needs_attention = env.legacy_token
        || update_state.is_some_and(|u| matches!(u, RowState::Failed(_)))
        || sync_info
            .as_ref()
            .is_some_and(|l| matches!(l.tone, SyncTone::Warn | SyncTone::Bad));

    let route = match env.routes.first() {
        Some(r) => {
            let (r_icon, r_kind, r_addr) = describe_route(r);
            route_line(
                p,
                r_icon,
                r_kind,
                &r_addr,
                env.routes.len().saturating_sub(1),
            )
        }
        None => route_line(p, &crate::icons::GLOBE, "Address", "No address", 0),
    };

    // Function pills
    let mut pills = Vec::new();
    if env.routes.iter().any(|r| r.kind == RouteKind::Tailnet) {
        pills.push(fn_pill(p, &crate::icons::GLOBE, "On tailnet", None));
    }
    if default_computer::effective(s).is_some_and(|(k, _)| k == id) {
        pills.push(fn_pill(p, &crate::icons::STAR, "New threads", None));
    }
    if let Some(info) = &sync_info
        && info.on
    {
        match info.tone {
            SyncTone::Good => {
                pills.push(fn_pill(
                    p,
                    &crate::icons::REFRESH_CW,
                    "Synced",
                    Some(p.success),
                ));
            }
            SyncTone::Warn => {
                pills.push(fn_pill(
                    p,
                    &crate::icons::REFRESH_CW,
                    "Restart to apply",
                    Some(p.warning),
                ));
            }
            SyncTone::Quiet if info.text.to_ascii_lowercase().contains("sync") => {
                pills.push(fn_pill(p, &crate::icons::REFRESH_CW, "Syncing…", None));
            }
            _ => {}
        }
    }
    if let Some(link) = linked_peer_for(s, &id) {
        let ink = (link.access == PeerLinkAccess::Full).then_some(p.warning);
        let text_label = format!(
            "Agents · {}",
            crate::remote::linked::access_label(link.access)
        );
        pills.push(fn_pill(p, &crate::icons::BOT, &text_label, ink));
    }
    if focused {
        if s.remote
            .focused_computer_readiness
            .as_ref()
            .is_some_and(|r| r.ready())
        {
            pills.push(fn_pill(p, &crate::icons::TARGET, "Computer use", None));
        }
        let count = active_device_count(s);
        if count > 0 {
            let text_label = if count == 1 {
                "1 device".to_string()
            } else {
                format!("{count} devices")
            };
            pills.push(fn_pill(p, &crate::icons::SMARTPHONE, &text_label, None));
        }
    } else if remote::peers::get(s, &id)
        .and_then(|peer| peer.computer_readiness.as_ref())
        .is_some_and(|r| r.ready())
    {
        pills.push(fn_pill(p, &crate::icons::TARGET, "Computer use", None));
    }

    // Actions
    let mut actions = Vec::new();
    if s.remote.page.confirm_remove.as_deref() == Some(id.as_str()) {
        let yes = id.clone();
        actions.push(press_button(
            k,
            &format!("remove-yes-{id}"),
            "Remove",
            Btn::Danger,
            None,
            false,
            move |s| pairing::remove(s, yes.clone()),
        ));
        actions.push(press_button(
            k,
            &format!("remove-no-{id}"),
            "Keep",
            Btn::Ghost,
            None,
            false,
            |s| s.remote.page.confirm_remove = None,
        ));
    } else {
        if !connected_focused && !matches!(st, EnvState::Connecting) {
            let target = id.clone();
            actions.push(press_button(
                k,
                &format!("connect-{id}"),
                if matches!(st, EnvState::Connected) {
                    "Switch to"
                } else {
                    "Connect"
                },
                Btn::Secondary,
                None,
                false,
                move |s| remote::peers::focus(s, &target),
            ));
        }
        let target = id.clone();
        actions.push(press_button(
            k,
            &format!("remove-{id}"),
            "Remove",
            Btn::Ghost,
            None,
            false,
            move |s| s.remote.page.confirm_remove = Some(target.clone()),
        ));
    }

    let head = row()
        .w_full()
        .gap(12.)
        .center_y()
        .child(
            row()
                .w(32.)
                .h(32.)
                .center()
                .radius(8.)
                .fill(block_fill(p))
                .child(glyph(icon, 16., p.text_muted)),
        )
        .child(
            col()
                .grow(1.)
                .min_w(0.)
                .gap(2.)
                .child(
                    row()
                        .gap(8.)
                        .center_y()
                        .child(
                            text(env.label.clone())
                                .font(sm_medium())
                                .color(p.text)
                                .truncate()
                                .min_w(0.),
                        )
                        .children(computer_state_tag(s, &st, focused, needs_attention)),
                )
                .child(route),
        )
        .child(row().gap(6.).center_y().children(actions));

    let mut c = card(p)
        .key(format!("computer-{id}"))
        .motion(motion::row_resort());
    if focused {
        c = c.border(1., p.border_strong);
    }
    c = c.child(head);
    if !pills.is_empty() {
        c = c.child(row().w_full().gap(6.).flex_wrap().children(pills));
    }
    if env.legacy_token {
        c = c.child(styled(
            "Using a legacy token — re-pair for a per-device token.",
            xs(),
            p.warning,
        ));
    }
    if let EnvState::Blocked(why) = &st {
        c = c.child(styled(why.clone(), xs(), p.danger).wrap());
    }
    if let Some(u) = update_state
        && update_carries_news(u)
        && let Some(line) = update_line_in_card(s, k, &id)
    {
        c = c.child(card_hairline(p)).child(line);
    }
    if let Some(sync_el) = sync::line(s, k, &id, &env.label) {
        c = c.child(card_hairline(p)).child(sync_el);
    }
    if let Some(agents_el) = sync::agents_line(s, k, &id, &env.label) {
        c = c.child(card_hairline(p)).child(agents_el);
    }
    if s.remote.page.confirm_remove.as_deref() == Some(id.as_str()) {
        c = c.child(muted(
            p,
            zlo_client::mac_or!("Removes it and its token from this Mac only. Its conversations stay on that computer.", "Removes it and its token from this computer only. Its conversations stay on that computer."),
        ));
    }
    c
}

// ── Add a computer (Tailscale peers + folded Other ways) ─────────────────

/// The tailnet list's empty state: what to do on the other computer.
pub(crate) const NOTHING_FOUND: &str = "Nothing found yet: on the other computer, install ZLO, \
     sign in to Tailscale with this same account, and turn on Tailscale access (setup offers it, or Settings → Computers).";

fn add_computer_card(s: &State, k: &Kit) -> El {
    let p = &s.palette;
    let page = &s.remote.page;
    let tailnet_ready = matches!(
        mesh::next_step(s),
        mesh::NextStep::TurnOnAccess | mesh::NextStep::Ready { .. }
    );
    let mut rows = Vec::new();

    // Zone A: On your tailnet
    let mut zone_a = col().key("tailnet-found").w_full();
    zone_a = zone_a.child(row().w_full().px(16.).pt(12.).pb(6.).child(label(
        "On your tailnet",
        XS,
        600.,
        p.text_muted,
    )));
    if !tailnet_ready && page.tailscale == Some(false) {
        zone_a = zone_a.child(
            styled(
                zlo_client::mac_or!(
                    "Tailscale isn't ready on this Mac. Fix it above ↑",
                    "Tailscale isn't ready on this computer. Fix it above ↑"
                ),
                xs(),
                p.text_muted,
            )
            .px(16.)
            .pb(14.),
        );
    } else {
        let found = pairing::found_unsaved(s);
        if page.discovering && found.is_empty() {
            zone_a = zone_a.child(
                row()
                    .w_full()
                    .px(16.)
                    .pb(14.)
                    .gap(8.)
                    .center_y()
                    .child(
                        glyph(&crate::icons::LOADER_CIRCLE, 14., p.text_muted)
                            .key("scan-spinner")
                            .cycle(loops::breathe(1.2, 0., &loops::BREATH_55)),
                    )
                    .child(styled("Looking on your tailnet…", xs(), p.text_muted)),
            );
        } else if found.is_empty() {
            zone_a = zone_a.child(muted(p, NOTHING_FOUND).px(16.).pb(14.));
        } else {
            for (ix, f) in found.into_iter().enumerate() {
                if ix > 0 {
                    zone_a = zone_a.child(
                        el().mx(16.)
                            .h(1.)
                            .fill(p.border.alpha(p.border.a * 0.6))
                            .a11y_hidden(),
                    );
                }
                let origin = f.origin.clone();
                let label_text = f.descriptor.label.clone();
                let one_click = f
                    .descriptor
                    .pairing
                    .contains(&PairingMethod::TailnetIdentity);
                let pairing_this = page.busy.as_deref() == Some(label_text.as_str());
                let os_glyph = mesh::os_icon(&f.peer.os, false);

                let action = if one_click {
                    let (o, l) = (origin.clone(), label_text.clone());
                    press_button(
                        k,
                        &format!("one-click-{}", f.peer.dns_name),
                        "Connect",
                        Btn::Secondary,
                        None,
                        pairing_this,
                        move |s| pairing::one_click(s, o.clone(), l.clone()),
                    )
                } else {
                    let (o, l) = (origin.clone(), label_text.clone());
                    press_button(
                        k,
                        &format!("use-code-{}", f.peer.dns_name),
                        "Use a code",
                        Btn::Ghost,
                        None,
                        false,
                        move |s| pairing::use_code_for(s, o.clone(), l.clone()),
                    )
                };

                zone_a = zone_a.child(
                    row()
                        .key(format!("found-{}", f.peer.dns_name))
                        .motion(motion::row_resort())
                        .transition(motion::reveal())
                        .w_full()
                        .px(16.)
                        .py(10.)
                        .gap(12.)
                        .center_y()
                        .child(
                            row()
                                .w(28.)
                                .h(28.)
                                .center()
                                .radius(8.)
                                .fill(block_fill(p))
                                .child(glyph(os_glyph, 14., p.text_muted)),
                        )
                        .child(
                            col()
                                .grow(1.)
                                .min_w(0.)
                                .gap(2.)
                                .child(
                                    row()
                                        .gap(6.)
                                        .center_y()
                                        .child(
                                            text(label_text)
                                                .font(sm_medium())
                                                .color(p.text)
                                                .truncate()
                                                .min_w(0.),
                                        )
                                        .child(tag(
                                            p,
                                            if one_click { "Yours" } else { "Shared" },
                                            Tone::Secondary,
                                        )),
                                )
                                .child(
                                    styled(f.peer.dns_name.clone(), MONO_XS, p.text_muted)
                                        .truncate()
                                        .min_w(0.),
                                ),
                        )
                        .child(action),
                );
            }
        }
    }
    rows.push(zone_a);

    // Zone B: Other ways (collapsible; auto-opens when Tailscale unavailable or pair_target set)
    let open = page.manual_open || !tailnet_ready || page.pair_target.is_some();
    let mut zone_b = col().key("other-ways").w_full();
    zone_b = zone_b.child(
        row()
            .key("other-ways-toggle")
            .w_full()
            .h(44.)
            .px(16.)
            .gap(8.)
            .center_y()
            .on_press(|s: &mut State| {
                s.remote.page.manual_open = !s.remote.page.manual_open;
            })
            .child(glyph(
                if open {
                    &crate::icons::CHEVRON_DOWN
                } else {
                    &crate::icons::CHEVRON_RIGHT
                },
                14.,
                p.text_muted,
            ))
            .child(label(
                "Other ways: a pairing link, a code, or SSH",
                XS,
                500.,
                p.text_muted,
            )),
    );
    if open {
        zone_b = zone_b.child(manual_pairing_body(s, k));
    }
    rows.push(zone_b);

    rows_card(p, rows)
}

fn manual_pairing_body(s: &State, k: &Kit) -> El {
    let p = &s.palette;
    let page = &s.remote.page;
    let busy = page.busy.is_some();

    let tabs = tab_bar(
        k,
        "add-via",
        &[(AddVia::Link, "Link or code"), (AddVia::Ssh, "SSH")],
        page.add_via,
        |s, via| s.remote.page.add_via = via,
    );

    let (input_row, help_line) = match page.add_via {
        AddVia::Link => {
            let target = page
                .pair_target
                .as_ref()
                .map(|(_, label)| format!("Pairing code for {label}"))
                .unwrap_or_else(|| "Pairing link or code".into());
            let r = row()
                .w_full()
                .gap(8.)
                .center_y()
                .child(
                    col().grow(1.).min_w(0.).child(
                        input(&page.input)
                            .placeholder("https://….ts.net/pair#code=…  or  7KQ2-M9XD-4TRA")
                            .label(target)
                            .on_edit(|s: &mut State| &mut s.remote.page.input)
                            .on_submit(|s: &mut State, _: &mut rune::Tx| pairing::submit(s))
                            .build(k)
                            .key("pairing-input"),
                    ),
                )
                .child(
                    loading(
                        button(if busy { "Pairing…" } else { "Pair" }, Btn::Secondary)
                            .disabled(page.input.text.trim().is_empty())
                            .on_press(pairing::submit),
                        busy,
                    )
                    .build(k)
                    .key("pairing-submit"),
                );
            (
                r,
                "Make the code on the other computer: Settings → Computers → Pair a phone or computer, or `zlo pair` in its terminal.",
            )
        }
        AddVia::Ssh => {
            let pairing_this = page.busy.as_deref().is_some_and(|b| {
                zlo_client::ssh::parse_target(&page.ssh_input.text)
                    .is_ok_and(|t| t.destination() == b)
            });
            let r = row()
                .w_full()
                .gap(8.)
                .center_y()
                .child(
                    col().grow(1.).min_w(0.).child(
                        input(&page.ssh_input)
                            .placeholder("user@host  or  user@host:2222")
                            .label("Over SSH")
                            .on_edit(|s: &mut State| &mut s.remote.page.ssh_input)
                            .on_submit(|s: &mut State, _: &mut rune::Tx| pairing::submit_ssh(s))
                            .build(k)
                            .key("ssh-input"),
                    ),
                )
                .child(
                    loading(
                        button(
                            if pairing_this {
                                "Connecting…"
                            } else {
                                "Connect"
                            },
                            Btn::Secondary,
                        )
                        .disabled(busy || page.ssh_input.text.trim().is_empty())
                        .on_press(pairing::submit_ssh),
                        pairing_this,
                    )
                    .build(k)
                    .key("ssh-submit"),
                );
            (
                r,
                "ZLO stays private on that computer; your SSH key does the pairing.",
            )
        }
    };

    col()
        .key("manual-pairing-body")
        .transition(motion::reveal())
        .w_full()
        .px(16.)
        .pb(16.)
        .gap(10.)
        .child(tabs)
        .child(input_row)
        .child(muted(p, help_line))
}

/// Add a computer: shared with setup's Connect step (`onboarding/view.rs`) and
/// Light bundle's `first_computer`.
pub fn add_computer(s: &State, k: &Kit) -> El {
    let p = &s.palette;
    let mut out = col()
        .key("add-computer")
        .w_full()
        .gap(10.)
        .child(add_computer_card(s, k));
    if let Some(e) = &s.remote.page.error {
        out = out.child(styled(e.clone(), xs(), p.danger).wrap());
    }
    out
}

/// A Light bundle with no computer yet: the whole window is "Add a
/// computer" (setup's first step, before there is anything to set up).
pub fn first_computer(s: &State, k: &Kit) -> El {
    let p = &s.palette;
    col()
        .key("first-computer")
        .w_full()
        .h_full()
        .center()
        .padding(32.)
        .child(
            col()
                .w(560.)
                .gap(16.)
                .child(
                    text("Add a computer")
                        .font(rune::TextStyle::new(20., 600.))
                        .color(p.text),
                )
                .child(muted(
                    p,
                    "This ZLO has no backend of its own. Pair the computer that runs it: found on your tailnet, with a pairing link or code, or over SSH.",
                ))
                .child(add_computer(s, k)),
        )
}

// ── Updates (shared with Settings → General) ─────────────────────────────

/// "Check for updates" and the update's next step (download, then restart
/// to install: the sidebar button's own two steps), on Settings → General
/// (each computer's own update state stays under its card here).
pub(crate) fn updates_card(s: &State, k: &Kit) -> El {
    let p = &s.palette;
    let u = &s.remote.updates;
    let busy = u.busy();
    let step = update_button::next_step(s);
    let note = match step {
        _ if u.updating => zlo_client::mac_or!(
            "Installing… This Mac goes last; ZLO reopens when it is done.",
            "Installing… This computer goes last; ZLO reopens when it is done."
        ),
        Some(update_button::Step::Download) => {
            "An update is available. It downloads in the background while you keep working; nothing restarts until you say so."
        }
        Some(update_button::Step::Downloading) => {
            "Downloading the update. Keep working; this takes a few minutes."
        }
        Some(update_button::Step::Install) => {
            "The update is downloaded. Restart when it suits you to install it."
        }
        None => {
            "ZLO checks for updates by itself. An update downloads in the background and is installed only when you restart."
        }
    };
    let mut buttons = vec![press_button(
        k,
        "check-updates",
        "Check for updates",
        Btn::Secondary,
        None,
        u.checking,
        updates::check,
    )];
    match step {
        Some(update_button::Step::Download) if !busy => buttons.push(press_button(
            k,
            "update-download",
            "Download update",
            Btn::Primary,
            Some(&crate::icons::DOWNLOAD),
            false,
            update_button::take_step,
        )),
        Some(update_button::Step::Downloading) => buttons.push(press_button(
            k,
            "update-download",
            "Downloading…",
            Btn::Primary,
            None,
            true,
            |_| {},
        )),
        Some(update_button::Step::Install) if !busy => buttons.push(press_button(
            k,
            "update-install",
            "Restart to install",
            Btn::Primary,
            Some(&crate::icons::REFRESH_CW),
            false,
            update_button::take_step,
        )),
        _ => {}
    }
    // More than This Mac's ZLO waits (another computer, a CLI): review and
    // run all of it, as the sidebar's "Update all" does.
    if crate::workspace::shell::update_everything::offer(s).is_some() {
        buttons.push(press_button(
            k,
            "update-everything",
            "Update all",
            Btn::Primary,
            Some(&crate::icons::DOWNLOAD),
            false,
            crate::workspace::shell::update_everything::open,
        ));
    }
    let mut card_el = col().w_full().padding(16.).gap(10.).child(
        row()
            .w_full()
            .gap(12.)
            .center_y()
            .child(muted(p, note).grow(1.))
            .child(row().gap(6.).center_y().children(buttons)),
    );
    if u.rows
        .values()
        .any(|r| *r == RowState::NotSetUp { can_enable: false })
    {
        card_el = card_el.child(styled(updates::ENABLE_HINT, MONO_XS, p.text_muted).wrap());
    }
    let mut machines: Vec<(String, String)> = Vec::new();
    if !s.remote.app_only {
        machines.push((THIS_MAC.to_string(), crate::system::this_computer_label()));
    }
    machines.extend(
        remote::saved(s)
            .iter()
            .map(|env| (env.environment_id.clone(), env.label.clone())),
    );
    let mut rows = vec![card_el];
    for (key, name) in machines {
        let clis = cli_lines(s, k, &key);
        let zlo = update_line(s, k, &key).map(|line| line.px(0.).pb(0.));
        if zlo.is_none() && clis.is_empty() {
            continue;
        }
        let lines = col().w_full().gap(6.).pr(16.).children(zlo).children(clis);
        rows.push(
            row()
                .key(format!("updates-machine-{key}"))
                .w_full()
                .gap(12.)
                .pl(16.)
                .py(12.)
                .items_start()
                .child(styled(&name, sm_medium(), p.text).w(140.))
                .child(el().grow(1.).min_w(0.).child(lines)),
        );
    }
    rows_card(p, rows)
}

fn update_line_in_card(s: &State, k: &Kit, key: &str) -> Option<El> {
    let p = &s.palette;
    let line = update_line(s, k, key)?;
    Some(
        row()
            .w_full()
            .gap(10.)
            .center_y()
            .pt(4.)
            .child(styled("Updates", xs(), p.text_faint))
            .child(el().grow(1.).min_w(0.).child(line.px(0.).pb(0.))),
    )
}

/// One computer's update state, under its row.
fn update_line(s: &State, k: &Kit, key: &str) -> Option<El> {
    let p = &s.palette;
    let state = s.remote.updates.rows.get(key)?;
    let ink = match state {
        RowState::UpToDate | RowState::Updated(_) => p.success,
        RowState::Behind(_) | RowState::Downloaded(_) => p.warning,
        RowState::Failed(_) => p.danger,
        RowState::Checking
        | RowState::NotSetUp { .. }
        | RowState::LocalBuild(_)
        | RowState::Downloading(_)
        | RowState::Updating(_) => p.text_muted,
    };
    let mut line = row()
        .w_full()
        .gap(10.)
        .center_y()
        .px(16.)
        .pb(12.)
        .key(format!("update-{key}"))
        .child(styled(state.label(), xs(), ink).wrap().grow(1.).min_w(0.));
    if *state == (RowState::NotSetUp { can_enable: true }) {
        let key = key.to_string();
        line = line.child(press_button(
            k,
            &format!("update-on-{key}"),
            "Turn on",
            Btn::Secondary,
            None,
            false,
            move |s| updates::enable(s, &key),
        ));
    } else if updates::can_turn_off(state) {
        let key = key.to_string();
        line = line.child(press_button(
            k,
            &format!("update-off-{key}"),
            "Turn off",
            Btn::Ghost,
            None,
            false,
            move |s| updates::disable(s, &key),
        ));
    }
    Some(line)
}

/// One computer's coding-agent CLIs, under its update line: version, what
/// is newer, and Update (or the update's step and Cancel while it waits).
fn cli_lines(s: &State, k: &Kit, key: &str) -> Vec<El> {
    use crate::remote::everything::{self, CliRead};
    use zlo_client::cli_updates::{CliUpdatePhase, CliVersionState};
    let p = &s.palette;
    let Some(CliRead::Known(view)) = s.remote.everything.clis.get(key) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for agent in view.agents.iter().filter(|a| a.installed) {
        let version = agent.version.as_deref().unwrap_or("version unknown"); // silent-ok: a CLI that did not say its version
        let (words, ink) = match (&agent.update, agent.state) {
            (Some(run), _) if run.phase.is_active() => (run.message.clone(), p.text_muted),
            (Some(run), _) if run.phase == CliUpdatePhase::Failed => {
                (run.message.clone(), p.danger)
            }
            // The updater ran and nothing moved: say so, not just "available".
            (Some(run), _) if run.phase == CliUpdatePhase::Unchanged => {
                (run.message.clone(), p.warning)
            }
            (_, CliVersionState::Behind) => {
                let latest = agent.latest.as_deref().unwrap_or("a newer version"); // silent-ok: behind always names the release
                let why = agent
                    .blocked_reason
                    .as_ref()
                    .or(agent.manual_reason.as_ref())
                    .map(|why| format!(" · {why}"))
                    .unwrap_or_default(); // silent-ok: no reason means one click
                (format!("{latest} available{why}"), p.warning)
            }
            (Some(run), CliVersionState::Current) => (run.message.clone(), p.success),
            (_, CliVersionState::Current) => ("up to date".into(), p.success),
            (_, CliVersionState::Unknown) => ("newest version not known yet".into(), p.text_muted),
        };
        let mut line = row()
            .key(format!("cli-{key}-{}", agent.agent))
            .w_full()
            .gap(10.)
            .center_y()
            .child(styled(format!("{} {version}", agent.label), xs(), p.text).w(170.))
            .child(styled(words, xs(), ink).wrap().grow(1.).min_w(0.));
        // Only before its updater starts (queued); after, it runs to the end.
        let waiting = agent
            .update
            .as_ref()
            .is_some_and(|r| r.phase == CliUpdatePhase::Queued);
        let active = agent.update.as_ref().is_some_and(|r| r.phase.is_active());
        if waiting {
            let (key, id) = (key.to_string(), agent.agent.clone());
            line = line.child(press_button(
                k,
                &format!("cli-cancel-{key}-{id}"),
                "Cancel",
                Btn::Ghost,
                None,
                false,
                move |s| everything::cancel_one(s, &key, id.clone()),
            ));
        } else if agent.offers_update() && !active {
            let (key, id) = (key.to_string(), agent.agent.clone());
            let busy = everything::running(s);
            line = line.child(press_button(
                k,
                &format!("cli-update-{key}-{id}"),
                "Update",
                Btn::Secondary,
                None,
                busy,
                move |s| everything::update_one(s, &key, id.clone()),
            ));
        }
        out.push(line);
    }
    out
}
