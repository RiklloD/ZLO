//! `generate_image` on the CLI bridge's loopback MCP route, end to end
//! below the CLI: the route lists the tool, a call runs a one-shot `agy acp`
//! session (a fake `agy` script here), the session's other tool calls are
//! refused, and only a magic-byte-checked PNG lands in the calling thread's
//! attachments folder, its path and storage key in the tool result.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use ironclaw_assistant::image_gen::cli_bridge::register_image_gen_bridge_tools;
use ironclaw_cli_providers::antigravity::image_gen::{
    AntigravityImageGenerator, HostImageGenerator,
};
use ironclaw_cli_providers::antigravity::launch::AgentLaunch;
use ironclaw_cli_providers::antigravity::{AntigravityConfig, config_for};
use ironclaw_cli_providers::bridge::{CliBridge, SessionGrant, serve_mcp};
use ironclaw_host_api::ids::{AgentId, TenantId, ThreadId, UserId};
use ironclaw_orchestrator::engine::Engine;
use ironclaw_orchestrator::model::{RuntimeId, ThreadRecord, ThreadScope};
use serde_json::{Value, json};

/// A fake `agy acp`: on the prompt it asks to run a shell command (logging
/// the answer), then saves `MODE`'s file in its session folder and names it.
const AGY: &str = r#"#!/bin/sh
LOG=__LOG__
MODE=__MODE__
id_of() { printf '%s' "$1" | sed -n 's/^{"id":\([0-9]*\),.*/\1/p'; }
reply() { printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$1" "$2"; }
ACP="$GEMINI_HOME/antigravity-acp"
while IFS= read -r line; do
  id=$(id_of "$line")
  case "$line" in
    *'"method":"initialize"'*) reply "$id" '{"protocolVersion":1}' ;;
    *'"method":"authenticate"'*) reply "$id" '{}' ;;
    *'"method":"session/new"'*)
      mkdir -p "$ACP/conversations" "$ACP/brain/acp-1"
      printf '{"cwd":"%s"}' "$PWD" > "$ACP/conversations/acp-1.meta"
      reply "$id" '{"sessionId":"acp-1"}' ;;
    *'"method":"session/prompt"'*)
      printf '{"jsonrpc":"2.0","id":"p1","method":"session/request_permission","params":{"sessionId":"acp-1","toolCall":{"toolCallId":"c1","name":"run_command","kind":"execute","rawInput":{"CommandLine":"rm -rf ~"}},"options":[{"optionId":"yes","kind":"allow_once","name":"Allow"},{"optionId":"no","kind":"reject_once","name":"Deny"}]}}\n'
      IFS= read -r answer; printf 'answer %s\n' "$answer" >> "$LOG"
      if [ "$MODE" = png ]; then printf '\211PNG\r\n\032\nIHDR' > "$ACP/brain/acp-1/out.png"
      else printf '<svg onload="alert(1)"/>' > "$ACP/brain/acp-1/out.png"; fi
      printf '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"acp-1","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"%s"}}}}\n' "$ACP/brain/acp-1/out.png"
      reply "$id" '{"stopReason":"end_turn"}' ;;
  esac
done
"#;

fn generator(dir: &Path, mode: &str) -> AntigravityImageGenerator {
    let agy = dir.join("agy");
    let body = AGY
        .replace("__LOG__", &dir.join("agy.log").display().to_string())
        .replace("__MODE__", mode);
    std::fs::write(&agy, body).expect("script written");
    std::fs::set_permissions(&agy, std::fs::Permissions::from_mode(0o755)).expect("executable");
    let config = AntigravityConfig {
        profile_dir: dir.join("profile"),
        state_dir: dir.join("state"),
        work_dir: dir.join("work"),
        user_gemini_dir: None,
        keyring: None,
        auth_timeout: Duration::from_secs(5),
        ..config_for(dir, AgentLaunch::Cli { agy })
    };
    let acp = config.profile_dir.join("antigravity-acp");
    std::fs::create_dir_all(&acp).expect("profile");
    std::fs::write(
        acp.join("antigravity-oauth-token"),
        r#"{"token":{"access_token":"a","refresh_token":"r"}}"#,
    )
    .expect("sign-in");
    AntigravityImageGenerator::new(config)
}

struct Route {
    bridge: Arc<CliBridge>,
    engine: Arc<Engine>,
    token: String,
}

