//! Linked environments (one computer's agents working on another) and the
//! requests agents raise for the person: a secret typed into a private
//! card, a machine to link. Requests are polled from the computer in use,
//! so they can be answered from any Mac connected to it. The Computers page
//! and the request cards draw this state; nothing here draws.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Duration;

use rune::TextEdit;
use zlo_client::environment_access::{PairingCodeRequest, PeerLinkAccess};
use zlo_client::peer::{
    AgentRequestAnswer, AgentRequestKind, AgentRequestView, BalancePreference,
    LinkEnvironmentRequest, PeerLinkSummary,
};

use crate::jobs;
use crate::state::{Conn, State};

/// How often pending requests are read while connected.
const POLL: Duration = Duration::from_secs(4);

#[derive(Default)]
pub struct LinkedState {
    pub links: Option<Result<Vec<PeerLinkSummary>, String>>,
    pub loading: bool,
    /// "Link a computer": its address and the code made there.
    pub url_input: TextEdit,
    pub code_input: TextEdit,
    pub access: PeerLinkAccessPick,
    pub linking: bool,
    pub error: Option<String>,
    pub notice: Option<String>,
    /// A peer-link code made here for another computer to redeem.
    pub link_code: Option<LinkCode>,
    pub issuing: bool,
    /// The link whose Forget waits for a confirm.
    pub confirm_forget: Option<String>,
    /// Pending agent requests on the computer in use.
    pub requests: Vec<AgentRequestView>,
    /// Typed secrets, per request field ([`input_key`]; never logged,
    /// cleared once answered).
    pub secret_inputs: HashMap<String, TextEdit>,
    /// Secret inputs shown in clear with the eye ([`input_key`]).
    pub revealed: HashSet<String>,
    /// Link requests: address and code typed for a new link.
    pub request_urls: HashMap<String, TextEdit>,
    pub request_codes: HashMap<String, TextEdit>,
    pub answering: Option<String>,
    pub request_errors: HashMap<String, String>,
    /// The connection the request poll runs for. One chain per connection:
    /// a chain whose connection was replaced (even while its step was
    /// parked or its reply was dropped) never blocks the new one.
    polling: Option<crate::remote::ConnTag>,
}

/// The access picked for a new link or code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PeerLinkAccessPick(pub PeerLinkAccess);

impl Default for PeerLinkAccessPick {
    fn default() -> Self {
        Self(PeerLinkAccess::Operate)
    }
}

#[derive(Clone, Debug)]
pub struct LinkCode {
    pub code: String,
    pub access: PeerLinkAccess,
    pub expires_at: chrono::DateTime<chrono::Utc>,
}

/// A live link this close to its expiry gets a note: the backend pings it
/// to renew it at 7 days (`renew_expiring`), so 6 days leaves a full-day
/// margin for the 6-hour sweep before showing a warning.
const EXPIRY_NOTE_WITHIN_DAYS: i64 = 6;

/// The Computers page's note for a live link that expired or is about to lapse.
pub fn expiry_note(link: &PeerLinkSummary, now: chrono::DateTime<chrono::Utc>) -> Option<String> {
    if link.revoked {
        return None;
    }
    if link.expires_at <= now {
        return Some(format!("Expired: link {} again.", link.label));
    }
    let left = link.expires_at - now;
    if left > chrono::Duration::days(EXPIRY_NOTE_WITHIN_DAYS) {
        return None;
    }
    let when = match left.num_days() {
        0 => "today".to_string(),
        1 => "in 1 day".to_string(),
        n => format!("in {n} days"),
    };
    Some(format!(
        "Expires {when}: renews once {} answers (keep it online and up to date).",
        link.label
    ))
}

pub fn access_label(access: PeerLinkAccess) -> &'static str {
    match access {
        PeerLinkAccess::ReadOnly => "Read only",
        PeerLinkAccess::Operate => "Supervised",
        PeerLinkAccess::Full => "Full access",
    }
}

pub fn preference_label(p: BalancePreference) -> &'static str {
    match p {
        BalancePreference::Prefer => "Prefer",
        BalancePreference::Normal => "Normal",
        BalancePreference::LessOften => "Less often",
        BalancePreference::ManualOnly => "Manual only",
    }
}

