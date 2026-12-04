//! Antigravity plan quota, as t3code reads it: the ACP sign-in's refresh
//! token (`antigravity-acp/acp_token.json` in the profile IronClaw's driver
//! uses) buys a short-lived access token at the file's own `token_uri`, then
//! `v1internal:retrieveUserQuotaSummary` lists the plan's buckets
//! (`remainingFraction`, `resetTime`, a `5h` / `weekly` window), with
//! `fetchAvailableModels` as the fallback for older accounts and, when the
//! summary lists only the shared Claude & GPT group, as Gemini's quota. The refreshed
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
/// How long the per-model quotas may add to a summary read.
const SUPPLEMENT_BUDGET: std::time::Duration = std::time::Duration::from_secs(8);
/// The wait after a model-quota rate limit with no `Retry-After`.
const SUPPLEMENT_BACKOFF: std::time::Duration = std::time::Duration::from_secs(600);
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
    /// The last per-model quotas that completed a summary.
    pub(crate) supplement: Mutex<Supplement>,
}

#[derive(Default)]
pub(crate) struct Supplement {
    windows: Vec<UsageWindow>,
    /// No model-quota read before this (a rate limit's `Retry-After`).
    retry_at_ms: i64,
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
            supplement: Mutex::default(),
            keyring_tool: Some(PathBuf::from("/usr/bin/security"))
                .filter(|tool| cfg!(target_os = "macos") && tool.is_file()),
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
            Credential::Access { token, expires_ms } if expires_ms > now_ms + 60_000 => {
                (token, None)
            }
            Credential::Access { .. } => {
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
                true,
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
                        true,
                    )
                    .await
                {
                    Ok(windows) => Fetched::Windows(Reading::from(windows)),
                    Err(_) => summary_error,
                };
            }
        };
        // The summary may list only the shared Claude & GPT group (live
        // shape since 2026-12); Gemini's allowance then shows only in the
        // per-model quotas, so those complete it.
        if !windows.iter().any(|w| w.id.starts_with("gemini-")) {
            let shared = windows.iter().any(|w| w.id.starts_with("3p-"));
            let extra = self
                .supplement(egress, &headers, &body, now_ms)
                .await
                .into_iter()
                .filter(|w| {
                    w.id.starts_with("gemini-")
                        || !(shared && (w.id.starts_with("claude-") || w.id.starts_with("gpt-")))
                });
            windows.extend(extra);
            sort_windows(&mut windows);
        }
        Fetched::Windows(Reading::from(windows))
    }

    /// The per-model quotas that complete a summary, within a bounded time
    /// so a slow endpoint never holds back the summary. A failed read keeps
    /// the last good rows (until they reset), and a rate limit is honoured
    /// before the next try.
    async fn supplement(
        &self,
        egress: &dyn NetworkHttpEgress,
        headers: &[(String, String)],
        body: &[u8],
        now_ms: i64,
    ) -> Vec<UsageWindow> {
        let due = self
            .supplement
            .lock()
            .map(|s| s.retry_at_ms <= now_ms)
            .unwrap_or(true); // silent-ok: a poisoned cache only means trying again
        if due {
            let read = tokio::time::timeout(
                SUPPLEMENT_BUDGET,
                self.quota(
                    egress,
                    "fetchAvailableModels",
                    headers,
                    body,
                    model_windows,
                    false,
                ),
            )
            .await;
            if let Ok(mut cache) = self.supplement.lock() {
                match read {
                    Ok(Ok(windows)) => {
                        *cache = Supplement {
                            windows,
                            retry_at_ms: 0,
                        }
                    }
                    Ok(Err(Fetched::RateLimited { retry_after })) => {
                        let wait = retry_after.unwrap_or(SUPPLEMENT_BACKOFF);
                        cache.retry_at_ms = now_ms
                            .saturating_add(i64::try_from(wait.as_millis()).unwrap_or(i64::MAX));
                    }
                    Ok(Err(error)) => {
                        tracing::debug!(?error, "antigravity model quotas unavailable")
                    }
                    Err(_elapsed) => tracing::debug!("antigravity model quotas timed out"),
                }
            }
        }
        self.supplement
            .lock()
            .map(|cache| {
                cache
                    .windows
                    .iter()
                    .filter(|w| w.resets_at.is_none_or(|at| at > now_ms))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default() // silent-ok: a poisoned cache shows the summary alone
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
        forget_rejected: bool,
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
                if forget_rejected && matches!(fetched, Fetched::Unauthorized(_)) {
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
    sort_windows(&mut windows);
    windows
}

/// Gemini first; per family, the shorter window first; unknown lengths last.
fn sort_windows(windows: &mut [UsageWindow]) {
    windows.sort_by_key(|w| {
        (
            !w.id.starts_with("gemini-"),
            w.label.split(' ').next().map(str::to_string),
            w.window_minutes.unwrap_or(u32::MAX),
        )
    });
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
