//! Why a turn failed, in words for the person.
//!
//! Claude Code explains most failures itself (`result`, `errors`). Its words
//! are shown as its own, on one short line, with credentials, paths and ids
//! taken out. What it or a launcher around it prints on stderr can hold
//! private text: that is only recognised, never shown.

use serde_json::Value;

/// How much of stderr is kept to recognise a failed start by.
pub(super) const STDERR_KEPT: usize = 8 * 1024;

/// The CLI does not know the session it was told to resume.
pub(super) const CONVERSATION_MISSING: &str = "Claude Code can no longer open this conversation. \
     Start a new thread to go on.";

/// Claude Code's own reason, fit to show; `None` when it gave none.
pub(super) fn said(text: &str) -> Option<String> {
    let text = without_json(text.trim());
    let words: Vec<&str> = text.split_whitespace().map(plain_word).collect();
    let line = crate::approval_reason::bounded(&words.join(" "))?;
    // Its words must not read as ZLO's.
    Some(if line.starts_with("Claude") {
        line
    } else {
        format!("Claude Code: {line}")
    })
}

/// `API Error: 400 {"error":{"message":"…"}}`: the message instead of the
/// body it came in.
fn without_json(text: &str) -> String {
    let Some((before, _)) = text.split_once('{') else {
        return text.to_string();
    };
    let body = text.strip_prefix(before).unwrap_or_default();
    // silent-ok: a body that is not JSON is left out like one that is
    let message = serde_json::Deserializer::from_str(body)
        .into_iter::<Value>()
        .next()
        .and_then(Result::ok)
        .and_then(|v| {
            let message = v.pointer("/error/message").or_else(|| v.get("message"))?;
            message.as_str().map(str::to_string)
        })
        .unwrap_or_default();
    format!("{before} {message}")
}

/// A path or an id says nothing to the person and can be private.
fn plain_word(word: &str) -> &str {
    let bare = word.trim_matches(|c: char| !c.is_alphanumeric() && !"/~.\\_-".contains(c));
    let drive = bare.chars().nth(1) == Some(':') && bare.contains('\\');
    let rooted = ["/", "~/", "./", "../", "\\\\"];
    if drive || (bare.len() > 1 && rooted.iter().any(|root| bare.starts_with(root))) {
        "a file"
    } else if is_id(bare) {
        "[id]"
    } else {
        word
    }
}

fn is_id(word: &str) -> bool {
    let word = word.trim_end_matches('.');
    if uuid::Uuid::try_parse(word).is_ok() {
        return true;
    }
    ["req_", "msg_", "toolu_", "org-", "org_", "user_"]
        .iter()
        .filter_map(|prefix| word.strip_prefix(prefix))
        .any(|rest| rest.chars().any(|c| c.is_ascii_digit()) && rest.len() > 5)
}

/// A start that failed before the CLI said anything through its protocol.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum FailedStart {
    /// A launcher that rotates accounts found none with usage left; the
    /// soonest reset it names (ms).
    OverQuota(Option<i64>),
    /// Something to tell the person.
    Because(&'static str),
}

/// Recognise a failed start by its stderr, at `now` (ms).
pub(super) fn failed_start(stderr: &str, now: i64) -> Option<FailedStart> {
    if stderr.contains("No conversation found with session ID:") {
        return Some(FailedStart::Because(CONVERSATION_MISSING));
    }
    if stderr.contains("claude native binary not installed") {
        return Some(FailedStart::Because(
            "Claude Code is only partly installed. Install it again.",
        ));
    }
    let lower = stderr.to_ascii_lowercase();
    if !lower.lines().any(refuses_over_quota) {
        return None;
    }
    let resets = resets_after(stderr, now);
    // Waiting does not fix a login, so an undated refusal that asks for one
    // is no usage limit.
    let sign_in = [
        "login",
        "no credentials",
        "signed in",
        "logged in",
        "unauthori",
    ];
    if resets.is_none() && sign_in.iter().any(|words| lower.contains(words)) {
        return None;
    }
    Some(FailedStart::OverQuota(resets))
}

