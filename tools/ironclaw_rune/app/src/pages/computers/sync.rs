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
use zlo_client::peer::PeerLinkSummary;
use zlo_client::peer_link_pair::{Blocker, BothWays, LinkState};

use super::roles::{self, AgentFix, DirStatus};
use crate::pages::common::controls::{press_button, styled};
use crate::pages::common::ts::{xs, xs_medium};
use crate::pages::common::{Btn, block_fill, glyph, switch, tag};
use crate::remote::agent_links::{self, Phase, Tone as LinkTone};
use crate::remote::config_sync::{self, Tone as SyncTone};
use crate::remote::linked::{self, access_label, preference_label};
use crate::state::State;

/// Width of a section's label column, so the three sections line up
/// ("This computer → fedora" fits on Linux).
const LABEL_W: f32 = 136.;

/// One labelled section of a computer card: `title` on the left (with an
/// optional second line), `body` beside it.
pub(super) fn section(s: &State, key: &str, title: &str, sub: Option<El>, body: El) -> El {
    let p = &s.palette;
    row()
        .w_full()
        .gap(12.)
        .pt(4.)
        .key(key.to_string())
        .child(
            col()
                .w(LABEL_W)
                .gap(2.)
                .child(styled(title, xs_medium(), p.text_muted))
                .children(sub),
        )
        .child(col().grow(1.).min_w(0.).gap(6.).child(body))
}

/// A section's second line: `from → to`, or `from ⇄ to` when `both`.
pub(super) fn direction_sub(s: &State, from: &str, to: &str, both: bool) -> El {
    let p = &s.palette;
    let arrow = if both {
        &crate::icons::ARROW_LEFT_RIGHT
    } else {
        &crate::icons::ARROW_RIGHT
    };
    row()
        .w_full()
        .gap(4.)
        .center_y()
        .label(if both {
            format!("{from} and {to}, both ways")
        } else {
            format!("{from} to {to}")
        })
        .child(styled(from, xs(), p.text_faint).single_line())
        .child(glyph(arrow, 11., p.text_faint))
        .child(styled(to, xs(), p.text_faint).truncate().min_w(0.))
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
    let open = s.remote.page.sync_notes.as_deref() == Some(key);
    let said = if line.notes.is_empty() {
        styled(line.text, xs(), ink).wrap().grow(1.).min_w(0.)
    } else {
        let count = line.notes.len();
        let target = key.to_string();
        row()
            .key(format!("sync-notes-toggle-{key}"))
            .role("button")
            .label(format!("Settings synced with {label}, {count} notes"))
            .grow(1.)
            .min_w(0.)
            .gap(6.)
            .py(4.)
            .center_y()
            .on_press(move |s: &mut State| {
                let shown = &mut s.remote.page.sync_notes;
                *shown = (shown.as_deref() != Some(&target)).then(|| target.clone());
            })
            .child(styled(
                format!("Settings synced, with {count} notes"),
                xs(),
                ink,
            ))
            .child(glyph(
                if open {
                    &crate::icons::CHEVRON_DOWN
                } else {
                    &crate::icons::CHEVRON_RIGHT
                },
                12.,
                ink,
            ))
    };
    let mut out = row()
        .w_full()
        .gap(10.)
        .center_y()
        .key(format!("sync-{key}"))
        .child(said);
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
    let head = out.child(switch(
        k,
        on,
        false,
        &format!("Sync settings with {label}"),
        move |s: &mut State| config_sync::set_enabled(s, &target, !on),
    ));
    if !open || line.notes.is_empty() {
        return Some(head);
    }
    let notes = line.notes.iter().enumerate().map(|(at, note)| {
        row()
            .key(format!("sync-note-{key}-{at}"))
            .w_full()
            .gap(8.)
            .child(styled("·", xs(), p.text_faint))
            .child(
                styled(note.clone(), xs(), p.text_muted)
                    .wrap()
                    .grow(1.)
                    .min_w(0.)
                    .selectable(true),
            )
    });
    Some(
        col().w_full().gap(6.).child(head).child(
            col()
                .key(format!("sync-notes-{key}"))
                .transition(crate::design::motion::reveal())
                .w_full()
                .gap(4.)
                .pb(4.)
                .children(notes),
        ),
    )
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
        inbound_record(s, key, label),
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

/// The link this computer holds to `key` (a live one before a revoked
/// one). Only known while this computer's backend is the one the page
/// reads.
pub(crate) fn outbound_link<'a>(s: &'a State, key: &str) -> Option<&'a PeerLinkSummary> {
    if crate::remote::backend_is_remote(s) {
        return None;
    }
    let links = s.remote.linked.links.as_ref()?.as_ref().ok()?;
    let mut mine = links.iter().filter(|l| l.environment_id == key);
    let first = mine.next()?;
    if !first.revoked {
        return Some(first);
    }
    Some(mine.find(|l| !l.revoked).unwrap_or(first))
}

