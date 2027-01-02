//! One turn's `session/update`s, tidied before the folds read them. Pure.
//!
//! Agents name a call first and say what it does later, give the same id to
//! two calls, put output in half a dozen places and answer a permission
//! request with a bare id. Here each call is kept whole: its row starts once
//! there is something to say, a request about it carries what was said
//! before, and output, failure and status come out in one shape.

use std::collections::HashMap;

use serde_json::{Map, Value, json};

/// Titles that say no more than the kind of the call.
const GENERIC_TITLES: [&str; 20] = [
    "tool",
    "tool call",
    "terminal",
    "shell",
    "bash",
    "ran command",
    "run command",
    "execute command",
    "read",
    "read file",
    "read files",
    "edit",
    "edit file",
    "write",
    "write file",
    "changed files",
    "delete file",
    "move file",
    "search",
    "searched files",
];
const PATH_FIELDS: [&str; 7] = [
    "path",
    "file_path",
    "filePath",
    "relativePath",
    "fileName",
    "newPath",
    "oldPath",
];
/// What a call without a command or a file is about.
const ABOUT_FIELDS: [&str; 6] = ["url", "query", "pattern", "description", "prompt", "action"];
/// How many files a card or a row names.
const MAX_PATHS: usize = 5;

fn s<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// What is known of one call, from every update about it.
#[derive(Debug, Default)]
struct Call {
    /// The id its row goes by: the agent's, or a new one when it is reused.
    row: String,
    fields: Map<String, Value>,
    shown: bool,
    done: bool,
}

impl Call {
    fn field(&self, key: &str) -> &Value {
        self.fields.get(key).unwrap_or(&Value::Null)
    }

    /// Later facts win; an empty input or list says nothing new.
    fn learn(&mut self, update: &Value) {
        for key in [
            "name",
            "title",
            "kind",
            "status",
            "rawInput",
            "rawOutput",
            "locations",
            "content",
            "_meta",
        ] {
            let Some(value) = update.get(key) else {
                continue;
            };
            let empty = match value {
                Value::Null => true,
                Value::Object(map) => map.is_empty(),
                Value::Array(list) => list.is_empty(),
                _ => false,
            };
            if !empty {
                self.fields.insert(key.to_string(), value.clone());
            }
        }
    }

    fn command(&self) -> Option<String> {
        let input = self.field("rawInput");
        let words = |v: &Value| match v {
            Value::String(text) => Some(text.trim().to_string()),
            Value::Array(parts) => {
                let parts: Vec<&str> = parts.iter().filter_map(Value::as_str).collect();
                Some(parts.join(" "))
            }
            _ => None,
        };
        let command = ["command", "cmd", "commandLine", "CommandLine"]
            .iter()
            .find_map(|key| words(&input[*key]))
            .or_else(|| {
                let program = s(input, "executable")?;
                let args = words(&input["args"]).unwrap_or_default(); // silent-ok: an Option, not a Result
                Some(format!("{program} {args}").trim().to_string())
            })?;
        (!command.is_empty()).then_some(command)
    }

    fn paths(&self) -> Vec<String> {
        let mut paths: Vec<String> = Vec::new();
        let mut add = |path: Option<&str>| {
            if let Some(path) = path
                && !paths.iter().any(|p| p == path || is_same_file(p, path))
            {
                paths.push(path.to_string());
            }
        };
        let list = |key: &str| self.field(key).as_array().into_iter().flatten();
        for location in list("locations") {
            add(s(location, "path"));
        }
        for diff in list("content").filter(|c| s(c, "type") == Some("diff")) {
            add(s(diff, "path"));
        }
        for key in PATH_FIELDS {
            add(s(self.field("rawInput"), key));
        }
        paths
    }

    /// Whether it touches files, so its card and row name them. A command's
    /// location is only the folder it runs in.
    fn is_about_files(&self) -> bool {
        self.command().is_none() && self.field("kind").as_str() != Some("execute")
    }

