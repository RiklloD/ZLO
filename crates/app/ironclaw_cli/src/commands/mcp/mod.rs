//! `zlo mcp` — connect any stdio MCP client (Claude Code, Codex, …) to the
//! running backend's `POST /api/mcp`.
//!
//! `zlo mcp` (or `zlo mcp serve`) is a stdio-to-HTTP bridge: each
//! newline-delimited JSON-RPC message on stdin is posted to `/api/mcp`, and
//! each JSON-RPC answer is written to stdout as one line. Stdout carries
//! protocol only; diagnostics go to stderr. A transport failure on a request
//! comes back as a JSON-RPC error so the client shows why instead of hanging.
//!
//! By default it talks to this machine's `zlo serve` over loopback with the
//! master WebUI token (the same resolution as `zlo pair`). `--url` points it
//! elsewhere; a non-loopback `--url` needs an explicit `--token`/`--token-env`
//! (a paired device token), so the master token never leaves the machine.
//!
//! `zlo mcp install|uninstall|status` registers the bridge in Claude Code
//! (`~/.claude.json` `mcpServers.zlo`) and Codex (`~/.codex/config.toml`
//! `[mcp_servers.zlo]`) without touching anything else in those files.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Context as _;
use clap::{Args, Subcommand, ValueEnum};
use ironclaw_product_contracts::peer::OUTSIDE_MCP_PATH;
use secrecy::{ExposeSecret, SecretString};
use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};

use crate::backend_client::RunningBackend;

mod clients;

use crate::context::RebornCliContext;
use clients::{
    Client, Registration, config_path, install, read_registration, resolve_binary, uninstall,
};

/// `t3_delegate` with `mode="wait"` and approval-gated calls can run for
/// minutes, so the default per-call timeout is generous.
const DEFAULT_TIMEOUT_SECS: u64 = 600;
const SESSION_HEADER: &str = "mcp-session-id";
const SERVER_NAME: &str = "zlo";
/// JSON-RPC "server error" range code for bridge/transport failures.
const TRANSPORT_ERROR_CODE: i64 = -32000;
const PARSE_ERROR_CODE: i64 = -32700;

#[derive(Debug, Args)]
#[command(args_conflicts_with_subcommands = true)]
pub(crate) struct McpCommand {
    #[command(subcommand)]
    action: Option<McpAction>,
    #[command(flatten)]
    serve: BridgeArgs,
}

#[derive(Debug, Subcommand)]
enum McpAction {
    /// Run the stdio MCP bridge (the default when no subcommand is given).
    Serve(BridgeArgs),
    /// Register `zlo mcp` in Claude Code and/or Codex.
    Install(InstallArgs),
    /// Remove the `zlo` MCP server from Claude Code and/or Codex.
    Uninstall(UninstallArgs),
    /// Check the backend's MCP endpoint and where `zlo` is registered.
    Status(StatusArgs),
}

