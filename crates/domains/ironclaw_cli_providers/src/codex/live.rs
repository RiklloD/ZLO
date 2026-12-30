//! What a Codex turn shows while it runs, from the app-server notifications
//! the outcome fold ([`super::fold`]) does not need: reply and reasoning
//! summary deltas, tool rows with their streaming output, the turn's diff
//! (and file-change previews before it), and a review's findings. Pure: it
//! turns one notification into [`LiveStep`]s; [`apply`] hands them to the
//! bridge.
//!
//! Plan items (`turn/plan/updated`, `item/plan/delta`) are not handled here.

use ironclaw_host_api::ids::ThreadId;
use serde_json::{Value, json};

use crate::bridge::CliBridge;

/// One change to the live turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LiveStep {
    Text {
        delta: String,
        new_block: bool,
    },
    Thinking {
        delta: String,
        new_block: bool,
    },
    ToolStarted {
        call_id: String,
        tool: String,
        subject: Option<String>,
    },
    ToolOutput {
        call_id: String,
        delta: String,
    },
    ToolFinished {
        call_id: String,
        failed: bool,
    },
    /// The turn's whole diff so far.
    Diff(String),
    Review(String),
}

/// Which blocks the live turn is in, so a new message or summary part
/// starts its own paragraph.
#[derive(Debug, Default)]
pub(crate) struct LiveFold {
    turn_id: Option<String>,
    text_item: Option<String>,
    /// `(itemId, summaryIndex)` of the summary part being written.
    thinking_part: Option<(String, i64)>,
    /// Codex's own turn diff arrived: previews no longer stand in for it.
    has_turn_diff: bool,
}

fn s<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}

impl LiveFold {
    pub(crate) fn for_turn(turn_id: Option<String>) -> Self {
        Self {
            turn_id,
            ..Self::default()
        }
    }

    fn owns(&self, params: &Value) -> bool {
        match (s(params, "turnId"), self.turn_id.as_deref()) {
            (Some(id), Some(ours)) => id == ours,
            _ => true,
        }
    }

    /// The live steps one notification makes.
    pub(crate) fn push(&mut self, method: &str, params: &Value) -> Vec<LiveStep> {
        if !self.owns(params) {
            return Vec::new();
        }
        match method {
            "item/agentMessage/delta" => {
                let (Some(item), Some(delta)) = (s(params, "itemId"), s(params, "delta")) else {
                    return Vec::new();
                };
                let new_block = self.text_item.as_deref() != Some(item);
                self.text_item = Some(item.to_string());
                vec![LiveStep::Text {
                    delta: delta.to_string(),
                    new_block,
                }]
            }
            "item/reasoning/summaryTextDelta" => {
                let (Some(item), Some(delta)) = (s(params, "itemId"), s(params, "delta")) else {
                    return Vec::new();
                };
                let part = (
                    item.to_string(),
                    params
                        .get("summaryIndex")
                        .and_then(Value::as_i64)
                        .unwrap_or(0),
                );
                let new_block = self.thinking_part.as_ref() != Some(&part);
                self.thinking_part = Some(part);
                vec![LiveStep::Thinking {
                    delta: delta.to_string(),
                    new_block,
                }]
            }
            "item/commandExecution/outputDelta" => {
                match (s(params, "itemId"), s(params, "delta")) {
                    (Some(item), Some(delta)) if !delta.is_empty() => vec![LiveStep::ToolOutput {
                        call_id: item.to_string(),
                        delta: delta.to_string(),
                    }],
                    _ => Vec::new(),
                }
            }
            "item/started" => tool_row(&params["item"]).into_iter().collect(),
            "item/completed" => self.completed(&params["item"]),
            "turn/diff/updated" => match s(params, "diff") {
                Some(diff) => {
                    self.has_turn_diff = true;
                    vec![LiveStep::Diff(diff.to_string())]
                }
                None => Vec::new(),
            },
            "item/fileChange/patchUpdated" if !self.has_turn_diff => {
                let preview = preview_diff(params.get("changes").unwrap_or(&Value::Null));
                if preview.is_empty() {
                    Vec::new()
                } else {
                    vec![LiveStep::Diff(preview)]
                }
            }
            _ => Vec::new(),
        }
    }

    fn completed(&mut self, item: &Value) -> Vec<LiveStep> {
        if s(item, "type") == Some("exitedReviewMode") {
            return s(item, "review")
                .filter(|r| !r.trim().is_empty())
                .map(|r| LiveStep::Review(r.to_string()))
                .into_iter()
                .collect();
        }
        let Some(row) = tool_row(item) else {
            return Vec::new();
        };
        let LiveStep::ToolStarted { call_id, .. } = &row else {
            return Vec::new();
        };
        let failed = matches!(s(item, "status"), Some("failed" | "declined"))
            || item
                .get("exitCode")
                .and_then(Value::as_i64)
                .is_some_and(|code| code != 0);
        let done = LiveStep::ToolFinished {
            call_id: call_id.clone(),
            failed,
        };
        // A call that never started (declined first) still gets its row.
        vec![row, done]
    }
}

