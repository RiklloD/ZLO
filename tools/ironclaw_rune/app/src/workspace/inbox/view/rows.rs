//! The inbox's rows: full
//! cards, the shelves' slim rows, their status and timer, and the small
//! marks other sidebar parts reuse.

use rune::{Color, El, col, el, row};
use rune_kit::{ControlSize, Kit};
use zlo_client::inbox::{InboxAction, InboxRow, InboxState, InboxStatus};

use crate::design::{self, Palette, motion};
use crate::icons;
use crate::state::State;
use crate::workspace::inbox::merged::{Entry, RowId};
use crate::workspace::inbox::subagents::Tree;
use crate::workspace::inbox::{
    branch_tail, delete_row, mark_row, open_row, settle_blocker, settle_row, short_age,
    snooze_presets, subagents, title_of, wake_label,
};
use crate::workspace::ui::{self, SEMIBOLD, XS, t};

use super::details;
use super::mark::profile_mark;
use crate::workspace::{message_search, thread_drag};

use super::selected_bg;

/// Per-row display flags passed from the virtual list to `card`.
pub(super) struct RowMeta {
    pub active: bool,
    pub jump: Option<usize>,
    pub now: i64,
}

/// Card row, t3code's default card layout: profile mark, pin and profile
/// name with the status or age at the end; the title; then the computer
/// with the plugin badges and the engine's faded logo. On hover the status
/// gives way to snooze and settle, an unpinned card offers its pin, and a
/// rest opens the details card (`details`).
pub(super) fn card(s: &State, tree: &Tree, entry: &Entry<'_>, meta_flags: RowMeta, k: &Kit) -> El {
    let RowMeta { active, jump, now } = meta_flags;
    let p = &s.palette;
    let inbox = &s.workspace.inbox;
    let row_data = entry.row;
    let row_id = entry.id.clone();
    let row_key = row_id.key();
    let focused = entry.focused;
    let name = entry.profile_name();
    let pinned = row_data.state == InboxState::Pinned;
    let hovered = inbox.hover.row.as_ref() == Some(&row_id);
    let menu_open = inbox.snooze_menu.as_ref() == Some(&row_id);
    let unread = inbox.unread.contains(&row_id);
    let recede = !active && entry.shown_status(inbox).is_none() && !unread;
    // An unsent draft waits here: t3code's pen mark and warm tint (focused only).
    let drafted = focused && !active && crate::drafts::has(s, &row_data.thread_id);
    let rest = if active {
        ui::selected_wash(p)
    } else if drafted {
        ui::draft_wash(p)
    } else {
        Color::TRANSPARENT
    };
    let hover = if drafted {
        ui::draft_wash(p).alpha(0.14)
    } else {
        ui::hover_wash(p)
    };
    // Read titles sit at 75 % and brighten on hover; active and unread ones
    // are full ink.
    let ink = if recede { p.text.alpha(0.75) } else { p.text };
    let blocker = settle_blocker(row_data);

    // Like t3code: on hover the actions take the status slot's place.
    let (snooze_id, settle_id) = (row_id.clone(), row_id.clone());
    let actions = row()
        .gap(1.)
        .center_y()
        .group_opacity(if menu_open { 1. } else { 0. }, 1.)
        .child(
            selected_bg(
                p,
                menu_open,
                ui::ghost_icon(
                    k,
                    &icons::ALARM_CLOCK,
                    "Snooze",
                    ControlSize::Mini,
                    move |s| {
                        details::close(s);
                        let menu = &mut s.workspace.inbox.snooze_menu;
                        *menu = match menu {
                            Some(open) if *open == snooze_id => None,
                            _ => Some(snooze_id.clone()),
                        };
                    },
                ),
            )
            // The snooze menu (`snooze_menu`) hangs off this button.
            .key(format!("{}-trigger", snooze_key(&row_id))),
        )
        .child(
            rune_kit::Button::new("Settle")
                .variant(rune_kit::ButtonVariant::Ghost)
                .control_size(ControlSize::Mini)
                .icon(&icons::CHECK)
                .disabled(blocker.is_some())
                .help(match blocker {
                    Some(why) => format!("Can't settle: it {why}, snooze it instead"),
                    None => "Settle session".into(),
                })
                .on_press(move |s: &mut State| settle_row(s, settle_id.clone()))
                .build(k),
        );
    let end = match jump {
        Some(ix) => ui::shortcut_badge(p, ix),
        None => status_label(s, &row_id, focused, row_data, active, now),
    };
    let mut meta = row().gap(7.).center_y();
    if drafted {
        meta = meta.child(draft_mark(p));
    }
    meta = meta.child(profile_mark(
        s,
        &row_id.computer,
        &row_data.profile_id,
        &name,
    ));
    // t3code's pin sits right after the project mark: always there on a
    // pinned card (pressing it unpins), offered on hover otherwise.
    if pinned || hovered {
        let pin_id = row_id.clone();
        meta = meta.child(
            el().key(format!("row-pin-{row_key}"))
                .transition(crate::design::motion::fade())
                .opacity(if pinned { 0.65 } else { 1. })
                .child(ui::ghost_icon(
                    k,
                    // A hovered pinned card says what a press does.
                    if pinned && hovered {
                        &icons::PIN_OFF
                    } else {
                        &icons::PIN
                    },
                    if pinned { "Unpin" } else { "Pin" },
                    ControlSize::Mini,
                    move |s| {
                        let action = if pinned {
                            InboxAction::Unpin
                        } else {
                            InboxAction::Pin
                        };
                        mark_row(s, pin_id.clone(), action, None)
                    },
                )),
        );
    }
    meta = meta
        .child(
            el().grow(1.0)
                .min_w(36.)
                .child(ui::side_t(name, design::SIDEBAR_META_SIZE, p.text_muted).truncate()),
        )
        .child(
            el().child(actions).child(
                row()
                    .pin(None, Some(0.), Some(0.), Some(0.))
                    .center_y()
                    .group_opacity(if menu_open { 0. } else { 1. }, 0.)
                    .child(end),
            ),
        );
    let title = format!(
        "{}{}",
        if row_data.parent_thread_id.is_some() {
            "↳ "
        } else {
            ""
        },
        title_of(row_data)
    );
    let open_id = row_id.clone();
    let menu_id = row_id.clone();
    let hover_id = row_id.clone();
    let warm_id = row_data.thread_id.clone();
    let (drag_computer, drag_id, drag_title) = (
        row_id.computer.clone(),
        row_data.thread_id.clone(),
        title_of(row_data).to_string(),
    );
    let mut card = col()
        .key(format!("row-{row_key}"))
        .role("button")
        .label(title_of(row_data).to_string())
        .w_full()
        .min_h(design::SIDEBAR_CARD_MIN_HEIGHT)
        .justify_center()
        .px(12.)
        .py(11.)
        .gap(5.)
        .radius(8.)
        .cursor(rune::Cursor::Pointer)
        .fill(rest)
        .hover(if active { Color::TRANSPARENT } else { hover })
        .hover_group()
        // The wash and the hover actions fade in, and the card sinks a
        // hair while pressed (springing back as a drag leaves it).
        .hover_motion(motion::HOVER, motion::HOVER)
        .press_scale(motion::PRESS_CARD)
        .on_press(move |s: &mut State| {
            details::close(s);
            if !thread_drag::take_press(s) {
                open_row(s, &open_id);
            }
        })
        .on_secondary_press(move |s: &mut State, at, tx| {
            details::close(s);
            crate::workspace::inbox::open_row_menu(s, &menu_id, at, tx)
        })
        // Resting on it warms the thread for the click (`chat::prewarm`,
        // focused only) and, after a beat, opens its details.
        .on_hover_change(move |s: &mut State, inside, tx| {
            details::card_hover(s, &hover_id, inside);
            if focused {
                crate::chat::prewarm::hover(s, &warm_id, inside, tx);
            }
        })
        // Drop it on a chat to hand that chat this thread's transcript.
        .on_drag(move |s: &mut State, d, tx| {
            details::close(s);
            thread_drag::drag(s, &drag_computer, &drag_id, &drag_title, d, tx)
        })
        .child(meta)
        .child(
            ui::side_tw(
                title,
                design::SIDEBAR_TITLE_SIZE,
                if unread { SEMIBOLD } else { ui::MEDIUM },
                ink,
            )
            // Full ink while the card is hovered, on its hover fade (paint
            // only, no commit).
            .group_color(p.text)
            .truncate(),
        )
        .child(foot(s, entry));
    if focused && let Some(snippet) = message_snippet(s, &row_id, row_data) {
        card = card.child(snippet);
    }
    if let Some(line) = subagents::line(s, tree, entry, false) {
        card = card.child(line);
    }
    // A resorted row glides to its new place. Not `card-{key}`: that is the
    // list line holding it (`list::Ctx::key`).
    let mut out = col()
        .key(format!("card-box-{row_key}"))
        .w_full()
        .motion(motion::ROW_RESORT)
        // The details card (`details`) anchors on this.
        .child(
            el().key(format!("{}-trigger", details::details_key(&row_id)))
                .w_full()
                .child(card),
        );
    if let Some(list) = subagents::list(s, tree, entry, now, k) {
        out = out.child(list);
    }
    out
}

