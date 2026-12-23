//! Setup's Connect step: "Let your other computers use this one", Tailscale
//! access in one click (`remote enable`) when Tailscale is up and the
//! switch is still off (`remote::tailnet_offer::access_offer`). When
//! Tailscale itself is missing or signed out, Settings → Computers' status
//! strip names that step; this row stays away.

use rune::{El, row, text};
use rune_kit::Kit;

use crate::pages::common::controls::{Look, Size, button_sized};
use crate::pages::common::ts::xs;
use crate::pages::common::{loading, pressable};
use crate::remote::{pairing, tailnet_offer};
use crate::state::State;

/// What the row says the switch does.
pub const WHAT_IT_DOES: &str = "Your computers signed in to the same Tailscale account can \
     connect to this one in one click and start threads on it. Nothing outside your tailnet can reach it.";

pub fn row_view(s: &State, k: &Kit) -> Option<El> {
    let p = &s.palette;
    let access = &s.remote.page.remote_access;
    if !access.busy && (access.note.is_some() || !tailnet_offer::access_offer(s)) {
        // Turned on: what `remote enable` said (a restart it still needs
        // included), in place of the button.
        let note = access.note.as_ref()?;
        return Some(
            text(note.clone())
                .key("tailnet-access-note")
                .font(xs())
                .color(p.text_muted)
                .wrap()
                .pt(8.),
        );
    }
    let mut line = rune::col()
        .w_full()
        .gap(1.)
        .child(text(WHAT_IT_DOES).font(xs()).color(p.text_muted).wrap());
    if let Some(e) = &access.error {
        line = line.child(text(e.clone()).font(xs()).color(p.danger).wrap());
    }
    let busy = access.busy;
    let button = pressable(
        loading(
            button_sized(
                if busy { "Turning on…" } else { "Turn on" },
                Look::Secondary,
                Size::Small,
            )
            .on_press(|s: &mut State| pairing::set_remote_access(s, true)),
            busy,
        )
        .build(k),
    )
    .key("tailnet-access-on");
    Some(
        super::view::list_row(
            s,
            "tailnet-access".into(),
            rune::icon(&crate::icons::GLOBE, 16.).color(p.text_muted),
            "Let your other computers use this one",
            Some(line),
            row().child(button),
        )
        .pt(8.),
    )
}
