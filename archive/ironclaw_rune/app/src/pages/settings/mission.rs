//! Settings → Threads → Mission Control: whether the map is the home
//! screen, and how long read and idle work stays on it.

use rune::{El, Tx, col};
use rune_kit::Kit;

use crate::pages::common::{group_header, rows_card, segmented, setting_row, switch};
use crate::state::State;

/// The hours offered for each knob.
const SETTLE_HOURS: [u32; 4] = [1, 4, 12, 24];
const PARK_HOURS: [u32; 4] = [24, 48, 96, 168];

fn labels(hours: &[u32]) -> Vec<String> {
    hours
        .iter()
        .map(|h| match h {
            h if *h >= 48 => format!("{} days", h / 24),
            24 => "1 day".to_string(),
            h => format!("{h} h"),
        })
        .collect()
}

fn nearest(hours: &[u32], value: u32) -> usize {
    hours
        .iter()
        .enumerate()
        .min_by_key(|(_, h)| h.abs_diff(value))
        .map_or(0, |(i, _)| i)
}

pub fn view(s: &State, k: &Kit) -> El {
    let p = &s.palette;
    let home = switch(
        k,
        s.prefs.mission_home,
        false,
        "Mission Control as home screen",
        |s: &mut State| s.update_prefs(|p| p.mission_home = !p.mission_home),
    );
    let settle = labels(&SETTLE_HOURS);
    let settle: Vec<&str> = settle.iter().map(String::as_str).collect();
    let park = labels(&PARK_HOURS);
    let park: Vec<&str> = park.iter().map(String::as_str).collect();
    let card = rows_card(
        p,
        [
            setting_row(
                p,
                "Mission Control as home screen",
                Some(zlo_client::mac_or!(
                    "ZLO opens on the map of every profile's open work. The classic sidebar and chat stay one shortcut away (⇧⌘U, or Classic in the map's titlebar).",
                    "ZLO opens on the map of every profile's open work. The classic sidebar and chat stay one shortcut away (Ctrl+Shift+U, or Classic in the map's titlebar)."
                )),
                home.key("mission-home"),
            ),
            setting_row(
                p,
                "Settle read work after",
                Some(
                    "A finished project you have read dims at once and folds into its \
                     profile's ledger after this long. Unread work never settles by itself, \
                     and every settle can be undone.",
                ),
                segmented(
                    k,
                    &settle,
                    nearest(&SETTLE_HOURS, s.prefs.mission_settle_hours),
                    false,
                    |s: &mut State, i, _: &mut Tx| {
                        s.update_prefs(|p| p.mission_settle_hours = SETTLE_HOURS[i.min(3)])
                    },
                )
                .key("mission-settle-hours"),
            ),
            setting_row(
                p,
                "Park idle work after",
                Some(
                    "An open project nothing has happened in for this long, and that needs \
                     nothing from you, joins its profile's Parked node.",
                ),
                segmented(
                    k,
                    &park,
                    nearest(&PARK_HOURS, s.prefs.mission_park_hours),
                    false,
                    |s: &mut State, i, _: &mut Tx| {
                        s.update_prefs(|p| p.mission_park_hours = PARK_HOURS[i.min(3)])
                    },
                )
                .key("mission-park-hours"),
            ),
        ],
    );
    col()
        .w_full()
        .child(group_header(
            p,
            "Mission Control",
            Some("The map of every profile's open projects and what needs you."),
        ))
        .child(card)
}