/// The card's last line (t3code's bottom line): the computer it runs on,
/// then the plugins' badges (focused) and the engine's logo, faded.
fn foot(s: &State, entry: &Entry<'_>) -> El {
    let p = &s.palette;
    let row_key = entry.id.key();
    let (glyph, computer) = details::computer(s, entry);
    let mut line = row()
        .key(format!("row-foot-{row_key}"))
        .w_full()
        .gap(6.)
        .center_y()
        .child(
            row()
                .grow(1.)
                .min_w(0.)
                .gap(5.)
                .center_y()
                .child(ui::glyph(glyph, 13., p.text_faint))
                .child(el().min_w(0.).shrink().child(
                    ui::side_t(computer, design::SIDEBAR_META_SIZE - 1., p.text_faint).truncate(),
                )),
        );
    if entry.focused {
        line = line.children(crate::plugins::badges::row_badges(s, entry.row));
    }
    let ids = details::engine_ids(entry.row);
    if !ids.is_empty() {
        line = line.child(
            el().key(format!("row-engine-{row_key}"))
                .opacity(0.6)
                .child(crate::design::brands::provider_logo(s, &ids, 14.)),
        );
    }
    line
}

/// Quiet muted text tag for a row from another computer (flat look: no fill,
/// no border, no new colour).
fn computer_tag(p: &Palette, label: &str, row_key: &str) -> El {
    el().key(format!("computer-tag-{row_key}"))
        .max_w(84.)
        .min_w(0.0)
        .shrink()
        .child(t(label.to_string(), XS, p.text_faint).truncate())
}

