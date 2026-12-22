//! "No, do X instead": rejecting an approval with a reason. The card's
//! "Decline and say why" opens a line under its answers; Enter sends the decline
//! with the text, Esc closes the field and the card keeps asking. Plain Decline
//! stays one click on the card. The backend bounds the text and hands it to the
//! agent as the rejected call's result, so the agent adapts instead of
//! stopping; it never turns the decline into an approval.

use rune::{El, KeyEvent, TextEdit, Tx};
use zlo_client::GateDecision;

use super::cards::{self, Plate, Weight};
use super::{ChatState, actions, chat_for, orphan_edit, set_error};
use crate::jobs;
use crate::state::State;

/// The open feedback field: which gate it answers and the text so far.
pub(crate) struct RejectEditor {
    pub(crate) gate_ref: String,
    run: String,
    pub(crate) input: TextEdit,
}

#[cfg(test)]
impl RejectEditor {
    /// An open, empty field under `gate_ref`'s card.
    pub(crate) fn new(gate_ref: String, run: String) -> Self {
        Self {
            gate_ref,
            run,
            input: TextEdit::new(""),
        }
    }
}

/// Open the feedback field under `gate_ref`'s card (one at a time).
pub(crate) fn start_reject(s: &mut State, thread: &str, run: String, gate_ref: String) {
    let Some(c) = chat_for(s, thread) else { return };
    let mut input = TextEdit::new("");
    input.focused = true;
    c.reject = Some(RejectEditor {
        gate_ref,
        run,
        input,
    });
}

fn cancel_reject(s: &mut State, thread: &str) {
    if let Some(c) = chat_for(s, thread) {
        c.reject = None;
    }
}

/// Send the decline with the field's text; an empty field is a plain
/// decline. A failure gives the card its buttons back and says why.
fn submit_reject(s: &mut State, thread: &str, tx: &mut Tx) {
    let Some(c) = chat_for(s, thread) else { return };
    let Some(editor) = c.reject.take() else {
        return;
    };
    let feedback = editor.input.text.trim().to_string();
    let RejectEditor { gate_ref, run, .. } = editor;
    if feedback.is_empty() {
        actions::resolve_gate(s, thread, run, gate_ref, GateDecision::Decline, tx);
        return;
    }
    c.transcript
        .mark_gate_resolving(&gate_ref, GateDecision::Decline);
    super::refresh_rows(s, thread, tx);
    let thread_id = thread.to_string();
    let req = thread_id.clone();
    let gate = gate_ref.clone();
    jobs::run(
        s,
        "chat",
        move |c| async move {
            c.resolve_gate_with_feedback(&req, &run, &gate, &feedback)
                .await
        },
        move |s, result, tx| {
            if let Err(e) = result
                && let Some(c) = chat_for(s, &thread_id)
            {
                // The person's reject failed: the card comes back with motion.
                tx.animated();
                c.transcript.clear_gate_resolving(&gate_ref);
                set_error(s, &thread_id, e.to_string());
                super::refresh_rows(s, &thread_id, tx);
            }
        },
    );
}

fn reject_edit<'a>(s: &'a mut State, thread: &str) -> &'a mut TextEdit {
    match chat_for(s, thread).and_then(|c| c.reject.as_mut()) {
        Some(editor) => &mut editor.input,
        None => orphan_edit(),
    }
}

/// The card's "Decline and say why".
pub(super) fn reject_button(
    s: &State,
    chat: &ChatState,
    key: &str,
    run_id: &str,
    gate_ref: &str,
) -> El {
    let (run, gate, thread) = (
        run_id.to_string(),
        gate_ref.to_string(),
        chat.thread_id.clone(),
    );
    Plate::new("Decline and say why", Weight::Quiet)
        .build(s)
        .key(format!("{key}-reject"))
        .on_press(move |s: &mut State| start_reject(s, &thread, run.clone(), gate.clone()))
}

/// The line under the card's answers, while it is open for `gate_ref`.
pub(super) fn render_reject_editor(s: &State, chat: &ChatState, gate_ref: &str) -> Option<El> {
    let editor = chat.reject.as_ref().filter(|e| e.gate_ref == gate_ref)?;
    let thread = || chat.thread_id.clone();
    let (edit_thread, key_thread, enter_thread, send_thread) =
        (thread(), thread(), thread(), thread());
    let field = cards::writing(s, &editor.input, "What should it do instead?")
        .key(format!("{gate_ref}-reject-input"))
        .label("What should it do instead?")
        .on_edit(rune::edit_access(move |s: &mut State| {
            reject_edit(s, &edit_thread)
        }))
        // Esc closes the field before the input sees it.
        .on_key(move |s: &mut State, ev: &KeyEvent, _tx: &mut Tx| {
            if ev.key == rune::Key::Escape {
                cancel_reject(s, &key_thread);
                return true;
            }
            false
        })
        .on_submit(move |s: &mut State, tx: &mut Tx| submit_reject(s, &enter_thread, tx));
    let send = (!editor.input.text.trim().is_empty())
        .then_some(move |s: &mut State, tx: &mut Tx| submit_reject(s, &send_thread, tx));
    Some(
        cards::line(s, &format!("{gate_ref}-reject"), field, send)
            .key(format!("{gate_ref}-reject-editor"))
            .transition(super::flow::rise(4.)),
    )
}
