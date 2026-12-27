//! Keeping the computer from going to sleep by itself.

use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::Duration;

use windows_sys::Win32::System::Power::{
    ES_CONTINUOUS, ES_SYSTEM_REQUIRED, GetSystemPowerStatus, SYSTEM_POWER_STATUS,
    SetThreadExecutionState,
};

/// How often the power is looked at: a laptop taken off its cable may go to
/// sleep that much later.
const LOOK_EVERY: Duration = Duration::from_secs(30);

/// Hold off the automatic sleep while there is mains power, until the sender
/// of `ended` is gone. Blocks: what it asks for belongs to the thread that
/// asked, so give it one of its own. The screen may still go dark, and
/// Sleep in the menu and closing the lid do what they always did.
pub fn stay_awake_on_mains(ended: &Receiver<()>) {
    let mut awake = false;
    loop {
        let wanted = on_mains();
        if wanted != awake {
            let state = if wanted {
                ES_CONTINUOUS | ES_SYSTEM_REQUIRED
            } else {
                ES_CONTINUOUS
            };
            // SAFETY: takes flags only.
            if unsafe { SetThreadExecutionState(state) } == 0 {
                tracing::debug!("Windows refused to be kept awake");
            }
            awake = wanted;
        }
        match ended.recv_timeout(LOOK_EVERY) {
            Err(RecvTimeoutError::Timeout) => {}
            // The thread ends, and with it what it asked for.
            Ok(()) | Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

/// Whether the computer has mains power. Unknown (a desktop without power
/// management) reads as yes.
fn on_mains() -> bool {
    // SAFETY: the structure is plain data for which all zeroes is valid.
    let mut status: SYSTEM_POWER_STATUS = unsafe { std::mem::zeroed() };
    // SAFETY: `status` outlives the call.
    let read = unsafe { GetSystemPowerStatus(&mut status) } != 0;
    const ON_BATTERY: u8 = 0;
    !read || status.ACLineStatus != ON_BATTERY
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_watch_ends_with_its_sender() {
        let (watch, ended) = std::sync::mpsc::channel();
        let thread = std::thread::spawn(move || super::stay_awake_on_mains(&ended));
        drop(watch);
        thread.join().unwrap();
    }
}
