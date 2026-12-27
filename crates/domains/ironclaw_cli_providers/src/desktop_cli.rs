//! The desktop is driven only through ZLO's computer use route.
//!
//! A CLI agent with a shell can reach a computer use engine around ZLO: a
//! globally installed `cua-driver` binary, or the skill that teaches the
//! agent to call it (seen live: a scheduled Claude run loaded the user's
//! `cua-driver` skill and clicked through Bash). That side door skips
//! everything the route enforces: read or act approvals, read-only threads,
//! the no-acting rule for runs nobody watches, the trace and the viewer.
//! So a shell command naming one of the engines' programs, and a skill named
//! after one, are refused with a reason that points at the route.
//!
//! This closes the obvious route, not every one: a shell can still drive
//! the screen by other means (AppleScript, xdotool). Those stay under the
//! CLI's ordinary per-call approval.

/// Programs that drive the desktop for a computer use engine.
const ENGINE_PROGRAMS: &[&str] = &[
    "cua-driver",
    "cua-driver-mcp",
    "open-computer-use",
    "open-computer-use-mcp",
];

/// What the model reads when its side door is refused.
pub(crate) const SIDE_DOOR_REASON: &str = "Refused: the desktop is driven only through ZLO's \
computer use tools (the `computer_use_*` MCP tools; search your tools for `computer_use` if \
they are not loaded), never a computer use engine run from the shell or a skill. Those tools apply this thread's approvals and read-only \
setting, and show the person what you do. Use them instead.";

/// The one engine program that may be run from a shell to read, never act.
const READ_ONLY_PROGRAM: &str = "cua-driver";

/// What `cua-driver` may be run for from a shell: reading its version or
/// health, which touches no window. Anything else drives the screen.
const READ_ONLY_INVOCATIONS: &[&str] = &["--version", "doctor", "status"];

/// True when `command` runs one of the engines' programs to act: a word
/// whose file name is one, unless that invocation is exactly `cua-driver`
/// plus one read-only subcommand (`--version`, `doctor`, `status`).
/// Redirections (`2>&1`, `>/dev/null`, `</dev/null`, `&>log`) are removed
/// with their targets wherever they sit, so they neither hide the program
/// nor smuggle arguments past the check; an engine argument that expands
/// (`$`, `${IFS}`) is refused, since what it becomes is unknown.
pub(crate) fn shell_runs_engine(command: &str) -> bool {
    shell_segments(command).iter().any(|words| {
        words.iter().enumerate().any(|(at, word)| {
            let name = program_name(word);
            ENGINE_PROGRAMS.contains(&name.as_str()) && !reads_only(&name, &words[at + 1..])
        })
    })
}

/// The program a word names: its file name, without the extension Windows
/// lets a shell leave out.
fn program_name(word: &str) -> String {
    let name = word.rsplit(['/', '\\']).next().unwrap_or(word); // silent-ok: `rsplit` always yields a piece
    let lower = name.to_ascii_lowercase();
    [".exe", ".cmd", ".bat", ".ps1"]
        .iter()
        .find_map(|ext| lower.strip_suffix(ext))
        .unwrap_or(&lower) // silent-ok: no such extension: the name as it is
        .to_string()
}

/// A read: the program is `cua-driver` and its only argument is one
/// read-only subcommand.
fn reads_only(program: &str, rest: &[String]) -> bool {
    program == READ_ONLY_PROGRAM
        && matches!(rest, [only] if READ_ONLY_INVOCATIONS.contains(&only.as_str()))
}

/// The command's simple commands, each as its words with every redirection
/// (operator, file descriptor and target) removed. Splits on `;`, `|`, `&`,
/// `(`, `)`, backticks and newlines, even quoted (a refusal errs toward
/// splitting); quotes, braces and `=` only separate words, and inside quotes
/// `<` and `>` are text. A `$` stays inside its word.
fn shell_segments(command: &str) -> Vec<Vec<String>> {
    let chars: Vec<char> = command.chars().collect();
    let mut segments = Vec::new();
    let mut words: Vec<String> = Vec::new();
    let mut word = String::new();
    // The next word names a redirection's target and is dropped.
    let mut target_pending = false;
    // Inside quotes `<` and `>` are argument text, not redirections.
    let mut quote: Option<char> = None;
    let mut at = 0;

    while at < chars.len() {
        let c = chars[at];
        if c == '\'' || c == '"' {
            match quote {
                Some(open) if open == c => quote = None,
                None => quote = Some(c),
                Some(_) => {}
            }
        }
        let redirect_start = quote.is_none()
            && (c == '>' || c == '<' || (c == '&' && chars.get(at + 1) == Some(&'>')));
        if redirect_start {
            // A word of digits right before the operator is its file
            // descriptor (`2>`), not an argument.
            if !word.is_empty() && word.bytes().all(|b| b.is_ascii_digit()) && !target_pending {
                word.clear();
            } else {
                finish_word(&mut word, &mut words, &mut target_pending);
            }
            if c == '&' {
                at += 1;
            }
            // The operator: `>`, `>>`, `>|`, `<`, `<<`, `<<<`, `<>`.
            while at < chars.len() && matches!(chars[at], '>' | '<' | '|') {
                at += 1;
            }
            // `>&N`, `<&N`, `>&-`: the target is this file descriptor.
            if chars.get(at) == Some(&'&') {
                at += 1;
                while at < chars.len() && (chars[at].is_ascii_digit() || chars[at] == '-') {
                    at += 1;
                }
                // `>&file` (a word, not a descriptor) still names a target.
                target_pending = chars
                    .get(at)
                    .is_some_and(|c| !c.is_whitespace() && !";&|()`\n".contains(*c));
            } else {
                target_pending = true;
            }
            continue;
        }
        if ";&|()`\n".contains(c) {
            finish_word(&mut word, &mut words, &mut target_pending);
            target_pending = false;
            if !words.is_empty() {
                segments.push(std::mem::take(&mut words));
            }
        } else if c.is_whitespace() || "'\"{}=".contains(c) {
            finish_word(&mut word, &mut words, &mut target_pending);
        } else {
            word.push(c);
        }
        at += 1;
    }
    finish_word(&mut word, &mut words, &mut target_pending);
    if !words.is_empty() {
        segments.push(words);
    }
    segments
}

