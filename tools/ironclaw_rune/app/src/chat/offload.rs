//! The composer's cloud button: send this thread to a linked computer.
//!
//! A linked computer (Settings → Computers → Agent links: another Mac, a
//! server, a cloud) can take a thread as one task: the conversation, the
//! folder as it stands and what is typed in the composer as the
//! instruction (nothing typed continues the work). The backend does all of
//! it (`POST /threads/{id}/offload`); the task then shows under the thread
//! like any delegated task, and its result arrives as a turn. The button is
//! there only while a link that takes work exists, so an app with no links
//! looks as it did.

use chrono::{DateTime, Utc};
use rune::{El, PopupItem, PopupMenu, Tx};
use rune_kit::Kit;
use zlo_client::environment_access::PeerLinkAccess;
use zlo_client::peer::PeerLinkSummary;

use super::composer::round_button;
use super::{ChatState, chat_for, chat_ref, inline_files};
use crate::icons;
use crate::jobs;
use crate::state::State;

/// The button's id (`round-offload` on screen, the menu's anchor).
const BUTTON: &str = "offload";

/// A computer the thread can go to: `(environment id, label)`.
pub(crate) type Target = (String, String);

/// The links that take work now: not revoked, not expired, more than
/// read-only.
pub(crate) fn usable(links: &[PeerLinkSummary], now: DateTime<Utc>) -> Vec<Target> {
    links
        .iter()
        .filter(|l| !l.revoked && l.expires_at > now && l.access != PeerLinkAccess::ReadOnly)
        .map(|l| (l.environment_id.clone(), l.label.clone()))
        .collect()
}

fn targets(s: &State) -> Vec<Target> {
    match &s.remote.linked.links {
        Some(Ok(links)) => usable(links, Utc::now()),
        _ => Vec::new(),
    }
}

/// What the button says for these targets.
pub(crate) fn label(targets: &[Target]) -> String {
    match targets {
        [(_, one)] => format!("Send to {one}"),
        _ => "Send to another computer".to_string(),
    }
}

/// The composer's button, or nothing without a computer to send to (and in
/// a side chat, which is about its parent thread).
pub(crate) fn button(s: &State, chat: &ChatState, k: &Kit) -> Option<El> {
    if chat.embedded {
        return None;
    }
    let targets = targets(s);
    if targets.is_empty() {
        return None;
    }
    let label = label(&targets);
    let id = chat.thread_id.clone();
    let help = if chat.offloading {
        "Sending…".to_string()
    } else {
        format!(
            "{label}: the conversation, this folder and attached files go along, and what you \
             typed is the instruction. The result comes back here. While a task for this thread \
             still runs there, what you type goes to it instead."
        )
    };
    Some(
        round_button(s, BUTTON, &icons::CLOUD, chat.offloading, &label, k)
            .help(help)
            .on_press(move |s: &mut State, tx: &mut Tx| press(s, &id, tx)),
    )
}

/// One computer: send at once. Several: ask which.
fn press(s: &mut State, id: &str, tx: &mut Tx) {
    if chat_ref(s, id).is_none_or(|c| c.offloading) {
        return;
    }
    let thread = id.to_string();
    pick(s, BUTTON, tx, move |s, (environment, label)| {
        send(s, &thread, environment, label);
    });
}

/// `then` with the computer to send to: the only one at once, or the one
/// picked from a menu under the button `anchor` when there are several.
fn pick(
    s: &mut State,
    anchor: &str,
    tx: &mut Tx,
    then: impl FnOnce(&mut State, Target) + 'static,
) {
    let mut targets = targets(s);
    if targets.len() == 1 {
        return then(s, targets.remove(0));
    }
    let mut menu =
        PopupMenu::new().item(PopupItem::new("heading", "Send this thread to").enabled(false));
    for (environment, label) in &targets {
        menu = menu.item(PopupItem::new(environment.clone(), label.clone()));
    }
    tx.popup_menu(
        menu,
        format!("round-{anchor}"),
        move |s: &mut State, picked, _| {
            let Some(picked) = picked else { return };
            if let Some(target) = targets
                .iter()
                .find(|(environment, _)| environment == picked)
            {
                then(s, target.clone());
            }
        },
    );
}

/// The new-thread screen's button (`round-draft-offload`): the thread is
/// created here as usual, then goes to the linked computer with what was
/// typed as its first instruction, never running here.
pub(crate) fn draft_button(s: &State, ready: bool, k: &Kit) -> Option<El> {
    let targets = targets(s);
    if targets.is_empty() {
        return None;
    }
    let label = label(&targets);
    Some(
        round_button(s, "draft-offload", &icons::CLOUD, false, &label, k)
            .help(format!(
                "{label}: start this thread there instead of here. What you typed and attached \
                 is the instruction; the result comes back to this thread."
            ))
            .opacity(if ready { 1. } else { 0.35 })
            .on_press(|s: &mut State, tx: &mut Tx| {
                pick(s, "draft-offload", tx, |s, target| {
                    crate::workspace::send_draft_to(s, target);
                });
            }),
    )
}