fn next_access(a: PeerLinkAccess) -> PeerLinkAccess {
    match a {
        PeerLinkAccess::ReadOnly => PeerLinkAccess::Operate,
        PeerLinkAccess::Operate => PeerLinkAccess::Full,
        PeerLinkAccess::Full => PeerLinkAccess::ReadOnly,
    }
}

fn next_preference(p: BalancePreference) -> BalancePreference {
    match p {
        BalancePreference::Prefer => BalancePreference::Normal,
        BalancePreference::Normal => BalancePreference::LessOften,
        BalancePreference::LessOften => BalancePreference::ManualOnly,
        BalancePreference::ManualOnly => BalancePreference::Prefer,
    }
}

/// The Computers page opened (or a new computer answered).
pub fn opened(s: &mut State) {
    load_links(s);
}

pub fn cycle_access(s: &mut State) {
    let l = &mut s.remote.linked;
    l.access = PeerLinkAccessPick(next_access(l.access.0));
}

pub fn load_links(s: &mut State) {
    if s.rt.backend.is_none() || s.remote.linked.loading {
        return;
    }
    s.remote.linked.loading = true;
    jobs::run(
        s,
        "peer links",
        |c| async move { c.peer_links().await },
        |s, result, _| {
            let l = &mut s.remote.linked;
            l.loading = false;
            l.links = Some(result.map(|list| list.links).map_err(|e| {
                if e.is_not_found() {
                    "This computer's IronClaw is too old for linked environments. Update it."
                        .to_string()
                } else {
                    e.to_string()
                }
            }));
            super::link_tasks::load_all(s);
        },
    );
}

/// "Link": redeem the code from the other computer at its address.
pub fn link(s: &mut State) {
    let l = &mut s.remote.linked;
    if l.linking {
        return;
    }
    let url = l.url_input.text.trim().to_string();
    let code = l.code_input.text.trim().to_string();
    if url.is_empty() || code.is_empty() {
        l.error = Some("Enter the other computer's address and the link code made there.".into());
        return;
    }
    l.linking = true;
    l.error = None;
    l.notice = None;
    let request = LinkEnvironmentRequest {
        url,
        pairing_code: code,
        access: l.access.0,
    };
    jobs::run(
        s,
        "link computer",
        move |c| async move { c.link_environment(&request).await },
        |s, result, _| {
            let l = &mut s.remote.linked;
            l.linking = false;
            match result {
                Ok(link) => {
                    l.url_input = TextEdit::new("");
                    l.code_input = TextEdit::new("");
                    l.notice = Some(format!(
                        "Linked {} ({}). Agents here can work there now.",
                        link.label,
                        access_label(link.access)
                    ));
                    load_links(s);
                }
                Err(e) => l.error = Some(e.to_string()),
            }
        },
    );
}

/// "Make a link code": a one-time code another computer redeems to link
/// this one, with the access picked here.
pub fn issue_link_code(s: &mut State) {
    let l = &mut s.remote.linked;
    if l.issuing {
        return;
    }
    l.issuing = true;
    l.error = None;
    let access = l.access.0;
    let request = PairingCodeRequest {
        scopes: None,
        peer_link: Some(access),
    };
    jobs::run(
        s,
        "link code",
        move |c| async move { c.issue_scoped_code(&request).await },
        move |s, result, tx| {
            // The person's Make a link code: the code wipes in.
            tx.animated();
            let l = &mut s.remote.linked;
            l.issuing = false;
            match result {
                Ok(issued) => {
                    l.link_code = Some(LinkCode {
                        code: issued.code,
                        access: issued.peer_link.unwrap_or(access),
                        expires_at: issued.expires_at,
                    })
                }
                Err(e) => l.error = Some(e.to_string()),
            }
        },
    );
}

pub fn ask_forget(s: &mut State, environment_id: String) {
    s.remote.linked.confirm_forget = Some(environment_id);
}

pub fn forget(s: &mut State, environment_id: String) {
    s.remote.linked.confirm_forget = None;
    // Removed on purpose: agent links never put it back on their own.
    super::agent_links::forgotten_link(s, &environment_id);
    jobs::run(
        s,
        "forget link",
        move |c| async move { c.forget_environment(&environment_id).await },
        |s, result, _| {
            if let Err(e) = result {
                s.remote.linked.error = Some(e.to_string());
            }
            load_links(s);
        },
    );
}

