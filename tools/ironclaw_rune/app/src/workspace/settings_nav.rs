//! Where every setting lives: the settings pages in sidebar order under
//! their groups, each page's one-line summary (shown under its title) and
//! the settings on it, so the sidebar's search and the command menu can
//! find a page by what it holds ("worktree" → Threads, "wallpaper" →
//! Appearance).
//!
//! The groups answer one question each:
//!
//! - **App**: this window on this Mac (startup, look, voice, alerts).
//! - **Agent**: who answers, on which model, how threads run, what it
//!   remembers.
//! - **Capabilities**: what the agent can use (skills, plugins, hooks).
//! - **Security**: what it may do without asking, and the keys it holds.
//! - **Work**: what it works on (automations, projects, files).
//! - **System**: where IronClaw runs and how it is doing (computers,
//!   usage, Trace Commons, the operator console).
//!
//! When a setting moves or a page gains one, update its `finds` here.

use rune::{Icon, Tx};

use crate::icons as i;
use crate::state::{Page, State};

/// A settings sidebar row: page, icon, label.
pub type NavItem = (Page, &'static Icon, &'static str);

/// One settings page.
pub struct NavPage {
    pub page: Page,
    pub icon: &'static Icon,
    pub label: &'static str,
    /// One line under the page's title: what lives here.
    pub blurb: &'static str,
    /// The settings and sections on the page, as people name them.
    pub finds: &'static [&'static str],
}

impl NavPage {
    pub fn item(&self) -> NavItem {
        (self.page, self.icon, self.label)
    }
}

