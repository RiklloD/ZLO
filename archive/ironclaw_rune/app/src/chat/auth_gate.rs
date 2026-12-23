//! A sign-in gate's actions, by what the challenge asks for: "Sign in"
//! opens the authorization link in the browser; a paste field sends a token
//! through the gateway's product-auth route; a pairing or device-link code
//! shows with its instructions. Every sign-in card has "Not now", which declines
//! the gate (the gateway denies the sign-in and the run goes on without it).
//!
//! A pasted token lives in the secure field until it is sent, then in one
//! request body; it is never logged, kept, or drawn.

use rune::{El, TextEdit, Tx, col, el, row, text};
use rune_kit::{Kit, TextInput};
use zlo_client::GateDecision;
use zlo_client::auth_calls::{PastedSecret, TokenGate};
use zlo_client::transcript::{AuthCard, AuthChallenge, GateState, Row};

use super::cards::{self, Plate, Weight};
use super::{ChatState, actions, chat_for, flow, set_error};
use crate::jobs;
use crate::state::State;

/// The paste field under a manual-token sign-in card (one at a time).
pub(crate) struct TokenEditor {
    /// The run whose gate this is: the gateway reuses a gate ref across
    /// parks and runs, so the ref alone does not name the card.
    pub(crate) run_id: String,
    pub(crate) gate_ref: String,
    /// The park the field was opened on (`Transcript::gate_park`): the same
    /// run can park again on the same ref, and that card is a new one.
    pub(crate) park: u64,
    pub(crate) input: TextEdit,
}

impl TokenEditor {
    /// Whether the card this field was typed into is still the open one:
    /// same run, same ref, same park.
    pub(crate) fn is_current(&self, t: &zlo_client::transcript::Transcript) -> bool {
        t.gate_park(&self.run_id, &self.gate_ref) == Some(self.park)
    }
}

/// What the card's actions need from its row.
pub(crate) struct AuthGate<'a> {
    pub(crate) key: &'a str,
    pub(crate) run_id: &'a str,
    pub(crate) gate_ref: &'a str,
    pub(crate) card: Option<&'a AuthCard>,
}

/// How long a sign-in pressed in Mission Control waits for its thread to
/// have the link; later, the card in the thread is pressed instead.
const PRESSED_FOR: std::time::Duration = std::time::Duration::from_secs(20);

/// The page of the sign-in the person just pressed, here or in Mission
/// Control, once `thread`'s card has one that still works. Given once.
pub(crate) fn pressed_page(s: &mut State, thread: &str) -> Option<String> {
    let (wanted, since) = s.mission.signing_in.as_ref()?;
    if since.elapsed() > PRESSED_FOR {
        s.mission.signing_in = None;
        return None;
    }
    let wanted = wanted.clone();
    let now = chrono::Utc::now().timestamp_millis();
    let url = chat_for(s, thread)?.rows.iter().find_map(|row| {
        let Row::Gate {
            run_id,
            gate_ref,
            state: GateState::Open,
            auth: Some(auth),
            ..
        } = &**row
        else {
            return None;
        };
        // Mission Control has only the run once the first link ran out.
        let asked = *gate_ref == wanted || *run_id == wanted;
        match &auth.challenge {
            AuthChallenge::OAuth { url: Some(url) } if asked && auth.works_at(now) => {
                Some(url.clone())
            }
            _ => None,
        }
    })?;
    s.mission.signing_in = None;
    Some(url)
}

/// "Sign in" was pressed for `asked` (a gate, or its run): its page opens.
/// A link that ran out while the card stood there is asked for anew first.
pub(crate) fn sign_in(s: &mut State, thread: &str, asked: String) {
    s.mission.signing_in = Some((asked, std::time::Instant::now()));
    go_on(s, thread);
    if s.mission.signing_in.is_some() && chat_for(s, thread).is_some() {
        super::resubscribe(s, thread);
    }
}

/// Open the page of the sign-in just pressed, if `thread` has it by now.
pub(crate) fn go_on(s: &mut State, thread: &str) {
    if let Some(url) = pressed_page(s, thread)
        && !s.fixture
        && let Err(e) = crate::system::open(&url)
    {
        tracing::warn!(error = %e, "couldn't open the sign-in page");
    }
}

static EMPTY_SECRET: std::sync::LazyLock<TextEdit> =
    std::sync::LazyLock::new(|| TextEdit::new("").secure());