/// Under a row that matched by message text (not by its title): the
/// matching snippet; a click opens the thread at that message.
fn message_snippet(s: &State, row_id: &RowId, row_data: &InboxRow) -> Option<El> {
    let query = s.workspace.inbox.query();
    if query.is_empty() || title_of(row_data).to_lowercase().contains(&query) {
        return None;
    }
    let hit = s
        .workspace
        .message_search
        .hit(&query, &row_data.thread_id)?;
    let p = &s.palette;
    let (thread_id, message_id) = (row_data.thread_id.clone(), hit.message_id.clone());
    Some(
        el().key(format!("row-hit-{}", row_id.key()))
            .w_full()
            .min_w(0.0)
            .child(message_search::snippet_text(p, hit, design::SIDEBAR_META_SIZE).truncate())
            .on_press(move |s: &mut State| {
                crate::workspace::open_thread_at(s, thread_id.clone(), message_id.clone())
            }),
    )
}

/// The snooze menu's key; its button is keyed `{key}-trigger`.
fn snooze_key(id: &RowId) -> String {
    format!("snooze-{}", id.key())
}

/// The open snooze menu as rune-kit's `Menu`, under its card's alarm
/// button: one item per preset; Escape or a press outside closes it. Built
/// from the inbox view (the rows are built lazily, without the overlay
/// layer); the button keyed `{key}-trigger` anchors it.
pub(super) fn snooze_menu(s: &State, k: &Kit, layer: &mut Vec<El>) {
    let Some(id) = s.workspace.inbox.snooze_menu.clone() else {
        return;
    };
    let p = &s.palette;
    // Dark liquid glass: a deep translucent tint over a strong blur, so the
    // sidebar shows through as a soft smear.
    let fill = if p.light {
        Color::WHITE.alpha(0.62)
    } else {
        Color::BLACK.mix(p.bg, 0.35).alpha(0.66)
    };
    let mut menu = rune_kit::Menu::new(snooze_key(&id))
        .open(true)
        .placement(rune_kit::Placement::BottomEnd)
        .min_width(200.)
        .padding(5.)
        .backdrop_blur(28.)
        .surface_fill(fill)
        .on_close(|s: &mut State| s.workspace.inbox.snooze_menu = None);
    for (label, until) in snooze_presets() {
        let id = id.clone();
        menu = menu.item(
            rune_kit::MenuItem::new(label).on_select(move |s: &mut State| {
                mark_row(s, id.clone(), InboxAction::Snooze, Some(until))
            }),
        );
    }
    let custom_id = id.clone();
    menu = menu
        .separator()
        .item(
            rune_kit::MenuItem::new("Custom…").on_select(move |s: &mut State| {
                crate::workspace::inbox::custom_snooze::open(s, custom_id.clone())
            }),
        );
    // The trigger it returns is a stand-in; the card's button anchors it.
    let _ = menu.build(k, layer);
}

