//! Settings → Computers: the settings-sync line under a saved computer
//! (`remote::config_sync`): what the last pass came to, "Sync now", and
//! the computer's switch; and the agent-links line
//! (`remote::agent_links`): both directions, or what blocks one, with
//! "Link both ways".

use rune::{El, row};
use rune_kit::Kit;

use crate::pages::common::controls::{press_button, styled};
use crate::pages::common::ts::xs;
use crate::pages::common::{Btn, switch};
use crate::remote::agent_links::{self, Tone as LinkTone};
use crate::remote::config_sync::{self, Tone as SyncTone};
use crate::state::State;

/// Whether this computer and that one keep the same settings, under its
/// card.
/// Shown when carrying news (warn/bad/actionable) or when toggled off.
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
        .pt(4.)
        .key(format!("sync-{key}"))
        .child(styled("Sync", xs(), p.text_faint))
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

/// Whether this computer's agents and that one's are linked, each way,
/// under its card.
pub(super) fn agents_line(s: &State, k: &Kit, key: &str, label: &str) -> Option<El> {
    let p = &s.palette;
    let line = agent_links::line(s, key, label)?;
    let ink = match line.tone {
        LinkTone::Quiet => p.text_muted,
        LinkTone::Good => p.success,
        LinkTone::Warn => p.warning,
    };
    let mut out = row()
        .w_full()
        .gap(10.)
        .center_y()
        .pt(4.)
        .key(format!("agents-{key}"))
        .child(styled("Agents", xs(), p.text_faint))
        .child(styled(line.text, xs(), ink).wrap().grow(1.).min_w(0.));
    if line.access_here {
        let busy = s.remote.page.remote_access.busy;
        out = out.child(press_button(
            k,
            &format!("agents-access-{key}"),
            "Turn on Tailscale access",
            Btn::Ghost,
            None,
            busy,
            |s| crate::remote::pairing::set_remote_access(s, true),
        ));
    }
    if line.can_link {
        let target = key.to_string();
        out = out.child(press_button(
            k,
            &format!("agents-link-{key}"),
            "Link both ways",
            Btn::Ghost,
            None,
            false,
            move |s| agent_links::link_now(s, &target),
        ));
    }
    Some(out)
}
