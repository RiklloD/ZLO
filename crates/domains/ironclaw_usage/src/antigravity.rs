//! Antigravity plan quota, as t3code reads it: the ACP sign-in's refresh
//! token (`antigravity-acp/acp_token.json` in the profile IronClaw's driver
//! uses) buys a short-lived access token at the file's own `token_uri`, then
//! `v1internal:retrieveUserQuotaSummary` lists the plan's buckets
//! (`remainingFraction`, `resetTime`, a `5h` / `weekly` window), with
//! `fetchAvailableModels` as the fallback for older accounts. The refreshed
//! access token stays in memory; the file is never written.
//!
//! agy 1.5 writes no `acp_token.json`: a file sign-in of its own
//! (`antigravity-acp/antigravity-oauth-token`) holds an access token and its
//! expiry but no OAuth client, so it is used as is until it expires (t3code
//! #38957).
//!
//! By default agy 1.5 keeps the sign-in in one OS keyring entry instead
//! (go-keyring: service `gemini`, account `antigravity`; the same entry the
//! Antigravity driver in `ironclaw_cli_providers` looks up). Its secret is
//! never read: reading it would show the keychain's access prompt. The
//! entry is only looked up by its attributes, so a keyring-only sign-in
//! reads as signed in with its quota unavailable, never as signed out.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use ironclaw_network::NetworkHttpEgress;
use ironclaw_product_contracts::usage::UsageWindow;
use secrecy::{ExposeSecret, SecretString};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::http::{Fetched, Reading, classify_status, post};

const QUOTA_HOSTS: &[&str] = &[
    "daily-cloudcode-pa.googleapis.com",
    "cloudcode-pa.googleapis.com",
];
const USER_AGENT: &str = "antigravity/hub/1.0.0 (aidev_client; os_type=darwin; cl=963137146)";

/// agy's go-keyring entry (`ironclaw_cli_providers`' `signin` names the same;
/// the two crates are peers, so each test pins the exact lookup to one
/// literal instead of sharing code).
const KEYRING_SERVICE: &str = "gemini";
const KEYRING_ACCOUNT: &str = "antigravity";
const KEYRING_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

pub(crate) const KEYRING_SIGN_IN: &str = "Signed in to Antigravity through the system keychain. \
     Quota lookup is unavailable for keychain sign-ins: ZLO never reads keychain secrets.";

pub struct AntigravityLogin {
    /// Each profile's `antigravity-acp` folder, in order.
    pub(crate) sign_in_dirs: Vec<PathBuf>,
    /// `(fingerprint of the refresh token, access token, expiry millis)`.
    pub(crate) access: Mutex<Option<(String, SecretString, i64)>>,
    /// The tool that looks agy's keyring entry up without reading it
    /// (`/usr/bin/security` on macOS); `None` checks no keyring.
    pub(crate) keyring_tool: Option<PathBuf>,
    /// The `agy` CLI, asked for the quota (`agy usage --json`, agy 1.5.22
    /// and later) once the saved access token has expired: agy renews the
    /// token itself (t3code #47750).
    pub(crate) agy: Option<PathBuf>,
    /// Where each such read makes its own private HOME, removed after it.
    pub(crate) usage_home: PathBuf,
}

/// What a profile's sign-in buys a quota read with.
pub(crate) enum Credential {
    /// The legacy runtime's refreshable sign-in.
    Refreshable(SignIn),
    /// agy 1.5's stored access token, usable until it expires.
    Access {
        token: SecretString,
        expires_ms: i64,
        /// The sign-in file, copied for `agy usage` once the token expires.
        path: PathBuf,
    },
}

pub(crate) struct SignIn {
    client_id: String,
    client_secret: SecretString,
    refresh_token: SecretString,
    token_uri: String,
    project_id: Option<String>,
}

impl AntigravityLogin {
    /// Hermes's profile first (IronClaw's driver signs in there when it
    /// exists), then IronClaw's own.
    pub fn new(home: &Path) -> Self {
        let acp = |dir: PathBuf| dir.join("antigravity-acp");
        Self {
            sign_in_dirs: vec![
                acp(home.join(".hermes/plugin-data/t3code/antigravity/profile")),
                acp(home.join(".ironclaw/antigravity/profile")),
            ],
            access: Mutex::new(None),
            keyring_tool: Some(PathBuf::from("/usr/bin/security"))
                .filter(|tool| cfg!(target_os = "macos") && tool.is_file()),
            agy: crate::probe::find_binary(home, "agy"),
            usage_home: home.join(".ironclaw/antigravity/usage-home"),
        }
    }

