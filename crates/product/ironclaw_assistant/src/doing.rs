//! What a working agent is doing at this moment, in the few words its moon
//! in Mission Control carries: "Running cargo test", "Reading flow.rs",
//! "Writing to you"; and how far it is, by the steps it set itself. ZLO's
//! own agents are read from the reply as it is
//! published, coding agents from their live turn ([`follow_cli_turns`]);
//! both are told to the [`MissionHintBus`], which keeps them in memory only.

use std::collections::HashMap;
use std::sync::Arc;

use ironclaw_cli_providers::bridge::{CliBridge, LiveEvent, ToolState};
use ironclaw_extension_contracts::reply::{ReplyActivity, ReplyActivityState, ReplyDocument};
use ironclaw_host_api::agent_plan::AgentPlan;
use ironclaw_host_api::ids::{TenantId, ThreadId, UserId};
use ironclaw_orchestrator::store::Store;
use ironclaw_product_contracts::mission::{MissionHintKind, WorkPlan};
use tokio::sync::broadcast::error::RecvError;

use crate::inbox_hints::InboxHintBus;
use crate::mission_hints::{AgentCall, AgentCallKind, MissionHintBus};

mod command;
mod plan;

pub(crate) use plan::work_plan;

const THINKING: &str = "Thinking";
const WRITING: &str = "Writing to you";
const WORKING: &str = "Working";
/// Threads whose owner is remembered; past it the list starts anew.
const OWNERS_KEPT: usize = 512;

/// What the agent behind `document` is doing; `None` where the document does
/// not say (between two steps, waiting, done), so the last words stand.
pub(crate) fn of_reply(document: &ReplyDocument) -> Option<String> {
    if document.phase.is_terminal() || document.attention.is_some() || document.answer.finalized {
        return None;
    }
    let running = document
        .activities
        .iter()
        .rev()
        .find(|a| matches!(a.state, ReplyActivityState::Started));
    if let Some(activity) = running {
        let detail = activity.detail.as_ref().map(|d| d.as_str());
        return Some(with_tool(activity.title.as_str(), detail));
    }
    if !document.answer.text.as_str().trim().is_empty() {
        return Some(WRITING.into());
    }
    document.reasoning_open.then(|| THINKING.into())
}

/// The calls the agent behind `document` made this turn, in order: quick ones
/// are over before a reply tells of them. A plan that says something new is a
/// change like any other. None once the turn is over.
pub(crate) fn calls_of_reply(document: &ReplyDocument) -> Vec<AgentCall> {
    if document.phase.is_terminal() || document.answer.finalized {
        return Vec::new();
    }
    let mut calls = Vec::new();
    let mut steps = None;
    for activity in &document.activities {
        let (id, title) = (activity.id.as_str(), activity.title.as_str());
        let detail = activity.detail.as_ref().map(|d| d.as_str());
        if let Some(plan) = plan_of_activity(activity) {
            if steps.as_ref() != Some(&plan.entries) {
                calls.push(AgentCall {
                    id: id.to_string(),
                    kind: AgentCallKind::Changes,
                });
            }
            steps = Some(plan.entries);
        } else if let Some(call) = call_of(id, title, detail) {
            calls.push(call);
        }
    }
    calls
}

/// The plan `activity` set; `None` for anything else, and for one cut short.
fn plan_of_activity(activity: &ReplyActivity) -> Option<AgentPlan> {
    let set = matches!(activity.state, ReplyActivityState::Completed)
        && matches!(Tool::of(activity.title.as_str()).kind(), Kind::Plan);
    // Another tool's `todo` list is not ours to read.
    let made = activity.output_preview.as_ref().filter(|_| set)?;
    serde_json::from_str(made.as_str()).ok()
}

/// The call as what tells an agent in circles; `None` for one that says too
/// little of itself (a file read in parts is no repeat, nor is a tool that
/// does not say what about) or waits for something on purpose.
fn call_of(id: &str, name: &str, about: Option<&str>) -> Option<AgentCall> {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let kind = match Tool::of(name).kind() {
        Kind::Write | Kind::Edit => AgentCallKind::Changes,
        Kind::Command | Kind::Find | Kind::Web | Kind::Page => {
            let about = about.filter(|about| !about.trim().is_empty())?;
            if ["sleep ", "watch ", "wait "]
                .iter()
                .any(|w| about.contains(w))
            {
                return None;
            }
            let mut hash = DefaultHasher::new();
            (name, about).hash(&mut hash);
            AgentCallKind::Asks(hash.finish())
        }
        _ => return None,
    };
    let id = id.to_string();
    Some(AgentCall { id, kind })
}

