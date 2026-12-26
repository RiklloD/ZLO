//! Microsoft Graph over the host's HTTP capability. The host injects the
//! person's token at its boundary; this guest never sees it.

use serde_json::Value;

use crate::exports::near::agent::tool::{ErrorKind, GuestFailure};
use crate::near::agent::host;

pub(crate) const GRAPH: &str = "https://graph.microsoft.com/v1.0";

/// One request to Graph, as `tools.rs` plans it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Call {
    pub(crate) method: &'static str,
    pub(crate) url: String,
    pub(crate) prefer: Vec<String>,
    pub(crate) content_type: &'static str,
    pub(crate) body: Option<Vec<u8>>,
}

impl Call {
    pub(crate) fn new(method: &'static str, path: &str) -> Self {
        Self {
            method,
            url: format!("{GRAPH}{path}"),
            prefer: Vec::new(),
            content_type: "application/json",
            body: None,
        }
    }

    pub(crate) fn get(path: &str) -> Self {
        Self::new("GET", path)
    }

    pub(crate) fn post(path: &str, body: &Value) -> Self {
        Self::new("POST", path).json(body)
    }

    pub(crate) fn json(mut self, body: &Value) -> Self {
        self.body = Some(body.to_string().into_bytes());
        self
    }

    pub(crate) fn prefer(mut self, preference: impl Into<String>) -> Self {
        self.prefer.push(preference.into());
        self
    }

    fn headers(&self) -> String {
        let mut headers = serde_json::Map::new();
        if self.body.is_some() {
            headers.insert("Content-Type".into(), self.content_type.into());
        }
        if !self.prefer.is_empty() {
            headers.insert("Prefer".into(), self.prefer.join(", ").into());
        }
        Value::Object(headers).to_string()
    }
}

/// Bound a message before it rides in a failure; the host bounds and scrubs again.
pub(crate) fn bounded(message: &str) -> String {
    message.chars().take(512).collect()
}

pub(crate) fn input_failure(code: &str, message: impl AsRef<str>) -> GuestFailure {
    GuestFailure {
        kind: ErrorKind::Input,
        code: Some(code.to_string()),
        message: Some(bounded(message.as_ref())),
    }
}

fn transport_failure(failure: &host::HttpFailure) -> GuestFailure {
    let kind = match failure.kind {
        host::HttpErrorKind::AuthRequired => ErrorKind::AuthRequired,
        host::HttpErrorKind::Input => ErrorKind::Input,
        host::HttpErrorKind::OutputTooLarge => ErrorKind::OutputTooLarge,
        host::HttpErrorKind::Executor => ErrorKind::Executor,
        host::HttpErrorKind::NetworkDenied => ErrorKind::NetworkDenied,
        host::HttpErrorKind::Client => ErrorKind::Client,
        host::HttpErrorKind::OperationFailed => ErrorKind::OperationFailed,
    };
    GuestFailure {
        kind,
        code: failure
            .code
            .clone()
            .or_else(|| Some("microsoft_graph_transport_error".into())),
        message: failure.message.as_deref().map(bounded),
    }
}

/// Graph's own words where it gives them: `{"error":{"code","message"}}`.
pub(crate) fn status_message(status: u16, body: &[u8]) -> String {
    let parsed: Option<Value> = serde_json::from_slice(body).ok();
    let error = parsed.as_ref().and_then(|body| body.get("error"));
    let text = |name: &str| {
        error
            .and_then(|error| error.get(name))
            .and_then(Value::as_str)
    };
    match (text("code"), text("message")) {
        (Some(code), Some(message)) => bounded(&format!(
            "Microsoft Graph answered {status} {code}: {message}"
        )),
        _ => format!("Microsoft Graph answered {status}"),
    }
}

