//! The approval of a program (`zlo_script`, and a `t3_schedule` that carries
//! a script): the person approves what they can read, so the card shows the
//! whole program with what it may use, and nothing runs without it.
//!
//! The gate is held where the call arrives, on ZLO's own MCP route, and not at
//! each CLI's ask: Codex accepts the route's calls without asking, and
//! Antigravity asks with a tool's name alone. On the route every CLI's call is
//! asked about once, with the very arguments that then run. Reading (`guide`,
//! `tools`, `check`) asks nobody.
//!
//! `zlo_game` stands here for the same reasons: it starts what a game's folder
//! names, and steers and changes the game. What only looks asks nobody, and the
//! first call that runs a command of the folder carries that command
//! (`ironclaw_game`), so the card shows it whole.

use ironclaw_host_api::script::MAX_SCRIPT_SOURCE_BYTES;
use ironclaw_product_contracts::games::{GAME_TOOL, GameAction};
use serde_json::{Value, json};

use crate::bridge::{CliBridge, PLAIN_DECLINE, SessionGrant, ToolDecision};

pub(crate) const SCRIPT_TOOL: &str = "zlo_script";
const SCHEDULE_TOOL: &str = "t3_schedule";
/// `zlo_script` actions that run nothing.
const READING_ACTIONS: [&str; 3] = ["guide", "tools", "check"];
/// What the card shows of the data beside a program (its input, the
/// schedule's other fields); what is cut is said.
const BESIDE_MAX_CHARS: usize = 4_000;

/// `tool` is the route's `name`, bare or under the prefix a CLI gives it.
fn is_tool(tool: &str, name: &str) -> bool {
    tool == name
        || tool
            .strip_suffix(name)
            .is_some_and(|prefix| prefix.ends_with("__"))
}

fn given(input: &Value, field: &str) -> bool {
    input.get(field).is_some_and(|value| !value.is_null())
}

/// Whether the call of the route's tool `name` is asked about here: one that
/// carries a program, or acts on a game.
pub(crate) fn asked_here(name: &str, arguments: &Value) -> bool {
    let looks = || GameAction::named(arguments).is_some_and(GameAction::reads_only);
    carries_program(name, arguments) || name == GAME_TOOL && !looks()
}

/// Whether the route's tool `name` called with `arguments` would run or store
/// a program, or change what a stored one may reach or is given.
pub(crate) fn carries_program(name: &str, arguments: &Value) -> bool {
    match name {
        SCRIPT_TOOL => match arguments.get("action") {
            None | Some(Value::Null) => true,
            Some(action) => !action
                .as_str()
                .is_some_and(|action| READING_ACTIONS.contains(&action)),
        },
        SCHEDULE_TOOL => ["script", "uses", "input"]
            .iter()
            .any(|field| given(arguments, field)),
        _ => false,
    }
}

/// The program in a call, if it has one.
fn program<'a>(tool: &str, input: &'a Value) -> Option<&'a str> {
    let field = if is_tool(tool, SCRIPT_TOOL) {
        "code"
    } else if is_tool(tool, SCHEDULE_TOOL) {
        "script"
    } else {
        return None;
    };
    input.get(field)?.as_str()
}

/// Characters that make text read in another order than it runs.
fn reorders(c: char) -> bool {
    matches!(c, '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
}

fn one_line(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_control() || reorders(c) {
                ' '
            } else {
                c
            }
        })
        .collect()
}

fn pretty(value: &Value) -> String {
    let text = match serde_json::to_string_pretty(value) {
        Ok(text) => text,
        Err(_) => value.to_string(), // silent-ok: the same document on one line
    };
    let more = text.chars().count().saturating_sub(BESIDE_MAX_CHARS);
    if more == 0 {
        return text;
    }
    let shown: String = text.chars().take(BESIDE_MAX_CHARS).collect();
    format!("{shown}… ({more} more characters)")
}