/// Ends the word being read: kept as an argument, or dropped when it names
/// a redirection's target.
fn finish_word(word: &mut String, words: &mut Vec<String>, target_pending: &mut bool) {
    if word.is_empty() {
        return;
    }
    if *target_pending {
        *target_pending = false;
        word.clear();
    } else {
        words.push(std::mem::take(word));
    }
}

/// The skills named after the engines' programs: never listed to a CLI
/// (`claude/skills.rs`), since loading one is refused.
pub(crate) fn engine_skills() -> &'static [&'static str] {
    ENGINE_PROGRAMS
}

/// True when a skill call loads an engine's skill (`cua-driver`, or a
/// plugin's `plugin:cua-driver`).
pub(crate) fn skill_is_engine(skill: &str) -> bool {
    let name = skill.rsplit(':').next().unwrap_or(skill).trim();
    ENGINE_PROGRAMS.contains(&name)
}

/// Claude's tool call by name and input: `Bash` running an engine program,
/// or `Skill` loading an engine's skill.
pub(crate) fn claude_side_door(tool: &str, input: &serde_json::Value) -> bool {
    match tool {
        "Bash" => input["command"].as_str().is_some_and(shell_runs_engine),
        "Skill" => input["skill"].as_str().is_some_and(skill_is_engine),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_shell_command_running_an_engine_program_is_a_side_door() {
        for command in [
            "cua-driver list_windows",
            "cua-driver --version; cua-driver list_windows 2>&1 | grep -i whatsapp",
            "cd /tmp && cua-driver click '{\"pid\":1}'",
            "T=$(cua-driver get_window_state '{}' | jq -r .x); echo $T",
            "/Users/x/.local/bin/cua-driver click '{}'",
            "~/.zlo/plugins/computer-use/engines/e/cua-driver-mcp",
            r"C:\Users\x\.zlo\plugins\cua-driver.exe click",
            "& CUA-Driver.exe click",
            "open-computer-use call click",
            "cua-driver status click",
            "cua-driver doctor --fix",
            "cua-driver",
            // A redirection first, or between the arguments, hides nothing.
            ">/dev/null cua-driver click '{\"x\":1}'",
            "2>/dev/null cua-driver call click",
            "</dev/null cua-driver type_text hi",
            "&>/dev/null cua-driver click '{}'",
            "cua-driver doctor >/dev/null --fix",
            "cua-driver doctor 2>&1 --fix",
            "cua-driver doctor>/dev/null --fix",
            "cua-driver doctor \">\" --fix",
            // An argument that expands is not known to only read.
            "cua-driver doctor${IFS}--fix",
            "cua-driver $CMD",
            "cua-driver status$X",
            // Only `cua-driver` may read from a shell.
            "open-computer-use --version",
            "cua-driver-mcp status",
            "open-computer-use-mcp doctor",
        ] {
            assert!(shell_runs_engine(command), "{command}");
        }
    }

    /// Reading the engine's version or health touches no window: allowed,
    /// alone or redirected, as long as no acting call rides along.
    #[test]
    fn a_read_only_engine_invocation_is_not_a_side_door() {
        for command in [
            "cua-driver --version",
            "cua-driver doctor",
            "cua-driver status",
            "cua-driver doctor 2>&1",
            "~/.local/bin/cua-driver status >/dev/null",
            "echo `cua-driver status`",
            "cua-driver --version && cua-driver doctor",
            "cua-driver doctor >> ~/cua-driver.log 2>&1",
            "</dev/null cua-driver status",
            "cua-driver status &>/dev/null",
        ] {
            assert!(!shell_runs_engine(command), "{command}");
        }
    }

    #[test]
    fn a_shell_command_only_mentioning_an_engine_is_not() {
        for command in [
            "ls ~/Library/Caches/cua-driver/",
            "cat ~/Library/Caches/cua-driver/cua-driver.sock",
            "rg -n cua-driver-like src",
            "cargo test -p ironclaw_computer_use",
            "git log --oneline",
        ] {
            assert!(!shell_runs_engine(command), "{command}");
        }
    }

    #[test]
    fn claude_bash_and_skill_calls_are_checked_and_other_tools_are_not() {
        assert!(claude_side_door(
            "Bash",
            &json!({"command": "cua-driver click '{}'"})
        ));
        assert!(claude_side_door("Skill", &json!({"skill": "cua-driver"})));
        assert!(claude_side_door(
            "Skill",
            &json!({"skill": "cua:cua-driver"})
        ));
        assert!(!claude_side_door(
            "Skill",
            &json!({"skill": "frontend-design"})
        ));
        assert!(!claude_side_door("Bash", &json!({"command": "ls"})));
        assert!(!claude_side_door(
            "Read",
            &json!({"file_path": "/bin/cua-driver"})
        ));
        assert!(!claude_side_door("Bash", &json!({})));
    }

    /// The reason names the tools the model can find, not a server name
    /// it would look for in vain (the bridge's server is not called zlo).
    #[test]
    fn the_refusal_points_at_tools_the_model_can_find() {
        assert!(SIDE_DOOR_REASON.contains("`computer_use_*`"));
        assert!(!SIDE_DOOR_REASON.contains("zlo MCP server"));
    }
}