pub fn cycle_preference(s: &mut State, environment_id: String, current: BalancePreference) {
    let next = next_preference(current);
    jobs::run(
        s,
        "link preference",
        move |c| async move { c.set_link_preference(&environment_id, next).await },
        |s, result, _| {
            if let Err(e) = result {
                s.remote.linked.error = Some(e.to_string());
            }
            load_links(s);
        },
    );
}

// ── agent requests ──────────────────────────────────────────────────────

/// Start reading pending requests (connected); one chain per connection.
pub(crate) fn start_polling(s: &mut State) {
    if s.fixture || s.remote.linked.polling.as_ref() == Some(&s.remote.tag) {
        return;
    }
    s.remote.linked.polling = Some(s.remote.tag.clone());
    // The composer offers linked computers (`chat::offload`).
    load_links(s);
    poll(s);
}

/// Whether the chain for `tag` is still the one that should poll.
fn owns(s: &State, tag: &crate::remote::ConnTag) -> bool {
    s.remote.tag == *tag && s.remote.linked.polling.as_ref() == Some(tag)
}

fn poll(s: &mut State) {
    if !matches!(s.conn, Conn::Ready) || s.rt.backend.is_none() {
        s.remote.linked.polling = None;
        return;
    }
    let tag = s.remote.tag.clone();
    jobs::run_if(
        s,
        "agent requests",
        |c| async move { c.agent_requests().await },
        move |s, result, tx| {
            if !owns(s, &tag) {
                return false;
            }
            let changed = match result {
                Ok(list) => apply_requests(s, list.requests, tx),
                // An older backend has no such route: stop asking.
                Err(e) if e.is_not_found() => {
                    s.remote.linked.polling = None;
                    return false;
                }
                Err(e) => {
                    tracing::debug!(error = %e, "agent requests not read");
                    false
                }
            };
            schedule_next(s, tag);
            changed
        },
    );
}

/// The next read in [`POLL`]; while the window rests it waits (no timer,
/// no request) until the window is in use again.
fn schedule_next(s: &State, tag: crate::remote::ConnTag) {
    jobs::after_if(s, POLL, move |s, _| {
        if owns(s, &tag) {
            jobs::when_awake(s, move |s| {
                if owns(s, &tag) {
                    poll(s);
                }
            });
        }
        false
    });
}

/// Take the pending requests read from the computer in use. Returns whether
/// anything the cards draw changed (most polls: nothing).
fn apply_requests(s: &mut State, requests: Vec<AgentRequestView>, tx: &mut rune::Tx) -> bool {
    let l = &mut s.remote.linked;
    if l.requests == requests {
        return false;
    }
    // Threads whose transcript gains or loses its cards fold again.
    let mut touched: Vec<String> = l
        .requests
        .iter()
        .chain(requests.iter())
        .map(|r| r.thread_id.clone())
        .collect();
    touched.sort();
    touched.dedup();
    let open: Vec<String> = requests.iter().map(|r| r.request_id.clone()).collect();
    // Typed values of requests that closed elsewhere go with them.
    l.secret_inputs
        .retain(|key, _| open.iter().any(|id| id == request_of(key)));
    l.revealed
        .retain(|key| open.iter().any(|id| id == request_of(key)));
    l.request_urls.retain(|id, _| open.contains(id));
    l.request_codes.retain(|id, _| open.contains(id));
    l.request_errors.retain(|id, _| open.contains(id));
    l.requests = requests;
    refold(s, &touched, tx);
    true
}

/// The cards end their thread's transcript ([`crate::chat::orchestration::has_tail`]):
/// a thread whose requests changed folds its items again.
fn refold(s: &mut State, threads: &[String], tx: &mut rune::Tx) {
    for id in threads {
        crate::chat::sync_items(s, id, tx);
    }
}

/// The key of one secret input: the request's, or `<request>/<field>` for
/// a several-value request.
pub fn input_key(id: &str, field: Option<&str>) -> String {
    match field {
        Some(f) => format!("{id}/{f}"),
        None => id.to_string(),
    }
}

/// The request an [`input_key`] belongs to.
fn request_of(key: &str) -> &str {
    key.split('/').next().unwrap_or(key)
}

