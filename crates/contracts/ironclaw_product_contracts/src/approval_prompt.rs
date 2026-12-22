//! The store-free half of approval-prompt rendering.
//!
//! Three pure pieces every approval-prompt reader needs and none of which
//! requires the approval *store*: the gate-ref parse, the lookup scope, and the
//! projection of an [`ApprovalRequest`] onto the redacted
//! [`ApprovalPromptContextView`] the wire carries.
//!
//! **Why here.** Every input and output is `ironclaw_host_api` vocabulary plus
//! this crate's own view family, and there are two consumers that must not
//! import one another: `ironclaw_assistant`'s projection layer and
//! `ironclaw_extension_host`'s `ApprovalPromptContextSource` implementation
//! (`crate::prompt_source`). Before WS2.5 the extension host reached *up* into
//! `ironclaw_assistant::projection::approval_prompt_context_view` for exactly
//! this, and product carried the projection twice — once in `approval_prompt.rs`
//! and again in `projection/turn_events.rs`. One definition, here.
//!
//! Never here: the store read itself. `ApprovalRequestStorePort` lives in
//! `ironclaw_approvals` (kernel) and a contracts crate may not name it — which
//! is the boundary that decides the split: whoever holds the store does the
//! `get` and calls these three.

use ironclaw_host_api::action::{Action, NetworkMethod, NetworkScheme};
use ironclaw_host_api::approval::ApprovalRequest;
use ironclaw_host_api::ids::{ApprovalRequestId, InvocationId, UserId};
use ironclaw_host_api::resource::ResourceScope;
use ironclaw_host_api::turn::{TurnGateRef, TurnScope};
use serde::{Deserialize, Serialize};

use crate::outbound::{
    ApprovalPromptActionView, ApprovalPromptContextView, ApprovalPromptDestinationView,
    ApprovalPromptDetailView, ApprovalPromptScopeView,
};

/// The gate-ref prefix every approval gate carries.
pub const APPROVAL_GATE_PREFIX: &str = "gate:approval-";

/// Whether a raw gate-ref string names an approval gate.
pub fn is_approval_gate_ref(gate_ref: &str) -> bool {
    gate_ref.starts_with(APPROVAL_GATE_PREFIX)
}

/// The approval request behind an approval gate ref, or `None` when the ref is
/// not an approval ref or its id does not parse.
///
/// Deliberately `Option`, not `Result`: this crate has no approval-rejection
/// vocabulary, and both prompt readers already discard the reason. Callers that
/// need a typed rejection wrap it — `ironclaw_assistant`'s
/// `approval_request_id_from_gate_ref` does exactly that.
pub fn approval_request_id_from_gate_ref(gate_ref: &TurnGateRef) -> Option<ApprovalRequestId> {
    let value = gate_ref.as_str().strip_prefix(APPROVAL_GATE_PREFIX)?;
    ApprovalRequestId::parse(value).ok()
}

/// The resource scope an approval-prompt lookup reads under.
///
/// An approval-prompt lookup reads under the run's user — the same identity the
/// approval-interaction resolve scope uses (`ApprovalInteractionScope::from_turn`);
/// the equivalence of the two is pinned in `ironclaw_assistant`
/// (`approval_prompt_lookup_scope_matches_the_interaction_scope_projection`).
pub fn approval_prompt_lookup_scope(
    turn_scope: &TurnScope,
    owner_user_id: &UserId,
) -> ResourceScope {
    ResourceScope {
        tenant_id: turn_scope.tenant_id.clone(),
        // The run's user, matching the approval-interaction resolve scope and
        // the raise store so a run finds its own gate. The caller supplies it
        // resolved via the acting-user ladder; owner == actor since the
        // ephemeral-per-ping remodel.
        user_id: owner_user_id.clone(),
        agent_id: turn_scope.agent_id.clone(),
        project_id: turn_scope.project_id.clone(),
        mission_id: None,
        thread_id: Some(turn_scope.thread_id.clone()),
        invocation_id: InvocationId::new(),
    }
}

/// What an approval asks the person: the question, and exactly what a yes
/// lets through. One wording for every surface that asks it (the thread, the
/// overview, a notification), whoever runs the agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalAsk {
    /// "Run this command?"
    pub question: String,
    /// The command, the file, the address: display-redacted by whoever read
    /// it from the call. `None`: the call has nothing to show.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exactly: Option<String>,
}

