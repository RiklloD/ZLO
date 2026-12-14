//! "Could not send … to Studio": the toast for a "Continue on <computer>"
//! send that failed (`remote::thread_move`). It shows wherever the person
//! is looking, whether the thread was open, on this computer or another;
//! "Try again" sends it again, the close button dismisses it.

use rune::El;
use rune_kit::{Kit, Toast, ToastRegion};

use crate::icons;
use crate::remote::thread_move;
use crate::state::State;

pub fn toast(s: &State, k: &Kit, layer: &mut Vec<El>) {
    let Some(failure) = s.remote.thread_move.failed.as_ref() else {
        return;
    };
    // The computer in the title (never cut off); the thread and the
    // reason below it.
    let description = match failure.title.as_deref() {
        Some(t) => format!("\u{201c}{t}\u{201d}: {}", failure.why),
        None => failure.why.clone(),
    };
    let t = Toast::new(
        format!("thread-move-failed-{}-{}", failure.from, failure.thread),
        format!("Not sent to {}", failure.to_label),
    )
    .description(description)
    .icon(k, &icons::MONITOR)
    .action(k, "Try again", true, |s: &mut State, _| {
        thread_move::retry(s)
    })
    .closable()
    .on_close(thread_move::dismiss);
    layer.push(ToastRegion::new().toast(t.build(k)).build(k));
}

/// Scene `continue-on-failed-toast`: a send from the row menu of Studio's
/// thread (not the focused computer, not open) failed.
pub fn fixture(s: &mut State) {
    use crate::pages::computers::fixtures::STUDIO;
    crate::workspace::fixtures::fixture_inbox_two_computers(s);
    let here = s.onboarding.computer.key();
    thread_move::failed(
        s,
        STUDIO,
        "s-done",
        &here,
        "This thread is still working (or waiting on you). Send it once the turn ends.".into(),
    );
}
