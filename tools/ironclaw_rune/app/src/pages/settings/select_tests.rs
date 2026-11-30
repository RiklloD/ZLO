//! Settings → Appearance's selects open a listbox wide enough to read: as
//! wide as its 180 point field, the first option's label drawn. A Rune where
//! `El::shrink` dropped the listbox's `min_w` opened a 50 point strip of bare
//! check marks under every select on the page.

use rune::{Env, Runtime};

use crate::state::State;

/// Every select the appearance scene shows (the folder interval needs a
/// wallpaper folder, so it is not among them).
const MENUS: &[&str] = &[
    "light-theme",
    "dark-theme",
    "wallpaper",
    "wallpaper-effect",
    "wallpaper-area",
    "wallpaper-opacity",
    "wallpaper-fit",
    "reduce-motion",
    "ui-size",
    "width",
];

fn open(menu: &'static str) -> Runtime<State> {
    let mut s = crate::chat::fixtures::test_state();
    let fill = crate::scenes::SCENES
        .iter()
        .find(|(n, _)| *n == "appearance")
        .map(|(_, f)| *f)
        .expect("appearance scene");
    fill(&mut s);
    s.pages.settings.appearance_menu = Some(menu);
    let mut rt = Runtime::new(s, crate::view, (1280., 820.), Env::new(true, 1.));
    rt.frame(0.);
    for _ in 0..30 {
        rt.frame(1. / 60.);
    }
    rt
}

#[test]
fn every_appearance_select_opens_a_readable_listbox() {
    for &menu in MENUS {
        let rt = open(menu);
        let list = format!("select-{menu}-content");
        let (r, _) = rt
            .presented(&list)
            .unwrap_or_else(|| panic!("{menu}: no listbox"));
        assert!(r[2] >= 180., "{menu}: listbox only {} points wide", r[2]);
        let first = format!("{list}/select-{menu}-scroll-area/scroll/rows/option0/label");
        let label = rt
            .presented(&first)
            .unwrap_or_else(|| panic!("{menu}: no option label"));
        assert!(
            label.0[2] > 0.,
            "{menu}: first option's label is {} points wide",
            label.0[2]
        );
    }
}
