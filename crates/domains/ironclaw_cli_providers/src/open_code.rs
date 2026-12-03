//! Whether streamed Markdown stops inside code (t3code #44638).
//!
//! An agent can start a tool call while its reply is half way through a
//! fenced block or an inline code span. Cutting the text there leaves both
//! halves as broken Markdown, so the cut waits until the code closes.

/// A fence opener or closer: up to three spaces, then three or more
/// backticks or tildes. Returns the marker character and run length, and
/// the rest of the line.
fn fence(line: &str) -> Option<(char, usize, &str)> {
    let indent = line.len() - line.trim_start_matches(' ').len();
    if indent > 3 {
        return None;
    }
    let rest = &line[indent..];
    let marker = rest.chars().next().filter(|c| *c == '`' || *c == '~')?;
    let run = rest.len() - rest.trim_start_matches(marker).len();
    (run >= 3).then(|| (marker, run, &rest[run..]))
}

/// Whether `text` ends inside an unclosed code fence or inline code span.
pub(crate) fn ends_inside_code(text: &str) -> bool {
    let mut open_fence: Option<(char, usize)> = None;
    let mut inline_ticks = 0usize;
    for raw in text.split('\n') {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        if let Some((marker, run)) = open_fence {
            // A closer: the same character, at least as long, nothing after.
            if fence(line)
                .is_some_and(|(m, r, rest)| m == marker && r >= run && rest.trim().is_empty())
            {
                open_fence = None;
                inline_ticks = 0;
            }
            continue;
        }
        if let Some((marker, run, info)) = fence(line) {
            // A backtick fence's info string may not hold a backtick.
            if marker == '~' || !info.contains('`') {
                open_fence = Some((marker, run));
                inline_ticks = 0;
                continue;
            }
        }
        if line.trim().is_empty() {
            // A blank line ends a paragraph, and an unclosed span with it.
            inline_ticks = 0;
            continue;
        }
        let mut chars = line.chars().peekable();
        while let Some(c) = chars.next() {
            if inline_ticks == 0 && c == '\\' {
                chars.next();
                continue;
            }
            if c != '`' {
                continue;
            }
            let mut run = 1;
            while chars.next_if_eq(&'`').is_some() {
                run += 1;
            }
            if inline_ticks == 0 {
                inline_ticks = run;
            } else if run == inline_ticks {
                inline_ticks = 0;
            }
        }
    }
    open_fence.is_some() || inline_ticks > 0
}

#[cfg(test)]
mod tests {
    use super::ends_inside_code;

    #[test]
    fn open_and_closed_code_read_apart() {
        for open in [
            "Here:\n```rust\nfn main() {",
            "Here:\n~~~\nx",
            "````\n```\nstill inside",
            "run `cargo",
            "a ``b ` c",
            "  ```\nindented fence",
        ] {
            assert!(ends_inside_code(open), "{open:?}");
        }
        for closed in [
            "",
            "plain text",
            "```rust\nfn main() {}\n```\n",
            "~~~\nx\n~~~",
            "run `cargo test` now",
            "a ``b ` c`` d",
            "escaped \\` tick",
            "span `opened\n\nnew paragraph",
            "```\r\ncode\r\n```\r\n",
        ] {
            assert!(!ends_inside_code(closed), "{closed:?}");
        }
    }
}
