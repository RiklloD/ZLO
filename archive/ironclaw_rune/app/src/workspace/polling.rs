//! Periodic background polling, unread sync, and desktop alert clicks.

use super::*;

// ── polling ─────────────────────────────────────────────────────────────

pub(super) fn start_polling(s: &mut State) {
    refresh_unread(s);
    let now = Instant::now();
    s.workspace.timers.unread = Some(now + UNREAD_POLL);
    // Soon after connecting, then once a minute: is an update waiting?
    s.workspace.timers.updates = Some(now + UPDATES_FIRST_POLL);
    // How an update run that restarted ZLO ended (read once, then gone).
    crate::remote::everything::after_launch(s);
    if !s.workspace.session_import_launched {
        s.workspace.session_import_launched = true;
        // First-run setup holds this back and releases it when it ends.
        session_import_tick(s, zlo_client::session_import::ImportTrigger::Launch);
        s.workspace.timers.session_import = Some(now + SESSION_RESCAN);
    }
}

/// First-launch session import, then the periodic rescan request (the
/// backend skips a pass that is not due).
pub(super) fn session_import_tick(
    s: &mut State,
    trigger: zlo_client::session_import::ImportTrigger,
) {
    // While first-run setup is open nothing is imported, launch or rescan:
    // its Projects step decides what comes in.
    if crate::onboarding::holds_launch_import(s) {
        return;
    }
    jobs::run_if(
        s,
        "session import",
        move |c| async move { c.session_import_tick(trigger).await },
        |_, result, _| {
            if let Err(e) = result {
                tracing::debug!(error = %e, "session import tick failed");
            }
            // The import lands through the inbox's own refresh; this reply
            // changes nothing the view reads.
            false
        },
    );
}

/// Runs before every frame: due timers. True when the view should re-run.
pub fn poll(s: &mut State, tx: &mut Tx) -> bool {
    // A drag on the sidebar's edge (the frame's grip) lands in the pane.
    persist_sidebar(s);
    if s.fixture {
        return false;
    }
    // Standing polls parked while the window rested go on now it is in
    // use again (focus, or input after an idle spell).
    jobs::wake_parked(s);
    // Check for a replaced Linux binary even before `Conn::Ready`, so a
    // foreign install that bumped the protocol (putting us in UpdateApp)
    // still offers to reopen on the new build.
    crate::relaunch::offer_throttled(s);
    if !matches!(s.conn, Conn::Ready) {
        return false;
    }
    let now = Instant::now();
    let due = |at: Option<Instant>| at.is_some_and(|at| at <= now);
    let mut changed = false;
    // The focused computer's inbox stream re-reads the count on every change:
    // disarm the unread timer completely while the stream is open so idle
    // frames never wake every 15 s for a no-op tick.
    if crate::remote::inbox_stream::focused_open(s) {
        s.workspace.timers.unread = None;
    } else if s.workspace.timers.unread.is_none() || due(s.workspace.timers.unread) {
        // Unfocused, this poll is what posts system notifications, so it
        // slows down rather than stopping.
        let every = if jobs::resting(s) {
            UNREAD_POLL_RESTING
        } else {
            UNREAD_POLL
        };
        let was_due = due(s.workspace.timers.unread);
        s.workspace.timers.unread = Some(now + every);
        if was_due {
            refresh_unread(s);
            crate::mission::herald::remind(s);
        }
    }
    // The status refresh is skipped while the battery saver holds, so its
    // timer is off meanwhile. When the saver lets go (focus, or input after
    // an idle spell) the bar refreshes at once and the timer runs again.
    if crate::design::look::saving(s) {
        s.workspace.timers.status = None;
    } else if s.workspace.timers.status.is_none() {
        status::start(s);
    } else if due(s.workspace.timers.status) {
        s.workspace.timers.status = Some(now + STATUS_POLL);
        status::refresh_status(s);
    }
    if due(s.workspace.timers.updates) {
        // While the window rests the check is parked (no timer, no wake)
        // and runs as soon as it is in use again.
        s.workspace.timers.updates = None;
        jobs::when_awake(s, |s| {
            s.workspace.timers.updates = Some(Instant::now() + crate::remote::updates::POLL);
            crate::remote::updates::poll(s);
        });
    }
    if due(s.workspace.timers.session_import) {
        s.workspace.timers.session_import = Some(now + SESSION_RESCAN);
        session_import_tick(s, zlo_client::session_import::ImportTrigger::Background);
    }
    if due(s.workspace.timers.inbox) {
        s.workspace.timers.inbox = None;
        inbox::poll_due(s);
    }
    if due(s.workspace.timers.wake) {
        s.workspace.timers.wake = None;
        inbox::refresh(s);
        crate::remote::peers::refresh(s);
    }
    if due(s.workspace.timers.tick) {
        s.workspace.timers.tick = None;
        changed |= inbox::tick_due(s);
    }
    changed |= message_search::poll(s);
    let t = &s.workspace.timers;
    let next = [
        t.unread,
        t.status,
        t.inbox,
        t.wake,
        t.tick,
        t.session_import,
        t.updates,
    ]
    .into_iter()
    .flatten()
    .chain(s.workspace.message_search.due())
    .min();
    if let Some(next) = next {
        let needs_wake = s
            .workspace
            .timers
            .wake_asked
            .is_none_or(|prev| prev <= now || next < prev);
        if needs_wake {
            s.workspace.timers.wake_asked = Some(next);
            tx.wake_after(
                next.saturating_duration_since(now)
                    .max(Duration::from_millis(5)),
            );
        }
    } else {
        s.workspace.timers.wake_asked = None;
    }
    changed
}