/// The groups in sidebar order. Projects is behind its feature flag
/// (`settings_groups` drops it while that is off).
pub const GROUPS: &[(&str, &[NavPage])] = &[
    (
        "App",
        &[
            NavPage {
                page: Page::Settings,
                icon: &i::SETTINGS,
                label: "General",
                blurb: zlo_client::mac_or!(
                    "Startup, updates and SnapShots for ZLO on this Mac.",
                    "Startup and updates for ZLO on this computer."
                ),
                finds: &[
                    "Open at login",
                    "Sign in automatically",
                    "Check for updates",
                    "Update all machines",
                    "SnapShots",
                    "Include app text",
                    "SnapShot shortcut",
                    "Screen Recording",
                ],
            },
            NavPage {
                page: Page::Appearance,
                icon: &i::PALETTE,
                label: "Appearance",
                blurb: "Theme, wallpaper, motion, text size and the window's layout.",
                finds: &[
                    "Color scheme",
                    "Dark mode",
                    "Light theme",
                    "Dark theme",
                    "Accent color",
                    "Wallpaper",
                    "Wallpaper effect",
                    "Show wallpaper on",
                    "Wallpaper opacity",
                    "Wallpaper size",
                    "Next picture",
                    "Paper texture",
                    "Translucent window",
                    "Frosted menus",
                    "Reduce motion",
                    "Interface size",
                    "Font size",
                    "Conversation width",
                    "Status bar",
                ],
            },
            NavPage {
                page: Page::Voice,
                icon: &i::MIC,
                label: "Voice",
                blurb: "Dictation, spoken replies, talk mode and the wake word.",
                finds: &[
                    "Dictation",
                    "Microphone",
                    "Speech recognition",
                    "Dictation key",
                    "Send on release",
                    zlo_client::mac_or!("On this Mac only", "On this computer only"),
                    "Read replies aloud",
                    "Spoken replies",
                    "Reading pace",
                    "Talk mode",
                    "Pause before sending",
                    "Wake word",
                    "Hey ZLO",
                    "Wake phrase",
                ],
            },
            NavPage {
                page: Page::Notifications,
                icon: &i::BELL,
                label: "Notifications",
                blurb: "Approvals, failed and finished runs, and where they are delivered.",
                finds: &[
                    "Notification inbox",
                    "Approvals waiting",
                    "Failed runs",
                    "Delivery channels",
                ],
            },
        ],
    ),
    (
        "Agent",
        &[
            NavPage {
                page: Page::Providers,
                icon: &i::BOT,
                label: "Providers",
                blurb: "The accounts, API keys and CLI agents that run your threads, and the models the picker shows.",
                finds: &[
                    "Add a provider",
                    "Models in the picker",
                    "Hide a model",
                    "API key",
                    "ChatGPT sign-in",
                    "Local models",
                    "CLI agents",
                    "Claude Code",
                    "Codex",
                    "Antigravity",
                    "Background tasks",
                    "Thread title model",
                ],
            },
            NavPage {
                page: Page::Profiles,
                icon: &i::USER,
                label: "Profiles",
                blurb: "Who the agent is: each profile's soul, default model, folder and tools.",
                finds: &[
                    "New profile",
                    "SOUL.md",
                    "Copy SOUL.md from another profile",
                    "Display name",
                    "Profile section",
                    "Default model",
                    "Working folder",
                    "Profile approvals",
                    "Supermemory container",
                    "Profile tools",
                    "Profile skills",
                    "Profile MCP servers",
                    "Import from Hermes",
                ],
            },
            NavPage {
                page: Page::Threads,
                icon: &i::MESSAGES_SQUARE,
                label: "Threads",
                blurb: "How threads run: follow-ups, the model picker, Mission Control, worktrees, compaction, imports and the details card.",
                finds: &[
                    "Follow-ups",
                    "Steer or queue",
                    "Signal Matrix model picker",
                    "Model picker",
                    "Thread details card",
                    "Titlebar details",
                    "Check spelling",
                    "Mission Control",
                    "Mission Control as home screen",
                    "Settle read work after",
                    "Park idle work after",
                    "Worktrees",
                    "New threads in their own worktree",
                    "Clean up worktrees",
                    "Compact idle Claude threads",
                    "Import terminal sessions",
                    "Keep imports up to date",
                    "Import now",
                    "Rescan for new terminal sessions",
                    "Claude Code sessions",
                    "Codex sessions",
                ],
            },
            NavPage {
                page: Page::Memory,
                icon: &i::FILE_TEXT,
                label: "Memory",
                blurb: zlo_client::mac_or!(
                    "What ZLO remembers, on this Mac and in Supermemory.",
                    "What ZLO remembers, on this computer and in Supermemory."
                ),
                finds: &[
                    "Local memory",
                    "MEMORY.md",
                    "USER.md",
                    "Daily log",
                    "Knowledge wiki",
                    "Supermemory",
                    "Search memory",
                    "Forget a memory",
                ],
            },
        ],
    ),
    (
        "Capabilities",
        &[
            NavPage {
                page: Page::Skills,
                icon: &i::BOOK_OPEN,
                label: "Skills",
                blurb: "Instructions the agent loads when they fit, and a catalog to install more.",
                finds: &[
                    "Install a skill",
                    "Skill catalog",
                    "Auto-activation",
                    "Edit a skill",
                ],
            },
            NavPage {
                page: Page::Extensions,
                icon: &i::PUZZLE,
                label: "Plugins",
                blurb: "Installed plugins, MCP servers and channels, and the catalog.",
                finds: &[
                    "Install a plugin",
                    "Plugin catalog",
                    "MCP servers",
                    "Custom MCP server",
                    "Channels",
                    "Slack",
                    "Telegram",
                    "Computer Use",
                ],
            },
            NavPage {
                page: Page::Hooks,
                icon: &i::REPLACE,
                label: "Hooks",
                blurb: "Hooks a run installs, where each comes from and whether it is live.",
                finds: &["Memory curation", "PR guard", "Audit log"],
            },
        ],
    ),
    (
        "Security",
        &[
            NavPage {
                page: Page::Permissions,
                icon: &i::CIRCLE_CHECK,
                label: "Permissions",
                blurb: zlo_client::mac_or!(
                    "What tools may do without asking, and which folders ZLO may use.",
                    "What tools may do without asking."
                ),
                finds: &[
                    "Approve tools automatically",
                    "Auto-approve",
                    "Tool permissions",
                    "Per tool",
                    zlo_client::mac_or!("Folders on this Mac", "Folders on this computer"),
                    "Folder access",
                    "Add a folder",
                    "Allow all my files",
                    "Full Disk Access",
                ],
            },
            NavPage {
                page: Page::Keys,
                icon: &i::KEY_ROUND,
                label: "Keys",
                blurb: "Every key ZLO holds, in one place.",
                finds: &[
                    "Supermemory key",
                    "Plugin tokens",
                    "Provider keys",
                    "Secrets",
                ],
            },
        ],
    ),
    (
        "Work",
        &[
            NavPage {
                page: Page::Automations,
                icon: &i::CALENDAR,
                label: "Automations",
                blurb: "Schedules and routines that start threads on their own.",
                finds: &["New schedule", "Routines", "Webhook", "Cron", "Run now"],
            },
            NavPage {
                page: Page::Projects,
                icon: &i::LAYOUT_DASHBOARD,
                label: "Projects",
                blurb: "The projects the agent works on.",
                finds: &[],
            },
            NavPage {
                page: Page::Files,
                icon: &i::FOLDER,
                label: "Files",
                blurb: "The memory, workspace and skill files the agent sees.",
                finds: &["Workspace files", "Memory files", "Skill files"],
            },
        ],
    ),
    (
        "System",
        &[
            NavPage {
                page: Page::Computers,
                icon: &i::MONITOR,
                label: "Computers",
                blurb: zlo_client::mac_or!(
                    "This Mac and the other computers ZLO runs threads on, and the devices paired with them.",
                    "This computer and the other computers ZLO runs threads on, and the devices paired with them."
                ),
                finds: &[
                    zlo_client::mac_or!("This Mac", "This computer"),
                    zlo_client::mac_or!("Run ZLO on this Mac", "Run ZLO on this computer"),
                    zlo_client::mac_or!(
                        "Let my other devices use this Mac",
                        "Let my other devices use this computer"
                    ),
                    "Add a computer",
                    "Tailscale",
                    "Default computer",
                    "Pair a device",
                    "Linked environments",
                    "Paired devices",
                ],
            },
            NavPage {
                page: Page::Usage,
                icon: &i::CHART_PIE,
                label: "Usage",
                blurb: "Subscription limits, cost and tokens of the coding CLIs.",
                finds: &["Limits", "Cost", "Tokens", "Compactions", "Rate limits"],
            },
            NavPage {
                page: Page::Traces,
                icon: &i::NETWORK,
                label: "Trace Commons",
                blurb: "Traces you contributed and the credits they earned.",
                finds: &["Contributions", "Credits", "Traces"],
            },
            NavPage {
                page: Page::Operator,
                icon: &i::SQUARE_TERMINAL,
                label: "Operator",
                blurb: "ZLO's backend: status, setup, config, logs and the run inspector.",
                finds: &[
                    "Backend status",
                    "Diagnostics",
                    "Setup",
                    "Config",
                    "Logs",
                    "Run inspector",
                    "Extension credentials",
                ],
            },
        ],
    ),
];

