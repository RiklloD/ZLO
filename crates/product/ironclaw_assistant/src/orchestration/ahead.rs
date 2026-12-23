//! What is kept for the person. The days ahead (`orch_dates`): read out of
//! what is said in a profile's work, told to the work that comes after, shown
//! on the map. And their words that hold (`orch_rules`, `orch_decisions`).
//! Both are changed by them, or by Nova for them.

use chrono::{Datelike, NaiveDate};
use ironclaw_host_api::ids::ThreadId;
use ironclaw_orchestrator::dates::{DateRecord, Dated};
use ironclaw_orchestrator::decisions::DecisionRecord;
use ironclaw_orchestrator::engine::Engine;
use ironclaw_orchestrator::error::OrchestratorError;
use ironclaw_orchestrator::model::{Millis, ProfileId, ThreadRecord};
use ironclaw_orchestrator::profiles::ProfileOwner;
use ironclaw_orchestrator::rules::RuleRecord;
use ironclaw_product_contracts::mission::{HeldWord, MissionDate, MissionKeepRequest};
use ironclaw_product_contracts::profiles::DEFAULT_PROFILE_ID;

use super::outcomes::BEGAN;

type Result<T> = std::result::Result<T, OrchestratorError>;

/// Of one profile on the map.
pub(super) const SHOWN: usize = 6;
/// Of one profile told to a model.
const TOLD: usize = 8;

/// The day it is where the person is.
pub(super) fn today() -> NaiveDate {
    chrono::Local::now().date_naive()
}

/// How a day is kept.
pub(super) fn kept(day: NaiveDate) -> String {
    day.format("%Y-%m-%d").to_string()
}

fn read(day: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(day, "%Y-%m-%d").ok()
}

/// "Thursday 14 January 2027, in 3 weeks", from `today`.
pub(super) fn said(day: &str, today: NaiveDate) -> String {
    let Some(on) = read(day) else {
        return day.to_string();
    };
    let days = (on - today).num_days();
    let away = match days {
        0 => "today".to_string(),
        1 => "tomorrow".to_string(),
        2..=13 => format!("in {days} days"),
        14..=60 => format!("in {} weeks", days / 7),
        _ => format!("in {} months", days / 30),
    };
    let year = if on.year() == today.year() { "" } else { " %Y" };
    format!("{}, {away}", on.format(&format!("%A %-d %B{year}")))
}

fn profile_of(thread: &ThreadRecord) -> Result<ProfileId> {
    match &thread.profile_id {
        Some(id) => Ok(id.clone()),
        None => ProfileId::new(DEFAULT_PROFILE_ID),
    }
}

/// A line for each day ahead in `profile`; `None` without one.
pub(super) async fn lines(
    engine: &Engine,
    owner: &ProfileOwner,
    profile: &ProfileId,
) -> Result<Option<String>> {
    let today = today();
    let all = engine.store().dates(owner, &kept(today)).await?;
    let of = all.iter().filter(|d| d.profile_id == *profile).take(TOLD);
    let line = |d: &DateRecord| {
        let what = d.on.what.replace(['<', '>', '[', ']'], "");
        format!("- {} ({}): {what}", d.on.day, said(&d.on.day, today))
    };
    let lines: Vec<String> = of.map(line).collect();
    Ok((!lines.is_empty()).then(|| lines.join("\n")))
}

/// [`lines`] of `thread`'s profile. Best effort, as [`note`]: a result is put
/// in words all the same.
pub(super) async fn known(engine: &Engine, thread: &ThreadRecord) -> Option<String> {
    let read = async {
        let owner = ProfileOwner::from(&thread.scope);
        lines(engine, &owner, &profile_of(thread)?).await
    };
    read.await.unwrap_or_else(|error| {
        tracing::debug!(%error, "days ahead not read");
        None
    })
}

/// The days a model needs to tell what "Friday" is.
pub(super) fn calendar(today: NaiveDate) -> String {
    let mut out = format!("<calendar>\nToday is {}.\n", today.format("%A %-d %B %Y"));
    for day in today.iter_days().skip(1).take(14) {
        out.push_str(&format!("{} = {}\n", day.format("%A"), kept(day)));
    }
    out.push_str("</calendar>\n\n");
    out
}

/// Weekdays from Monday on, as people write them.
const WEEKDAYS: [&[&str]; 7] = [
    &["monday", "montag", "lundi", "lunedì", "lunes"],
    &["tuesday", "dienstag", "mardi", "martedì", "martes"],
    &[
        "wednesday",
        "mittwoch",
        "mercredi",
        "mercoledì",
        "miércoles",
    ],
    &["thursday", "donnerstag", "jeudi", "giovedì", "jueves"],
    &["friday", "freitag", "vendredi", "venerdì", "viernes"],
    &["saturday", "samstag", "samedi", "sabato", "sábado"],
    &["sunday", "sonntag", "dimanche", "domenica", "domingo"],
];
const TOMORROW: [&str; 5] = ["tomorrow", "morgen", "demain", "domani", "mañana"];

