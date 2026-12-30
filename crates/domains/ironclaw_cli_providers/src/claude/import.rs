//! What a session import needs from a Claude Code transcript the person ran
//! in a terminal: id, working directory, title, times and message count.
//! The messages themselves stay in the transcript, which is the thread's
//! history for every Claude CLI thread (`transcript::read`), so an imported
//! thread shows, searches and resumes from the very file the terminal wrote.

use std::path::PathBuf;

use ironclaw_orchestrator::model::Millis;
use ironclaw_orchestrator::runtime::HistoryRole;
use serde_json::Value;

use super::transcript;
use crate::session_import::lines::Lines;

#[derive(Debug, Default, Clone, PartialEq)]
pub(crate) struct ClaudeScan {
    pub(crate) session_id: Option<String>,
    pub(crate) cwd: Option<PathBuf>,
    /// The app that ran the session (`cli`, `t3-code`, `sdk-ts`, ...).
    pub(crate) entrypoint: Option<String>,
    /// The CLI's own title for the session (latest), if it wrote one.
    pub(crate) title: Option<String>,
    pub(crate) first_prompt: Option<String>,
    pub(crate) first_at: Option<Millis>,
    pub(crate) last_at: Option<Millis>,
    pub(crate) last_user_at: Option<Millis>,
    /// Conversation rows (prompts, replies, tool results).
    pub(crate) messages: u64,
    /// A subagent's own transcript.
    pub(crate) sidechain: bool,
    /// A model answered, not only the CLI's own error notices.
    pub(crate) answered: bool,
    /// The CLI answered with an error of its own ("Invalid API key").
    pub(crate) refused: bool,
    /// The first command the person ran (`/review 12`), for a session
    /// without any other request.
    pub(crate) first_command: Option<String>,
    /// Offset after the last complete line read.
    pub(crate) end: u64,
    /// Lines that were not JSON or were too long to read.
    pub(crate) bad_lines: u32,
}

impl ClaudeScan {
    /// Whether the person asked something here that got an answer, or may
    /// still get one: neither `/clear` alone nor a failed sign-in is a
    /// conversation. A request too long to read (its pictures) counts.
    pub(crate) fn is_conversation(&self) -> bool {
        let asked = self.first_prompt.is_some()
            || (self.answered && (self.first_command.is_some() || self.bad_lines > 0));
        asked && (self.answered || !self.refused)
    }

    /// What the thread is called.
    pub(crate) fn name(&self) -> Option<String> {
        let title = self.title.as_ref().or(self.first_prompt.as_ref());
        title.or(self.first_command.as_ref()).cloned()
    }
}

/// What the CLI and its apps put ahead of the person's words, in the same
/// message.
const PREAMBLES: [&str; 11] = [
    "system-reminder",
    "ide_opened_file",
    "ide_selection",
    "local-command-stdout",
    "local-command-stderr",
    "local-command-caveat",
    "bash-stdout",
    "bash-stderr",
    "command-name",
    "command-message",
    "command-args",
];

/// The block `<tag …>…</tag>` at the start of `text`: its content and what
/// follows it.
fn leading_block<'a>(text: &'a str, tag: &str) -> Option<(&'a str, &'a str)> {
    let rest = text.strip_prefix('<')?.strip_prefix(tag)?;
    let (attributes, rest) = rest.split_once('>')?;
    if !attributes.is_empty() && !attributes.starts_with(char::is_whitespace) {
        return None;
    }
    rest.split_once(&format!("</{tag}>"))
}

/// The person's own words in a user message; empty when the CLI wrote all
/// of it.
fn request(text: &str) -> &str {
    let mut text = text.trim();
    // Output can quote a closing tag, so a message that is one block from
    // end to end is output as a whole.
    let whole =
        |tag: &str| text.starts_with(&format!("<{tag}>")) && text.ends_with(&format!("</{tag}>"));
    if whole("bash-stdout")
        || whole("bash-stderr")
        || whole("bash-input")
        || (text.starts_with("<bash-stdout>") && text.ends_with("</bash-stderr>"))
        || text.starts_with("<task-notification>")
        || text.starts_with("[Request interrupted by user")
        || text.starts_with("Caveat:")
    {
        return "";
    }
    loop {
        // Claude Desktop's project context.
        let project = text
            .starts_with("<project id=\"chan_")
            .then(|| leading_block(text, "project"))
            .flatten();
        let block = project.or_else(|| {
            let mut tags = PREAMBLES.iter();
            tags.find_map(|tag| leading_block(text, tag))
        });
        match block {
            Some((_, rest)) => text = rest.trim(),
            None => break,
        }
    }
    match leading_block(text, "wake") {
        Some((asked, _)) => asked.trim(),
        None => text,
    }
}