fn projects_enabled(s: &State) -> bool {
    s.session
        .as_ref()
        .and_then(|s| s.features.get("reborn_projects"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
}

/// The pages this session shows, under their groups.
fn shown(s: &State) -> impl Iterator<Item = (&'static str, Vec<&'static NavPage>)> + '_ {
    let projects = projects_enabled(s);
    let mac = s.has_mac_parts();
    GROUPS.iter().map(move |(heading, pages)| {
        let pages = pages
            .iter()
            .filter(|n| projects || n.page != Page::Projects)
            .filter(|n| mac || n.page != Page::Voice)
            .collect();
        (*heading, pages)
    })
}

/// Settings on pages every computer has, that only macOS has a row for.
const MAC_SETTINGS: &[&str] = &[
    "SnapShots",
    "Include app text",
    "SnapShot shortcut",
    "Screen Recording",
    "Translucent window",
    zlo_client::mac_or!("Folders on this Mac", "Folders on this computer"),
    "Add a folder",
    "Allow all my files",
    "Full Disk Access",
];

/// The settings on a page this computer has.
fn finds(s: &State, page: &'static NavPage) -> impl Iterator<Item = &'static str> + use<> {
    let mac = s.has_mac_parts();
    page.finds
        .iter()
        .copied()
        .filter(move |f| mac || !MAC_SETTINGS.contains(f))
}

/// Settings pages in sidebar order, under their groups.
pub fn settings_groups(s: &State) -> Vec<(&'static str, Vec<NavItem>)> {
    shown(s)
        .map(|(heading, pages)| (heading, pages.into_iter().map(NavPage::item).collect()))
        .collect()
}

pub fn settings_pages(s: &State) -> Vec<NavItem> {
    settings_groups(s)
        .into_iter()
        .flat_map(|(_, pages)| pages)
        .collect()
}

/// A page's entry, also for one the sidebar hides (Projects behind its flag).
pub fn page_info(page: Page) -> Option<&'static NavPage> {
    GROUPS
        .iter()
        .flat_map(|(_, pages)| pages.iter())
        .find(|n| n.page == page)
}

/// A page's name for the breadcrumb.
pub fn page_label(page: Page) -> &'static str {
    page_info(page).map_or("Settings", |n| n.label)
}

