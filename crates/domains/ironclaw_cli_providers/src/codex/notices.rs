//! What Codex says beside the conversation and nobody saw: a hook's warning,
//! the hook that stopped a turn, an MCP server of the person's that did not
//! start. Each becomes one plain row of the transcript (T3 Code's notices).

use std::collections::HashSet;
use std::sync::Mutex;

use ironclaw_host_api::ids::ThreadId;
use serde_json::Value;

use crate::approval_reason::bounded;

/// MCP servers already reported, by thread: a server that fails does so at
/// every turn (each has its own app-server), and is told once.
#[derive(Debug, Default)]
pub(super) struct ToldServers(Mutex<HashSet<(ThreadId, String)>>);

impl ToldServers {
    fn first(&self, thread: &ThreadId, server: &str) -> bool {
        self.0
            .lock()
            .is_ok_and(|mut told| told.insert((thread.clone(), server.to_string()))) // silent-ok: a poisoned set only follows a panic elsewhere
    }
}

/// One turn's notices.
#[derive(Debug, Default)]
pub(super) struct Notices {
    /// Not yet in the transcript.
    pending: Vec<String>,
    /// The hook that stopped the turn, and why.
    pub(super) stopped_by: Option<String>,
}

impl Notices {
    pub(super) fn take(&mut self) -> Vec<String> {
        std::mem::take(&mut self.pending)
    }

    pub(super) fn push(
        &mut self,
        told: &ToldServers,
        thread: &ThreadId,
        method: &str,
        params: &Value,
    ) {
        match method {
            "hook/completed" => self.hook(&params["run"]),
            "mcpServer/startupStatus/updated" => {
                let Some(server) = params.get("name").and_then(Value::as_str) else {
                    return;
                };
                if params.get("status").and_then(Value::as_str) != Some("failed")
                    || !told.first(thread, server)
                {
                    return;
                }
                let name = bounded(server).unwrap_or_else(|| "an MCP server".into());
                let why = params
                    .get("error")
                    .and_then(Value::as_str)
                    .and_then(bounded);
                self.pending.push(match why {
                    Some(why) => format!("Codex could not start the MCP server {name}: {why}"),
                    None => format!("Codex could not start the MCP server {name}."),
                });
            }
            _ => {}
        }
    }

    fn hook(&mut self, run: &Value) {
        let said = |kind: &str| {
            let entries = run.get("entries").and_then(Value::as_array)?;
            let texts: Vec<&str> = entries
                .iter()
                .filter(|e| e.get("kind").and_then(Value::as_str) == Some(kind))
                .filter_map(|e| e.get("text").and_then(Value::as_str))
                .collect();
            bounded(&strip_escapes(&texts.join(" ")))
        };
        let event = run
            .get("eventName")
            .and_then(Value::as_str)
            .and_then(bounded)
            .unwrap_or_else(|| "Codex".into());
        if let Some(warning) = said("warning") {
            self.pending.push(format!("{event} hook: {warning}"));
        }
        if run.get("status").and_then(Value::as_str) == Some("stopped") {
            self.stopped_by = Some(match said("stop") {
                Some(why) => format!("codex: the {event} hook stopped this turn: {why}"),
                None => format!("codex: the {event} hook stopped this turn"),
            });
        }
    }
}

/// `text` without terminal colour and cursor codes (`ESC [ … letter`).
pub(super) fn strip_escapes(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            out.push(c);
        } else if chars.next_if_eq(&'[').is_some() {
            while chars.next().is_some_and(|c| !('@'..='~').contains(&c)) {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_failing_server_is_told_once_per_thread_and_hooks_speak_plainly() {
        let told = ToldServers::default();
        let thread = ThreadId::new("t").unwrap();
        let failed = json!({"name": "linear", "status": "failed", "error": "connection refused"});
        let mut first = Notices::default();
        first.push(&told, &thread, "mcpServer/startupStatus/updated", &failed);
        first.push(
            &told,
            &thread,
            "hook/completed",
            &json!({"run": {"eventName": "postToolUse", "status": "completed", "entries": [
                {"kind": "warning", "text": "\u{1b}[33mlint is slow\u{1b}[0m"},
                {"kind": "context", "text": "not for the person"}]}}),
        );
        assert_eq!(
            first.take(),
            [
                "Codex could not start the MCP server linear: connection refused",
                "postToolUse hook: lint is slow"
            ]
        );
        assert!(first.stopped_by.is_none());
        // The next turn's app-server fails to start it again.
        let mut next = Notices::default();
        next.push(&told, &thread, "mcpServer/startupStatus/updated", &failed);
        assert!(next.take().is_empty());
    }
}
