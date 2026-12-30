//! Codex hands every command to a shell (`/bin/bash -lc '…'`). A person
//! reads the command itself: the shell's path is withheld from display, and
//! the row would open with "[redacted] -lc".

/// `command` without the shell around it, when that shell runs exactly one
/// script given as one literal word; else as it is.
pub(super) fn without_shell(command: &str) -> String {
    script_of(command.trim()).unwrap_or_else(|| command.to_string())
}

fn script_of(command: &str) -> Option<String> {
    let (shell, rest) = command.split_once(char::is_whitespace)?;
    let shell = shell.rsplit('/').next()?;
    if !["bash", "sh", "zsh"].contains(&shell) {
        return None;
    }
    let (flag, script) = rest.trim_start().split_once(char::is_whitespace)?;
    if !["-c", "-lc"].contains(&flag) {
        return None;
    }
    literal_word(script.trim_start()).filter(|script| !script.trim().is_empty())
}

/// `text` as one shell word whose quotes hold nothing the outer shell would
/// expand; `None` when it is more than one word, or not literal.
fn literal_word(text: &str) -> Option<String> {
    let mut word = String::new();
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match c {
            '\'' => loop {
                match chars.next()? {
                    '\'' => break,
                    c => word.push(c),
                }
            },
            '"' => loop {
                match chars.next()? {
                    '"' => break,
                    '$' | '`' => return None,
                    '\\' => match chars.next()? {
                        c @ ('"' | '\\' | '$' | '`') => word.push(c),
                        '\n' => {}
                        c => word.extend(['\\', c]),
                    },
                    c => word.push(c),
                }
            },
            '\\' => word.push(chars.next()?),
            c if c.is_whitespace() || ";&|<>()$`*?[#~!{".contains(c) => return None,
            c => word.push(c),
        }
    }
    Some(word)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_shell_around_one_literal_script_goes() {
        for (command, shown) in [
            ("/bin/bash -lc 'ls -la && pwd'", "ls -la && pwd"),
            ("/usr/bin/zsh -lc ls", "ls"),
            // As Codex quotes a script that holds single quotes.
            (
                r#"/bin/bash -lc "rg -g '"'!target'"' \"a b\"""#,
                r#"rg -g '!target' "a b""#,
            ),
            // What the outer shell would expand, or arguments of the
            // script's own, are part of what runs.
            (r#"bash -c "echo $HOME""#, r#"bash -c "echo $HOME""#),
            ("bash -c 'echo $1' x y", "bash -c 'echo $1' x y"),
            ("bash build.sh", "bash build.sh"),
            ("cargo test", "cargo test"),
        ] {
            assert_eq!(without_shell(command), shown);
        }
    }
}
