//! Why a Codex turn failed, in words a person can act on (T3 Code's
//! classes): Codex's own code decides the class, its message is shown
//! redacted and in one line, and a full plan window decides whether a "too
//! many requests" is the plan's limit or a moment's congestion.

use serde_json::Value;

/// What a failure asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Class {
    /// The plan's limit: the thread resumes when it resets.
    UsageLimit,
    /// The provider refused for the number of requests. The plan's limit
    /// only when one of its windows is full.
    RateLimited,
    /// The model has no capacity right now: the turn is carried on.
    Overloaded,
    /// The saved history can no longer be sent to the model.
    HistoryRejected,
    Other,
}

pub(super) const LIMIT_REACHED: &str = "usage_limit: the ChatGPT plan limit for Codex is reached";
pub(super) const SIGN_IN_REQUIRED: &str = "codex: sign-in required (run `codex login`)";
const RETRY: &str = "send a message to retry";

/// `codexErrorInfo` is a name, or an object with that one key.
fn code(error: &Value) -> Option<String> {
    let info = &error["codexErrorInfo"];
    info.as_str()
        .map(str::to_string)
        .or_else(|| info.as_object()?.keys().next().cloned())
}

/// The HTTP status some codes carry.
fn http_status(error: &Value) -> Option<u64> {
    let detail = error["codexErrorInfo"].as_object()?.values().next()?;
    detail.get("httpStatusCode").and_then(Value::as_u64)
}

/// What the provider said: Codex may hand its JSON body on as the message.
fn said(error: &Value) -> Option<String> {
    let message = error.get("message").and_then(Value::as_str)?.trim();
    let inner = serde_json::from_str::<Value>(message)
        .ok() // silent-ok: most messages are plain text
        .and_then(|body| {
            let at = ["/error/message", "/message", "/detail"];
            at.iter()
                .find_map(|p| Some(body.pointer(p)?.as_str()?.to_string()))
        });
    crate::approval_reason::bounded(inner.as_deref().unwrap_or(message))
}

pub(super) fn class(error: &Value) -> Class {
    let message = error
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if message.contains("invalid_encrypted_content") {
        return Class::HistoryRejected;
    }
    match code(error).as_deref() {
        Some("usageLimitExceeded") => Class::UsageLimit,
        Some("rateLimitExceeded") => Class::RateLimited,
        Some("serverOverloaded") => Class::Overloaded,
        _ if http_status(error) == Some(429) => Class::RateLimited,
        _ => Class::Other,
    }
}

/// The turn's error text. `window_full`: a window of the plan is used up.
pub(super) fn words(error: Option<&Value>, window_full: bool) -> String {
    let Some(error) = error else {
        return "codex turn failed (unknown)".into();
    };
    let code = code(error).unwrap_or_else(|| "unknown".into());
    match class(error) {
        Class::UsageLimit => return LIMIT_REACHED.into(),
        Class::RateLimited if window_full => return LIMIT_REACHED.into(),
        Class::RateLimited => {
            return format!("codex: too many requests right now; {RETRY}");
        }
        Class::Overloaded => {
            return format!("codex: the model is at capacity; {RETRY} or pick another model");
        }
        Class::HistoryRejected => {
            return "codex: the saved session can no longer be sent to the model; the next \
                    message starts a fresh session with this thread's context"
                .into();
        }
        Class::Other => {}
    }
    match code.as_str() {
        "unauthorized" => SIGN_IN_REQUIRED.into(),
        "contextWindowExceeded" => "codex: the context window is full".into(),
        "modelNotFound" => "codex: this account cannot use the model; pick another".into(),
        "httpConnectionFailed"
        | "responseStreamConnectionFailed"
        | "responseStreamDisconnected"
        | "responseTooManyFailedAttempts"
            if http_status(error).is_none() =>
        {
            format!("codex: the connection to the provider was lost; {RETRY}")
        }
        _ => match said(error) {
            Some(said) => format!("codex: {said} ({code})"),
            None => format!("codex turn failed ({code})"),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_failure_says_what_happened_and_what_to_do() {
        let words = |error: Value, full: bool| super::words(Some(&error), full);
        let exhausted = json!({"message": "exceeded retry limit, last status: 429",
            "codexErrorInfo": {"responseTooManyFailedAttempts": {"httpStatusCode": 429}}});
        // Too many requests is the plan's limit only when a window is full.
        assert_eq!(words(exhausted.clone(), true), LIMIT_REACHED);
        assert_eq!(
            words(exhausted, false),
            "codex: too many requests right now; send a message to retry"
        );
        let dropped = json!({"message": "stream disconnected before completion",
            "codexErrorInfo": {"responseStreamDisconnected": {"httpStatusCode": null}}});
        assert_eq!(
            words(dropped, false),
            "codex: the connection to the provider was lost; send a message to retry"
        );
        // A code this build does not know still says what Codex said, with
        // the provider's JSON body opened and its paths withheld.
        let unknown = json!({"message": "{\"error\":{\"message\":\"Bad value in /home/me/x.toml\"}}",
            "codexErrorInfo": "somethingNew"});
        let text = words(unknown, false);
        assert!(text.starts_with("codex: Bad value in "), "{text}");
        assert!(text.ends_with("(somethingNew)") && !text.contains("/home/me"));
        assert_eq!(
            class(
                &json!({"message": "{\"error\":{\"code\":\"invalid_encrypted_content\"}}",
                "codexErrorInfo": "badRequest"})
            ),
            Class::HistoryRejected
        );
    }
}