/// Whether more than one computer is currently connected (the focused computer
/// plus at least one ready peer). Single-computer views omit computer labels.
pub(crate) fn multiple_computers_connected(s: &State) -> bool {
    let focused_ready = matches!(s.conn, Conn::Ready);
    let peer_ready = crate::remote::peers::list(s)
        .into_iter()
        .filter(|p| p.conn == crate::remote::peers::PeerConn::Ready)
        .count();
    (usize::from(focused_ready) + peer_ready) > 1
}

/// Clear focused-computer workspace state that must not carry across a
/// computer switch (called from `remote::connect::reset_for_switch`).
pub(crate) fn reset_for_switch(s: &mut State) {
    s.workspace.message_search.reset_for_switch();
    s.workspace.inbox.sent.clear();
    s.workspace.thread_drag.reset_for_switch();
}

/// Recompute the bell badge count from the focused computer plus every ready
/// peer's server-reported unread total.
pub(crate) fn sync_unread(s: &mut State) {
    let peer_unread: usize = crate::remote::peers::list(s)
        .into_iter()
        .filter(|p| p.conn == crate::remote::peers::PeerConn::Ready)
        .map(|p| p.unread_count)
        .sum();
    s.workspace.unread = s.workspace.focused_unread + peer_unread;
}

/// A ready peer's unread notifications page landed (`remote::peers_io`):
/// prime or post system notifications for new items and update the bell count.
pub(crate) fn peer_notifications_landed(s: &mut State, key: &str) {
    crate::pages::notifications::peer_list_landed(s, key);
    let Some(peer) = crate::remote::peers::get(s, key) else {
        sync_unread(s);
        return;
    };
    let label = peer.computer.label();
    let notifications = peer.notifications.clone();
    let titles: std::collections::HashMap<String, String> = peer
        .inbox
        .as_ref()
        .map(|inbox| {
            inbox
                .rows
                .iter()
                .filter_map(|r| {
                    r.title
                        .as_deref()
                        .filter(|t| !t.trim().is_empty())
                        .map(|t| (r.thread_id.clone(), t.to_string()))
                })
                .collect()
        })
        .unwrap_or_default();
    let multi = multiple_computers_connected(s);
    let fresh: Vec<_> = s
        .workspace
        .alerts
        .take_new(key, &notifications)
        .into_iter()
        .cloned()
        .collect();
    for item in fresh {
        if crate::mission::herald::takes(s, Some(key), &item) {
            continue;
        }
        let thread_title = crate::alerts::thread_of(&item)
            .and_then(|tid| titles.get(tid))
            .map(String::as_str);
        s.workspace
            .alerts
            .post(key, multi.then_some(label.as_str()), &item, thread_title);
    }
    sync_unread(s);
}

