//! System notifications on Linux desktops, over D-Bus (`rune_notify`), and
//! what is pressed on one.
//!
//! A press on the notification brings ZLO to the front, with the desktop's own
//! leave to do so (a Wayland desktop only calls a window "ready" otherwise),
//! and goes on to [`crate::workspace::alert_clicked`] as the macOS click does.
//! A button goes to [`crate::workspace::alert_pressed`] with the window left
//! where it is, unless ZLO shows what the button is for. Nothing here blocks:
//! the notifications have a thread of their own.

use std::sync::OnceLock;

use rune::AppHandle;
use rune_notify::{Click, Identity, Notification};

use super::Post;
use crate::state::State;

/// The app, for routing a press back to its state.
static APP: OnceLock<AppHandle<State>> = OnceLock::new();

pub(super) fn install(handle: AppHandle<State>) {
    if APP.set(handle).is_err() {
        return;
    }
    // The entry in the app menu gives them ZLO's name and icon, and their own
    // place in the desktop's notification settings.
    let entry = crate::desktop_app_id(crate::service::light_bundle());
    if let Err(e) = rune_notify::register(&Identity::new(entry, "ZLO").icon_name(entry)) {
        tracing::debug!(error = %e, "notifications carry no app entry");
    }
    rune_notify::on_click(pressed);
    rune_notify::prepare();
}

pub(super) fn post(post: &Post) {
    let plain = Notification::new(post.tag.clone(), post.title.clone()).body(post.body.clone());
    let whole = post.buttons.iter().fold(plain, |all, button| {
        all.action(button.id.clone(), button.label.clone())
    });
    if !rune_notify::post(&whole) {
        tracing::debug!(tag = %post.tag, "no notification service; notification skipped");
    }
}

fn pressed(click: Click) {
    let Some(app) = APP.get() else { return };
    let tag = click.id.clone();
    let token = click.activation_token().map(str::to_string);
    if let Some(button) = click.action().map(str::to_string) {
        app.update(move |s, tx| {
            if crate::workspace::alert_pressed(s, &tag, &button, tx) {
                come_forward(app, token);
            }
        });
        return;
    }
    come_forward(app, token);
    app.update(move |s, tx| crate::workspace::alert_clicked(s, &tag, tx));
}

fn come_forward(app: &AppHandle<State>, token: Option<String>) {
    match token {
        Some(token) => app.activate(token),
        None => app.open(),
    }
}
