//! The ACP agents ZLO knows how to start, as data: the program, its ACP
//! arguments, and how it is made to ask before it acts. Launch commands
//! follow the ACP registry and T3 Code's drivers.
//!
//! An agent belongs here only if it asks its client (ACP
//! `session/request_permission`) before it changes something: that request
//! is what becomes a ZLO approval. Pi, which never asks, does not.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::closed::Closing;

/// A session setting that makes the agent ask first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AskSetting {
    /// The config option's id; `mode` also stands for ACP's session modes.
    pub(crate) id: &'static str,
    pub(crate) value: &'static str,
}

#[derive(Debug, Clone, Copy)]
pub struct AcpAgent {
    /// Runtime and provider id. All end in `-cli`: the plain names belong to
    /// model providers (`opencode_zen`, `gemini`).
    pub id: &'static str,
    pub name: &'static str,
    pub binary: &'static str,
    pub(crate) args: &'static [&'static str],
    pub(crate) env: &'static [(&'static str, &'static str)],
    /// Set on every session; an agent that offers settings but not this one
    /// is refused rather than run unasked.
    pub(crate) ask: Option<AskSetting>,
    /// What the person runs to sign in.
    pub(crate) login: &'static str,
    /// The ACP method that picks up a stored sign-in, for an agent that
    /// opens no session before it is called.
    pub(crate) stored_login: Option<&'static str>,
    /// The agent's own command that compacts a session, sent as a prompt;
    /// used only when the session lists it.
    pub(crate) compact: Option<&'static str>,
    /// How it is held to ZLO's own tools.
    pub(crate) closing: Closing,
}

impl AcpAgent {
    /// The variables it is started with, for what its session may reach.
    pub(crate) fn environment(&self, reach: &Reach) -> Vec<(&'static str, String)> {
        self.env
            .iter()
            .map(|(key, value)| match reach {
                Reach::Attached(dir) if *key == OPENCODE_CONFIG => {
                    (*key, with_attachments(value, dir))
                }
                Reach::Only(server) if *key == OPENCODE_CONFIG => (*key, only_server(server)),
                _ => (*key, value.to_string()),
            })
            .collect()
    }

    /// Whether it can be started with no tool but ZLO's.
    pub(crate) fn closes(&self) -> bool {
        self.closing != Closing::Never
    }
}

/// What a session may reach without asking.
#[derive(Debug, Clone, Default)]
pub(crate) enum Reach {
    #[default]
    Folder,
    /// Also this folder, the thread's own attachments: OpenCode asks before
    /// it reads anything else outside its folder, other threads' included.
    Attached(PathBuf),
    /// The tools of this MCP server (ZLO's) and nothing else at all: the
    /// agent's own are not even offered to the model.
    Only(String),
}

/// OpenCode names an MCP tool `<server>_<tool>`.
fn only_server(server: &str) -> String {
    json!({"permission": {"*": "deny", format!("{server}_*"): "allow"}}).to_string()
}

const OPENCODE_CONFIG: &str = "OPENCODE_CONFIG_CONTENT";

fn with_attachments(config: &str, dir: &Path) -> String {
    let Ok(mut config) = serde_json::from_str::<Value>(config) else {
        return config.to_string(); // silent-ok: the constant below parses (tested); as written it asks for more
    };
    // The last rule that fits wins, and `*` sorts first.
    config["permission"]["external_directory"] =
        json!({"*": "ask", format!("{}/**", dir.display()): "allow"});
    config.to_string()
}

const DEFAULT_MODE: Option<AskSetting> = Some(AskSetting {
    id: "mode",
    value: "default",
});

/// OpenCode runs tools without asking unless its config says otherwise; this
/// inline config wins over the person's files. Its own subagents are off, and
/// so is its scheduler, whose jobs would run outside the thread and end with
/// this process. A question asks the person anyway.
const OPENCODE_ASKS: &str = r#"{"permission":{"*":"ask","read":"allow","glob":"allow","grep":"allow","list":"allow","todowrite":"allow","skill":"allow","question":"allow","task":"deny","subagent":"deny","automation_create":"deny","automation_update":"deny","automation_pause":"deny","automation_resume":"deny","automation_delete":"deny"}}"#;