/// The open sign-in card's actions: its challenge's own, then Cancel.
pub(crate) fn render_actions(s: &State, chat: &ChatState, g: &AuthGate<'_>, k: &Kit) -> El {
    let note = |words: String| cards::about(s, words);
    let mut out = col().gap(12.).w_full();
    let mut buttons = cards::plates();
    match g.card.map(|c| &c.challenge) {
        Some(AuthChallenge::OAuth { url: Some(_) }) => {
            let (thread, gate) = (chat.thread_id.clone(), g.gate_ref.to_string());
            buttons = buttons.child(
                Plate::new("Sign in", Weight::Lit)
                    .build(s)
                    .key(format!("{}-signin", g.key))
                    .on_press(move |s: &mut State| sign_in(s, &thread, gate.clone())),
            );
            out = out.child(note(
                "Opens in your browser. This card clears once you finish there.".into(),
            ));
        }
        Some(AuthChallenge::OAuth { url: None }) => {
            out = out.child(note(
                "This install can't offer a sign-in link. Set the extension up in Settings, or cancel."
                    .into(),
            ));
        }
        Some(AuthChallenge::ManualToken {
            placeholder,
            submit_label,
        }) => match g.card.and_then(|c| c.provider.as_deref()) {
            Some(provider) => {
                out = out.child(token_field(
                    s,
                    chat,
                    g,
                    provider,
                    placeholder.as_deref(),
                    submit_label.as_deref(),
                    k,
                ));
            }
            None => {
                out = out.child(note(
                    "This sign-in doesn't say where the token goes. Set the extension up in Settings, or cancel."
                        .into(),
                ));
            }
        },
        Some(AuthChallenge::Pairing {
            code,
            instructions,
            deep_link,
        }) => {
            out = out
                .child(note(instructions.clone()))
                .child(code_line(s, g.key, code));
            if let Some(link) = deep_link {
                buttons = buttons.child(open_link(s, g.key, "pair", "Open link", link));
            }
        }
        Some(AuthChallenge::DeviceLink {
            instructions,
            code,
            in_browser,
        }) => {
            out = out.child(note(instructions.clone()));
            if let Some(code) = code {
                out = out.child(code_line(s, g.key, code));
            }
            // The code to scan (or the value to type) shows on the WebUI's
            // card for this same gate; this app never holds the payload.
            if *in_browser {
                buttons = buttons.child(show_in_browser(s, g.key, &chat.thread_id));
            }
        }
        Some(AuthChallenge::Other) | None => {
            out = out.child(note(
                "Finish this sign-in from the browser (sidebar, Open in browser).".into(),
            ));
        }
    }
    let (thread, run, gate) = (
        chat.thread_id.clone(),
        g.run_id.to_string(),
        g.gate_ref.to_string(),
    );
    buttons = buttons.child(
        Plate::new("Not now", Weight::Plain)
            .build(s)
            .key(format!("{}-cancel", g.key))
            .help("The agent goes on without this sign-in")
            .on_press(move |s: &mut State, tx: &mut rune::Tx| {
                cancel(s, &thread, run.clone(), gate.clone(), tx)
            }),
    );
    out.child(buttons)
}

/// A button that hands an http(s) link (already checked by the client) to
/// the browser.
fn open_link(s: &State, key: &str, suffix: &str, label: &str, url: &str) -> El {
    let url = url.to_string();
    Plate::new(label, Weight::Lit)
        .build(s)
        .key(format!("{key}-{suffix}"))
        .on_press(move |_: &mut State| {
            if let Err(e) = crate::system::open(&url) {
                tracing::warn!(error = %e, "couldn't open the sign-in link");
            }
        })
}

/// Open this thread in the WebUI, whose card for the gate draws the code.
fn show_in_browser(s: &State, key: &str, thread: &str) -> El {
    let thread = thread.to_string();
    Plate::new("Show the code in the browser", Weight::Lit)
        .build(s)
        .key(format!("{key}-browser"))
        .on_press(move |s: &mut State, tx: &mut rune::Tx| {
            let Some(backend) = &s.rt.backend else {
                return;
            };
            let url = backend.client().web_thread_url(&thread);
            if let Err(e) = tx.open_url(&url) {
                tracing::warn!(error = %e, "couldn't open the thread in the web UI");
            }
        })
}

/// A code to carry to the other side, selectable and in the mono face.
fn code_line(s: &State, key: &str, code: &str) -> El {
    let p = &s.palette;
    el().key(format!("{key}-code")).child(
        text(code.to_string())
            .font(flow::type_at(s, 14., 20., 500.).mono())
            .color(p.text)
            .selectable(true),
    )
}

