//! A thread whose agent has only ZLO's own tools
//! (`ThreadRecord::host_tools_only`): how each agent is started without any
//! of its own. An agent that has no switch for it that was seen to hold is
//! [`Closing::Never`] and is refused such a thread.

use std::path::{Path, PathBuf};

use ironclaw_orchestrator::runtime::RuntimeError;
use serde_json::{Value, json};

use super::AcpConfig;
use crate::antigravity::launch::at_least;

/// How an agent's own tools are switched off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Closing {
    /// Rules in its inline config deny all but ZLO's server.
    OpenCodeRules,
    /// An agent file whose `tools` list is all the session has.
    KimiAgentFile,
    /// A settings file of the highest rank without core tools, skills and
    /// hooks, and a launch without extensions and other servers.
    GeminiSettings,
    Never,
}

const KIMI_AGENT: &str = include_str!("../../prompts/kimi_closed_agent.md");
const GEMINI_SETTINGS: &str = "GEMINI_CLI_SYSTEM_SETTINGS_PATH";

impl Closing {
    /// The first release its switch was read in. Kimi's `acp` before 2.12
    /// starts with the agent file and says nothing of ignoring it.
    fn since(self) -> Option<(u64, u64, u64)> {
        match self {
            Self::KimiAgentFile => Some((2, 12, 0)),
            Self::GeminiSettings => Some((0, 74, 1)),
            Self::OpenCodeRules | Self::Never => None,
        }
    }

    /// Whether the agent that answered `init` is too old to be held.
    pub(super) fn too_old(self, init: &Value) -> bool {
        self.since().is_some_and(|first| !at_least(init, first))
    }

    /// The session keeps the tools it was opened with, under the name ZLO's
    /// server had then: a new name needs a new session.
    pub(super) fn binds_session(self) -> bool {
        self == Self::KimiAgentFile
    }

    /// The file it is started with, beside ZLO's other state of the agent.
    fn file(self, state_dir: &Path) -> Option<PathBuf> {
        match self {
            Self::KimiAgentFile => Some(state_dir.join("zlo-closed.md")),
            Self::GeminiSettings => Some(state_dir.join("zlo-closed.json")),
            Self::OpenCodeRules | Self::Never => None,
        }
    }

    fn body(self, server: &str) -> String {
        match self {
            Self::KimiAgentFile => KIMI_AGENT.replace("{server}", server),
            _ => json!({
                "tools": {"core": [], "discoveryCommand": ""},
                "skills": {"enabled": false},
                "hooksConfig": {"enabled": false},
            })
            .to_string(),
        }
    }

    /// Arguments ahead of the agent's own ones.
    pub(super) fn args(self, state_dir: &Path, server: &str) -> Vec<String> {
        match (self, self.file(state_dir)) {
            (Self::KimiAgentFile, Some(file)) => {
                vec!["--agent-file".into(), file.display().to_string()]
            }
            (Self::GeminiSettings, _) => {
                ["--extensions", "none", "--allowed-mcp-server-names", server]
                    .map(String::from)
                    .to_vec()
            }
            _ => Vec::new(),
        }
    }

    pub(super) fn env(self, state_dir: &Path) -> Vec<(&'static str, String)> {
        match (self, self.file(state_dir)) {
            (Self::GeminiSettings, Some(file)) => vec![
                (GEMINI_SETTINGS, file.display().to_string()),
                // It loads MCP servers only in a folder it trusts; this one
                // is ZLO's.
                ("GEMINI_CLI_TRUST_WORKSPACE", "true".into()),
            ],
            _ => Vec::new(),
        }
    }
}

