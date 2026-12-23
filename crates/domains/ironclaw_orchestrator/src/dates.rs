//! Days the person has to keep or have something ready by (`orch_dates`): an
//! exam, a deadline, a booking that runs out. They come up in the work of a
//! profile and are kept beside it, so that nobody has to enter them.

use std::collections::BTreeSet;

use ironclaw_host_api::ids::{TenantId, ThreadId, UserId};
use libsql::Value;

use crate::model::{Millis, ProfileId, now_ms};
use crate::profiles::ProfileOwner;
use crate::store::{Cols, Result, Store, opt, s};

pub(crate) const DATES_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS orch_dates (
  date_id TEXT PRIMARY KEY,
  tenant_id TEXT NOT NULL,
  user_id TEXT NOT NULL,
  profile_id TEXT NOT NULL,
  day TEXT NOT NULL,
  what TEXT NOT NULL,
  thread_id TEXT,
  by_person INTEGER NOT NULL,
  noted_at INTEGER NOT NULL,
  ended_at INTEGER
);
CREATE INDEX IF NOT EXISTS orch_dates_day ON orch_dates(tenant_id, user_id, day);
"#;

/// Characters of what is on a day.
const WHAT_MAX: usize = 60;

/// A day as `2027-01-14`, and what is on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dated {
    pub day: String,
    pub what: String,
}

impl Dated {
    /// `None` when `day` is none, or nothing is said to be on it.
    pub fn new(day: &str, what: &str) -> Option<Self> {
        let what = what.split_whitespace().collect::<Vec<_>>().join(" ");
        let what = what.trim_matches(['*', '"', '.', ' ']);
        let mut rest = what.chars();
        let first = rest.next().map(|c| c.to_uppercase().to_string());
        let mut said = first.unwrap_or_default();
        for (n, word) in rest.as_str().split(' ').enumerate() {
            if said.chars().count() + 1 + word.chars().count() > WHAT_MAX {
                said.push('…');
                break;
            }
            if n > 0 {
                said.push(' ');
            }
            said.push_str(word);
        }
        let what = said;
        let fits = !what.is_empty();
        (fits && is_day(day.trim())).then(|| Self {
            day: day.trim().to_string(),
            what,
        })
    }
}

fn is_day(raw: &str) -> bool {
    let mut parts = raw.splitn(3, '-');
    let mut part = |digits: usize| {
        let part = parts.next().filter(|p| p.len() == digits)?;
        let all = part.bytes().all(|b| b.is_ascii_digit());
        all.then(|| part.parse::<u32>().ok()).flatten()
    };
    let (Some(year), Some(month), Some(day)) = (part(4), part(2), part(2)) else {
        return false;
    };
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days = match month {
        2 if leap => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        1..=12 => 31,
        _ => 0,
    };
    (1..=days).contains(&day)
}

/// One day that is kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DateRecord {
    pub date_id: String,
    pub profile_id: ProfileId,
    pub on: Dated,
    /// The work it came up in; none when the person said it to Nova.
    pub thread_id: Option<ThreadId>,
    pub by_person: bool,
    /// Dropped by the person, or moved to another day.
    pub ended_at: Option<Millis>,
}

const COLUMNS: &str = "date_id, profile_id, day, what, thread_id, by_person, ended_at";

fn read_row(r: &libsql::Row) -> Result<DateRecord> {
    let mut c = Cols::new(r);
    Ok(DateRecord {
        date_id: c.text()?,
        profile_id: ProfileId::new(c.text()?)?,
        on: Dated {
            day: c.text()?,
            what: c.text()?,
        },
        thread_id: c.otext()?.map(ThreadId::new).transpose()?,
        by_person: c.int()? != 0,
        ended_at: c.oint()?,
    })
}

/// The words that say what is on a day.
fn words(what: &str) -> BTreeSet<String> {
    const SMALL: [&str; 16] = [
        "the", "and", "for", "with", "from", "der", "die", "das", "und", "für", "les", "des",
        "une", "pour", "avec", "del",
    ];
    what.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.chars().count() > 2 && !SMALL.contains(w))
        .map(str::to_string)
        .collect()
}

/// One word in two forms: "hand" and "handed".
fn kin(a: &str, b: &str) -> bool {
    let same = a.chars().zip(b.chars()).take_while(|(a, b)| a == b).count();
    let shorter = a.chars().count().min(b.chars().count());
    a == b || (same >= 4 && same == shorter)
}

/// How far two of them are the same thing: the words both have, of the
/// shorter one's and of all. One word alone ("exam") says little.
fn alike(a: &str, b: &str) -> (f32, f32) {
    let (a, b) = (words(a), words(b));
    let both = a.iter().filter(|a| b.iter().any(|b| kin(a, b))).count();
    let least = a.len().min(b.len()).max(if both == 1 { 2 } else { 1 });
    let all = (a.len() + b.len()).saturating_sub(both).max(1);
    (both as f32 / least as f32, both as f32 / all as f32)
}