/// A tool row for one item, named like its approval (`shell`,
/// `apply_patch`) or `mcp__server__tool`.
fn tool_row(item: &Value) -> Option<LiveStep> {
    let call_id = s(item, "id")?.to_string();
    let (tool, subject) = match s(item, "type")? {
        "commandExecution" => (
            "shell".to_string(),
            s(item, "command").map(super::command::without_shell),
        ),
        "fileChange" => {
            let paths: Vec<&str> = item["changes"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|c| s(c, "path"))
                .collect();
            (
                "apply_patch".to_string(),
                (!paths.is_empty()).then(|| paths.join(", ")),
            )
        }
        "mcpToolCall" => (
            format!(
                "mcp__{}__{}",
                s(item, "server").unwrap_or("mcp"),
                s(item, "tool").unwrap_or("tool")
            ),
            None,
        ),
        "dynamicToolCall" => (s(item, "tool").unwrap_or("tool").to_string(), None),
        // The query comes with the finished search, a page only as `action`.
        "webSearch" => (
            "web_search".to_string(),
            s(item, "query")
                .filter(|q| !q.trim().is_empty())
                .or_else(|| s(&item["action"], "url"))
                .map(str::to_string),
        ),
        "imageGeneration" => (
            "image_generation".to_string(),
            s(item, "revisedPrompt").map(str::to_string),
        ),
        "imageView" => (
            "view_image".to_string(),
            s(item, "path").map(str::to_string),
        ),
        _ => return None,
    };
    Some(LiveStep::ToolStarted {
        call_id,
        tool,
        subject,
    })
}

/// `text` with every `root/` prefix removed: Codex writes absolute paths.
fn relative_locations(text: &str, root: &str) -> String {
    let root = root.trim_end_matches('/');
    if root.is_empty() {
        return text.to_string();
    }
    text.replace(&format!("{root}/"), "")
}

/// File-change previews (`FileUpdateChange[]`) as one unified diff.
fn preview_diff(changes: &Value) -> String {
    let mut out = String::new();
    for change in changes.as_array().into_iter().flatten() {
        let (Some(path), Some(diff)) = (s(change, "path"), s(change, "diff")) else {
            continue;
        };
        let kind = change["kind"]["type"].as_str().unwrap_or("update");
        let moved = s(&change["kind"], "move_path").filter(|to| *to != path);
        if diff.starts_with("diff --git") {
            out.push_str(diff);
        } else if kind == "update" {
            if diff.trim().is_empty() && moved.is_none() {
                continue;
            }
            let new = moved.unwrap_or(path);
            out.push_str(&format!("diff --git a/{path} b/{new}\n"));
            if moved.is_some() {
                out.push_str(&format!("rename from {path}\nrename to {new}\n"));
            }
            if !diff.starts_with("--- ") && !diff.trim().is_empty() {
                out.push_str(&format!("--- a/{path}\n+++ b/{new}\n"));
            }
            out.push_str(diff);
        } else {
            out.push_str(&whole_file_diff(path, diff, kind == "add"));
        }
        if !out.ends_with('\n') {
            out.push('\n');
        }
    }
    out
}

/// The diff of a file that comes or goes whole: Codex sends its contents,
/// not a hunk.
fn whole_file_diff(path: &str, contents: &str, added: bool) -> String {
    let (mode, sign) = if added {
        ("new", '+')
    } else {
        ("deleted", '-')
    };
    let mut out = format!("diff --git a/{path} b/{path}\n{mode} file mode 100644\n");
    if contents.is_empty() {
        return out;
    }
    let count = contents.lines().count();
    out.push_str(&if added {
        format!("--- /dev/null\n+++ b/{path}\n@@ -0,0 +1,{count} @@\n")
    } else {
        format!("--- a/{path}\n+++ /dev/null\n@@ -1,{count} +0,0 @@\n")
    });
    for line in contents.lines() {
        out.push(sign);
        out.push_str(line);
        out.push('\n');
    }
    out
}

