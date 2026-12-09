//! Drawing rooms: the sidebar's Rooms section, and around the open draft's
//! chat the strip (room title, draft tabs, "+") and the Main Bot pane.

use rune::{Color, Cursor, Cx, El, KeyEvent, Tx, col, el, row};
use rune_kit::{ControlSize, Kit, TextInput};
use zlo_client::rooms::{DraftChange, LeadState, Room, RoomDraft, RoomSeed};

use super::super::ui::{self, MEDIUM, SEMIBOLD, SM, XS, t, tw};
use super::{Dot, draft_dot, draft_title, lead_state};
use crate::design::{self, Palette, motion};
use crate::icons;
use crate::state::State;

/// The strip's height.
const STRIP: f32 = 40.;
/// The Main Bot pane's width.
const LEAD_WIDTH: f32 = 380.;
/// A tab's widest title.
const TAB_TITLE_MAX: f32 = 170.;
/// A sidebar room row's height.
const ROW: f32 = 34.;

fn dot_color(p: &Palette, dot: Dot) -> Color {
    match dot {
        Dot::Running => p.accent,
        Dot::Error => p.danger,
        Dot::Idle => p.text_faint.alpha(0.5),
    }
}

// ── the sidebar ────────────────────────────────────────────────────────

/// The collapsible Rooms section above the regular threads: its heading
/// with "+ New room", then a row per room. Hidden on a gateway without
/// rooms and while a search fills the list.
pub(in crate::workspace) fn sidebar_section(s: &State, k: &Kit) -> Option<El> {
    let rooms = &s.workspace.rooms;
    if !rooms.supported() || !s.workspace.inbox.query().is_empty() {
        return None;
    }
    let p = &s.palette;
    let open = !rooms.folded;
    let heading = row()
        .key("rooms-heading")
        .role("button")
        .label(format!("Rooms {}", rooms.list.len()))
        .w_full()
        .h(32.)
        .pl(8.)
        .pr(2.)
        .gap(8.)
        .center_y()
        .cursor(Cursor::Pointer)
        .hover_group()
        .on_press(|s: &mut State| s.workspace.rooms.folded = !s.workspace.rooms.folded)
        .child(
            ui::side_tw(
                "Rooms",
                design::SIDEBAR_META_SIZE + 1.,
                MEDIUM,
                p.text_muted,
            )
            .group_color(p.text),
        )
        .child(ui::side_t(
            rooms.list.len().to_string(),
            design::SIDEBAR_META_SIZE + 1.,
            p.text_faint,
        ))
        .child(el().grow(1.0))
        .child(
            rune_kit::IconButton::new(&icons::PLUS)
                .variant(rune_kit::IconButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .label("New room")
                .help("New room with one draft")
                .disabled(rooms.creating)
                .on_press(|s: &mut State| super::create(s, RoomSeed::FreshDraft))
                .build(k)
                .key("rooms-new"),
        )
        .child(design::kit::chevron(
            "rooms-chevron",
            open,
            design::kit::Turn::Disclose,
            12.,
            p.text_faint,
        ));
    let mut section = col()
        .key("rooms-section")
        .w_full()
        .px(8.)
        .pb(4.)
        .child(heading);
    if let Some(error) = &rooms.error {
        section = section.child(
            el().key("rooms-error")
                .px(8.)
                .pb(4.)
                .child(ui::side_t(error.clone(), design::SIDEBAR_META_SIZE, p.danger).wrap()),
        );
    }
    if open {
        let shown = super::shown(s).map(|r| r.room_id.as_str());
        section = section.children(
            rooms
                .list
                .iter()
                .map(|room| room_row(s, room, shown == Some(room.room_id.as_str()))),
        );
    }
    Some(section.child(el().key("rooms-rule").pt(4.).px(4.).child(ui::rule(p))))
}

fn room_row(s: &State, room: &Room, selected: bool) -> El {
    let p = &s.palette;
    let (open_id, menu_id) = (room.room_id.clone(), room.room_id.clone());
    let count = room.drafts.len().max(room.draft_count);
    let mut line = row()
        .key(format!("room-{}", room.room_id))
        .role("button")
        .label(format!("Room {}, {count} drafts", room.title))
        .w_full()
        .h(ROW)
        .px(8.)
        .gap(8.)
        .center_y()
        .radius(8.)
        .cursor(Cursor::Pointer)
        .fill(if selected {
            ui::selected_wash(p)
        } else {
            Color::TRANSPARENT
        })
        .hover(if selected {
            Color::TRANSPARENT
        } else {
            ui::hover_wash(p)
        })
        .hover_group()
        .hover_motion(motion::HOVER, motion::HOVER)
        .press_scale(motion::PRESS_CARD)
        .on_press_tx(move |s: &mut State, tx: &mut Tx| {
            tx.animated();
            super::open_room(s, open_id.clone());
        })
        .on_secondary_press(move |_: &mut State, at, tx| {
            super::open_room_menu(menu_id.clone(), at, tx)
        })
        .child(ui::glyph(
            &icons::LAYOUT_GRID,
            14.,
            if selected { p.text } else { p.text_muted },
        ))
        .child(
            el().grow(1.0).min_w(0.0).child(
                ui::side_tw(
                    room.title.clone(),
                    design::SIDEBAR_TITLE_SIZE,
                    if selected { MEDIUM } else { ui::REGULAR },
                    p.text,
                )
                .truncate(),
            ),
        );
    if super::running(s, room) {
        line = line.child(
            ui::dot(p.accent, 6.)
                .key(format!("room-running-{}", room.room_id))
                .transition(motion::glyph_pop()),
        );
    }
    line.child(
        row()
            .key(format!("room-count-{}", room.room_id))
            .h(18.)
            .min_w(18.)
            .px(5.)
            .radius(9.)
            .center()
            .fill(p.active)
            .child(ui::side_t(count.to_string(), 11., p.text_muted)),
    )
}

// ── the room around the chat ───────────────────────────────────────────

/// The main column of an open room: the strip over the draft's chat (or
/// whatever `main` shows), the Main Bot pane at its right. Without a room
/// on screen, `main` as it is.
pub(in crate::workspace) fn wrap(
    s: &State,
    cx: &mut Cx<State>,
    k: &Kit,
    layer: &mut Vec<El>,
    main: El,
) -> El {
    let Some(room) = super::shown(s) else {
        return main;
    };
    let mut body = row().key("room-body").w_full().grow(1.0).min_h(0.0).child(
        col()
            .key("room-main")
            .grow(1.0)
            .min_w(0.0)
            .h_full()
            .min_h(0.0)
            .child(main),
    );
    if s.workspace.rooms.lead_open {
        body = body.child(lead_pane(s, room, cx, k, layer));
    }
    col()
        .key("room")
        .w_full()
        .h_full()
        .min_h(0.0)
        .child(strip(s, room, k))
        .child(body)
}

/// The room's title (click to rename), its draft tabs with "+", then
/// Archive and the Main Bot toggle.
fn strip(s: &State, room: &Room, k: &Kit) -> El {
    let p = &s.palette;
    let active = crate::workspace::active_id(s);
    let add_id = room.room_id.clone();
    let mut tabs = row()
        .key("room-tabs")
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .gap(2.)
        .center_y()
        .scroll_x();
    for (ix, draft) in room.drafts.iter().enumerate() {
        let on = active == Some(draft.thread_id.as_str());
        tabs = tabs.child(tab(s, room, draft, ix, on, k));
    }
    tabs = tabs.child(
        rune_kit::IconButton::new(&icons::PLUS)
            .variant(rune_kit::IconButtonVariant::Ghost)
            .control_size(ControlSize::Small)
            .label("New draft")
            .help("New draft in this room")
            .disabled(s.workspace.rooms.creating)
            .on_press(move |s: &mut State| super::add_draft(s, add_id.clone()))
            .build(k)
            .key("room-add-draft"),
    );
    let archive_id = room.room_id.clone();
    let lead_on = s.workspace.rooms.lead_open;
    let lead = lead_state(s, room);
    let mut bot = el().child(
        el().radius(design::CONTROL_RADIUS)
            .fill(if lead_on {
                p.active
            } else {
                Color::TRANSPARENT
            })
            .child(
                rune_kit::IconButton::new(&icons::BOT)
                    .variant(rune_kit::IconButtonVariant::Ghost)
                    .control_size(ControlSize::Small)
                    .label("Main Bot")
                    .help(if lead_on {
                        "Hide the Main Bot (⌘0)"
                    } else {
                        "Show the Main Bot (⌘0)"
                    })
                    .on_press_tx(|s: &mut State, tx: &mut Tx| {
                        tx.animated();
                        tx.motion(design::panels::REVEAL);
                        super::toggle_lead(s);
                    })
                    .build(k)
                    .key("room-lead-toggle"),
            ),
    );
    if matches!(lead, LeadState::Running | LeadState::Error) {
        let color = if lead == LeadState::Running {
            p.accent
        } else {
            p.danger
        };
        bot = bot.child(ui::dot(color, 6.).key("room-lead-dot").pin(
            None,
            Some(2.),
            Some(2.),
            None,
        ));
    }
    row()
        .key("room-strip")
        .w_full()
        .h(STRIP)
        .px(12.)
        .gap(8.)
        .center_y()
        .child(title(s, room, k))
        .child(el().w(1.).h(16.).fill(p.border))
        .child(tabs)
        .child(ui::ghost_icon(
            k,
            &icons::ARCHIVE,
            "Archive room (its threads stay)",
            ControlSize::Small,
            move |s| super::archive(s, archive_id.clone()),
        ))
        .child(bot)
        .child(
            el().pin(Some(0.), None, Some(0.), Some(0.))
                .h(1.)
                .inert()
                .fill(p.border),
        )
}

/// The room's title; a click turns it into its field (Return saves, Esc
/// leaves it as it was).
fn title(s: &State, room: &Room, k: &Kit) -> El {
    let p = &s.palette;
    let editing = s
        .workspace
        .rooms
        .rename
        .as_ref()
        .filter(|(id, _)| *id == room.room_id);
    if let Some((_, edit)) = editing {
        return el().key("room-title-field").w(200.).child(
            TextInput::new(edit)
                .width(None)
                .placeholder("Room name")
                .label("Room name")
                .on_edit(super::rename_edit)
                .on_key(|s: &mut State, ev: &KeyEvent, _: &mut Tx| {
                    if ev.key == rune::Key::Escape {
                        super::cancel_rename(s);
                        return true;
                    }
                    false
                })
                .on_submit(|s: &mut State, _: &mut Tx| super::commit_rename(s))
                .on_blur(|s: &mut State, _: &mut Tx| super::commit_rename(s))
                .build(k),
        );
    }
    row()
        .key("room-title")
        .role("button")
        .label(format!("Rename room {}", room.title))
        .help("Rename room")
        .max_w(220.)
        .h(26.)
        .px(6.)
        .center_y()
        .radius(design::CONTROL_RADIUS)
        .cursor(Cursor::Pointer)
        .hover(ui::hover_wash(p))
        .hover_motion(motion::HOVER, motion::HOVER)
        .on_press(super::start_rename)
        .child(tw(room.title.clone(), 13., SEMIBOLD, p.text).truncate())
}

/// One draft's tab: its dot, title and model, then (under the pointer, or
/// always once the draft is hidden from the Main Bot) the eye and the ×.
fn tab(s: &State, room: &Room, draft: &RoomDraft, ix: usize, on: bool, k: &Kit) -> El {
    let p = &s.palette;
    let name = draft_title(s, draft);
    let dot = draft_dot(s, draft);
    let thread = draft.thread_id.clone();
    let model = draft.model.as_deref().or(draft.provider.as_deref());
    let excluded = draft.bot_excluded;
    let (eye_room, eye_thread) = (room.room_id.clone(), draft.thread_id.clone());
    let (x_room, x_thread) = (room.room_id.clone(), draft.thread_id.clone());
    let eye = ui::ghost_icon(
        k,
        if excluded {
            &icons::EYE_OFF
        } else {
            &icons::EYE
        },
        if excluded {
            "Hidden from the Main Bot. Click to let it read and steer this draft"
        } else {
            "The Main Bot can read and steer this draft. Click to hide it"
        },
        ControlSize::Mini,
        move |s| {
            super::change_draft(
                s,
                eye_room.clone(),
                eye_thread.clone(),
                DraftChange::BotExcluded(!excluded),
            )
        },
    )
    .key(format!("room-tab-eye-{}", draft.thread_id));
    let detach = ui::ghost_icon(
        k,
        &icons::CLOSE,
        "Take out of the room (the thread stays)",
        ControlSize::Mini,
        move |s| super::change_draft(s, x_room.clone(), x_thread.clone(), DraftChange::Detach),
    )
    .key(format!("room-tab-detach-{}", draft.thread_id));
    let mut label = format!("Draft {}", name);
    if let Some(error) = draft.last_error.as_deref().filter(|_| dot == Dot::Error) {
        label = format!("{label}: {error}");
    }
    let mut tab = row()
        .key(format!("room-tab-{}", draft.thread_id))
        .role("tab")
        .label(label)
        .h(28.)
        .pl(10.)
        .pr(4.)
        .gap(6.)
        .center_y()
        .radius(design::CONTROL_RADIUS)
        .cursor(Cursor::Pointer)
        .fill(if on { p.active } else { Color::TRANSPARENT })
        .hover(if on {
            Color::TRANSPARENT
        } else {
            ui::hover_wash(p)
        })
        .hover_group()
        .hover_motion(motion::HOVER, motion::HOVER)
        .on_press_tx(move |s: &mut State, tx: &mut Tx| {
            tx.animated();
            crate::workspace::open_thread(s, thread.clone());
        })
        .child(ui::dot(dot_color(p, dot), 6.).key(format!("room-tab-dot-{}", draft.thread_id)))
        .child(
            el().max_w(TAB_TITLE_MAX).child(
                tw(
                    name,
                    13.,
                    if on { MEDIUM } else { ui::REGULAR },
                    if on { p.text } else { p.text_muted },
                )
                .group_color(p.text)
                .truncate(),
            ),
        );
    if let Some(model) = model {
        tab = tab.child(
            row()
                .key(format!("room-tab-model-{}", draft.thread_id))
                .h(18.)
                .px(6.)
                .radius(9.)
                .center_y()
                .border(1., p.border)
                .child(t(model.to_string(), 11., p.text_faint)),
        );
    }
    if s.workspace.inbox.cmd_held && ix < 9 {
        tab = tab.child(ui::shortcut_badge(p, ix + 1));
    }
    // A hidden draft keeps its crossed eye in view; the rest shows under
    // the pointer and on the open tab.
    let rest = if on { 1. } else { 0. };
    tab.child(
        el().group_opacity(if excluded { 1. } else { rest }, 1.)
            .child(eye),
    )
    .child(el().group_opacity(rest, 1.).child(detach))
}

/// A room with no draft open: say so, and offer one.
pub(in crate::workspace) fn empty(s: &State, room: &Room, k: &Kit) -> El {
    let p = &s.palette;
    let room_id = room.room_id.clone();
    col()
        .key("room-empty")
        .w_full()
        .h_full()
        .center()
        .gap(12.)
        .child(tw("No drafts in this room", 18., SEMIBOLD, p.text))
        .child(t(
            "Each draft is its own thread, with its own model and context.",
            SM,
            p.text_muted,
        ))
        .child(
            rune_kit::Button::new("New draft")
                .variant(rune_kit::ButtonVariant::Contrast)
                .icon(&icons::PLUS)
                .disabled(s.workspace.rooms.creating)
                .on_press(move |s: &mut State| super::add_draft(s, room_id.clone()))
                .build(k),
        )
}

// ── the Main Bot ───────────────────────────────────────────────────────

fn lead_caption(room: &Room, state: LeadState) -> String {
    let watched = room.drafts.iter().filter(|d| !d.bot_excluded).count();
    let drafts = if watched == 1 { "draft" } else { "drafts" };
    let state = match state {
        LeadState::Dormant => "Dormant",
        LeadState::Running => "Working",
        LeadState::Error => "Needs a look",
        LeadState::Idle | LeadState::Unknown => "Idle",
    };
    format!("Watching {watched} {drafts} · {state}")
}

/// The Main Bot's pane: its heading, then its chat, or while it is dormant
/// an empty state over a composer whose first message wakes it.
fn lead_pane(s: &State, room: &Room, cx: &mut Cx<State>, k: &Kit, layer: &mut Vec<El>) -> El {
    let p = &s.palette;
    let state = lead_state(s, room);
    let heading = row()
        .key("room-lead-heading")
        .w_full()
        .h(36.)
        .px(12.)
        .gap(8.)
        .center_y()
        .child(ui::glyph(&icons::BOT, 15., p.text_muted))
        .child(tw("Main Bot", 13., SEMIBOLD, p.text))
        .child(
            el().grow(1.0).min_w(0.0).child(
                t(lead_caption(room, state), XS, p.text_faint)
                    .key("room-lead-caption")
                    .truncate(),
            ),
        );
    let chat = s
        .workspace
        .rooms
        .lead
        .as_ref()
        .filter(|c| room.lead_thread_id.as_deref() == Some(c.thread_id.as_str()));
    let body = match chat {
        Some(chat) => col()
            .key(format!("room-lead-chat-{}", chat.thread_id))
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .child(crate::chat::embedded_view(s, &chat.state, cx, k, layer)),
        None => dormant(s, room),
    };
    col()
        .key("room-lead")
        .w(LEAD_WIDTH)
        .h_full()
        .min_h(0.0)
        .transition(rune::Transition::opacity())
        .child(heading)
        .child(body)
        .child(
            el().pin(Some(0.), Some(0.), None, Some(0.))
                .w(1.)
                .inert()
                .fill(p.border),
        )
}

/// The dormant Main Bot: what it is, and a composer right there.
fn dormant(s: &State, room: &Room) -> El {
    let p = &s.palette;
    let waking = s.workspace.rooms.waking.as_deref() == Some(room.room_id.as_str());
    let field = ui::grow_box(
        ui::plain_area(&s.workspace.rooms.lead_input, 14., "Ask the Main Bot…", p)
            .on_edit(|s: &mut State| &mut s.workspace.rooms.lead_input)
            .on_submit(|s: &mut State, _: &mut Tx| super::wake_lead(s)),
        ui::plain_area_line(14.),
        2,
        8,
    );
    let can_send = !waking && !s.workspace.rooms.lead_input.text.trim().is_empty();
    let send = row()
        .key("room-lead-send")
        .role("button")
        .label("Send to the Main Bot")
        .help(if waking {
            "Waking the Main Bot…"
        } else {
            "Send (wakes the Main Bot)"
        })
        .size(28., 28.)
        .radius(14.)
        .center()
        .cursor(Cursor::Pointer)
        .fill(if can_send { p.text } else { p.active })
        .press_scale(motion::PRESS)
        .on_press(super::wake_lead)
        .child(ui::glyph(
            if waking {
                &icons::LOADER
            } else {
                &icons::ARROW_UP
            },
            15.,
            if can_send { p.bg } else { p.text_faint },
        ));
    col()
        .key("room-lead-dormant")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .child(
            col()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .center()
                .gap(8.)
                .px(24.)
                .child(ui::glyph(&icons::BOT, 28., p.text_faint))
                .child(tw("The Main Bot is dormant", SM, MEDIUM, p.text))
                .child(
                    t(
                        "It reads the drafts of this room and can message them. \
                         It starts with your first message.",
                        XS,
                        p.text_muted,
                    )
                    .wrap()
                    .align(rune::Align::Center),
                ),
        )
        .child(
            col()
                .key("room-lead-composer")
                .mx(12.)
                .mb(12.)
                .padding(10.)
                .gap(6.)
                .radius(14.)
                .fill(p.surface_card)
                .border(1., p.border)
                .child(field)
                .child(row().w_full().justify_end().child(send)),
        )
}
