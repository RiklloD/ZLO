//! Portable context handoffs: bounded, auditable transcript digests.
//!
//! When a target cannot receive context natively (a fresh thread on another
//! runtime, a merge-back delta), the engine materializes an explicit text
//! artifact, stores it on the transfer row, and injects exactly that text.

use serde::Serialize;

use crate::runtime::{HistoryMessage, HistoryRole};

/// One run: a visible user turn and everything until the next one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RunSummary {
    pub ordinal: usize,
    pub start_index: usize,
    pub end_index: usize,
    pub run_id: Option<String>,
    pub user: String,
    pub reply: String,
    pub tool_calls: usize,
    pub status: &'static str,
}

fn starts(messages: &[HistoryMessage]) -> Vec<usize> {
    messages
        .iter()
        .enumerate()
        .filter(|(_, m)| m.role == HistoryRole::User && !m.hidden)
        .map(|(i, _)| i)
        .collect()
}

pub fn runs(messages: &[HistoryMessage]) -> Vec<RunSummary> {
    let starts = starts(messages);
    starts
        .iter()
        .enumerate()
        .map(|(n, &start)| {
            let end = starts.get(n + 1).copied().unwrap_or(messages.len());
            let chunk = &messages[start..end];
            let reply = chunk
                .iter()
                .rev()
                .find(|m| m.role == HistoryRole::Assistant && !m.text.trim().is_empty())
                .map(|m| m.text.clone())
                .unwrap_or_default();
            // Hidden scaffolding (a compaction's prompt and summary) never
            // ends a run, as it never starts one.
            let tail = chunk
                .iter()
                .rev()
                .find(|m| !m.hidden && m.role != HistoryRole::System);
            let ended = tail.is_some_and(|m| {
                m.role == HistoryRole::Assistant
                    && m.tool_calls.is_empty()
                    && !m.text.trim().is_empty()
            });
            let status = if ended {
                "completed"
            } else if chunk.len() > 1 {
                "interrupted"
            } else {
                "no_reply"
            };
            RunSummary {
                ordinal: n + 1,
                start_index: start,
                end_index: end,
                run_id: messages[start].run_id.clone(),
                user: crate::model::clip(&messages[start].text, 300),
                reply: crate::model::clip(&reply, 300),
                tool_calls: chunk.iter().map(|m| m.tool_calls.len()).sum(),
                status,
            }
        })
        .collect()
}

/// Number of leading messages that make up runs `1..=ordinal` (`None` = all).
pub fn cut_for_run(messages: &[HistoryMessage], ordinal: Option<usize>) -> Result<usize, String> {
    let Some(ordinal) = ordinal else {
        return Ok(messages.len());
    };
    let rs = runs(messages);
    if rs.is_empty() {
        return Ok(messages.len());
    }
    rs.get(ordinal.wrapping_sub(1))
        .map(|r| r.end_index)
        .ok_or_else(|| {
            format!(
                "run {ordinal} does not exist (this thread has {} runs)",
                rs.len()
            )
        })
}

pub fn last_reply(messages: &[HistoryMessage]) -> String {
    messages
        .iter()
        .rev()
        .find(|m| m.role == HistoryRole::Assistant && !m.text.trim().is_empty())
        .map(|m| m.text.trim().to_string())
        .unwrap_or_default()
}

/// Count of user/assistant messages with visible text.
pub fn visible_count(messages: &[HistoryMessage]) -> usize {
    messages.iter().filter(|m| is_visible(m)).count()
}

fn is_visible(m: &HistoryMessage) -> bool {
    !m.hidden
        && matches!(m.role, HistoryRole::User | HistoryRole::Assistant)
        && !m.text.trim().is_empty()
}

/// Index after the `n`-th visible message (where a seeded fork's own work starts).
pub fn index_after_visible(messages: &[HistoryMessage], n: usize) -> usize {
    if n == 0 {
        return 0;
    }
    let mut seen = 0;
    for (i, m) in messages.iter().enumerate() {
        if is_visible(m) {
            seen += 1;
            if seen == n {
                return i + 1;
            }
        }
    }
    messages.len()
}

fn items(messages: &[HistoryMessage]) -> Vec<String> {
    indexed_items(messages)
        .into_iter()
        .map(|(_, item)| item)
        .collect()
}

/// Handoff items with the index of the message each came from.
fn indexed_items(messages: &[HistoryMessage]) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    for (i, m) in messages.iter().enumerate().filter(|(_, m)| !m.hidden) {
        let text = m.text.trim();
        match m.role {
            HistoryRole::User if !text.is_empty() => out.push((i, format!("[user]\n{text}"))),
            HistoryRole::Assistant => {
                if !m.tool_calls.is_empty() {
                    let calls: Vec<&str> =
                        m.tool_calls.iter().take(12).map(String::as_str).collect();
                    out.push((i, format!("[assistant tool calls] {}", calls.join("; "))));
                }
                if !text.is_empty() {
                    out.push((i, format!("[assistant]\n{text}")));
                }
            }
            // Tool output is summarized by the calls above; raw output is noise here.
            _ => {}
        }
    }
    out
}