/// The summary under a page's title, by the title the page draws.
pub fn blurb_for_title(title: &str) -> Option<&'static str> {
    GROUPS
        .iter()
        .flat_map(|(_, pages)| pages.iter())
        .find(|n| n.label == title)
        .map(|n| n.blurb)
}

/// A page the search found: the page, and the setting on it that matched
/// when the page's own name did not.
pub struct Hit {
    pub item: NavItem,
    pub setting: Option<&'static str>,
}

/// The pages matching `query` under their groups (groups without a match
/// left out). Every word must appear in the page's name, its summary or
/// one of its settings; a match on the name ranks first in its group.
pub fn search(s: &State, query: &str) -> Vec<(&'static str, Vec<Hit>)> {
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    if words.is_empty() {
        return shown(s)
            .map(|(heading, pages)| {
                let hits = pages
                    .into_iter()
                    .map(|n| Hit {
                        item: n.item(),
                        setting: None,
                    })
                    .collect();
                (heading, hits)
            })
            .collect();
    }
    let all = |hay: &str| {
        let hay = hay.to_lowercase();
        words.iter().all(|w| hay.contains(w.as_str()))
    };
    shown(s)
        .filter_map(|(heading, pages)| {
            let mut by_name = Vec::new();
            let mut by_setting = Vec::new();
            for n in pages {
                if all(n.label) {
                    by_name.push(Hit {
                        item: n.item(),
                        setting: None,
                    });
                } else if let Some(f) = finds(s, n).find(|f| all(f)) {
                    by_setting.push(Hit {
                        item: n.item(),
                        setting: Some(f),
                    });
                } else if all(n.blurb) {
                    by_setting.push(Hit {
                        item: n.item(),
                        setting: None,
                    });
                }
            }
            by_name.extend(by_setting);
            (!by_name.is_empty()).then_some((heading, by_name))
        })
        .collect()
}

/// The keys `setting` goes by on its page (`pages::common`'s setting rows and
/// group heads), under the words the page itself uses.
fn anchors(setting: &str) -> [String; 2] {
    let here = match setting {
        "Check for updates" | "Update all machines" => "Updates",
        "SnapShot shortcut" => "Shortcut",
        "Screen Recording" => "SnapShots",
        "Dark mode" => "Color scheme",
        "Wallpaper effect" => "Effect",
        "Show wallpaper on" => "Show on",
        "Wallpaper opacity" => "Opacity",
        "Wallpaper size" => "Size",
        "Font size" => "Interface size",
        "Steer or queue" => "Follow-ups",
        "Model picker" => "Signal Matrix model picker",
        "Titlebar details" => "Thread details card",
        "Clean up worktrees" => "Clean up",
        "Keep imports up to date"
        | "Import now"
        | "Rescan for new terminal sessions"
        | "Claude Code sessions"
        | "Codex sessions" => "Import terminal sessions",
        "Auto-approve" => "Approve tools automatically",
        "Tool permissions" => "Per tool",
        "Folder access" | "Allow all my files" | "Full Disk Access" => {
            zlo_client::mac_or!("Folders on this Mac", "Folders on this computer")
        }
        own => own,
    };
    [format!("setting-{here}"), format!("group-{here}")]
}

/// Open a page the search found, at the setting it was found by.
pub fn open(s: &mut State, page: Page, setting: Option<&str>, tx: &mut Tx) {
    super::show(s, page);
    for way in setting.into_iter().flat_map(anchors) {
        tx.scroll_into_view(way);
    }
}

