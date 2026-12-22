//! When a schedule runs, in plain words: "Weekdays at 09:00", "Every 2
//! hours". Every list of automations says it the same way.

use zlo_client::schedules::{ScheduleInfo, ScheduleSpec};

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

/// A cron line's fields, without the seconds some begin with.
fn fields(cron: &str) -> Vec<&str> {
    let mut fields: Vec<&str> = cron.split_whitespace().collect();
    if fields.len() == 6 {
        fields.remove(0);
    }
    fields
}

/// How often a cron line runs, in words. `None` for one that takes more than
/// a few to say.
pub fn often(cron: &str) -> Option<String> {
    let [minute, hour, date, month, days] = fields(cron)[..] else {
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
        let named = weekday_named(days);
        return match days {
            "1-5" | "MON-FRI" => Some("Weekdays".into()),
            "0,6" | "6,0" | "6,7" | "SAT,SUN" | "SUN,SAT" => Some("Weekends".into()),
            _ => one
                .or(named)
                .map(str::to_string)
                .or(Some("Some days".into())),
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

fn weekday_named(day: &str) -> Option<&'static str> {
    let at = ["SUN", "MON", "TUE", "WED", "THU", "FRI", "SAT"]
        .iter()
        .position(|d| d.eq_ignore_ascii_case(day))?;
    weekday(at as u32)
}

/// The one time of day a cron line runs at, if it has one.
fn cron_time(cron: &str) -> Option<String> {
    let [minute, hour, ..] = fields(cron)[..] else {
        return None;
    };
    let (minute, hour): (u32, u32) = (minute.parse().ok()?, hour.parse().ok()?);
    (minute < 60 && hour < 24).then(|| format!("{hour:02}:{minute:02}"))
}

/// How often a schedule runs, without the time of day.
pub fn of_spec(spec: &ScheduleSpec) -> Option<String> {
    match spec {
        ScheduleSpec::Interval { every_ms } => {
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
        ScheduleSpec::FixedTime { weekdays, .. } => {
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
        ScheduleSpec::Cron { expression, .. } => often(expression),
        ScheduleSpec::Webhook => Some("On each call".into()),
    }
}

/// "New York time", for a zone the person is not in; `None` in their own.
fn zone(name: Option<&str>, here: Option<&str>) -> Option<String> {
    let plain = |z: &str| match z {
        "Etc/UTC" | "Etc/GMT" | "GMT" | "Etc/UCT" | "UCT" | "Zulu" => "UTC".to_string(),
        z => z.to_string(),
    };
    let name = plain(name?);
    if here.map(plain).as_deref() == Some(name.as_str()) {
        return None;
    }
    if name == "UTC" {
        return Some(name);
    }
    let city = name.rsplit('/').next().unwrap_or(&name);
    Some(format!("{} time", city.replace('_', " ")))
}

/// The time zone this app's computer is set to.
fn here() -> Option<String> {
    iana_time_zone::get_timezone().ok() // silent-ok: an unknown zone is named beside the time
}

fn at_a_time(often: String, time: Option<&str>, away: Option<String>) -> String {
    match (time, away) {
        (Some(time), Some(away)) => format!("{often} at {time}, {away}"),
        (Some(time), None) => format!("{often} at {time}"),
        (None, _) => often,
    }
}

fn spec_in(spec: &ScheduleSpec, here: Option<&str>) -> Option<String> {
    let often = of_spec(spec)?;
    Some(match spec {
        ScheduleSpec::FixedTime {
            time_of_day,
            weekdays,
            timezone,
        } => {
            // With room for the time there is room for the days too.
            let often = match weekdays.as_slice() {
                [_, _, ..] if often.ends_with("days a week") => short_days(weekdays),
                _ => often,
            };
            at_a_time(often, Some(time_of_day), zone(timezone.as_deref(), here))
        }
        ScheduleSpec::Cron {
            expression,
            timezone,
        } => at_a_time(
            often,
            cron_time(expression).as_deref(),
            zone(timezone.as_deref(), here),
        ),
        ScheduleSpec::Interval { .. } | ScheduleSpec::Webhook => often,
    })
}

/// "Mon, Wed and Fri", the week starting on Monday.
fn short_days(days: &[u8]) -> String {
    const SHORT: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    let mut days: Vec<u8> = days.iter().map(|d| (d + 6) % 7).collect();
    days.sort_unstable();
    days.dedup();
    let names: Vec<&str> = days
        .iter()
        .filter_map(|d| SHORT.get(usize::from((d + 1) % 7)).copied())
        .collect();
    match names.as_slice() {
        [] => "Every day".into(),
        [one] => (*one).into(),
        [first @ .., last] => format!("{} and {last}", first.join(", ")),
    }
}

/// When a schedule runs, with its time of day; `said` is how its computer
/// puts one this app has no words for.
pub fn spec(spec: Option<&ScheduleSpec>, said: &str) -> String {
    spec.and_then(|x| spec_in(x, here().as_deref()))
        .or_else(|| {
            let mut letters = said.chars();
            letters
                .next()
                .map(|first| first.to_uppercase().chain(letters).collect())
        })
        .unwrap_or_else(|| "On its own times".into())
}

/// When `schedule` runs: "Weekdays at 09:00".
pub fn schedule(schedule: &ScheduleInfo) -> String {
    spec(schedule.spec().as_ref(), &schedule.describe)
}

/// When a routine kept as a cron line runs.
pub fn cron(line: &str, timezone: &str) -> String {
    spec(
        Some(&ScheduleSpec::Cron {
            expression: line.to_string(),
            timezone: Some(timezone.to_string()),
        }),
        &format!("On its own times ({line})"),
    )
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
            ("0 9 * * MON", Some("Mondays")),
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
    fn a_schedule_says_its_time_and_a_zone_only_when_it_is_another() {
        let daily = |days: &[u8], zone: &str| ScheduleSpec::FixedTime {
            time_of_day: "08:00".into(),
            weekdays: days.to_vec(),
            timezone: Some(zone.into()),
        };
        let cron = |line: &str| ScheduleSpec::Cron {
            expression: line.into(),
            timezone: Some("America/New_York".into()),
        };
        for (spec, here, said) in [
            (daily(&[], "Etc/UTC"), "UTC", "Every day at 08:00"),
            (
                daily(&[1, 2, 3, 4, 5], "Europe/Zurich"),
                "Europe/Zurich",
                "Weekdays at 08:00",
            ),
            (
                daily(&[0, 5, 1], "Europe/Zurich"),
                "Europe/Zurich",
                "Mon, Fri and Sun at 08:00",
            ),
            (
                daily(&[], "UTC"),
                "Europe/Zurich",
                "Every day at 08:00, UTC",
            ),
            (
                cron("30 9 * * MON-FRI"),
                "Europe/Zurich",
                "Weekdays at 09:30, New York time",
            ),
            (cron("*/15 * * * *"), "Europe/Zurich", "Every 15 minutes"),
            (
                ScheduleSpec::Interval {
                    every_ms: 3_600_000,
                },
                "UTC",
                "Every hour",
            ),
        ] {
            assert_eq!(spec_in(&spec, Some(here)).as_deref(), Some(said));
        }
    }

    #[test]
    fn what_there_are_no_words_for_is_said_as_its_computer_says_it() {
        assert_eq!(spec(None, "every full moon"), "Every full moon");
        assert_eq!(spec(None, ""), "On its own times");
        assert_eq!(cron("0 0 1 1 *", "UTC"), "On its own times (0 0 1 1 *)");
    }
}
