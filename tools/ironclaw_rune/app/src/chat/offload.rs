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

/// Every computer a thread can go to now.
fn targets(s: &State) -> Vec<Target> {
    match &s.remote.linked.links {
        Some(Ok(links)) => usable(links, Utc::now()),
        _ => Vec::new(),
    }
}

/// The generic button's computers: those no plugin button already offers.
fn builtin_targets(s: &State) -> Vec<Target> {
    let claimed: Vec<&str> = plugin_slots(s)
        .filter_map(|slot| slot.environment.as_ref())
        .map(|e| e.url.as_str())
        .collect();
    let links = match &s.remote.linked.links {
        Some(Ok(links)) => links.as_slice(),
        _ => &[],
    };
    targets(s)
        .into_iter()
        .filter(|(environment, _)| {
            !links.iter().any(|l| {
                &l.environment_id == environment
                    && l.urls.iter().any(|u| claimed.iter().any(|c| same_url(u, c)))
            })
        })
        .collect()
}

fn plugin_slots(s: &State) -> impl Iterator<Item = &zlo_client::plugins::Slot> {
    s.plugins
        .of(zlo_client::plugins::SlotKind::ComposerAction)
        .filter(|slot| slot.environment.is_some())
}

/// Two peer addresses name the same computer (a trailing `/` aside).
pub(crate) fn same_url(a: &str, b: &str) -> bool {
    a.trim_end_matches('/').eq_ignore_ascii_case(b.trim_end_matches('/'))
}

/// The usable link to a plugin's computer, when it is linked.
pub(crate) fn linked_to(
    links: &[PeerLinkSummary],
    url: &str,
    now: DateTime<Utc>,
) -> Option<Target> {
    let usable = usable(links, now);
    links
        .iter()
        .filter(|l| l.urls.iter().any(|u| same_url(u, url)))
        .find_map(|l| {
            usable
                .iter()
                .find(|(environment, _)| *environment == l.environment_id)
                .cloned()
        })
}

/// Plugins' composer buttons (`composer.action`): each sends the thread to
/// the computer its plugin offers; before that computer is linked, a press
/// opens its sign-in page and the link form, filled in.
pub(crate) fn plugin_buttons(s: &State, chat: &ChatState, k: &Kit) -> Vec<El> {
    if chat.embedded {
        return Vec::new();
    }
    let links = match &s.remote.linked.links {
        Some(Ok(links)) => links.as_slice(),
        _ => &[],
    };
    let now = Utc::now();
    plugin_slots(s)
        .filter_map(|slot| {
            let environment = slot.environment.clone()?;
            let target = linked_to(links, &environment.url, now);
            let key = format!("plugin-{}-{}", slot.extension_id, slot.slot_id);
            let help = match &target {
                Some(_) if chat.offloading => "Sending…".to_string(),
                Some(_) => format!(
                    "{}: the conversation, this folder and attached files go along, and what \
                     you typed is the instruction. The result comes back here.",
                    slot.title
                ),
                None => format!(
                    "{}: sign in to {} first. This opens its sign-in page and the link form.",
                    slot.title, environment.label
                ),
            };
            let id = chat.thread_id.clone();
            Some(
                round_button(s, &key, &icons::CLOUD, chat.offloading, &slot.title, k)
                    .help(help)
                    .on_press(move |s: &mut State, tx: &mut Tx| match &target {
                        Some((env, label)) => {
                            if chat_ref(s, &id).is_some_and(|c| !c.offloading) {
                                send(s, &id, env.clone(), label.clone());
                            }
                        }
                        None => sign_in(s, &environment, tx),
                    }),
            )
        })
        .collect()
}

/// Link a plugin's computer: its sign-in page opens in the browser (it
/// shows a one-time code) and Settings → Computers opens with the link
/// form filled in; pasting the code and pressing Link finishes it.
pub(crate) fn sign_in(s: &mut State, environment: &zlo_client::plugins::SlotEnvironment, tx: &mut Tx) {
    if let Some(url) = &environment.sign_in_url {
        crate::pages::common::controls::open_url(tx, url);
    }
    let l = &mut s.remote.linked;
    l.url_input = rune::TextEdit::new(&environment.url);
    l.code_input = rune::TextEdit::new("");
    l.access = crate::remote::linked::PeerLinkAccessPick(environment.access);
    l.error = None;
    l.notice = Some(format!(
        "Sign in to {} in the browser, then paste the code it shows below and press Link.",
        environment.label
    ));
    s.remote.page.linked_form_open = true;
    crate::workspace::show(s, crate::state::Page::Computers);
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
    let targets = builtin_targets(s);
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
    let targets = builtin_targets(s);
    pick(s, targets, BUTTON, tx, move |s, (environment, label)| {
        send(s, &thread, environment, label);
    });
}

/// `then` with the computer to send to: the only one at once, or the one
/// picked from a menu under the button `anchor` when there are several.
fn pick(
    s: &mut State,
    mut targets: Vec<Target>,
    anchor: &str,
    tx: &mut Tx,
    then: impl FnOnce(&mut State, Target) + 'static,
) {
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
                let targets = self::targets(s);
                pick(s, targets, "draft-offload", tx, |s, target| {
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
    fn a_plugins_computer_is_found_by_its_address() {
        let now: DateTime<Utc> = "2026-12-12T00:00:00Z".parse().unwrap();
        let links = vec![
            link("Verpin cloud", "operate", false, "2027-01-01T00:00:00Z"),
            link("Studio", "full", false, "2027-01-01T00:00:00Z"),
        ];
        assert!(same_url("https://example.test/", "HTTPS://example.test"));
        assert_eq!(
            linked_to(&links, "https://example.test/", now).map(|t| t.1),
            Some("Verpin cloud".to_string()),
            "the first usable link at that address"
        );
        assert_eq!(linked_to(&links, "https://other.test", now), None);
        let gone = vec![link("Verpin cloud", "operate", true, "2027-01-01T00:00:00Z")];
        assert_eq!(linked_to(&gone, "https://example.test", now), None);
    }

    #[test]
    fn the_plugin_button_takes_its_computer_off_the_generic_one() {
        let mut s = crate::chat::fixtures::test_state();
        crate::chat::fixtures::cloud_link(&mut s);
        assert_eq!(builtin_targets(&s).len(), 1);
        crate::chat::fixtures::verpin_plugin(&mut s);
        assert!(builtin_targets(&s).is_empty(), "the plugin's button offers it");
        assert_eq!(targets(&s).len(), 1, "a draft still can go there");
    }

    #[test]
    fn signing_in_fills_the_link_form() {
        let mut s = crate::chat::fixtures::test_state();
        s.fixture = true; // `workspace::show` needs a backend or a fixture
        crate::chat::fixtures::verpin_plugin(&mut s);
        let environment = s
            .plugins
            .of(zlo_client::plugins::SlotKind::ComposerAction)
            .find_map(|slot| slot.environment.clone())
            .unwrap();
        let mut tx = Tx::default();
        sign_in(&mut s, &environment, &mut tx);
        assert_eq!(s.remote.linked.url_input.text, "https://cloud.example");
        assert!(s.remote.page.linked_form_open);
        assert_eq!(s.page, crate::state::Page::Computers);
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