/// The first message of a thread just made from the new-thread screen goes
/// to `environment` instead of running here (`chat::send_text`'s twin).
pub(crate) fn send_first(
    s: &mut State,
    text: String,
    pills: Vec<(std::ops::Range<usize>, String)>,
    files: Vec<zlo_client::attachments::StagedFile>,
    (environment, label): Target,
) {
    let Some(c) = s.chat.as_mut() else { return };
    c.staged = files;
    inline_files::set_content(&mut c.composer, &text, &pills);
    let id = c.thread_id.clone();
    send(s, &id, environment, label);
}

/// Send the thread to `environment` with the composer's text as the task.
fn send(s: &mut State, id: &str, environment: String, label: String) {
    let Some(c) = chat_ref(s, id) else { return };
    let (text, files) = inline_files::outgoing(&c.composer, &c.staged);
    // Attached files go along: the other computer saves them next to the
    // folder for its agent.
    let files = match zlo_client::orchestration::OffloadFile::read_all(&files) {
        Ok(files) => files,
        Err(e) => {
            if let Some(c) = chat_for(s, id) {
                c.error = Some(format!("Could not send this thread to {label}: {e}"));
            }
            return;
        }
    };
    let Some(c) = chat_for(s, id) else { return };
    c.offloading = true;
    c.error = None;
    let thread = id.to_string();
    let asked = thread.clone();
    jobs::run(
        s,
        "offload",
        move |c| async move { c.offload_thread(&asked, &environment, Some(&text), &files)
                .await },
        move |s, result, tx| {
            // The answer to the person's press arrives with motion.
            tx.animated();
            let Some(c) = chat_for(s, &thread) else {
                return;
            };
            c.offloading = false;
            match result {
                Ok(_) => {
                    // What was typed (and attached) went along: as the
                    // instruction, or as a message to the thread's task still
                    // running there.
                    c.composer.clear();
                    c.staged.clear();
                    super::actions::record_draft(s, &thread);
                    // The task shows under the thread from here on.
                    super::orchestration::refresh(s, &thread);
                }
                Err(e) => c.error = Some(refusal(&label, &e)),
            }
        },
    );
}

/// Why the send did not happen, in the other computer's own words when it
/// gave any.
fn refusal(label: &str, e: &zlo_client::ClientError) -> String {
    match e {
        zlo_client::ClientError::Refused { message, .. } => message.clone(),
        e if e.is_not_found() => {
            "This computer's ZLO is too old to send threads to another computer. Update it."
                .to_string()
        }
        e => format!("Could not send this thread to {label}: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn link(label: &str, access: &str, revoked: bool, expires: &str) -> PeerLinkSummary {
        serde_json::from_value(json!({
            "environment_id": format!("id-{label}"),
            "label": label,
            "urls": ["https://example.test"],
            "access": access,
            "linked_at": "2026-12-01T00:00:00Z",
            "expires_at": expires,
            "revoked": revoked,
        }))
        .unwrap()
    }

    #[test]
    fn only_links_that_take_work_are_offered() {
        let now: DateTime<Utc> = "2026-12-12T00:00:00Z".parse().unwrap();
        let links = vec![
            link("Verpin cloud", "operate", false, "2027-01-01T00:00:00Z"),
            link("Studio", "full", false, "2027-01-01T00:00:00Z"),
            link("Reader", "read_only", false, "2027-01-01T00:00:00Z"),
            link("Gone", "operate", true, "2027-01-01T00:00:00Z"),
            link("Lapsed", "operate", false, "2026-12-01T00:00:00Z"),
        ];
        let got = usable(&links, now);
        assert_eq!(
            got,
            vec![
                ("id-Verpin cloud".to_string(), "Verpin cloud".to_string()),
                ("id-Studio".to_string(), "Studio".to_string()),
            ]
        );
        assert_eq!(label(&got), "Send to another computer");
        assert_eq!(label(&got[..1]), "Send to Verpin cloud");
    }

    #[test]
    fn a_refusal_is_shown_in_the_other_computers_words() {
        let e = zlo_client::ClientError::Refused {
            code: "refused".into(),
            message: "Out of credits: add credits on the Credits page.".into(),
        };
        assert_eq!(
            refusal("Verpin cloud", &e),
            "Out of credits: add credits on the Credits page."
        );
    }
}