/// The day `on` stands for, when `asked` and `answer` name it: by its number,
/// else by its weekday. Models work days out, and slip; a wrong date is worse
/// than none.
fn named(on: &Dated, (asked, answer): (Option<&str>, &str), today: NaiveDate) -> Option<Dated> {
    let day = read(&on.day)?;
    // January, said in December, is the next one.
    let next = day.with_year(day.year() + 1)?;
    let day = match (next - today).num_days() {
        ahead if day < today && ahead <= 120 => next,
        _ => day,
    };
    if day < today {
        return None;
    }
    // A weekday in the first message was another week's.
    let asked = asked.unwrap_or_default();
    let last = asked.split(BEGAN).next().unwrap_or_default();
    let words = |text: &str| -> Vec<String> {
        let lower = text.to_lowercase();
        let words = lower.split(|c: char| !c.is_alphanumeric());
        words
            .filter(|w| !w.is_empty())
            .map(str::to_string)
            .collect()
    };
    let number = |word: &String| {
        let digits = word.trim_end_matches(|c: char| c.is_alphabetic());
        digits.len() <= 2 && digits.parse() == Ok(day.day())
    };
    let near = [words(last), words(answer)].concat();
    let weekday = WEEKDAYS[day.weekday().num_days_from_monday() as usize];
    let away = (day - today).num_days();
    let said = near.iter().chain(&words(asked)).any(number)
        || (away < 14 && near.iter().any(|w| weekday.contains(&w.as_str())))
        || (away == 1 && near.iter().any(|w| TOMORROW.contains(&w.as_str())));
    said.then(|| Dated {
        day: kept(day),
        what: on.what.clone(),
    })
}

/// Keep the days a finished turn of `thread` names. `said` is what was asked
/// there and what came of it.
pub(super) async fn note(
    engine: &Engine,
    thread: &ThreadRecord,
    dates: &[Dated],
    said: (Option<&str>, &str),
) {
    let day = today();
    let dates: Vec<Dated> = dates.iter().filter_map(|d| named(d, said, day)).collect();
    if let Err(error) = try_note(engine, thread, &dates).await {
        tracing::debug!(%error, thread = %thread.thread_id, "days ahead not kept");
    }
}

async fn try_note(engine: &Engine, thread: &ThreadRecord, dates: &[Dated]) -> Result<()> {
    let today = kept(today());
    let owner = ProfileOwner::from(&thread.scope);
    let profile = profile_of(thread)?;
    for on in dates {
        let (store, of) = (engine.store(), Some(&thread.thread_id));
        store
            .note_date(&owner, &profile, on, of, false, &today)
            .await?;
    }
    Ok(())
}

/// What a person can keep: a real day that is not over, and what is on it.
pub(super) fn checked(day: &str, what: &str) -> std::result::Result<Dated, &'static str> {
    match Dated::new(day, what) {
        None => Err("a day as 2027-01-14 and, in at most six words, what is on it"),
        Some(on) if on.day < kept(today()) => Err("a day still to come: that one is over"),
        Some(on) => Ok(on),
    }
}

/// The id of an answer that holds is its row after this.
pub(super) const DECIDED: &str = "decision-";
/// An answer to an agent's question holds this long for later work, the
/// latest of them.
pub(super) const DECIDED_FOR: Millis = 90 * 24 * 3_600_000;
pub(super) const DECIDED_MAX: usize = 8;

