//! The ACP agents ZLO knows how to start, as data: the program, its ACP
//! arguments, and how it is made to ask before it acts. Launch commands
//! follow the ACP registry and T3 Code's drivers.
//!
//! An agent belongs here only if it asks its client (ACP
//! `session/request_permission`) before it changes something: that request
//! is what becomes a ZLO approval. Pi, which never asks, does not.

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
}

const DEFAULT_MODE: Option<AskSetting> = Some(AskSetting {
    id: "mode",
    value: "default",
});

/// OpenCode runs tools without asking unless its config says otherwise; this
/// inline config wins over the person's files. Its own subagents are off.
const OPENCODE_ASKS: &str = r#"{"permission":{"*":"ask","read":"allow","glob":"allow","grep":"allow","list":"allow","todowrite":"allow","skill":"allow","task":"deny","subagent":"deny"}}"#;

pub const AGENTS: [AcpAgent; 8] = [
    AcpAgent {
        id: "opencode-cli",
        name: "OpenCode",
        binary: "opencode",
        args: &["acp"],
        env: &[("OPENCODE_CONFIG_CONTENT", OPENCODE_ASKS)],
        ask: None,
        login: "opencode auth login",
    },
    AcpAgent {
        id: "cursor-cli",
        name: "Cursor",
        binary: "cursor-agent",
        args: &["acp"],
        env: &[],
        ask: None,
        login: "cursor-agent login",
    },
    AcpAgent {
        id: "copilot-cli",
        name: "Copilot CLI",
        binary: "copilot",
        args: &["--acp"],
        env: &[],
        ask: None,
        login: "copilot login",
    },
    AcpAgent {
        id: "gemini-cli",
        name: "Gemini CLI",
        binary: "gemini",
        args: &["--acp"],
        env: &[("NO_BROWSER", "true")],
        ask: DEFAULT_MODE,
        login: "gemini",
    },
    AcpAgent {
        id: "grok-cli",
        name: "Grok Build",
        binary: "grok",
        args: &["agent", "stdio"],
        env: &[],
        ask: None,
        login: "grok login",
    },
    AcpAgent {
        id: "kimi-cli",
        name: "Kimi Code",
        binary: "kimi",
        args: &["acp"],
        env: &[],
        ask: None,
        login: "kimi login",
    },
    AcpAgent {
        id: "qwen-cli",
        name: "Qwen Code",
        binary: "qwen",
        args: &["--acp"],
        env: &[("NO_BROWSER", "true")],
        ask: DEFAULT_MODE,
        login: "qwen",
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
    },
];