/// Text whose characters stand in the order in which they run.
fn in_order(text: &str) -> String {
    text.chars()
        .map(|c| if reorders(c) { '\u{FFFD}' } else { c })
        .collect()
}

/// What the card shows of a call on a game: the command it runs, whole and
/// first, then what else is asked.
fn game_body(input: &Value) -> Option<String> {
    let mut rest = input.as_object()?.clone();
    let command = rest.remove("command");
    let mut parts = Vec::new();
    if let Some(command) = command.as_ref().and_then(Value::as_str) {
        parts.push(in_order(command));
    }
    parts.push(in_order(&pretty(&Value::Object(rest))));
    Some(parts.join("\n\n"))
}

/// What the card shows of a call that carries a program, before redaction:
/// what it may use, the program whole, and what it is given. `None`: any other
/// call.
pub(crate) fn body(tool: &str, input: &Value) -> Option<String> {
    if is_tool(tool, GAME_TOOL) {
        return game_body(input);
    }
    let program = program(tool, input)?;
    let mut parts = Vec::new();
    match input.get("uses") {
        None | Some(Value::Null) => {}
        Some(Value::Array(uses)) => {
            let uses: Vec<String> = uses
                .iter()
                .map(|one| match one.as_str() {
                    Some(text) => one_line(text),
                    None => one_line(&one.to_string()),
                })
                .collect();
            parts.push(format!("Uses: {}", uses.join(" · ")));
        }
        Some(other) => parts.push(format!("Uses: {}", one_line(&other.to_string()))),
    }
    let schedule = is_tool(tool, SCHEDULE_TOOL);
    if schedule && let Some(fields) = input.as_object() {
        let mut rest = fields.clone();
        for shown in ["script", "uses", "input"] {
            rest.remove(shown);
        }
        if !rest.is_empty() {
            parts.push(pretty(&Value::Object(rest)));
        }
    }
    parts.push(in_order(program));
    if let Some(data) = input.get("input").filter(|data| !data.is_null()) {
        parts.push(format!("Input:\n{}", pretty(data)));
    }
    Some(parts.join("\n\n"))
}

/// Ask about a call of the route that is asked about here. `Some` is why it does
/// not run: the MCP result the model reads.
pub(crate) async fn refusal(
    bridge: &CliBridge,
    grant: &SessionGrant,
    name: &str,
    arguments: &Value,
) -> Option<Value> {
    if !asked_here(name, arguments) {
        return None;
    }
    // Never asked about in part: the card shows a program whole.
    if program(name, arguments).is_some_and(|code| code.len() > MAX_SCRIPT_SOURCE_BYTES) {
        return Some(refused(
            "invalid_request",
            &format!("a script is at most {MAX_SCRIPT_SOURCE_BYTES} bytes"),
        ));
    }
    let (thread, run) = (&grant.thread_id, grant.run_id.as_str());
    if !bridge.profile_full_access(thread).await {
        // The CLI draws the row of its own call.
        let claim = bridge.claim_call(thread, run).already_drawn();
        let reason = crate::approval_reason::explicit(arguments, &["reason", "description"]);
        let (mut decision, mut receipt) = bridge
            .decide_call_receipted(thread, run, name, arguments, reason, claim)
            .await;
        // A steer that gave up waiting for this answer sends its words itself.
        if !receipt.claim() {
            decision = ToolDecision::Deny(PLAIN_DECLINE.into());
        }
        receipt.delivered(true);
        if let Some(denied) = decision.denial_message() {
            return Some(refused("not_approved", &format!("Not run. {denied}")));
        }
    }
    (!bridge.is_live(thread, run)).then(|| refused("not_approved", "Not run. The turn ended."))
}

fn refused(code: &str, message: &str) -> Value {
    let said = json!({"ok": false, "error": code, "message": message});
    json!({"content": [{"type": "text", "text": said.to_string()}], "isError": true})
}
