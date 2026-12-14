//! An inbox row's right-click menu and its snooze presets.

use chrono::{Datelike, Duration as Span, Local, TimeZone};
use rune::{PopupItem, PopupMenu, Tx};
use zlo_client::inbox::{InboxAction, InboxRow, InboxState, InboxStatus};

use super::merged::{self, RowId};
use super::{mark_row, open_row, settle_row, title_of};
use crate::remote::thread_move;
use crate::state::State;

const CONTINUE_ON: &str = "continue-on:";

const OPEN_LIVE: &str = "open-live";

/// "Continue on" with every other connected computer; off, with the reason,
/// while the thread works or a send is under way. A thread already sent
/// offers "Open on" the computer its live copy is on instead.
fn continue_on(s: &State, id: &RowId, row: &InboxRow, menu: PopupMenu) -> PopupMenu {
    if row.moved_to.is_some() {
        return match thread_move::live_copy(s, &id.computer, &id.thread_id) {
            Some(live) => menu.item(PopupItem::new(OPEN_LIVE, format!("Open on {}", live.label))),
            None => menu,
        };
    }
    let targets = thread_move::targets(s, &id.computer);
    if targets.is_empty() {
        return menu;
    }
    let blocker = thread_move::blocker(Some(row));
    let busy = thread_move::sending(s, &id.computer, &id.thread_id);
    let mut sub = PopupMenu::new();
    if let Some(why) = blocker.or(busy.then_some("Sending…")) {
        sub = sub.item(PopupItem::new("continue-why", why).enabled(false));
    }
    for t in targets {
        sub = sub.item(
            PopupItem::new(format!("{CONTINUE_ON}{}", t.key), t.label)
                .enabled(blocker.is_none() && !busy),
        );
    }
    menu.submenu("Continue on", sub)
}

/// The right-click menu of an inbox row (a native menu). Every mark goes
/// through the same calls as the hover buttons; "unread" is the local set.
pub(in crate::workspace) fn open_row_menu(
    s: &State,
    id: &RowId,
    at: rune::PointerPress,
    tx: &mut Tx,
) {
    let Some(row) = merged::find_row(s, id) else {
        return;
    };
    let state = row.state;
    let blocker = settle_blocker(row);
    let unread = s.workspace.inbox.unread.contains(id);
    let mut menu = PopupMenu::new().item(PopupItem::new("open", "Open"));
    menu = match state {
        InboxState::Snoozed => menu.item(PopupItem::new("wake", "Wake now")),
        InboxState::Settled => menu.item(PopupItem::new("unsettle", "Un-settle")),
        _ => {
            let pin = if state == InboxState::Pinned {
                PopupItem::new("unpin", "Unpin")
            } else {
                PopupItem::new("pin", "Pin")
            };
            let snooze = snooze_presets()
                .into_iter()
                .fold(PopupMenu::new(), |sub, (label, until)| {
                    sub.item(PopupItem::new(format!("snooze:{until}"), label))
                })
                .separator()
                .item(PopupItem::new("snooze-custom", "Custom…"));
            menu.item(pin)
                .submenu("Snooze", snooze)
                .item(PopupItem::new("settle", "Settle").enabled(blocker.is_none()))
        }
    };
    let menu = continue_on(s, id, row, menu);
    let menu = menu
        .item(PopupItem::new(
            "unread",
            if unread {
                "Mark as read"
            } else {
                "Mark as unread"
            },
        ))
        .separator()
        .item(PopupItem::new("copy-title", "Copy title"))
        .item(PopupItem::new("copy-id", "Copy thread ID"))
        .separator()
        .item(PopupItem::new("delete", "Delete").enabled(state != InboxState::Working));
    let row_id = id.clone();
    let title = title_of(row).to_string();
    tx.popup_menu(menu, at, move |s: &mut State, picked, tx| {
        let Some(picked) = picked else { return };
        let row_id = row_id.clone();
        match picked {
            "open" => open_row(s, &row_id),
            "wake" => mark_row(s, row_id, InboxAction::Wake, None),
            "unsettle" => mark_row(s, row_id, InboxAction::Unsettle, None),
            "pin" => mark_row(s, row_id, InboxAction::Pin, None),
            "unpin" => mark_row(s, row_id, InboxAction::Unpin, None),
            "settle" => settle_row(s, row_id),
            "unread" => {
                let set = &mut s.workspace.inbox.unread;
                if !set.remove(&row_id) {
                    set.insert(row_id);
                }
            }
            "copy-title" => tx.copy(title.clone()),
            "copy-id" => tx.copy(row_id.thread_id),
            "delete" => s.workspace.confirm_delete = Some(row_id),
            "snooze-custom" => super::custom_snooze::open(s, row_id),
            OPEN_LIVE => thread_move::open_live(s, &row_id.computer, &row_id.thread_id),
            other => {
                if let Some(to) = other.strip_prefix(CONTINUE_ON) {
                    thread_move::send(s, &row_id.computer, &row_id.thread_id, to);
                } else if let Some(until) = other
                    .strip_prefix("snooze:")
                    .and_then(|u| u.parse::<i64>().ok())
                {
                    mark_row(s, row_id, InboxAction::Snooze, Some(until));
                }
            }
        }
    });
}