pub(crate) fn send_bytes(call: &Call) -> Result<Vec<u8>, GuestFailure> {
    host::log(
        host::LogLevel::Debug,
        &format!("Microsoft Graph: {}", call.method),
    );
    let response = host::http_request(
        call.method,
        &call.url,
        &call.headers(),
        call.body.as_deref(),
        None,
    )
    .map_err(|error| transport_failure(&error))?;
    if (200..300).contains(&response.status) {
        return Ok(response.body);
    }
    if response.status == 401 {
        return Err(GuestFailure {
            kind: ErrorKind::AuthRequired,
            code: Some("microsoft_graph_status_401".to_string()),
            message: None,
        });
    }
    Err(GuestFailure {
        kind: ErrorKind::Client,
        code: Some(format!("api_status_{}", response.status)),
        message: Some(status_message(response.status, &response.body)),
    })
}

/// The answer as JSON; `Null` for an empty one (202, 204).
pub(crate) fn send(call: &Call) -> Result<Value, GuestFailure> {
    let body = send_bytes(call)?;
    if body.is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_slice(&body).map_err(|error| GuestFailure {
        kind: ErrorKind::Executor,
        code: Some("invalid_json_response".to_string()),
        message: Some(bounded(&error.to_string())),
    })
}

/// The arguments of one call. The host has validated them against the tool's
/// schema already; what is missing here is still refused by name.
pub(crate) struct Args(pub(crate) Value);

impl Args {
    pub(crate) fn text(&self, name: &str) -> Option<&str> {
        self.0
            .get(name)
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty())
    }

    pub(crate) fn need(&self, name: &str) -> Result<&str, GuestFailure> {
        self.text(name)
            .ok_or_else(|| input_failure("missing_parameter", format!("{name} is needed")))
    }

    /// A value as one segment of a path.
    pub(crate) fn segment(&self, name: &str) -> Result<String, GuestFailure> {
        self.need(name).map(encode)
    }

    pub(crate) fn flag(&self, name: &str) -> bool {
        self.0.get(name).and_then(Value::as_bool).unwrap_or(false)
    }

    pub(crate) fn count(&self, name: &str, default: u64, most: u64) -> u64 {
        self.0
            .get(name)
            .and_then(Value::as_u64)
            .unwrap_or(default)
            .clamp(1, most)
    }

    /// The next page's own address, which Graph hands out whole. Only one of
    /// Graph's is followed: the token would go wherever it points.
    pub(crate) fn page(&self) -> Result<Option<&str>, GuestFailure> {
        match self.text("page_token") {
            None => Ok(None),
            Some(url) if url.starts_with("https://graph.microsoft.com/v1.0/") => Ok(Some(url)),
            Some(_) => Err(input_failure(
                "invalid_page_token",
                "page_token must be the next_page_token of an earlier answer",
            )),
        }
    }
}

/// Percent-encode everything outside the unreserved set; `.` and `..` would
/// change the path, so they are refused by encoding their dots too.
pub(crate) fn encode(text: &str) -> String {
    if text.chars().all(|c| c == '.') {
        return "%2E".repeat(text.len());
    }
    urlencoding::encode(text).into_owned()
}

pub(crate) fn list(value: &Value) -> &[Value] {
    value
        .get("value")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
}

/// `{"<name>": [...], "next_page_token": ...}`
pub(crate) fn page_of(name: &str, answer: &Value, item: impl Fn(&Value) -> Value) -> Value {
    let mut out = serde_json::Map::new();
    out.insert(
        name.to_string(),
        Value::Array(list(answer).iter().map(item).collect()),
    );
    if let Some(next) = answer.get("@odata.nextLink").and_then(Value::as_str) {
        out.insert("next_page_token".into(), next.into());
    }
    Value::Object(out)
}

/// Leaves out what is null, so an answer holds what is known and nothing else.
pub(crate) fn compact(value: Value) -> Value {
    match value {
        Value::Object(fields) => Value::Object(
            fields
                .into_iter()
                .filter(|(_, value)| !value.is_null())
                .collect(),
        ),
        other => other,
    }
}