/// The plan the agent behind `document` works by: its latest. One too long
/// to be kept whole in a reply is none: half a list would say it is done.
pub(crate) fn plan_of_reply(document: &ReplyDocument) -> Option<WorkPlan> {
    if document.phase.is_terminal() || document.answer.finalized {
        return None;
    }
    let made = document.activities.iter().rev().find(|a| {
        matches!(a.state, ReplyActivityState::Completed)
            && matches!(Tool::of(a.title.as_str()).kind(), Kind::Plan)
    })?;
    work_plan(&plan_of_activity(made)?)
}

/// A tool call in words. `about` is what it is about: a command, a path, a
/// query, or ZLO's own `label: value` lines.
pub(crate) fn with_tool(name: &str, about: Option<&str>) -> String {
    let tool = Tool::of(name);
    let said = |label: &str| about.and_then(|about| field(about, label));
    let one = |doing: &str, what: Option<String>, else_: &str| match what {
        Some(what) => format!("{doing} {what}"),
        None => else_.to_string(),
    };
    match tool.kind() {
        Kind::Command => command::in_words(&whole_command(about)),
        Kind::Write => one("Writing", said("path").map(file_name), "Writing a file"),
        Kind::Edit => one("Editing", said("path").map(file_name), "Editing a file"),
        Kind::Read => one("Reading", said("path").map(file_name), "Reading a file"),
        Kind::List => one(
            "Looking through",
            said("path").map(file_name),
            "Looking through files",
        ),
        Kind::Find => one(
            "Looking for",
            said("pattern").filter(|p| is_plain(p)),
            "Looking through files",
        ),
        Kind::Web => one("Searching the web for", said("query"), "Searching the web"),
        Kind::Page => one("Reading", said("url").map(host), "Reading a web page"),
        Kind::Plan => "Planning its steps".into(),
        Kind::Hand => "Handing over a task".into(),
        Kind::Look => "Looking for a tool".into(),
        Kind::Ask => "Asking you something".into(),
        Kind::Skill => "Reading a skill".into(),
        Kind::Recall => "Looking in its memory".into(),
        Kind::Remember => "Writing to its memory".into(),
        Kind::Browser => "Using the browser".into(),
        Kind::Computer => "Using the computer".into(),
        Kind::Picture => "Making a picture".into(),
        Kind::Other => match tool.from.map(proper_name) {
            Some(from) => format!("Using {from}"),
            None => WORKING.into(),
        },
    }
}

#[derive(Clone, Copy)]
enum Kind {
    Command,
    Write,
    Edit,
    Read,
    List,
    Find,
    Web,
    Page,
    Plan,
    Hand,
    Look,
    Ask,
    Skill,
    Recall,
    Remember,
    Browser,
    Computer,
    Picture,
    Other,
}

/// A tool's name taken apart: `mcp__notes__find`, `cli.mcp.notes.find` and
/// `notes.find` are all the `find` of what is called Notes.
struct Tool {
    from: Option<String>,
    words: Vec<String>,
}

impl Tool {
    fn of(name: &str) -> Self {
        let name = name.to_lowercase().replace("__", ".");
        let mut parts: Vec<&str> = name.split('.').filter(|p| !p.is_empty()).collect();
        while parts.len() > 1 && matches!(parts[0], "cli" | "builtin" | "ironclaw" | "mcp" | "zlo")
        {
            parts.remove(0);
        }
        let from = (parts.len() > 1).then(|| parts[0].to_string());
        let words = parts.last().map_or(Vec::new(), |last| {
            let words = last.split(|c: char| !c.is_ascii_alphanumeric());
            words
                .filter(|w| !w.is_empty())
                .map(str::to_string)
                .collect()
        });
        Self { from, words }
    }

