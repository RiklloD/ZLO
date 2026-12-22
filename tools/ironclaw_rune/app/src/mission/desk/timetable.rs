//! What is scheduled, as one list in the order it happens: every connected
//! computer's schedules and routines, each with when it runs in plain words
//! and how its last run went.

use chrono::{DateTime, Datelike, Local, NaiveDate, TimeZone};
use zlo_client::inbox::InboxStatus;
use zlo_client::product_wire::{
    RebornAutomationInfo, RebornAutomationRecentRunStatus, RebornAutomationSource,
    RebornAutomationState,
};
use zlo_client::schedules::{LastOutcome, ScheduleInfo, ScheduleSpec};

use crate::mission::sky::Sign;
use crate::mission::words;

/// Which of the two kinds of routine a computer keeps.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Schedule,
    Automation,
}

/// How the last run went.
#[derive(Clone, Debug, PartialEq)]
pub struct Last {
    pub said: String,
    pub sign: Sign,
    pub thread: Option<String>,
}

/// One routine, whatever keeps it.
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    /// The computer that runs it.
    pub computer: String,
    pub kind: Kind,
    pub id: String,
    pub name: String,
    /// "Weekdays", "Every 2 hours": how often, without the time.
    pub often: String,
    pub next: Option<i64>,
    pub paused: bool,
    pub last: Option<Last>,
}

/// The part of the list a routine stands in.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Part {
    /// So many days from today, up to a week.
    Day(i64),
    Later,
    /// It runs when something calls it, or says no time.
    Called,
    Paused,
}

fn local(ms: i64) -> Option<DateTime<Local>> {
    Local.timestamp_millis_opt(ms).single()
}

/// Which part `item` belongs to at `now`.
pub fn part(item: &Item, now: i64) -> Part {
    if item.paused {
        return Part::Paused;
    }
    let (Some(next), Some(today)) = (item.next.and_then(local), local(now)) else {
        return Part::Called;
    };
    match (next.date_naive() - today.date_naive()).num_days() {
        days if days <= 0 => Part::Day(0),
        days if days < 7 => Part::Day(days),
        _ => Part::Later,
    }
}

/// What a part is headed with.
pub fn title(part: &Part, now: i64) -> String {
    match part {
        Part::Day(0) => "Today".into(),
        Part::Day(1) => "Tomorrow".into(),
        Part::Day(days) => local(now + days * 86_400_000)
            .map(|d| d.format("%A").to_string())
            .unwrap_or_default(),
        Part::Later => "Later".into(),
        Part::Called => "When called".into(),
        Part::Paused => "Paused".into(),
    }
}

/// What stands before a routine's name: its time, or its day when that is
/// further off.
pub fn at(item: &Item, now: i64) -> String {
    let Some(next) = item.next.and_then(local) else {
        return String::new();
    };
    match part(item, now) {
        Part::Day(_) => next.format("%H:%M").to_string(),
        Part::Later => next.format("%-d %b").to_string(),
        Part::Called | Part::Paused => String::new(),
    }
}

/// "in 1 h 35 min", "tomorrow at 08:00", "on Friday at 09:00".
pub fn until(next: i64, now: i64) -> String {
    if next <= now {
        return "any moment".into();
    }
    if next - now < 12 * 3_600_000 {
        return format!("in {}", words::span(now, next));
    }
    let (Some(then), Some(today)) = (local(next), local(now)) else {
        return format!("in {}", words::span(now, next));
    };
    let time = then.format("%H:%M");
    match (then.date_naive() - today.date_naive()).num_days() {
        0 => format!("today at {time}"),
        1 => format!("tomorrow at {time}"),
        d if d < 7 => format!("on {} at {time}", then.format("%A")),
        _ => format!("on {}", day(then.date_naive(), today.year())),
    }
}

/// "at 07:00", "tomorrow at 07:00", "on Friday at 07:00": a time that stays
/// true while the minutes pass. `None` a week off and later.
pub fn on_the_clock(next: i64, now: i64) -> Option<String> {
    let (then, today) = (local(next)?, local(now)?);
    let time = then.format("%H:%M");
    match (then.date_naive() - today.date_naive()).num_days() {
        0 => Some(format!("at {time}")),
        1 => Some(format!("tomorrow at {time}")),
        d if (2..7).contains(&d) => Some(format!("on {} at {time}", then.format("%A"))),
        _ => None,
    }
}

