//! Persistent, lazy-started Language Server Protocol (LSP 3.17) diagnostics
//! manager for post-edit feedback (OpenCode-style `touchFile` + debounce).
//!
//! Design:
//! - Language servers are **lazy-started** on the first edit of a matching file
//!   extension and **kept alive** in a pool keyed by `(workspace_root, server_id)`.
//! - A background reader task continuously consumes `Content-Length` JSON-RPC
//!   2.0 frames, answers server-initiated requests (`workspace/configuration`,
//!   `window/workDoneProgress/create`, `client/registerCapability`) so real
//!   servers (`rust-analyzer`, `typescript-language-server`, `pyright`, `gopls`)
//!   never stall, and caches `textDocument/publishDiagnostics` per file URI.
//! - On every successful `builtin.write_file` / `builtin.apply_patch`,
//!   [`LspManager::touch_file`] sends `didOpen` (first touch) or `didChange` +
//!   `didSave` + `workspace/didChangeWatchedFiles` (subsequent touches), then
//!   waits for diagnostics with a short debounce (~150 ms) and a hard timeout
//!   (~3 s) so a busy server never blocks the agent loop.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{Mutex as AsyncMutex, broadcast, oneshot};

/// Debounce window after a `publishDiagnostics` notification arrives, allowing
/// multi-pass servers (syntax pass followed by type-check pass) to settle.
const DIAGNOSTICS_DEBOUNCE: Duration = Duration::from_millis(150);
/// Hard ceiling on waiting for diagnostics after a file edit so a cold or
/// indexing server never stalls the agent turn.
const DIAGNOSTICS_WAIT_TIMEOUT: Duration = Duration::from_secs(3);
/// Timeout for the one-time `initialize` handshake when spawning a server.
const INITIALIZE_TIMEOUT: Duration = Duration::from_secs(10);
/// Maximum incoming LSP frame size (4 MiB).
const MAX_LSP_FRAME_BYTES: usize = 4 * 1024 * 1024;
/// Cap on error diagnostics appended to a single edit's model-visible output.
const MAX_REPORTED_DIAGNOSTICS: usize = 20;

/// Declarative language-server launch specification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LspServerSpec {
    pub id: String,
    pub language_id: String,
    pub binary: String,
    pub args: Vec<String>,
}

/// Resolve the default language server for `path` based on its extension.
pub fn server_spec_for_path(path: &Path) -> Option<LspServerSpec> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "rs" => Some(LspServerSpec {
            id: "rust-analyzer".into(),
            language_id: "rust".into(),
            binary: "rust-analyzer".into(),
            args: Vec::new(),
        }),
        "ts" => Some(LspServerSpec {
            id: "typescript".into(),
            language_id: "typescript".into(),
            binary: "typescript-language-server".into(),
            args: vec!["--stdio".into()],
        }),
        "tsx" => Some(LspServerSpec {
            id: "typescript".into(),
            language_id: "typescriptreact".into(),
            binary: "typescript-language-server".into(),
            args: vec!["--stdio".into()],
        }),
        "js" => Some(LspServerSpec {
            id: "typescript".into(),
            language_id: "javascript".into(),
            binary: "typescript-language-server".into(),
            args: vec!["--stdio".into()],
        }),
        "jsx" => Some(LspServerSpec {
            id: "typescript".into(),
            language_id: "javascriptreact".into(),
            binary: "typescript-language-server".into(),
            args: vec!["--stdio".into()],
        }),
        "py" => Some(LspServerSpec {
            id: "pyright".into(),
            language_id: "python".into(),
            binary: "pyright-langserver".into(),
            args: vec!["--stdio".into()],
        }),
        "go" => Some(LspServerSpec {
            id: "gopls".into(),
            language_id: "go".into(),
            binary: "gopls".into(),
            args: Vec::new(),
        }),
        _ => None,
    }
}

/// LSP diagnostic severity (mirrors LSP 3.17 `DiagnosticSeverity`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagnosticSeverity {
    Error = 1,
    Warning = 2,
    Information = 3,
    Hint = 4,
}