/// The secure paste field and its send button.
fn token_field(
    s: &State,
    chat: &ChatState,
    g: &AuthGate<'_>,
    provider: &str,
    placeholder: Option<&str>,
    submit_label: Option<&str>,
    k: &Kit,
) -> El {
    let edit = chat
        .auth_token
        .as_ref()
        .filter(|e| e.run_id == g.run_id && e.gate_ref == g.gate_ref)
        .filter(|e| e.is_current(&chat.transcript))
        .map_or(&*EMPTY_SECRET, |e| &e.input);
    let target = TokenGate {
        thread_id: chat.thread_id.clone(),
        run_id: g.run_id.to_string(),
        gate_ref: g.gate_ref.to_string(),
        provider: provider.to_string(),
        account_label: g.card.and_then(|c| c.account_label.clone()),
    };
    let (edit_thread, edit_run, edit_gate) = (
        chat.thread_id.clone(),
        g.run_id.to_string(),
        g.gate_ref.to_string(),
    );
    let enter = target.clone();
    let press = target;
    row()
        .key(format!("{}-token", g.key))
        .gap(8.)
        .center_y()
        .w_full()
        .child(
            el().grow(1.).min_w(0.).child(
                TextInput::new(edit)
                    .placeholder(placeholder.unwrap_or("Paste the token or key"))
                    .width(None)
                    .height(34.)
                    .on_edit(move |s: &mut State| {
                        token_edit(s, &edit_thread, &edit_run, &edit_gate)
                    })
                    .on_submit(move |s: &mut State, tx: &mut Tx| submit(s, enter.clone(), tx))
                    .build(k),
            ),
        )
        .child(
            Plate::new(submit_label.unwrap_or("Connect"), Weight::Lit)
                .build(s)
                .key(format!("{}-token-send", g.key))
                .on_press(move |s: &mut State, tx: &mut rune::Tx| submit(s, press.clone(), tx)),
        )
}

/// The paste field for `gate_ref`, opened on first keystroke.
fn token_edit<'a>(s: &'a mut State, thread: &str, run: &str, gate_ref: &str) -> &'a mut TextEdit {
    let Some(c) = chat_for(s, thread) else {
        return super::orphan_edit();
    };
    // A closed card takes no typing.
    let Some(park) = c.transcript.gate_park(run, gate_ref) else {
        return super::orphan_edit();
    };
    if c.auth_token
        .as_ref()
        .is_none_or(|e| e.run_id != run || e.gate_ref != gate_ref || e.park != park)
    {
        let mut input = TextEdit::new("").secure();
        input.focused = true;
        c.auth_token = Some(TokenEditor {
            run_id: run.to_string(),
            gate_ref: gate_ref.to_string(),
            park,
            input,
        });
    }
    match c.auth_token.as_mut() {
        Some(editor) => &mut editor.input,
        None => super::orphan_edit(),
    }
}

/// Take the pasted text out of the field and send it. An empty field does
/// nothing; a failure gives the card back and says why (never the token).
pub(crate) fn submit(s: &mut State, gate: TokenGate, tx: &mut Tx) {
    let thread = gate.thread_id.clone();
    let Some(c) = chat_for(s, &thread) else {
        return;
    };
    let Some(mut editor) = c
        .auth_token
        .take_if(|e| e.run_id == gate.run_id && e.gate_ref == gate.gate_ref)
    else {
        return;
    };
    // Only the park the text was typed into, still waiting, gets it: a card
    // the run moved past (resumed, parked elsewhere, or parked again on the
    // same ref) drops what was typed.
    if !editor.is_current(&c.transcript) {
        drop(editor);
        set_error(s, &thread, "That sign-in already closed; nothing was sent.");
        return;
    }
    // Moved out of the field, not copied; the field's drop wipes the rest.
    let Some(secret) = PastedSecret::take(&mut editor.input.text) else {
        c.auth_token = Some(editor);
        return;
    };
    drop(editor);
    c.transcript
        .mark_gate_resolving(&gate.gate_ref, GateDecision::Approve { always: false });
    super::refresh_rows(s, &thread, tx);
    let gate_ref = gate.gate_ref.clone();
    jobs::run(
        s,
        "chat",
        move |c| async move { c.submit_auth_token(&gate, secret).await },
        move |s, result, tx| {
            if let Err(e) = result
                && let Some(c) = chat_for(s, &thread)
            {
                tx.animated();
                c.transcript.clear_gate_resolving(&gate_ref);
                set_error(s, &thread, e.to_string());
                super::refresh_rows(s, &thread, tx);
            }
        },
    );
}

/// Cancel: decline the sign-in through the ordinary gate path, and drop
/// anything typed into its field.
fn cancel(s: &mut State, thread: &str, run: String, gate_ref: String, tx: &mut Tx) {
    if let Some(c) = chat_for(s, thread)
        && c.auth_token
            .as_ref()
            .is_some_and(|e| e.run_id == run && e.gate_ref == gate_ref)
    {
        c.auth_token = None;
    }
    actions::resolve_gate(s, thread, run, gate_ref, GateDecision::Decline, tx);
}
