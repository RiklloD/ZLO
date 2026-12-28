//! Whose ChatGPT plan a run is on, read from the Codex CLI's saved sign-in.
//! Nothing secret leaves this file: only a digest of who is signed in.

use std::path::Path;

use base64::Engine as _;
use ironclaw_orchestrator::runtime::RuntimeError;
use serde_json::Value;
use sha2::{Digest, Sha256};

const SIGN_IN: &str =
    "Codex Cloud needs a ChatGPT subscription sign-in (run `codex login` and choose ChatGPT)";
const CLAIMS: &str = "https://api.openai.com/auth";

fn refused(message: &str) -> RuntimeError {
    RuntimeError::Rejected(message.to_string())
}

/// The signed-in account and person as one digest. An API key, a missing
/// sign-in, a free plan or one billed by usage is refused: a run is on the
/// subscription or it does not happen.
pub(crate) async fn signed_in(login_file: &Path) -> Result<String, RuntimeError> {
    let raw = tokio::fs::read(login_file).await.map_err(|error| {
        tracing::debug!(error = %error.kind(), "codex cloud: sign-in not readable");
        refused(SIGN_IN)
    })?;
    let doc: Value = serde_json::from_slice(&raw).map_err(|error| {
        tracing::debug!(line = error.line(), "codex cloud: sign-in not readable");
        refused(SIGN_IN)
    })?;
    if doc["auth_mode"].as_str() != Some("chatgpt") {
        return Err(refused(SIGN_IN));
    }
    // A key saved beside the ChatGPT sign-in is a way to be billed for it.
    if !matches!(&doc["OPENAI_API_KEY"], Value::Null) && doc["OPENAI_API_KEY"].as_str() != Some("")
    {
        return Err(refused(
            "Codex Cloud runs only on a ChatGPT subscription; an API key is saved beside the sign-in (run `codex logout`, then `codex login`)",
        ));
    }
    let claims = doc["tokens"]["id_token"].as_str().and_then(claims);
    let claim = |key: &str| {
        claims
            .as_ref()
            .and_then(|c| c[key].as_str())
            .filter(|v| !v.is_empty())
    };
    let account = doc["tokens"]["account_id"].as_str();
    let (Some(account), Some(user), Some(plan)) = (
        account,
        claim("chatgpt_user_id"),
        claim("chatgpt_plan_type"),
    ) else {
        return Err(refused(SIGN_IN));
    };
    if account.is_empty() || claim("chatgpt_account_id") != Some(account) {
        return Err(refused(SIGN_IN));
    }
    // Codex's KnownPlan includes consumption and automation plans without
    // "usage_based" in the name. Unknown future plans need review too.
    if !matches!(
        plan.to_ascii_lowercase().as_str(),
        "go" | "plus" | "pro" | "prolite" | "promax" | "team" | "self_serve_business_prolite"
    ) {
        return Err(refused(
            "Codex Cloud needs a recognized subscription plan. This account's billing mode is unsupported or unknown.",
        ));
    }
    let digest = Sha256::digest(format!("{account}\n{user}"));
    Ok(crate::session_import::files::hex(&digest))
}

/// The OpenAI claims of an id token. Not a signature check: the file is the
/// CLI's own, and Cloud checks the token itself.
fn claims(token: &str) -> Option<Value> {
    let body = token.split('.').nth(1)?;
    let raw = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(body.trim_end_matches('='))
        .ok()?; // silent-ok: no claims is refused by the caller
    let mut doc: Value = serde_json::from_slice(&raw).ok()?; // silent-ok: no claims is refused by the caller
    Some(doc[CLAIMS].take())
}
