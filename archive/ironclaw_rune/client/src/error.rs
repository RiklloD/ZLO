use serde::Deserialize;

/// The gateway's redacted error envelope (`WebUiV2HttpErrorBody`): snake_case
/// codes only, never prose.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ApiErrorBody {
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub retryable: bool,
    #[serde(default)]
    pub field: Option<String>,
    #[serde(default)]
    pub validation_code: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("{0}")]
    Config(String),
    /// This Mac's backend has not written its `webui-token` yet: it makes
    /// one on its first start (`zlo serve`), so this is "still starting"
    /// while ZLO runs that backend, never a step for the person.
    #[error("ZLO's engine on {this} has not finished its first start (no key at {}).", .0.display(), this = crate::os_words::THIS_COMPUTER)]
    NoToken(std::path::PathBuf),
    /// No answer: the words are for the person, [`ClientError::detail`] has
    /// the address and the cause for the log.
    #[error("{}", no_answer(.0))]
    Network(#[from] reqwest::Error),
    /// Nothing was sent: the computer of this name is not connected now.
    #[error("{0} isn't answering")]
    Away(String),
    #[error("{message} (HTTP {status})")]
    Api {
        status: u16,
        message: String,
        body: Box<ApiErrorBody>,
    },
    #[error("ZLO could not read the answer: {0}")]
    Decode(String),
    /// A correctable refusal the orchestrator answers with HTTP 200 and
    /// `{"ok": false, "error": code, "message": text}`.
    #[error("{message}")]
    Refused { code: String, message: String },
}

/// Who gave no answer, where the computer's name is not known.
const ENGINE: &str = "ZLO's engine";
const NOT_THERE: &str = "ZLO's engine isn't answering";
const TOO_LATE: &str = "ZLO's engine took too long to answer";
const CUT_OFF: &str = "ZLO's engine broke off before it answered";

/// Why there was no answer, without the address or the library's words.
fn no_answer(e: &reqwest::Error) -> &'static str {
    if e.is_connect() {
        NOT_THERE
    } else if e.is_timeout() {
        TOO_LATE
    } else {
        CUT_OFF
    }
}

/// `message` with `computer` named in place of its engine, when it says
/// that no answer came; `None` when it is about something else.
pub fn unanswered_by(message: &str, computer: Option<&str>) -> Option<String> {
    [NOT_THERE, TOO_LATE, CUT_OFF]
        .iter()
        .any(|words| message.contains(words))
        .then(|| match computer {
            Some(name) => message.replacen(ENGINE, name, 1),
            None => message.to_string(),
        })
}

impl ClientError {
    /// This error for the log: a failed connection with its address and
    /// every cause under it.
    pub fn detail(&self) -> String {
        let Self::Network(e) = self else {
            return self.to_string();
        };
        let mut out = e.to_string();
        let mut cause = std::error::Error::source(e);
        while let Some(e) = cause {
            out.push_str(&format!(": {e}"));
            cause = e.source();
        }
        out
    }

    /// [`ClientError::NoToken`]: the local backend has not started yet.
    pub fn is_no_token(&self) -> bool {
        matches!(self, Self::NoToken(_))
    }

    /// The server's error code (`profile_exists`, …), when it sent one.
    pub fn code(&self) -> Option<&str> {
        match self {
            Self::Refused { code, .. } => Some(code),
            Self::Api { body, .. } => body
                .validation_code
                .as_deref()
                .or(body.kind.as_deref())
                .or(body.error.as_deref()),
            _ => None,
        }
    }

    /// Whether a request that failed this way never reached the computer, so
    /// nothing it asked for can have happened.
    pub fn never_arrived(&self) -> bool {
        match self {
            Self::Network(e) => e.is_connect(),
            Self::Away(_) => true,
            _ => false,
        }
    }

    /// Whether no answer came at all, as opposed to one that refuses.
    pub fn is_unanswered(&self) -> bool {
        matches!(self, Self::Network(_) | Self::Away(_))
    }

    /// The same failure with the computer named, when no answer came.
    pub fn from_computer(self, name: &str) -> Self {
        match self {
            Self::Network(_) => Self::Away(name.to_string()),
            e => e,
        }
    }

    pub fn is_unauthorized(&self) -> bool {
        matches!(self, Self::Api { status: 401, .. })
    }

    pub fn is_not_found(&self) -> bool {
        matches!(self, Self::Api { status: 404, .. })
    }

    /// True for transient transport, rate-limit, or gateway errors where
    /// retrying later can succeed without clearing durable client state.
    pub fn is_retryable(&self) -> bool {
        match self {
            Self::Network(_) | Self::Away(_) => true,
            Self::Api { status, body, .. } => {
                *status == 429 || matches!(status, 502..=504) || body.retryable
            }
            _ => false,
        }
    }

    pub(crate) fn from_status(status: u16, text: &str) -> Self {
        let body: ApiErrorBody = serde_json::from_str(text).unwrap_or_default();
        // Same humanizing the SPA does: most specific code wins.
        let code = body
            .validation_code
            .as_deref()
            .or(body.kind.as_deref())
            .or(body.error.as_deref());
        let mut message = match code {
            Some(code) => humanize(code),
            None if !text.is_empty() && text.len() <= 200 && !text.starts_with('{') => {
                text.trim().to_string()
            }
            None => "Request failed".to_string(),
        };
        if let Some(field) = &body.field {
            message.push_str(&format!(" ({field})"));
        }
        Self::Api {
            status,
            message,
            body: Box::new(body),
        }
    }
}

fn humanize(token: &str) -> String {
    let words = token.replace(['_', '-'], " ");
    let mut chars = words.trim().chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}
