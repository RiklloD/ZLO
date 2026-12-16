//! Settings → Computers: the labelled sections under a saved computer's
//! head — **Agents** (`remote::agent_links`: each direction on its own
//! row with a status pill, and "Re-link agents" / "Link both ways") and
//! **Sync & updates** (`remote::config_sync`: what the last pass came to,
//! "Sync now", and the computer's switch).

use rune::{El, col, row};
use rune_kit::Kit;
use zlo_client::environment_access::PeerLinkAccess;
use zlo_client::environments::THIS_MAC;
use zlo_client::os_words::{THIS_COMPUTER, THIS_COMPUTER_UPPER};
use zlo_client::peer_link_pair::{Blocker, BothWays, LinkState};

use super::roles::{self, AgentFix, DirStatus};
use crate::pages::common::controls::{press_button, styled};
use crate::pages::common::ts::{xs, xs_medium};
use crate::pages::common::{Btn, switch, tag};
use crate::remote::agent_links::{self, Phase, Tone as LinkTone};
use crate::remote::config_sync::{self, Tone as SyncTone};
use crate::state::State;

/// Width of a section's label column, so the three sections line up.
const LABEL_W: f32 = 112.;

/// One labelled section of a computer card: `title` on the left (with an
/// optional second line), `body` beside it.
pub(super) fn section(s: &State, key: &str, title: &str, sub: Option<&str>, body: El) -> El {
    let p = &s.palette;
    row()
        .w_full()
        .gap(12.)
        .pt(4.)
        .key(key.to_string())
        .child(
            col()
                .w(LABEL_W)
                .gap(1.)
                .child(styled(title, xs_medium(), p.text_muted))
                .children(sub.map(|sub| styled(sub, xs(), p.text_faint))),
        )
        .child(col().grow(1.).min_w(0.).gap(6.).child(body))
}

/// The settings-sync line: shown when carrying news (warn/bad/actionable)
/// or when toggled off.
pub(super) fn line(s: &State, k: &Kit, key: &str, label: &str) -> Option<El> {
    let p = &s.palette;
    let line = config_sync::line(s, key, label)?;
    let ink = match line.tone {
        SyncTone::Quiet => p.text_muted,
        SyncTone::Good => p.success,
        SyncTone::Warn => p.warning,
        SyncTone::Bad => p.danger,
    };
    let mut out = row()
        .w_full()
        .gap(10.)
        .center_y()
        .key(format!("sync-{key}"))
        .child(styled(line.text, xs(), ink).wrap().grow(1.).min_w(0.));
    if line.can_sync {
        let target = key.to_string();
        out = out.child(press_button(
            k,
            &format!("sync-now-{key}"),
            "Sync now",
            Btn::Ghost,
            None,
            false,
            move |s| config_sync::sync_now(s, &target),
        ));
    }
    let target = key.to_string();
    let on = line.on;
    Some(out.child(switch(
        k,
        on,
        false,
        &format!("Sync settings with {label}"),
        move |s: &mut State| config_sync::set_enabled(s, &target, !on),
    )))
}

/// What the Agents section of one computer's card shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AgentModel {
    /// Outbound then inbound, `(title, status)`, once both were checked.
    pub rows: Option<[(String, DirStatus); 2]>,
    /// The single line said instead of rows (checking, not checked,
    /// IronClaw not running here).
    pub summary: Option<(String, LinkTone)>,
    pub fix: Option<AgentFix>,
    /// "Turn on Tailscale access" here fixes the inbound direction.
    pub access_here: bool,
    /// The Linux-only Tailscale operator step, on the other computer
    /// and/or this one.
    pub hints: Vec<String>,
}

/// The Agents section's content for computer `key`, or `None` when there
/// is nothing to say (a Light install, this computer itself, not
/// connected).
pub(crate) fn agent_model(s: &State, key: &str, label: &str) -> Option<AgentModel> {
    let line = agent_links::line(s, key, label)?;
    let checked = match s.remote.agent_links.phase(key) {
        Some(Phase::Done(both)) if !s.remote.agent_links.running(key) => Some(both),
        _ => None,
    };
    let Some(both) = checked else {
        return Some(AgentModel {
            rows: None,
            summary: Some((line.text, line.tone)),
            fix: line.can_link.then_some(AgentFix::LinkBoth),
            access_here: line.access_here,
            hints: Vec::new(),
        });
    };
    let out = roles::dir_status(
        &both.here_to_there,
        outbound_record(s, key),
        label,
        THIS_COMPUTER,
    );
    let back = roles::dir_status(
        &both.there_to_here,
        inbound_record(s, key),
        THIS_COMPUTER,
        label,
    );
    let fix = roles::agent_fix(&out, &back);
    let hints = operator_hints(
        both,
        label,
        agent_links::target_is_linux(s, key),
        cfg!(target_os = "linux"),
    );
    Some(AgentModel {
        rows: Some([
            (roles::direction_title(THIS_COMPUTER_UPPER, label), out),
            (roles::direction_title(label, THIS_COMPUTER_UPPER), back),
        ]),
        summary: None,
        fix,
        access_here: line.access_here,
        hints,
    })
}