pub const AGENTS: [AcpAgent; 8] = [
    AcpAgent {
        id: "opencode-cli",
        name: "OpenCode",
        binary: "opencode",
        args: &["acp"],
        env: &[(OPENCODE_CONFIG, OPENCODE_ASKS)],
        ask: None,
        login: "opencode auth login",
        stored_login: None,
        compact: Some("/compact"),
        closing: Closing::OpenCodeRules,
    },
    AcpAgent {
        id: "cursor-cli",
        name: "Cursor",
        binary: "cursor-agent",
        args: &["acp"],
        // Its stored sign-in or none: never a browser of its own.
        env: &[("NO_OPEN_BROWSER", "1")],
        ask: None,
        login: "cursor-agent login",
        stored_login: Some("cursor_login"),
        compact: None,
        // Only permission rules, and some of its tools have none.
        closing: Closing::Never,
    },
    AcpAgent {
        id: "copilot-cli",
        name: "Copilot CLI",
        binary: "copilot",
        args: &["--acp"],
        env: &[],
        ask: None,
        login: "copilot login",
        stored_login: None,
        compact: Some("/compact"),
        // `--available-tools` is an allowlist, but nothing says how it names an
        // MCP server's tools.
        closing: Closing::Never,
    },
    AcpAgent {
        id: "gemini-cli",
        name: "Gemini CLI",
        binary: "gemini",
        args: &["--acp"],
        env: &[("NO_BROWSER", "true")],
        ask: DEFAULT_MODE,
        login: "gemini",
        stored_login: None,
        compact: None,
        closing: Closing::GeminiSettings,
    },
    AcpAgent {
        id: "grok-cli",
        name: "Grok Build",
        binary: "grok",
        args: &["agent", "stdio"],
        env: &[],
        ask: None,
        login: "grok login",
        stored_login: None,
        compact: None,
        // A profile's tool list is dropped when a model brings its own harness.
        closing: Closing::Never,
    },
    AcpAgent {
        id: "kimi-cli",
        name: "Kimi Code",
        binary: "kimi",
        args: &["acp"],
        env: &[],
        ask: None,
        login: "kimi login",
        stored_login: None,
        compact: Some("/compact"),
        closing: Closing::KimiAgentFile,
    },
    AcpAgent {
        id: "qwen-cli",
        name: "Qwen Code",
        binary: "qwen",
        args: &["--acp"],
        env: &[("NO_BROWSER", "true")],
        ask: DEFAULT_MODE,
        login: "qwen",
        stored_login: None,
        compact: None,
        // An empty core list is ignored, and its agent, skill and workflow tools
        // pass a full one.
        closing: Closing::Never,
    },
    AcpAgent {
        id: "kiro-cli",
        name: "Kiro",
        binary: "kiro-cli",
        // V2, the default engine, speaks no standard ACP settings.
        args: &["acp", "--agent-engine=v3", "--auth-method=cli"],
        env: &[],
        // Sessions start on autopilot.
        ask: Some(AskSetting {
            id: "autopilot",
            value: "off",
        }),
        login: "kiro-cli login",
        stored_login: None,
        compact: None,
        // An agent's tool list cannot be given to V3's `acp` at launch, and what
        // one with only an MCP server leaves is not written down.
        closing: Closing::Never,
    },
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opencode_reads_the_threads_attachments_and_asks_for_the_rest() {
        let env = AGENTS[0].environment(&Reach::Attached("/a/t1".into()));
        let config: Value = serde_json::from_str(&env[0].1).unwrap();
        let rules = &config["permission"];
        assert_eq!(
            rules["external_directory"].to_string(),
            r#"{"*":"ask","/a/t1/**":"allow"}"#
        );
        assert_eq!(
            (&rules["*"], &rules["task"]),
            (&json!("ask"), &json!("deny"))
        );
        assert_eq!(AGENTS[0].environment(&Reach::Folder)[0].1, OPENCODE_ASKS);
    }

    #[test]
    fn a_closed_opencode_has_zlos_server_and_nothing_of_its_own() {
        let env = AGENTS[0].environment(&Reach::Only("ironclaw_ab12".into()));
        assert_eq!(
            env[0].1,
            r#"{"permission":{"*":"deny","ironclaw_ab12_*":"allow"}}"#
        );
        let closing: Vec<&str> = AGENTS.iter().filter(|a| a.closes()).map(|a| a.id).collect();
        assert_eq!(closing, ["opencode-cli", "gemini-cli", "kimi-cli"]);
        // What Nova's model picker says of the rest, Muse Code among them.
        let mut out: Vec<&str> = AGENTS
            .iter()
            .filter(|a| !a.closes())
            .map(|a| a.name)
            .collect();
        out.push("Muse Code");
        out.sort_unstable();
        assert_eq!(out, ironclaw_orchestrator::nova_model::CANNOT_HOLD_HER);
    }
}