#[derive(Debug, Clone, Args)]
struct BridgeArgs {
    /// Backend origin or full MCP endpoint (default: this machine's `zlo
    /// serve` over loopback). A non-loopback URL needs `--token` or
    /// `--token-env`.
    #[arg(long)]
    url: Option<String>,
    /// Bearer token to send, e.g. a paired device token from `zlo pair`.
    /// Visible in the process list; prefer `--token-env`.
    #[arg(long, conflicts_with = "token_env")]
    token: Option<String>,
    /// Name of an environment variable holding the bearer token.
    #[arg(long)]
    token_env: Option<String>,
    /// Per-call HTTP timeout in seconds.
    #[arg(long, default_value_t = DEFAULT_TIMEOUT_SECS)]
    timeout_secs: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum ClientChoice {
    Claude,
    Codex,
    All,
}

#[derive(Debug, Clone, Args)]
struct ConfigPaths {
    /// Claude Code config file (default `~/.claude.json`).
    #[arg(long)]
    claude_config: Option<PathBuf>,
    /// Codex config file (default `~/.codex/config.toml`).
    #[arg(long)]
    codex_config: Option<PathBuf>,
}

#[derive(Debug, Args)]
struct InstallArgs {
    /// Which client to register in. `all` updates the clients found on this
    /// machine.
    #[arg(long, value_enum, default_value_t = ClientChoice::All)]
    client: ClientChoice,
    /// The `zlo` binary the client should launch (default: this binary).
    #[arg(long)]
    binary: Option<PathBuf>,
    /// Print the planned changes without writing anything.
    #[arg(long)]
    dry_run: bool,
    #[command(flatten)]
    paths: ConfigPaths,
}

#[derive(Debug, Args)]
struct UninstallArgs {
    #[arg(long, value_enum, default_value_t = ClientChoice::All)]
    client: ClientChoice,
    #[arg(long)]
    dry_run: bool,
    #[command(flatten)]
    paths: ConfigPaths,
}

#[derive(Debug, Args)]
struct StatusArgs {
    #[arg(long)]
    json: bool,
    #[command(flatten)]
    paths: ConfigPaths,
    #[command(flatten)]
    bridge: BridgeArgs,
}

impl McpCommand {
    pub(crate) fn execute(self) -> anyhow::Result<()> {
        match self.action {
            None => run_stdio(self.serve),
            Some(McpAction::Serve(args)) => run_stdio(args),
            Some(McpAction::Install(args)) => install(args),
            Some(McpAction::Uninstall(args)) => uninstall(args),
            Some(McpAction::Status(args)) => status(args),
        }
    }
}

fn runtime() -> anyhow::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .context("failed to build tokio runtime for `mcp`")
}

fn local_backend() -> anyhow::Result<RunningBackend> {
    RunningBackend::from_context(&RebornCliContext::resolve_from_env()?)
}

fn run_stdio(args: BridgeArgs) -> anyhow::Result<()> {
    let target = Arc::new(McpTarget::resolve(&args, local_backend)?);
    runtime()?.block_on(async move {
        let stdin = tokio::io::BufReader::new(tokio::io::stdin());
        run_bridge(target, stdin, tokio::io::stdout()).await?;
        Ok(())
    })
}

// ---------------------------------------------------------------------------
// Target resolution
// ---------------------------------------------------------------------------

/// Where the bridge posts, with which bearer, and the session it carries.
pub(crate) struct McpTarget {
    endpoint: String,
    token: SecretString,
    http: reqwest::Client,
    timeout_secs: u64,
    session: Mutex<Option<String>>,
}

impl McpTarget {
    /// `local` is only called when the local master token is actually
    /// needed (no `--url`, or a loopback `--url` without a token).
    fn resolve(
        args: &BridgeArgs,
        local: impl FnOnce() -> anyhow::Result<RunningBackend>,
    ) -> anyhow::Result<Self> {
        let explicit = explicit_token(args)?;
        let timeout = Duration::from_secs(args.timeout_secs.max(1));
        let (endpoint, token, loopback) = match args.url.as_deref() {
            None => {
                let backend = local()?;
                let token = explicit.unwrap_or_else(|| backend.bearer_token().clone());
                (backend.mcp_endpoint(), token, true)
            }
            Some(raw) => {
                let (endpoint, loopback) = endpoint_for(raw)?;
                let token = match explicit {
                    Some(token) => token,
                    None if loopback => local()?.bearer_token().clone(),
                    None => anyhow::bail!(
                        "{raw} is not on this machine; pass --token-env <VAR> (or --token) with a \
                         paired device token from `zlo pair` there. The local master token is \
                         only sent to loopback."
                    ),
                };
                (endpoint, token, loopback)
            }
        };
        let mut builder = reqwest::Client::builder().timeout(timeout);
        if loopback {
            builder = builder.no_proxy();
        }
        let http = builder
            .build()
            .context("could not build the MCP HTTP client")?;
        Ok(Self {
            endpoint,
            token,
            http,
            timeout_secs: timeout.as_secs(),
            session: Mutex::new(None),
        })
    }

