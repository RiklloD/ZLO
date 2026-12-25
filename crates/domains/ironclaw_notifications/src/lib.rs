//! Durable user notification Inbox records and storage: metadata only, but for
//! the words of an automation's own note.

#![deny(clippy::let_underscore_must_use)]
mod error;
mod store;
mod types;

pub use error::NotificationInboxError;
pub use store::NotificationInboxStore;
pub use types::{
    LifecycleRef, ListNotificationsRequest, MarkAllNotificationsReadRequest,
    NOTIFICATION_INBOX_MAX_RECORDS, NOTIFICATION_NOTE_BODY_MAX_CHARS,
    NOTIFICATION_NOTE_TITLE_MAX_CHARS, NOTIFICATION_PAGE_LIMIT_MAX, NoopNotificationInboxStore,
    NotificationAction, NotificationId, NotificationInboxStorePort, NotificationInitialState,
    NotificationKind, NotificationMutationOutcome, NotificationMutationRequest, NotificationNote,
    NotificationPage, NotificationRecipient, NotificationRecord, NotificationSeverity,
    NotificationSource, PublishNotificationRequest,
};
