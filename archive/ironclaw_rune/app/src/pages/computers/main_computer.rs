//! Settings → Computers: "Main computer", the one every other computer
//! mirrors (`remote::config_sync::Main`).
//!
//! Values: none (every pair settles a difference by the later change), this
//! computer, or a saved computer, by environment id. Shown once this
//! computer's backend has said which it is (an older one never does), and
//! there is another computer to mirror it.

use rune::{El, Tx, col};
use rune_kit::{Kit, Select, SelectAppearance};

use crate::pages::common::{rows_card, setting_row};
use crate::remote::{self, config_sync};
use crate::state::State;

const NONE_LABEL: &str = "None: the latest change wins";

/// `(environment id, label)` for each choice; `None` is "no main computer".
fn options(s: &State) -> Vec<(Option<String>, String)> {
    let mut out = vec![(None, NONE_LABEL.to_string())];
    if let Some(here) = &s.remote.config_sync.main.here {
        out.push((Some(here.clone()), crate::system::this_computer_label()));
    }
    for env in remote::saved(s) {
        if out
            .iter()
            .all(|(id, _)| id.as_deref() != Some(&env.environment_id))
        {
            out.push((Some(env.environment_id.clone()), env.label.clone()));
        }
    }
    out
}

/// What the row says under its title.
fn explainer(s: &State) -> String {
    if let Some(error) = &s.remote.config_sync.main.error {
        return error.clone();
    }
    match config_sync::main_id(s) {
        None => "Every computer syncs with every other, and the latest change wins. Choose one to make it the source of truth.".into(),
        Some(_) => "The others mirror it: they sync only with it, and where it and another computer both changed the same thing, its version wins (the other's is kept as a copy). Changes made elsewhere still reach it.".into(),
    }
}

/// The "Main computer" row, under the computer cards.
pub fn row_card(s: &State, k: &Kit, layer: &mut Vec<El>) -> Option<El> {
    if s.remote.app_only || remote::saved(s).is_empty() {
        return None;
    }
    let primary = s.remote.config_sync.main.primary.as_ref()?;
    let opts = options(s);
    let current = match primary.id() {
        None => NONE_LABEL.to_string(),
        Some(id) => config_sync::computer_label(s, id),
    };
    let labels: Vec<String> = opts.iter().map(|(_, label)| label.clone()).collect();
    let control = Select::new("select-main-computer", &labels)
        .width(200.)
        .appearance(SelectAppearance::Field)
        .current(Some(&current))
        .label("Main computer")
        .open(s.remote.config_sync.main.menu)
        .on_toggle(|s: &mut State| {
            let main = &mut s.remote.config_sync.main;
            main.menu = !main.menu;
        })
        .on_close(|s: &mut State| s.remote.config_sync.main.menu = false)
        .on_choose(move |s: &mut State, chosen: &str, _tx: &mut Tx| {
            let Some((id, _)) = opts.iter().find(|(_, label)| label == chosen) else {
                s.remote.config_sync.main.menu = false;
                return;
            };
            config_sync::choose_main(s, id.clone());
        })
        .build(k, layer);
    let explainer = explainer(s);
    Some(
        col()
            .key("main-computer-section")
            .w_full()
            .mt(8.)
            .child(rows_card(
                &s.palette,
                [setting_row(
                    &s.palette,
                    "Main computer",
                    Some(explainer.as_str()),
                    control,
                )],
            )),
    )
}
