//! How far an agent is, read from the steps it set itself.

use ironclaw_host_api::agent_plan::{AgentPlan, PlanEntryStatus};
use ironclaw_product_contracts::mission::{
    MAX_PLAN_STEP_CHARS, MAX_PLAN_STEPS, WorkPlan, WorkStep,
};

/// `plan` as the map shows it; `None` for one without steps.
pub(crate) fn work_plan(plan: &AgentPlan) -> Option<WorkPlan> {
    let (done, total) = plan.progress();
    if total == 0 {
        return None;
    }
    let under_way = plan
        .entries
        .iter()
        .position(|e| e.status == PlanEntryStatus::InProgress);
    // Where the list is longer than what is shown, what is done goes first.
    let at = under_way.unwrap_or(done);
    let before = at
        .saturating_sub(MAX_PLAN_STEPS / 2)
        .min(total.saturating_sub(MAX_PLAN_STEPS));
    let steps = plan.entries.iter().skip(before).take(MAX_PLAN_STEPS);
    let now = under_way.and_then(|at| plan.entries.get(at));
    Some(WorkPlan {
        done: count(done),
        total: count(total),
        now: now.map(|e| step_words(e.active_form.as_deref().unwrap_or(&e.content))),
        since: now.map(|_| plan.updated_at.timestamp_millis()),
        before: count(before),
        steps: steps
            .map(|e| WorkStep {
                what: step_words(&e.content),
                status: e.status,
            })
            .collect(),
    })
}

fn count(of: usize) -> u32 {
    u32::try_from(of).unwrap_or(u32::MAX)
}

/// One line of at most [`MAX_PLAN_STEP_CHARS`].
fn step_words(raw: &str) -> String {
    let line = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() <= MAX_PLAN_STEP_CHARS {
        return line;
    }
    let mut out: String = line.chars().take(MAX_PLAN_STEP_CHARS - 1).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use ironclaw_host_api::agent_plan::PlanEntry;

    use super::*;

    fn plan(steps: &[(&str, PlanEntryStatus)]) -> AgentPlan {
        let at = chrono::DateTime::from_timestamp_millis(1_700_000_000_000).expect("a time");
        let steps = steps
            .iter()
            .map(|(what, status)| PlanEntry::new(*what, *status));
        AgentPlan::new(steps, None, at)
    }

    #[test]
    fn a_plan_says_how_far_its_work_is() {
        use PlanEntryStatus::{Completed, InProgress, Pending};
        assert_eq!(work_plan(&plan(&[])), None);

        let mut agents = plan(&[
            ("Read", Completed),
            ("Write", InProgress),
            ("Test", Pending),
        ]);
        agents.entries[1].active_form = Some("Writing  the\nparser".into());
        let work = work_plan(&agents).expect("steps");
        assert_eq!((work.done, work.total, work.before), (1, 3, 0));
        assert_eq!(work.now.as_deref(), Some("Writing the parser"));
        assert_eq!(work.since, Some(1_700_000_000_000));
        assert_eq!(work.steps[1].what, "Write");

        // Between two steps nothing is under way.
        let between = work_plan(&plan(&[("Read", Completed), ("Write", Pending)]));
        let between = between.expect("steps");
        assert_eq!((between.now, between.since), (None, None));

        // A long one lists the part it is at, and counts all of it.
        let long: Vec<(&str, PlanEntryStatus)> = (0..60)
            .map(|i| match i {
                0..40 => ("Done", Completed),
                40 => ("This one", InProgress),
                _ => ("Later", Pending),
            })
            .collect();
        let long = work_plan(&plan(&long)).expect("steps");
        assert_eq!((long.done, long.total), (40, 60));
        assert_eq!(long.steps.len(), MAX_PLAN_STEPS);
        assert_eq!(long.before, 28);
        assert_eq!(long.steps[12].what, "This one");
    }
}