/// One secret input (masked unless `masked` is false), by [`input_key`].
pub fn secret_input<'a>(s: &'a mut State, key: &str, masked: bool) -> &'a mut TextEdit {
    s.remote
        .linked
        .secret_inputs
        .entry(key.to_string())
        .or_insert_with(|| {
            if masked {
                TextEdit::new("").secure()
            } else {
                TextEdit::new("")
            }
        })
}

/// The eye: show or hide one masked input.
pub fn toggle_reveal(s: &mut State, key: &str) {
    let r = &mut s.remote.linked.revealed;
    if !r.remove(key) {
        r.insert(key.to_string());
    }
}

pub fn request_url<'a>(s: &'a mut State, id: &str) -> &'a mut TextEdit {
    s.remote
        .linked
        .request_urls
        .entry(id.to_string())
        .or_insert_with(|| TextEdit::new(""))
}

pub fn request_code<'a>(s: &'a mut State, id: &str) -> &'a mut TextEdit {
    s.remote
        .linked
        .request_codes
        .entry(id.to_string())
        .or_insert_with(|| TextEdit::new(""))
}

fn answer(s: &mut State, id: String, answer: AgentRequestAnswer) {
    if s.remote.linked.answering.is_some() {
        return;
    }
    s.remote.linked.answering = Some(id.clone());
    s.remote.linked.request_errors.remove(&id);
    let request_id = id.clone();
    jobs::run(
        s,
        "answer request",
        move |c| async move { c.answer_agent_request(&request_id, &answer).await },
        move |s, result, tx| {
            // The person's answer: the card folds away (or its error wipes in).
            tx.animated();
            let l = &mut s.remote.linked;
            l.answering = None;
            match result {
                Ok(_) => {
                    l.secret_inputs.retain(|key, _| request_of(key) != id);
                    l.revealed.retain(|key| request_of(key) != id);
                    let thread = l
                        .requests
                        .iter()
                        .find(|r| r.request_id == id)
                        .map(|r| r.thread_id.clone());
                    l.requests.retain(|r| r.request_id != id);
                    if let Some(thread) = thread {
                        refold(s, &[thread], tx);
                    }
                }
                Err(e) => {
                    l.request_errors.insert(id, e.to_string());
                }
            }
        },
    );
}

/// "Save securely": the typed value (or an `op://` reference), or one per
/// field of a several-value request.
pub fn save_secret(s: &mut State, id: String) {
    match secret_answer(&s.remote.linked, &id) {
        Ok(a) => answer(s, id, a),
        Err(why) => {
            s.remote.linked.request_errors.insert(id, why);
        }
    }
}

/// The answer the card's inputs make, or what is still missing.
fn secret_answer(l: &LinkedState, id: &str) -> Result<AgentRequestAnswer, String> {
    let typed = |key: &str| {
        l.secret_inputs
            .get(key)
            .map(|t| t.text.clone())
            .unwrap_or_default()
    };
    let fields = l
        .requests
        .iter()
        .find(|r| r.request_id == id)
        .and_then(|r| match &r.kind {
            AgentRequestKind::Secret { fields, .. } => Some(fields.as_slice()),
            _ => None,
        })
        .unwrap_or_default();
    if fields.is_empty() {
        let value = typed(id);
        if value.is_empty() {
            return Err("Type or paste the value first.".into());
        }
        return Ok(AgentRequestAnswer::Secret {
            value,
            values: BTreeMap::new(),
        });
    }
    let mut values = BTreeMap::new();
    for f in fields {
        let value = typed(&input_key(id, Some(&f.name)));
        if value.is_empty() {
            return Err(format!("Fill in {}.", f.label));
        }
        values.insert(f.name.clone(), value);
    }
    Ok(AgentRequestAnswer::Secret {
        value: String::new(),
        values,
    })
}

pub fn decline(s: &mut State, id: String) {
    answer(s, id, AgentRequestAnswer::Decline);
}

/// Answer a link request with a computer that is already linked.
pub fn answer_with_link(s: &mut State, id: String, environment_id: String, access: PeerLinkAccess) {
    answer(
        s,
        id,
        AgentRequestAnswer::Link {
            environment_id: Some(environment_id),
            url: None,
            pairing_code: None,
            access,
        },
    );
}