impl ApprovalAsk {
    /// Characters of [`Self::in_brief`]: one line wherever it is read.
    const BRIEF_MAX_CHARS: usize = 120;

    /// The ask for one call of `tool`: a capability id (`builtin.shell`) or
    /// a CLI's own tool name (`Bash`, `mcp__tracker__create_issue`).
    pub fn of_tool(tool: &str, exactly: Option<String>) -> Self {
        let exactly = exactly.filter(|e| !e.trim().is_empty());
        let shown = exactly.is_some();
        let (from, name) = tool_words(tool);
        let question = match name.as_str() {
            "shell" | "bash" | "exec" | "exec command" | "run command" | "local shell" if shown => {
                "Run this command?".to_string()
            }
            "write file" | "write" | "edit" | "multiedit" | "multi edit" | "notebookedit"
            | "apply patch" | "file change"
                if shown =>
            {
                "Change this file?".to_string()
            }
            "read file" | "read" if shown => "Read this file?".to_string(),
            "webfetch" | "web fetch" | "http" | "fetch" if shown => {
                "Open this address?".to_string()
            }
            "t3 delegate" | "spawn subagent" if shown => "Hand this task to a helper?".to_string(),
            "t3 thread" if shown => "Send this to another thread?".to_string(),
            "t3 schedule" | "trigger create" if shown => "Put this on a schedule?".to_string(),
            "t3 delegate" | "spawn subagent" => "Hand a task to a helper?".to_string(),
            "t3 thread" => "Write to another thread?".to_string(),
            "t3 schedule" | "trigger create" => "Make a schedule?".to_string(),
            "extension install" | "ironhub install" if shown => "Install this plugin?".to_string(),
            "extension activate" if shown => "Turn this plugin on?".to_string(),
            "extension remove" if shown => "Remove this plugin?".to_string(),
            "extension register hosted mcp" if shown => "Add this MCP server?".to_string(),
            "skill install" if shown => "Install this skill?".to_string(),
            "skill update" if shown => "Change this skill?".to_string(),
            "skill remove" if shown => "Remove this skill?".to_string(),
            "trigger remove" => "Delete a schedule?".to_string(),
            "trigger run" => "Run a schedule now?".to_string(),
            "outbound deliver" => "Send a message for you?".to_string(),
            "" => "Go ahead?".to_string(),
            name => match from {
                Some(from) => format!("Use {name} from {from}?"),
                None => format!("Use {name}?"),
            },
        };
        Self { question, exactly }
    }

    /// The ask behind a stored approval request. What the call would do is in
    /// its reason, under a label the kernel's display hint wrote
    /// ("Command:", "File:", "Address:").
    pub fn for_request(request: &ApprovalRequest) -> Self {
        if let Action::Network {
            target,
            method,
            estimated_bytes: _,
        } = request.action.as_ref()
            && let Some(to) = network_destination(method, target.scheme, &target.host, target.port)
        {
            return Self::of_tool("http", Some(to.label));
        }
        let (label, exactly) = request
            .reason
            .split_once("\n\n")
            .and_then(|(_, hint)| hint.split_once(":\n"))
            .map_or(("", None), |(label, exactly)| {
                (label, Some(exactly.trim().to_string()))
            });
        let tool = match request.action.as_ref() {
            Action::Dispatch { capability, .. } | Action::SpawnCapability { capability, .. } => {
                capability.as_str()
            }
            _ => "",
        };
        let mut ask = Self::of_tool(tool, exactly);
        // "Task on Studio": it goes to another computer.
        if let Some((_, on)) = label.split_once(" on ") {
            ask.question = match ask.question.strip_suffix(" a helper?") {
                Some(hand) => format!("{hand} {on}?"),
                None => format!("{} on {on}?", ask.question.trim_end_matches('?')),
            };
        }
        ask
    }

