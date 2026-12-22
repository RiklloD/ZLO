//! The app's own settings, one topic per sidebar page (Zeron's layout):
//! General (startup, updates, SnapShots), Threads (how threads run),
//! Appearance, Permissions (what tools may do without asking, and folder
//! access) and Trace Commons. Models and provider logins live on the
//! Providers page; Voice is `voice::settings_view` (area F). Which page
//! holds what is `workspace::settings_nav`.

mod appearance;
mod compaction;
mod folders;
mod mission;
#[cfg(test)]
mod motion_tests;
#[cfg(test)]
mod select_tests;
pub mod session_import;
mod snapshots;
mod tool_words;
mod tools;
mod traces;
mod worktrees;

use std::collections::HashSet;

use rune::{Color, Cx, El, TextEdit, col};
use rune_kit::{Kit, RollingText};
use zlo_client::product_wire::SettingsToolPermissionState;
use zlo_client::wire::ToolPermission;

use super::common::{
    Btn, button_xs, error_line, font, group_header, header, notice_line, page_body, refresh_button,
    rows_card, segmented, setting_row, switch,
};
use crate::design::motion;
use crate::jobs;
use crate::state::{Page, State};

const AUTO_APPROVE_KEY: &str = "agent.auto_approve_tools";
const TOOL_KEY_PREFIX: &str = "tool.";

const STATES: [(SettingsToolPermissionState, &str); 4] = [
    (SettingsToolPermissionState::Default, "Default"),
    (SettingsToolPermissionState::AlwaysAllow, "Allow"),
    (SettingsToolPermissionState::AskEachTime, "Ask"),
    (SettingsToolPermissionState::Disabled, "Off"),
];

/// Which settings page is showing; follows `State::page`.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum Section {
    #[default]
    General,
    Threads,
    Appearance,
    Permissions,
    Traces,
}

impl Section {
    pub fn of(page: Page) -> Self {
        match page {
            Page::Threads => Self::Threads,
            Page::Appearance => Self::Appearance,
            Page::Permissions => Self::Permissions,
            Page::Traces => Self::Traces,
            _ => Self::General,
        }
    }
}

#[derive(Default)]
pub struct SettingsState {
    pub auto_approve: Option<bool>,
    pub tools: Vec<(String, ToolPermission)>,
    pub tool_search: TextEdit,
    /// Permissions shows only tools with their own setting.
    pub tools_changed_only: bool,
    /// Tool groups unfolded by hand.
    pub tool_groups_open: HashSet<String>,
    pub traces: traces::TraceState,
    pub compaction: compaction::CompactionState,
    pub session_import: session_import::SessionImportState,
    pub error: Option<String>,
    pub notice: Option<String>,
    /// Settings → Worktrees' clean-up is running.
    pub cleaning_worktrees: bool,
    /// General → Sign in automatically is writing GDM's config.
    pub auto_login_busy: bool,
    /// The Appearance select whose menu is open.
    pub appearance_menu: Option<&'static str>,
}

/// A count the person's own action changes ("3 changed"), rolling to its
/// new figure (`RollingText` on [`motion::roll`]; `value` sets the
/// direction). `key` must be unique on the page: the label remembers its
/// last text by it.
fn roll(k: &Kit, key: String, text: String, value: f64, size: f32, color: Color) -> El {
    RollingText::new(key, text)
        .font(font(size, 400.))
        .color(color)
        .value(value)
        .spring(motion::roll())
        .build(k)
}

/// The page became visible: load on first visit, refresh after.
pub fn opened(s: &mut State) {
    refresh(s);
}

pub fn refresh(s: &mut State) {
    traces::refresh(s);
    compaction::refresh(s);
    session_import::refresh(s);
    jobs::run(
        s,
        "settings",
        |c| async move { c.tool_settings().await },
        |s, result, _| {
            let this = &mut s.pages.settings;
            match result {
                Ok(list) => {
                    let mut tools = Vec::new();
                    for entry in list.entries {
                        if entry.key == AUTO_APPROVE_KEY {
                            this.auto_approve = entry.value.as_bool();
                        } else if let Some(id) = entry.key.strip_prefix(TOOL_KEY_PREFIX) {
                            // silent-ok: a row the gateway shapes differently is skipped, not fatal.
                            if let Ok(tool) = serde_json::from_value::<ToolPermission>(entry.value)
                            {
                                tools.push((id.to_string(), tool));
                            }
                        }
                    }
                    tools.sort_by(|a, b| a.0.cmp(&b.0));
                    this.tools = tools;
                }
                Err(e) => this.error = Some(e.to_string()),
            }
        },
    );
}

