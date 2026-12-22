//! What the fixture scenes show once they are driven by hand: each
//! profile's settled history (a core opens a real, searchable ledger, never
//! a blank panel) and the Research scenes the walkthrough stops on.

use zlo_client::mission::{MissionLedgerPage, MissionLedgerRow};

use super::fixtures::{self, NOW};
use crate::state::State;

const MINUTE: i64 = 60_000;
const HOUR: i64 = 60 * MINUTE;

/// A profile's settled work, newest first.
pub fn ledger_rows_for(profile_id: &str) -> Vec<MissionLedgerRow> {
    // (title, goal, outcome, hours ago, tasks)
    let rows: &[(&str, Option<&str>, &str, i64, u32)] = match profile_id {
        "zlo" => return fixtures::ledger_rows(profile_id),
        "mobile" => &[
            (
                "Ship Android 0.6",
                Some("Move a thread between computers"),
                "0.6.0 is released. Threads move between computers and keep their place.",
                20,
                5,
            ),
            (
                "Fix the pairing code screen",
                None,
                "The code no longer clips on small phones. Checked on three screen sizes.",
                52,
                2,
            ),
        ],
        "club" => &[
            (
                "Book the room for the spring meetup",
                None,
                "Room 2.14 is booked for 14 March, 18:00 to 21:00. The confirmation is in the shared folder.",
                6,
                1,
            ),
            (
                "Draft the sponsor emails",
                Some("One email per sponsor, ready to send"),
                "12 emails are drafted, one per sponsor, each with last year's numbers.",
                30,
                3,
            ),
        ],
        "research" => &[
            (
                "Collect the 2025 meter readings",
                Some("One clean file per month"),
                "12 monthly files are in data/2025. March has 41 missing hours, listed in the notes.",
                4,
                4,
            ),
            (
                "Compare three forecast models",
                None,
                "The gradient model wins on 9 of 12 months. The table is in results/models.md.",
                28,
                3,
            ),
            (
                "Read the load forecasting survey",
                None,
                "Summarised in 600 words. Four papers are worth reading in full.",
                75,
                1,
            ),
        ],
        "thesis" => &[
            (
                "Outline chapter 3",
                None,
                "The outline has 11 sections and the three figures placed.",
                26,
                2,
            ),
            (
                "Fix the bibliography",
                Some("Every citation resolves"),
                "All 84 citations resolve. Six duplicates are merged.",
                98,
                2,
            ),
        ],
        "homelab" => &[(
            "Move backups to the new disk",
            None,
            "Backups run nightly to the new disk. The first full copy took 3 h 10 m.",
            47,
            2,
        )],
        _ => &[],
    };
    rows.iter()
        .enumerate()
        .map(
            |(n, (title, goal, outcome, hours, tasks))| MissionLedgerRow {
                thread_id: format!("{profile_id}-settled-{}", n + 1),
                profile_id: profile_id.into(),
                title: (*title).into(),
                goal_objective: goal.map(str::to_string),
                outcome: Some((*outcome).into()),
                outcome_source: None,
                made: Vec::new(),
                changed: None,
                settled_at: NOW - hours * HOUR,
                last_activity_at: NOW - hours * HOUR - 20 * MINUTE,
                task_count: *tasks,
            },
        )
        .collect()
}

/// The profiles of the demo that have something settled.
const SETTLED: [&str; 7] = [
    "zlo", "mobile", "research", "thesis", "club", "finance", "homelab",
];

/// The fixture gateway's answer to a ledger query: the rows of the profile
/// (or of all of them) whose title, goal or outcome holds every word asked
/// for.
pub fn ledger_page(profile_id: Option<&str>, query: &str) -> MissionLedgerPage {
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    let whose = match profile_id {
        Some(only) => vec![only],
        None => SETTLED.to_vec(),
    };
    let mut rows: Vec<MissionLedgerRow> = whose
        .into_iter()
        .flat_map(ledger_rows_for)
        .filter(|row| {
            let text = format!(
                "{} {} {}",
                row.title,
                row.goal_objective.as_deref().unwrap_or(""),
                row.outcome.as_deref().unwrap_or("")
            )
            .to_lowercase();
            words.iter().all(|w| text.contains(w))
        })
        .collect();
    rows.sort_by_key(|r| std::cmp::Reverse(r.settled_at));
    MissionLedgerPage {
        total_count: rows.len() as u64,
        next_cursor: None,
        rows,
    }
}

/// `mission-research`: Research fills the stage, the tightest cluster of
/// the working day: two long task names one under the other.
pub fn research(s: &mut State) {
    fixtures::focused_on(s, "research");
}

/// `mission-research-sheet`: its running backtest opened beside it.
pub fn research_sheet(s: &mut State) {
    fixtures::focused_on(s, "research");
    fixtures::sheet_on(
        s,
        super::NodeId::Task("res-backtest".into()),
        vec![fixtures::said(
            "msg:1",
            "Backtest the forecast over the last 12 months and report the error per month.",
        )],
    );
}

/// `mission-afar`: the pointer on a moon of the whole garden, which says
/// what waits there.
pub fn afar(s: &mut State) {
    fixtures::overview(s);
    s.mission.hover = Some(super::NodeId::Project("thesis-ch3".into()));
}

/// `mission-hover`: the pointer resting on a project in ZLO: its card,
/// clear of the names round it.
pub fn hover(s: &mut State) {
    fixtures::focused(s);
    s.mission.hover = Some(super::NodeId::Project("zlo-map".into()));
}