/// "refusing to launch: usage limit reached": quota words alone can come
/// from a hook or an MCP server.
fn refuses_over_quota(line: &str) -> bool {
    let any = |words: &[&str]| words.iter().any(|w| line.contains(w));
    any(&["refused to ", "refuses to ", "refusing to "])
        && any(&["to launch", "to run", "to start"])
        && ((any(&["quota", "usage limit", "rate limit"])
            && any(&["exhausted", "exceeded", "reached"]))
            || (any(&["no account", "no other account"]) && line.contains("threshold")))
}

/// The soonest "resets [at] <RFC 3339>" still ahead of `now` (ms).
fn resets_after(text: &str, now: i64) -> Option<i64> {
    let mut words = text.split_whitespace().peekable();
    let mut soonest: Option<i64> = None;
    while let Some(word) = words.next() {
        if !word.trim_start_matches('(').eq_ignore_ascii_case("resets") {
            continue;
        }
        words.next_if(|w| w.eq_ignore_ascii_case("at"));
        let stamp = words
            .peek()
            .map(|w| w.trim_end_matches(|c: char| !c.is_ascii_alphanumeric()));
        let at = stamp
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok()) // silent-ok: other words after "resets" name no time
            .map(|t| t.timestamp_millis());
        if let Some(at) = at.filter(|at| *at > now) {
            soonest = Some(soonest.map_or(at, |known| known.min(at)));
        }
    }
    soonest
}

/// Why the program could not be started at all.
pub(super) fn not_started(binary: &std::path::Path, error: &std::io::Error) -> String {
    /// `ENOEXEC`, on every Unix.
    const NOT_EXECUTABLE: i32 = 8;
    match error.kind() {
        // A script whose interpreter is gone fails like a missing file.
        std::io::ErrorKind::NotFound if binary.is_file() => {
            "Claude Code could not start: the program that runs it (such as node) is missing"
                .to_string()
        }
        std::io::ErrorKind::NotFound => {
            "Claude Code is no longer where ZLO found it: install it again, then restart ZLO"
                .to_string()
        }
        std::io::ErrorKind::PermissionDenied => {
            "Claude Code could not start: this computer does not allow it to run".to_string()
        }
        _ if cfg!(unix) && error.raw_os_error() == Some(NOT_EXECUTABLE) => {
            "Claude Code could not start: it is not built for this computer. Install it again"
                .to_string()
        }
        kind => format!("Claude Code could not start: {kind}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reason_is_one_line_without_paths_ids_or_bodies() {
        for (text, shown) in [
            (
                r#"API Error: 400 {"type":"error","error":{"type":"invalid_request_error","message":"prompt is too long: 210000 tokens"},"request_id":"req_011CiXsTgeR3"}"#,
                Some("Claude Code: API Error: 400 prompt is too long: 210000 tokens"),
            ),
            (
                "Settings in /home/ada/.claude/settings.json are invalid\n(request req_011CiXsTgeR3, session 5513404b-e0ac-4ad2-ba37-1dc8a597d749)",
                Some("Claude Code: Settings in a file are invalid (request [id] session [id]"),
            ),
            (
                "Claude Opus is not available with this plan and/or region.",
                Some("Claude Opus is not available with this plan and/or region."),
            ),
            ("  ", None),
        ] {
            assert_eq!(said(text).as_deref(), shown);
        }
        let key = format!("Bad key sk-ant-api03-{}", "a1B2".repeat(20));
        assert!(
            !said(&key).unwrap().contains("a1B2a1B2"),
            "{:?}",
            said(&key)
        );
    }

    #[test]
    fn a_launcher_out_of_usage_is_told_from_other_failed_starts() {
        let now = 1_798_000_000_000;
        let refused = |rest: &str| format!("claude-rotate: refusing to launch: {rest}");
        assert_eq!(
            failed_start(
                &refused(
                    "usage limit reached on all accounts (resets at 2027-01-01T00:00:00Z, resets 2026-12-31T00:00:00Z)"
                ),
                now
            ),
            Some(FailedStart::OverQuota(Some(1_798_675_200_000)))
        );
        assert_eq!(
            failed_start(&refused("quota exhausted"), now),
            Some(FailedStart::OverQuota(None))
        );
        assert_eq!(
            failed_start(&refused("quota exceeded, re-login needed"), now),
            None
        );
        assert_eq!(failed_start("hook: rate limit exceeded", now), None);
    }
}