fn set_auto_approve(s: &mut State, enabled: bool) {
    jobs::run(
        s,
        "settings",
        move |c| async move { c.set_auto_approve(enabled).await },
        |s, result, tx| match result {
            // Show the stored value the gateway read back, not the click.
            Ok(resp) => {
                // The reply to the person's flip: the switch and its line move.
                tx.animated();
                s.pages.settings.auto_approve = resp.entry.value.as_bool();
                s.pages.settings.error = None;
                crate::chat::approval_mode_changed(s);
                // Tools without their own setting follow the switch.
                refresh(s);
            }
            Err(e) => {
                tx.animated();
                s.pages.settings.error = Some(e.to_string());
            }
        },
    );
}

fn set_tool(s: &mut State, id: String, state: SettingsToolPermissionState) {
    let job_id = id.clone();
    jobs::run(
        s,
        "settings",
        move |c| async move { c.set_tool_permission(&job_id, state).await },
        move |s, result, tx| {
            // The reply to the person's pick: the card's edge and the
            // changed counts move to the stored value.
            tx.animated();
            let this = &mut s.pages.settings;
            match result {
                Ok(resp) => {
                    if let Ok(tool) = serde_json::from_value::<ToolPermission>(resp.entry.value)
                        && let Some(row) = this.tools.iter_mut().find(|(k, _)| *k == id)
                    {
                        row.1 = tool;
                    }
                    this.error = None;
                }
                Err(e) => this.error = Some(e.to_string()),
            }
        },
    );
}

fn render_desktop(s: &State, k: &Kit) -> El {
    let p = &s.palette;
    let bundled = crate::login_item::bundle_path().is_some();
    let login = switch(
        k,
        crate::login_item::is_enabled(),
        !bundled,
        "Open at login",
        |s: &mut State| {
            let on = !crate::login_item::is_enabled();
            match crate::login_item::set_enabled(on) {
                Ok(()) => s.pages.settings.error = None,
                Err(e) => s.pages.settings.error = Some(e),
            }
        },
    );
    let mut rows = vec![setting_row(
        p,
        "Open at login",
        Some(if !bundled {
            if cfg!(target_os = "macos") {
                "Available when ZLO runs from ZLO.app (tools/ironclaw_rune/bundle.sh)."
            } else {
                "Available when ZLO runs from its install (install-linux.sh)."
            }
        } else if cfg!(target_os = "macos") {
            "Starts ZLO when you log in to your Mac."
        } else {
            "Starts ZLO when you log in to this computer."
        }),
        login,
    )];
    if cfg!(target_os = "linux") {
        rows.push(render_auto_login(s, k));
    }
    rows_card(p, rows)
}

/// Linux: GDM signs this user in by itself, so a computer left on as a
/// server brings ZLO back after a reboot or power cut (`auto_login`).
fn render_auto_login(s: &State, k: &Kit) -> El {
    let p = &s.palette;
    let gdm = crate::auto_login::config_path().is_some();
    let busy = s.pages.settings.auto_login_busy;
    let control = switch(
        k,
        crate::auto_login::is_enabled(),
        !gdm || busy,
        "Sign in automatically",
        |s: &mut State| {
            let on = !crate::auto_login::is_enabled();
            crate::auto_login::set_enabled(s, on);
        },
    );
    setting_row(
        p,
        "Sign in automatically",
        Some(if !gdm {
            "Needs GDM, GNOME's login screen."
        } else if busy {
            "Waiting for the admin password…"
        } else {
            "Signs you in whenever this computer turns on, so ZLO starts with no one at \
             the keyboard. Also turns on Open at login. Anyone at the computer gets your \
             desktop; asks for the admin password."
        }),
        control.key("auto-login"),
    )
}

/// The composer: what a message sent while the agent works does (t3code's
/// Settings → Follow-ups), and how the model picker looks.
fn render_composer(s: &State, k: &Kit) -> El {
    use crate::design::prefs::FollowUps;
    let p = &s.palette;
    let picked = match s.prefs.follow_ups {
        FollowUps::Steer => 0,
        FollowUps::Queue => 1,
    };
    let control = segmented(k, &["Steer", "Queue"], picked, false, |s, ix, _| {
        let pick = if ix == 1 {
            FollowUps::Queue
        } else {
            FollowUps::Steer
        };
        s.update_prefs(|p| p.follow_ups = pick);
    });
    let matrix = switch(
        k,
        s.prefs.signal_matrix_picker,
        false,
        "Signal Matrix model picker",
        |s: &mut State| s.update_prefs(|p| p.signal_matrix_picker = !p.signal_matrix_picker),
    );
    let spelling = switch(
        k,
        s.prefs.spellcheck,
        false,
        "Check spelling",
        |s: &mut State| s.update_prefs(|p| p.spellcheck = !p.spellcheck),
    );
    rows_card(
        p,
        [
            setting_row(
                p,
                "Follow-ups",
                Some(crate::chat::FOLLOW_UPS_HELP),
                control.key("follow-ups"),
            ),
            setting_row(
                p,
                "Signal Matrix model picker",
                Some(
                    "Pick models on a chart of Artificial Analysis intelligence against \
                     price, at the Thinking level you choose, instead of a list.",
                ),
                matrix.key("signal-matrix-picker"),
            ),
            setting_row(
                p,
                "Check spelling",
                Some(
                    "Underline misspelled words in the message field; right-click one \
                     for suggestions.",
                ),
                spelling.key("composer-spellcheck"),
            ),
        ],
    )
}

