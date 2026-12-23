//! "Why the agent asked": the reason behind an action, in the agent's words. An
//! approval card shows it under the request; a tool or
//! settled approval in the activity tree opens to it, so a call that ran
//! without asking (auto-approve) still says why it ran. The reason itself comes
//! from the transcript (`zlo_client::transcript`).

const LABEL: &str = "Why: ";

/// An activity row's opened text with the reason on top, so a row with a
/// reason can always be opened to read it.
pub(super) fn leaf_body(reason: Option<&str>, body: Option<String>) -> Option<String> {
    match (shown(reason), body) {
        (Some(reason), Some(body)) => Some(format!("{LABEL}{reason}\n\n{body}")),
        (Some(reason), None) => Some(format!("{LABEL}{reason}")),
        (None, body) => body,
    }
}

/// A reason with words in it.
pub(super) fn shown(reason: Option<&str>) -> Option<&str> {
    reason.map(str::trim).filter(|r| !r.is_empty())
}
