//! Why an action did not work, in words the agent or the person can act on.

use serde_json::{Value, json};

pub(crate) type Answer = Result<Value, GameError>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GameError {
    pub(crate) code: &'static str,
    pub(crate) message: String,
}

impl GameError {
    pub(crate) fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    pub(crate) fn invalid(message: impl Into<String>) -> Self {
        Self::new("invalid_request", message)
    }

    pub(crate) fn not_found(message: impl Into<String>) -> Self {
        Self::new("not_found", message)
    }

    /// A file or program of the game did not work. The cause stands in the
    /// message: the folder is the person's own.
    pub(crate) fn io(what: impl std::fmt::Display, error: impl std::fmt::Display) -> Self {
        Self::new("io", format!("{what}: {error}"))
    }

    pub(crate) fn document(&self) -> Value {
        json!({"ok": false, "error": self.code, "message": self.message})
    }
}

/// The action's own fields, read into `T`.
pub(crate) fn args<T: serde::de::DeserializeOwned>(raw: &Value) -> Result<T, GameError> {
    let given = if raw.is_null() {
        Value::Object(Default::default())
    } else {
        raw.clone()
    };
    serde_json::from_value(given).map_err(|e| GameError::invalid(e.to_string()))
}
