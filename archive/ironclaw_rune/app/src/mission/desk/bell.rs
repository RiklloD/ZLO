//! The bell, opened in the column: what happened, newest first, on every
//! computer. A press marks it seen and goes to the work it is about. At its
//! foot, how the person wants to hear of what waits on them.

use rune::{Cursor, El, Tx, col, el, row, text};
use zlo_client::mission::MissionPresenceMode;
use zlo_client::notification_inbox::{ProductNotification, ProductNotificationKind};

use super::parts::{self, GUTTER, HANG};
use crate::design::motion;
use crate::icons;
use crate::mission::sky::Sign;
use crate::mission::{optics, pane, phrase, words};
use crate::pages::notifications::{self, Entry};
use crate::state::{Page, State};

/// The most of it that is listed here; the page has the rest.
const MOST: usize = 30;

/// What happened, in a few words, and what that means.
fn told(item: &ProductNotification) -> (&'static str, Sign) {
    let open = item.resolved_at.is_none();
    match item.kind {
        ProductNotificationKind::ApprovalRequired if open => ("Asks for your approval", Sign::Asks),
        ProductNotificationKind::AuthenticationRequired if open => {
            ("Needs you to sign in", Sign::Asks)
        }
        ProductNotificationKind::ApprovalRequired => ("Asked for your approval", Sign::Still),
        ProductNotificationKind::AuthenticationRequired => ("Asked you to sign in", Sign::Still),
        ProductNotificationKind::RunBlocked => ("Is held up", Sign::Broken),
        ProductNotificationKind::RunFailed => ("Stopped on an error", Sign::Broken),
        ProductNotificationKind::RunCompleted => ("Finished", Sign::Still),
        ProductNotificationKind::DeliveryFailed => ("A message did not arrive", Sign::Broken),
    }
}

fn go(s: &mut State, on: Option<&str>, thread: Option<String>, title: String, tx: &mut Tx) {
    let Some(thread) = thread else { return };
    let here = s.onboarding.computer.key();
    super::visit(s, on.unwrap_or(&here), &thread, &title, tx);
}

fn line(s: &State, entry: Entry<'_>) -> El {
    let p = &s.palette;
    let now = s.mission.now_ms();
    let (said, sign) = told(entry.item);
    let title = entry.thread.clone().unwrap_or_else(|| match sign {
        Sign::Broken => "Something went wrong".into(),
        _ => "A conversation".into(),
    });
    let ink = match sign {
        Sign::Still => p.text_muted,
        sign if entry.unread => words::sign_ink(p, sign),
        _ => p.text_muted,
    };
    let on = entry.on.clone();
    let mut under = vec![(said.to_string(), ink)];
    if let Some((_, label)) = &on {
        under.push((format!("on {label}"), p.text_faint));
    }
    let (id, unread) = (entry.item.id.clone(), entry.unread);
    let thread = notifications::thread_of(entry.item).map(str::to_string);
    let spoken = format!("{title}, {said}");
    let key = on.as_ref().map(|(key, _)| key.clone());
    let name = title.clone();
    let open = thread.clone().unwrap_or_default();
    parts::thread_row(s, format!("mc-bell-{id}"), spoken, &open)
        .motion(motion::row_resort())
        .on_press(move |s: &mut State, tx: &mut Tx| {
            if unread {
                notifications::seen(s, key.as_deref(), &id);
            }
            go(s, key.as_deref(), thread.clone(), name.clone(), tx);
        })
        .child(
            col()
                .grow(1.)
                .min_w(0.)
                .gap(1.)
                .child(
                    row()
                        .w_full()
                        .gap(10.)
                        .child(parts::name(
                            title,
                            if unread { p.text } else { p.text_muted },
                        ))
                        .child(parts::time(
                            s,
                            words::since(entry.item.created_at.timestamp_millis(), now),
                        )),
                )
                .child(parts::under(under)),
        )
}

/// What the foot opened, by its name, with what can be done and the way out.
pub fn head(s: &State, name: &str, acts: Vec<El>) -> El {
    row()
        .w_full()
        .pl(GUTTER)
        .pr(GUTTER - HANG)
        .pt(16.)
        .gap(2.)
        .center_y()
        .child(
            el().grow(1.).min_w(0.).child(
                text(name.to_string())
                    .font(optics::lead())
                    .color(s.palette.text)
                    .truncate(),
            ),
        )
        .children(acts)
        .child(
            pane::sign_button(s, "mc-desk-close", &icons::CLOSE, "Close  Esc").on_press(
                |s: &mut State, tx: &mut Tx| {
                    tx.animated();
                    s.mission.desk.over = None;
                },
            ),
        )
}

