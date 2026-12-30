//! Why an ACP turn failed, in words for the person. Pure.
//!
//! An agent's own text can carry paths, ids and provider bodies, so it is
//! only read for what kind of failure it is, never shown.

use ironclaw_orchestrator::model::now_ms;
use ironclaw_orchestrator::runtime::{TurnEndStatus, TurnOutcome};

use super::agents::AcpAgent;
use crate::antigravity::fold;
use crate::journal;
use crate::rpc::RpcError;

/// ACP's "authentication required" and "quota exceeded".
const AUTH_REQUIRED: i64 = -32000;
const QUOTA_EXCEEDED: i64 = -32003;

/// A failure the person can do something about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    SignIn,
    Limit,
    Funds,
    Overloaded,
    Network,
    TooLong,
    McpServer,
    /// The installed program does not know the arguments ZLO starts it with.
    Outdated,
    Denied,
}

const FUNDS: [&str; 7] = [
    "insufficient balance",
    "insufficient credit",
    "insufficient fund",
    "insufficient_quota",
    "out of credits",
    "payment required",
    "credit balance is too low",
];
const OVERLOADED: [&str; 4] = [
    "overloaded",
    "service unavailable",
    "temporarily unavailable",
    "at capacity",
];
const NETWORK: [&str; 14] = [
    "enotfound",
    "econnrefused",
    "econnreset",
    "etimedout",
    "eai_again",
    "enetunreach",
    "fetch failed",
    "getaddrinfo",
    "socket hang up",
    "network error",
    "connection refused",
    "connection error",
    "dns error",
    "error sending request",
];
const TOO_LONG: [&str; 5] = [
    "context length",
    "context_length",
    "context window",
    "prompt is too long",
    "maximum context",
];
const SIGN_IN: [&str; 7] = [
    "authentication required",
    "not logged in",
    "not signed in",
    "not authenticated",
    "please log in",
    "please login",
    "please sign in",
];
const OUTDATED: [&str; 8] = [
    "unknown option",
    "unknown argument",
    "unknown arguments",
    "unknown command",
    "unexpected argument",
    "unrecognized option",
    "unrecognized subcommand",
    "invalid subcommand",
];
const DENIED: [&str; 2] = ["eperm", "operation not permitted"];

fn any(text: &str, words: &[&str]) -> bool {
    words.iter().any(|word| text.contains(word))
}

fn from_words(lower: &str) -> Option<Kind> {
    Some(match lower {
        // Before the limit: "insufficient_quota" never resets by itself.
        t if any(t, &FUNDS) => Kind::Funds,
        t if journal::mentions_usage_limit(t) => Kind::Limit,
        t if any(t, &SIGN_IN) => Kind::SignIn,
        t if any(t, &OVERLOADED) => Kind::Overloaded,
        t if any(t, &TOO_LONG) => Kind::TooLong,
        t if any(t, &NETWORK) => Kind::Network,
        t if t.contains("mcp ") && t.contains("initialize failed") => Kind::McpServer,
        _ => return None,
    })
}

/// What kind of failure an agent's error answer is.
pub(super) fn kind(error: &RpcError) -> Option<Kind> {
    match error {
        RpcError::Remote { code, .. } if *code == QUOTA_EXCEEDED => Some(Kind::Limit),
        RpcError::Remote { code, message } => from_words(&message.to_ascii_lowercase())
            .or((*code == AUTH_REQUIRED).then_some(Kind::SignIn)),
        RpcError::Timeout | RpcError::Closed => None,
    }
}

/// ACP has no code for an agent that takes no MCP servers from its client,
/// only its wording ("does not support per-session MCP servers").
pub(super) fn refuses_mcp(error: &RpcError) -> bool {
    let RpcError::Remote { message, .. } = error else {
        return false;
    };
    let lower = message.to_ascii_lowercase();
    lower.contains("mcp") && any(&lower, &["not support", "unsupported", "initialize failed"])
}

/// What the agent's process left behind when it went away.
#[derive(Debug, Clone, Default)]
pub(super) struct Exit {
    /// Its exit code; `None` when it still ran or a signal ended it.
    pub(super) code: Option<i32>,
    /// The end of what it wrote to stderr.
    pub(super) said: String,
}

impl Exit {
    /// Stderr is mostly noise, so only its clearest words count.
    fn kind(&self) -> Option<Kind> {
        let lower = self.said.to_ascii_lowercase();
        Some(match lower.as_str() {
            t if any(t, &OUTDATED) => Kind::Outdated,
            t if any(t, &DENIED) => Kind::Denied,
            t if any(t, &SIGN_IN) => Kind::SignIn,
            t if any(t, &NETWORK) => Kind::Network,
            _ => return None,
        })
    }
}

/// Where in the turn it failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Stage {
    /// The agent had not taken the prompt yet.
    Opening,
    Working,
}

pub(super) fn ended(error: String) -> TurnOutcome {
    TurnOutcome::ended(TurnEndStatus::Failed, Some(error))
}