/// Slim row for Snoozed and Settled: dimmed mark, title, wake or age.
pub(super) fn slim(
    s: &State,
    tree: &Tree,
    entry: &Entry<'_>,
    active: bool,
    show_computer: bool,
    now: i64,
    k: &Kit,
) -> El {
    let p = &s.palette;
    let row_data = entry.row;
    let row_id = entry.id.clone();
    let row_key = row_id.key();
    let focused = entry.focused;
    let name = entry.profile_name();
    let snoozed = row_data.state == InboxState::Snoozed;
    let unread = s.workspace.inbox.unread.contains(&row_id);
    let label = match (snoozed, row_data.snooze_until) {
        (true, Some(at)) => wake_label(at),
        _ => short_age(
            row_data.settled_at.unwrap_or(row_data.last_activity_at),
            now,
        ),
    };
    let (undo_id, delete_id, open_id, menu_id) = (
        row_id.clone(),
        row_id.clone(),
        row_id.clone(),
        row_id.clone(),
    );
    let warm_id = row_data.thread_id.clone();
    let undo_label = if snoozed {
        "Wake now"
    } else {
        "Un-settle session"
    };
    let mut buttons = row()
        .gap(1.)
        .center_y()
        .pin(None, Some(0.), Some(0.), Some(0.))
        .group_opacity(0., 1.)
        .child(ui::ghost_icon(
            k,
            if snoozed {
                &icons::BELL
            } else {
                &icons::UNDO_2
            },
            undo_label,
            ControlSize::Mini,
            move |s| {
                let action = if snoozed {
                    InboxAction::Wake
                } else {
                    InboxAction::Unsettle
                };
                mark_row(s, undo_id.clone(), action, None)
            },
        ));
    if !snoozed {
        buttons = buttons.child(ui::ghost_icon(
            k,
            &icons::DELETE,
            "Delete conversation",
            ControlSize::Mini,
            move |s| delete_row(s, delete_id.clone()),
        ));
    }
    let mut when = row().gap(4.).center_y().group_opacity(1., 0.);
    if snoozed {
        when = when.child(ui::glyph(&icons::ALARM_CLOCK, 12., p.accent));
    }
    when = when.child(t(label, XS, if snoozed { p.accent } else { p.text_faint }));
    let mut slim = row()
        .key(format!("slim-row-{row_key}"))
        .role("button")
        .label(title_of(row_data).to_string())
        .w_full()
        .min_h(design::SIDEBAR_SLIM_HEIGHT)
        .px(8.)
        .gap(8.)
        .center_y()
        .radius(design::ROW_RADIUS)
        .cursor(rune::Cursor::Pointer)
        .fill(if active {
            ui::selected_wash(p)
        } else {
            Color::TRANSPARENT
        })
        .hover(if active {
            Color::TRANSPARENT
        } else {
            ui::hover_wash(p)
        })
        .hover_group()
        .hover_motion(motion::HOVER, motion::HOVER)
        .press_scale(motion::PRESS_CARD)
        .on_press(move |s: &mut State| open_row(s, &open_id))
        .on_secondary_press(move |s: &mut State, at, tx| {
            crate::workspace::inbox::open_row_menu(s, &menu_id, at, tx)
        })
        // Resting on it warms the thread for the click (`chat::prewarm`, focused only).
        .on_hover_change(move |s: &mut State, inside, tx| {
            if focused {
                crate::chat::prewarm::hover(s, &warm_id, inside, tx);
            }
        })
        .child(el().opacity(0.4).child(profile_mark(
            s,
            &row_id.computer,
            &row_data.profile_id,
            &name,
        )))
        .child(
            el().grow(1.0).min_w(0.0).child(
                ui::side_tw(
                    title_of(row_data),
                    design::SIDEBAR_TITLE_SIZE,
                    if unread { SEMIBOLD } else { ui::REGULAR },
                    if unread { p.text } else { p.text_muted },
                )
                .truncate(),
            ),
        );
    if show_computer {
        slim = slim.child(computer_tag(p, &entry.label, &row_key));
    }
    let slim = slim.child(el().child(when).child(buttons));
    let line = subagents::line(s, tree, entry, true);
    let list = subagents::list(s, tree, entry, now, k);
    // Always in its box, so a subagent line arriving never re-parents the
    // row (that would remount it). Not `slim-{key}`: that is the list line.
    let mut out = col()
        .key(format!("slim-box-{row_key}"))
        .w_full()
        .motion(motion::ROW_RESORT)
        .child(slim);
    if let Some(line) = line {
        out = out.child(el().pl(34.).pb(4.).child(line));
    }
    if let Some(list) = list {
        out = out.child(list);
    }
    out
}