/// What the person is shown of a file change they have to allow, as the
/// bridge reads one: the file and what it loses and gains; of several files,
/// or a move, the names. `None`: Codex named no file.
pub(super) fn change_input(changes: &Value) -> Option<Value> {
    let changes: Vec<&Value> = changes.as_array()?.iter().collect();
    let name = |change: &Value| {
        let path = s(change, "path")?;
        Some(match s(&change["kind"], "move_path") {
            Some(to) if to != path => format!("{path} \u{2192} {to}"),
            _ => path.to_string(),
        })
    };
    if let [one] = changes.as_slice()
        && s(&one["kind"], "move_path").is_none()
    {
        let (path, diff) = (s(one, "path")?, s(one, "diff").unwrap_or_default());
        return Some(match one["kind"]["type"].as_str() {
            Some("add") => json!({"file_path": path, "content": diff}),
            Some("delete") => json!({"file_path": path, "old_string": diff, "new_string": ""}),
            _ => json!({"file_path": path, "edits": hunks(diff)}),
        });
    }
    let names: Vec<String> = changes.into_iter().filter_map(name).collect();
    (!names.is_empty()).then(|| Value::String(names.join("\n")))
}

/// Each hunk of a unified diff as the text it replaces and the text it puts
/// there.
fn hunks(diff: &str) -> Vec<Value> {
    let mut hunks: Vec<(String, String)> = Vec::new();
    for line in diff.lines() {
        if line.starts_with("@@") {
            hunks.push(Default::default());
            continue;
        }
        // Before the first hunk there are only file headers.
        let Some((old, new)) = hunks.last_mut() else {
            continue;
        };
        let mut chars = line.chars();
        let sign = chars.next();
        let text = chars.as_str();
        if sign != Some('+') && sign != Some('\\') {
            old.push_str(text);
            old.push('\n');
        }
        if sign != Some('-') && sign != Some('\\') {
            new.push_str(text);
            new.push('\n');
        }
    }
    hunks
        .into_iter()
        .map(|(old, new)| json!({"old_string": old, "new_string": new}))
        .collect()
}

