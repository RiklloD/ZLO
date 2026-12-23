//! Questions that outlived the call that asked them
//! ([`QuestionOutcome::Parked`]). An agent that waits costs: Codex asks its
//! model again every minute whether the answer is there, and no process
//! survives the night, or a restart. So the agent ends its turn, the question
//! stays open in the approval ledger, and the answer is the thread's next
//! message.

use ironclaw_cli_providers::bridge::{CliBridge, QuestionOutcome, QuestionView, question_record};
use ironclaw_host_api::agent_plan::{QuestionAnswer, QuestionForm, QuestionValue};
use ironclaw_host_api::ids::ThreadId;
use ironclaw_orchestrator::cli_approvals::{CliApprovalDecision, CliApprovalRecord};
use ironclaw_orchestrator::engine::Engine;
use ironclaw_orchestrator::model::{ThreadRecord, now_ms};
use ironclaw_orchestrator::store::Store;
use ironclaw_product_contracts::surface::{ProductSurfaceError, ProductSurfaceValidationCode};

/// The questions of `thread` that wait for the person and for nobody else:
/// no live turn has them.
pub(super) async fn waiting(
    store: &Store,
    bridge: &CliBridge,
    thread: &ThreadId,
) -> Vec<QuestionView> {
    let rows = match store.open_questions(thread).await {
        Ok(rows) => rows,
        Err(error) => {
            tracing::debug!(%error, %thread, "open questions not read");
            return Vec::new();
        }
    };
    let live = bridge.snapshot(thread).map(|turn| turn.questions);
    let live = live.unwrap_or_default();
    rows.into_iter()
        .filter(|row| !live.iter().any(|q| q.gate_ref == row.gate_ref))
        .filter_map(view)
        .collect()
}

fn view(row: CliApprovalRecord) -> Option<QuestionView> {
    let (form, _) = question_record(&row)?;
    Some(QuestionView {
        gate_ref: row.gate_ref,
        run_id: row.run_id,
        form,
    })
}

/// Give `thread`'s agent the person's answer (`None`: they skip it) to the
/// parked question at `gate_ref`, as its next message. `false` when no such
/// question is parked.
pub(super) async fn answer(
    engine: &Engine,
    bridge: &CliBridge,
    thread: &ThreadRecord,
    gate_ref: &str,
    answer: Option<QuestionAnswer>,
) -> Result<bool, ProductSurfaceError> {
    let id = &thread.thread_id;
    let parked = waiting(engine.store(), bridge, id).await;
    let Some(question) = parked.into_iter().find(|q| q.gate_ref == gate_ref) else {
        return Ok(false);
    };
    if let Some(answer) = &answer {
        question.form.check_answer(answer).map_err(|error| {
            tracing::debug!(%error, "parked question answer refused");
            ProductSurfaceError::validation("answer", ProductSurfaceValidationCode::InvalidValue)
        })?;
    }
    let said = in_words(&question.form, answer.as_ref());
    // Sent before the record is closed, under the question's own name: a
    // press that arrives twice, or again after a failure, is one message.
    engine
        .user_turn_once(thread, &said, Some(gate_ref))
        .await
        .map_err(ProductSurfaceError::internal_from)?;
    let outcome = answer.map_or(QuestionOutcome::Declined, QuestionOutcome::Answered);
    close(engine.store(), bridge, id, question, &outcome).await;
    Ok(true)
}

/// The person wrote to the agent instead of using the form, or put its work
/// away: whatever it still asks is over.
pub(super) async fn over(
    store: &Store,
    bridge: &CliBridge,
    thread: &ThreadId,
    outcome: &QuestionOutcome,
) {
    for question in waiting(store, bridge, thread).await {
        close(store, bridge, thread, question, outcome).await;
    }
}

async fn close(
    store: &Store,
    bridge: &CliBridge,
    thread: &ThreadId,
    question: QuestionView,
    outcome: &QuestionOutcome,
) {
    let decision = match outcome {
        QuestionOutcome::Answered(_) => CliApprovalDecision::Allowed,
        _ => CliApprovalDecision::Declined,
    };
    let reason = serde_json::to_string(outcome).ok(); // silent-ok: plain strings and numbers
    let closed = store
        .cli_approval_closed(&question.gate_ref, decision, reason.as_deref(), now_ms())
        .await;
    if let Err(error) = closed {
        tracing::debug!(%error, %thread, "a parked question was not closed");
    }
    bridge.question_closed(thread, question);
}

/// What the agent, and whoever reads the thread later, is told: each
/// question and the person's answer.
fn in_words(form: &QuestionForm, answer: Option<&QuestionAnswer>) -> String {
    let given = |id: &str| answer.and_then(|a| a.values.get(id));
    let lines = form.fields.iter().map(|field| {
        let said = given(&field.id).map(QuestionValue::in_words);
        let said = said.unwrap_or_else(|| "No answer: decide as you think best.".into());
        format!("{}\n{said}", field.label.trim())
    });
    lines.collect::<Vec<_>>().join("\n\n")
}