/// The pen before a drafted row's profile, in the theme's accent.
pub(in crate::workspace) fn draft_mark(p: &Palette) -> El {
    ui::glyph(&icons::SQUARE_PEN, 14., p.accent)
}

pub(in crate::workspace) fn branch_label(p: &Palette, branch: &str) -> El {
    row()
        .gap(2.)
        .center_y()
        .max_w(90.)
        .min_w(0.0)
        .shrink()
        .child(ui::glyph(&icons::GIT_BRANCH, 12., p.text_muted))
        .child(
            el().min_w(0.0)
                .child(t(branch_tail(branch), XS, p.text_muted).truncate()),
        )
}

/// The status label: what the row is doing, or its age. The open thread
/// shows no Done or Woke: the person is looking at it.
pub(in crate::workspace) fn status_label(
    s: &State,
    row_id: &RowId,
    focused: bool,
    row_data: &InboxRow,
    active: bool,
    now: i64,
) -> El {
    let p = &s.palette;
    let raw_status = if focused {
        s.workspace.inbox.shown_status(row_data)
    } else {
        row_data.status
    };
    let status =
        raw_status.filter(|st| !(active && matches!(st, InboxStatus::Done | InboxStatus::Woke)));
    let key = format!("status-{}-{:?}", row_id.key(), status);
    let elapsed_secs = if focused {
        crate::run_clock::elapsed(s, &row_data.thread_id)
    } else {
        row_data
            .working_since
            .map(|since| ((now - since).max(0) / 1000) as u64)
    };
    let body =
        match status {
            Some(InboxStatus::Working) => row()
                .gap(4.)
                .center_y()
                .child(pulse_dots(p.accent))
                .child(t(
                    match elapsed_secs {
                        Some(secs) => format!("Working {}", format_elapsed(secs)),
                        None => "Working".into(),
                    },
                    XS,
                    p.accent,
                )),
            Some(st) => {
                let (glyph, label, color) = status_mark(p, st, row_data);
                status_chip(glyph, label, color)
            }
            None => t(short_age(row_data.last_activity_at, now), XS, p.text_faint),
        };
    // Keyed by status: a change the person caused (a mark, a wake)
    // crossfades instead of snapping; one a poll brought lands, as Rune
    // lands what no input caused.
    el().key(key)
        .transition(rune::Transition::opacity())
        .child(body)
}