    fn kind(&self) -> Kind {
        let has = |list: &[&str]| self.words.iter().any(|w| list.contains(&w.as_str()));
        let from = self.from.as_deref().unwrap_or_default();
        if from == "memory" {
            return match has(&["write", "delete", "add", "save"]) {
                true => Kind::Remember,
                false => Kind::Recall,
            };
        }
        if from.contains("browser") || from.contains("playwright") || has(&["browser"]) {
            return Kind::Browser;
        }
        if from.contains("cua") || from.contains("computer") || has(&["computer", "screenshot"]) {
            return Kind::Computer;
        }
        let web = from.starts_with("web");
        if has(&["websearch"]) || (has(&["search"]) && (has(&["web"]) || web)) {
            return Kind::Web;
        }
        if has(&["webfetch", "fetch", "http"]) || (web && has(&["get"])) {
            return Kind::Page;
        }
        if !from.is_empty() {
            return Kind::Other;
        }
        // The narrower names first: `todo_write` writes no file, and
        // `tool_search` looks through none.
        match () {
            () if has(&["todo", "todowrite", "plan"]) => Kind::Plan,
            () if has(&["delegate", "task", "agent", "subagent", "spawn"]) => Kind::Hand,
            () if has(&["tool", "toolsearch", "capability", "capabilities"]) => Kind::Look,
            () if has(&["ask", "askuserquestion", "question"]) => Kind::Ask,
            () if has(&["skill", "skills"]) => Kind::Skill,
            () if has(&["image", "imagegen"]) && has(&["generate", "gen", "create", "edit"]) => {
                Kind::Picture
            }
            () if has(&["bash", "shell", "exec", "command", "terminal", "run"]) => Kind::Command,
            () if has(&["write", "create"]) => Kind::Write,
            () if has(&["edit", "multiedit", "notebookedit", "patch", "replace"]) => Kind::Edit,
            () if has(&["list", "ls", "dir"]) => Kind::List,
            () if has(&["grep", "glob", "find", "search"]) => Kind::Find,
            () if has(&["read", "view", "cat", "open"]) => Kind::Read,
            () => Kind::Other,
        }
    }
}

/// The value of `label` in ZLO's `label: value` lines, or a coding agent's
/// subject, which is only the value. What was withheld is not said.
fn field(about: &str, label: &str) -> Option<String> {
    let line = about
        .lines()
        .find_map(|line| line.strip_prefix(label)?.strip_prefix(": "));
    let labelled = ["command", "path", "pattern", "query", "url", "method"]
        .iter()
        .any(|label| about.starts_with(&format!("{label}: ")));
    let value = match line {
        Some(value) => value,
        None if labelled => return None,
        None => about.lines().find(|line| !line.trim().is_empty())?,
    };
    let value = value.trim();
    let withheld = value.to_lowercase().contains("[redacted");
    (!value.is_empty() && !withheld).then(|| value.to_string())
}

/// All of a command, which may run over several lines. What was withheld in
/// it does not hide what it is for.
fn whole_command(about: Option<&str>) -> String {
    let about = about.unwrap_or_default();
    let labelled = about.strip_prefix("command: ");
    let labelled = labelled.or_else(|| Some(about.split_once("\ncommand: ")?.1));
    labelled.unwrap_or(about).to_string()
}

/// A search somebody would say aloud, not a pattern.
fn is_plain(pattern: &str) -> bool {
    pattern
        .chars()
        .all(|c| c.is_alphanumeric() || " -_'&".contains(c))
}

fn file_name(path: String) -> String {
    let last = path.trim_end_matches('/').rsplit(['/', '\\']).next();
    match last {
        Some(last) if !last.is_empty() => last.to_string(),
        _ => path,
    }
}

fn host(url: String) -> String {
    let rest = url.split_once("://").map_or(url.as_str(), |(_, rest)| rest);
    let host = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    host.strip_prefix("www.").unwrap_or(host).to_string()
}

/// "field_notes" → "Field Notes".
fn proper_name(id: String) -> String {
    let words = id.split(['_', '-', ' ']).filter(|w| !w.is_empty());
    let words = words.map(|word| {
        let mut chars = word.chars();
        let first = chars.next().into_iter().flat_map(char::to_uppercase);
        first.chain(chars).collect::<String>()
    });
    words.collect::<Vec<_>>().join(" ")
}

