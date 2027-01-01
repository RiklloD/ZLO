//! Keeps what the person decides when an agent asks (`orch_decisions`),
//! wherever they answer: the garden, the thread's form, the phone.

use ironclaw_cli_providers::bridge::CliBridge;
use ironclaw_host_api::agent_plan::{QuestionForm, QuestionValue};
use ironclaw_host_api::ids::ThreadId;
use ironclaw_host_api::turn::TurnRunId;
use ironclaw_orchestrator::decisions::DecisionRecord;
use ironclaw_orchestrator::error::OrchestratorError;
use ironclaw_orchestrator::model::now_ms;
use ironclaw_orchestrator::store::Store;
use ironclaw_product_contracts::inbound_requests::ProductResolveGateRequest;

use super::mission::MissionGateSources;
use super::nova_tools::care::HER_ACTION;

/// A question or an answer longer than this is no decision but a text.
const WORDS_MAX: usize = 300;

/// What a gate's answer decides, read while the question still waits.
#[derive(Default)]
pub(super) struct Deciding {
    gate_ref: String,
    decided: Vec<DecisionRecord>,
}

impl Deciding {
    /// Nothing for an approval, a dismissal, or a question that is gone.
    pub(super) async fn of(
        store: &Store,
        bridge: Option<&CliBridge>,
        gates: &MissionGateSources,
        input: &serde_json::Value,
    ) -> Self {
        let read = async {
            let body: ProductResolveGateRequest = serde_json::from_value(input.clone()).ok()?; // silent-ok: the command itself refuses it
            let answer = body.answer.as_ref()?;
            // What Nova answers for them is no word of theirs.
            if is_hers(body.client_action_id.as_deref()) {
                return None;
            }
            let thread = ThreadId::new(body.thread_id.as_deref()?).ok()?;
            let gate_ref = body.gate_ref.clone()?;
            let run = body.run_id.as_deref()?;
            let form = asked(store, bridge, gates, &thread, run, &gate_ref).await?;
            let now = now_ms();
            let decided = form.fields.iter().filter_map(|field| {
                Some(DecisionRecord {
                    id: 0,
                    thread_id: thread.clone(),
                    question: kept(&field.label)?,
                    answer: kept(&answer.values.get(&field.id).map(QuestionValue::in_words)?)?,
                    decided_at: now,
                })
            });
            Some(Self {
                decided: decided.collect(),
                gate_ref,
            })
        };
        read.await.unwrap_or_default()
    }

    /// The answer went through.
    pub(super) async fn keep(self, store: &Store) -> Result<(), OrchestratorError> {
        for decided in &self.decided {
            store.record_decision(&self.gate_ref, decided).await?;
        }
        Ok(())
    }
}

/// Whether an action is Nova's own on a project left to her.
pub(super) fn is_hers(action: Option<&str>) -> bool {
    action.is_some_and(|id| id.starts_with(HER_ACTION))
}

/// The thread whose gate the person resolves with `input`; `None` when Nova
/// does it for them.
pub(super) fn resolved_by_person(input: &serde_json::Value) -> Option<ThreadId> {
    let body: ProductResolveGateRequest = serde_json::from_value(input.clone()).ok()?; // silent-ok: the command itself refuses it
    if is_hers(body.client_action_id.as_deref()) {
        return None;
    }
    ThreadId::new(body.thread_id.as_deref()?).ok() // silent-ok: as above
}

async fn asked(
    store: &Store,
    bridge: Option<&CliBridge>,
    gates: &MissionGateSources,
    thread: &ThreadId,
    run: &str,
    gate_ref: &str,
) -> Option<QuestionForm> {
    let live = bridge.and_then(|bridge| bridge.snapshot(thread));
    let waiting = live.into_iter().flat_map(|turn| turn.questions);
    if let Some(question) = waiting.into_iter().find(|q| q.gate_ref == gate_ref) {
        return Some(question.form);
    }
    if let Some(bridge) = bridge {
        let parked = super::parked::waiting(store, bridge, thread).await;
        if let Some(question) = parked.into_iter().find(|q| q.gate_ref == gate_ref) {
            return Some(question.form);
        }
    }
    let run = TurnRunId::from_uuid(uuid::Uuid::parse_str(run).ok()?);
    let catalog = gates.external_tools.as_deref()?;
    match crate::native_questions::pending_question(catalog, run).await {
        Ok(found) => found.map(|(_, form)| form),
        Err(error) => {
            tracing::debug!(%error, "the question behind an answer could not be read");
            None
        }
    }
}

/// `said` on one line. Not a long text, and nothing with a secret in it:
/// it is told to every agent that works in the area later.
fn kept(said: &str) -> Option<String> {
    let line = said.split_whitespace().collect::<Vec<_>>().join(" ");
    let clean = ironclaw_safety::sanitize_display_text(&line) == line;
    (clean && !line.is_empty() && line.chars().count() <= WORDS_MAX).then_some(line)
}