/// Every setting with its page, for the command menu.
pub fn all_settings(s: &State) -> Vec<(&'static str, &'static NavPage)> {
    shown(s)
        .flat_map(|(_, pages)| pages)
        .flat_map(|n| finds(s, n).map(move |f| (f, n)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_settings_page_is_listed_once() {
        let mut seen = Vec::new();
        for (_, pages) in GROUPS {
            for n in *pages {
                assert!(!seen.contains(&n.page), "{:?} twice", n.page);
                seen.push(n.page);
                assert!(!n.blurb.is_empty(), "{} has no summary", n.label);
            }
        }
        // Every page but the two chat screens.
        assert_eq!(seen.len(), 20, "a settings page is missing from the nav");
    }

    /// Every setting the search names on a page made of rows leads to one of
    /// them, or to the head over them.
    #[test]
    fn a_found_setting_opens_at_its_row() {
        use rune::{Env, Runtime};
        let runtime = |page: Page, height: f32| {
            let mut s = crate::chat::fixtures::test_state();
            crate::workspace::fixtures::fixture_shell(&mut s);
            s.page = page;
            let mut rt = Runtime::new(s, crate::view, (1280., height), Env::new(true, 1.));
            rt.frame(0.);
            rt.frame(1.);
            rt
        };
        // Shown only with a wallpaper folder.
        let hidden = ["Next picture"];
        for page in [Page::Settings, Page::Appearance, Page::Threads] {
            let rt = runtime(page, 6000.);
            let info = page_info(page).expect("listed");
            for name in finds(&rt.state, info).filter(|f| !hidden.contains(f)) {
                let ways = anchors(name);
                assert!(
                    ways.iter().any(|way| rt.find(way).is_some()),
                    "{name} is on {page:?} as none of {ways:?}"
                );
            }
        }

        let mut rt = runtime(Page::Settings, 820.);
        rt.update(|s, tx| open(s, Page::Appearance, Some("Reduce motion"), tx));
        rt.frame(0.);
        rt.frame(1.);
        let (_, y) = rt.find("setting-Reduce motion").expect("its row");
        assert!((60. ..800.).contains(&y), "in view, not below: {y}");
    }

    #[test]
    fn search_finds_a_page_by_a_setting_on_it() {
        let s = crate::chat::fixtures::test_state();
        let hits = search(&s, "worktree");
        let (heading, pages) = &hits[0];
        assert_eq!(*heading, "Agent");
        assert_eq!(pages[0].item.0, Page::Threads);
        assert_eq!(pages[0].setting, Some("Worktrees"));

        let hits = search(&s, "open login");
        assert_eq!(hits[0].1[0].item.0, Page::Settings);

        // The page's own name ranks first and carries no setting line.
        let hits = search(&s, "voice");
        assert_eq!(hits[0].1[0].item.0, Page::Voice);
        assert_eq!(hits[0].1[0].setting, None);

        assert!(search(&s, "no such setting zz").is_empty());
    }

    /// On Linux the page offered Apple Speech and macOS's privacy lists,
    /// and none of it could work there.
    #[test]
    fn what_only_a_mac_can_do_is_not_offered_elsewhere() {
        let mut s = crate::chat::fixtures::test_state();
        (s.fixture, s.mac_parts) = (false, false);
        assert!(settings_pages(&s).iter().all(|(p, ..)| *p != Page::Voice));
        for name in ["wake word", "snapshot", "translucent", "full disk"] {
            assert!(search(&s, name).is_empty(), "{name} is offered");
        }
        assert!(!search(&s, "open at login").is_empty());
        let known: Vec<_> = GROUPS
            .iter()
            .flat_map(|(_, p)| *p)
            .flat_map(|n| n.finds)
            .collect();
        for name in MAC_SETTINGS {
            assert!(known.contains(&name), "{name} is no setting");
        }
    }

    /// GPT review: settings always open on the whole list, also when they
    /// were left another way than Back (a thread opened from ⌘K).
    #[test]
    fn settings_open_without_an_old_search() {
        let mut s = crate::chat::fixtures::test_state();
        s.fixture = true;
        s.page = Page::Chat;
        s.workspace.settings_search = rune::TextEdit::new("worktree");
        crate::workspace::show(&mut s, Page::Settings);
        assert!(s.workspace.settings_search.text.is_empty());

        // Moving between settings pages keeps the search.
        s.workspace.settings_search = rune::TextEdit::new("worktree");
        crate::workspace::show(&mut s, Page::Threads);
        assert_eq!(s.workspace.settings_search.text, "worktree");
    }

    /// Every row Appearance draws can be found by name.
    #[test]
    fn appearance_rows_are_searchable() {
        let s = crate::chat::fixtures::test_state();
        for name in ["opacity", "effect", "next picture", "status bar", "accent"] {
            let hits = search(&s, name);
            assert!(
                hits.iter()
                    .flat_map(|(_, h)| h)
                    .any(|h| h.item.0 == Page::Appearance),
                "{name} does not find Appearance"
            );
        }
    }
}