    /// Question and answer in one line: "Run git push", "Change notes.md",
    /// "Hand this task to Studio: Compare the rents".
    pub fn in_brief(&self) -> String {
        let first = self.exactly.as_deref().and_then(|e| e.lines().next());
        let (Some(first), Some((verb, what))) = (first, self.question.split_once(" this ")) else {
            return self.question.clone();
        };
        let line = if what.contains(' ') {
            format!("{}: {}", self.question.trim_end_matches('?'), first.trim())
        } else {
            format!("{verb} {}", first.trim())
        };
        match line.char_indices().nth(Self::BRIEF_MAX_CHARS) {
            Some((at, _)) => format!("{}\u{2026}", line[..at].trim_end()),
            None => line,
        }
    }
}

/// The name people know a sign-in's service by: `github` is GitHub.
pub fn service_name(provider: &str) -> String {
    match provider {
        "github" => return "GitHub".into(),
        "nearai" => return "NEAR AI".into(),
        _ => {}
    }
    let words = provider.replace(['_', '-'], " ");
    let mut letters = words.trim().chars();
    letters.next().map_or(words.clone(), |first| {
        first.to_uppercase().chain(letters).collect()
    })
}

/// A tool's name in words, and who it is from when that is not ZLO or the
/// CLI itself: `tracker.create_issue` is ("tracker", "create issue").
fn tool_words(tool: &str) -> (Option<String>, String) {
    let words = |s: &str| s.replace(['_', '-'], " ").trim().to_lowercase();
    if let Some((from, name)) = tool.strip_prefix("mcp__").and_then(|t| t.split_once("__")) {
        return (Some(words(from)), words(name));
    }
    match tool.split_once('.') {
        Some(("builtin" | "ironclaw", name)) => {
            (None, words(name.rsplit('.').next().unwrap_or(name)))
        }
        Some((from, name)) => (
            Some(words(from)),
            words(name.rsplit('.').next().unwrap_or(name)),
        ),
        None => (None, words(tool)),
    }
}

pub fn approval_prompt_context_for_request(
    request: &ApprovalRequest,
) -> Option<ApprovalPromptContextView> {
    let (tool_name, action, destination, details) =
        approval_action_context(request.action.as_ref())?;
    ApprovalPromptContextView::new(
        tool_name,
        action,
        ApprovalPromptScopeView::new(
            approval_scope_label(request),
            request.reusable_scope.is_some(),
        )
        .ok()?,
        non_empty_string(&request.reason),
        destination,
        details,
    )
    .ok()
}

fn approval_action_context(
    action: &Action,
) -> Option<(
    String,
    ApprovalPromptActionView,
    Option<ApprovalPromptDestinationView>,
    Vec<ApprovalPromptDetailView>,
)> {
    match action {
        Action::Dispatch {
            capability,
            estimated_resources,
        } => {
            let mut details = vec![detail("Capability", capability.as_str())?];
            if let Some(bytes) = estimated_resources.network_egress_bytes {
                details.push(detail("Estimated network egress", format_bytes(bytes))?);
            }
            Some((
                capability.as_str().to_string(),
                ApprovalPromptActionView::new("Run tool", None).ok()?,
                None,
                details,
            ))
        }
        Action::SpawnCapability {
            capability,
            estimated_resources,
        } => {
            let mut details = vec![detail("Capability", capability.as_str())?];
            if let Some(process_count) = estimated_resources.process_count {
                details.push(detail("Processes", process_count.to_string())?);
            }
            Some((
                capability.as_str().to_string(),
                ApprovalPromptActionView::new("Start tool", None).ok()?,
                None,
                details,
            ))
        }
        Action::Network {
            target,
            method,
            estimated_bytes,
        } => {
            let destination =
                network_destination(method, target.scheme, &target.host, target.port)?;
            let mut details = vec![detail("Method", method_label(method))?];
            if let Some(bytes) = estimated_bytes {
                details.push(detail("Estimated transfer", format_bytes(*bytes))?);
            }
            Some((
                "builtin.http".to_string(),
                ApprovalPromptActionView::new("Network request", Some(*method)).ok()?,
                Some(destination),
                details,
            ))
        }
        _ => None,
    }
}

fn approval_scope_label(request: &ApprovalRequest) -> &'static str {
    if request.reusable_scope.is_some() {
        "Reusable grant"
    } else {
        "This request only"
    }
}

