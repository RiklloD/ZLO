//! The words ZLO uses for the computer it runs on, its file manager, its
//! token store and its shortcut keys, picked for the operating system the
//! app was built for: "this Mac", Finder and ⌘N on macOS; "this computer",
//! Files and Ctrl+N on Linux.
//!
//! Every user-facing string that names something platform-specific goes
//! through here (or [`crate::mac_or`]) instead of spelling the Mac word out.
//! Shortcut hints are written both ways with [`crate::mac_or`]: "⇧⌘P" on
//! macOS, "Ctrl+Shift+P" on Linux, where Ctrl is the shortcut key.

/// `$mac` on macOS, `$other` elsewhere. Usable in `const` items.
#[macro_export]
macro_rules! mac_or {
    ($mac:expr, $other:expr $(,)?) => {
        if cfg!(target_os = "macos") {
            $mac
        } else {
            $other
        }
    };
}

/// The computer ZLO runs on, mid-sentence: "Run IronClaw on this Mac".
pub const THIS_COMPUTER: &str = mac_or!("this Mac", "this computer");
/// The same at the start of a sentence.
pub const THIS_COMPUTER_UPPER: &str = mac_or!("This Mac", "This computer");
/// Where device tokens are kept (`crate::keychain`), as an error prefix.
pub const TOKEN_STORE: &str = mac_or!("Keychain", "Token file");
/// A terminal window, mid-sentence: "Run it in Terminal instead".
pub const A_TERMINAL: &str = mac_or!("Terminal", "a terminal");
