//! Native system notifications for new inbox items.
//!
//! The gateway inbox is the source: the workspace polls it, and each unread
//! item this process has not seen yet becomes one system notification. Items
//! already in the inbox at startup are only marked seen, so launching the app
//! never replays old alerts. macOS shows them only when the app runs from its
//! `.app` bundle; elsewhere they are skipped with a log line why.
//!
//! Rune has no notification API there, so `notify` posts through
//! `UNUserNotificationCenter` on macOS (`alerts/macos.rs`) and libnotify's
//! `notify-send` on Linux (`alerts/linux.rs`); on both, a click brings ZLO
//! to the front and lands in [`crate::workspace::alert_clicked`] with the
//! notification's tag.

use std::collections::{HashMap, HashSet};

use zlo_client::notification_inbox::{
    ProductNotification, ProductNotificationAction, ProductNotificationKind,
};

// Built everywhere so its helpers' tests run on macOS too; only other
// platforms post through it.
mod linux;
#[cfg(target_os = "macos")]
mod macos;

/// Where clicking a posted system notification routes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AlertTarget {
    pub computer: String,
    pub thread_id: Option<String>,
    /// Gateway notification id (`None` for local `run:` alerts).
    pub notification_id: Option<String>,
}

#[derive(Default)]
pub struct Alerts {
    /// Computers whose first unread page has already been primed (by computer key).
    primed: HashSet<String>,
    /// Unread notification ids already seen, keyed by `(computer_key, notification_id)`.
    seen: HashSet<(String, String)>,
    /// Notification tag to its routing target, for click handling.
    targets: HashMap<String, AlertTarget>,
}

impl Alerts {
    /// The unread items from `computer` not seen before. The first call for
    /// each computer only primes it (marking existing items seen without
    /// replaying them). Because keys are `(computer, id)`, moving focus
    /// between computers never duplicates an alert already seen on a peer or
    /// while focused.
    pub fn take_new<'a>(
        &mut self,
        computer: &str,
        page: &'a [ProductNotification],
    ) -> Vec<&'a ProductNotification> {
        let fresh: Vec<_> = page
            .iter()
            // Finished and failed runs arrive already resolved; only an
            // answered approval or sign-in is stale by the time we poll.
            .filter(|n| n.read_at.is_none() && (n.resolved_at.is_none() || is_outcome(n.kind)))
            .filter(|n| self.seen.insert((computer.to_string(), n.id.clone())))
            .collect();
        if self.primed.insert(computer.to_string()) {
            return Vec::new();
        }
        fresh
    }

    pub fn post(
        &mut self,
        computer: &str,
        computer_label: Option<&str>,
        item: &ProductNotification,
        thread_title: Option<&str>,
    ) {
        let tag = notification_tag(computer, &item.id);
        tracing::debug!(computer, id = %item.id, ?item.kind, "posting system notification");
        self.targets.insert(
            tag.clone(),
            AlertTarget {
                computer: computer.to_string(),
                thread_id: thread_of(item).map(str::to_string),
                notification_id: Some(item.id.clone()),
            },
        );
        let title = format_title(computer_label, describe(item.kind));
        notify(&Post::plain(tag, title, thread_title));
    }

    /// A chat run seen finishing on the live stream: the conversation, and
    /// what was `said` last in it.
    pub fn post_run(
        &mut self,
        computer: &str,
        computer_label: Option<&str>,
        thread_id: &str,
        failed: bool,
        thread_title: Option<&str>,
        said: Option<&str>,
    ) {
        let tag = format!("run:{computer}:{thread_id}");
        tracing::debug!(%tag, failed, "posting system notification");
        self.targets.insert(
            tag.clone(),
            AlertTarget {
                computer: computer.to_string(),
                thread_id: Some(thread_id.to_string()),
                notification_id: None,
            },
        );
        let title = format_title(computer_label, thread_title.unwrap_or("Conversation"));
        let said = said.map(crate::mission::words::gist);
        let body = match said.filter(|words| !words.is_empty() && !failed) {
            Some(words) => words,
            None if failed => "It stopped on an error.".to_string(),
            None => "It is done.".to_string(),
        };
        notify(&Post {
            tag,
            title,
            body,
            buttons: Vec::new(),
        });
    }

    pub fn target_for(&self, tag: &str) -> Option<AlertTarget> {
        self.targets.get(tag).cloned()
    }
}

/// Stable tag for a gateway notification, scoped by computer so equal ids on
/// two computers never collide.
pub fn notification_tag(computer: &str, id: &str) -> String {
    format!("{computer}:{id}")
}

/// Title prefixed with the computer's label when more than one computer is
/// connected (`Some(label)`), or unchanged with a single computer (`None`).
pub fn format_title(computer_label: Option<&str>, base: &str) -> String {
    match computer_label {
        Some(label) if !label.is_empty() => format!("{label}: {base}"),
        _ => base.to_string(),
    }
}

/// Ask macOS for permission to notify, and route clicks back to the app
/// (macOS and Linux). Called once at startup.
pub fn install(handle: rune::AppHandle<crate::state::State>) {
    #[cfg(target_os = "macos")]
    macos::install(handle);
    #[cfg(not(target_os = "macos"))]
    linux::install(handle);
}