impl Store {
    /// Keep `on` for `profile`. What is known already stays as it is; the
    /// same thing on another day has moved. What the person said or dropped
    /// is changed by nothing but the person. Whether anything is new.
    pub async fn note_date(
        &self,
        owner: &ProfileOwner,
        profile: &ProfileId,
        on: &Dated,
        thread: Option<&ThreadId>,
        by_person: bool,
        today: &str,
    ) -> Result<bool> {
        let known: Vec<DateRecord> = self
            .rows(
                &format!(
                    "SELECT {COLUMNS} FROM orch_dates WHERE tenant_id = ?1 AND user_id = ?2 \
                     AND profile_id = ?3 AND day >= ?4"
                ),
                vec![
                    s(owner.tenant_id.as_str()),
                    s(owner.user_id.as_str()),
                    s(profile.as_str()),
                    s(today),
                ],
                read_row,
            )
            .await?;
        let same = |d: &&DateRecord| {
            let (shorter, all) = alike(&d.on.what, &on.what);
            let same_work = thread.is_some() && d.thread_id.as_ref() == thread;
            if d.on.day == on.day {
                shorter > 0.5
            } else {
                all > 0.5 || ((same_work || by_person) && shorter > 0.6)
            }
        };
        let same: Vec<&DateRecord> = known.iter().filter(same).collect();
        let open = |d: &&&DateRecord| d.ended_at.is_none();
        let settled = if by_person {
            same.iter().filter(open).any(|d| d.on == *on)
        } else {
            same.iter()
                .any(|d| d.on.day == on.day || (d.by_person && d.ended_at.is_none()))
        };
        if settled {
            return Ok(false);
        }
        for moved in same.iter().filter(open) {
            self.drop_date(owner, &moved.date_id).await?;
        }
        self.exec(
            "INSERT INTO orch_dates (date_id, tenant_id, user_id, profile_id, day, what, \
             thread_id, by_person, noted_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            vec![
                s(uuid::Uuid::new_v4().to_string()),
                s(owner.tenant_id.as_str()),
                s(owner.user_id.as_str()),
                s(profile.as_str()),
                s(&on.day),
                s(&on.what),
                opt(thread.map(ThreadId::as_str)),
                Value::Integer(i64::from(by_person)),
                Value::Integer(now_ms()),
            ],
        )
        .await?;
        Ok(true)
    }

    /// It is no date of theirs, or no longer. The row stays, so that it does
    /// not come back with the next result that names it.
    pub async fn drop_date(&self, owner: &ProfileOwner, date_id: &str) -> Result<bool> {
        let ended = self
            .exec(
                "UPDATE orch_dates SET ended_at = ?4 WHERE date_id = ?3 \
                 AND tenant_id = ?1 AND user_id = ?2 AND ended_at IS NULL",
                vec![
                    s(owner.tenant_id.as_str()),
                    s(owner.user_id.as_str()),
                    s(date_id),
                    Value::Integer(now_ms()),
                ],
            )
            .await?;
        Ok(ended > 0)
    }

    /// Profiles with a day between `from` and `to` whose note was written
    /// before `written`, or that have none.
    pub async fn profiles_due(
        &self,
        from: &str,
        to: &str,
        written: Millis,
    ) -> Result<Vec<(ProfileOwner, ProfileId)>> {
        self.rows(
            "SELECT DISTINCT d.tenant_id, d.user_id, d.profile_id FROM orch_dates d \
             WHERE d.day >= ?1 AND d.day <= ?2 AND d.ended_at IS NULL \
               AND NOT EXISTS (SELECT 1 FROM orch_standings n \
                 WHERE n.tenant_id = d.tenant_id AND n.user_id = d.user_id \
                   AND n.profile_id = d.profile_id AND n.written_at >= ?3) \
             ORDER BY d.day",
            vec![s(from), s(to), Value::Integer(written)],
            |r| {
                let mut c = Cols::new(r);
                let owner = ProfileOwner {
                    tenant_id: TenantId::new(c.text()?)?,
                    user_id: UserId::new(c.text()?)?,
                };
                Ok((owner, ProfileId::new(c.text()?)?))
            },
        )
        .await
    }

    /// `owner`'s dates from `today` on, the soonest first.
    pub async fn dates(&self, owner: &ProfileOwner, today: &str) -> Result<Vec<DateRecord>> {
        self.rows(
            &format!(
                "SELECT {COLUMNS} FROM orch_dates WHERE tenant_id = ?1 AND user_id = ?2 \
                 AND day >= ?3 AND ended_at IS NULL ORDER BY day, noted_at LIMIT 200"
            ),
            vec![
                s(owner.tenant_id.as_str()),
                s(owner.user_id.as_str()),
                s(today),
            ],
            read_row,
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{harness, scope, tid};

    #[test]
    fn only_a_real_day_with_something_on_it_counts() {
        let on = Dated::new(" 2027-01-14 ", "**statistics  exam**.").unwrap();
        assert_eq!(
            (on.day.as_str(), on.what.as_str()),
            ("2027-01-14", "Statistics exam")
        );
        assert!(Dated::new("2028-02-29", "Leap day").is_some());
        for day in [
            "2027-02-29",
            "2027-13-01",
            "2027-1-4",
            "January 14",
            "2027-01-1x",
            "2027-01",
            "",
        ] {
            assert_eq!(Dated::new(day, "Exam"), None, "{day}");
        }
        assert_eq!(Dated::new("2027-01-14", " . "), None);
        let long = Dated::new("2027-01-14", &"quite long ".repeat(20)).unwrap();
        assert!(long.what.ends_with('…') && long.what.chars().count() <= 61);
    }

    #[tokio::test]
    async fn a_date_is_kept_once_moves_and_stays_dropped() {
        let h = harness().await;
        let store = h.engine.store();
        let owner = ProfileOwner::from(&scope());
        let uni = ProfileId::new("uni").unwrap();
        let (chapter, slides) = (tid("chapter"), tid("slides"));
        let note = async |day: &str, what: &str, thread: Option<&ThreadId>, by_person| {
            let on = Dated::new(day, what).unwrap();
            let noted = store.note_date(&owner, &uni, &on, thread, by_person, "2027-01-01");
            noted.await.unwrap()
        };
        let ahead = async || {
            let dates = store.dates(&owner, "2027-01-01").await.unwrap();
            let said = dates.iter().map(|d| format!("{} {}", d.on.day, d.on.what));
            said.collect::<Vec<_>>()
        };
        assert!(note("2027-02-05", "Hand in the thesis", Some(&chapter), false).await);
        assert!(note("2027-01-14", "Statistics exam", Some(&slides), false).await);
        assert!(note("2027-01-20", "French exam", Some(&slides), false).await);
        assert!(note("2027-01-20", "Biology exam", Some(&chapter), false).await);
        // The same in other words, from other work.
        assert!(!note("2027-02-05", "Thesis handed in", Some(&slides), false).await);
        assert_eq!(
            ahead().await,
            [
                "2027-01-14 Statistics exam",
                "2027-01-20 French exam",
                "2027-01-20 Biology exam",
                "2027-02-05 Hand in the thesis"
            ]
        );
        // It moved, and an old report does not move it back.
        assert!(note("2027-01-16", "Exam statistics", Some(&chapter), false).await);
        assert!(!note("2027-01-14", "Statistics exam", Some(&slides), false).await);
        assert_eq!(ahead().await[0], "2027-01-16 Exam statistics");
        // Told in other words by the person.
        assert!(
            note(
                "2027-03-01",
                "Talk on heat pumps at the workshop",
                None,
                false
            )
            .await
        );
        assert!(note("2027-03-08", "Heat pumps talk, Bern", None, true).await);
        assert_eq!(ahead().await[4..], ["2027-03-08 Heat pumps talk, Bern"]);
        // The person's word stands over any report.
        assert!(note("2027-01-18", "Statistics exam, 9:00", None, true).await);
        assert!(!note("2027-01-17", "Statistics exam", Some(&chapter), false).await);
        assert_eq!(ahead().await[0], "2027-01-18 Statistics exam, 9:00");

        let french = &store.dates(&owner, "2027-01-01").await.unwrap()[1];
        assert_eq!(french.thread_id.as_ref(), Some(&slides));
        assert!(store.drop_date(&owner, &french.date_id).await.unwrap());
        assert!(!store.drop_date(&owner, &french.date_id).await.unwrap());
        assert!(!note("2027-01-20", "French exam", Some(&slides), false).await);
        assert_eq!(ahead().await.len(), 4);
        assert!(note("2027-01-20", "French exam", None, true).await);
        assert_eq!(ahead().await.len(), 5);
        // A note from before the day came close is due again, once.
        let due = async |written| {
            let due = store.profiles_due("2027-01-15", "2027-01-20", written);
            due.await.unwrap()
        };
        assert_eq!(due(5_000).await, [(owner.clone(), uni.clone())]);
        let note = crate::standing::StandingRecord {
            profile_id: uni.clone(),
            text: "Revising.".into(),
            next: Vec::new(),
            written_at: 5_000,
        };
        store.record_standing(&owner, &note).await.unwrap();
        assert_eq!(due(5_000).await, []);
        assert_eq!(due(5_001).await.len(), 1);
        let late = store.profiles_due("2027-01-21", "2027-01-30", 9_000);
        assert_eq!(late.await.unwrap(), []);
        // What is over is no longer ahead.
        assert_eq!(store.dates(&owner, "2027-03-09").await.unwrap(), []);
    }
}
