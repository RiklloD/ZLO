//! The ACP agents ZLO knows how to start, as data: the program, its ACP
//! arguments, and how it is made to ask before it acts. Launch commands
//! follow the ACP registry and T3 Code's drivers.
//!
//! An agent belongs here only if it asks its client (ACP
//! `session/request_permission`) before it changes something: that request
//! is what becomes a ZLO approval. Pi, which never asks, does not.

use std::path::Path;

use serde_json::{Value, json};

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
}

impl AcpAgent {
    /// The variables it is started with. OpenCode asks before it reads
    /// anything outside its folder: a thread's own attachments are let
    /// through (`attached`), other threads' are not.
    pub(crate) fn environment(&self, attached: Option<&Path>) -> Vec<(&'static str, String)> {
        self.env
            .iter()
            .map(|(key, value)| match attached {
                Some(dir) if *key == OPENCODE_CONFIG => (*key, with_attachments(value, dir)),
                _ => (*key, value.to_string()),
            })
            .collect()
    }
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
    },
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opencode_reads_the_threads_attachments_and_asks_for_the_rest() {
        let env = AGENTS[0].environment(Some(Path::new("/a/t1")));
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
        assert_eq!(AGENTS[0].environment(None)[0].1, OPENCODE_ASKS);
    }
}