/// Why a row can't be settled (t3code refuses live work), or None.
pub(in crate::workspace) fn settle_blocker(row: &InboxRow) -> Option<&'static str> {
    match row.status {
        Some(InboxStatus::Working) => Some("is working"),
        Some(InboxStatus::NeedsInput) => Some("is waiting on you"),
        Some(InboxStatus::Background) => Some("has subagents running"),
        _ => None,
    }
}

/// T3's presets: in 1 hour, in 3 hours, this evening (if over an hour
/// away), tomorrow 09:00, next Monday 09:00.
pub(in crate::workspace) fn snooze_presets() -> Vec<(String, i64)> {
    let now = Local::now();
    let at = |days: i64, hour: u32| {
        (now.date_naive() + Span::days(days))
            .and_hms_opt(hour, 0, 0)
            .and_then(|t| Local.from_local_datetime(&t).single())
    };
    let mut out = vec![
        ("In 1 hour".to_string(), now + Span::hours(1)),
        ("In 3 hours".to_string(), now + Span::hours(3)),
    ];
    if let Some(evening) = at(0, 18).filter(|t| *t - now > Span::hours(1)) {
        out.push(("This evening, 18:00".into(), evening));
    }
    if let Some(tomorrow) = at(1, 9) {
        out.push(("Tomorrow, 09:00".into(), tomorrow));
    }
    let to_monday = (7 - now.weekday().num_days_from_monday() as i64) % 7;
    let to_monday = if to_monday == 0 { 7 } else { to_monday };
    if to_monday != 1
        && let Some(monday) = at(to_monday, 9)
    {
        out.push(("Next week, Mon 09:00".into(), monday));
    }
    out.into_iter()
        .map(|(label, t)| (label, t.timestamp_millis()))
        .collect()
}

#[cfg(test)]
mod tests {
    use rune::{PopupEntry, PopupMenu};
    use zlo_client::inbox::InboxStatus;

    use super::*;
    use crate::pages::computers::fixtures::STUDIO;

    /// The "Continue on" submenu's items: (id, title, enabled).
    fn continue_on_items(s: &State, id: &RowId, row: &InboxRow) -> Vec<(String, String, bool)> {
        let menu = continue_on(s, id, row, PopupMenu::new());
        let Some(PopupEntry::Submenu { title, menu, .. }) = menu.entries().first() else {
            return Vec::new();
        };
        assert_eq!(title, "Continue on");
        menu.entries()
            .iter()
            .filter_map(|e| match e {
                PopupEntry::Item(i) => {
                    Some((i.id().to_string(), i.title().to_string(), i.is_enabled()))
                }
                _ => None,
            })
            .collect()
    }

    /// A row of either computer offers every other connected computer; a
    /// working or waiting thread shows the reason, greyed, with the choices
    /// off.
    #[test]
    fn the_row_menu_offers_the_other_computers_and_says_why_not() {
        let mut s = crate::chat::fixtures::test_state();
        crate::workspace::fixtures::fixture_inbox_two_computers(&mut s);
        let here = s.onboarding.computer.key();
        let studio_row = RowId::new(STUDIO, "s-done");
        let row = merged::find_row(&s, &studio_row)
            .expect("studio row")
            .clone();
        assert_eq!(
            continue_on_items(&s, &studio_row, &row),
            vec![(
                format!("{CONTINUE_ON}{here}"),
                s.onboarding.computer.label(),
                true
            )]
        );
        let mut working = row.clone();
        working.status = Some(InboxStatus::NeedsInput);
        assert_eq!(
            continue_on_items(&s, &studio_row, &working),
            vec![
                (
                    "continue-why".to_string(),
                    "Available once you answer it".to_string(),
                    false
                ),
                (
                    format!("{CONTINUE_ON}{here}"),
                    s.onboarding.computer.label(),
                    false
                ),
            ]
        );
    }

    /// A thread already sent is not offered "Continue on" again: its menu
    /// opens the live copy on the computer it went to.
    #[test]
    fn a_moved_row_offers_open_on_instead_of_continue_on() {
        let mut s = crate::chat::fixtures::test_state();
        crate::workspace::fixtures::fixture_inbox_two_computers(&mut s);
        let here = s.onboarding.computer.key();
        let mut row =
            crate::workspace::fixtures::row("t-moved", "Fence", "default", InboxState::Settled, 3);
        row.moved_to = Some(zlo_client::inbox::InboxMovedTo {
            environment_id: STUDIO.into(),
            label: "Studio".into(),
            thread_id: "s-done".into(),
            moved_at: 1,
        });
        s.workspace.inbox.list.rows.push(row.clone());
        let id = RowId::new(&here, "t-moved");
        let menu = continue_on(&s, &id, &row, PopupMenu::new());
        let entries: Vec<(String, String)> = menu
            .entries()
            .iter()
            .map(|e| match e {
                PopupEntry::Item(i) => (i.id().to_string(), i.title().to_string()),
                PopupEntry::Submenu { title, .. } => ("submenu".into(), title.clone()),
                _ => ("other".into(), String::new()),
            })
            .collect();
        assert_eq!(
            entries,
            vec![(OPEN_LIVE.to_string(), "Open on Studio".to_string())]
        );
    }
}
