//! Menus the system draws on macOS (`Tx::popup_menu`: a thread's right-click
//! menu, the approvals pill, a moon's menu, a text field's own), drawn by
//! ZLO where the system has none to give. Without this Linux answered every
//! one of them with "dismissed" the moment it was asked for.

use rune::{El, PopupMenuRequest, Tx};
use rune_kit::{Kit, Menu};

use crate::state::State;

/// Rune hands over a menu the platform cannot draw.
pub fn asked(s: &mut State, menu: PopupMenuRequest, tx: &mut Tx) {
    tx.animated();
    s.menu = Some(menu);
}

/// The open menu, over everything else in the window.
pub fn view(s: &State, k: &Kit, layer: &mut Vec<El>) {
    let Some(menu) = s.menu.as_ref().filter(|menu| menu.is_open()) else {
        return;
    };
    let menu = Menu::from_popup_menu("popup", menu, |s: &mut State, picked, tx: &mut Tx| {
        tx.animated();
        s.menu = None;
        tx.resolve_popup_menu(picked);
    });
    // Its trigger is what was pressed: only the overlay is ours.
    let _trigger = menu.build(k, layer);
}

#[cfg(test)]
mod tests {
    /// Nothing else tells: a menu that is never handed over simply does not
    /// open, and only on Linux.
    #[test]
    fn the_app_takes_the_menus_its_system_cannot_draw() {
        assert!(include_str!("main.rs").contains(".on_popup_menu(menus::asked)"));
    }
}
