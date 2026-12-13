//! What a stream that connects later is told: the running turn as it
//! stands, or how the thread's latest turn ended.

use ironclaw_host_api::agent_plan::AgentPlan;
use ironclaw_host_api::ids::ThreadId;

use super::{CliBridge, GateView, QuestionView, ToolView};

/// How a thread's latest CLI turn ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnEnd {
    pub run_id: String,
    /// A `TurnEndStatus` wire string (`completed`, `failed`, ...).
    pub status: &'static str,
    /// Why it failed, as the runtime said it (redacted).
    pub error: Option<String>,
}

/// A thread's running CLI turn, for a stream that connects mid-turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveSnapshot {
    pub run_id: String,
    /// Every segment so far, oldest first.
    pub segments: Vec<SegmentView>,
    pub tools: Vec<ToolView>,
    pub gates: Vec<GateView>,
    /// Output tails by tool invocation (redacted).
    pub outputs: Vec<OutputView>,
    /// The turn's diff so far (redacted), and whether it was cut.
    pub diff: Option<(String, bool)>,
    /// A review's findings, once it finished.
    pub review: Option<String>,
    /// The turn's latest plan and its update number.
    pub plan: Option<(u64, AgentPlan)>,
    pub questions: Vec<QuestionView>,
}

/// The output tail of one tool row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputView {
    pub invocation: String,
    pub tail: String,
    pub truncated: bool,
}

/// What the model wrote between two tool calls.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SegmentView {
    pub segment: u32,
    pub thinking: String,
    pub text: String,
}

impl CliBridge {
    pub fn snapshot(&self, thread: &ThreadId) -> Option<LiveSnapshot> {
        let live = self.live.lock().ok()?;
        let turn = live.get(thread)?;
        let mut segments = turn.past.clone();
        segments.push(SegmentView {
            segment: turn.segment,
            thinking: turn.thinking.body.clone(),
            text: turn.text.body.clone(),
        });
        let plan = self.plan_of(thread).map(|(seq, _, plan)| (seq, plan));
        Some(LiveSnapshot {
            run_id: turn.run_id.clone(),
            segments,
            tools: turn.tools.iter().map(|(_, t)| t.clone()).collect(),
            gates: turn.gates.iter().map(|g| g.view.clone()).collect(),
            outputs: turn
                .outputs
                .iter()
                .map(|(invocation, d)| OutputView {
                    invocation: invocation.clone(),
                    tail: ironclaw_safety::sanitize_display_text(&d.body),
                    truncated: d.truncated,
                })
                .collect(),
            diff: (!turn.diff.body.is_empty()).then(|| {
                (
                    ironclaw_safety::sanitize_display_text(&turn.diff.body),
                    turn.diff.truncated,
                )
            }),
            review: turn.review.clone(),
            plan,
            questions: turn.questions.iter().map(|q| q.view.clone()).collect(),
        })
    }

    /// How the thread's latest turn ended, when none runs now.
    pub fn last_end(&self, thread: &ThreadId) -> Option<TurnEnd> {
        self.ended.lock().ok()?.get(thread).cloned()
    }
}
