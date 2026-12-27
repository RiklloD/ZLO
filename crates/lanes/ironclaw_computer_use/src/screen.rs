//! A private screen for a thread on a Linux machine with no desktop session
//! (a server, or a computer started without its desktop): an X server drawn
//! in memory, a window manager, a session bus and the accessibility service,
//! all of them ZLO's own children. The engine and the apps it opens run
//! there, so two threads never share a pointer, a focus or a window.
//!
//! The screen belongs to the session, not to the engine's process: Stop and
//! a restarted engine leave the agent's apps open. It ends with the session.
//!
//! Its session bus is private too. A shared one would hand a second
//! thread's launch of a single-instance app to the first thread's window.
//! The price: saved logins in the person's keyring are out of reach there
//! ([`guide_note`] says so to the agent).

use crate::engine::Engine;

/// Where distributions keep the accessibility service, which is on no `PATH`.
pub(crate) const ACCESSIBILITY_DIRS: &str =
    "/usr/libexec:/usr/lib/at-spi2-core:/usr/libexec/at-spi2-core:/usr/lib";

/// The tool an engine opens apps with (Cua Driver's name for it).
const LAUNCH_TOOL: &str = "launch_app";

/// Told to the agent once, with `engine`'s guide. The screen starts empty,
/// so an engine that cannot open apps (Open Computer Use) is no use on it.
pub(crate) fn guide_note(engine: &Engine) -> String {
    let start = match engine.tool(LAUNCH_TOOL) {
        Some(_) => "It starts empty: open what you need with computer_use_launch_app.",
        None => {
            "It starts empty, and this engine cannot open apps: tell the person to switch to the Cua Driver engine in Settings → Plugins → Computer Use, then stop."
        }
    };
    format!("{NOTE_START} {start} {NOTE_END}")
}

const NOTE_START: &str = "[This thread's screen]\nThis computer runs without a desktop, so ZLO gave this thread a private virtual screen.";
const NOTE_END: &str = "An app started from a shell does not appear on it. The person can watch it but cannot click or type on it, so never wait for them to answer a prompt there. Logins saved in their keyring are not available: do not open their own Chrome, Edge or Brave profile here, use a separate one.\n[End of note]";

#[cfg(target_os = "linux")]
pub(crate) use linux::{VirtualScreen, available};

#[cfg(target_os = "linux")]
mod linux;

#[cfg(not(target_os = "linux"))]
pub(crate) use elsewhere::{VirtualScreen, available};

/// Other systems always have a desktop to drive.
#[cfg(not(target_os = "linux"))]
mod elsewhere {
    use std::ffi::OsStr;

    use crate::error::ComputerUseError;

    pub(crate) enum VirtualScreen {}

    impl VirtualScreen {
        pub(crate) async fn start(_path: &OsStr) -> Result<Option<Self>, ComputerUseError> {
            Ok(None)
        }

        pub(crate) fn env(&self) -> &[(String, String)] {
            match *self {}
        }

        pub(crate) fn alive(&mut self) -> bool {
            match *self {}
        }
    }

    pub(crate) fn available(_path: &OsStr) -> bool {
        false
    }
}