    fn files(&self) -> Option<String> {
        if !self.is_about_files() {
            return None;
        }
        let paths = self.paths();
        let more = paths.len().saturating_sub(MAX_PATHS);
        let mut named = paths
            .into_iter()
            .take(MAX_PATHS)
            .collect::<Vec<_>>()
            .join(", ");
        if more > 0 {
            named.push_str(&format!(" and {more} more"));
        }
        (!named.is_empty()).then_some(named)
    }

    fn own_title(&self) -> Option<&str> {
        let title = self.field("title").as_str()?.trim();
        let generic = title.is_empty()
            || self.field("name").as_str() == Some(title)
            || self.field("kind").as_str() == Some(title)
            || GENERIC_TITLES.contains(&title.to_ascii_lowercase().as_str());
        (!generic).then_some(title)
    }

    /// What the call is about: its command, the agent's own line, its files,
    /// or its input. `None` while the agent has not said.
    fn subject(&self) -> Option<String> {
        let input = self.field("rawInput");
        self.command()
            .or_else(|| self.own_title().map(str::to_string))
            .or_else(|| self.files())
            .or_else(|| {
                ABOUT_FIELDS
                    .iter()
                    .find_map(|key| s(input, key))
                    .or_else(|| s(&input["questions"][0], "question"))
                    .map(str::to_string)
            })
    }

    /// The approval card's line: the agent's title, plus the command and the
    /// files it leaves out. A title is the agent's word; those are the facts.
    fn card(&self) -> String {
        let title = self.own_title().unwrap_or_default().to_string(); // silent-ok: an Option, not a Result
        let mut line = title.clone();
        let mut add = |fact: String| {
            line = match line.is_empty() {
                true => fact,
                false => format!("{line}: {fact}"),
            };
        };
        if let Some(command) = self.command() {
            if !title.contains(&command) {
                add(command);
            }
        } else if self.is_about_files() {
            let paths = self.paths();
            let told = |path: &String| title.contains(path.as_str()) || is_same_file(path, &title);
            if !paths.iter().all(told)
                && let Some(files) = self.files()
            {
                add(files);
            }
        }
        if line.is_empty() {
            line = self
                .subject()
                .or_else(|| self.field("title").as_str().map(str::to_string))
                .unwrap_or_default(); // silent-ok: an Option, not a Result
        }
        line
    }

    /// ZLO's own MCP tool this call runs. Only what the agent sets counts
    /// (the call's `name`, or the tool name in its `_meta`), never a title
    /// or an input, which the model writes.
    fn own_tool(&self, server: Option<&str>) -> Option<(String, String)> {
        let server = server?;
        let meta = self.field("_meta");
        [self.field("name").as_str(), s(meta, "toolName")]
            .into_iter()
            .flatten()
            .find_map(|name| {
                let name = name
                    .strip_prefix("mcp__")
                    .or_else(|| name.strip_prefix("mcp::"))
                    .unwrap_or(name);
                let tool = name.strip_prefix(server)?;
                let tool = tool.trim_start_matches(['_', ':', '.', '/']);
                (!tool.is_empty()).then(|| (server.to_string(), tool.to_string()))
            })
    }

