//! Which computer a machine-scoped Settings page configures.
//!
//! Plugins, Computer Use, providers, keys, CLIs, permissions and
//! automations belong to one computer's backend: the focused one. Without a
//! word on the page, that silently followed whichever thread was opened
//! last. The banner at the top of each such page names the computer (with
//! its operating system when known) and, when there are several, switches
//! between them right there.

use rune::{El, row};
use rune_kit::Kit;
use zlo_client::computer_use::ComputerUsePlatform;
use zlo_client::environments::THIS_MAC;

use super::common::{Tone, XS, choice, label, pressable, tag};
use crate::remote::peers;
use crate::state::{Page, State};

/// Pages whose settings live on the focused computer's backend.
pub fn machine_scoped(page: Page) -> bool {
    matches!(
        page,
        Page::Extensions
            | Page::Providers
            | Page::Keys
            | Page::Automations
            | Page::Skills
            | Page::Hooks
            | Page::Permissions
            | Page::Operator
    )
}

/// An operating system's name for the badge.
fn os_name(platform: ComputerUsePlatform) -> Option<&'static str> {
    match platform {
        ComputerUsePlatform::Macos => Some("macOS"),
        ComputerUsePlatform::Linux => Some("Linux"),
        ComputerUsePlatform::Windows => Some("Windows"),
        ComputerUsePlatform::Unsupported => None,
    }
}

/// This app's own operating system (the computer it runs on).
fn own_os() -> Option<&'static str> {
    match std::env::consts::OS {
        "macos" => Some("macOS"),
        "linux" => Some("Linux"),
        "windows" => Some("Windows"),
        _ => None,
    }
}

/// One computer the banner offers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub key: String,
    pub label: String,
    pub os: Option<&'static str>,
    pub focused: bool,
    pub ready: bool,
}

/// The computers, this one first and the others as they were added: the
/// order stays when another is picked, so nothing moves under the pointer.
pub fn targets(s: &State) -> Vec<Target> {
    let mut out: Vec<Target> = peers::usable(s)
        .into_iter()
        .enumerate()
        .map(|(at, choice)| {
            let readiness = if at == 0 {
                s.remote.focused_computer_readiness.as_ref()
            } else {
                peers::get(s, &choice.key).and_then(|p| p.computer_readiness.as_ref())
            };
            let os = readiness
                .and_then(|r| os_name(r.platform))
                .or_else(|| choice.this_mac.then(own_os).flatten());
            Target {
                key: choice.key,
                label: choice.label,
                os,
                focused: at == 0,
                ready: choice.ready,
            }
        })
        .collect();
    let saved = crate::remote::saved(s);
    out.sort_by_key(|target| {
        let place = saved.iter().position(|e| e.environment_id == target.key);
        (target.key != THIS_MAC, place)
    });
    out
}

/// The banner's words: "Settings for Fedora".
pub fn heading(s: &State) -> String {
    format!("Settings for {}", s.onboarding.computer.label())
}

/// The banner above a machine-scoped page; `None` on other pages.
pub fn banner(s: &State, k: &Kit, page: Page) -> Option<El> {
    if !machine_scoped(page) {
        return None;
    }
    let p = &s.palette;
    let all = targets(s);
    let mut line = row()
        .key("settings-target")
        .w_full()
        .gap(8.)
        .center_y()
        .child(label(heading(s), XS, 600., p.text).single_line());
    if let Some(os) = all.iter().find(|t| t.focused).and_then(|t| t.os) {
        line = line.child(tag(p, os, Tone::Secondary));
    }
    // Several computers: switch here, explicitly, rather than by opening a
    // thread on another one.
    if all.len() > 1 {
        let mut picker = row().gap(2.).center_y().key("settings-target-picker");
        for target in all {
            let key = target.key.clone();
            let text = match target.os {
                Some(os) => format!("{} · {os}", target.label),
                None => target.label.clone(),
            };
            let mut button = choice(&text, target.focused);
            if !target.focused && target.ready {
                button = button.on_press(move |s: &mut State| peers::focus_settings(s, &key));
            }
            picker = picker.child(pressable(button.build(k)).key(format!("target-{}", target.key)));
        }
        line = line.child(row().grow(1.)).child(picker);
    }
    Some(
        row().w_full().justify_center().px(40.).pt(12.).child(
            rune::col()
                .w_full()
                .max_w(super::common::PAGE_MAX_WIDTH)
                .child(line),
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pages_that_configure_a_computer_carry_the_banner() {
        for page in [
            Page::Extensions,
            Page::Providers,
            Page::Keys,
            Page::Automations,
        ] {
            assert!(machine_scoped(page), "{page:?}");
        }
        for page in [Page::Chat, Page::Appearance, Page::Voice, Page::Computers] {
            assert!(!machine_scoped(page), "{page:?}");
        }
    }

    #[test]
    fn the_badge_names_the_operating_system() {
        assert_eq!(os_name(ComputerUsePlatform::Linux), Some("Linux"));
        assert_eq!(os_name(ComputerUsePlatform::Macos), Some("macOS"));
        assert_eq!(os_name(ComputerUsePlatform::Unsupported), None);
    }
}
