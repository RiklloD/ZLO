//! What a program may reach: its **uses**, a sorted set of
//!
//! - `sh`: shell commands in the thread's folder,
//! - `http:<host>` or `http:*`: requests to that host, or to any,
//! - `tool:<name>`: one tool,
//! - `inbox`, `notify`, `wake`.
//!
//! The set is fixed when the call that carries the program is approved. Most
//! of it is read from the program itself ([`Uses::of`]): the SDK functions it
//! calls and the tool names and addresses it spells out in string literals.
//! What a program only works out while it runs is not in its text, so it is
//! refused then ([`Uses::allows`]) until somebody passes it as `uses`.

use std::collections::BTreeSet;

use ironclaw_host_api::script::ScriptCallError;
use serde_json::Value;

use super::reader::{Token, read_tokens};
use crate::engine::Result;
use crate::error::OrchestratorError;

const MAX_USES: usize = 64;
const MAX_USE_BYTES: usize = 256;
/// Tools no script may call: a script inside a script, and the two that put
/// a card in front of the person as the thread's own agent.
const CLOSED_TOOLS: [&str; 3] = ["zlo_script", "t3_request_secret", "t3_environment_link"];

/// Whether `name` is a tool scripts never get, also under a capability id
/// (`builtin.zlo_script`) or a CLI's prefix (`mcp__zlo__zlo_script`).
pub(crate) fn closed_tool(name: &str) -> bool {
    CLOSED_TOOLS.iter().any(|closed| {
        name.strip_suffix(closed)
            .is_some_and(|before| before.is_empty() || before.ends_with(['.', '_', '/', ':']))
    })
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Uses(BTreeSet<String>);

impl Uses {
    /// The uses of `source`: what is written in it, and what was `given`
    /// beside it.
    pub(crate) fn of(source: &str, given: Option<&[String]>) -> Result<Self> {
        let mut uses = infer(source);
        for raw in given.unwrap_or_default() {
            uses.insert(normalize(raw)?);
        }
        if uses.len() > MAX_USES {
            return Err(OrchestratorError::invalid(format!(
                "a script uses at most {MAX_USES} different things; pass \"http:*\" in place of many hosts"
            )));
        }
        Ok(Self(uses))
    }

    /// A list written elsewhere (another computer), checked entry by entry.
    pub(crate) fn listed(given: &[String]) -> Result<Self> {
        Self::of("", Some(given))
    }

    /// A list this engine stored.
    pub(crate) fn stored(list: &[String]) -> Self {
        Self(list.iter().cloned().collect())
    }

    pub(crate) fn list(&self) -> Vec<String> {
        self.0.iter().cloned().collect()
    }

    fn need(&self, entry: &str) -> std::result::Result<(), ScriptCallError> {
        if self.0.contains(entry) {
            return Ok(());
        }
        Err(ScriptCallError::not_declared(format!(
            "This script did not declare {entry:?}. Pass uses: [{entry:?}] with the script to allow it."
        )))
    }

    /// Whether a call of `op` with `args` is within the uses.
    pub(crate) fn allows(
        &self,
        op: &str,
        args: &Value,
    ) -> std::result::Result<(), ScriptCallError> {
        match op {
            "sh" | "notify" | "wake" => self.need(op),
            "tool" => {
                let name = args["name"].as_str().unwrap_or_default().trim();
                if name.is_empty() {
                    return Err(ScriptCallError::invalid("tool needs a name"));
                }
                self.need(&format!("tool:{name}"))
            }
            "http" if self.0.contains("http:*") => Ok(()),
            "http" => {
                let host = args["url"].as_str().and_then(url_host).ok_or_else(|| {
                    ScriptCallError::invalid(
                        "url must be a plain http:// or https:// address, without a user name in it",
                    )
                })?;
                self.need(&format!("http:{host}"))
            }
            op if op.starts_with("inbox.") => self.need("inbox"),
            "tools" | "again" | "stop" => Ok(()),
            op if op.starts_with("kv.") => Ok(()),
            // An operation added later says here what it needs first.
            other => Err(ScriptCallError::unavailable(format!(
                "`{other}` is not an operation scripts have"
            ))),
        }
    }
}

/// One given entry in its canonical form.
fn normalize(raw: &str) -> Result<String> {
    let entry = raw.trim();
    let refuse = |why: &str| {
        let shown: String = entry.chars().take(80).collect();
        Err(OrchestratorError::invalid(format!(
            "uses entry {shown:?}: {why}"
        )))
    };
    if entry.len() > MAX_USE_BYTES {
        return refuse("it is too long");
    }
    match entry.split_once(':') {
        None if matches!(entry, "sh" | "inbox" | "notify" | "wake") => Ok(entry.to_string()),
        Some(("http", "*")) => Ok("http:*".into()),
        Some(("http", host)) => match authority_host(host) {
            Some(host) => Ok(format!("http:{host}")),
            None => refuse("write http:<host>, such as http:api.example.com, or http:*"),
        },
        Some(("tool", name)) if closed_tool(name) => refuse("a script cannot call this tool"),
        Some(("tool", name)) if tool_name(name) => Ok(format!("tool:{name}")),
        _ => refuse("known are sh, http:<host>, http:*, tool:<name>, inbox, notify and wake"),
    }
}

fn tool_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 200
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '/' | ':'))
}

