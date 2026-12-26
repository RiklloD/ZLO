//! Just enough of Blood's grammar to say what a program spells out: words,
//! marks and string literals, without comments. It never judges a program
//! (the compiler does); what it misreads is only not found, and is then
//! refused when the program asks for it.

/// Interpolations inside interpolations are followed this deep.
const MAX_DEPTH: usize = 16;

/// A stretch of a string literal between two interpolated values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Piece {
    pub(super) text: String,
    /// An interpolated value follows directly.
    pub(super) open: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Token {
    Word(String),
    Mark(char),
    /// A string literal. The code inside its `${...}` comes after it.
    Text(Vec<Piece>),
}

pub(super) fn read_tokens(source: &str) -> Vec<Token> {
    let mut reader = Reader {
        chars: source.chars().collect(),
        at: 0,
        out: Vec::new(),
    };
    reader.code(0);
    reader.out
}

struct Reader {
    chars: Vec<char>,
    at: usize,
    out: Vec<Token>,
}

fn starts_word(c: char) -> bool {
    c.is_alphabetic() || c == '_'
}

fn in_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

impl Reader {
    fn peek(&self, ahead: usize) -> Option<char> {
        self.chars.get(self.at + ahead).copied()
    }

    /// Code to the end of the source, or (inside an interpolation) to the
    /// brace that closes it.
    fn code(&mut self, depth: usize) {
        let mut braces = 0usize;
        while let Some(c) = self.peek(0) {
            match c {
                '/' if self.peek(1) == Some('/') => {
                    while self.peek(0).is_some_and(|c| c != '\n') {
                        self.at += 1;
                    }
                }
                '"' => self.text(true, depth),
                '\'' => self.character(),
                '}' if depth > 0 && braces == 0 => {
                    self.at += 1;
                    return;
                }
                c if starts_word(c) => self.word(depth),
                c => {
                    match c {
                        '{' => braces += 1,
                        '}' => braces = braces.saturating_sub(1),
                        _ => {}
                    }
                    if !c.is_whitespace() {
                        self.out.push(Token::Mark(c));
                    }
                    self.at += 1;
                }
            }
        }
    }

    fn take_word(&mut self) -> String {
        let mut word = String::new();
        while let Some(c) = self.peek(0).filter(|c| in_word(*c)) {
            word.push(c);
            self.at += 1;
        }
        word
    }

    /// A word, or the literal its letter opens (`r"…"`, `r#"…"#`, `b"…"`).
    fn word(&mut self, depth: usize) {
        let word = self.take_word();
        if word == "b" && self.peek(0) == Some('"') {
            return self.text(false, depth);
        }
        if word == "r" || word == "br" {
            let mut hashes = 0;
            while self.peek(hashes) == Some('#') {
                hashes += 1;
            }
            if self.peek(hashes) == Some('"') {
                self.at += hashes + 1;
                return self.raw(hashes);
            }
            // `r#name`: a name that is also a keyword.
            if hashes == 1 && self.peek(1).is_some_and(starts_word) {
                self.at += 1;
                let name = self.take_word();
                self.out.push(Token::Word(name));
                return;
            }
        }
        self.out.push(Token::Word(word));
    }

    /// `'c'` or `'\n'`; a lone quote is stepped over.
    fn character(&mut self) {
        let end = if self.peek(1) == Some('\\') { 3 } else { 2 };
        self.at += if self.peek(end) == Some('\'') {
            end + 1
        } else {
            1
        };
    }

    fn raw(&mut self, hashes: usize) {
        let mut text = String::new();
        while let Some(c) = self.peek(0) {
            self.at += 1;
            if c == '"' && (0..hashes).all(|n| self.peek(n) == Some('#')) {
                self.at += hashes;
                break;
            }
            text.push(c);
        }
        self.out
            .push(Token::Text(vec![Piece { text, open: false }]));
    }

    /// A `"…"` or `"""…"""` literal, with interpolated values when `values`.
    fn text(&mut self, values: bool, depth: usize) {
        let quotes = |reader: &Self| (0..3).all(|n| reader.peek(n) == Some('"'));
        let block = quotes(self);
        self.at += if block { 3 } else { 1 };
        // The literal goes before the code inside it.
        let place = self.out.len();
        self.out.push(Token::Text(Vec::new()));
        let mut pieces = Vec::new();
        let mut text = String::new();
        while let Some(c) = self.peek(0) {
            if c == '"' && (!block || quotes(self)) {
                self.at += if block { 3 } else { 1 };
                break;
            }
            // A one-line literal ends with its line: an unclosed one never
            // swallows the rest of the program.
            if c == '\n' && !block {
                break;
            }
            self.at += 1;
            match c {
                '\\' => {
                    // Escapes that name a character by number are kept as an
                    // unknown one: an address with one is not written out.
                    text.push(match self.peek(0) {
                        Some('n') => '\n',
                        Some('t') => '\t',
                        Some('r') => '\r',
                        Some(c @ ('"' | '\\' | '\'')) => c,
                        _ => char::REPLACEMENT_CHARACTER,
                    });
                    self.at += 1;
                }
                '$' if values && self.peek(0) == Some('$') => {
                    self.at += 1;
                    text.push('$');
                }
                '$' if values && self.peek(0) == Some('{') => {
                    self.at += 1;
                    pieces.push(Piece {
                        text: std::mem::take(&mut text),
                        open: true,
                    });
                    if depth >= MAX_DEPTH {
                        // Nobody writes this: read no further.
                        self.at = self.chars.len();
                    } else {
                        self.code(depth + 1);
                    }
                }
                '$' if values && self.peek(0).is_some_and(starts_word) => {
                    pieces.push(Piece {
                        text: std::mem::take(&mut text),
                        open: true,
                    });
                    self.take_word();
                }
                c => text.push(c),
            }
        }
        pieces.push(Piece { text, open: false });
        if let Some(slot) = self.out.get_mut(place) {
            *slot = Token::Text(pieces);
        }
    }
}
