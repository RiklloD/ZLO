//! Answering a sign-in gate with a pasted token, through the same product
//! auth route the WebUI's chat card uses
//! (`POST /api/reborn/product-auth/manual-token/submit`).
//!
//! The route stores the credential and, when it can, resumes the parked run
//! itself (`continuation.type == "turn_gate_resume"`). When it only stored
//! it, the gate is resolved `credential_provided` with the stored account's
//! reference, as the WebUI does. Declining a sign-in is the ordinary gate
//! decline ([`Client::resolve_gate`]), which the gateway turns into an auth
//! deny.
//!
//! The token text lives in [`PastedSecret`] only: moved (not copied) out of
//! the paste field, redacted in `Debug`, zeroed when dropped. The request
//! body borrows it, so the one other copy is the serialized request buffer
//! the HTTP client owns while it sends. Never logged, never kept.

use std::fmt;

use ironclaw_product_contracts::inbound_requests::ProductResolveGateRequest;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::api::{Client, V2, client_action_id, seg};
use crate::error::ClientError;

const MANUAL_TOKEN_SUBMIT: &str = "/api/reborn/product-auth/manual-token/submit";

/// A token or key the person pasted. `Debug` never shows it; its bytes are
/// zeroed when it is dropped.
pub struct PastedSecret(Zeroizing<String>);

impl PastedSecret {
    /// Move the field's text out (the field is left empty); `None`, with
    /// the text zeroed, when it is only whitespace.
    pub fn take(field: &mut String) -> Option<Self> {
        let secret = Self(Zeroizing::new(std::mem::take(field)));
        (!secret.trimmed().is_empty()).then_some(secret)
    }

    /// The pasted text without surrounding whitespace, borrowed.
    pub(crate) fn trimmed(&self) -> &str {
        self.0.trim()
    }
}

impl fmt::Debug for PastedSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PastedSecret(<redacted>)")
    }
}

/// The sign-in gate a pasted token answers.
#[derive(Debug, Clone)]
pub struct TokenGate {
    pub thread_id: String,
    pub run_id: String,
    pub gate_ref: String,
    /// The challenge's credential provider (`github`): what the token is
    /// stored under.
    pub provider: String,
    pub account_label: Option<String>,
}

/// The submit route's body, borrowing every field (the token included).
#[derive(Serialize)]
struct SubmitBody<'a> {
    provider: &'a str,
    account_label: &'a str,
    token: &'a str,
    thread_id: &'a str,
    run_id: &'a str,
    gate_ref: &'a str,
}

#[derive(Deserialize)]
struct Submitted {
    credential_ref: String,
    #[serde(default)]
    continuation: Option<Continuation>,
}

#[derive(Deserialize)]
struct Continuation {
    #[serde(rename = "type")]
    kind: String,
}

impl Client {
    /// The WebUI's page for `thread_id`, where the same gate's card shows
    /// what this app's cannot (a device link's code to scan).
    pub fn web_thread_url(&self, thread_id: &str) -> String {
        format!("{}/chat/{}", self.connection().base_url, seg(thread_id))
    }