impl DiagnosticSeverity {
    fn from_lsp(code: u64) -> Self {
        match code {
            1 => Self::Error,
            2 => Self::Warning,
            3 => Self::Information,
            _ => Self::Hint,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Error => "ERROR",
            Self::Warning => "WARN",
            Self::Information => "INFO",
            Self::Hint => "HINT",
        }
    }
}

/// One parsed LSP diagnostic.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LspDiagnostic {
    /// 1-based line number.
    pub line: u32,
    /// 1-based column number.
    pub column: u32,
    pub severity: DiagnosticSeverity,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
}

/// Format error-severity diagnostics into a compact `<file_diagnostics>` block
/// for inline tool output (mirrors OpenCode's post-edit error reporting).
pub fn format_error_diagnostics(
    scoped_path: &str,
    diagnostics: &[LspDiagnostic],
) -> Option<String> {
    let mut errors: Vec<&LspDiagnostic> = diagnostics
        .iter()
        .filter(|d| d.severity == DiagnosticSeverity::Error)
        .collect();
    if errors.is_empty() {
        return None;
    }
    errors.sort_by_key(|d| (d.line, d.column));
    let total = errors.len();
    let shown = total.min(MAX_REPORTED_DIAGNOSTICS);
    let mut out =
        format!("This file has errors, please fix:\n<file_diagnostics path=\"{scoped_path}\">\n");
    for d in errors.iter().take(shown) {
        let code_part = d
            .code
            .as_deref()
            .map(|c| format!(" ({c})"))
            .unwrap_or_default();
        out.push_str(&format!(
            "{} [{}:{}]{} {}\n",
            d.severity.label(),
            d.line,
            d.column,
            code_part,
            d.message.replace('\n', " ")
        ));
    }
    if total > shown {
        out.push_str(&format!("... and {} more error(s)\n", total - shown));
    }
    out.push_str("</file_diagnostics>");
    Some(out)
}

type ClientPool = Arc<AsyncMutex<HashMap<(PathBuf, String), Arc<LspClient>>>>;

/// Persistent pool of warm LSP clients keyed by `(workspace_root, server_id)`.
#[derive(Clone)]
pub struct LspManager {
    clients: ClientPool,
    overrides: Arc<Mutex<HashMap<String, LspServerSpec>>>,
    debounce: Duration,
    wait_timeout: Duration,
}

impl Default for LspManager {
    fn default() -> Self {
        Self {
            clients: Arc::new(AsyncMutex::new(HashMap::new())),
            overrides: Arc::new(Mutex::new(HashMap::new())),
            debounce: DIAGNOSTICS_DEBOUNCE,
            wait_timeout: DIAGNOSTICS_WAIT_TIMEOUT,
        }
    }
}

impl std::fmt::Debug for LspManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LspManager")
            .field("debounce", &self.debounce)
            .field("wait_timeout", &self.wait_timeout)
            .finish()
    }
}

impl LspManager {
    pub fn new() -> Self {
        Self::default()
    }

    #[cfg(test)]
    pub(crate) fn with_timing(debounce: Duration, wait_timeout: Duration) -> Self {
        Self {
            debounce,
            wait_timeout,
            ..Self::default()
        }
    }

    /// Register a custom server spec for a file extension (e.g. `"rs"`).
    pub fn register_extension_override(&self, extension: impl Into<String>, spec: LspServerSpec) {
        if let Ok(mut guard) = self.overrides.lock() {
            guard.insert(extension.into().to_ascii_lowercase(), spec);
        }
    }

    fn resolve_spec(&self, file_path: &Path) -> Option<LspServerSpec> {
        let ext = file_path.extension()?.to_str()?.to_ascii_lowercase();
        if let Ok(guard) = self.overrides.lock()
            && let Some(spec) = guard.get(&ext)
        {
            return Some(spec.clone());
        }
        server_spec_for_path(file_path)
    }