fn day(date: NaiveDate, this_year: i32) -> String {
    let form = if date.year() == this_year {
        "%-d %B"
    } else {
        "%-d %B %Y"
    };
    date.format(form).to_string()
}

fn weekday(n: u32) -> Option<&'static str> {
    const DAYS: [&str; 7] = [
        "Sundays",
        "Mondays",
        "Tuesdays",
        "Wednesdays",
        "Thursdays",
        "Fridays",
        "Saturdays",
    ];
    DAYS.get(n as usize % 7).copied()
}

/// How often a cron line runs, in words. `None` for one that takes more than
/// a few to say.
pub fn often(cron: &str) -> Option<String> {
    let mut fields: Vec<&str> = cron.split_whitespace().collect();
    // Some lines begin with seconds.
    if fields.len() == 6 {
        fields.remove(0);
    }
    let [minute, hour, date, month, days] = fields[..] else {
        return None;
    };
    let every = |field: &str, one: &str, many: &str| {
        let n: u32 = field.strip_prefix("*/")?.parse().ok()?;
        Some(match n {
            0 | 1 => format!("Every {one}"),
            n => format!("Every {n} {many}"),
        })
    };
    if month != "*" {
        return None;
    }
    if date != "*" {
        return (days == "*" && hour.parse::<u32>().is_ok())
            .then(|| date.parse::<u32>().ok())
            .flatten()
            .map(|_| "Every month".into());
    }
    if days != "*" {
        let one = days.parse::<u32>().ok().and_then(weekday);
        return match days {
            "1-5" | "MON-FRI" => Some("Weekdays".into()),
            "0,6" | "6,0" | "6,7" => Some("Weekends".into()),
            _ => one.map(str::to_string).or(Some("Some days".into())),
        };
    }
    if hour == "*" {
        return match minute {
            "*" => Some("Every minute".into()),
            m if m.parse::<u32>().is_ok() => Some("Every hour".into()),
            m => every(m, "minute", "minutes"),
        };
    }
    if hour.parse::<u32>().is_ok() {
        return Some("Every day".into());
    }
    if hour.contains(',') {
        let n = hour.split(',').count();
        return Some(format!("{n} times a day"));
    }
    every(hour, "hour", "hours")
}

/// How often a schedule runs, from its spec, else as its computer says it.
fn cadence(sch: &ScheduleInfo) -> String {
    let said = match sch.spec() {
        Some(ScheduleSpec::Interval { every_ms }) => {
            let minutes = (every_ms / 60_000).max(1);
            Some(match (minutes % 60, minutes) {
                (0, 60) => "Every hour".to_string(),
                (0, m) if m % 1440 == 0 && m > 1440 => format!("Every {} days", m / 1440),
                (0, 1440) => "Every day".into(),
                (0, m) => format!("Every {} hours", m / 60),
                (_, 1) => "Every minute".into(),
                (_, m) => format!("Every {m} minutes"),
            })
        }
        Some(ScheduleSpec::FixedTime { weekdays, .. }) => {
            let mut days = weekdays.clone();
            days.sort_unstable();
            days.dedup();
            Some(match days.as_slice() {
                [] | [0, 1, 2, 3, 4, 5, 6] => "Every day".to_string(),
                [1, 2, 3, 4, 5] => "Weekdays".into(),
                [0, 6] => "Weekends".into(),
                [one] => weekday(u32::from(*one)).unwrap_or("Weekly").into(),
                some => format!("{} days a week", some.len()),
            })
        }
        Some(ScheduleSpec::Cron { expression, .. }) => often(&expression),
        Some(ScheduleSpec::Webhook) => Some("On each call".into()),
        None => None,
    };
    said.or_else(|| (!sch.describe.is_empty()).then(|| sch.describe.clone()))
        .unwrap_or_else(|| "On its own times".into())
}

/// "1 h ago": past the hour, the minutes say nothing any more.
fn ago(ms: i64, now: i64) -> String {
    let past = now - ms;
    let round = if past > 3_600_000 {
        past - past % 3_600_000
    } else {
        past
    };
    format!("{} ago", words::span(now - round, now))
}