    /// Whether agy's keyring entry exists, looked up by its attributes
    /// alone (no `-g`/`-w`: the secret, and its access prompt, stay out).
    async fn keyring_signed_in(&self) -> bool {
        let Some(tool) = &self.keyring_tool else {
            return false;
        };
        let mut command = tokio::process::Command::new(tool);
        command
            .args([
                "find-generic-password",
                "-s",
                KEYRING_SERVICE,
                "-a",
                KEYRING_ACCOUNT,
            ])
            .env_clear()
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true);
        for key in ["HOME", "USER", "LOGNAME", "PATH"] {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        match tokio::time::timeout(KEYRING_TIMEOUT, command.status()).await {
            Ok(Ok(status)) => status.success(),
            Ok(Err(error)) => {
                tracing::debug!(%error, "antigravity keyring lookup did not start");
                false
            }
            Err(_elapsed) => {
                tracing::debug!("antigravity keyring lookup timed out");
                false
            }
        }
    }

    pub(crate) async fn fetch(&self, egress: &dyn NetworkHttpEgress, now_ms: i64) -> Fetched {
        let Some(credential) = self.credential().await else {
            if self.keyring_signed_in().await {
                return Fetched::NotConfigured(KEYRING_SIGN_IN.to_string());
            }
            return Fetched::NotConfigured(
                "Sign in to Antigravity once to see its limits.".to_string(),
            );
        };
        let (access, project_id) = match credential {
            Credential::Refreshable(sign_in) => {
                match self.access_token(egress, &sign_in, now_ms).await {
                    Ok(access) => (access, sign_in.project_id),
                    Err(fetched) => return fetched,
                }
            }
            Credential::Access {
                token, expires_ms, ..
            } if expires_ms > now_ms + 60_000 => (token, None),
            Credential::Access { path, .. } => {
                return match self.cli_usage(&path).await {
                    CliUsage::Windows(windows) => Fetched::Windows(Reading::from(windows)),
                    CliUsage::TooOld => Fetched::Unauthorized(format!(
                        "Antigravity's saved sign-in has expired. Update Antigravity to \
                         {CLI_USAGE_MIN_VERSION} or newer to see limits without a turn, \
                         or start an Antigravity turn to renew it, then refresh."
                    )),
                    CliUsage::Unavailable => Fetched::Unauthorized(
                        "Antigravity's saved sign-in has expired. Start an Antigravity turn \
                         to renew it, then refresh."
                            .to_string(),
                    ),
                };
            }
        };
        let body = match &project_id {
            Some(project) => json!({"project": project}),
            None => json!({}),
        }
        .to_string()
        .into_bytes();
        let headers = vec![
            (
                "Authorization".to_string(),
                format!("Bearer {}", access.expose_secret()),
            ),
            ("Content-Type".to_string(), "application/json".to_string()),
            ("User-Agent".to_string(), USER_AGENT.to_string()),
        ];
        let mut last = Fetched::Error("Antigravity returned no quota.".to_string());
        for (operation, parse) in [
            (
                "retrieveUserQuotaSummary",
                summary_windows as fn(&Value) -> Vec<UsageWindow>,
            ),
            ("fetchAvailableModels", model_windows),
        ] {
            for host in QUOTA_HOSTS {
                let url = format!("https://{host}/v1internal:{operation}");
                let response = match post(egress, host, url, headers.clone(), body.clone()).await {
                    Ok(response) => response,
                    Err(fetched) => {
                        last = fetched;
                        continue;
                    }
                };
                if let Some(fetched) = classify_status(&response) {
                    if matches!(fetched, Fetched::Unauthorized(_)) {
                        self.forget_access();
                    }
                    last = fetched;
                    continue;
                }
                let windows = serde_json::from_slice::<Value>(&response.body)
                    .map(|v| parse(&v))
                    .unwrap_or_default(); // silent-ok: an unreadable body tries the next host
                if !windows.is_empty() {
                    return Fetched::Windows(Reading::from(windows));
                }
            }
        }
        last
    }