    fn session(&self) -> Option<String> {
        self.session.lock().ok().and_then(|guard| guard.clone())
    }

    fn set_session(&self, id: String) {
        if let Ok(mut guard) = self.session.lock() {
            *guard = Some(id);
        }
    }

    /// Post one JSON-RPC message; the JSON-RPC values to emit, or why the
    /// call failed (never containing the token).
    async fn forward(&self, message: &str) -> Result<Vec<Value>, String> {
        let mut request = self
            .http
            .post(&self.endpoint)
            .bearer_auth(self.token.expose_secret())
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .header(
                reqwest::header::ACCEPT,
                "application/json, text/event-stream",
            )
            .body(message.to_owned());
        if let Some(session) = self.session() {
            request = request.header(SESSION_HEADER, session);
        }
        let response = request.send().await.map_err(|error| {
            let origin = self.endpoint.trim_end_matches(OUTSIDE_MCP_PATH);
            if error.is_timeout() {
                format!(
                    "ZLO at {origin} did not answer within {}s",
                    self.timeout_secs
                )
            } else if error.is_connect() {
                format!(
                    "ZLO backend is not running at {origin}; start it with `zlo serve` \
                     ({})",
                    error_chain(&error)
                )
            } else {
                format!("could not reach ZLO at {origin}: {}", error_chain(&error))
            }
        })?;
        if let Some(id) = response
            .headers()
            .get(SESSION_HEADER)
            .and_then(|value| value.to_str().ok())
            .filter(|value| !value.is_empty())
        {
            self.set_session(id.to_owned());
        }
        let status = response.status();
        let is_sse = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.starts_with("text/event-stream"));
        if status == reqwest::StatusCode::ACCEPTED || status == reqwest::StatusCode::NO_CONTENT {
            return Ok(Vec::new());
        }
        let body = response
            .text()
            .await
            .map_err(|error| format!("ZLO's answer was cut off: {}", error_chain(&error)))?;
        if status.is_success() {
            return if is_sse {
                Ok(sse_messages(&body))
            } else if body.trim().is_empty() {
                Ok(Vec::new())
            } else {
                serde_json::from_str::<Value>(&body)
                    .map(|value| vec![value])
                    .map_err(|_| format!("ZLO answered HTTP {status} with a non-JSON body"))
            };
        }
        // A JSON-RPC error body on a non-2xx status is still the answer.
        if let Ok(value) = serde_json::from_str::<Value>(&body)
            && value.get("jsonrpc").is_some()
        {
            return Ok(vec![value]);
        }
        Err(match status {
            reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::FORBIDDEN => format!(
                "ZLO rejected the token ({status}). For this machine check {} or the \
                 webui-token file; for a paired device run `zlo pair` again.",
                crate::webui_token::default_env_token_var()
            ),
            reqwest::StatusCode::NOT_FOUND => format!(
                "{} has no MCP route; update and restart `zlo serve`",
                self.endpoint
            ),
            _ => format!("ZLO answered HTTP {status}"),
        })
    }
}

fn explicit_token(args: &BridgeArgs) -> anyhow::Result<Option<SecretString>> {
    if let Some(token) = args.token.as_deref() {
        let token = token.trim();
        anyhow::ensure!(!token.is_empty(), "--token is empty");
        return Ok(Some(SecretString::from(token.to_owned())));
    }
    let Some(var) = args.token_env.as_deref() else {
        return Ok(None);
    };
    let value = std::env::var(var)
        .map_err(|_| anyhow::anyhow!("--token-env {var}: that variable is not set"))?;
    let value = value.trim();
    anyhow::ensure!(
        !value.is_empty(),
        "--token-env {var}: that variable is empty"
    );
    Ok(Some(SecretString::from(value.to_owned())))
}

