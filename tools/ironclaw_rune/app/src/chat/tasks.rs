//! The agent's task list in the transcript, t3code's: one line per run,
//! "Tasks 4/6 · Benchmark Claude + Gemini live", from whichever runtime
//! reported it (Claude's `TodoWrite`, Codex plan updates, ACP plans, the
//! native `builtin.plan_update`). The transcript keeps one plan row per run
//! carrying its newest plan; [`flow::render_tasks`] draws the line and opens
//! it to every step ([`entry_row`]).

use ironclaw_host_api::agent_plan::{AgentPlan, PlanEntry, PlanEntryStatus};
use rune::{El, icon, row, text};

use super::{flow, glyphs};
use crate::icons;
use crate::state::State;

/// The line's words: "Tasks 4/6 · Writing the tests". The current step is
/// the one in progress, else the first pending one.
pub fn label(plan: &AgentPlan) -> String {
    let (done, total) = plan.progress();
    let current = match plan.current() {
        Some(entry) => Some(entry.active_form.as_deref().unwrap_or(&entry.content)),
        None => plan
            .entries
            .iter()
            .find(|e| e.status == PlanEntryStatus::Pending)
            .map(|e| e.content.as_str()),
    };
    match current {
        Some(step) => format!("Tasks {done}/{total} · {step}"),
        None => format!("Tasks {done}/{total}"),
    }
}

/// One step of an opened task list: done steps checked and struck through,
/// the one in progress highlighted, pending ones under a faint circle.
pub fn entry_row(s: &State, ix: usize, entry: &PlanEntry) -> El {
    let p = &s.palette;
    let (glyph, color, ink) = match entry.status {
        PlanEntryStatus::Completed => (&icons::CIRCLE_CHECK, p.success, p.text_muted),
        PlanEntryStatus::InProgress => (&glyphs::CIRCLE_DASHED, p.accent, p.text),
        PlanEntryStatus::Pending => (&glyphs::CIRCLE, p.text_faint, p.text_muted),
    };
    let current = entry.status == PlanEntryStatus::InProgress;
    let weight = if current { 500. } else { 400. };
    let mut label = text(entry.content.clone())
        .font(flow::type_at(s, 12., 18., weight))
        .color(ink)
        .truncate()
        .min_w(0.)
        .grow(1.);
    if entry.status == PlanEntryStatus::Completed {
        label = label.strike(0, entry.content.len(), None);
    }
    let mut line = row()
        .key(format!("plan-entry-{ix}"))
        .gap(8.)
        .center_y()
        .px(4.)
        .radius(6.)
        .child(icon(glyph, 12.).color(color))
        .child(label);
    if current {
        line = line.fill(p.accent_wash);
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(statuses: &[PlanEntryStatus]) -> AgentPlan {
        AgentPlan::new(
            statuses.iter().enumerate().map(|(i, s)| {
                PlanEntry::new(format!("step {i}"), *s)
                    .with_active_form(Some(format!("doing step {i}")))
            }),
            None,
            chrono::Utc::now(),
        )
    }

    #[test]
    fn the_label_counts_and_names_the_current_step() {
        use PlanEntryStatus::*;
        assert_eq!(
            label(&plan(&[Completed, InProgress, Pending])),
            "Tasks 1/3 · doing step 1"
        );
        // Nothing in progress: the first pending step, by its content.
        assert_eq!(
            label(&plan(&[Completed, Completed, Pending])),
            "Tasks 2/3 · step 2"
        );
        assert_eq!(label(&plan(&[Completed, Completed])), "Tasks 2/2");
    }
}