pub(super) fn outcome(
    agent: &AcpAgent,
    stage: Stage,
    error: &RpcError,
    exit: &Exit,
) -> TurnOutcome {
    let name = agent.name;
    let text = error.message();
    let gone = !matches!(error, RpcError::Remote { .. });
    // A turn that worked before the agent went away did not end over its
    // sign-in or its arguments.
    let kind = match (gone, stage) {
        (true, Stage::Opening) => exit.kind(),
        (true, Stage::Working) => None,
        (false, _) => kind(error),
    };
    tracing::debug!(agent = agent.id, message = text, stderr = %exit.said, "acp: turn failed");
    if kind == Some(Kind::Limit) {
        return limited(agent, text);
    }
    ended(match (kind, error, stage) {
        (Some(kind), ..) => words(agent, kind),
        (None, RpcError::Closed, stage) => {
            let code = match exit.code {
                Some(code) => format!(" (exit code {code})"),
                None => String::new(),
            };
            match stage {
                Stage::Opening => format!(
                    "{name} stopped before it was ready{code}; run `{}` in a terminal to see why",
                    agent.binary
                ),
                Stage::Working => {
                    format!("{name} stopped unexpectedly{code}; send the message again")
                }
            }
        }
        (None, RpcError::Timeout, Stage::Opening) => format!(
            "{name} did not answer in time; run `{}` in a terminal to see why",
            agent.binary
        ),
        (None, RpcError::Timeout, Stage::Working) => {
            format!("{name} went silent and was stopped; send the message again to go on")
        }
        (None, RpcError::Remote { .. }, _) => format!("{name} error ({})", error.label()),
    })
}

pub(super) fn limited(agent: &AcpAgent, text: &str) -> TurnOutcome {
    TurnOutcome {
        usage_limit_resets_at: reset_at(text, now_ms()),
        ..ended(format!("usage_limit: the {} limit is reached", agent.name))
    }
}

/// When a limit's text says it resets: "resets at <RFC 3339>", else one of
/// the forms the Antigravity driver reads.
fn reset_at(text: &str, now: i64) -> Option<i64> {
    const KEY: &str = "resets at ";
    let stamp = text
        .to_ascii_lowercase()
        .split_once(KEY)
        .and_then(|(_, rest)| {
            let stamp: String = rest
                .chars()
                .take_while(|c| !c.is_whitespace() && !matches!(c, ')' | ',' | ';' | '"'))
                .collect();
            let stamp = stamp.trim_end_matches('.').to_ascii_uppercase();
            chrono::DateTime::parse_from_rfc3339(&stamp).ok() // silent-ok: another spelling falls through to the next reader
        })
        .map(|at| at.timestamp_millis())
        .filter(|at| *at > now);
    stamp.or_else(|| fold::reset_at(text, now))
}

pub(super) fn words(agent: &AcpAgent, kind: Kind) -> String {
    let name = agent.name;
    match kind {
        Kind::Limit => format!("usage_limit: the {name} limit is reached"),
        Kind::SignIn => format!(
            "{name}: sign-in required (run `{}` in a terminal)",
            agent.login
        ),
        Kind::Funds => {
            format!("{name}: the account is out of credit; top it up or pick another model")
        }
        Kind::Overloaded => {
            format!("{name}: the model service is overloaded; try again in a moment")
        }
        Kind::Network => {
            format!("{name} could not reach its service; check the internet connection")
        }
        Kind::TooLong => format!(
            "{name}: the conversation is too long for this model; compact it or start a new thread"
        ),
        Kind::McpServer => {
            format!("{name} could not start one of its MCP servers; check its MCP settings")
        }
        Kind::Outdated => format!("this version of {name} is too old for ZLO; update the CLI"),
        Kind::Denied => format!(
            "{name} was refused access to a file or folder; on a Mac, allow ZLO under Privacy & Security, Files and Folders"
        ),
    }
}

/// A prompt that ended without being finished (`stopReason`).
pub(super) fn unfinished(agent: &AcpAgent, stop: &str) -> String {
    let name = agent.name;
    match stop {
        "refusal" => format!("{name} refused this request"),
        "max_tokens" => format!("{name} stopped: its reply reached the length limit"),
        "max_turn_requests" => format!("{name} stopped: it reached its request limit for one turn"),
        _ => format!("{name} stopped before it was done"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::agents::AGENTS;

    #[test]
    fn a_failure_says_what_to_do_and_never_the_agents_own_text() {
        let agent = &AGENTS[0];
        let remote = |code, message: &str| RpcError::Remote {
            code,
            message: message.into(),
        };
        let told = |error: RpcError, stage, said: &str| {
            let exit = Exit {
                code: Some(1),
                said: said.into(),
            };
            outcome(agent, stage, &error, &exit).error.unwrap()
        };
        for (error, words) in [
            (remote(-32000, "no"), "sign-in required"),
            (
                remote(-32603, "Internal error: rate limit for /Users/x"),
                "usage_limit: ",
            ),
            (remote(-32003, ""), "usage_limit: "),
            (remote(-32603, "insufficient_quota"), "out of credit"),
            (remote(-32603, "provider overloaded"), "overloaded"),
            (
                remote(-32603, "fetch failed: /Users/x"),
                "internet connection",
            ),
            (
                remote(-32603, "MCP docs initialize failed: /Users/x"),
                "MCP settings",
            ),
            (remote(-32603, "secret /Users/x"), "error -32603"),
        ] {
            let text = told(error, Stage::Working, "");
            assert!(text.contains(words) && !text.contains("/Users"), "{text}");
        }
        for (said, words) in [
            ("error: unknown option --acp", "update the CLI"),
            ("EPERM: /Users/x", "Files and Folders"),
            (
                "boom /Users/x",
                "before it was ready (exit code 1); run `opencode`",
            ),
        ] {
            let text = told(RpcError::Closed, Stage::Opening, said);
            assert!(text.contains(words) && !text.contains("/Users"), "{text}");
        }
        let later = told(RpcError::Closed, Stage::Working, "unknown option");
        assert!(later.contains("stopped unexpectedly"), "{later}");
    }

    #[test]
    fn a_limit_keeps_its_reset_time() {
        let at = |text: &str| reset_at(text, 1_000);
        assert_eq!(
            at("quota, resets at 2026-11-20T00:00:00Z"),
            Some(1_795_132_800_000)
        );
        assert_eq!(at("Resets in 1m"), Some(61_000));
        assert_eq!(at("quota"), None);
    }
}