/// Answer a link request with a new link from the typed address and code.
pub fn answer_with_new_link(s: &mut State, id: String) {
    let l = &s.remote.linked;
    let url = l
        .request_urls
        .get(&id)
        .map(|t| t.text.trim().to_string())
        .unwrap_or_default();
    let code = l
        .request_codes
        .get(&id)
        .map(|t| t.text.trim().to_string())
        .unwrap_or_default();
    if url.is_empty() || code.is_empty() {
        s.remote.linked.request_errors.insert(
            id,
            "Enter the other computer's address and a link code made there.".into(),
        );
        return;
    }
    let access = match l
        .requests
        .iter()
        .find(|r| r.request_id == id)
        .map(|r| &r.kind)
    {
        Some(AgentRequestKind::EnvironmentLink {
            access: Some(a), ..
        }) => *a,
        _ => l.access.0,
    };
    answer(
        s,
        id,
        AgentRequestAnswer::Link {
            environment_id: None,
            url: Some(url),
            pairing_code: Some(code),
            access,
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use zlo_client::peer::{AgentRequestStatus, SecretDelivery, SecretField};

    #[test]
    fn a_link_about_to_lapse_says_so() {
        let now = chrono::Utc::now();
        let link = |days: i64, revoked: bool| PeerLinkSummary {
            environment_id: "env_cloud".into(),
            label: "Verpin cloud".into(),
            urls: Vec::new(),
            access: PeerLinkAccess::Operate,
            linked_at: now - chrono::Duration::days(27),
            expires_at: now + chrono::Duration::days(days) + chrono::Duration::hours(1),
            preference: BalancePreference::default(),
            revoked,
            device: Default::default(),
        };
        let note = expiry_note(&link(3, false), now).unwrap_or_default();
        assert!(note.starts_with("Expires in 3 days"), "{note}");
        assert!(note.contains("Verpin cloud"), "{note}");
        assert_eq!(expiry_note(&link(20, false), now), None);
        assert_eq!(expiry_note(&link(3, true), now), None);
        let expired = expiry_note(&link(-2, false), now).unwrap_or_default();
        assert!(expired.starts_with("Expired:"), "{expired}");
        assert!(expired.contains("Verpin cloud"), "{expired}");
    }

    fn with_fields(fields: Vec<SecretField>) -> LinkedState {
        LinkedState {
            requests: vec![AgentRequestView {
                request_id: "sec_1".into(),
                thread_id: "t1".into(),
                thread_title: None,
                status: AgentRequestStatus::Pending,
                created_at: 0,
                expires_at: 1,
                kind: AgentRequestKind::Secret {
                    label: "Login".into(),
                    reason: "r".into(),
                    url: None,
                    placeholder: None,
                    delivery: SecretDelivery::SecretRef,
                    fields,
                },
            }],
            ..Default::default()
        }
    }

    fn field(name: &str, label: &str) -> SecretField {
        SecretField {
            name: name.into(),
            label: label.into(),
            placeholder: None,
            secret: true,
        }
    }

    #[test]
    fn one_value_answers_with_the_typed_value() {
        let mut l = with_fields(vec![]);
        assert!(secret_answer(&l, "sec_1").is_err());
        l.secret_inputs
            .insert("sec_1".into(), TextEdit::new("hunter2"));
        assert_eq!(
            secret_answer(&l, "sec_1").unwrap(),
            AgentRequestAnswer::Secret {
                value: "hunter2".into(),
                values: BTreeMap::new()
            }
        );
    }

    #[test]
    fn several_values_need_every_field() {
        let mut l = with_fields(vec![field("user", "User"), field("token", "Token")]);
        l.secret_inputs
            .insert(input_key("sec_1", Some("user")), TextEdit::new("me"));
        assert_eq!(secret_answer(&l, "sec_1").unwrap_err(), "Fill in Token.");
        l.secret_inputs
            .insert(input_key("sec_1", Some("token")), TextEdit::new("t0k"));
        let AgentRequestAnswer::Secret { values, .. } = secret_answer(&l, "sec_1").unwrap() else {
            panic!("not a secret answer");
        };
        assert_eq!(values["user"], "me");
        assert_eq!(values["token"], "t0k");
        assert_eq!(request_of(&input_key("sec_1", Some("token"))), "sec_1");
    }
}