    /// Notify the warm LSP server for `file_path` that it was created or edited
    /// and (when `wait_for_diagnostics` is true) wait through the debounce
    /// window for fresh `publishDiagnostics`.
    ///
    /// Advisory: returns an empty `Vec` if no server is installed for this file
    /// type, if the server fails to spawn, or if it times out.
    pub async fn touch_file(
        &self,
        workspace_root: &Path,
        file_path: &Path,
        wait_for_diagnostics: bool,
    ) -> Vec<LspDiagnostic> {
        let Some(spec) = self.resolve_spec(file_path) else {
            return Vec::new();
        };
        let Ok(content) = tokio::fs::read_to_string(file_path).await else {
            return Vec::new();
        };
        let Some(client) = self.get_or_spawn_client(workspace_root, &spec).await else {
            return Vec::new();
        };
        client
            .touch_file(
                file_path,
                &spec.language_id,
                &content,
                wait_for_diagnostics,
                self.debounce,
                self.wait_timeout,
            )
            .await
    }

    /// Return the latest cached diagnostics for `file_path` without sending a
    /// new edit notification.
    pub async fn cached_diagnostics(
        &self,
        workspace_root: &Path,
        file_path: &Path,
    ) -> Vec<LspDiagnostic> {
        let Some(spec) = self.resolve_spec(file_path) else {
            return Vec::new();
        };
        let key = (workspace_root.to_path_buf(), spec.id);
        let client = {
            let guard = self.clients.lock().await;
            guard.get(&key).cloned()
        };
        let Some(client) = client else {
            return Vec::new();
        };
        client.cached_diagnostics(&file_uri(file_path))
    }

    async fn get_or_spawn_client(
        &self,
        workspace_root: &Path,
        spec: &LspServerSpec,
    ) -> Option<Arc<LspClient>> {
        let key = (workspace_root.to_path_buf(), spec.id.clone());
        {
            let mut guard = self.clients.lock().await;
            if let Some(existing) = guard.get(&key) {
                if existing.is_alive() {
                    return Some(Arc::clone(existing));
                }
                guard.remove(&key);
            }
        }

        let binary_path = resolve_binary(&spec.binary)?;
        let client = match LspClient::spawn(&binary_path, &spec.args, workspace_root).await {
            Ok(client) => Arc::new(client),
            Err(error) => {
                tracing::debug!(
                    server = %spec.id,
                    error = %error,
                    "LSP server failed to start; skipping diagnostics"
                );
                return None;
            }
        };

        let mut guard = self.clients.lock().await;
        if let Some(existing) = guard.get(&key)
            && existing.is_alive()
        {
            return Some(Arc::clone(existing));
        }
        guard.insert(key, Arc::clone(&client));
        Some(client)
    }
}

type PendingRequests = Arc<Mutex<HashMap<i64, oneshot::Sender<Value>>>>;

struct LspClient {
    stdin: Arc<AsyncMutex<tokio::process::ChildStdin>>,
    next_id: AtomicI64,
    pending: PendingRequests,
    diagnostics: Arc<Mutex<HashMap<String, Vec<LspDiagnostic>>>>,
    versions: Arc<Mutex<HashMap<String, i32>>>,
    diag_tx: broadcast::Sender<String>,
    alive: Arc<AtomicBool>,
    _child: Arc<AsyncMutex<Child>>,
}