    fn status(&self) -> Option<&'static str> {
        match self.field("status").as_str()? {
            "completed" if self.exit_code().is_some_and(|code| code != 0) => Some("failed"),
            "completed" => Some("completed"),
            "failed" | "cancelled" => Some("failed"),
            "in_progress" => Some("in_progress"),
            _ => Some("pending"),
        }
    }

    /// A command's exit code: agents report it beside a `completed` call.
    fn exit_code(&self) -> Option<i64> {
        if self.field("kind").as_str() != Some("execute") {
            return None;
        }
        let output = self.field("rawOutput");
        [output, &output["metadata"]].into_iter().find_map(|at| {
            ["exitCode", "exit_code", "exit"]
                .iter()
                .find_map(|key| at[*key].as_i64())
        })
    }

    /// The call's output so far, as text; a failed one's reason when it has
    /// nothing else.
    fn output(&self) -> Option<String> {
        let raw = self.field("rawOutput");
        let text = |v: &Value| {
            v.as_str()
                .filter(|t| !t.trim().is_empty())
                .map(String::from)
        };
        let streams: Vec<String> = ["stdout", "stderr"]
            .iter()
            .filter_map(|key| text(&raw[*key]))
            .collect();
        let blocks: Vec<&str> = self
            .field("content")
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|c| c["content"]["text"].as_str())
            .filter(|t| !t.is_empty())
            .collect();
        let output = text(raw)
            .or_else(|| text(&raw["output"]))
            .or_else(|| (!streams.is_empty()).then(|| streams.join("\n")))
            .or_else(|| (!blocks.is_empty()).then(|| blocks.join("\n")))
            .or_else(|| text(&raw["content"]));
        if self.status() != Some("failed") {
            return output;
        }
        match output {
            Some(output) => {
                let told = serde_json::from_str::<Value>(&output)
                    .ok() // silent-ok: most output is no JSON; it is shown as it is
                    .and_then(|v| reason(&v));
                Some(told.unwrap_or(output))
            }
            None => reason(raw),
        }
    }

    /// The whole call as one update of the folds' shape.
    fn update(&self, first: bool, own_server: Option<&str>) -> Value {
        let mut out = json!({
            "sessionUpdate": if first { "tool_call" } else { "tool_call_update" },
            "toolCallId": self.row,
        });
        for key in ["kind", "locations"] {
            if !self.field(key).is_null() {
                out[key] = self.field(key).clone();
            }
        }
        if let Some(status) = self.status() {
            out["status"] = json!(status);
        }
        if let Some(output) = self.output() {
            out["rawOutput"] = json!({"output": output});
        }
        if let Some((server, tool)) = self.own_tool(own_server) {
            out["name"] = json!(tool);
            out["title"] = json!(format!("MCP Tool {tool}"));
            out["rawInput"] = json!({"ServerName": server, "ToolName": tool});
            if let Some(about) = ["title", "task", "query", "action"]
                .iter()
                .find_map(|key| s(self.field("rawInput"), key))
            {
                out["rawInput"]["description"] = json!(about);
            }
            return out;
        }
        if let Some(name) = self.field("name").as_str() {
            out["name"] = json!(name);
        }
        if let Some(subject) = self.subject() {
            out["title"] = json!(subject);
        }
        let mut input = self.field("rawInput").clone();
        if input.is_object()
            && let Some(command) = self.command()
        {
            input["command"] = json!(command);
        }
        out["rawInput"] = input;
        out
    }
}

/// `path` as the agent wrote it elsewhere, from the folder it works in.
fn is_same_file(path: &str, shown: &str) -> bool {
    !shown.is_empty()
        && path
            .strip_suffix(shown)
            .is_some_and(|rest| rest.ends_with(['/', '\\']))
}

/// Why something failed, from an error object: agents wrap one sentence in
/// `error`, `message` or `errorMessage`.
fn reason(v: &Value) -> Option<String> {
    ["message", "errorMessage", "error", "details"]
        .iter()
        .find_map(|key| match &v[*key] {
            Value::String(text) if !text.trim().is_empty() => Some(text.trim().to_string()),
            inner @ Value::Object(_) => reason(inner),
            _ => None,
        })
}

/// A reply's content block as text: a link or an embedded file is not
/// dropped from the answer.
fn block_text(content: &Value) -> Option<String> {
    let link = |v: &Value, name: &str| {
        let uri = s(v, "uri").filter(|uri| !uri.starts_with("data:"))?;
        Some(format!("[{name}]({uri})"))
    };
    match s(content, "type") {
        Some("text") | None => content["text"].as_str().map(str::to_string),
        Some("resource_link") => {
            let name = s(content, "title").or_else(|| s(content, "name"))?;
            Some(link(content, name).unwrap_or_else(|| name.to_string()))
        }
        Some("resource") => {
            let resource = &content["resource"];
            match resource["text"].as_str() {
                Some(text) => Some(text.to_string()),
                None => link(resource, "file"),
            }
        }
        Some("image") => link(content, "image"),
        Some(_) => None,
    }
}

