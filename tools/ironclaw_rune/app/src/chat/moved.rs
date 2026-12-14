//! The composer of a thread sent to another computer
//! (`crate::remote::thread_move`): closed. In its place one flat line says
//! where the thread continues, with "Open on <computer>", which follows the
//! thread to its live copy. The rows above stay to read.

use rune::{El, row};
use rune_kit::Kit;

use super::ChatState;
use crate::design;
use crate::icons;
use crate::remote::thread_move;
use crate::state::State;
use crate::workspace::ui::{self, SM, t};

/// The closed composer of a moved thread, or `None` for one that is not.
pub(super) fn closed(s: &State, chat: &ChatState, k: &Kit) -> Option<El> {
    if chat.embedded {
        return None;
    }
    thread_move::moved_away(s, &chat.thread_id)?;
    let from = s.onboarding.computer.key();
    let live = thread_move::live_copy(s, &from, &chat.thread_id)?;
    // The line names where the thread is now, as the button does.
    let why = thread_move::continues_on(&live.label);
    let p = &s.palette;
    let (fill, rim) = super::composer::composer_surface(p, false);
    let thread = chat.thread_id.clone();
    let open = ui::small_button(k, &format!("Open on {}", live.label), false, move |s| {
        thread_move::open_live(s, &from, &thread)
    });
    Some(
        row()
            .key(chat.composer_key())
            .w_full()
            .max_w(super::content_width(s))
            .radius(design::COMPOSER_RADIUS)
            .fill(fill)
            .border(1., rim)
            .px(14.)
            .py(10.)
            .gap(10.)
            .center_y()
            .child(ui::glyph(&icons::MONITOR, 14., p.text_faint))
            .child(
                t(why, SM, p.text_muted)
                    .key("composer-moved-why")
                    .grow(1.)
                    .min_w(0.)
                    .wrap(),
            )
            .child(open.key("composer-moved-open")),
    )
}