    /// The first profile's sign-in: the legacy refreshable token, else
    /// agy 1.5's stored access token.
    async fn credential(&self) -> Option<Credential> {
        for dir in &self.sign_in_dirs {
            if let Some(sign_in) = refreshable(&dir.join("acp_token.json")).await {
                return Some(Credential::Refreshable(sign_in));
            }
            if let Some(access) = cli_access(&dir.join("antigravity-oauth-token")).await {
                return Some(access);
            }
        }
        None
    }
}

/// agy 1.5's file sign-in: `{"token": {"access_token", "expiry"}}`.
pub(crate) async fn cli_access(path: &Path) -> Option<Credential> {
    let bytes = tokio::fs::read(path).await.ok()?; // silent-ok: that profile has no file sign-in
    let Ok(doc) = serde_json::from_slice::<Value>(&bytes) else {
        tracing::debug!(path = %path.display(), "antigravity CLI token file is not JSON");
        return None;
    };
    let token = doc["token"]["access_token"]
        .as_str()
        .filter(|t| !t.is_empty())?;
    let expires_ms = doc["token"]["expiry"]
        .as_str()
        .and_then(|e| chrono::DateTime::parse_from_rfc3339(e).ok()) // silent-ok: no expiry reads as expired
        .map_or(0, |at| at.timestamp_millis());
    Some(Credential::Access {
        token: SecretString::from(token.to_string()),
        expires_ms,
        path: path.to_path_buf(),
    })
}

/// The legacy runtime's `acp_token.json`, when complete.
async fn refreshable(path: &Path) -> Option<SignIn> {
    let bytes = tokio::fs::read(path).await.ok()?; // silent-ok: that profile never signed in
    let Ok(doc) = serde_json::from_slice::<Value>(&bytes) else {
        tracing::debug!(path = %path.display(), "antigravity token file is not JSON");
        return None;
    };
    let field = |key: &str| {
        doc.get(key)
            .and_then(Value::as_str)
            .filter(|v| !v.is_empty())
            .map(str::to_string)
    };
    let (Some(client_id), Some(secret), Some(refresh), Some(token_uri)) = (
        field("client_id"),
        field("client_secret"),
        field("refresh_token"),
        field("token_uri"),
    ) else {
        return None;
    };
    Some(SignIn {
        client_id,
        client_secret: SecretString::from(secret),
        refresh_token: SecretString::from(refresh),
        token_uri,
        project_id: field("project_id"),
    })
}

impl AntigravityLogin {
    async fn access_token(
        &self,
        egress: &dyn NetworkHttpEgress,
        sign_in: &SignIn,
        now_ms: i64,
    ) -> Result<SecretString, Fetched> {
        let fingerprint: String = Sha256::digest(sign_in.refresh_token.expose_secret().as_bytes())
            .iter()
            .take(8)
            .map(|b| format!("{b:02x}"))
            .collect();
        if let Ok(cache) = self.access.lock()
            && let Some((fp, token, expires)) = cache.as_ref()
            && *fp == fingerprint
            && *expires > now_ms + 60_000
        {
            return Ok(token.clone());
        }
        let Some(host) = url_host(&sign_in.token_uri) else {
            return Err(Fetched::Error(
                "The Antigravity sign-in is unreadable.".to_string(),
            ));
        };
        let form = format!(
            "client_id={}&client_secret={}&refresh_token={}&grant_type=refresh_token",
            form_encode(&sign_in.client_id),
            form_encode(sign_in.client_secret.expose_secret()),
            form_encode(sign_in.refresh_token.expose_secret()),
        );
        let headers = vec![(
            "Content-Type".to_string(),
            "application/x-www-form-urlencoded".to_string(),
        )];
        let response = post(
            egress,
            &host,
            sign_in.token_uri.clone(),
            headers,
            form.into_bytes(),
        )
        .await?;
        if response.status == 400 || response.status == 401 {
            return Err(Fetched::Unauthorized(
                "The Antigravity sign-in expired; sign in again.".to_string(),
            ));
        }
        if let Some(fetched) = classify_status(&response) {
            return Err(fetched);
        }
        let body: Value = serde_json::from_slice(&response.body).map_err(|error| {
            tracing::debug!(%error, "antigravity token response is not JSON");
            Fetched::Error("The Antigravity sign-in could not be refreshed.".to_string())
        })?;
        let Some(access) = body.get("access_token").and_then(Value::as_str) else {
            return Err(Fetched::Error(
                "The Antigravity sign-in could not be refreshed.".to_string(),
            ));
        };
        let access = SecretString::from(access.to_string());
        let expires = now_ms + body.get("expires_in").and_then(Value::as_i64).unwrap_or(0) * 1000;
        if let Ok(mut cache) = self.access.lock() {
            *cache = Some((fingerprint, access.clone(), expires));
        }
        Ok(access)
    }

