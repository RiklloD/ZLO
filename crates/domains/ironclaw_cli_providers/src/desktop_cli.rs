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

/// What an engine program may be run for from a shell: reading its version
/// or health, which touches no window. Anything else drives the screen.
const READ_ONLY_INVOCATIONS: &[&str] = &["--version", "doctor", "status"];

/// True when `command` runs one of the engines' programs to act: a word,
/// after splitting on whitespace and shell punctuation, whose file name is
/// one, unless that invocation only reads (`cua-driver --version`,
/// `cua-driver doctor`, `cua-driver status`, optionally redirected).
pub(crate) fn shell_runs_engine(command: &str) -> bool {
    command
        .split(|c: char| ";&|()$`\n".contains(c))
        .any(|segment| {
            // A redirection ends the argument list: what follows names a file.
            let segment = segment.split(['<', '>']).next().unwrap_or(segment);
            let words: Vec<&str> = segment
                .split(|c: char| c.is_whitespace() || "'\"{}=".contains(c))
                .filter(|word| !word.is_empty())
                .collect();
            words.iter().enumerate().any(|(at, word)| {
                let name = word.rsplit('/').next().unwrap_or(word);
                ENGINE_PROGRAMS.contains(&name) && !reads_only(&words[at + 1..])
            })
        })
}

/// The words after an engine program name only a read: one read-only
/// subcommand, then nothing but a redirection's file descriptor.
fn reads_only(rest: &[&str]) -> bool {
    match rest.split_first() {
        Some((first, after)) => {
            READ_ONLY_INVOCATIONS.contains(first)
                && after
                    .iter()
                    .all(|word| word.bytes().all(|b| b.is_ascii_digit()))
        }
        None => false,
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
            "open-computer-use call click",
            "cua-driver status click",
            "cua-driver doctor --fix",
            "cua-driver",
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
