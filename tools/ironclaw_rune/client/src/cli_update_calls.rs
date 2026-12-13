//! Keeping each machine's coding-agent CLIs current: the backend's
//! operator routes over `ironclaw_product_contracts::cli_updates`. A request
//! names a CLI and nothing else; the backend decides what runs.

use std::time::Duration;

use ironclaw_product_contracts::cli_updates::{CliAgentId, CliUpdateRequest, CliUpdatesView};
use reqwest::Method;
use serde::Deserialize;

use crate::api::Client;

const BASE: &str = "/api/webchat/v2/cli-updates";
/// A check looks every newest release up (and Homebrew's index locally).
const CHECK_TIMEOUT: Duration = Duration::from_secs(120);
/// A status reads `--version` of each CLI the first time.
const CALL_TIMEOUT: Duration = Duration::from_secs(30);

/// Why a CLI update call did not answer the view.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CliCallError {
    /// No answer at all (asleep, restarting, offline).
    #[error("not reachable: {0}")]
    Unreachable(String),
    /// The backend predates CLI updates.
    #[error("ZLO there is too old to update its CLIs")]
    TooOld,
    /// The token is not an operator's there.
    #[error("only the machine's operator can update its CLIs")]
    Forbidden,
    #[error("the saved token was rejected; pair it again")]
    Unauthorized,
    /// The backend said no, with its code (`cli_update_running`,
    /// `cli_update_manual`, …) and why.
    #[error("{message}")]
    Refused { code: String, message: String },
    #[error("{0}")]
    Other(String),
}

#[derive(Deserialize)]
struct ErrorDocument {
    error: String,
    #[serde(default)]
    message: Option<String>,
}

fn classify(status: u16, text: &str) -> CliCallError {
    let message = serde_json::from_str::<serde_json::Value>(text)
        .ok()
        .and_then(|v| v.get("message")?.as_str().map(str::to_string))
        .unwrap_or_else(|| format!("HTTP {status}")); // silent-ok: a body that is not the error document still says its status
    match status {
        401 => CliCallError::Unauthorized,
        403 => CliCallError::Forbidden,
        404 | 405 => CliCallError::TooOld,
        502..=504 => CliCallError::Unreachable(message),
        _ => CliCallError::Other(message),
    }
}

impl Client {
    async fn cli_call(
        &self,
        method: Method,
        path: &str,
        body: Option<CliUpdateRequest>,
        timeout: Duration,
    ) -> Result<CliUpdatesView, CliCallError> {
        let mut request = self
            .request(method, path)
            .header(reqwest::header::ACCEPT, "application/json")
            .timeout(timeout);
        if let Some(body) = body {
            request = request.json(&body);
        }
        let resp = request
            .send()
            .await
            .map_err(|e| CliCallError::Unreachable(e.to_string()))?;
        let status = resp.status();
        let text = resp
            .text()
            .await
            .map_err(|e| CliCallError::Unreachable(e.to_string()))?;
        if !status.is_success() {
            return Err(classify(status.as_u16(), &text));
        }
        // A request the backend cannot do answers its error document.
        if let Ok(refused) = serde_json::from_str::<ErrorDocument>(&text) {
            return Err(CliCallError::Refused {
                message: refused.message.unwrap_or_else(|| refused.error.clone()), // silent-ok: a document without words still names its code
                code: refused.error,
            });
        }
        serde_json::from_str(&text).map_err(|e| CliCallError::Other(e.to_string()))
    }

    /// `GET /api/webchat/v2/cli-updates`: what is known (no network there).
    pub async fn cli_updates(&self) -> Result<CliUpdatesView, CliCallError> {
        self.cli_call(Method::GET, BASE, None, CALL_TIMEOUT).await
    }

    /// `POST …/check`: look every newest release up again.
    pub async fn check_cli_updates(&self) -> Result<CliUpdatesView, CliCallError> {
        self.cli_call(Method::POST, &format!("{BASE}/check"), None, CHECK_TIMEOUT)
            .await
    }

    /// `POST …/start {agent}`: start updating `agent` there.
    pub async fn start_cli_update(&self, agent: &CliAgentId) -> Result<CliUpdatesView, CliCallError> {
        self.cli_call(
            Method::POST,
            &format!("{BASE}/start"),
            Some(CliUpdateRequest {
                agent: agent.clone(),
            }),
            CALL_TIMEOUT,
        )
        .await
    }

    /// `POST …/cancel {agent}`: call off an update that has not started its
    /// updater.
    pub async fn cancel_cli_update(&self, agent: &CliAgentId) -> Result<CliUpdatesView, CliCallError> {
        self.cli_call(
            Method::POST,
            &format!("{BASE}/cancel"),
            Some(CliUpdateRequest {
                agent: agent.clone(),
            }),
            CALL_TIMEOUT,
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connection::{Connection, Token};
    use crate::test_http::serve;

    const VIEW: &str = r#"{"agents":[{"agent":"claude_code","label":"Claude Code","installed":true,"version":"2.1.346","latest":"2.1.350","state":"behind","install":"native","update_command":"claude update","can_update":true,"manual_reason":null,"blocked_reason":null,"running_threads":1,"update":null}],"checked_at":null}"#;

    fn id(raw: &str) -> CliAgentId {
        CliAgentId::new(raw).unwrap()
    }

    fn client(url: String) -> Client {
        Client::new(Connection {
            base_url: url,
            token: Token::new("icd_dev_tok").unwrap(),
            token_source: "test".into(),
        })
        .unwrap()
    }

    #[tokio::test]
    async fn the_calls_hit_their_routes_and_name_only_the_agent() {
        let (url, seen) = serve(200, VIEW).await;
        let c = client(url);
        let view = c.cli_updates().await.unwrap();
        assert!(view.agents[0].offers_update());
        c.check_cli_updates().await.unwrap();
        c.start_cli_update(&id("claude_code")).await.unwrap();
        c.cancel_cli_update(&id("codex")).await.unwrap();
        let seen = seen.lock().unwrap();
        let lines: Vec<&str> = seen.iter().map(|r| r.line.as_str()).collect();
        assert_eq!(
            lines,
            [
                "GET /api/webchat/v2/cli-updates HTTP/1.1",
                "POST /api/webchat/v2/cli-updates/check HTTP/1.1",
                "POST /api/webchat/v2/cli-updates/start HTTP/1.1",
                "POST /api/webchat/v2/cli-updates/cancel HTTP/1.1",
            ]
        );
        assert_eq!(seen[0].body, "", "a read sends nothing");
        assert_eq!(seen[2].body, r#"{"agent":"claude_code"}"#);
        assert_eq!(seen[3].body, r#"{"agent":"codex"}"#);
    }

    #[tokio::test]
    async fn refusals_and_old_backends_read_as_such() {
        let (url, _) =
            serve(200, r#"{"error":"cli_update_running","message":"Codex is already being updated."}"#).await;
        assert_eq!(
            client(url).start_cli_update(&id("codex")).await,
            Err(CliCallError::Refused {
                code: "cli_update_running".into(),
                message: "Codex is already being updated.".into()
            })
        );
        let (url, _) = serve(404, "").await;
        assert_eq!(client(url).cli_updates().await, Err(CliCallError::TooOld));
        let (url, _) = serve(403, r#"{"message":"operator only"}"#).await;
        assert_eq!(client(url).cli_updates().await, Err(CliCallError::Forbidden));
    }
}