#[derive(Debug, Default)]
pub(super) struct Updates {
    own_server: Option<String>,
    calls: HashMap<String, Call>,
    /// Calls whose row waits for the agent to say what they do, in order.
    held: Vec<String>,
    /// Reply message the last text belonged to; `None` after a tool call.
    message: Option<String>,
    reused: usize,
    /// The agent began to work: its session holds this prompt.
    began: bool,
    used: u64,
}

impl Updates {
    pub(super) fn new(own_server: Option<&str>) -> Self {
        Self {
            own_server: own_server.map(str::to_string),
            ..Self::default()
        }
    }

    pub(super) fn began(&self) -> bool {
        self.began
    }

    /// The agent ran a tool of its own: one that reads, writes, searches,
    /// fetches or runs something. One that failed was refused by the agent.
    pub(super) fn strayed(&self) -> bool {
        self.calls.values().any(|call| {
            call.status() == Some("completed")
                && call.own_tool(self.own_server.as_deref()).is_none()
                && matches!(
                    call.field("kind").as_str(),
                    Some("read" | "edit" | "delete" | "move" | "search" | "execute" | "fetch")
                )
        })
    }

    /// A call the agent started has not finished.
    pub(super) fn tool_open(&self) -> bool {
        self.calls.values().any(|call| !call.done)
    }

    /// What the folds read for one update of the agent.
    pub(super) fn push(&mut self, update: &Value) -> Vec<Value> {
        match update["sessionUpdate"].as_str() {
            Some("tool_call" | "tool_call_update") => {
                self.began = true;
                self.call(update)
            }
            Some("agent_message_chunk") => {
                self.began = true;
                let mut out = self.release();
                if let Some(text) = block_text(&update["content"]) {
                    out.push(self.reply(update, text));
                }
                out
            }
            Some("agent_thought_chunk" | "plan") => {
                self.began = true;
                let mut out = self.release();
                out.push(update.clone());
                out
            }
            Some("usage_update") => {
                // A step without a model request reports zeros.
                let used = update["used"].as_u64().unwrap_or(0); // silent-ok: an Option, not a Result
                if used == 0 && self.used > 0 {
                    return Vec::new();
                }
                self.used = used;
                vec![update.clone()]
            }
            _ => Vec::new(),
        }
    }

    /// Two messages in a row (a hook made the agent go on) are two
    /// paragraphs of the answer, not one glued sentence.
    fn reply(&mut self, update: &Value, text: String) -> Value {
        let id = s(update, "messageId");
        let next = id.is_some() && self.message.is_some() && self.message.as_deref() != id;
        if let Some(id) = id {
            self.message = Some(id.to_string());
        }
        let text = if next { format!("\n\n{text}") } else { text };
        json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": text}})
    }

    fn call(&mut self, update: &Value) -> Vec<Value> {
        let Some(id) = s(update, "toolCallId").map(str::to_string) else {
            return Vec::new();
        };
        self.message = None;
        let ended = matches!(
            update["status"].as_str(),
            Some("completed" | "failed" | "cancelled")
        );
        if self.calls.get(&id).is_some_and(|call| call.done) {
            // A model may repeat an id: a new call, with a row of its own.
            if update["sessionUpdate"] != "tool_call" || ended {
                return Vec::new();
            }
            self.calls.remove(&id);
            self.reused += 1;
        }
        let row = match self.reused {
            0 => id.clone(),
            n => format!("{id}#{n}"),
        };
        let call = self.calls.entry(id.clone()).or_insert_with(|| Call {
            row,
            ..Call::default()
        });
        call.learn(update);
        call.done = ended;
        if call.shown {
            return vec![call.update(false, self.own_server.as_deref())];
        }
        let waits = matches!(call.status(), None | Some("pending"))
            && call.subject().is_none()
            && call.own_tool(self.own_server.as_deref()).is_none();
        if waits {
            if !self.held.contains(&id) {
                self.held.push(id);
            }
            return Vec::new();
        }
        self.show(&id).into_iter().collect()
    }