/// What the lists of work have to say anew when `event` happens: that a turn
/// began, or that somebody is asked for a word (or no longer). How one ended
/// comes from the engine, once that is written down.
fn news(event: &LiveEvent) -> Option<MissionHintKind> {
    match event {
        LiveEvent::Started { .. } => Some(MissionHintKind::Structure),
        LiveEvent::GateOpened { .. }
        | LiveEvent::GateClosed { .. }
        | LiveEvent::QuestionOpened { .. }
        | LiveEvent::QuestionClosed { .. } => Some(MissionHintKind::Attention),
        _ => None,
    }
}

/// Tell `hints` and `inbox` what the coding agents behind `bridge` are doing,
/// for as long as the bridge lives.
pub(crate) fn follow_cli_turns(
    bridge: &CliBridge,
    store: Store,
    hints: Arc<MissionHintBus>,
    inbox: Arc<InboxHintBus>,
) {
    let mut events = bridge.subscribe();
    tokio::spawn(async move {
        let mut owners: HashMap<ThreadId, (TenantId, UserId)> = HashMap::new();
        loop {
            let event = match events.recv().await {
                Ok(event) => event,
                // Only what it does now matters; what was missed is over.
                Err(RecvError::Lagged(_)) => continue,
                Err(RecvError::Closed) => return,
            };
            if let LiveEvent::Ended { thread, .. } = &event {
                hints.clear_live_verb(thread.as_str());
                continue;
            }
            let thread = event.thread();
            let news = news(&event);
            // A call is told of even where its words are the same as before:
            // that it is made again is what counts.
            let held = hints.live_verb(thread.as_str()).map(|(held, _)| held);
            let call = call_of_event(&event);
            let words =
                of_event(&event).filter(|words| call.is_some() || held.as_ref() != Some(words));
            let plan = match &event {
                LiveEvent::Plan { plan, .. } => Some(work_plan(plan)),
                _ => None,
            };
            if news.is_none() && words.is_none() && plan.is_none() && held.is_none() {
                continue;
            }
            if !owners.contains_key(thread) {
                let scope = match store.thread(thread).await {
                    Ok(Some(record)) => record.scope,
                    Ok(None) => continue,
                    Err(error) => {
                        tracing::debug!(%error, "whose turn this is could not be read");
                        continue;
                    }
                };
                if owners.len() >= OWNERS_KEPT {
                    owners.clear();
                }
                owners.insert(thread.clone(), (scope.tenant_id, scope.user_id));
            }
            let Some((tenant, user)) = owners.get(thread) else {
                continue;
            };
            let id = thread.as_str().to_string();
            match words {
                Some(words) => {
                    let (tenant, user) = (tenant.clone(), Some(user.clone()));
                    let calls = call.as_slice();
                    hints.notify_doing(tenant, user, id.clone(), Some(&words), calls);
                }
                // Each word of an answer is a sign of life.
                None => hints.heard(tenant, Some(user), &id),
            }
            if let Some(plan) = plan {
                hints.notify_plan(tenant.clone(), Some(user.clone()), id.clone(), plan);
            }
            if let Some(kind) = news {
                hints.notify_kind(tenant.clone(), Some(user.clone()), kind, Some(id.clone()));
                inbox.notify(tenant.clone(), Some(user.clone()), Some(id));
            }
        }
    });
}

fn of_event(event: &LiveEvent) -> Option<String> {
    Some(match event {
        LiveEvent::Started { .. } | LiveEvent::Thinking { .. } => THINKING.into(),
        LiveEvent::Text { .. } => WRITING.into(),
        LiveEvent::Tool { tool, .. } if tool.state == ToolState::Running => {
            with_tool(&tool.tool_name, tool.subject.as_deref())
        }
        LiveEvent::GateOpened { .. } => "Waiting for approval".into(),
        LiveEvent::QuestionOpened { .. } => "Waiting for your answer".into(),
        LiveEvent::GateClosed { .. } | LiveEvent::QuestionClosed { .. } => WORKING.into(),
        _ => return None,
    })
}

fn call_of_event(event: &LiveEvent) -> Option<AgentCall> {
    match event {
        LiveEvent::Tool { tool, .. } if tool.state == ToolState::Running => {
            call_of(&tool.invocation, &tool.tool_name, tool.subject.as_deref())
        }
        _ => None,
    }
}

#[cfg(test)]
#[path = "doing_tests.rs"]
mod tests;