/// The MCP endpoint for `--url` and whether it is loopback. A bare origin
/// gets `/api/mcp`; any other path is used as given.
fn endpoint_for(raw: &str) -> anyhow::Result<(String, bool)> {
    let mut url = reqwest::Url::parse(raw.trim())
        .map_err(|error| anyhow::anyhow!("--url {raw:?} is not a URL: {error}"))?;
    anyhow::ensure!(
        matches!(url.scheme(), "http" | "https"),
        "--url must be http:// or https://"
    );
    anyhow::ensure!(
        url.username().is_empty() && url.password().is_none(),
        "--url must not carry credentials; use --token-env"
    );
    let host = url
        .host_str()
        .ok_or_else(|| anyhow::anyhow!("--url {raw:?} has no host"))?;
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    let loopback = match bare.parse::<std::net::IpAddr>() {
        Ok(ip) => ip.is_loopback(),
        Err(_) => bare.eq_ignore_ascii_case("localhost"),
    };
    if url.path().is_empty() || url.path() == "/" {
        url.set_path(OUTSIDE_MCP_PATH);
    }
    Ok((url.to_string(), loopback))
}

fn error_chain(error: &dyn std::error::Error) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    text
}

/// JSON values from the `data:` fields of an SSE body.
fn sse_messages(body: &str) -> Vec<Value> {
    let mut out = Vec::new();
    let mut data = String::new();
    let flush = |data: &mut String, out: &mut Vec<Value>| {
        if let Ok(value) = serde_json::from_str::<Value>(data) {
            out.push(value);
        }
        data.clear();
    };
    for line in body.lines() {
        if line.is_empty() {
            flush(&mut data, &mut out);
        } else if let Some(rest) = line.strip_prefix("data:") {
            if !data.is_empty() {
                data.push('\n');
            }
            data.push_str(rest.strip_prefix(' ').unwrap_or(rest));
        }
    }
    flush(&mut data, &mut out);
    out
}

// ---------------------------------------------------------------------------
// Stdio bridge
// ---------------------------------------------------------------------------

/// Ids of the requests in a JSON-RPC message (object or batch): the ones
/// that need an answer if the call fails. Notifications and responses to
/// server requests have none.
fn request_ids(message: &Value) -> Vec<Value> {
    let one = |item: &Value| {
        let id = item.get("id")?;
        item.get("method")?;
        (!id.is_null()).then(|| id.clone())
    };
    match message {
        Value::Array(items) => items.iter().filter_map(one).collect(),
        other => one(other).into_iter().collect(),
    }
}

fn error_response(id: Value, code: i64, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

/// Run the bridge until `input` ends and every in-flight call answered;
/// returns `output` (for tests). Requests run concurrently so a long
/// `tools/call` does not block pings or cancellations; `initialize` runs
/// alone so the session id it returns is on every later call.
pub(crate) async fn run_bridge<R, W>(
    target: Arc<McpTarget>,
    input: R,
    output: W,
) -> anyhow::Result<W>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    let writer = tokio::spawn(async move {
        let mut output = output;
        while let Some(line) = rx.recv().await {
            output.write_all(line.as_bytes()).await?;
            output.write_all(b"\n").await?;
            output.flush().await?;
        }
        Ok::<W, std::io::Error>(output)
    });

    let mut in_flight = tokio::task::JoinSet::new();
    let mut lines = input.lines();
    while let Some(line) = lines.next_line().await.context("read MCP stdin")? {
        while in_flight.try_join_next().is_some() {}
        let line = line.trim().to_owned();
        if line.is_empty() {
            continue;
        }
        let message: Value = match serde_json::from_str(&line) {
            Ok(message) => message,
            Err(error) => {
                eprintln!("zlo mcp: ignoring a line that is not JSON ({error})");
                let reply = error_response(Value::Null, PARSE_ERROR_CODE, "parse error");
                tx.send(reply.to_string()).ok(); // silent-ok: writer gone means stdout closed
                continue;
            }
        };
        let ids = request_ids(&message);
        let is_initialize = message.get("method").and_then(Value::as_str) == Some("initialize");
        let call = relay(Arc::clone(&target), line, ids, tx.clone());
        if is_initialize {
            call.await;
        } else {
            in_flight.spawn(call);
        }
    }
    while in_flight.join_next().await.is_some() {}
    drop(tx);
    let output = writer
        .await
        .context("MCP stdout writer stopped")?
        .context("write MCP stdout")?;
    Ok(output)
}