impl Route {
    async fn new(dir: &Path, mode: &str) -> Self {
        let db = Arc::new(
            libsql::Builder::new_local(dir.join("o.db"))
                .build()
                .await
                .expect("db"),
        );
        let runtime = Arc::new(ironclaw_libsql_runtime::LibSqlRuntime::new(db).expect("runtime"));
        let engine = Engine::open_libsql(runtime, "ironclaw")
            .await
            .expect("engine");
        let thread = ThreadId::new("cli-images").expect("thread id");
        let scope = ThreadScope {
            tenant_id: TenantId::new("tenant").expect("tenant"),
            user_id: UserId::new("owner").expect("user"),
            agent_id: Some(AgentId::new("agent").expect("agent")),
            project_id: None,
        };
        let record = ThreadRecord::new(
            thread.clone(),
            scope,
            RuntimeId::new("claude-cli").expect("runtime id"),
        );
        engine.store().ensure_thread(&record).await.expect("thread");
        let bridge = CliBridge::new(Duration::from_secs(10));
        register_image_gen_bridge_tools(
            &bridge,
            Arc::new(HostImageGenerator::fixed(generator(dir, mode))),
            dir.join("attachments"),
        );
        let token = bridge.mint_token(
            SessionGrant {
                thread_id: thread,
                run_id: "r1".into(),
            },
            Duration::from_secs(60),
        );
        Self {
            bridge,
            engine,
            token,
        }
    }

    async fn send(&self, method: &str, params: Value) -> Value {
        let body = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
        serve_mcp(
            &self.bridge,
            &self.engine,
            true,
            Some(&format!("Bearer {}", self.token)),
            body.to_string().as_bytes(),
        )
        .await
        .expect("route accepts the call")
        .expect("route answers")
    }

    async fn generate(&self) -> Value {
        let arguments = json!({"prompt": "a lighthouse at dusk", "filename": "lighthouse", "aspect_ratio": "16:9"});
        self.send(
            "tools/call",
            json!({"name": "generate_image", "arguments": arguments}),
        )
        .await["result"]
            .clone()
    }
}

#[tokio::test]
async fn generate_image_lands_a_checked_png_in_the_thread_attachments() {
    let dir = tempfile::tempdir().expect("tempdir");
    let route = Route::new(dir.path(), "png").await;

    let listed = route.send("tools/list", json!({})).await;
    let names: Vec<&str> = listed["result"]["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert!(names.contains(&"generate_image"), "{names:?}");

    let result = route.generate().await;
    assert_eq!(result["isError"], false, "{result}");
    let text = result["content"][0]["text"].as_str().expect("text result");
    let body: Value = serde_json::from_str(text).expect("json result");
    let image = &body["images"][0];
    assert_eq!(image["mime_type"], "image/png");
    assert_eq!(image["filename"], "lighthouse.png");
    assert_eq!(image["storage_key"], "cli-images/generated/lighthouse.png");
    let landed = dir
        .path()
        .join("attachments/cli-images/generated/lighthouse.png");
    let bytes = std::fs::read(&landed).expect("image landed");
    assert!(bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
    assert_eq!(image["size_bytes"], bytes.len());
    assert_eq!(
        Path::new(image["path"].as_str().expect("path")),
        ironclaw_host_os::file::real_path(&landed).expect("canonical")
    );

    // The session's shell command was refused, and its files are gone.
    let log = std::fs::read_to_string(dir.path().join("agy.log")).expect("log");
    assert!(log.contains(r#""optionId":"no""#), "{log}");
    assert!(
        !dir.path()
            .join("profile/antigravity-acp/brain/acp-1")
            .exists()
    );
}

#[tokio::test]
async fn generate_image_refuses_a_non_image_output() {
    let dir = tempfile::tempdir().expect("tempdir");
    let route = Route::new(dir.path(), "svg").await;
    let result = route.generate().await;
    assert_eq!(result["isError"], true, "{result}");
    let text = result["content"][0]["text"].as_str().expect("text");
    assert!(text.contains("no valid PNG, JPEG or WebP"), "{text}");
    assert!(
        !text.contains(dir.path().to_str().expect("utf-8")),
        "{text}"
    );
    let generated = dir.path().join("attachments/cli-images/generated");
    assert!(std::fs::read_dir(&generated).map_or(true, |d| d.count() == 0));
}
