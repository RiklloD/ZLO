//! Antigravity plan quota, as t3code reads it: the ACP sign-in's refresh
//! token (`antigravity-acp/acp_token.json` in the profile IronClaw's driver
//! uses) buys a short-lived access token at the file's own `token_uri`, then
//! `v1internal:retrieveUserQuotaSummary` lists the plan's buckets
//! (`remainingFraction`, `resetTime`, a `5h` / `weekly` window), with
//! `fetchAvailableModels` as the fallback for older accounts. When the
//! summary lists only the shared Claude & GPT group, Gemini's 5-hour and
//! weekly windows come from `agy usage --json`, else from the per-model
//! quotas. Only Gemini's windows are reported: the Claude & GPT allowance
//! is left out unless it is all there is. The refreshed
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
//!
//! For that keyring sign-in (and for an agy file sign-in that has expired)
//! the quota comes from agy itself: `agy usage --json` reads and renews its
//! own sign-in, so ZLO still never sees the secret. agy is started only
//! when a sign-in is known to exist, so a signed-out user never gets a
//! browser sign-in; it runs with an allowlisted environment, no browser, no
//! self-update, in its own process group (killed whole afterwards), with a
//! deadline and an output cap.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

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
/// How long the per-model quotas may add to a summary read.
const SUPPLEMENT_BUDGET: std::time::Duration = std::time::Duration::from_secs(8);
const KEYRING_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

/// `agy usage --json`'s deadline and output cap.
const CLI_TIMEOUT: Duration = Duration::from_secs(10);
const CLI_STDOUT_CAP: u64 = 256 * 1024;
/// How long stdout may stay open once agy has exited.
const CLI_DRAIN: Duration = Duration::from_millis(500);
/// The only inherited variables agy sees (the driver's `launch::KEPT_ENV`).
const CLI_ENV: [&str; 10] = [
    "HOME",
    "PATH",
    "USER",
    "LOGNAME",
    "LANG",
    "LC_ALL",
    "SSL_CERT_FILE",
    "HTTPS_PROXY",
    "HTTP_PROXY",
    "NO_PROXY",
];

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
    /// `agy`, asked for the quota of a sign-in ZLO cannot use itself;
    /// `None` never starts it.
    pub(crate) cli_tool: Option<PathBuf>,
    pub(crate) cli_timeout: Duration,
}

/// What a profile's sign-in buys a quota read with.
pub(crate) enum Credential {
    /// The legacy runtime's refreshable sign-in.
    Refreshable(SignIn),
    /// agy 1.5's stored access token, usable until it expires.
    Access {
        token: SecretString,
        expires_ms: i64,
    },
}

pub(crate) struct SignIn {
    client_id: String,
    client_secret: SecretString,
    refresh_token: SecretString,
    token_uri: String,
    project_id: Option<String>,
}

/// Each profile's `antigravity-acp` folder (sign-in and conversations):
/// Hermes's profile first (IronClaw's driver signs in there when it
/// exists), then IronClaw's own.
pub(crate) fn profile_app_dirs(home: &Path) -> Vec<PathBuf> {
    [
        ".hermes/plugin-data/t3code/antigravity/profile",
        ".ironclaw/antigravity/profile",
    ]
    .iter()
    .map(|profile| home.join(profile).join("antigravity-acp"))
    .collect()
}