/// `/review 12` of a message that is a command the person ran.
fn command(text: &str) -> Option<String> {
    let text = text.trim();
    if !text.starts_with("<command-") {
        return None;
    }
    let part = |tag: &str| {
        let (_, rest) = text.split_once(&format!("<{tag}>"))?;
        let (value, _) = rest.split_once(&format!("</{tag}>"))?;
        Some(value.trim()).filter(|v| !v.is_empty())
    };
    let name = part("command-name")?;
    Some(match part("command-args") {
        Some(args) => format!("{name} {args}"),
        None => name.to_string(),
    })
}

/// Read `lines`, which start at `from` (a line boundary).
pub(crate) async fn scan(mut lines: Lines, from: u64) -> std::io::Result<ClaudeScan> {
    let mut out = ClaudeScan {
        end: from,
        ..ClaudeScan::default()
    };
    while let Some(line) = lines.next_line().await? {
        let Ok(v) = serde_json::from_slice::<Value>(&line) else {
            out.bad_lines += 1;
            continue;
        };
        if out.session_id.is_none() {
            out.session_id = v["sessionId"].as_str().map(str::to_string);
        }
        if out.entrypoint.is_none() {
            out.entrypoint = v["entrypoint"]
                .as_str()
                .filter(|e| !e.is_empty())
                .map(str::to_string);
        }
        if out.cwd.is_none() {
            out.cwd = v["cwd"]
                .as_str()
                .filter(|c| !c.is_empty())
                .map(PathBuf::from);
        }
        let title = match v["type"].as_str() {
            Some("ai-title") => v["aiTitle"].as_str(),
            Some("custom-title") => v["customTitle"].as_str(),
            Some("summary") => v["summary"].as_str(),
            _ => None,
        };
        if let Some(title) = title.map(str::trim).filter(|t| !t.is_empty()) {
            out.title = Some(title.to_string());
            continue;
        }
        // A message sent while Claude worked has a row of its own kind.
        let Some(mut m) = transcript::steer(&v).or_else(|| transcript::message(&v)) else {
            continue;
        };
        m.hidden = transcript::compact_scaffolding(&v, &m);
        if v["isSidechain"].as_bool() == Some(true) {
            out.sidechain = true;
        }
        let at = transcript::timestamp(&v);
        if m.role != HistoryRole::System {
            out.messages += 1;
        }
        if m.role == HistoryRole::Assistant {
            let notice = v["message"]["model"] == "<synthetic>";
            out.refused |= notice;
            out.answered |= !notice;
        }
        if let Some(at) = at {
            out.first_at = Some(out.first_at.map_or(at, |f| f.min(at)));
            out.last_at = Some(out.last_at.map_or(at, |l| l.max(at)));
        }
        if m.role != HistoryRole::User || m.hidden {
            continue;
        }
        let asked = request(&m.text);
        if !asked.is_empty() {
            out.last_user_at = at.or(out.last_user_at);
            if out.first_prompt.is_none() {
                out.first_prompt = Some(asked.to_string());
            }
        } else if out.first_command.is_none() {
            out.first_command = command(&m.text);
        }
    }
    out.bad_lines += lines.skipped;
    out.end = lines.end();
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A terminal session as Claude Code writes it, bookkeeping rows and a
    /// torn line included.
    pub(crate) const FIXTURE: &[&str] = &[
        r#"{"type":"queue-operation","operation":"enqueue","sessionId":"7f0c","timestamp":"2026-10-01T09:59:59.000Z"}"#,
        r#"{"type":"user","uuid":"u1","sessionId":"7f0c","cwd":"/work/app","isSidechain":false,"timestamp":"2026-10-01T10:00:00.000Z","message":{"role":"user","content":"<command-name>/clear</command-name>"}}"#,
        r#"{"type":"user","uuid":"u2","sessionId":"7f0c","cwd":"/work/app","timestamp":"2026-10-01T10:00:05.000Z","message":{"role":"user","content":"Fix the flaky login test"}}"#,
        r#"not json at all"#,
        r#"{"type":"assistant","uuid":"a1","sessionId":"7f0c","timestamp":"2026-10-01T10:00:09.000Z","message":{"model":"claude-x","content":[{"type":"text","text":"Looking."},{"type":"tool_use","name":"Bash"}]}}"#,
        r#"{"type":"user","uuid":"t1","sessionId":"7f0c","timestamp":"2026-10-01T10:00:10.000Z","message":{"content":[{"type":"tool_result","content":"ok"}]}}"#,
        r#"{"type":"ai-title","aiTitle":"Flaky login test","sessionId":"7f0c"}"#,
        r#"{"type":"assistant","uuid":"a2","sessionId":"7f0c","timestamp":"2026-10-01T10:01:00.000Z","message":{"content":[{"type":"text","text":"Fixed."}]}}"#,
    ];

    #[tokio::test]
    async fn a_terminal_transcript_yields_its_session_facts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("7f0c.jsonl");
        // The last line is still being written.
        let body = format!("{}\n{{\"type\":\"user\"", FIXTURE.join("\n"));
        tokio::fs::write(&path, &body).await.unwrap();
        let scan = scan(Lines::open(&path, 0).await.unwrap(), 0).await.unwrap();
        assert_eq!(scan.session_id.as_deref(), Some("7f0c"));
        assert_eq!(scan.cwd.as_deref(), Some(std::path::Path::new("/work/app")));
        assert_eq!(scan.title.as_deref(), Some("Flaky login test"));
        assert_eq!(
            scan.first_prompt.as_deref(),
            Some("Fix the flaky login test")
        );
        assert_eq!(scan.messages, 5);
        assert_eq!(scan.bad_lines, 1);
        assert!(!scan.sidechain);
        assert_eq!(scan.first_at, Some(1_790_848_800_000));
        assert_eq!(scan.last_at, Some(1_790_848_860_000));
        assert_eq!(scan.last_user_at, Some(1_790_848_805_000));
        assert_eq!(scan.end as usize, FIXTURE.join("\n").len() + 1);

        assert!(scan.is_conversation());

        // Growth: only the rows after the watermark are read.
        let more = r#"{"type":"user","uuid":"u3","timestamp":"2026-10-01T11:00:00.000Z","message":{"role":"user","content":"and the signup one"}}"#;
        tokio::fs::write(&path, format!("{}\n{more}\n", FIXTURE.join("\n")))
            .await
            .unwrap();
        let lines = Lines::open(&path, scan.end).await.unwrap();
        let grown = super::scan(lines, scan.end).await.unwrap();
        assert_eq!(grown.messages, 1);
        assert_eq!(grown.last_user_at, Some(1_790_852_400_000));
    }

    /// Sessions are named after what the person asked, not after what the
    /// CLI or an app put around it, and one without a conversation is none.
    #[tokio::test]
    async fn a_session_is_named_after_the_request() {
        let user = |text: &str| serde_json::json!({"type": "user", "message": {"role": "user", "content": text}});
        let reply = |model: &str| serde_json::json!({"type": "assistant", "message": {"model": model, "content": [{"type": "text", "text": "x"}]}});
        let steer = serde_json::json!({"type": "attachment", "attachment": {"type": "queued_command", "commandMode": "prompt", "prompt": "and the docs"}});
        let from_peer = serde_json::json!({"type": "attachment", "attachment": {"type": "queued_command", "commandMode": "prompt", "isMeta": true, "prompt": "hi"}});
        let clear = "<command-name>/clear</command-name>\n<command-message>clear</command-message>\n<command-args></command-args>";
        let review = "<command-message>review</command-message>\n<command-name>/review</command-name>\n<command-args>12</command-args>";
        let ok = reply("claude-opus-5-6");
        for (rows, name) in [
            (
                vec![
                    user(
                        "<system-reminder>\nA scratch folder.\n</system-reminder>\n<ide_opened_file>a.rs</ide_opened_file> Fix the login",
                    ),
                    ok.clone(),
                ],
                Some("Fix the login"),
            ),
            (
                vec![
                    user("<project id=\"chan_1\" type=\"project\">Notes</project>\nPlan it"),
                    ok.clone(),
                ],
                Some("Plan it"),
            ),
            (
                vec![user("<bash-stdout>1 failed</bash-stdout> why?"), ok.clone()],
                Some("why?"),
            ),
            (
                vec![user("<div> is not centered"), ok.clone()],
                Some("<div> is not centered"),
            ),
            (
                vec![
                    user("<bash-stdout>a</bash-stdout> b</bash-stdout>"),
                    ok.clone(),
                ],
                None,
            ),
            (vec![user(review), ok.clone()], Some("/review 12")),
            (vec![user(clear)], None),
            (vec![user("hello"), reply("<synthetic>")], None),
            (vec![from_peer, steer, ok.clone()], Some("and the docs")),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("s.jsonl");
            let body: String = rows.iter().map(|row| format!("{row}\n")).collect();
            tokio::fs::write(&path, body).await.unwrap();
            let scan = scan(Lines::open(&path, 0).await.unwrap(), 0).await.unwrap();
            let named = scan.is_conversation().then(|| scan.name()).flatten();
            assert_eq!(named.as_deref(), name, "{rows:?}");
        }

        // A first message too long to read (its pictures) is still one.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.jsonl");
        tokio::fs::write(&path, format!("{}\n{ok}\n", user(&"x".repeat(400))))
            .await
            .unwrap();
        let lines = Lines::open_capped(&path, 0, 300).await.unwrap();
        assert!(scan(lines, 0).await.unwrap().is_conversation());
    }
}
