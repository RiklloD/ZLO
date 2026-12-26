//! Turns what an agent wrote into the one file that is compiled, and refuses
//! cheaply what could never be a script.

use ironclaw_host_api::script::{MAX_SCRIPT_SOURCE_BYTES, ScriptDiagnostic, ScriptError};

use crate::scan::{Token, TokenKind, tokens};
use crate::sdk;

/// The namespace the runner calls `run()` in.
const NAMESPACE: &str = "script";

/// Where the lines of a script are inside the file that is compiled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LineMap {
    /// Lines the wrapper put in front.
    pub(crate) before: u32,
    /// Lines of the script itself, at least one.
    pub(crate) lines: u32,
}

impl LineMap {
    /// The line in the script, for a line of the compiled file. What the
    /// compiler finds behind the script's end (a missing `}`) is said of its
    /// last line; what it finds in front of it has no line.
    pub(crate) fn line(&self, compiled: u32) -> Option<u32> {
        compiled
            .checked_sub(self.before)
            .filter(|line| *line > 0)
            .map(|line| line.min(self.lines))
    }
}

/// A script as the compiler gets it.
#[derive(Debug, Clone)]
pub(crate) struct Prepared {
    pub(crate) text: String,
    pub(crate) lines: LineMap,
}

pub(crate) fn prepare(source: &str) -> Result<Prepared, ScriptError> {
    if source.trim().is_empty() {
        return Err(invalid("the script is empty"));
    }
    if source.len() > MAX_SCRIPT_SOURCE_BYTES {
        return Err(invalid(format!(
            "the script has {} bytes; {MAX_SCRIPT_SOURCE_BYTES} is the most",
            source.len()
        )));
    }
    if source.contains('\0') {
        return Err(invalid("the script contains a NUL byte"));
    }
    // One kind of line end, so that lines are counted alike everywhere.
    let source = source.replace("\r\n", "\n").replace('\r', "\n");
    let tokens = tokens(&source);
    refuse_steps_out(&tokens)?;
    let lines = u32::try_from(source.lines().count())
        .unwrap_or(u32::MAX)
        .max(1);
    if !is_full_file(&tokens) {
        refuse_stray_brace(&tokens)?;
        let (head, tail) = (sdk::WRAP_HEAD, sdk::WRAP_TAIL);
        // A script may end in a comment, which must not swallow the tail.
        let gap = if source.ends_with('\n') || tail.starts_with('\n') {
            ""
        } else {
            "\n"
        };
        return Ok(Prepared {
            lines: LineMap {
                before: line_breaks(head),
                lines,
            },
            text: format!("{head}{source}{gap}{tail}"),
        });
    }
    let has_namespace = tokens.iter().any(|token| token.is_word("namespace"));
    let (before, text) = if has_namespace {
        (0, source)
    } else {
        (1, format!("namespace {NAMESPACE}\n{source}"))
    };
    Ok(Prepared {
        text,
        lines: LineMap { before, lines },
    })
}

fn invalid(reason: impl Into<String>) -> ScriptError {
    ScriptError::Invalid {
        reason: reason.into(),
    }
}

fn line_breaks(text: &str) -> u32 {
    u32::try_from(text.matches('\n').count()).unwrap_or(u32::MAX)
}

/// Whether the source brings its own `fn run(`, outside every brace.
fn is_full_file(tokens: &[Token<'_>]) -> bool {
    let mut depth = 0i64;
    for (index, token) in tokens.iter().enumerate() {
        if token.in_string {
            continue;
        }
        match token.kind {
            TokenKind::Mark(b'{') => depth += 1,
            TokenKind::Mark(b'}') => depth -= 1,
            TokenKind::Word("fn")
                if depth == 0
                    && next(tokens, index, 1).is_some_and(|name| name.is_word("run"))
                    && next(tokens, index, 2).is_some_and(|mark| mark.is_mark(b'(')) =>
            {
                return true;
            }
            _ => {}
        }
    }
    false
}

/// A body that closes more braces than it opens would end the function it is
/// put into and go on beside it.
fn refuse_stray_brace(tokens: &[Token<'_>]) -> Result<(), ScriptError> {
    let mut depth = 0i64;
    for token in tokens.iter().filter(|token| !token.in_string) {
        if token.is_mark(b'{') {
            depth += 1;
        } else if token.is_mark(b'}') {
            depth -= 1;
        }
        if depth < 0 {
            return Err(ScriptError::DoesNotCompile {
                diagnostics: vec![ScriptDiagnostic {
                    line: Some(token.line),
                    column: None,
                    code: "stray_brace".to_string(),
                    message: "this `}` closes nothing".to_string(),
                    hint: Some("remove it, or add the `{` that is missing before it".to_string()),
                }],
            });
        }
    }
    Ok(())
}

fn next<'t, 'a>(tokens: &'t [Token<'a>], index: usize, by: usize) -> Option<&'t Token<'a>> {
    tokens.get(index + by)
}

/// What only a program that wants out of the box would write. The packages'
/// `caps: []` refuse it as well; this says so sooner and in plainer words.
fn refuse_steps_out(tokens: &[Token<'_>]) -> Result<(), ScriptError> {
    for (index, token) in tokens.iter().enumerate() {
        let after = |by: usize| next(tokens, index, by);
        let refused = match token.kind {
            TokenKind::Word("fn") if after(1).is_some_and(|name| name.is_word("main")) => {
                "a script has no `fn main`: write the statements, or `fn run()` with functions beside it"
            }
            TokenKind::Word("extern") => "a script cannot call C (`extern`)",
            TokenKind::Mark(b'@')
                if after(1).is_some_and(|name| name.is_word("export") || name.is_word("c_fn")) =>
            {
                "a script cannot export functions to C (`@export`, `@c_fn`)"
            }
            TokenKind::Word("std")
                if after(1).is_some_and(|dot| dot.is_mark(b'.'))
                    && after(2).is_some_and(|name| {
                        ["Unsafe", "os", "rt", "ffi"]
                            .iter()
                            .any(|word| name.is_word(word))
                    }) =>
            {
                "a script cannot use `std.Unsafe`, `std.os`, `std.rt` or `std.ffi`: what it does goes through `zlo`"
            }
            TokenKind::Word("provide") if provides_host(tokens, index + 1) => {
                "a script cannot provide host access (`provide { std... }`): what it does goes through `zlo`"
            }
            TokenKind::Word("namespace") if !names_script(tokens, index + 1) => {
                "a script lives in `namespace script`: remove the `namespace` line"
            }
            _ => continue,
        };
        return Err(invalid(format!("line {}: {refused}", token.line)));
    }
    Ok(())
}

/// Whether the `{ ... }` at `open` names a layer of `std` or of the runner.
fn provides_host(tokens: &[Token<'_>], open: usize) -> bool {
    if !tokens.get(open).is_some_and(|token| token.is_mark(b'{')) {
        return false;
    }
    let mut depth = 0i64;
    for (index, token) in tokens.iter().enumerate().skip(open) {
        if token.is_mark(b'{') {
            depth += 1;
        } else if token.is_mark(b'}') {
            depth -= 1;
            if depth == 0 {
                return false;
            }
        } else if (token.is_word("std") || token.is_word("runner"))
            && next(tokens, index, 1).is_some_and(|dot| dot.is_mark(b'.'))
        {
            return true;
        }
    }
    false
}

fn names_script(tokens: &[Token<'_>], name: usize) -> bool {
    tokens
        .get(name)
        .is_some_and(|token| token.is_word(NAMESPACE))
        && !tokens.get(name + 1).is_some_and(|dot| dot.is_mark(b'.'))
}
