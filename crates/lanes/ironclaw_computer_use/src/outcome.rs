//! What a computer-use call comes back as: its outcome, and the
//! model-visible codes for a call that did not run or did not finish.

use ironclaw_product_contracts::computer_use::COMPUTER_USE_RESULT_FRAME;
use serde::Serialize;
use serde_json::{Value, json};

/// Why a call did not run, or did not finish. Model-visible codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RefusalCode {
    /// Stop was pressed before the call.
    Cancelled,
    /// Stop was pressed while the call ran; its effect is unknown.
    #[serde(rename = "cancelled")]
    CancelledInFlight,
    /// The user took over the desktop.
    HumanHasControl,
    Timeout,
    Unavailable,
    UnknownTool,
    /// Too many live sessions.
    Busy,
    /// No engine is installed (or computer use is turned off).
    NotInstalled,
    /// The engine was switched since this thread last used computer use.
    EngineChanged,
    /// The engine was switched while this action ran.
    #[serde(rename = "engine_changed")]
    EngineChangedInFlight,
}

impl RefusalCode {
    fn message(self) -> &'static str {
        match self {
            Self::Cancelled => {
                "The user pressed Stop in the computer-use viewer. Stop driving the desktop and tell them where you got to."
            }
            Self::CancelledInFlight => {
                "Stopped: the turn was interrupted or the user pressed Stop while this action was running. Whether it took effect is unknown; read the app's state again to check."
            }
            Self::HumanHasControl => {
                "The user has taken over the desktop. Wait until they hand it back; do not retry now."
            }
            Self::Timeout => {
                "The computer-use engine did not answer in time; the outcome is unknown. Read the app's state again before retrying."
            }
            Self::Unavailable => "Computer Use is unavailable right now.",
            Self::UnknownTool => {
                "That computer-use tool does not exist. The engine may have been switched: use the computer_use tools you are offered now, starting with a fresh read of the app's state."
            }
            Self::Busy => "Too many computer-use sessions are open; try again later.",
            Self::NotInstalled => {
                "Computer use is not set up on this computer. Tell the user they can install it in Settings → Plugins → Computer Use."
            }
            Self::EngineChanged => {
                "The computer-use engine was switched, so nothing from before carries over (element references, window ids). This action did not run. Read the app's state again with the computer_use tools you are offered now."
            }
            Self::EngineChangedInFlight => {
                "The computer-use engine was switched while this action ran: whether it took effect is unknown. Read the app's state again with the computer_use tools you are offered now before doing anything else."
            }
        }
    }

    /// The viewer's status for a call that ended this way.
    pub(crate) fn viewer_status(self) -> &'static str {
        match self {
            Self::CancelledInFlight | Self::Timeout | Self::EngineChangedInFlight => "unknown",
            Self::Cancelled | Self::HumanHasControl | Self::Busy | Self::EngineChanged => "refused",
            Self::Unavailable | Self::UnknownTool | Self::NotInstalled => "failed",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ComputerUseOutcome {
    /// The server answered. `is_error` is the tool's own failure flag.
    Completed {
        text: String,
        is_error: bool,
        frame_seq: Option<u64>,
    },
    Refused(RefusalCode),
}

impl ComputerUseOutcome {
    /// The model-visible document. A failed action says so in the server's
    /// own words; screenshots stay host-side unless the caller attaches them.
    pub fn to_json(&self) -> Value {
        match self {
            Self::Completed {
                text,
                is_error: false,
                frame_seq,
            } => match frame_seq {
                // The host strips the frame number before the model sees it.
                Some(seq) => json!({"ok": true, "result": text, COMPUTER_USE_RESULT_FRAME: seq}),
                None => json!({"ok": true, "result": text}),
            },
            Self::Completed {
                text,
                is_error: true,
                ..
            } => {
                let text = if text.is_empty() {
                    "The action failed."
                } else {
                    text
                };
                json!({"ok": false, "code": "action_failed", "error": text})
            }
            Self::Refused(code) => json!({"ok": false, "code": code, "error": code.message()}),
        }
    }

    pub(crate) fn code(&self) -> Option<&'static str> {
        match self {
            Self::Completed { .. } => None,
            Self::Refused(RefusalCode::Cancelled | RefusalCode::CancelledInFlight) => {
                Some("cancelled")
            }
            Self::Refused(RefusalCode::HumanHasControl) => Some("human_has_control"),
            Self::Refused(RefusalCode::Timeout) => Some("timeout"),
            Self::Refused(RefusalCode::Unavailable) => Some("unavailable"),
            Self::Refused(RefusalCode::UnknownTool) => Some("unknown_tool"),
            Self::Refused(RefusalCode::Busy) => Some("busy"),
            Self::Refused(RefusalCode::NotInstalled) => Some("not_installed"),
            Self::Refused(RefusalCode::EngineChanged | RefusalCode::EngineChangedInFlight) => {
                Some("engine_changed")
            }
        }
    }
}