/// Write what the agent is started with. Gemini CLI reads one settings file
/// of the highest rank: where an administrator has one, ZLO's would put
/// theirs aside, so Nova does not run on it there.
pub(super) async fn prepare(config: &AcpConfig, server: &str) -> Result<(), RuntimeError> {
    let closing = config.agent.closing;
    let Some(file) = closing.file(&config.state_dir) else {
        return Ok(());
    };
    let name = config.agent.name;
    if closing == Closing::GeminiSettings && managed(&config.system_settings).await {
        return Err(RuntimeError::Unavailable(format!(
            "{name} has settings of an administrator on this computer, which ZLO leaves alone: \
             choose another model"
        )));
    }
    let failed = |error: std::io::Error| {
        RuntimeError::Unavailable(format!("{name}: its closed setup was not written: {error}"))
    };
    let body = closing.body(server);
    let there = tokio::fs::read(&file).await;
    if there.is_ok_and(|text| text == body.as_bytes()) {
        return Ok(());
    }
    tokio::fs::create_dir_all(&config.state_dir)
        .await
        .map_err(failed)?;
    tokio::fs::write(&file, body).await.map_err(failed)
}

async fn managed(system_settings: &Path) -> bool {
    // A file that cannot be looked at counts as one.
    std::env::var_os(GEMINI_SETTINGS).is_some_and(|path| !path.is_empty())
        || tokio::fs::try_exists(system_settings).await.unwrap_or(true) // silent-ok: see above
}

/// Where Gemini CLI looks for an administrator's settings.
pub(super) fn gemini_system_settings() -> PathBuf {
    match std::env::consts::OS {
        "macos" => "/Library/Application Support/GeminiCli/settings.json",
        "windows" => r"C:\ProgramData\gemini-cli\settings.json",
        _ => "/etc/gemini-cli/settings.json",
    }
    .into()
}

/// A closed agent's permission request with its tool's name where
/// [`super::updates`] reads it. Kimi titles a request with that name and
/// nothing else, Gemini CLI names server and tool in `_meta`; in neither
/// does the model write it.
pub(super) fn name_call(closing: Closing, params: &mut Value) {
    let call = &params["toolCall"];
    let name = match closing {
        Closing::KimiAgentFile => call["title"].as_str().map(str::to_string),
        Closing::GeminiSettings => {
            let mcp = &call["_meta"]["gemini-cli"]["mcp"];
            let (server, tool) = (mcp["server_name"].as_str(), mcp["tool_name"].as_str());
            server
                .zip(tool)
                .map(|(server, tool)| format!("mcp__{server}__{tool}"))
        }
        Closing::OpenCodeRules | Closing::Never => None,
    };
    if let Some(name) = name.filter(|name| name.starts_with("mcp__")) {
        params["toolCall"]["name"] = json!(name);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_is_named_by_what_the_agent_set() {
        let named = |closing, call: Value| {
            let mut params = json!({"toolCall": call});
            name_call(closing, &mut params);
            params["toolCall"]["name"].clone()
        };
        let kimi = Closing::KimiAgentFile;
        let titled = json!({"title": "mcp__zlo_1__look"});
        assert_eq!(named(kimi, titled.clone()), "mcp__zlo_1__look");
        assert_eq!(named(kimi, json!({"title": "Shell"})), Value::Null);
        assert_eq!(named(Closing::OpenCodeRules, titled.clone()), Value::Null);
        assert_eq!(named(Closing::GeminiSettings, titled), Value::Null);
        let meta = json!({"gemini-cli": {"mcp": {"server_name": "zlo_1", "tool_name": "look"}}});
        assert_eq!(
            named(
                Closing::GeminiSettings,
                json!({"title": "x", "_meta": meta})
            ),
            "mcp__zlo_1__look"
        );
    }

    #[test]
    fn an_agent_from_before_its_switch_is_too_old() {
        let init = |version: &str| json!({"agentInfo": {"version": version}});
        for (closing, version, old) in [
            (Closing::KimiAgentFile, "2.11.9", true),
            (Closing::KimiAgentFile, "2.12.0", false),
            (Closing::GeminiSettings, "0.74.0", true),
            (Closing::GeminiSettings, "0.75.0", false),
            (Closing::OpenCodeRules, "0.0.1", false),
        ] {
            assert_eq!(closing.too_old(&init(version)), old, "{version}");
        }
        assert!(Closing::KimiAgentFile.too_old(&json!({})));
    }
}