async fn relay(
    target: Arc<McpTarget>,
    line: String,
    ids: Vec<Value>,
    tx: tokio::sync::mpsc::UnboundedSender<String>,
) {
    match target.forward(&line).await {
        Ok(values) => {
            for value in values {
                tx.send(value.to_string()).ok(); // silent-ok: writer gone means stdout closed
            }
        }
        Err(message) => {
            eprintln!("zlo mcp: {message}");
            for id in ids {
                let reply = error_response(id, TRANSPORT_ERROR_CODE, &message);
                tx.send(reply.to_string()).ok(); // silent-ok: writer gone means stdout closed
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Status
// ---------------------------------------------------------------------------

#[derive(Debug, serde::Serialize)]
struct BackendStatus {
    endpoint: Option<String>,
    reachable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    server: Option<Value>,
    tool_count: Option<usize>,
    tools: Vec<String>,
}

#[derive(Debug, serde::Serialize)]
struct ClientStatus {
    client: &'static str,
    config_path: String,
    registered: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    registration: Option<Registration>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

#[derive(Debug, serde::Serialize)]
struct StatusReport {
    binary: Option<String>,
    backend: BackendStatus,
    clients: Vec<ClientStatus>,
}

fn rpc_result(values: &[Value], id: i64) -> Result<&Value, String> {
    let answer = values
        .iter()
        .find(|value| value.get("id").and_then(Value::as_i64) == Some(id))
        .ok_or_else(|| "no JSON-RPC answer".to_owned())?;
    if let Some(error) = answer.get("error") {
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("error");
        return Err(format!("MCP error: {message}"));
    }
    answer
        .get("result")
        .ok_or_else(|| "JSON-RPC answer has no result".to_owned())
}

async fn probe(target: &McpTarget) -> BackendStatus {
    let mut status = BackendStatus {
        endpoint: Some(target.endpoint.clone()),
        reachable: false,
        error: None,
        server: None,
        tool_count: None,
        tools: Vec::new(),
    };
    let initialize = json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": {"name": "zlo-mcp-status", "version": env!("CARGO_PKG_VERSION")}
        }
    });
    let init = match target.forward(&initialize.to_string()).await {
        Ok(values) => values,
        Err(error) => {
            status.error = Some(error);
            return status;
        }
    };
    status.reachable = true;
    match rpc_result(&init, 1) {
        Ok(result) => status.server = result.get("serverInfo").cloned(),
        Err(error) => {
            status.error = Some(error);
            return status;
        }
    }
    let initialized = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
    if let Err(error) = target.forward(&initialized.to_string()).await {
        status.error = Some(error);
        return status;
    }
    let list = json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"});
    match target
        .forward(&list.to_string())
        .await
        .and_then(|values| rpc_result(&values, 2).cloned())
    {
        Ok(result) => {
            status.tools = result
                .get("tools")
                .and_then(Value::as_array)
                .map(|tools| {
                    tools
                        .iter()
                        .filter_map(|tool| tool.get("name").and_then(Value::as_str))
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default();
            status.tool_count = Some(status.tools.len());
        }
        Err(error) => status.error = Some(error),
    }
    status
}

fn client_statuses(paths: &ConfigPaths) -> Vec<ClientStatus> {
    [Client::Claude, Client::Codex]
        .into_iter()
        .map(|client| {
            let (path, registration, error) = match config_path(client, paths) {
                Ok((path, _)) => match read_registration(client, &path) {
                    Ok(registration) => (path.display().to_string(), registration, None),
                    Err(error) => (path.display().to_string(), None, Some(format!("{error:#}"))),
                },
                Err(error) => (String::new(), None, Some(format!("{error:#}"))),
            };
            ClientStatus {
                client: client.key(),
                config_path: path,
                registered: registration.is_some(),
                registration,
                error,
            }
        })
        .collect()
}

fn status(args: StatusArgs) -> anyhow::Result<()> {
    let backend = match McpTarget::resolve(&args.bridge, local_backend) {
        Ok(target) => runtime()?.block_on(probe(&target)),
        Err(error) => BackendStatus {
            endpoint: None,
            reachable: false,
            error: Some(format!("{error:#}")),
            server: None,
            tool_count: None,
            tools: Vec::new(),
        },
    };
    let report = StatusReport {
        binary: resolve_binary(None).ok(),
        backend,
        clients: client_statuses(&args.paths),
    };
    if args.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(());
    }
    print!("{}", render_status(&report));
    Ok(())
}

fn render_status(report: &StatusReport) -> String {
    let mut out = String::new();
    let backend = &report.backend;
    let endpoint = backend.endpoint.as_deref().unwrap_or("(unresolved)");
    if backend.reachable && backend.error.is_none() {
        out.push_str(&format!(
            "Backend: reachable at {endpoint}, {} tools\n",
            backend.tool_count.unwrap_or(0)
        ));
    } else if backend.reachable {
        out.push_str(&format!(
            "Backend: reachable at {endpoint}, but {}\n",
            backend.error.as_deref().unwrap_or("MCP failed")
        ));
    } else {
        out.push_str(&format!(
            "Backend: not reachable ({})\n",
            backend.error.as_deref().unwrap_or("unknown error")
        ));
    }
    for client in &report.clients {
        let label = match client.client {
            "claude" => Client::Claude.label(),
            _ => Client::Codex.label(),
        };
        let line = match (&client.registration, &client.error) {
            (_, Some(error)) => format!("{label}: could not read config ({error})"),
            (Some(registration), None) => {
                let command = registration.command.as_deref().unwrap_or("(no command)");
                let stale = report
                    .binary
                    .as_deref()
                    .is_some_and(|binary| binary != command);
                format!(
                    "{label}: registered in {} → {command} {}{}",
                    client.config_path,
                    registration.args.join(" "),
                    if stale { " (not this binary)" } else { "" }
                )
            }
            (None, None) => format!(
                "{label}: not registered in {} (run `zlo mcp install`)",
                client.config_path
            ),
        };
        out.push_str(&line);
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    use clients::edit_config;

    fn bridge_args(url: &str, token: Option<&str>) -> BridgeArgs {
        BridgeArgs {
            url: Some(url.to_owned()),
            token: token.map(str::to_owned),
            token_env: None,
            timeout_secs: 5,
        }
    }

    fn no_local() -> anyhow::Result<RunningBackend> {
        panic!("the local master token must not be resolved here")
    }

    #[test]
    fn non_loopback_url_refuses_the_master_token() {
        let error = McpTarget::resolve(&bridge_args("https://box.tail1234.ts.net", None), no_local)
            .err()
            .expect("refused");
        assert!(format!("{error}").contains("--token-env"), "{error}");
        // `localhost`/127.x/::1 count as loopback; LAN addresses do not.
        assert!(endpoint_for("http://localhost:3000").expect("ok").1);
        assert!(endpoint_for("http://[::1]:3000").expect("ok").1);
        assert!(!endpoint_for("http://192.168.1.5:3000").expect("ok").1);
        assert!(!endpoint_for("http://127.0.0.1.evil.example").expect("ok").1);
        assert!(endpoint_for("ftp://127.0.0.1").is_err());
        assert!(endpoint_for("http://user:pw@127.0.0.1").is_err());
        // A remote URL with an explicit token never touches local config.
        let target =
            McpTarget::resolve(&bridge_args("https://box.example/", Some("dev")), no_local)
                .expect("explicit token works");
        assert_eq!(target.endpoint, "https://box.example/api/mcp");
        let target = McpTarget::resolve(
            &bridge_args("https://box.example/custom/mcp", Some("dev")),
            no_local,
        )
        .expect("full endpoint");
        assert_eq!(target.endpoint, "https://box.example/custom/mcp");
    }

    #[test]
    fn sse_bodies_yield_each_data_event() {
        let body = "event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\n\n: ping\n\ndata: {\"jsonrpc\":\"2.0\",\"id\":2,\n data: \"result\":{}}\n";
        let values = sse_messages(body);
        assert_eq!(values.len(), 1, "malformed second event dropped");
        assert_eq!(values[0]["id"], 1);
    }

    #[test]
    fn cli_parses_bare_mcp_and_subcommands() {
        #[derive(Debug, Parser)]
        struct Cli {
            #[command(subcommand)]
            command: crate::commands::Command,
        }
        let parse = |args: &[&str]| Cli::try_parse_from(args).map(|cli| cli.command);
        assert!(matches!(
            parse(&["zlo", "mcp"]),
            Ok(crate::commands::Command::Mcp(McpCommand {
                action: None,
                ..
            }))
        ));
        assert!(matches!(
            parse(&["zlo", "mcp", "--url", "http://127.0.0.1:1"]),
            Ok(crate::commands::Command::Mcp(McpCommand {
                action: None,
                ..
            }))
        ));
        assert!(matches!(
            parse(&["zlo", "mcp", "serve", "--timeout-secs", "30"]),
            Ok(crate::commands::Command::Mcp(McpCommand {
                action: Some(McpAction::Serve(BridgeArgs {
                    timeout_secs: 30,
                    ..
                })),
                ..
            }))
        ));
        assert!(matches!(
            parse(&["zlo", "mcp", "install", "--client", "codex", "--dry-run"]),
            Ok(crate::commands::Command::Mcp(McpCommand {
                action: Some(McpAction::Install(InstallArgs {
                    client: ClientChoice::Codex,
                    dry_run: true,
                    ..
                })),
                ..
            }))
        ));
        assert!(parse(&["zlo", "mcp", "status", "--json"]).is_ok());
        assert!(parse(&["zlo", "mcp", "--token", "a", "--token-env", "B"]).is_err());
    }

    // --- config files ------------------------------------------------------

    #[test]
    fn status_reads_registrations_and_renders() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = ConfigPaths {
            claude_config: Some(dir.path().join("claude.json")),
            codex_config: Some(dir.path().join("config.toml")),
        };
        let (claude, _) = config_path(Client::Claude, &paths).expect("path");
        edit_config(
            Client::Claude,
            &claude,
            &clients::Edit::Install {
                command: "/opt/zlo",
            },
            false,
        )
        .expect("install");
        let clients = client_statuses(&paths);
        assert!(clients[0].registered);
        assert_eq!(
            clients[0]
                .registration
                .as_ref()
                .and_then(|r| r.command.as_deref()),
            Some("/opt/zlo")
        );
        assert!(!clients[1].registered);

        let report = StatusReport {
            binary: Some("/other/zlo".into()),
            backend: BackendStatus {
                endpoint: Some("http://127.0.0.1:3000/api/mcp".into()),
                reachable: true,
                error: None,
                server: None,
                tool_count: Some(2),
                tools: vec!["t3_thread_list".into(), "t3_delegate".into()],
            },
            clients,
        };
        let text = render_status(&report);
        assert!(text.contains("2 tools"), "{text}");
        assert!(text.contains("Claude Code: registered"), "{text}");
        assert!(text.contains("(not this binary)"), "{text}");
        assert!(text.contains("Codex: not registered"), "{text}");
    }
}
