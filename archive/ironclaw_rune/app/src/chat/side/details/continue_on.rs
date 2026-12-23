//! The card's "Continue on <computer>": the open thread sent to another
//! connected computer and opened there (`crate::remote::thread_move`). Off,
//! with the reason, while the thread works or a send is under way; a thread
//! already sent offers "Open on" its live copy instead.

use rune_kit::{Menu, MenuItem};

use super::close;
use crate::icons;
use crate::remote::thread_move;
use crate::state::State;

/// `menu` with one "Continue on …" item per other connected computer; for
/// a thread already sent, "Open on" the computer its live copy is on.
pub(super) fn items(s: &State, thread: &str, mut menu: Menu) -> Menu {
    let from = s.onboarding.computer.key();
    if let Some(live) = thread_move::live_copy(s, &from, thread) {
        let thread = thread.to_string();
        return menu.item(
            MenuItem::new(format!("Open on {}", live.label))
                .icon(&icons::MONITOR)
                .on_select(move |s: &mut State| {
                    close(s);
                    thread_move::open_live(s, &from, &thread);
                }),
        );
    }
    let blocker = thread_move::blocker(s.workspace.inbox.row(thread));
    let busy = thread_move::sending(s, &from, thread);
    let why = blocker.or(busy.then_some("Sending…"));
    // The last send of this thread failed: say why under each choice.
    let failed = s
        .remote
        .thread_move
        .failed
        .as_ref()
        .filter(|f| f.from == from && f.thread == thread)
        .map(|f| f.why.clone());
    for target in thread_move::targets(s, &from) {
        let (from, thread, to) = (from.clone(), thread.to_string(), target.key);
        let mut item = MenuItem::new(format!("Continue on {}", target.label))
            .icon(&icons::MONITOR)
            .disabled(why.is_some())
            .on_select(move |s: &mut State| {
                close(s);
                thread_move::send(s, &from, &thread, &to);
            });
        if let Some(why) = why.map(str::to_string).or_else(|| failed.clone()) {
            item = item.description(why);
        }
        menu = menu.item(item);
    }
    menu
}