    fn forget_access(&self) {
        if let Ok(mut cache) = self.access.lock() {
            *cache = None;
        }
    }
}

fn url_host(url: &str) -> Option<String> {
    let rest = url.strip_prefix("https://")?;
    let host = rest.split(['/', ':', '?']).next()?;
    (!host.is_empty()).then(|| host.to_ascii_lowercase())
}

/// `application/x-www-form-urlencoded` value encoding.
fn form_encode(raw: &str) -> String {
    raw.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            b => format!("%{b:02X}"),
        })
        .collect()
}

fn quota_window(
    id: &str,
    label: String,
    quota: &Value,
    minutes: Option<u32>,
) -> Option<UsageWindow> {
    let remaining = quota.get("remainingFraction")?.as_f64()?;
    Some(UsageWindow {
        id: id.to_string(),
        label,
        used_percent: ((1.0 - remaining.clamp(0.0, 1.0)) * 100.0).clamp(0.0, 100.0),
        resets_at: quota
            .get("resetTime")
            .and_then(Value::as_str)
            .and_then(|raw| chrono::DateTime::parse_from_rfc3339(raw).ok())
            .map(|at| at.timestamp_millis()),
        window_minutes: minutes,
    })
}

/// The first `agy` release with `usage`.
const CLI_USAGE_MIN_VERSION: &str = "1.5.22";
const CLI_USAGE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
const CLI_USAGE_MAX_BYTES: usize = 256 * 1024;
const CLI_USAGE_MAX_STDERR: u64 = 16 * 1024;

/// What `agy usage --json` gave.
#[derive(Debug)]
pub(crate) enum CliUsage {
    Windows(Vec<UsageWindow>),
    /// This `agy` has no `usage` command.
    TooOld,
    Unavailable,
}

impl AntigravityLogin {
    /// Ask `agy usage --json` with a copy of the profile's sign-in file, as
    /// t3code does: agy renews the expired token itself and never touches
    /// the keyring entry every profile shares. Each read gets a fresh
    /// private HOME (0700) under `usage_home`, the copy is created 0600,
    /// and the folder is removed when the read ends, whatever the outcome.
    ///
    /// Like the Claude and Codex probes ([`crate::probe`]), the CLI makes
    /// its own requests to its own provider with its own login; nothing
    /// here goes out on the CLI's behalf.
    pub(crate) async fn cli_usage(&self, sign_in: &Path) -> CliUsage {
        let Some(agy) = &self.agy else {
            return CliUsage::Unavailable;
        };
        let home = match private_home(&self.usage_home, sign_in).await {
            Ok(home) => home,
            Err(error) => {
                tracing::debug!(%error, "antigravity usage: sign-in not copied");
                return CliUsage::Unavailable;
            }
        };
        let answer = run_cli_usage(agy, home.path()).await;
        if let Err(error) = home.close() {
            tracing::debug!(%error, "antigravity usage: private home not removed");
        }
        answer
    }
}

/// A fresh 0700 folder under `parent` holding the sign-in at
/// `.gemini/antigravity-cli/antigravity-oauth-token`, created 0600.
async fn private_home(parent: &Path, sign_in: &Path) -> std::io::Result<tempfile::TempDir> {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
    let bytes = tokio::fs::read(sign_in).await?;
    let parent = parent.to_path_buf();
    tokio::task::spawn_blocking(move || {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&parent)?;
        // A folder made earlier by someone else is tightened, not trusted.
        std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o700))?;
        let home = tempfile::Builder::new()
            .prefix("read-")
            .tempdir_in(&parent)?;
        std::fs::set_permissions(home.path(), std::fs::Permissions::from_mode(0o700))?;
        let dir = home.path().join(".gemini/antigravity-cli");
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&dir)?;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(dir.join("antigravity-oauth-token"))?;
        std::io::Write::write_all(&mut file, &bytes)?;
        Ok(home)
    })
    .await
    .map_err(std::io::Error::other)?
}

