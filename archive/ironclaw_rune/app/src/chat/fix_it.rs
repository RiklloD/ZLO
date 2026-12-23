//! The fix-it line under a failed call: the host's own setup remedy ("this
//! install has no OAuth callback; run `zlo serve` …"), and, when the call
//! named its extension, a button to that extension's setup in
//! Settings → Plugins. One quiet line in the card language, no new colour.

use rune::{El, col, icon, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit};

use super::flow;
use crate::icons;
use crate::state::{Page, State};

pub(crate) fn render(s: &State, key: &str, words: &str, extension: Option<&str>, k: &Kit) -> El {
    let p = &s.palette;
    let mut body = col().gap(6.).grow(1.).min_w(0.).child(
        text(words.to_string())
            .key(format!("{key}-text"))
            .font(flow::type_at(s, 12., 18., 400.))
            .color(p.text_muted)
            .wrap()
            .max_lines(6)
            .selectable(true),
    );
    if let Some(extension) = extension {
        let id = extension.to_string();
        body = body.child(
            row().child(
                Button::new("Open plugin settings")
                    .variant(ButtonVariant::Neutral)
                    .control_size(ControlSize::Regular)
                    .help("Settings → Plugins, at this plugin's setup")
                    .on_press(move |s: &mut State| open_setup(s, id.clone()))
                    .build(k)
                    .key(format!("{key}-settings")),
            ),
        );
    }
    row()
        .key(format!("{key}-fix"))
        .w_full()
        .gap(8.)
        .items_start()
        .pl(4.)
        .child(icon(&icons::SETTINGS, 12.).color(p.text_muted).mt(3.))
        .child(body)
}

/// Settings → Plugins with `id`'s setup open (as Settings → Keys does).
pub(crate) fn open_setup(s: &mut State, id: String) {
    crate::workspace::show(s, Page::Extensions);
    crate::pages::extensions::open_setup_for(s, id);
}