fn outbound_record(s: &State, key: &str) -> Option<(PeerLinkAccess, bool)> {
    outbound_link(s, key).map(|l| (l.access, l.revoked))
}

/// The peer-link device `key` holds on this computer: its access and
/// whether it was revoked here.
fn inbound_record(s: &State, key: &str, label: &str) -> Option<(PeerLinkAccess, bool)> {
    if crate::remote::backend_is_remote(s) || key == THIS_MAC {
        return None;
    }
    let devices = s.remote.page.devices.as_ref()?.as_ref().ok()?;
    roles::inbound_link_record(devices, key, label)
}

/// The access legend: each level and what it allows, in one quiet bar.
fn access_legend(s: &State) -> El {
    let p = &s.palette;
    let mut bar = col()
        .key("access-legend")
        .w_full()
        .px(10.)
        .py(8.)
        .gap(4.)
        .radius(crate::design::CONTROL_RADIUS)
        .continuous_corners()
        .fill(block_fill(p));
    for (access, allows) in roles::ACCESS_LEVELS {
        bar = bar.child(
            row()
                .w_full()
                .gap(10.)
                .center_y()
                .child(
                    styled(access_label(access), xs_medium(), p.text_muted)
                        .single_line()
                        .w(84.),
                )
                .child(styled(allows, xs(), p.text_faint).truncate().min_w(0.)),
        );
    }
    bar
}

/// Under the agent rows: how often agents here hand work to `label`
/// (Balance), and forgetting the link — on the computer's own card, not
/// in a second list further down.
fn handoff_footer(s: &State, k: &Kit, link: &PeerLinkSummary, label: &str) -> El {
    let p = &s.palette;
    let env = link.environment_id.clone();
    let pref = link.preference;
    let confirming = s.remote.linked.confirm_forget.as_deref() == Some(env.as_str());
    let (e1, e2, e3) = (env.clone(), env.clone(), env.clone());
    let mut out = row()
        .key(format!("handoff-{env}"))
        .w_full()
        .gap(6.)
        .center_y()
        .child(
            styled(
                if confirming {
                    format!("Agents here stop handing work to {label}.")
                } else {
                    format!("How often agents here hand work to {label}")
                },
                xs(),
                if confirming { p.danger } else { p.text_faint },
            )
            .truncate()
            .min_w(0.)
            .grow(1.),
        );
    if !link.revoked && !confirming {
        out = out.child(press_button(
            k,
            &format!("pref-{env}"),
            &format!("Balance: {}", preference_label(pref)),
            Btn::Secondary,
            None,
            false,
            move |s| linked::cycle_preference(s, e3.clone(), pref),
        ));
    }
    out.child(if confirming {
        press_button(
            k,
            &format!("forget-confirm-{env}"),
            "Forget here",
            Btn::Danger,
            None,
            false,
            move |s| linked::forget(s, e1.clone()),
        )
    } else {
        press_button(
            k,
            &format!("forget-{env}"),
            "Forget link",
            Btn::Quiet,
            None,
            false,
            move |s| linked::ask_forget(s, e2.clone()),
        )
    })
}

/// The Agents section's body: one row per direction with its pill, the
/// one fix beside them, then Balance for this computer's link. `legend`:
/// this card is the one that explains the access levels.
pub(super) fn agents_body(s: &State, k: &Kit, key: &str, label: &str, legend: bool) -> Option<El> {
    let p = &s.palette;
    let model = agent_model(s, key, label)?;
    let mut lines = col().grow(1.).min_w(0.).gap(6.);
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
    let mut actions = col().gap(6.);
    let mut any_action = false;
    if let Some(fix) = model.fix {
        any_action = true;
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
        any_action = true;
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
    let mut top = row().w_full().gap(10.).child(lines);
    if any_action {
        top = top.child(actions);
    }
    let mut out = col()
        .w_full()
        .gap(8.)
        .key(format!("agents-{key}"))
        .child(top);
    if let Some(link) = outbound_link(s, key) {
        out = out
            .child(handoff_footer(s, k, link, label))
            .children(crate::pages::link_tasks::rows(s, k, key));
    }
    if legend && model.rows.is_some() {
        out = out.child(access_legend(s));
    }
    Some(out)
}