/// A settled status's icon, label and tone, as t3code's sidebar draws it
/// (`TOP_STATUS_ICONS`): done is a green circle-check, a request a user,
/// a failure or a usage limit a circle-alert, a woken snooze the alarm.
/// Interrupted and Paused have no t3code twin; they take Lucide's
/// circle-stop and circle-pause. Working keeps its pulsing dots.
pub(in crate::workspace) fn status_mark(
    p: &Palette,
    status: InboxStatus,
    row_data: &InboxRow,
) -> (&'static rune::Icon, String, Color) {
    match status {
        InboxStatus::Working => (&icons::LOADER_CIRCLE, "Working".into(), p.accent),
        InboxStatus::NeedsInput => (&icons::USER_ROUND, "Needs you".into(), p.warning),
        InboxStatus::Background => (&icons::BOT, "Subagents".into(), p.accent),
        InboxStatus::Limited => (
            &icons::CIRCLE_ALERT,
            row_data
                .limit_reset_at
                .map(|at| format!("Limit · {}", wake_label(at)))
                .unwrap_or_else(|| "Limited".into()),
            p.warning,
        ),
        InboxStatus::Interrupted => (&icons::CIRCLE_STOP, "Interrupted".into(), p.warning),
        InboxStatus::Failed => (&icons::CIRCLE_ALERT, "Failed".into(), p.danger),
        InboxStatus::Stopped => (&icons::CIRCLE_PAUSE, "Paused".into(), p.text_muted),
        InboxStatus::Woke => (&icons::ALARM_CLOCK, "Woke".into(), p.warning),
        InboxStatus::Done => (&icons::CIRCLE_CHECK, "Done".into(), p.success),
    }
}

/// Icon then label, one tone, medium weight (t3code's status slot).
fn status_chip(glyph: &'static rune::Icon, label: String, color: Color) -> El {
    row()
        .gap(4.)
        .center_y()
        .child(ui::glyph(glyph, 14., color))
        .child(ui::tw(label, XS, ui::MEDIUM, color))
}

/// Three dots pulsing in turn.
pub(in crate::workspace) fn pulse_dots(color: Color) -> El {
    let dot = |phase: f32| {
        ui::dot(color, 4.).cycle(rune::Cycle {
            period: 1.2,
            phase,
            stops: &[(0.0, 0.35), (0.5, 1.0), (1.0, 0.35)],
            still: 1.0,
            fps: 15.0, // small pulses read the same at 15 fps, at half the frames
        })
    };
    row()
        .gap(2.)
        .center_y()
        .child(dot(0.))
        .child(dot(0.2))
        .child(dot(0.4))
}

/// "12s", "2m 33s", "1h 04m".
pub(in crate::workspace) fn format_elapsed(secs: u64) -> String {
    match secs {
        s if s < 60 => format!("{s}s"),
        s if s < 3600 => format!("{}m {}s", s / 60, s % 60),
        s => format!("{}h {}m", s / 3600, (s % 3600) / 60),
    }
}

#[cfg(test)]
mod tests {
    use super::{format_elapsed, status_mark};
    use zlo_client::inbox::{InboxRow, InboxState, InboxStatus};

    /// Each settled status carries t3code's sidebar icon (`TOP_STATUS_ICONS`).
    #[test]
    fn statuses_take_t3codes_icons() {
        let s = crate::chat::fixtures::test_state();
        let row: InboxRow = serde_json::from_value(serde_json::json!({
            "thread_id": "t", "profile_id": "p", "state": "inbox", "last_activity_at": 0
        }))
        .expect("row");
        assert_eq!(row.state, InboxState::Inbox);
        let icon = |st| status_mark(&s.palette, st, &row).0.name;
        assert_eq!(icon(InboxStatus::Done), "circle-check");
        assert_eq!(icon(InboxStatus::NeedsInput), "user-round");
        assert_eq!(icon(InboxStatus::Failed), "circle-alert");
        assert_eq!(icon(InboxStatus::Limited), "circle-alert");
        assert_eq!(icon(InboxStatus::Woke), "alarm-clock");
        assert_eq!(icon(InboxStatus::Interrupted), "circle-stop");
        assert_eq!(icon(InboxStatus::Stopped), "circle-pause");
        assert_eq!(
            status_mark(&s.palette, InboxStatus::Done, &row).2,
            s.palette.success
        );
        assert_eq!(
            status_mark(&s.palette, InboxStatus::Failed, &row).2,
            s.palette.danger
        );
    }

    #[test]
    fn elapsed_reads_as_hours_minutes_seconds() {
        assert_eq!(format_elapsed(5), "5s");
        assert_eq!(format_elapsed(153), "2m 33s");
        assert_eq!(format_elapsed(3840), "1h 4m");
    }
}