impl LspClient {
    fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Acquire)
    }

    fn cached_diagnostics(&self, uri: &str) -> Vec<LspDiagnostic> {
        self.diagnostics
            .lock()
            .ok()
            .and_then(|g| g.get(uri).cloned())
            .unwrap_or_default()
    }

    async fn spawn(binary: &Path, args: &[String], workspace_root: &Path) -> Result<Self, String> {
        let mut child = Command::new(binary)
            .args(args)
            .current_dir(workspace_root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| format!("spawn failed: {e}"))?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "LSP stdin unavailable".to_string())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "LSP stdout unavailable".to_string())?;

        let stdin = Arc::new(AsyncMutex::new(stdin));
        let pending: PendingRequests = Arc::new(Mutex::new(HashMap::new()));
        let diagnostics: Arc<Mutex<HashMap<String, Vec<LspDiagnostic>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let versions: Arc<Mutex<HashMap<String, i32>>> = Arc::new(Mutex::new(HashMap::new()));
        let (diag_tx, _) = broadcast::channel::<String>(64);
        let alive = Arc::new(AtomicBool::new(true));

        let reader_stdin = Arc::clone(&stdin);
        let reader_pending = Arc::clone(&pending);
        let reader_diags = Arc::clone(&diagnostics);
        let reader_tx = diag_tx.clone();
        let reader_alive = Arc::clone(&alive);
        let root_uri = file_uri(workspace_root);
        let root_uri_for_reader = root_uri.clone();

        tokio::spawn(async move {
            let mut reader = BufReader::new(stdout);
            while let Ok(Some(msg)) = read_lsp_frame(&mut reader).await {
                // Response to a client-initiated request.
                if msg.get("method").is_none()
                    && let Some(id) = msg.get("id").and_then(Value::as_i64)
                {
                    let tx = reader_pending.lock().ok().and_then(|mut g| g.remove(&id));
                    if let Some(tx) = tx
                        && tx.send(msg).is_err()
                    {
                        tracing::debug!("LSP response waiter dropped before reply arrived");
                    }
                    continue;
                }

                let method = msg
                    .get("method")
                    .and_then(Value::as_str)
                    .unwrap_or_default();

                // Server-initiated request: reply immediately so the server never blocks.
                if let Some(id) = msg.get("id") {
                    let result = match method {
                        "workspace/configuration" => {
                            let count = msg
                                .get("params")
                                .and_then(|p| p.get("items"))
                                .and_then(Value::as_array)
                                .map_or(1, Vec::len);
                            Value::Array(vec![Value::Null; count])
                        }
                        "workspace/workspaceFolders" => json!([{
                            "uri": root_uri_for_reader,
                            "name": "workspace"
                        }]),
                        _ => Value::Null,
                    };
                    let mut guard = reader_stdin.lock().await;
                    if let Err(e) = write_lsp_frame(
                        &mut *guard,
                        &json!({ "jsonrpc": "2.0", "id": id, "result": result }),
                    )
                    .await
                    {
                        tracing::debug!(error = %e, method, "failed replying to LSP server request");
                    }
                    continue;
                }

                // Server notification: capture publishDiagnostics.
                if method == "textDocument/publishDiagnostics"
                    && let Some(params) = msg.get("params")
                    && let Some((uri, parsed)) = parse_publish_diagnostics(params)
                {
                    if let Ok(mut g) = reader_diags.lock() {
                        g.insert(uri.clone(), parsed);
                    }
                    if reader_tx.send(uri).is_err() {
                        // No active touch_file waiter; diagnostics remain cached for future reads.
                    }
                }
            }
            reader_alive.store(false, Ordering::Release);
        });

        let client = Self {
            stdin,
            next_id: AtomicI64::new(1),
            pending,
            diagnostics,
            versions,
            diag_tx,
            alive,
            _child: Arc::new(AsyncMutex::new(child)),
        };

        // Run LSP initialize handshake once.
        let init_result = client
            .request(
                "initialize",
                json!({
                    "processId": std::process::id(),
                    "rootUri": root_uri,
                    "workspaceFolders": [{ "uri": root_uri, "name": "workspace" }],
                    "capabilities": {
                        "textDocument": {
                            "synchronization": {
                                "didSave": true,
                                "dynamicRegistration": false
                            },
                            "publishDiagnostics": {
                                "versionSupport": true
                            }
                        },
                        "workspace": {
                            "didChangeWatchedFiles": {
                                "dynamicRegistration": false
                            }
                        }
                    }
                }),
                INITIALIZE_TIMEOUT,
            )
            .await;
        if let Err(e) = init_result {
            client.alive.store(false, Ordering::Release);
            return Err(format!("initialize failed: {e}"));
        }
        client.notify("initialized", json!({})).await?;
        Ok(client)
    }

    async fn request(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        if let Ok(mut guard) = self.pending.lock() {
            guard.insert(id, tx);
        }
        {
            let mut guard = self.stdin.lock().await;
            write_lsp_frame(
                &mut *guard,
                &json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }),
            )
            .await?;
        }
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(val)) => Ok(val),
            Ok(Err(_)) => Err("LSP server closed connection".into()),
            Err(_) => {
                if let Ok(mut guard) = self.pending.lock() {
                    guard.remove(&id);
                }
                Err("LSP request timed out".into())
            }
        }
    }

    async fn notify(&self, method: &str, params: Value) -> Result<(), String> {
        let mut guard = self.stdin.lock().await;
        write_lsp_frame(
            &mut *guard,
            &json!({ "jsonrpc": "2.0", "method": method, "params": params }),
        )
        .await
    }

    async fn touch_file(
        &self,
        file_path: &Path,
        language_id: &str,
        content: &str,
        wait_for_diagnostics: bool,
        debounce: Duration,
        wait_timeout: Duration,
    ) -> Vec<LspDiagnostic> {
        let uri = file_uri(file_path);
        // Subscribe BEFORE sending didOpen/didChange so we never miss a fast
        // `publishDiagnostics` notification.
        let mut rx = self.diag_tx.subscribe();

        let next_version = {
            let mut guard = match self.versions.lock() {
                Ok(g) => g,
                Err(_) => return Vec::new(),
            };
            let entry = guard.entry(uri.clone()).or_insert(0);
            *entry += 1;
            *entry
        };

        let send_res = if next_version == 1 {
            self.notify(
                "textDocument/didOpen",
                json!({
                    "textDocument": {
                        "uri": uri,
                        "languageId": language_id,
                        "version": next_version,
                        "text": content,
                    }
                }),
            )
            .await
        } else {
            let changed = self
                .notify(
                    "textDocument/didChange",
                    json!({
                        "textDocument": { "uri": uri, "version": next_version },
                        "contentChanges": [{ "text": content }],
                    }),
                )
                .await;
            if let Err(e) = self
                .notify(
                    "textDocument/didSave",
                    json!({
                        "textDocument": { "uri": uri },
                        "text": content,
                    }),
                )
                .await
            {
                tracing::debug!(error = %e, "LSP didSave notification failed");
            }
            if let Err(e) = self
                .notify(
                    "workspace/didChangeWatchedFiles",
                    json!({
                        "changes": [{ "uri": uri, "type": 2 }]
                    }),
                )
                .await
            {
                tracing::debug!(error = %e, "LSP didChangeWatchedFiles notification failed");
            }
            changed
        };

        if send_res.is_err() {
            self.alive.store(false, Ordering::Release);
            return Vec::new();
        }

        if wait_for_diagnostics {
            let deadline = tokio::time::Instant::now() + wait_timeout;
            let mut got_update = false;
            loop {
                let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                if remaining.is_zero() {
                    break;
                }
                let wait_for = if got_update {
                    debounce.min(remaining)
                } else {
                    remaining
                };
                match tokio::time::timeout(wait_for, rx.recv()).await {
                    Ok(Ok(updated_uri)) if updated_uri == uri => {
                        got_update = true;
                    }
                    Ok(Ok(_)) => {
                        // Diagnostic burst for another file; keep waiting.
                    }
                    Ok(Err(broadcast::error::RecvError::Lagged(_))) => {
                        got_update = true;
                    }
                    Ok(Err(broadcast::error::RecvError::Closed)) => break,
                    Err(_) => {
                        // Debounce window settled (if got_update) or hard timeout hit.
                        break;
                    }
                }
            }
        }

        self.cached_diagnostics(&uri)
    }
}