impl AntigravityLogin {
    /// The profiles of [`profile_app_dirs`], in order.
    pub fn new(home: &Path) -> Self {
        Self {
            sign_in_dirs: profile_app_dirs(home),
            access: Mutex::new(None),
            keyring_tool: Some(PathBuf::from("/usr/bin/security"))
                .filter(|tool| cfg!(target_os = "macos") && tool.is_file()),
            cli_tool: crate::probe::find_binary(home, "agy"),
            cli_timeout: CLI_TIMEOUT,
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
                if let Some(windows) = self.cli_usage().await {
                    return Fetched::Windows(Reading::from(gemini_only(windows)));
                }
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
            Credential::Access { token, expires_ms } if expires_ms > now_ms + 60_000 => {
                (token, None)
            }
            Credential::Access { .. } => {
                if let Some(windows) = self.cli_usage().await {
                    return Fetched::Windows(Reading::from(gemini_only(windows)));
                }
                return Fetched::Unauthorized(
                    "Antigravity's saved sign-in has expired. Start an Antigravity turn \
                     to renew it, then refresh."
                        .to_string(),
                );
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
        let summary = self
            .quota(
                egress,
                "retrieveUserQuotaSummary",
                &headers,
                &body,
                summary_windows,
            )
            .await;
        let mut windows = match summary {
            Ok(windows) => windows,
            // The older fallback: the per-model quotas stand in, and a
            // rejected token is forgotten. Without them the summary's own
            // failure (sign-in, rate limit) is what the user sees.
            Err(summary_error) => {
                return match self
                    .quota(
                        egress,
                        "fetchAvailableModels",
                        &headers,
                        &body,
                        model_windows,
                    )
                    .await
                {
                    Ok(windows) => Fetched::Windows(Reading::from(gemini_only(windows))),
                    Err(_) => summary_error,
                };
            }
        };
        // The summary may list only the shared Claude & GPT group (live
        // shape since 2026-12). agy knows Gemini's 5-hour and weekly
        // windows; the per-model quotas carry one of them, so they stand in
        // only when agy has no answer.
        if !windows.iter().any(|w| w.id.starts_with("gemini-")) {
            let from_agy = self
                .cli_usage()
                .await
                .filter(|w| w.iter().any(|w| w.id.starts_with("gemini-")));
            let extra = match from_agy {
                Some(extra) => extra,
                None => tokio::time::timeout(
                    SUPPLEMENT_BUDGET,
                    self.quota(
                        egress,
                        "fetchAvailableModels",
                        &headers,
                        &body,
                        model_windows,
                    ),
                )
                .await
                .ok()
                .and_then(Result::ok)
                .unwrap_or_default(),
            };
            for w in extra {
                if !windows.iter().any(|have| have.id == w.id) {
                    windows.push(w);
                }
            }
            sort_windows(&mut windows);
        }
        Fetched::Windows(Reading::from(gemini_only(windows)))
    }

    /// One quota operation across the hosts: the first non-empty reading,
    /// else the last failure.
    async fn quota(
        &self,
        egress: &dyn NetworkHttpEgress,
        operation: &str,
        headers: &[(String, String)],
        body: &[u8],
        parse: fn(&Value) -> Vec<UsageWindow>,
    ) -> Result<Vec<UsageWindow>, Fetched> {
        let mut last = Fetched::Error("Antigravity returned no quota.".to_string());
        for host in QUOTA_HOSTS {
            let url = format!("https://{host}/v1internal:{operation}");
            let response = match post(egress, host, url, headers.to_vec(), body.to_vec()).await {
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
                return Ok(windows);
            }
        }
        Err(last)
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

impl AntigravityLogin {
    /// `agy usage --json`'s windows; `None` when agy is missing, fails,
    /// hangs past its deadline or answers with no window.
    async fn cli_usage(&self) -> Option<Vec<UsageWindow>> {
        use tokio::io::AsyncReadExt;
        let tool = self.cli_tool.as_ref()?;
        let mut command = tokio::process::Command::new(tool);
        command.args(["usage", "--json"]).env_clear();
        for key in CLI_ENV {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        command
            .env("AGY_CLI_DISABLE_AUTO_UPDATE", "true")
            .env("BROWSER", "/usr/bin/true")
            .current_dir(std::env::temp_dir())
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .process_group(0)
            .kill_on_drop(true);
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(error) => {
                tracing::debug!(%error, "agy usage did not start");
                return None;
            }
        };
        let group = child.id().and_then(|id| i32::try_from(id).ok());
        let stdout = child.stdout.take()?;
        // Read apart from the wait, so a full pipe never stalls agy.
        let mut reader = tokio::spawn(async move {
            let mut out = Vec::new();
            let read = stdout.take(CLI_STDOUT_CAP + 1).read_to_end(&mut out).await;
            (read, out)
        });
        let exit = tokio::time::timeout(self.cli_timeout, child.wait()).await;
        // agy has exited (or run out of time): its descendants go too, which
        // closes any stdout they held, so the drain below ends at once.
        kill_group(group);
        let output = match &exit {
            Ok(Ok(status)) if status.success() => {
                match tokio::time::timeout(CLI_DRAIN, &mut reader).await {
                    Ok(Ok((Ok(_), out))) => Some(out),
                    Ok(Ok((Err(error), _))) => {
                        tracing::debug!(%error, "agy usage output unreadable");
                        None
                    }
                    Ok(Err(error)) => {
                        tracing::debug!(%error, "agy usage reader failed");
                        None
                    }
                    Err(_elapsed) => {
                        tracing::debug!("agy usage left its output open");
                        None
                    }
                }
            }
            Ok(Ok(status)) => {
                tracing::debug!(%status, "agy usage failed");
                None
            }
            Ok(Err(error)) => {
                tracing::debug!(%error, "agy usage could not be waited on");
                None
            }
            Err(_elapsed) => {
                tracing::debug!("agy usage timed out");
                None
            }
        };
        reader.abort();
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the child may have exited already"
        )]
        let _ = child.start_kill();
        let out = output?;
        if out.len() as u64 > CLI_STDOUT_CAP {
            tracing::debug!("agy usage output over its cap");
            return None;
        }
        let doc = match serde_json::from_slice::<Value>(&out) {
            Ok(doc) => doc,
            Err(error) => {
                tracing::debug!(%error, "agy usage output is not JSON");
                return None;
            }
        };
        let windows = cli_usage_windows(&doc);
        (!windows.is_empty()).then_some(windows)
    }
}

/// Kills agy's whole process group: descendants included, after an exit
/// as after a timeout.
fn kill_group(group: Option<i32>) {
    use nix::sys::signal::{Signal, killpg};
    let Some(group) = group.filter(|g| *g > 0) else {
        return;
    };
    match killpg(nix::unistd::Pid::from_raw(group), Signal::SIGKILL) {
        Ok(()) | Err(nix::errno::Errno::ESRCH) => {}
        Err(error) => tracing::debug!(%error, "agy usage group kill failed"),
    }
}

/// `agy usage --json`: `command.data.groups[].buckets[]`, each with `id`,
/// `window`, `remaining_fraction` and `reset_time` (epoch zero for a window
/// not started yet).
pub(crate) fn cli_usage_windows(doc: &Value) -> Vec<UsageWindow> {
    if doc.get("status").and_then(Value::as_str) != Some("SUCCESS") {
        return Vec::new();
    }
    let mut windows: Vec<UsageWindow> = Vec::new();
    for group in doc
        .pointer("/command/data/groups")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        for bucket in group
            .get("buckets")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let Some(id) = bucket.get("id").and_then(Value::as_str) else {
                continue;
            };
            if windows.iter().any(|w| w.id == id) {
                continue;
            }
            let label = format!(
                "{} {}",
                family(id, group.get("name")),
                span(bucket.get("window"), bucket.get("name")).0
            );
            let minutes = span(bucket.get("window"), None).1;
            if let Some(w) = window(
                id,
                label,
                bucket.get("remaining_fraction"),
                bucket.get("reset_time"),
                minutes,
            ) {
                windows.push(w);
            }
        }
    }
    sort_windows(&mut windows);
    windows
}

