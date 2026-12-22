//! The foot, always there: what is new for ZLO itself, then the bell, the
//! plans' limits and the settings. The bell and the limits open in the
//! column; the settings are a page, and its Back comes back here.

use rune::{Cursor, El, Icon, Tx, el, row};
use zlo_client::mission::MissionPresenceMode;

use super::{Over, toggle_over};
use crate::design::motion;
use crate::icons;
use crate::mission::optics;
use crate::state::{Page, State};

const BUTTON: f32 = 32.;

fn button(s: &State, key: &str, glyph: &'static Icon, label: &str, on: bool) -> El {
    let p = &s.palette;
    el().key(key.to_string())
        .size(BUTTON, BUTTON)
        .radius(BUTTON / 2.)
        .center()
        .fill(if on {
            optics::wash_hover(p)
        } else {
            p.text.alpha(0.)
        })
        .hover_fill(if on {
            optics::wash_hover(p)
        } else {
            optics::wash(p)
        })
        .hover_group()
        .press_scale(motion::press())
        .role("button")
        .cursor(Cursor::Pointer)
        .label(label.to_string())
        .help(label.to_string())
        .child(
            rune::icon(glyph, 16.)
                .color(if on { p.text } else { p.text_muted })
                .group_color(p.text),
        )
}

pub fn view(s: &State) -> El {
    let p = &s.palette;
    let over = s.mission.desk.over;
    let unread = s.workspace.unread;
    // Told to stay quiet, the bell shows it.
    let quiet = s.prefs.mission_presence == MissionPresenceMode::Quiet;
    let bell = match unread {
        0 if quiet => "Notifications, quiet for now".to_string(),
        0 => "Notifications".to_string(),
        n => format!("Notifications, {n} new"),
    };
    let mut bell = button(
        s,
        "mc-desk-bell",
        if quiet {
            &icons::BELL_OFF
        } else {
            &icons::BELL
        },
        &bell,
        over == Some(Over::Bell),
    )
    .on_press(|s: &mut State, tx: &mut Tx| toggle_over(s, Over::Bell, tx));
    if unread > 0 {
        // Bright: there is something new to read.
        bell = bell.child(
            el().key("mc-desk-unread")
                .pin(None, Some(6.), Some(7.), None)
                .size(6., 6.)
                .radius(3.)
                .fill(p.text)
                .inert()
                .transition(motion::glyph_pop()),
        );
    }
    row()
        .key("mc-desk-foot")
        .w_full()
        .px(9.)
        .py(8.)
        .gap(4.)
        .center_y()
        .child(
            row()
                .grow(1.)
                .min_w(0.)
                .center_y()
                .child(crate::workspace::shell::update_button::button(s, p)),
        )
        .child(bell)
        .child(
            button(
                s,
                "mc-desk-usage",
                &icons::CHART_PIE,
                "Usage",
                over == Some(Over::Usage),
            )
            .on_press(|s: &mut State, tx: &mut Tx| toggle_over(s, Over::Usage, tx)),
        )
        .child(
            button(s, "mc-desk-settings", &icons::SETTINGS, "Settings", false).on_press(
                |s: &mut State, tx: &mut Tx| {
                    tx.animated();
                    crate::workspace::show(s, Page::Settings);
                },
            ),
        )
}