/// Thread details: what the titlebar's thread details card shows, the same
/// list as the card's right-click menu (t3code's Settings copy of it).
fn render_thread_details(s: &State, k: &Kit) -> El {
    use crate::chat::side::{DETAILS_ITEMS, details_visibility, set_details_item};
    let p = &s.palette;
    let v = details_visibility(&s.prefs.thread_details_items);
    let mut rows: Vec<El> = DETAILS_ITEMS
        .iter()
        .map(|d| {
            let item = d.item;
            let on = v.get(item);
            let control = switch(k, on, false, d.label, move |s: &mut State| {
                s.update_prefs(|p| set_details_item(&mut p.thread_details_items, item, !on))
            });
            setting_row(
                p,
                d.label,
                None,
                control.key(format!("thread-details-{}", d.id)),
            )
        })
        .collect();
    let reset = button_xs("Reset", Btn::Outline)
        .disabled(v.is_default())
        .on_press(|s: &mut State| s.update_prefs(|p| p.thread_details_items.clear()))
        .build(k)
        .key("thread-details-reset");
    rows.push(setting_row(p, "Back to what ZLO shows at first", None, reset));
    rows_card(p, rows)
}

pub fn view(s: &State, page: Page, _cx: &mut Cx<State>, k: &Kit, layer: &mut Vec<El>) -> El {
    let p = &s.palette;
    let this = &s.pages.settings;
    let section = Section::of(page);
    let title = match section {
        Section::General => "General",
        Section::Threads => "Threads",
        Section::Appearance => "Appearance",
        Section::Permissions => "Permissions",
        Section::Traces => "Trace Commons",
    };
    let mut body = col()
        .w_full()
        .child(header(p, title, refresh_button(k, refresh)));
    if let Some(e) = &this.error {
        body = body.child(error_line(p, e).key("settings-error"));
    }
    if let Some(n) = &this.notice {
        body = body.child(notice_line(n, p.success).key("settings-notice"));
    }
    let body = match section {
        Section::General => body
            .child(group_header(p, "Startup", None))
            .child(render_desktop(s, k))
            .child(group_header(
                p,
                "Updates",
                Some("Updates download in the background and install when you restart."),
            ))
            .child(crate::pages::computers::updates_card(s, k))
            .children(s.has_mac_parts().then(|| snapshots::view(s, k))),
        Section::Threads => body
            .child(group_header(
                p,
                "Composer",
                Some("What a message sent mid-run does, and how you pick a model."),
            ))
            .child(render_composer(s, k))
            .child(mission::view(s, k))
            .child(worktrees::view(s, k))
            .child(group_header(
                p,
                "Idle compaction",
                Some("Keeps long Claude threads cheap to pick up again."),
            ))
            .child(compaction::view(s, k))
            .child(group_header(
                p,
                "Import terminal sessions",
                Some("Claude Code and Codex sessions you ran in a terminal, as threads you can search and continue."),
            ))
            .child(session_import::view(s, k))
            .child(group_header(
                p,
                "Thread details card",
                Some("What the thread details card in the titlebar shows. Right-click the card for the same list."),
            ))
            .child(render_thread_details(s, k)),
        Section::Appearance => body.child(appearance::view(s, k, layer)),
        Section::Permissions => body
            .child(tools::approvals(s, k))
            .children(s.has_mac_parts().then(|| folders::view(s, k)))
            .child(tools::per_tool(s, k)),
        Section::Traces => body
            .child(group_header(
                p,
                "Contributions",
                Some("Traces you contributed and the credits they earned."),
            ))
            .child(rows_card(p, [col().w_full().padding(16.).child(traces::view(s, k))])),
    };
    page_body("settings-page", body)
}

/// Fixture state for the settings scenes.
pub fn fixture(s: &mut State) {
    tools::fixture(s);
    compaction::fixture(s);
    session_import::fixture(s);
    traces::fixture(s);
}