fn resolve_binary(name: &str) -> Option<PathBuf> {
    let direct = Path::new(name);
    if direct.is_absolute() && direct.is_file() {
        return Some(direct.to_path_buf());
    }
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    if let Some(home) = dirs::home_dir() {
        dirs.push(home.join(".cargo/bin"));
        dirs.push(home.join(".local/bin"));
        dirs.push(home.join(".bun/bin"));
        dirs.push(home.join(".volta/bin"));
        dirs.push(home.join(".npm-global/bin"));
        dirs.push(home.join("Library/pnpm"));
        dirs.push(home.join("go/bin"));
    }
    dirs.push(PathBuf::from("/opt/homebrew/bin"));
    dirs.push(PathBuf::from("/usr/local/bin"));
    dirs.into_iter()
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
}

fn file_uri(path: &Path) -> String {
    let abs = std::fs::canonicalize(path).unwrap_or_else(|_| {
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            std::env::current_dir()
                .map(|cwd| cwd.join(path))
                .unwrap_or_else(|_| path.to_path_buf())
        }
    });
    let raw = abs.to_string_lossy();
    let encoded: String = raw
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect();
    format!("file://{encoded}")
}

async fn write_lsp_frame<W: tokio::io::AsyncWrite + Unpin>(
    writer: &mut W,
    body: &Value,
) -> Result<(), String> {
    let payload = serde_json::to_vec(body).map_err(|e| e.to_string())?;
    let header = format!("Content-Length: {}\r\n\r\n", payload.len());
    writer
        .write_all(header.as_bytes())
        .await
        .map_err(|e| e.to_string())?;
    writer
        .write_all(&payload)
        .await
        .map_err(|e| e.to_string())?;
    writer.flush().await.map_err(|e| e.to_string())
}