    /// Store `token` for `gate`'s provider and let the parked run go on.
    pub async fn submit_auth_token(
        &self,
        gate: &TokenGate,
        token: PastedSecret,
    ) -> Result<(), ClientError> {
        let account_label = gate
            .account_label
            .clone()
            .filter(|l| !l.trim().is_empty())
            .unwrap_or_else(|| format!("{} credential", gate.provider));
        let body = SubmitBody {
            provider: &gate.provider,
            account_label: &account_label,
            token: token.trimmed(),
            thread_id: &gate.thread_id,
            run_id: &gate.run_id,
            gate_ref: &gate.gate_ref,
        };
        let submitted: Submitted = self.post(MANUAL_TOKEN_SUBMIT, &body).await?;
        drop(token);
        if submitted
            .continuation
            .as_ref()
            .is_some_and(|c| c.kind == "turn_gate_resume")
        {
            return Ok(());
        }
        let resolve = ProductResolveGateRequest {
            client_action_id: Some(client_action_id()),
            resolution: Some("credential_provided".to_string()),
            credential_ref: Some(submitted.credential_ref),
            ..Default::default()
        };
        let _: serde_json::Value = self
            .post(
                &format!(
                    "{V2}/threads/{}/runs/{}/gates/{}/resolve",
                    seg(&gate.thread_id),
                    seg(&gate.run_id),
                    seg(&gate.gate_ref)
                ),
                &resolve,
            )
            .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connection::{Connection, Token};
    use crate::test_http::serve_routes;

    const TOKEN: &str = "ghp_0123456789abcdefPASTED";

    fn client(url: String) -> Client {
        Client::new(Connection {
            base_url: url,
            token: Token::new("device-tok").unwrap(),
            token_source: "test".into(),
        })
        .unwrap()
    }

    fn gate() -> TokenGate {
        TokenGate {
            thread_id: "t1".into(),
            run_id: "run-1".into(),
            gate_ref: "gate:auth:1".into(),
            provider: "github".into(),
            account_label: None,
        }
    }

    #[test]
    fn a_pasted_secret_is_moved_out_of_its_field_and_never_prints() {
        let mut field = format!("  {TOKEN}\n");
        let s = PastedSecret::take(&mut field).unwrap();
        assert!(
            field.is_empty(),
            "moved, not copied: the field keeps nothing"
        );
        assert!(!format!("{s:?}").contains("ghp_"));
        assert_eq!(s.trimmed(), TOKEN);
        let mut blank = "  \n".to_string();
        assert!(PastedSecret::take(&mut blank).is_none());
        assert!(blank.is_empty());
    }

    fn secret() -> PastedSecret {
        PastedSecret::take(&mut TOKEN.to_string()).unwrap()
    }

    #[test]
    fn a_thread_opens_in_the_web_ui_at_its_chat() {
        let c = client("http://127.0.0.1:3000".into());
        assert_eq!(
            c.web_thread_url("thread 1/x"),
            "http://127.0.0.1:3000/chat/thread%201%2Fx"
        );
    }

    /// The route resumed the run itself: one request, the WebUI's body.
    #[tokio::test]
    async fn a_token_goes_to_the_product_auth_route_with_the_gate() {
        let (url, seen) = serve_routes(vec![(
            "manual-token/submit",
            200,
            r#"{"credential_ref":"acct-1","status":"active","continuation":{"type":"turn_gate_resume","turn_run_ref":"run-1","gate_ref":"gate:auth:1"}}"#,
        )])
        .await;
        client(url)
            .submit_auth_token(&gate(), secret())
            .await
            .unwrap();
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 1, "no second resolve: {seen:?}");
        assert_eq!(
            seen[0].line,
            "POST /api/reborn/product-auth/manual-token/submit HTTP/1.1"
        );
        assert_eq!(seen[0].auth.as_deref(), Some("Bearer device-tok"));
        let body: serde_json::Value = serde_json::from_str(&seen[0].body).unwrap();
        assert_eq!(body["token"], TOKEN);
        assert_eq!(body["provider"], "github");
        assert_eq!(body["account_label"], "github credential");
        assert_eq!(body["thread_id"], "t1");
        assert_eq!(body["run_id"], "run-1");
        assert_eq!(body["gate_ref"], "gate:auth:1");
    }

    /// Stored but not resumed: the gate is answered with the stored
    /// account, and the token is not sent again.
    #[tokio::test]
    async fn a_stored_token_resolves_the_gate_with_its_account() {
        let (url, seen) = serve_routes(vec![
            (
                "manual-token/submit",
                200,
                r#"{"credential_ref":"acct-9","status":"active","continuation":{"type":"setup_only"}}"#,
            ),
            ("/resolve", 200, r#"{"status":"queued"}"#),
        ])
        .await;
        let mut g = gate();
        g.account_label = Some("GitHub PAT".into());
        client(url).submit_auth_token(&g, secret()).await.unwrap();
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 2);
        let first: serde_json::Value = serde_json::from_str(&seen[0].body).unwrap();
        assert_eq!(first["account_label"], "GitHub PAT");
        assert_eq!(
            seen[1].line,
            "POST /api/webchat/v2/threads/t1/runs/run-1/gates/gate%3Aauth%3A1/resolve HTTP/1.1"
        );
        assert!(!seen[1].body.contains("ghp_"), "{}", seen[1].body);
        let resolve: serde_json::Value = serde_json::from_str(&seen[1].body).unwrap();
        assert_eq!(resolve["resolution"], "credential_provided");
        assert_eq!(resolve["credential_ref"], "acct-9");
    }

    /// A refusal surfaces as an error without the token in it.
    #[tokio::test]
    async fn a_refused_token_errors_without_echoing_it() {
        let (url, seen) = serve_routes(vec![(
            "manual-token/submit",
            400,
            r#"{"error":"invalid_request","message":"The token was rejected."}"#,
        )])
        .await;
        let err = client(url)
            .submit_auth_token(&gate(), secret())
            .await
            .unwrap_err();
        assert!(!format!("{err} {err:?}").contains("ghp_"), "{err:?}");
        assert_eq!(seen.lock().unwrap().len(), 1, "no resolve after a refusal");
    }
}