/// The person's own change to what is kept. Whether anything is different
/// now; to drop what is not kept is refused.
pub(super) async fn change(
    engine: &Engine,
    owner: &ProfileOwner,
    change: &MissionKeepRequest,
) -> Result<bool> {
    let store = engine.store();
    let there = async |id: &str| {
        let id = ProfileId::new(id)?;
        if store.profile(owner, &id, false).await?.is_none() {
            return Err(OrchestratorError::not_found(
                "unknown_profile",
                format!("There is no profile {id}."),
            ));
        }
        Ok(id)
    };
    match change {
        MissionKeepRequest::Drop { id } => {
            if let Some(row) = id.strip_prefix(DECIDED) {
                let row = row.parse().unwrap_or_default();
                if store.drop_decision(owner, row).await? {
                    return Ok(true);
                }
            } else if store.drop_rule(owner, id).await? {
                return Ok(true);
            }
            let known = store.dates(owner, &kept(today())).await?;
            let of = known.into_iter().find(|d| d.date_id == *id);
            let of = of.ok_or_else(|| {
                OrchestratorError::not_found("not_found", "That is not kept any more.")
            })?;
            store.drop_date(owner, id).await?;
            engine.profile_changed(owner, &of.profile_id);
            Ok(true)
        }
        MissionKeepRequest::Rule { profile_id, text } => {
            let of = match profile_id {
                Some(id) => Some(there(id).await?),
                None => None,
            };
            store.keep_rule(owner, of.as_ref(), text).await
        }
        MissionKeepRequest::Date {
            profile_id,
            day,
            what,
            thread_id,
            moves,
        } => {
            let on = checked(day, what).map_err(OrchestratorError::invalid)?;
            let today = kept(today());
            let id = there(profile_id).await?;
            let of = thread_id.as_deref().map(ThreadId::new).transpose();
            let of = of.map_err(|error| OrchestratorError::invalid(error.to_string()))?;
            // The new one first: a day is not lost when only half goes through.
            let new = store
                .note_date(owner, &id, &on, of.as_ref(), true, &today)
                .await?;
            let known = store.dates(owner, &today).await?;
            let old = known
                .iter()
                .find(|d| moves.as_deref() == Some(d.date_id.as_str()) && d.on != on);
            let moved = match old {
                Some(old) => store.drop_date(owner, &old.date_id).await?,
                None => false,
            };
            if new || moved {
                engine.profile_changed(owner, &id);
            }
            Ok(new || moved)
        }
    }
}

/// A word of the person's, as the map has it.
pub(super) fn rule_on_map(rule: &RuleRecord) -> HeldWord {
    HeldWord {
        id: rule.rule_id.clone(),
        text: rule.text.clone(),
        question: None,
        at: rule.said_at,
        everywhere: rule.profile_id.is_none(),
    }
}

/// What they answered, as the map has it.
pub(super) fn answer_on_map(decided: &DecisionRecord) -> HeldWord {
    HeldWord {
        id: format!("{DECIDED}{}", decided.id),
        text: decided.answer.clone(),
        question: Some(decided.question.clone()),
        at: decided.decided_at,
        everywhere: false,
    }
}

/// As the map has it.
pub(super) fn on_map(date: DateRecord) -> MissionDate {
    MissionDate {
        date_id: date.date_id,
        day: date.on.day,
        what: date.on.what,
        thread_id: date.thread_id.map(|t| t.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_day_counts_only_where_the_words_name_it() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 23).unwrap();
        let of = |day: &str, asked: Option<&str>, answer: &str| {
            let on = Dated::new(day, "Poster to the printer").unwrap();
            named(&on, (asked, answer), today).map(|on| on.day)
        };
        let some = |day: &str| Some(day.to_string());
        // "Next Friday" is no Thursday.
        let words = "The poster goes to the printer next Friday.";
        let friday = Some(words);
        assert_eq!(of("2027-01-01", friday, "Drafted."), some("2027-01-01"));
        assert_eq!(of("2026-12-31", friday, "Drafted."), None);
        // Said weeks ago, it was another Friday.
        let old = format!("Go on.{BEGAN}{words})");
        assert_eq!(of("2027-01-01", Some(&old), "Drafted."), None);
        let old = format!("Go on.{BEGAN}The printer wants it on the 14th.)");
        assert_eq!(of("2027-01-14", Some(&old), "Drafted."), some("2027-01-14"));
        for answer in [
            "Abgabe am 5. Februar",
            "à rendre le 05/02",
            "due February 5th",
        ] {
            assert_eq!(
                of("2027-02-05", None, answer),
                some("2027-02-05"),
                "{answer}"
            );
            assert_eq!(
                of("2026-02-05", None, answer),
                some("2027-02-05"),
                "{answer}"
            );
        }
        assert_eq!(of("2026-10-20", None, "It was on 20 October."), None);
        assert_eq!(
            of("2026-12-24", Some("It is due tomorrow"), ""),
            some("2026-12-24")
        );
        assert_eq!(of("2027-02-05", None, "It costs 1,205 francs."), None);
    }

    #[test]
    fn a_day_is_told_with_how_far_away_it_is() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 23).unwrap();
        for (day, told) in [
            ("2026-12-23", "Wednesday 23 December, today"),
            ("2026-12-24", "Thursday 24 December, tomorrow"),
            ("2026-12-31", "Thursday 31 December, in 8 days"),
            ("2027-01-14", "Thursday 14 January 2027, in 3 weeks"),
            ("2027-06-19", "Saturday 19 June 2027, in 5 months"),
        ] {
            assert_eq!(said(day, today), told);
        }
    }
}
