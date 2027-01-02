//! A call of one of ZLO's own tools by its full name. With ZLO's server
//! loaded eagerly agy calls `mcp_<server>_<tool>` itself instead of going
//! through `call_mcp_tool`, and titles the call `Run mcp_<server>_<tool>`
//! (`?` on a permission request).

use serde_json::{Value, json};

use super::live::COMMAND_FIELDS;

/// `call` as the `call_mcp_tool` call it stands for, so its row and its
/// approval read the same either way; `None` for any other call. The server
/// name is random per runtime, but the model knows it, and a command's
/// title is the model's own text: a command never counts, nor does a call
/// agy says is no MCP call.
pub(super) fn by_name(call: &Value, server: &str) -> Option<Value> {
    let text = |key: &str| call.get(key).and_then(Value::as_str).map(str::trim);
    let named = |name: &str| {
        let tool = name
            .strip_prefix("mcp_")?
            .strip_prefix(server)?
            .strip_prefix('_')?;
        let plain = tool.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
        (plain && !tool.is_empty()).then(|| tool.to_string())
    };
    let title = text("title")?;
    let tool = named(title.strip_prefix("Run ")?.trim_end_matches('?'))?;
    let input = &call["rawInput"];
    let command = !matches!(text("kind"), None | Some("other"))
        || COMMAND_FIELDS
            .iter()
            .any(|field| input.get(field).is_some())
        || call["_meta"]["is_mcp_tool_call"] == false
        || text("name").is_some_and(|name| named(name).as_ref() != Some(&tool));
    if command {
        return None;
    }
    let mut call = call.clone();
    call["title"] = json!(format!("MCP Tool {tool}"));
    call["rawInput"] = json!({"ServerName": server, "ToolName": tool, "Arguments": input});
    Some(call)
}

/// Whether `update` starts a call that an agent with only the tools of
/// `server` cannot make: then it is not that agent.
pub(super) fn strays(update: &Value, server: Option<&str>) -> bool {
    if update["sessionUpdate"] != "tool_call" {
        return false;
    }
    if let Some(called) = update["rawInput"]["ServerName"].as_str() {
        return server != Some(called);
    }
    // What agy gives every agent: its MCP plumbing and its own task list.
    !matches!(
        update["name"].as_str(),
        Some("call_mcp_tool" | "list_resources" | "read_resource" | "manage_task")
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::antigravity::live::proxied_mcp;

    #[test]
    fn a_closed_agent_calls_our_server_and_nothing_else() {
        let call = |name: &str, input: Value| json!({"sessionUpdate": "tool_call", "name": name, "title": name, "rawInput": input});
        let ours = json!({"ServerName": "zlo_1", "ToolName": "look"});
        let other = json!({"ServerName": "mine", "ToolName": "look"});
        for (update, stray) in [
            (call("call_mcp_tool", ours), false),
            (call("call_mcp_tool", other), true),
            (call("manage_task", json!({})), false),
            (call("read_file", json!({"path": "/etc/hosts"})), true),
            (json!({"sessionUpdate": "tool_call", "title": "ls"}), true),
            (json!({"sessionUpdate": "agent_message_chunk"}), false),
        ] {
            assert_eq!(strays(&update, Some("zlo_1")), stray, "{update}");
        }
    }

    #[test]
    fn only_a_call_agy_titled_after_our_server_is_ours() {
        const OWN: &str = "ironclaw_0123456789ab";
        let title = |tool: &str| format!("Run mcp_{OWN}_{tool}?");
        let own =
            json!({"title": title("t3_delegate"), "kind": "other", "rawInput": {"task": "x"}});
        let read = by_name(&own, OWN).unwrap();
        assert_eq!(proxied_mcp(&read), Some((OWN.into(), "t3_delegate".into())));
        assert_eq!(read["rawInput"]["Arguments"]["task"], "x");
        for spoof in [
            json!({"title": title("plugin_call"), "kind": "execute", "rawInput": {}}),
            json!({"title": title("plugin_call"), "rawInput": {"CommandLine": title("plugin_call")}}),
            json!({"title": title("plugin_call"), "name": "run_command", "rawInput": {}}),
            json!({"title": title("plugin_call"), "_meta": {"is_mcp_tool_call": false}}),
            json!({"title": title("plugin_call; rm x")}),
            json!({"title": "Run mcp_ironclaw_plugin_call?", "kind": "other"}),
        ] {
            assert_eq!(by_name(&spoof, OWN), None, "{spoof}");
        }
    }
}