/// A schedule as its computer lists it. `status` is what the thread of its
/// last run is doing now, which says how that went.
pub fn schedule(
    computer: &str,
    sch: &ScheduleInfo,
    status: impl Fn(&str) -> Option<InboxStatus>,
    now: i64,
) -> Item {
    let thread = sch
        .last_run_thread_id
        .clone()
        .or_else(|| sch.last_run_at.map(|_| sch.thread_id.clone()));
    let last = match sch.last_outcome() {
        LastOutcome::Never => None,
        LastOutcome::Failed(_) => Some((
            match sch.last_run_at {
                Some(at) => format!("Could not start {}", ago(at, now)),
                None => "Could not start".into(),
            },
            Sign::Broken,
        )),
        LastOutcome::Queued(at) => Some(match thread.as_deref().and_then(status) {
            Some(InboxStatus::Working | InboxStatus::Background) => {
                ("Running now".into(), Sign::Working)
            }
            Some(InboxStatus::NeedsInput) => ("Waiting on you".into(), Sign::Asks),
            Some(InboxStatus::Failed | InboxStatus::Interrupted) => {
                (format!("Failed {}", ago(at, now)), Sign::Broken)
            }
            _ => (format!("Ran {}", ago(at, now)), Sign::Still),
        }),
    };
    Item {
        computer: computer.into(),
        kind: Kind::Schedule,
        id: sch.id.clone(),
        name: sch.title.clone(),
        often: cadence(sch),
        next: sch.next_run_at.filter(|_| sch.enabled),
        paused: !sch.enabled,
        last: last.map(|(said, sign)| Last { said, sign, thread }),
    }
}

/// A routine as its computer lists it; `None` for one that is over.
pub fn automation(computer: &str, info: &RebornAutomationInfo, now: i64) -> Option<Item> {
    let paused = match info.state {
        RebornAutomationState::Completed => return None,
        RebornAutomationState::Paused
        | RebornAutomationState::Disabled
        | RebornAutomationState::Inactive => true,
        _ => false,
    };
    let last = info.recent_runs.first().map(|run| {
        let ended = run.completed_at.unwrap_or(run.submitted_at);
        let when = ago(ended.timestamp_millis(), now);
        let (said, sign) = match run.status {
            RebornAutomationRecentRunStatus::Running => ("Running now".to_string(), Sign::Working),
            RebornAutomationRecentRunStatus::Ok => (format!("Went well {when}"), Sign::Still),
            RebornAutomationRecentRunStatus::Error => (format!("Failed {when}"), Sign::Broken),
            RebornAutomationRecentRunStatus::Unknown => (format!("Ran {when}"), Sign::Still),
        };
        Last {
            said,
            sign,
            thread: run.thread_id.as_ref().map(ToString::to_string),
        }
    });
    Some(Item {
        computer: computer.into(),
        kind: Kind::Automation,
        id: info.automation_id.clone(),
        name: info.name.clone(),
        often: match &info.source {
            RebornAutomationSource::Schedule { cron, .. } => {
                often(cron).unwrap_or_else(|| "On its own times".into())
            }
            RebornAutomationSource::Once { .. } => "Once".into(),
        },
        next: info
            .next_run_at
            .filter(|_| !paused)
            .map(|at| at.timestamp_millis()),
        paused,
        last,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cron_line_is_said_in_a_few_words_or_not_at_all() {
        for (cron, said) in [
            ("0 8 * * *", Some("Every day")),
            ("30 7 * * 1-5", Some("Weekdays")),
            ("0 9 * * 1", Some("Mondays")),
            ("0 9 * * 7", Some("Sundays")),
            ("*/15 * * * *", Some("Every 15 minutes")),
            ("0 */2 * * *", Some("Every 2 hours")),
            ("5 * * * *", Some("Every hour")),
            ("0 8,12,18 * * *", Some("3 times a day")),
            ("0 0 9 * * 1", Some("Mondays")),
            ("0 0 1 * *", Some("Every month")),
            ("0 0 1 1 *", None),
            ("nonsense", None),
        ] {
            assert_eq!(often(cron).as_deref(), said, "{cron}");
        }
    }

    #[test]
    fn what_is_next_is_said_by_how_far_off_it_is() {
        let now = Local
            .with_ymd_and_hms(2026, 12, 22, 9, 0, 0)
            .single()
            .expect("a time")
            .timestamp_millis();
        let hour = 3_600_000;
        assert_eq!(until(now - 1, now), "any moment");
        assert_eq!(until(now + hour + 35 * 60_000, now), "in 1 h 35 min");
        assert_eq!(until(now + 23 * hour, now), "tomorrow at 08:00");
        assert_eq!(until(now + 72 * hour, now), "on Friday at 09:00");
        assert_eq!(until(now + 240 * hour, now), "on 1 January 2027");
    }
}