/// Hand the steps to the bridge (`None`: nobody watches live turns).
/// `root` is the turn's workspace: review locations under it become
/// relative, so they survive the bridge's display redaction.
pub(crate) fn apply(
    bridge: Option<&CliBridge>,
    thread: &ThreadId,
    run: &str,
    root: &str,
    steps: Vec<LiveStep>,
) {
    let Some(bridge) = bridge else {
        return;
    };
    for step in steps {
        match step {
            LiveStep::Text { delta, new_block } => {
                bridge.text_delta(thread, run, &delta, new_block)
            }
            LiveStep::Thinking { delta, new_block } => {
                bridge.thinking_delta(thread, run, &delta, new_block)
            }
            LiveStep::ToolStarted {
                call_id,
                tool,
                subject,
            } => bridge.tool_observed(thread, run, &tool, subject.as_deref(), &call_id),
            LiveStep::ToolOutput { call_id, delta } => {
                bridge.tool_output(thread, run, &call_id, &delta)
            }
            LiveStep::ToolFinished { call_id, failed } => {
                bridge.tool_finished(thread, run, &call_id, failed)
            }
            LiveStep::Diff(diff) => bridge.turn_diff(thread, run, &diff),
            LiveStep::Review(text) => bridge.review(thread, run, &relative_locations(&text, root)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fold() -> LiveFold {
        LiveFold::for_turn(Some("t1".into()))
    }

    #[test]
    fn reasoning_summary_parts_and_messages_start_new_blocks() {
        let mut f = fold();
        let think = |f: &mut LiveFold, idx: i64, d: &str| {
            f.push(
                "item/reasoning/summaryTextDelta",
                &json!({"turnId": "t1", "itemId": "r1", "summaryIndex": idx, "delta": d}),
            )
        };
        assert_eq!(
            think(&mut f, 0, "**Plan**"),
            vec![LiveStep::Thinking {
                delta: "**Plan**".into(),
                new_block: true
            }]
        );
        assert!(matches!(
            think(&mut f, 0, " more")[0],
            LiveStep::Thinking {
                new_block: false,
                ..
            }
        ));
        assert!(matches!(
            think(&mut f, 1, "next")[0],
            LiveStep::Thinking {
                new_block: true,
                ..
            }
        ));
        let text = |f: &mut LiveFold, item: &str| {
            f.push(
                "item/agentMessage/delta",
                &json!({"turnId": "t1", "itemId": item, "delta": "x"}),
            )
        };
        assert!(matches!(
            text(&mut f, "m1")[0],
            LiveStep::Text {
                new_block: true,
                ..
            }
        ));
        assert!(matches!(
            text(&mut f, "m1")[0],
            LiveStep::Text {
                new_block: false,
                ..
            }
        ));
        assert!(matches!(
            text(&mut f, "m2")[0],
            LiveStep::Text {
                new_block: true,
                ..
            }
        ));
        // Another turn's deltas are not this turn's.
        assert!(
            f.push(
                "item/agentMessage/delta",
                &json!({"turnId": "t0", "itemId": "m9", "delta": "x"})
            )
            .is_empty()
        );
    }

    #[test]
    fn command_rows_stream_output_and_finish_with_their_exit_code() {
        let mut f = fold();
        let item = json!({"type": "commandExecution", "id": "c1", "command": "cargo test",
            "status": "inProgress", "exitCode": null});
        assert_eq!(
            f.push("item/started", &json!({"turnId": "t1", "item": item})),
            vec![LiveStep::ToolStarted {
                call_id: "c1".into(),
                tool: "shell".into(),
                subject: Some("cargo test".into())
            }]
        );
        assert_eq!(
            f.push(
                "item/commandExecution/outputDelta",
                &json!({"turnId": "t1", "itemId": "c1", "delta": "running 3 tests\n"})
            ),
            vec![LiveStep::ToolOutput {
                call_id: "c1".into(),
                delta: "running 3 tests\n".into()
            }]
        );
        let done = json!({"type": "commandExecution", "id": "c1", "command": "cargo test",
            "status": "completed", "exitCode": 101});
        let steps = f.push("item/completed", &json!({"turnId": "t1", "item": done}));
        assert_eq!(
            steps[1],
            LiveStep::ToolFinished {
                call_id: "c1".into(),
                failed: true
            }
        );
        // Conversation items are not tool rows.
        let reasoning = json!({"type": "reasoning", "id": "r1", "summary": [], "content": []});
        assert!(
            f.push("item/started", &json!({"turnId": "t1", "item": reasoning}))
                .is_empty()
        );
    }

    #[test]
    fn patch_previews_stand_in_until_the_turn_diff_arrives() {
        let mut f = fold();
        let changes = json!([{"path": "src/a.rs", "kind": {"type": "update", "move_path": null},
            "diff": "@@ -1 +1 @@\n-a\n+b\n"}]);
        let steps = f.push(
            "item/fileChange/patchUpdated",
            &json!({"turnId": "t1", "itemId": "p1", "changes": changes}),
        );
        let LiveStep::Diff(preview) = &steps[0] else {
            panic!("{steps:?}")
        };
        assert!(
            preview.starts_with(
                "diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n@@"
            )
        );
        let turn_diff = "diff --git a/src/a.rs b/src/a.rs\n";
        assert_eq!(
            f.push(
                "turn/diff/updated",
                &json!({"threadId": "x", "turnId": "t1", "diff": turn_diff})
            ),
            vec![LiveStep::Diff(turn_diff.into())]
        );
        assert!(
            f.push(
                "item/fileChange/patchUpdated",
                &json!({"turnId": "t1", "itemId": "p2", "changes": changes})
            )
            .is_empty()
        );
    }

    /// Codex sends a new or deleted file as its bare contents, and a move
    /// only as `move_path` (T3 Code #57812, #57813).
    #[test]
    fn whole_files_and_moves_make_a_real_diff() {
        let diff = preview_diff(&json!([
            {"path": "new.txt", "kind": {"type": "add"}, "diff": "hi\nyou\n"},
            {"path": "old.txt", "kind": {"type": "delete"}, "diff": "bye\n"},
            {"path": "a.rs", "kind": {"type": "update", "move_path": "b.rs"}, "diff": ""}]));
        assert_eq!(
            diff,
            "diff --git a/new.txt b/new.txt\nnew file mode 100644\n--- /dev/null\n\
             +++ b/new.txt\n@@ -0,0 +1,2 @@\n+hi\n+you\n\
             diff --git a/old.txt b/old.txt\ndeleted file mode 100644\n--- a/old.txt\n\
             +++ /dev/null\n@@ -1,1 +0,0 @@\n-bye\n\
             diff --git a/a.rs b/b.rs\nrename from a.rs\nrename to b.rs\n"
        );
    }

    #[test]
    fn review_locations_under_the_workspace_become_relative() {
        let text = "- [P1] Bug — /repo/src/a.rs:3-4\n- [P2] Other — /elsewhere/b.rs:1-1";
        assert_eq!(
            relative_locations(text, "/repo/"),
            "- [P1] Bug — src/a.rs:3-4\n- [P2] Other — /elsewhere/b.rs:1-1"
        );
    }

    #[test]
    fn exited_review_mode_carries_the_findings() {
        let mut f = fold();
        let item = json!({"type": "exitedReviewMode", "id": "rv", "review": "Looks fine.\n\nReview comment:\n\n- [P2] Leak — /w/a.rs:3-4\n  body"});
        assert!(matches!(
            &f.push("item/completed", &json!({"turnId": "t1", "item": item}))[0],
            LiveStep::Review(text) if text.contains("[P2] Leak")
        ));
    }
}