async fn read_lsp_frame<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
) -> Result<Option<Value>, String> {
    let mut content_length: Option<usize> = None;
    let mut line = String::new();
    loop {
        line.clear();
        let n = reader
            .read_line(&mut line)
            .await
            .map_err(|e| e.to_string())?;
        if n == 0 {
            return Ok(None);
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':')
            && k.eq_ignore_ascii_case("content-length")
            && let Ok(len) = v.trim().parse::<usize>()
        {
            content_length = Some(len);
        }
    }
    let Some(len) = content_length else {
        return Err("missing Content-Length header".into());
    };
    if len > MAX_LSP_FRAME_BYTES {
        return Err(format!("LSP frame exceeds {MAX_LSP_FRAME_BYTES} bytes"));
    }
    let mut buf = vec![0u8; len];
    reader
        .read_exact(&mut buf)
        .await
        .map_err(|e| e.to_string())?;
    let val: Value = serde_json::from_slice(&buf).map_err(|e| e.to_string())?;
    Ok(Some(val))
}

fn parse_publish_diagnostics(params: &Value) -> Option<(String, Vec<LspDiagnostic>)> {
    let uri = params.get("uri").and_then(Value::as_str)?.to_string();
    let items = params.get("diagnostics").and_then(Value::as_array)?;
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let start = item.get("range").and_then(|r| r.get("start"));
        let line = start
            .and_then(|s| s.get("line"))
            .and_then(Value::as_u64)
            .unwrap_or(0)
            .saturating_add(1) as u32;
        let column = start
            .and_then(|s| s.get("character"))
            .and_then(Value::as_u64)
            .unwrap_or(0)
            .saturating_add(1) as u32;
        let severity =
            DiagnosticSeverity::from_lsp(item.get("severity").and_then(Value::as_u64).unwrap_or(1));
        let message = item
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let source = item
            .get("source")
            .and_then(Value::as_str)
            .map(str::to_string);
        let code = item.get("code").and_then(|c| match c {
            Value::String(s) => Some(s.clone()),
            Value::Number(n) => Some(n.to_string()),
            _ => None,
        });
        out.push(LspDiagnostic {
            line,
            column,
            severity,
            message,
            source,
            code,
        });
    }
    Some((uri, out))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_mock_warm_lsp(dir: &Path) -> PathBuf {
        let script = dir.join("mock_warm_lsp.py");
        // Persistent mock LSP server that:
        // - counts how many times it was initialized (via a marker file)
        // - sends a server-initiated `workspace/configuration` request on didOpen
        // - emits a two-burst publishDiagnostics (empty syntax pass, then real
        //   type error 25ms later) to prove debounce waits for the second burst
        // - handles both didOpen and didChange on the SAME warm process!
        std::fs::write(
            &script,
            r#"#!/usr/bin/env python3
import json, os, sys, time

spawn_log = sys.argv[1]

def read_msg():
    length = 0
    while True:
        line = sys.stdin.buffer.readline()
        if not line:
            return None
        s = line.decode("utf-8").strip()
        if not s:
            break
        if s.lower().startswith("content-length:"):
            length = int(s.split(":", 1)[1].strip())
    body = sys.stdin.buffer.read(length)
    return json.loads(body.decode("utf-8"))

def send_msg(obj):
    raw = json.dumps(obj).encode("utf-8")
    sys.stdout.buffer.write(f"Content-Length: {len(raw)}\r\n\r\n".encode("utf-8") + raw)
    sys.stdout.buffer.flush()

def analyze(uri, text):
    # First burst: empty syntax pass
    send_msg({
        "jsonrpc": "2.0",
        "method": "textDocument/publishDiagnostics",
        "params": {"uri": uri, "diagnostics": []}
    })
    time.sleep(0.025)
    diags = []
    if "BROKEN" in text:
        diags.append({
            "range": {"start": {"line": 0, "character": 4}, "end": {"line": 0, "character": 10}},
            "severity": 1,
            "code": "E0308",
            "source": "rustc",
            "message": "mismatched types: found BROKEN"
        })
    send_msg({
        "jsonrpc": "2.0",
        "method": "textDocument/publishDiagnostics",
        "params": {"uri": uri, "diagnostics": diags}
    })

while True:
    msg = read_msg()
    if msg is None:
        break
    method = msg.get("method")
    if method == "initialize":
        with open(spawn_log, "a") as f:
            f.write("init\n")
        send_msg({"jsonrpc": "2.0", "id": msg["id"], "result": {"capabilities": {"textDocumentSync": 1}}})
    elif method == "textDocument/didOpen":
        # Exercise server-initiated request handling too
        send_msg({"jsonrpc": "2.0", "id": 9001, "method": "workspace/configuration", "params": {"items": [{}]}})
        doc = msg["params"]["textDocument"]
        analyze(doc["uri"], doc["text"])
    elif method == "textDocument/didChange":
        uri = msg["params"]["textDocument"]["uri"]
        text = msg["params"]["contentChanges"][0]["text"]
        analyze(uri, text)
"#,
        )
        .expect("write mock lsp");
        script
    }

    #[tokio::test]
    async fn warm_lsp_reuses_single_server_across_edits_and_debounces_multi_burst() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let spawn_log = tmp.path().join("spawns.log");
        let script = write_mock_warm_lsp(tmp.path());
        let file = tmp.path().join("demo.rs");
        std::fs::write(&file, "let x = BROKEN;\n").expect("write broken");

        let manager = LspManager::with_timing(Duration::from_millis(80), Duration::from_secs(5));
        manager.register_extension_override(
            "rs",
            LspServerSpec {
                id: "mock-rust".into(),
                language_id: "rust".into(),
                binary: "python3".into(),
                args: vec![
                    script.to_str().expect("utf8").into(),
                    spawn_log.to_str().expect("utf8").into(),
                ],
            },
        );

        // Edit 1 (didOpen): must debounce past the initial empty burst and
        // return the real E0308 error from burst 2.
        let first = manager.touch_file(tmp.path(), &file, true).await;
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].severity, DiagnosticSeverity::Error);
        assert_eq!(first[0].code.as_deref(), Some("E0308"));
        let formatted =
            format_error_diagnostics("/workspace/demo.rs", &first).expect("formatted errors");
        assert!(formatted.contains("<file_diagnostics path=\"/workspace/demo.rs\">"));
        assert!(formatted.contains("ERROR [1:5] (E0308) mismatched types: found BROKEN"));

        // Edit 2 (didChange on the SAME warm server): fix the error -> diagnostics clear.
        std::fs::write(&file, "let x = 42;\n").expect("write fixed");
        let second = manager.touch_file(tmp.path(), &file, true).await;
        assert!(second.is_empty(), "fixed edit should clear diagnostics");

        // Prove the server was spawned and initialized ONLY ONCE across both edits.
        let spawns = std::fs::read_to_string(&spawn_log).expect("read spawn log");
        assert_eq!(
            spawns.lines().count(),
            1,
            "server must stay warm across edits"
        );
    }
}