/// A bucket's family: Gemini, the shared Claude-and-GPT `3p-` allowance,
/// else its group's name, else its id.
fn family(id: &str, group_name: Option<&Value>) -> String {
    if id.starts_with("gemini-") {
        "Gemini".to_string()
    } else if id.starts_with("3p-") {
        "Claude & GPT".to_string()
    } else {
        group_name
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .unwrap_or(id)
            .to_string()
    }
}

/// A window's label and length in minutes.
fn span(window: Option<&Value>, name: Option<&Value>) -> (String, Option<u32>) {
    match window.and_then(Value::as_str) {
        Some("weekly") => ("Weekly".to_string(), Some(10_080)),
        Some("5h") => ("5-hour".to_string(), Some(300)),
        _ => (
            name.and_then(Value::as_str)
                .unwrap_or("Quota")
                .trim()
                .to_string(),
            None,
        ),
    }
}

/// The windows ZLO shows: Gemini's. Antigravity's Claude and GPT
/// allowance is left out (ZLO runs those models through their own CLIs),
/// unless it is all the account has.
fn gemini_only(windows: Vec<UsageWindow>) -> Vec<UsageWindow> {
    if !windows.iter().any(|w| w.id.starts_with("gemini-")) {
        return windows;
    }
    windows
        .into_iter()
        .filter(|w| w.id.starts_with("gemini-"))
        .collect()
}

/// Per family, the shorter window first; unknown lengths last.
fn sort_windows(windows: &mut [UsageWindow]) {
    windows.sort_by_key(|w| {
        (
            !w.id.starts_with("gemini-"),
            w.label.split(' ').next().map(str::to_string),
            w.window_minutes.unwrap_or(u32::MAX),
        )
    });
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
    window(
        id,
        label,
        quota.get("remainingFraction"),
        quota.get("resetTime"),
        minutes,
    )
}

/// One window from its remaining fraction and RFC 3339 reset; an epoch-zero
/// reset (a window that has not started) reads as none.
fn window(
    id: &str,
    label: String,
    remaining: Option<&Value>,
    reset: Option<&Value>,
    minutes: Option<u32>,
) -> Option<UsageWindow> {
    let remaining = remaining?.as_f64()?;
    Some(UsageWindow {
        id: id.to_string(),
        label,
        used_percent: ((1.0 - remaining.clamp(0.0, 1.0)) * 100.0).clamp(0.0, 100.0),
        resets_at: reset
            .and_then(Value::as_str)
            .and_then(|raw| chrono::DateTime::parse_from_rfc3339(raw).ok()) // silent-ok: an unreadable reset shows no reset time
            .map(|at| at.timestamp_millis())
            .filter(|ms| *ms > 0),
        window_minutes: minutes,
    })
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
            let family = family(id, group.get("displayName"));
            let (span, minutes) = span(bucket.get("window"), bucket.get("displayName"));
            if let Some(w) = quota_window(id, format!("{family} {span}"), bucket, minutes) {
                windows.push(w);
            }
        }
    }
    sort_windows(&mut windows);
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