fn network_destination(
    method: &NetworkMethod,
    scheme: NetworkScheme,
    host: &str,
    port: Option<u16>,
) -> Option<ApprovalPromptDestinationView> {
    let scheme = match scheme {
        NetworkScheme::Http => "http",
        NetworkScheme::Https => "https",
    };
    let authority = match port {
        Some(port) => format!("{host}:{port}"),
        None => host.to_string(),
    };
    let url = format!("{scheme}://{authority}");
    ApprovalPromptDestinationView::new(
        format!("{} {url}", method_label(method)),
        Some(url),
        Some(host.to_string()),
    )
    .ok()
}

fn detail(label: impl Into<String>, value: impl Into<String>) -> Option<ApprovalPromptDetailView> {
    ApprovalPromptDetailView::new(label, value).ok()
}

fn method_label(method: &NetworkMethod) -> String {
    method.to_string().to_ascii_uppercase()
}

fn format_bytes(bytes: u64) -> String {
    format!("{bytes} bytes")
}

fn non_empty_string(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::{ApprovalAsk, service_name};

    /// A card said "Approval required" and asked to "resolve this gate":
    /// nobody could tell what they were agreeing to.
    #[test]
    fn an_approval_asks_in_words_and_shows_what_it_lets_through() {
        let ask = |tool: &str, exactly: Option<&str>| {
            let ask = ApprovalAsk::of_tool(tool, exactly.map(str::to_string));
            (ask.question.clone(), ask.in_brief())
        };
        for (tool, exactly, question, brief) in [
            (
                "builtin.shell",
                Some("git push"),
                "Run this command?",
                "Run git push",
            ),
            ("Bash", Some("ls\nrm x"), "Run this command?", "Run ls"),
            (
                "builtin.write_file",
                Some("notes.md"),
                "Change this file?",
                "Change notes.md",
            ),
            (
                "WebFetch",
                Some("https://zlo.ch"),
                "Open this address?",
                "Open https://zlo.ch",
            ),
            ("builtin.shell", None, "Use shell?", "Use shell?"),
            (
                "builtin.t3_delegate",
                None,
                "Hand a task to a helper?",
                "Hand a task to a helper?",
            ),
            (
                "builtin.t3_delegate",
                Some("Compare the rents\n\nRead both lists."),
                "Hand this task to a helper?",
                "Hand this task to a helper: Compare the rents",
            ),
            (
                "builtin.extension_install",
                Some("notion"),
                "Install this plugin?",
                "Install notion",
            ),
            (
                "tracker.create_issue",
                None,
                "Use create issue from tracker?",
                "Use create issue from tracker?",
            ),
            (
                "mcp__yab-browser__open_tab",
                Some("{}"),
                "Use open tab from yab browser?",
                "Use open tab from yab browser?",
            ),
        ] {
            assert_eq!(
                ask(tool, exactly),
                (question.into(), brief.into()),
                "{tool}"
            );
        }
        for (id, name) in [
            ("github", "GitHub"),
            ("notion", "Notion"),
            ("my_crm", "My crm"),
        ] {
            assert_eq!(service_name(id), name);
        }
        let long = ApprovalAsk::of_tool("Bash", Some("é".repeat(400)));
        assert!(long.in_brief().chars().count() <= 121);
    }

    #[test]
    fn work_for_another_computer_names_it() {
        let asked = |tool: &str, hint: &str| {
            let request = serde_json::json!({
                "id": uuid::Uuid::new_v4(), "correlation_id": uuid::Uuid::new_v4(),
                "requested_by": {"type": "user", "id": "u"},
                "action": {"type": "dispatch", "capability": tool, "estimated_resources": {}},
                "reason": format!("asked\n\n{hint}"), "reusable_scope": null
            });
            ApprovalAsk::for_request(&serde_json::from_value(request).expect("a request"))
        };
        let there = asked("builtin.t3_delegate", "Task on Studio:\nCompare the rents");
        assert_eq!(there.question, "Hand this task to Studio?");
        assert_eq!(
            there.in_brief(),
            "Hand this task to Studio: Compare the rents"
        );
        let sent = asked("builtin.t3_thread", "Message on Studio:\nGo on.");
        assert_eq!(sent.question, "Send this to another thread on Studio?");
        let here = asked("builtin.shell", "Command:\nls on x");
        assert_eq!(here.question, "Run this command?");
    }
}
