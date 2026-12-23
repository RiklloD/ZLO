//! ZLO's own tools as Settings > Permissions names them: what each is and
//! what it does, for a person. The gateway's descriptions are written for
//! the model that calls them.

/// A tool's name and its line, by its id without `builtin.`/`ironclaw.`.
const WORDS: &[(&str, &str, &str)] = &[
    // Files and documents.
    (
        "read_file",
        "Read files",
        "Open a file, a document or a spreadsheet.",
    ),
    (
        "write_file",
        "Write files",
        "Make a file, or replace what is in one.",
    ),
    ("list_dir", "List folders", "See what a folder holds."),
    ("glob", "Find files", "Find files by their name."),
    ("grep", "Search in files", "Find words inside files."),
    ("apply_patch", "Edit files", "Change parts of a file."),
    (
        "document_edit",
        "Edit documents",
        "Change Word, Excel and PowerPoint files, tracked changes too.",
    ),
    (
        "html_to_pdf",
        "Make PDFs",
        "Turn a page it wrote into a PDF.",
    ),
    (
        "attach_workspace_file_to_reply",
        "Attach files",
        "Put a file from its folder on its answer.",
    ),
    (
        "shell",
        "Run commands",
        "Run a command in a terminal on this computer.",
    ),
    // The web.
    (
        "http",
        "Open addresses",
        "Ask a web address for what it has.",
    ),
    (
        "http.save",
        "Download files",
        "Save what a web address has as a file.",
    ),
    // Small things.
    ("echo", "Echo", "Say something back. For trying things out."),
    (
        "time",
        "Time and dates",
        "Tell the time, and reckon with dates.",
    ),
    (
        "json",
        "Work with data",
        "Look things up and count in structured data.",
    ),
    (
        "plan_update",
        "Show its plan",
        "Keep a checklist you can watch.",
    ),
    (
        "ask_user",
        "Ask you",
        "Put a question before you, with its options, and wait for your answer.",
    ),
    // Helpers, threads and computers.
    (
        "spawn_subagent",
        "Start a helper",
        "Have a helper do part of the work.",
    ),
    (
        "t3_capabilities",
        "See who can help",
        "See which agents, models and computers can take over work.",
    ),
    (
        "t3_delegate",
        "Hand over a task",
        "Hand a task to a helper, here or on another computer.",
    ),
    (
        "t3_task",
        "Follow handed-over tasks",
        "Follow the tasks it handed over, stop them, and take in their changes.",
    ),
    (
        "t3_thread",
        "Work with other threads",
        "Read, message, fork, merge and move your other threads.",
    ),
    (
        "t3_queue",
        "Queue messages",
        "Line up messages for a thread that is still working.",
    ),
    (
        "t3_schedule",
        "Schedules",
        "Make, change, run and delete schedules and webhooks.",
    ),
    (
        "t3_files",
        "Files on other computers",
        "Copy files between this computer and your others.",
    ),
    (
        "t3_request_secret",
        "Ask for a secret",
        "Ask you for a password or key in a private card.",
    ),
    (
        "t3_environment_link",
        "Link a computer",
        "Ask you to link another computer.",
    ),
    ("project_create", "Start a project", "Start a new project."),
    // Schedules.
    (
        "trigger_create",
        "Make a schedule",
        "Have something done at set times.",
    ),
    ("trigger_list", "See schedules", "List what is scheduled."),
    (
        "trigger_status",
        "Look at a run",
        "See how a scheduled run went.",
    ),
    (
        "trigger_remove",
        "Delete a schedule",
        "Take a schedule away for good.",
    ),
    (
        "trigger_pause",
        "Pause a schedule",
        "Keep a schedule, but stop it for now.",
    ),
    (
        "trigger_resume",
        "Resume a schedule",
        "Let a paused schedule run again.",
    ),
    (
        "trigger_run",
        "Run a schedule now",
        "Start a schedule without waiting for its time.",
    ),
    // Skills and plugins.
    ("skill_list", "See skills", "List the skills it has."),
    (
        "skill_activate",
        "Use a skill",
        "Load a skill's instructions and tools into the thread.",
    ),
    (
        "skill_install",
        "Install skills",
        "Add a skill from a file, an address or GitHub.",
    ),
    (
        "skill_update",
        "Change skills",
        "Change a skill you installed.",
    ),
    (
        "skill_remove",
        "Remove skills",
        "Take away a skill you installed.",
    ),
    (
        "skill_auto_activate_set",
        "Let a skill start itself",
        "Say whether a skill turns on when a message fits it.",
    ),
    (
        "skill_auto_activate_learned_set",
        "Let learned skills start",
        "Say whether skills it learned turn on by themselves.",
    ),
    (
        "extension_search",
        "Find plugins",
        "Search the plugins ZLO can install.",
    ),
    (
        "extension_install",
        "Install plugins",
        "Add a plugin to ZLO.",
    ),
    (
        "extension_activate",
        "Turn plugins on",
        "Start a plugin that is installed.",
    ),
    ("extension_remove", "Remove plugins", "Take a plugin away."),
    (
        "extension_register_hosted_mcp",
        "Add an MCP server",
        "Connect a server of tools by its address.",
    ),
    (
        "ironhub_search",
        "Search IronHub",
        "Look through IronHub's tools and skills.",
    ),
    (
        "ironhub_info",
        "Look at IronHub",
        "Read about one tool or skill on IronHub.",
    ),
    (
        "ironhub_install",
        "Install from IronHub",
        "Add a tool or skill from IronHub.",
    ),
    // Messages.
    (
        "outbound_deliver",
        "Send messages",
        "Send something to a channel you connected.",
    ),
    (
        "notification_channels_set",
        "Choose where to tell you",
        "Set where ZLO tells you about work in the background.",
    ),
    // Memory.
    ("memory.read", "Read its memory", "Open a note it keeps."),
    (
        "memory.write",
        "Write its memory",
        "Add to or change the notes it keeps.",
    ),
    (
        "memory.search",
        "Search its memory",
        "Find something in its notes.",
    ),
    (
        "memory.tree",
        "List its memory",
        "See which notes there are.",
    ),
    (
        "memory.profile_set",
        "Remember about you",
        "Keep a fact about you, such as your timezone.",
    ),
    // ZLO itself.
    (
        "operator_config_set_auto_approve",
        "Change approvals",
        "Say whether tools run without asking you.",
    ),
    (
        "operator_config_set_tool_permission",
        "Change a permission",
        "Say what one tool may do.",
    ),
    (
        "admin_configuration_replace",
        "Change a plugin's setup",
        "Replace what a plugin needs to run, for everyone here.",
    ),
    // Trace Commons.
    (
        "trace_commons.onboard",
        "Join Trace Commons",
        "Sign this ZLO up with an invite you were given.",
    ),
    (
        "trace_commons.status",
        "Trace Commons status",
        "See whether you take part, and how.",
    ),
    (
        "trace_commons.credits",
        "Trace Commons credits",
        "See your credits.",
    ),
    (
        "trace_commons.profile_token",
        "Trace Commons profile key",
        "Make a short-lived key to manage your profile there.",
    ),
    (
        "trace_commons.profile_set",
        "Trace Commons profile",
        "Make or change your public profile there.",
    ),
    (
        "trace_commons.account_login_link",
        "Trace Commons sign-in",
        "Make a link you can sign in with once.",
    ),
];

/// The name and line of ZLO's own tool `id`; `None` for a plugin's.
pub(super) fn of(id: &str) -> Option<(&'static str, &'static str)> {
    let own = id
        .strip_prefix("builtin.")
        .or_else(|| id.strip_prefix("ironclaw."))?;
    WORDS
        .iter()
        .find(|(tool, ..)| *tool == own)
        .map(|(_, name, line)| (*name, *line))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A card holds one name and two short lines, and no tool's inner words.
    #[test]
    fn every_tool_is_told_briefly_and_once() {
        for (at, (tool, name, line)) in WORDS.iter().enumerate() {
            assert!(WORDS[..at].iter().all(|(t, ..)| t != tool), "{tool} twice");
            assert!(name.len() <= 26 && line.len() <= 76, "{tool} is long");
            for word in ["Reborn", "scoped", "caller", "extension", "durable"] {
                assert!(!line.contains(word), "{tool} says {word}");
            }
        }
        assert_eq!(
            of("ironclaw.memory.read").map(|w| w.0),
            Some("Read its memory")
        );
        assert_eq!(of("github.get_repo"), None);
    }
}
