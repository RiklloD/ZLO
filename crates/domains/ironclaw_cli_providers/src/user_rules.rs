//! Where the person's own rules for each coding-agent CLI live on this
//! computer: the files a CLI reads by itself, outside ZLO's stores.
//! Configuration sync carries exactly these between the person's
//! computers, so an agent started on another one follows the same rules.
//!
//! Only portable instructions are listed: rules files, custom commands,
//! subagent definitions, output styles and saved prompts. Skill folders are
//! not: a skill pack is installed per computer and is often tied to its
//! operating system (a desktop driver's skill, say), so each computer keeps
//! its own. A CLI's login, tokens, settings, MCP configuration, history and
//! transcripts are never named here, so they can never be carried.

use std::path::{Path, PathBuf};

/// One CLI's folder and the entries in it (files or folders) that are the
/// person's rules.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserRulesRoot {
    /// Stable name of the root, the same on every computer whatever the
    /// folder is called there.
    pub id: &'static str,
    pub dir: PathBuf,
    pub entries: &'static [UserRulesEntry],
}

/// One entry of a root: exactly one file, or a folder and what is in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UserRulesEntry {
    File(&'static str),
    Folder(&'static str),
}

impl UserRulesEntry {
    pub fn path(self) -> &'static str {
        match self {
            Self::File(path) | Self::Folder(path) => path,
        }
    }
}

use UserRulesEntry::{File, Folder};

/// The Claude CLI's default folder: global instructions, custom commands,
/// subagent definitions and output styles.
const CLAUDE_ENTRIES: [UserRulesEntry; 4] = [
    File("CLAUDE.md"),
    Folder("commands"),
    Folder("agents"),
    Folder("output-styles"),
];
/// The Codex CLI's folder: global instructions and saved prompts.
const CODEX_ENTRIES: [UserRulesEntry; 2] = [File("AGENTS.md"), Folder("prompts")];
/// The rules files the Antigravity agent reads from the person's own Gemini
/// folder (among the entries its private profile links to,
/// `antigravity::launch`).
const GEMINI_ENTRIES: [UserRulesEntry; 2] = [File("AGENTS.md"), File("GEMINI.md")];

/// Every root for the person whose home is `home`.
pub fn roots(home: &Path) -> Vec<UserRulesRoot> {
    vec![
        UserRulesRoot {
            id: "claude",
            dir: home.join(".claude"),
            entries: &CLAUDE_ENTRIES,
        },
        UserRulesRoot {
            id: "codex",
            dir: crate::codex::codex_home(home),
            entries: &CODEX_ENTRIES,
        },
        UserRulesRoot {
            id: "gemini",
            dir: home.join(".gemini"),
            entries: &GEMINI_ENTRIES,
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_root_names_a_login_settings_or_history_file() {
        let forbidden = [
            "settings",
            "auth",
            "token",
            "credential",
            "oauth",
            "config.toml",
            ".json",
            "history",
            "projects",
            "sessions",
            "mcp",
        ];
        for root in roots(Path::new("/home/a")) {
            for entry in root.entries.iter().map(|entry| entry.path()) {
                let lower = entry.to_ascii_lowercase();
                for word in forbidden {
                    assert!(!lower.contains(word), "{}: {entry}", root.id);
                }
            }
        }
    }

    #[test]
    fn the_gemini_entries_are_among_the_ones_the_agents_profile_links() {
        let linked = crate::antigravity::launch::USER_CONFIG_ENTRIES;
        for entry in GEMINI_ENTRIES {
            assert!(linked.contains(&entry.path()), "{}", entry.path());
        }
    }

    /// Skill packs are installed per computer (and often per operating
    /// system, like a desktop driver's skill), so none is carried.
    #[test]
    fn no_root_names_a_skill_folder() {
        for root in roots(Path::new("/home/a")) {
            for entry in root.entries {
                assert!(
                    !entry.path().to_ascii_lowercase().contains("skill"),
                    "{}: {}",
                    root.id,
                    entry.path()
                );
            }
        }
    }
}