/// Byte-bounded prefix/suffix of `s` on char boundaries.
fn head(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn tail(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut start = s.len() - max_bytes;
    while !s.is_char_boundary(start) {
        start += 1;
    }
    &s[start..]
}

/// Keep the newest items that fit `budget` bytes. Returns (kept, omitted).
fn fit(items: Vec<String>, budget: usize) -> (Vec<String>, usize) {
    let total = items.len();
    let mut kept = Vec::new();
    let mut used = 0;
    for item in items.into_iter().rev() {
        let piece = if item.len() <= 6000 {
            item
        } else {
            format!("{}\n…[clipped]…\n{}", head(&item, 3000), tail(&item, 2500))
        };
        let size = piece.len() + 2;
        if used + size > budget {
            if kept.is_empty() {
                kept.push(format!("{}…", head(&piece, budget.saturating_sub(64))));
            }
            break;
        }
        used += size;
        kept.push(piece);
    }
    kept.reverse();
    let omitted = total - kept.len();
    (kept, omitted)
}

fn body(header: String, items: Vec<String>, budget: usize, end: &str) -> String {
    let (kept, omitted) = fit(items, budget.saturating_sub(header.len() + 200).max(1024));
    let note = if omitted > 0 {
        format!("\n[{omitted} earlier item(s) omitted to fit the handoff budget]")
    } else {
        String::new()
    };
    format!("{header}{note}\n\n{}\n\n{end}", kept.join("\n\n"))
}

/// Context a fork inherited from its own source, clipped to `max_bytes`:
/// its newest part, marked when anything older was dropped. Lets a chain of
/// forks share one handoff budget instead of stacking every ancestor's.
pub fn clip_inherited(seed: &str, max_bytes: usize) -> String {
    const MARK: &str = "[earlier inherited context omitted]\n";
    if seed.len() <= max_bytes {
        return seed.to_string();
    }
    format!("{MARK}{}", tail(seed, max_bytes.saturating_sub(MARK.len())))
}

/// Full-thread handoff for a target that cannot share the source's state.
pub fn portable_context(
    messages: &[HistoryMessage],
    title: &str,
    source: &str,
    source_route: &str,
    reason: &str,
    budget: usize,
) -> String {
    let header = format!(
        "Context handoff ({reason}). Source thread: \"{title}\" ({source}), previously run on {source_route}.\n\
         The following is the earlier conversation of this thread, newest last. Reasoning, raw tool output and \
         attachments are not included; re-check files and state before relying on them."
    );
    body(header, items(messages), budget, "[End of context handoff]")
}

/// Handoff for a provider switch inside one thread. `delta` = the target
/// runtime already holds this thread's earlier turns; `messages` is only
/// what happened since it last ran. Items that do not fit the budget leave
/// a one-line digest of their user prompts, so the target still sees the
/// thread's arc.
pub fn switch_context(
    messages: &[HistoryMessage],
    from_route: &str,
    to_route: &str,
    delta: bool,
    budget: usize,
) -> String {
    let what = if delta {
        "Below is what happened in this thread while it ran elsewhere, since you last answered here"
    } else {
        "Below is the earlier conversation of this thread"
    };
    let header = format!(
        "Context handoff (provider switch). This thread continues on {to_route}; it last ran on {from_route}.\n\
         {what}, newest last. Reasoning, raw tool output and attachments are not included; re-check \
         files and state before relying on them."
    );
    let all = indexed_items(messages);
    let indices: Vec<usize> = all.iter().map(|(i, _)| *i).collect();
    let budget = budget.saturating_sub(header.len() + 2400).max(1024);
    let (kept, omitted) = fit(all.into_iter().map(|(_, item)| item).collect(), budget);
    let digest = if omitted > 0 {
        // The prompts of the dropped items, oldest first, at most ~2 KB.
        let boundary = indices.get(omitted).copied().unwrap_or(messages.len());
        let mut used = 0;
        let lines: Vec<String> = messages[..boundary]
            .iter()
            .filter(|m| m.role == HistoryRole::User && !m.hidden && !m.text.trim().is_empty())
            .map(|m| {
                let line = m.text.trim().lines().next().unwrap_or_default();
                format!("- {}", crate::model::clip(line, 120))
            })
            .take_while(|l| {
                used += l.len() + 1;
                used <= 2000
            })
            .collect();
        format!(
            "\n[{omitted} earlier item(s) omitted to fit the handoff budget. Earlier requests in this thread:]\n{}",
            lines.join("\n")
        )
    } else {
        String::new()
    };
    format!(
        "{header}{digest}\n\n{}\n\n[End of context handoff]",
        kept.join("\n\n")
    )
}

/// Between pending context and the text it is prepended to
/// (`{context}{HANDOFF_SEP}{typed}`, what [`strip_context`] takes apart).
pub const HANDOFF_SEP: &str = "\n\n---\n\n";

/// The user's own text of a message that had pending context prepended to
/// it (`{context}\n\n---\n\n{typed}`); `None` when it carries none. Only
/// the generated prefix goes: the first end marker of its kind followed by
/// [`HANDOFF_SEP`], so typed words that mention the marker or start with
/// `---` stay whole. Context sent with no typed words after the separator
/// (a handoff turn of its own) loses everything up to its last marker.
pub fn strip_context(text: &str) -> Option<&str> {
    let end = if text.starts_with("Context handoff (") {
        "[End of context handoff]"
    } else if text.starts_with("Merged context from fork") {
        "[End of merged fork context]"
    } else {
        return None;
    };
    let generated = format!("{end}{HANDOFF_SEP}");
    if let Some(i) = text.find(&generated) {
        return text.get(i + generated.len()..);
    }
    text.rfind(end)
        .and_then(|i| text.get(i + end.len()..))
        .map(|rest| rest.trim_start_matches('\n'))
}

/// Strip prepended context from user messages in place (see
/// [`strip_context`]); a message that was nothing but context is hidden.
pub fn strip_carried_context(messages: &mut [HistoryMessage]) {
    for m in messages.iter_mut().filter(|m| m.role == HistoryRole::User) {
        if let Some(typed) = strip_context(&m.text).map(str::to_string) {
            m.hidden = typed.is_empty();
            m.text = typed;
        }
    }
}

/// Merge-back delta: only what happened in the fork after it branched off.
pub fn delta_context(
    messages: &[HistoryMessage],
    fork_title: &str,
    fork: &str,
    base: usize,
    budget: usize,
) -> String {
    let delta = &messages[base.min(messages.len())..];
    let header = format!(
        "Merged context from fork \"{fork_title}\" ({fork}). This fork branched from this thread and explored \
         separately; below is everything it did after the fork point ({} message(s)). Use its decisions, findings \
         and file changes as context; verify anything it changed on disk.",
        delta.len()
    );
    if delta.is_empty() {
        return format!("{header}\n\n(The fork has no new activity since the fork point.)");
    }
    body(header, items(delta), budget, "[End of merged fork context]")
}

/// What a thread did since its side chat last heard of it; `None` when none
/// of it can be read (only tool output came in).
pub(crate) fn side_chat_news(news: &[HistoryMessage], budget: usize) -> Option<String> {
    let items = items(news);
    if items.is_empty() {
        return None;
    }
    let header = "Context handoff (side chat). This is what the task did since you last heard of it, newest \
                  last. It is there to answer from, not to go on with."
        .to_string();
    Some(body(header, items, budget, "[End of context handoff]"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(role: HistoryRole, text: &str) -> HistoryMessage {
        HistoryMessage {
            role,
            text: text.into(),
            tool_calls: Vec::new(),
            run_id: None,
            hidden: false,
            at: None,
            steer_id: None,
        }
    }

    #[test]
    fn runs_cut_and_budget() {
        let m = vec![
            msg(HistoryRole::User, "one"),
            msg(HistoryRole::Assistant, "a1"),
            msg(HistoryRole::User, "two"),
            msg(HistoryRole::Assistant, "a2"),
        ];
        let rs = runs(&m);
        assert_eq!(rs.len(), 2);
        assert_eq!(rs[0].status, "completed");
        assert_eq!(cut_for_run(&m, Some(1)), Ok(2));
        assert!(cut_for_run(&m, Some(3)).is_err());
        assert_eq!(index_after_visible(&m, 2), 2);
        let big = "é".repeat(5000);
        let text = portable_context(&[msg(HistoryRole::User, &big)], "t", "x", "r", "fork", 2048);
        assert!(text.len() < 4096);
        assert!(delta_context(&m, "f", "k", 2, 4096).contains("a2"));
    }

    /// Only the generated prefix goes: typed words that mention the end
    /// marker, or start with `---`, stay as typed.
    #[test]
    fn stripping_keeps_every_typed_word() {
        let context = "Context handoff (x). body\n\n[End of context handoff]";
        let typed = "why does [End of context handoff] show up here?";
        let sent = format!("{context}{HANDOFF_SEP}{typed}");
        assert_eq!(strip_context(&sent), Some(typed));
        let ruled = "--- a heading rule\nthen words";
        let sent = format!("{context}{HANDOFF_SEP}{ruled}");
        assert_eq!(strip_context(&sent), Some(ruled));
        let quoted = format!("{context}{HANDOFF_SEP}see {context}{HANDOFF_SEP}twice");
        assert_eq!(
            strip_context(&quoted),
            Some(format!("see {context}{HANDOFF_SEP}twice").as_str())
        );
        // Context alone, and a fork merge, still read as before.
        assert_eq!(strip_context(context), Some(""));
        let merged = format!(
            "Merged context from fork \"f\" (k). b\n\n[End of merged fork context]{HANDOFF_SEP}go"
        );
        assert_eq!(strip_context(&merged), Some("go"));
        assert_eq!(strip_context("plain words"), None);
    }
}