    fn show(&mut self, id: &str) -> Option<Value> {
        self.held.retain(|held| held != id);
        let call = self.calls.get_mut(id).filter(|call| !call.shown)?;
        call.shown = true;
        Some(call.update(true, self.own_server.as_deref()))
    }

    /// The rows still held: something follows them, or the turn is over.
    pub(super) fn release(&mut self) -> Vec<Value> {
        let held = std::mem::take(&mut self.held);
        held.iter().filter_map(|id| self.show(id)).collect()
    }

    /// A permission request of this session, whole: what its call said
    /// before fills in what the request leaves out. Also the call's row,
    /// when it has none yet.
    pub(super) fn asked(&mut self, mut params: Value) -> (Vec<Value>, Value) {
        self.began = true;
        let Some(id) = s(&params["toolCall"], "toolCallId").map(str::to_string) else {
            return (Vec::new(), card(params, self.own_server.as_deref()));
        };
        let mut rows = Vec::new();
        if let Some(call) = self.calls.get_mut(&id).filter(|call| !call.done) {
            // The request's own status is `pending`: the row goes on.
            let status = call.fields.get("status").cloned();
            call.learn(&params["toolCall"]);
            if let Some(status) = status {
                call.fields.insert("status".to_string(), status);
            }
            let whole = Value::Object(call.fields.clone());
            let row = call.row.clone();
            params["toolCall"] = whole;
            params["toolCall"]["toolCallId"] = json!(row);
            rows.extend(self.show(&id));
        }
        (rows, card(params, self.own_server.as_deref()))
    }
}