/// The way on to the whole page, under what the column shows of it.
pub fn whole(s: &State, key: &str, label: &str, page: Page) -> El {
    row()
        .px(GUTTER - HANG)
        .pt(10.)
        .child(
            pane::word(s, key, label).on_press(move |s: &mut State, tx: &mut Tx| {
                tx.animated();
                crate::workspace::show(s, page);
            }),
        )
}

/// How the person hears of what waits on them, in words.
const WAYS: [(MissionPresenceMode, &str, &str); 3] = [
    (
        MissionPresenceMode::Here,
        "Tell me here",
        "Nova says it, then this computer notifies you",
    ),
    (
        MissionPresenceMode::Away,
        "My phone",
        "It goes to your phone",
    ),
    (
        MissionPresenceMode::Quiet,
        "Stay quiet",
        "It only shows in the garden",
    ),
];

fn presence(s: &State) -> El {
    const H: f32 = 30.;
    let p = &s.palette;
    let now = s.prefs.mission_presence;
    let wide = |label: &str| phrase::width(label, &optics::word()).ceil() + 1.;
    // A slim column keeps the words whole and draws them together.
    let all: f32 = WAYS.iter().map(|(_, label, _)| wide(label)).sum();
    let room = super::width(s) - 2. * (GUTTER - HANG);
    let beside = ((room - all) / 6.).clamp(1., HANG);
    let mut at = 0.;
    let mut wash = el();
    let mut line = row().w_full().h(H);
    for (mode, label, help) in WAYS {
        let on = mode == now;
        let w = wide(label) + 2. * beside;
        if on {
            wash = el()
                .key("mc-reach-wash")
                .pin(Some(at), Some(0.), None, None)
                .size(w, H)
                .radius(optics::CONTROL_RADIUS)
                .fill(optics::wash(p))
                .inert()
                .a11y_hidden()
                .motion(motion::pill());
        }
        at += w;
        line = line.child(
            row()
                .key(format!("mc-reach-{label}"))
                .w(w)
                .h(H)
                .center()
                .hover_group()
                .role("radio")
                .cursor(Cursor::Pointer)
                .label(format!("{label}: {help}"))
                .help(help)
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    tx.animated();
                    motion::tick(tx);
                    super::keep(s, |p| p.mission_presence = mode);
                })
                .child(
                    text(label)
                        .font(optics::word())
                        .color(if on { p.text } else { p.text_muted })
                        .group_color(p.text),
                ),
        );
    }
    col()
        .key("mc-reach")
        .w_full()
        .pt(10.)
        .pb(6.)
        .gap(4.)
        .role("radiogroup")
        .label("When something waits on you")
        .child(
            text("When something waits on you")
                .font(optics::small())
                .color(p.text_faint)
                .px(GUTTER),
        )
        .child(
            el().px(GUTTER - HANG)
                .child(el().w_full().h(H).child(wash).child(line)),
        )
}

pub fn view(s: &State) -> El {
    let entries = notifications::entries(s);
    let state = &s.pages.notifications;
    let mut acts = Vec::new();
    if s.workspace.unread > 0 {
        acts.push(pane::word(s, "mc-bell-all", "Mark all read").on_press(
            |s: &mut State, tx: &mut Tx| {
                tx.animated();
                notifications::mark_all_read(s);
            },
        ));
    }
    let mut list = col().w_full().gap(3.);
    if let Some(why) = &state.error {
        list = list.child(parts::note(s, phrase::plain(why)).pb(12.));
    } else if entries.is_empty() {
        list = list.child(parts::note(
            s,
            if state.loaded {
                "Nothing has happened yet that you should know of."
            } else {
                "Reading what happened"
            },
        ));
    }
    list = list
        .child(parts::rows(
            entries.into_iter().take(MOST).map(|x| line(s, x)),
        ))
        .child(whole(
            s,
            "mc-bell-page",
            "All notifications",
            Page::Notifications,
        ));
    col()
        .key("mc-bell")
        .w_full()
        .h_full()
        .min_h(0.)
        .child(head(s, "Notifications", acts))
        .child(parts::scroll("mc-bell-scroll", list))
        .child(presence(s))
}