/// Badge count plus system notifications for new inbox items.
pub fn refresh_unread(s: &mut State) {
    jobs::run_if(
        s,
        "notifications",
        |c| async move { c.list_notifications(ALERT_PAGE).await },
        |s, result, _| {
            // silent-ok: the badge is a hint; the inbox page shows real errors.
            let Ok(page) = result else { return false };
            let looking_at = (s.workspace.window_active && s.page == Page::Chat)
                .then(|| active_id(s).map(str::to_string))
                .flatten();
            let computer = s.onboarding.computer.key();
            let fresh: Vec<_> = s
                .workspace
                .alerts
                .take_new(&computer, &page.notifications)
                .into_iter()
                .cloned()
                .collect();
            let posted = !fresh.is_empty();
            for item in fresh {
                let thread = crate::alerts::thread_of(&item).map(str::to_string);
                if thread.is_some() && thread == looking_at
                    || crate::mission::herald::takes(s, None, &item)
                {
                    continue;
                }
                post_notice(s, None, item);
            }
            let changed = page.unread_count != s.workspace.focused_unread;
            s.workspace.focused_unread = page.unread_count;
            sync_unread(s);
            if changed {
                crate::pages::notifications::refresh(s);
            }
            // An unchanged count with nothing new (most polls) redraws nothing.
            changed || posted
        },
    );
}

/// Post the gateway's notice `item` as it is: what kind it is, and its
/// thread's title. `peer` is a linked computer's key.
pub(crate) fn post_notice(
    s: &mut State,
    peer: Option<&str>,
    item: zlo_client::notification_inbox::ProductNotification,
) {
    let multi = multiple_computers_connected(s);
    if let Some(key) = peer {
        let found = crate::remote::peers::get(s, key);
        let label = found
            .filter(|_| multi)
            .map(|p| p.computer.label().to_string());
        let title = crate::alerts::thread_of(&item).and_then(|thread| {
            let rows = &found?.inbox.as_ref()?.rows;
            rows.iter().find(|r| r.thread_id == thread)?.title.clone()
        });
        let title = title.filter(|t| !t.trim().is_empty());
        let alerts = &mut s.workspace.alerts;
        alerts.post(key, label.as_deref(), &item, title.as_deref());
        return;
    }
    let computer = s.onboarding.computer.key();
    let label = multi.then(|| s.onboarding.computer.label());
    let Some(thread) = crate::alerts::thread_of(&item).map(str::to_string) else {
        let alerts = &mut s.workspace.alerts;
        alerts.post(&computer, label.as_deref(), &item, None);
        return;
    };
    // Automation runs are not in the thread list; fetch their title first so
    // the alert can name them.
    crate::titles::resolve(s, thread, move |s, title, _| {
        let alerts = &mut s.workspace.alerts;
        alerts.post(&computer, label.as_deref(), &item, Some(&title));
    });
}

/// A button on a system notification was pressed: only the garden's carry
/// any, an answer to what it asks or a document to open. `true` when ZLO
/// shows what was asked for, so that its window is to come forward.
pub fn alert_pressed(s: &mut State, tag: &str, button: &str, tx: &mut Tx) -> bool {
    crate::mission::herald::answered(s, tag, button, tx)
}

/// A system notification was clicked: bring the window up on what it told
/// of, or its thread and computer.
pub fn alert_clicked(s: &mut State, tag: &str, tx: &mut Tx) {
    if crate::mission::herald::owns(tag) {
        crate::mission::herald::pressed(s, tag, tx);
        return;
    }
    let Some(target) = s.workspace.alerts.target_for(tag) else {
        return;
    };
    let focused_key = s.onboarding.computer.key();
    if let Some(thread) = &target.thread_id
        && crate::mission::herald::finds(s, thread, tx)
    {
        // The garden has it: nobody is moved to another computer for it.
    } else if let Some(thread) = target.thread_id {
        crate::remote::peers::focus_thread(s, &target.computer, thread);
    } else if target.computer != focused_key {
        crate::remote::peers::focus(s, &target.computer);
    }
    let Some(id) = target.notification_id else {
        return;
    };
    if s.onboarding.computer.key() == target.computer && matches!(s.conn, Conn::Ready) {
        jobs::run(
            s,
            "notifications",
            move |c| async move { c.mark_notification_read(&id).await },
            // silent-ok: read state is cosmetic; the next poll recounts.
            |s, _, _| refresh_unread(s),
        );
    } else {
        let key = target.computer.clone();
        crate::remote::peers::run(
            s,
            &key,
            "notifications",
            move |c| async move { c.mark_notification_read(&id).await },
            |s, _, _| crate::remote::peers::refresh(s),
        );
    }
}