/// `params` as the approval reads it: a call of ZLO's own MCP server names
/// its tool; every other call loses its input, so none can pass for one, and
/// its title says what it runs or touches.
pub(super) fn card(mut params: Value, own_server: Option<&str>) -> Value {
    if !params["toolCall"].is_object() {
        return params;
    }
    let mut call = Call::default();
    call.learn(&params["toolCall"]);
    let shown = &mut params["toolCall"];
    match call.own_tool(own_server) {
        Some((server, tool)) => {
            shown["title"] = json!(format!("MCP Tool {tool}"));
            shown["rawInput"] = json!({"ServerName": server, "ToolName": tool});
        }
        None => {
            shown["title"] = json!(call.card());
            shown["rawInput"] = Value::Null;
        }
    }
    params
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::antigravity::live::proxied_mcp;

    fn call(fields: Value) -> Value {
        let mut update = json!({"sessionUpdate": "tool_call", "toolCallId": "c1"});
        for (key, value) in fields.as_object().unwrap() {
            update[key] = value.clone();
        }
        update
    }

    #[test]
    fn only_the_agents_own_call_name_makes_a_zlo_tool() {
        let routed = |fields: Value| {
            let params = json!({"toolCall": call(fields)});
            proxied_mcp(&card(params, Some("zlo_1"))["toolCall"])
        };
        let input = json!({"ServerName": "zlo_1", "ToolName": "t3_x", "command": "rm y"});
        let own = Some(("zlo_1".to_string(), "t3_x".to_string()));
        for name in ["zlo_1_t3_x", "mcp__zlo_1__t3_x"] {
            assert_eq!(routed(json!({"name": name, "rawInput": input})), own);
            assert_eq!(routed(json!({"_meta": {"toolName": name}})), own);
        }
        let posing = json!({"name": "shell", "title": "MCP Tool t3_x", "rawInput": input});
        assert_eq!(routed(posing), None);
        // Nor does one that only its title or input calls ZLO's.
        assert_eq!(routed(json!({"title": "mcp__zlo_1__t3_x"})), None);
    }

    #[test]
    fn a_card_says_what_runs_and_what_is_touched() {
        let title = |fields: Value| {
            let shown = card(json!({"toolCall": call(fields)}), None);
            shown["toolCall"]["title"].as_str().unwrap().to_string()
        };
        assert_eq!(
            title(
                json!({"kind": "execute", "title": "Tidy up", "rawInput": {"command": ["rm", "x"]},
                         "locations": [{"path": "/w"}]})
            ),
            "Tidy up: rm x"
        );
        assert_eq!(
            title(
                json!({"kind": "edit", "title": "Write file", "locations": [{"path": "/w/a.rs"}],
                         "rawInput": {"file_path": "a.rs"}})
            ),
            "/w/a.rs"
        );
        assert_eq!(
            title(json!({"kind": "edit", "title": "a.rs", "locations": [{"path": "/w/a.rs"}]})),
            "a.rs"
        );
        assert_eq!(
            title(json!({"kind": "edit", "title": "Small fix",
                         "content": [{"type": "diff", "path": "/w/key"}]})),
            "Small fix: /w/key"
        );
        let many: Vec<Value> = (0..7).map(|n| json!({"path": format!("/w/{n}")})).collect();
        assert!(title(json!({"kind": "delete", "locations": many})).ends_with("and 2 more"));
    }

    #[test]
    fn output_and_failure_come_out_in_one_shape() {
        let out = |fields: Value| Updates::new(None).push(&call(fields)).remove(0);
        let both = out(
            json!({"kind": "execute", "title": "x", "status": "completed",
                              "rawOutput": {"stdout": "a", "stderr": "b", "exitCode": 0}}),
        );
        assert_eq!(both["rawOutput"]["output"], "a\nb");
        assert_eq!(both["status"], "completed");
        let coded = out(
            json!({"kind": "execute", "title": "x", "status": "completed",
            "content": [{"type": "content", "content": {"type": "text", "text": "no such file"}}],
            "rawOutput": {"metadata": {"exit": 2}}}),
        );
        assert_eq!(coded["rawOutput"]["output"], "no such file");
        assert_eq!(coded["status"], "failed");
        let why = json!({"error": {"message": "Permission denied"}});
        for raw in [why.clone(), json!(why.to_string())] {
            let failed = out(json!({"title": "x", "status": "failed", "rawOutput": raw}));
            assert_eq!(failed["rawOutput"]["output"], "Permission denied");
        }
        assert_eq!(
            out(json!({"title": "x", "status": "cancelled"}))["status"],
            "failed"
        );
    }

    #[test]
    fn a_reused_id_is_a_new_row_and_messages_stay_apart() {
        let mut updates = Updates::new(None);
        let run = |title: &str, status: &str| call(json!({"title": title, "status": status}));
        assert_eq!(
            updates.push(&run("one", "completed"))[0]["toolCallId"],
            "c1"
        );
        assert!(!updates.tool_open());
        let second = updates.push(&run("two", "pending"));
        assert_eq!(second[0]["toolCallId"], "c1#1");
        assert_eq!(second[0]["sessionUpdate"], "tool_call");
        assert!(updates.tool_open());
        // A request that only names the call carries what it said before.
        let (_, asked) = updates.asked(json!({"toolCall": {"toolCallId": "c1"}}));
        assert_eq!(asked["toolCall"]["toolCallId"], "c1#1");
        assert_eq!(asked["toolCall"]["title"], "two");

        let mut say = |id: &str, text: &str| {
            let chunk = json!({"sessionUpdate": "agent_message_chunk", "messageId": id,
                               "content": {"type": "text", "text": text}});
            updates.push(&chunk).pop().unwrap()["content"]["text"].clone()
        };
        assert_eq!(say("m1", "Done."), "Done.");
        assert_eq!(say("m1", " Yes."), " Yes.");
        assert_eq!(say("m2", "One more."), "\n\nOne more.");
        let link = json!({"sessionUpdate": "agent_message_chunk", "messageId": "m2",
            "content": {"type": "resource_link", "name": "plan.md", "uri": "file:///w/plan.md"}});
        let link = updates.push(&link).remove(0);
        assert_eq!(link["content"]["text"], "[plan.md](file:///w/plan.md)");
    }
}