/// Run `agy usage --json` in `home`: both pipes read with hard caps, the
/// whole process group killed when the read ends, on time or not.
async fn run_cli_usage(agy: &Path, home: &Path) -> CliUsage {
    use tokio::io::AsyncReadExt;
    let mut command = tokio::process::Command::new(agy);
    command
        .args(["usage", "--json"])
        .current_dir(home)
        .env_clear()
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .process_group(0)
        .kill_on_drop(true);
    for key in [
        "PATH",
        "USER",
        "LOGNAME",
        "LANG",
        "LC_ALL",
        "SSL_CERT_FILE",
        "SSL_CERT_DIR",
        "HTTPS_PROXY",
        "NO_PROXY",
    ] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    command
        .env("HOME", home)
        // Keeps the CLI on the copied file instead of the keyring.
        .env(
            "SSH_CONNECTION",
            std::env::var_os("SSH_CONNECTION")
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| "127.0.0.1 0 127.0.0.1 0".into()),
        )
        .env("AGY_ACP_FORCE_FILE_STORAGE", "1")
        .env("AGY_CLI_DISABLE_AUTO_UPDATE", "true");
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            tracing::debug!(%error, "antigravity usage: agy did not start");
            return CliUsage::Unavailable;
        }
    };
    let group = child
        .id()
        .and_then(|id| i32::try_from(id).ok())
        .map(nix::unistd::Pid::from_raw);
    let (Some(stdout), Some(stderr)) = (child.stdout.take(), child.stderr.take()) else {
        return CliUsage::Unavailable;
    };
    // One byte over the cap tells a full answer from a cut one.
    let read = async {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let mut stdout = stdout.take(CLI_USAGE_MAX_BYTES as u64 + 1);
        let mut stderr = stderr.take(CLI_USAGE_MAX_STDERR);
        let (o, e, status) = tokio::join!(
            stdout.read_to_end(&mut out),
            stderr.read_to_end(&mut err),
            child.wait(),
        );
        (o.and(e).and(status), out, err)
    };
    let outcome = tokio::time::timeout(CLI_USAGE_TIMEOUT, read).await;
    // Whatever happened, nothing it started outlives the read.
    if let Some(group) = group
        && let Err(error) = nix::sys::signal::killpg(group, nix::sys::signal::Signal::SIGKILL)
        && error != nix::errno::Errno::ESRCH
    {
        tracing::debug!(%error, "antigravity usage: process group not stopped");
    }
    let (status, stdout, stderr) = match outcome {
        Ok((Ok(status), out, err)) => (status, out, err),
        Ok((Err(error), _, _)) => {
            tracing::debug!(%error, "antigravity usage: agy output unreadable");
            return CliUsage::Unavailable;
        }
        Err(_elapsed) => {
            tracing::debug!("antigravity usage: agy usage timed out");
            return CliUsage::Unavailable;
        }
    };
    if !status.success() {
        if String::from_utf8_lossy(&stderr).contains("unexpected argument \"usage\"") {
            return CliUsage::TooOld;
        }
        tracing::debug!(status = ?status.code(), "antigravity usage: agy usage failed");
        return CliUsage::Unavailable;
    }
    if stdout.len() > CLI_USAGE_MAX_BYTES {
        tracing::debug!("antigravity usage: agy usage answer too large");
        return CliUsage::Unavailable;
    }
    let windows = serde_json::from_slice::<Value>(&stdout)
        .map(|v| cli_usage_windows(&v))
        .unwrap_or_default(); // silent-ok: an unreadable answer reads as unavailable
    if windows.is_empty() {
        CliUsage::Unavailable
    } else {
        CliUsage::Windows(windows)
    }
}

