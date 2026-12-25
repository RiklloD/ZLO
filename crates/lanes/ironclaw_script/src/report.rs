//! Turns what the compiler and a dying program print into words about the
//! script, without a path of this computer in them.

use ironclaw_host_api::script::ScriptDiagnostic;

use crate::wrap::LineMap;

const MAX_DIAGNOSTICS: usize = 20;
const MAX_MESSAGE_CHARS: usize = 1_200;
const SCRIPT_FILE: &str = "script.blood";

/// The compiler's diagnostics out of what a refused build printed. In its
/// compact form each reads
///
/// ```text
/// [check] rejected unbound_name: no `y` (script.run) at script/script.blood:6:5 (expr 12)
/// 6 |     y
///   hint: rename `y`
/// ```
pub(crate) fn diagnostics(output: &str, lines: &LineMap) -> Vec<ScriptDiagnostic> {
    let mut out: Vec<ScriptDiagnostic> = Vec::new();
    let mut block: Vec<&str> = Vec::new();
    for line in output.lines() {
        if starts_diagnostic(line) {
            push_diagnostic(&mut out, &block, lines);
            block.clear();
            block.push(line);
        } else if line.starts_with("error: ") || line.starts_with("root cause: ") {
            // The footer: how many were refused.
            push_diagnostic(&mut out, &block, lines);
            block.clear();
        } else if !block.is_empty() {
            block.push(line);
        }
    }
    push_diagnostic(&mut out, &block, lines);
    out.truncate(MAX_DIAGNOSTICS);
    out
}

/// `[check] ...`: a stage of the compiler in brackets.
fn starts_diagnostic(line: &str) -> bool {
    line.strip_prefix('[')
        .and_then(|rest| rest.split_once("] "))
        .is_some_and(|(stage, _)| {
            !stage.is_empty() && stage.bytes().all(|byte| byte.is_ascii_lowercase())
        })
}

fn push_diagnostic(out: &mut Vec<ScriptDiagnostic>, block: &[&str], lines: &LineMap) {
    let Some((head, rest)) = block.split_first() else {
        return;
    };
    let head = head.split_once("] ").map_or(*head, |(_, text)| text);
    let (text, place) = split_place(head);
    let in_script = place.as_ref().filter(|place| place.file == SCRIPT_FILE);
    let line = in_script.and_then(|place| lines.line(place.line));
    let column = in_script
        .and_then(|place| place.column)
        .filter(|_| line.is_some());
    let (code, text) = split_code(text);
    // Which function it is in says nothing where the wrapper wrote it.
    let mut message = text.trim_end_matches(" (script.run)").to_string();
    if let Some(label) = place
        .as_ref()
        .map(|place| place.label)
        .filter(|label| !label.is_empty())
    {
        message.push_str(": ");
        message.push_str(label);
    }
    let hint = rest
        .iter()
        .filter_map(|line| line.trim_start().strip_prefix("hint: "))
        .map(|hint| clean(hint, lines))
        .collect::<Vec<_>>()
        .join("; ");
    let diagnostic = ScriptDiagnostic {
        line,
        column,
        code: code.to_string(),
        message: clean(&message, lines),
        hint: Some(hint).filter(|hint| !hint.is_empty()),
    };
    let known = out.iter().any(|other| {
        other.line == diagnostic.line
            && other.code == diagnostic.code
            && other.message == diagnostic.message
    });
    if !known {
        out.push(diagnostic);
    }
}

struct Place<'a> {
    /// The file's name without its folders.
    file: &'a str,
    line: u32,
    column: Option<u32>,
    /// What the compiler says behind the place.
    label: &'a str,
}

/// Takes ` at FILE:LINE:COLUMN (expr N): label` off a headline.
fn split_place(head: &str) -> (&str, Option<Place<'_>>) {
    for (index, _) in head.rmatch_indices(" at ") {
        let rest = &head[index + " at ".len()..];
        let (token, behind) = rest.split_once(' ').unwrap_or((rest, ""));
        let mut parts = token.trim_end_matches(':').split(':');
        let (Some(path), Some(Ok(line))) = (parts.next(), parts.next().map(str::parse::<u32>))
        else {
            continue;
        };
        if !path.ends_with(".blood") {
            continue;
        }
        let column = parts.next().and_then(|column| column.parse::<u32>().ok());
        let label = match behind.strip_prefix("(expr ") {
            Some(expr) => expr.split_once(')').map_or("", |(_, label)| label),
            None => behind,
        };
        let place = Place {
            file: base_name(path),
            line,
            column,
            label: label.trim_start_matches(':').trim(),
        };
        return (&head[..index], Some(place)); // safety: `index` is a match's start
    }
    (head, None)
}

/// `rejected unbound_name: no `y`` is the code and the message; other
/// headlines have no code.
fn split_code(text: &str) -> (&str, &str) {
    let Some(rest) = text.strip_prefix("rejected ") else {
        return ("", text);
    };
    let end = rest
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .unwrap_or(rest.len());
    let (code, message) = rest.split_at(end);
    let message = message.trim_start_matches(':').trim();
    (code, if message.is_empty() { code } else { message })
}

fn base_name(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

/// Text that may be shown: paths cut to their last name, places in the
/// compiled file told as lines of the script, and a bounded length.
pub(crate) fn clean(text: &str, lines: &LineMap) -> String {
    let mut out = String::with_capacity(text.len());
    let mut word = String::new();
    for c in text.trim().chars() {
        if c.is_whitespace() || matches!(c, '`' | '"' | '\'' | '(' | ')' | '[' | ']' | ',' | ';') {
            push_word(&mut out, &word, lines);
            word.clear();
            out.push(c);
        } else {
            word.push(c);
        }
    }
    push_word(&mut out, &word, lines);
    if out.chars().count() > MAX_MESSAGE_CHARS {
        out = out.chars().take(MAX_MESSAGE_CHARS).collect();
        out.push('…');
    }
    out
}

fn push_word(out: &mut String, word: &str, lines: &LineMap) {
    // `a/b` may be a division and `https://...` is an address; a path of this
    // computer starts at the root.
    let is_path = (word.starts_with('/') && word.len() > 1) || word.contains(".blood");
    if !is_path {
        out.push_str(word);
        return;
    }
    let name = base_name(word);
    let Some(place) = name
        .strip_prefix(SCRIPT_FILE)
        .and_then(|rest| rest.strip_prefix(':'))
    else {
        out.push_str(name);
        return;
    };
    let digits = place
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(place.len());
    let (number, rest) = place.split_at(digits);
    match number.parse::<u32>().ok().and_then(|line| lines.line(line)) {
        Some(line) => {
            out.push_str(&format!("line {line}{rest}"));
        }
        None => out.push_str("the script"),
    }
}

/// What a program that ended badly left on stderr: its code and its words.
pub(crate) fn last_words(stderr: &str, lines: &LineMap) -> Option<(&'static str, String)> {
    // The runtime's own lines; a program's `dbg` may stand before them.
    for (mark, code) in [("blood trap: ", "trap"), ("blood failure: ", "failed")] {
        if let Some(index) = stderr.find(mark) {
            let text: Vec<&str> = stderr[index + mark.len()..].lines().take(4).collect();
            return Some((code, clean(&text.join("\n"), lines)));
        }
    }
    None
}