/// One button on a system notification.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Button {
    /// Comes back in [`crate::workspace::alert_pressed`].
    pub id: String,
    pub label: String,
}

/// One system notification.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Post {
    /// Comes back when it is pressed.
    pub tag: String,
    pub title: String,
    pub body: String,
    pub buttons: Vec<Button>,
}

impl Post {
    fn plain(tag: String, title: String, thread_title: Option<&str>) -> Self {
        Self {
            tag,
            title,
            body: thread_title.unwrap_or("Conversation").to_string(),
            buttons: Vec::new(),
        }
    }
}

/// Show `post` on the desktop; what is pressed on it comes back to
/// [`crate::workspace::alert_clicked`] or
/// [`alert_pressed`](crate::workspace::alert_pressed).
pub fn notify(post: &Post) {
    // A test never puts anything on the desktop of whoever runs it.
    if cfg!(test) {
        return;
    }
    #[cfg(target_os = "macos")]
    macos::post(post);
    #[cfg(not(target_os = "macos"))]
    linux::post(post);
}

/// The thread a notification opens.
pub fn thread_of(item: &ProductNotification) -> Option<&str> {
    match &item.action {
        ProductNotificationAction::OpenThread { thread_id } => Some(thread_id),
        ProductNotificationAction::None => item.thread_id.as_deref(),
    }
}

/// The alert title per kind.
pub fn describe(kind: ProductNotificationKind) -> &'static str {
    match kind {
        ProductNotificationKind::ApprovalRequired => "Approval needed",
        ProductNotificationKind::AuthenticationRequired => "Sign-in needed",
        ProductNotificationKind::RunBlocked => "It can't go on",
        ProductNotificationKind::RunFailed => "Stopped on an error",
        ProductNotificationKind::RunCompleted => "Finished",
        ProductNotificationKind::DeliveryFailed => "A message didn't arrive",
    }
}

fn is_outcome(kind: ProductNotificationKind) -> bool {
    matches!(
        kind,
        ProductNotificationKind::RunCompleted
            | ProductNotificationKind::RunFailed
            | ProductNotificationKind::DeliveryFailed
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn notif(id: &str, thread: &str) -> ProductNotification {
        serde_json::from_value(serde_json::json!({
            "id": id,
            "kind": "approval_required",
            "severity": "warning",
            "action": { "kind": "open_thread", "thread_id": thread },
            "thread_id": thread,
            "turn_run_id": null,
            "created_at": "2026-11-26T00:00:00Z",
            "updated_at": "2026-11-26T00:00:00Z",
            "read_at": null,
            "resolved_at": null
        }))
        .expect("notification")
    }

    #[test]
    fn priming_is_per_computer_and_replays_nothing_on_first_read() {
        let mut alerts = Alerts::default();
        let a1 = notif("n1", "t1");
        let b1 = notif("n1", "t1");
        let b2 = notif("n2", "t2");
        assert!(
            alerts
                .take_new("this-mac", std::slice::from_ref(&a1))
                .is_empty()
        );
        assert!(
            alerts
                .take_new("studio", &[b1.clone(), b2.clone()])
                .is_empty()
        );

        let a3 = notif("n3", "t3");
        let a_page = [a1, a3];
        let fresh_a: Vec<_> = alerts
            .take_new("this-mac", &a_page)
            .into_iter()
            .map(|n| n.id.as_str())
            .collect();
        assert_eq!(fresh_a, vec!["n3"]);

        let b4 = notif("n4", "t4");
        let b_page = [b1, b2, b4];
        let fresh_b: Vec<_> = alerts
            .take_new("studio", &b_page)
            .into_iter()
            .map(|n| n.id.as_str())
            .collect();
        assert_eq!(fresh_b, vec!["n4"]);
    }

    #[test]
    fn focus_move_never_duplicates_alerts() {
        let mut alerts = Alerts::default();
        let n1 = notif("n1", "t1");
        let n2 = notif("n2", "t2");
        let n3 = notif("n3", "t3");

        // Studio as a peer primes with n1, then sees n2 as new.
        assert!(
            alerts
                .take_new("studio", std::slice::from_ref(&n1))
                .is_empty()
        );
        assert_eq!(
            alerts.take_new("studio", &[n1.clone(), n2.clone()]).len(),
            1
        );

        // Focus moves to Studio: neither n1 nor n2 replays, and n3 still fires.
        assert!(
            alerts
                .take_new("studio", &[n1.clone(), n2.clone()])
                .is_empty()
        );
        let page = [n1.clone(), n2.clone(), n3.clone()];
        let fresh: Vec<_> = alerts
            .take_new("studio", &page)
            .into_iter()
            .map(|n| n.id.as_str())
            .collect();
        assert_eq!(fresh, vec!["n3"]);

        // Focus moves away from Studio (it becomes a peer again): nothing replays.
        assert!(alerts.take_new("studio", &[n1, n2, n3]).is_empty());
    }

    #[test]
    fn title_includes_computer_label_only_when_multiple_computers_connected() {
        assert_eq!(format_title(None, "Approval needed"), "Approval needed");
        assert_eq!(
            format_title(Some("Studio"), "Approval needed"),
            "Studio: Approval needed"
        );
    }
}