fn host_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_')
}

/// The host of `host[:port]`, lowercase; `None` for anything two address
/// parsers could read in two ways.
fn authority_host(authority: &str) -> Option<String> {
    let (host, port) = if authority.starts_with('[') {
        let end = authority.find(']')?;
        let (host, rest) = authority.split_at(end + 1);
        let inner = &host[1..end];
        if inner.is_empty() || !inner.chars().all(|c| c.is_ascii_hexdigit() || c == ':') {
            return None;
        }
        match rest {
            "" => (host, None),
            rest => (host, Some(rest.strip_prefix(':')?)),
        }
    } else {
        let (host, port) = match authority.split_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (authority, None),
        };
        if host.is_empty() || host.len() > 253 || !host.chars().all(host_char) {
            return None;
        }
        (host, port)
    };
    if port.is_some_and(|port| !port.chars().all(|c| c.is_ascii_digit())) {
        return None;
    }
    Some(host.to_ascii_lowercase())
}

/// The host a request to `url` goes to. Stricter than the parser that sends
/// it, so the two can never disagree about the host.
fn url_host(url: &str) -> Option<String> {
    if url
        .chars()
        .any(|c| c.is_control() || c.is_whitespace() || c == '\\')
    {
        return None;
    }
    let (scheme, rest) = url.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return None;
    }
    authority_host(rest.split(['/', '?', '#']).next()?)
}

/// The use an SDK function needs whatever it is given.
fn function_use(name: &str) -> Option<&'static str> {
    match name {
        "sh" => Some("sh"),
        n if n.starts_with("sh_") => Some("sh"),
        "ask" => Some("tool:t3_delegate"),
        "inbox" | "snooze" | "settle" | "unsettle" | "unsnooze" | "mark_read" | "mark_unread" => {
            Some("inbox")
        }
        n if n.starts_with("inbox_") => Some("inbox"),
        "notify" => Some("notify"),
        "wake" => Some("wake"),
        _ => None,
    }
}

/// What `source` spells out.
fn infer(source: &str) -> BTreeSet<String> {
    let tokens = read_tokens(source);
    let mut uses = BTreeSet::new();
    for (i, token) in tokens.iter().enumerate() {
        match token {
            Token::Text(parts) => {
                for part in parts {
                    hosts_in(&part.text, part.open, &mut uses);
                }
            }
            Token::Word(word) if word == "zlo" => {
                let Some((Token::Mark('.'), Token::Word(name))) =
                    tokens.get(i + 1).zip(tokens.get(i + 2))
                else {
                    continue;
                };
                if let Some(entry) = function_use(name) {
                    uses.insert(entry.to_string());
                }
                // The name is the call's first argument, when it is written
                // out whole.
                let named = match (tokens.get(i + 3), tokens.get(i + 4)) {
                    (Some(Token::Mark('(')), Some(Token::Text(parts))) => match parts.as_slice() {
                        [only] if !only.open => Some(only.text.trim()),
                        _ => None,
                    },
                    _ => None,
                };
                let Some(named) = named else { continue };
                if (name == "tool" || name.starts_with("tool_"))
                    && tool_name(named)
                    && !closed_tool(named)
                {
                    uses.insert(format!("tool:{named}"));
                }
            }
            _ => {}
        }
    }
    uses
}

/// `http:<host>` of every address in one piece of a literal whose host is
/// written out whole; `open`: a value follows the piece directly.
fn hosts_in(text: &str, open: bool, uses: &mut BTreeSet<String>) {
    let text = text.to_ascii_lowercase();
    for scheme in ["http://", "https://"] {
        for (at, _) in text.match_indices(scheme) {
            let rest = &text[at + scheme.len()..];
            let end = rest.find(|c: char| !host_char(c)).unwrap_or(rest.len());
            let whole = match rest[end..].chars().next() {
                None => !open,
                Some(c) => c.is_whitespace() || "/?#:\"'`),;]>".contains(c),
            };
            let host = rest[..end].trim_end_matches('.'); // safety: `find` ends at a character
            if whole && let Some(host) = authority_host(host) {
                uses.insert(format!("http:{host}"));
            }
        }
    }
}