/// On Linux, Tailscale access needs `sudo tailscale set --operator=$USER`
/// once: said for `label` when the outbound direction cannot reach it,
/// and for this computer when the inbound one cannot reach here.
pub(crate) fn operator_hints(
    both: &BothWays,
    label: &str,
    there_is_linux: bool,
    here_is_linux: bool,
) -> Vec<String> {
    let unreachable = LinkState::Blocked(Blocker::TargetUnreachableAddress);
    let mut hints = Vec::new();
    if both.here_to_there == unreachable && there_is_linux {
        hints.push(format!(
            "On {label}, run `sudo tailscale set --operator=$USER` first."
        ));
    }
    if both.there_to_here == unreachable && here_is_linux {
        hints.push(format!(
            "On {THIS_COMPUTER}, run `sudo tailscale set --operator=$USER` first."
        ));
    }
    hints
}

/// The link this computer holds to `key`: its access and whether it was
/// revoked there. Only known while this computer's backend is the one
/// the page reads.
fn outbound_record(s: &State, key: &str) -> Option<(PeerLinkAccess, bool)> {
    if crate::remote::backend_is_remote(s) {
        return None;
    }
    let links = s.remote.linked.links.as_ref()?.as_ref().ok()?;
    let mine = links.iter().filter(|l| l.environment_id == key);
    let mut best = None;
    for l in mine {
        if !l.revoked {
            return Some((l.access, false));
        }
        best = Some((l.access, true));
    }
    best
}

/// The peer-link device `key` holds on this computer: its access and
/// whether it was revoked here.
fn inbound_record(s: &State, key: &str) -> Option<(PeerLinkAccess, bool)> {
    if crate::remote::backend_is_remote(s) || key == THIS_MAC {
        return None;
    }
    let devices = s.remote.page.devices.as_ref()?.as_ref().ok()?;
    let mut best = None;
    for d in devices
        .iter()
        .filter(|d| d.environment_id.as_deref() == Some(key))
    {
        let Some(access) = d.peer_link else { continue };
        if d.revoked_at.is_none() {
            return Some((access, false));
        }
        best = Some((access, true));
    }
    best
}

/// The Agents section's body: one row per direction with its pill, and
/// the one fix beside them.
pub(super) fn agents_body(s: &State, k: &Kit, key: &str, label: &str) -> Option<El> {
    let p = &s.palette;
    let model = agent_model(s, key, label)?;
    let mut lines = col().grow(1.).min_w(0.).gap(4.);
    if let Some(rows) = &model.rows {
        for (ix, (title, status)) in rows.iter().enumerate() {
            lines = lines.child(
                row()
                    .key(format!("agents-dir-{ix}-{key}"))
                    .gap(8.)
                    .center_y()
                    .child(
                        styled(title.clone(), xs(), p.text)
                            .truncate()
                            .min_w(0.)
                            .grow(1.),
                    )
                    .child(tag(p, &status.pill(), status.tone())),
            );
            if let Some(why) = status.reason() {
                lines = lines.child(
                    styled(why.to_string(), xs(), p.danger)
                        .wrap()
                        .key(format!("agents-why-{ix}-{key}")),
                );
            }
        }
    }
    if let Some((text, tone)) = &model.summary {
        let ink = match tone {
            LinkTone::Quiet => p.text_muted,
            LinkTone::Good => p.success,
            LinkTone::Warn => p.warning,
        };
        lines = lines.child(styled(text.clone(), xs(), ink).wrap());
    }
    for hint in &model.hints {
        lines = lines.child(styled(hint.clone(), xs(), p.text_faint).wrap());
    }
    if model.rows.is_some() {
        lines = lines.child(styled(roles::ACCESS_LEGEND, xs(), p.text_faint).wrap());
    }
    let mut actions = col().gap(6.);
    if let Some(fix) = model.fix {
        let target = key.to_string();
        actions = actions.child(press_button(
            k,
            &format!("agents-link-{key}"),
            fix.label(),
            if fix == AgentFix::Relink {
                Btn::Secondary
            } else {
                Btn::Ghost
            },
            None,
            false,
            move |s| agent_links::link_now(s, &target),
        ));
    }
    if model.access_here {
        let busy = s.remote.page.remote_access.busy;
        actions = actions.child(press_button(
            k,
            &format!("agents-access-{key}"),
            "Turn on Tailscale access",
            Btn::Ghost,
            None,
            busy,
            |s| crate::remote::pairing::set_remote_access(s, true),
        ));
    }
    Some(
        row()
            .w_full()
            .gap(10.)
            .key(format!("agents-{key}"))
            .child(lines)
            .child(actions),
    )
}