/// `agy usage --json`'s groups and buckets (snake_case), read like the
/// quota summary's: `{status: "SUCCESS", command: {data: {groups}}}`.
pub(crate) fn cli_usage_windows(output: &Value) -> Vec<UsageWindow> {
    if output.get("status").and_then(Value::as_str) != Some("SUCCESS") {
        return Vec::new();
    }
    let groups: Vec<Value> = output["command"]["data"]["groups"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|group| {
            let buckets: Vec<Value> = group["buckets"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|b| {
                    // An untouched bucket resets at the Unix epoch: its
                    // window has not started.
                    let reset = b["reset_time"].as_str().filter(|raw| {
                        chrono::DateTime::parse_from_rfc3339(raw)
                            .is_ok_and(|at| at.timestamp_millis() > 0)
                    });
                    json!({
                        "bucketId": b["id"],
                        "displayName": b["name"],
                        "window": b["window"],
                        "remainingFraction": b["remaining_fraction"],
                        "resetTime": reset,
                    })
                })
                .collect();
            json!({"displayName": group["name"], "buckets": buckets})
        })
        .collect();
    summary_windows(&json!({ "groups": groups }))
}

/// The summary's buckets; Claude and GPT share one `3p-` allowance.
pub(crate) fn summary_windows(summary: &Value) -> Vec<UsageWindow> {
    let groups = summary
        .get("groups")
        .and_then(Value::as_array)
        .filter(|g| g.iter().any(|g| g.get("buckets").is_some()))
        .cloned()
        .unwrap_or_else(|| {
            vec![json!({"buckets": summary.get("buckets").cloned().unwrap_or_default()})]
        });
    let mut windows: Vec<UsageWindow> = Vec::new();
    for group in &groups {
        for bucket in group
            .get("buckets")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let Some(id) = bucket.get("bucketId").and_then(Value::as_str) else {
                continue;
            };
            if bucket.get("disabled").and_then(Value::as_bool) == Some(true)
                || windows.iter().any(|w| w.id == id)
            {
                continue;
            }
            let family = if id.starts_with("gemini-") {
                "Gemini".to_string()
            } else if id.starts_with("3p-") {
                "Claude & GPT".to_string()
            } else {
                group
                    .get("displayName")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|n| !n.is_empty())
                    .unwrap_or(id)
                    .to_string()
            };
            let (span, minutes) = match bucket.get("window").and_then(Value::as_str) {
                Some("weekly") => ("Weekly".to_string(), Some(10_080)),
                Some("5h") => ("5-hour".to_string(), Some(300)),
                _ => (
                    bucket
                        .get("displayName")
                        .and_then(Value::as_str)
                        .unwrap_or("Quota")
                        .trim()
                        .to_string(),
                    None,
                ),
            };
            if let Some(w) = quota_window(id, format!("{family} {span}"), bucket, minutes) {
                windows.push(w);
            }
        }
    }
    // Per family, the shorter window first; unknown lengths last.
    windows.sort_by_key(|w| {
        (
            !w.id.starts_with("gemini-"),
            w.label.split(' ').next().map(str::to_string),
            w.window_minutes.unwrap_or(u32::MAX),
        )
    });
    windows
}

/// Older accounts: per-model quotas with no window length; the busiest
/// model per family stands for it.
pub(crate) fn model_windows(models: &Value) -> Vec<UsageWindow> {
    let mut windows: Vec<UsageWindow> = Vec::new();
    for (model_id, model) in models
        .get("models")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
    {
        let provider = model
            .get("modelProvider")
            .and_then(Value::as_str)
            .unwrap_or("");
        let family = match () {
            _ if provider == "MODEL_PROVIDER_GOOGLE" || model_id.starts_with("gemini-") => "Gemini",
            _ if provider == "MODEL_PROVIDER_ANTHROPIC" || model_id.starts_with("claude-") => {
                "Claude"
            }
            _ if provider == "MODEL_PROVIDER_OPENAI" || model_id.starts_with("gpt-") => "GPT",
            _ => continue,
        };
        for (suffix, key, minutes) in [
            ("quota", "quotaInfo", None),
            ("weekly", "weeklyQuotaInfo", Some(10_080)),
        ] {
            let Some(quota) = model.get(key) else {
                continue;
            };
            let id = format!("{}-{suffix}", family.to_ascii_lowercase());
            let span = if minutes.is_some() { "Weekly" } else { "Quota" };
            let Some(w) = quota_window(&id, format!("{family} {span}"), quota, minutes) else {
                continue;
            };
            match windows.iter_mut().find(|x| x.id == id) {
                Some(existing) if existing.used_percent < w.used_percent => *existing = w,
                Some(_) => {}
                None => windows.push(w),
            }
        }
    }
    windows
}
