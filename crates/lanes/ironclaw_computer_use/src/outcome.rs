//! What a computer-use call comes back as: its outcome, and the
//! model-visible codes for a call that did not run or did not finish.

use ironclaw_product_contracts::computer_use::COMPUTER_USE_RESULT_FRAME;
use serde_json::{Value, json};

/// Which Stop holds a thread's computer use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopSource {
    /// The Stop button in the computer-use viewer (this person's session).
    Viewer,
    /// The thread's run was stopped or cancelled (the chat's Stop).
    Thread,
}

/// Why a call did not run, or did not finish. Each has a stable,
/// model-visible code ([`ComputerUseOutcome::code`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefusalCode {
    /// A Stop holds the thread's actions (`cancelled`): `by` made it, and it
    /// holds for `hold_secs` (the configured hold) after it was made.
    Cancelled {
        by: StopSource,
        hold_secs: u64,
    },
    /// Stop was pressed while the call ran; its effect is unknown
    /// (`cancelled`).
    CancelledInFlight,
    /// The user took over the desktop.
    HumanHasControl,
    /// The person set this thread to read-only and the tool acts.
    ReadOnly,
    Timeout,
    Unavailable,
    UnknownTool,
    /// Too many live sessions.
    Busy,
    /// No engine is installed (or computer use is turned off).
    NotInstalled,
    /// The engine was switched since this thread last used computer use.
    EngineChanged,
    /// The engine was switched while this action ran (`engine_changed`).
    EngineChangedInFlight,
    /// The caller repeated the exact same acting tool and arguments right
    /// after an unverified or timed-out outcome without reading state first.
    UnverifiedRetry,
}

impl RefusalCode {
    /// The stable code the model and the viewer see.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cancelled { .. } | Self::CancelledInFlight => "cancelled",
            Self::HumanHasControl => "human_has_control",
            Self::ReadOnly => "read_only",
            Self::Timeout => "timeout",
            Self::Unavailable => "unavailable",
            Self::UnknownTool => "unknown_tool",
            Self::Busy => "busy",
            Self::NotInstalled => "not_installed",
            Self::EngineChanged | Self::EngineChangedInFlight => "engine_changed",
            Self::UnverifiedRetry => "unverified_retry",
        }
    }

    fn message(self) -> String {
        let fixed = match self {
            Self::Cancelled { by, hold_secs } => {
                let who = match by {
                    StopSource::Viewer => {
                        "The person pressed Stop in the computer-use viewer for this thread"
                    }
                    StopSource::Thread => "The person stopped this thread's run",
                };
                return format!(
                    "{who}, so computer-use actions are held for about {hold_secs} s after the Stop. This action did not run. Retry after that if the task still needs it, or answer from what you already have and say where you got to."
                );
            }
            Self::CancelledInFlight => {
                "Stopped: the thread's run was stopped or the person pressed Stop while this action was running. Whether it took effect is unknown; read the app's state again to check."
            }
            Self::ReadOnly => {
                "The person set this thread's computer use to read-only: you may read the screen (list windows, read app state, take screenshots) but not click, type or change anything. This action did not run. Answer from what you can read, and say which action you would have taken."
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
            Self::UnverifiedRetry => {
                "The previous call to this tool with the exact same arguments had an unverified outcome. Read the window state first (e.g. get_window_state, get_app_state or verify_state) to check whether it already took effect before retrying, so you do not click, type, or send twice."
            }
        };
        fixed.to_string()
    }

    /// The viewer's status for a call that ended this way.
    pub(crate) fn viewer_status(self) -> &'static str {
        match self {
            Self::CancelledInFlight | Self::Timeout | Self::EngineChangedInFlight => "unknown",
            Self::Cancelled { .. }
            | Self::HumanHasControl
            | Self::ReadOnly
            | Self::Busy
            | Self::EngineChanged
            | Self::UnverifiedRetry => "refused",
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
            Self::Refused(code) => {
                json!({"ok": false, "code": code.as_str(), "error": code.message()})
            }
        }
    }

    pub(crate) fn code(&self) -> Option<&'static str> {
        match self {
            Self::Completed { .. } => None,
            Self::Refused(code) => Some(code.as_str()),
        }
    }
}
