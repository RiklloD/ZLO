//! A small reader of Blood's tokens: enough to tell code from strings and
//! comments. It follows the compiler's own lexer (`"..."`, `"""` blocks, raw
//! `r#"..."#`, byte and C strings, characters, `//` comments, and code inside
//! `${...}`), and never fails: what it cannot make sense of is the compiler's
//! to refuse.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TokenKind<'a> {
    /// A name, a keyword or a number.
    Word(&'a str),
    Mark(u8),
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Token<'a> {
    pub(crate) kind: TokenKind<'a>,
    /// 1-based.
    pub(crate) line: u32,
    /// Inside a string's `${...}`.
    pub(crate) in_string: bool,
}

impl Token<'_> {
    pub(crate) fn is_word(&self, word: &str) -> bool {
        self.kind == TokenKind::Word(word)
    }

    pub(crate) fn is_mark(&self, mark: u8) -> bool {
        self.kind == TokenKind::Mark(mark)
    }
}

enum Mode {
    Code,
    /// `${...}` with this many braces open inside it.
    Hole {
        braces: u32,
    },
    Text {
        block: bool,
        holes: bool,
    },
}

pub(crate) fn tokens(source: &str) -> Vec<Token<'_>> {
    let bytes = source.as_bytes();
    let at = |index: usize| bytes.get(index).copied().unwrap_or(0);
    let mut out = Vec::new();
    let mut modes = vec![Mode::Code];
    let mut line = 1u32;
    let mut i = 0usize;
    while i < bytes.len() {
        let byte = bytes[i];
        if byte == b'\n' {
            line = line.saturating_add(1);
            i += 1;
            continue;
        }
        if let Some(Mode::Text { block, holes }) = modes.last() {
            let (block, holes) = (*block, *holes);
            match byte {
                // An escaped line break still counts as a line.
                b'\\' if at(i + 1) != b'\n' => i += 2,
                b'"' if !block => {
                    modes.pop();
                    i += 1;
                }
                b'"' if at(i + 1) == b'"' && at(i + 2) == b'"' => {
                    modes.pop();
                    i += 3;
                }
                b'$' if holes && at(i + 1) == b'$' => i += 2,
                b'$' if holes && at(i + 1) == b'{' => {
                    modes.push(Mode::Hole { braces: 0 });
                    i += 2;
                }
                _ => i += 1,
            }
            continue;
        }
        let in_string = modes.len() > 1;
        match byte {
            b'/' if at(i + 1) == b'/' => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'"' => {
                let block = at(i + 1) == b'"' && at(i + 2) == b'"';
                modes.push(Mode::Text { block, holes: true });
                i += if block { 3 } else { 1 };
            }
            b'\'' => i = after_character(bytes, i),
            b'r' if raw_string(bytes, i).is_some() => {
                let end = raw_string(bytes, i).unwrap_or(bytes.len());
                line = line.saturating_add(count_lines(&bytes[i..end]));
                i = end;
            }
            b'b' | b'c' if at(i + 1) == b'"' => {
                modes.push(Mode::Text {
                    block: false,
                    holes: false,
                });
                i += 2;
            }
            _ if is_word_byte(byte) => {
                let start = i;
                while i < bytes.len() && is_word_byte(bytes[i]) {
                    i += 1;
                }
                // `r#name` is `name` written so that it is no keyword.
                if &bytes[start..i] == b"r" && at(i) == b'#' && is_word_byte(at(i + 1)) {
                    i += 1;
                    let name = i;
                    while i < bytes.len() && is_word_byte(bytes[i]) {
                        i += 1;
                    }
                    push_word(&mut out, source, name..i, line, in_string);
                } else {
                    push_word(&mut out, source, start..i, line, in_string);
                }
            }
            _ if byte.is_ascii_whitespace() => i += 1,
            _ => {
                let mut closes_hole = false;
                if let Some(Mode::Hole { braces }) = modes.last_mut() {
                    match (byte, *braces) {
                        (b'{', _) => *braces += 1,
                        (b'}', 0) => closes_hole = true,
                        (b'}', _) => *braces -= 1,
                        _ => {}
                    }
                }
                if closes_hole {
                    modes.pop();
                    i += 1;
                    continue;
                }
                out.push(Token {
                    kind: TokenKind::Mark(byte),
                    line,
                    in_string,
                });
                i += 1;
            }
        }
    }
    out
}

fn push_word<'a>(
    out: &mut Vec<Token<'a>>,
    source: &'a str,
    range: std::ops::Range<usize>,
    line: u32,
    in_string: bool,
) {
    // Word bytes are ASCII, so both ends are character boundaries.
    if let Some(word) = source.get(range) {
        out.push(Token {
            kind: TokenKind::Word(word),
            line,
            in_string,
        });
    }
}

fn is_word_byte(byte: u8) -> bool {
    byte == b'_' || byte.is_ascii_alphanumeric()
}

fn count_lines(bytes: &[u8]) -> u32 {
    let lines = bytes.iter().filter(|byte| **byte == b'\n').count();
    u32::try_from(lines).unwrap_or(u32::MAX)
}

/// The end of the character literal that starts at `start`; when it is none,
/// the byte after the quote.
fn after_character(bytes: &[u8], start: usize) -> usize {
    let from = start + 1;
    let mut end = if bytes.get(from) == Some(&b'\\') {
        from + 2
    } else {
        from + 1
    };
    // The longest is `'\u{10FFFF}'`; one character takes at most four bytes.
    while end < bytes.len() && end <= start + 12 {
        match bytes[end] {
            b'\'' => return end + 1,
            b'\n' => break,
            _ => end += 1,
        }
    }
    from
}

/// The end of the raw string (`r"..."`, `r#"..."#`) that starts at `start`,
/// or `None` when none does.
fn raw_string(bytes: &[u8], start: usize) -> Option<usize> {
    let mut quote = start + 1;
    while bytes.get(quote) == Some(&b'#') {
        quote += 1;
    }
    if bytes.get(quote) != Some(&b'"') {
        return None;
    }
    let hashes = quote - start - 1;
    let mut i = quote + 1;
    while i < bytes.len() {
        if bytes[i] == b'"'
            && bytes
                .get(i + 1..i + 1 + hashes)
                .is_some_and(|tail| tail.iter().all(|byte| *byte == b'#'))
        {
            return Some(i + 1 + hashes);
        }
        i += 1;
    }
    Some(bytes.len())
}
