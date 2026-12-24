//! Concise two-sentence outcomes per finished turn (`orch_outcomes`).
//!
//! Written once per `(thread_id, run_id)` (including failed turns with
//! `OutcomeSource::Error`) so the Mission Control map and Nova show what was
//! produced without reading full transcripts. Rows are never deleted.

use std::collections::HashMap;

use ironclaw_host_api::ids::ThreadId;
use ironclaw_product_contracts::mission::{CodeChange, MAX_OUTCOME_CHARS, MadeFile, OutcomeSource};
use libsql::Value;

use crate::dates::Dated;
use crate::error::OrchestratorError;
use crate::model::Millis;
use crate::store::{Cols, Store, opt, s};

type Result<T> = std::result::Result<T, OrchestratorError>;

/// System prompt for the cheap task-model outcome summarizer.
pub const OUTCOME_SYSTEM_PROMPT: &str = include_str!("../prompts/outcome.md");

/// Excerpt fallback length before sentence-end trimming.
pub const EXCERPT_FALLBACK_CHARS: usize = 240;

pub(crate) const OUTCOMES_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS orch_outcomes (
  thread_id TEXT NOT NULL,
  run_id TEXT NOT NULL,
  text TEXT NOT NULL,
  source TEXT NOT NULL,
  created_at INTEGER NOT NULL,
  made TEXT,
  next TEXT,
  PRIMARY KEY (thread_id, run_id)
);
CREATE INDEX IF NOT EXISTS orch_outcomes_thread ON orch_outcomes(thread_id, created_at DESC);
"#;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutcomeRecord {
    pub thread_id: ThreadId,
    pub run_id: String,
    pub text: String,
    pub source: OutcomeSource,
    pub created_at: Millis,
    /// The documents its answer hands over; none when nobody has looked for
    /// them, as in a row from before they were kept.
    pub made: Option<Vec<MadeFile>>,
    /// What its turn changed in the code it works on. Read only: it is kept
    /// by `crate::code_changes`.
    pub changed: Option<CodeChange>,
    /// What the person would most likely ask for now.
    pub next: Vec<String>,
}

/// Characters of one thing that could come next.
const NEXT_MAX: usize = 90;

/// What a model was asked to put in words.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Note {
    pub text: String,
    /// What could come next.
    pub next: Vec<String>,
    /// Days ahead it names.
    pub dates: Vec<Dated>,
}

/// Days one answer may name.
const DATES_MAX: usize = 4;
/// The kinds of day a person has to keep. A model that is only told to leave
/// the others out (a plan's own steps, an idea, news) lists them all the same;
/// asked what each is, it tells them apart.
const KEPT_KINDS: [&str; 2] = ["appointment", "deadline"];

/// A model's answer in the form the notes are asked for in: what stands after
/// `label`, cut to `most`, up to `steps` lines that begin with "Next", and
/// those that begin with "Date".
pub(crate) fn read_note(answer: &str, label: &str, most: usize, steps: usize) -> Option<Note> {
    let mut text = None;
    let mut next: Vec<String> = Vec::new();
    let mut dates: Vec<Dated> = Vec::new();
    for line in answer.lines() {
        let line = line.trim().trim_start_matches(['-', '*', '#', ' ']);
        let Some((before, said)) = line.split_once(':') else {
            continue;
        };
        let said = said.trim().trim_matches(['*', '"', ' ']);
        let said = said.split_whitespace().collect::<Vec<_>>().join(" ");
        if said.is_empty() {
            continue;
        }
        let before = before.trim_matches(['*', ' ']).to_lowercase();
        if before == label && text.is_none() {
            text = bound_outcome_text(&said, most);
        } else if before == "next" {
            let said = said.trim_end_matches('.').to_string();
            let nothing = ["none", "nothing", "n/a"].contains(&said.to_lowercase().as_str());
            // Half an instruction is none.
            if !nothing
                && said.chars().count() <= NEXT_MAX
                && next.len() < steps
                && !next.contains(&said)
            {
                next.push(said);
            }
        } else if before == "date"
            && dates.len() < DATES_MAX
            && let Some((day, rest)) = said.split_once('|')
            && let Some((kind, what)) = rest.split_once('|')
            && KEPT_KINDS.contains(&kind.trim().to_lowercase().as_str())
            && let Some(date) = Dated::new(day, what)
            && !dates.contains(&date)
        {
            dates.push(date);
        }
    }
    text.map(|text| Note { text, next, dates })
}

/// What came of a turn and what could follow, in a model's answer. One that
/// kept to no form is taken as the result itself.
pub fn read_result(answer: &str) -> Option<Note> {
    read_note(answer, "result", MAX_OUTCOME_CHARS, 2).or_else(|| {
        Some(Note {
            text: bound_outcome_text(answer, MAX_OUTCOME_CHARS)?,
            ..Note::default()
        })
    })
}

/// The columns [`read_outcome`] reads, of an outcome `o` and of what its
/// turn changed, `c`.
const COLUMNS: &str = "o.thread_id, o.run_id, o.text, o.source, o.created_at, o.made, \
     c.files, c.added, c.removed, c.mixed, c.undone_at, o.next";
const FROM: &str = "FROM orch_outcomes o LEFT JOIN orch_code_changes c \
     ON c.thread_id = o.thread_id AND c.run_id = o.run_id";

fn source_str(source: OutcomeSource) -> &'static str {
    match source {
        OutcomeSource::TaskModel => "task_model",
        OutcomeSource::ChildResult => "child_result",
        OutcomeSource::Excerpt => "excerpt",
        OutcomeSource::Error => "error",
    }
}

fn parse_source(raw: &str) -> Result<OutcomeSource> {
    match raw {
        "task_model" => Ok(OutcomeSource::TaskModel),
        "child_result" => Ok(OutcomeSource::ChildResult),
        "excerpt" => Ok(OutcomeSource::Excerpt),
        "error" => Ok(OutcomeSource::Error),
        other => Err(OrchestratorError::Corrupt(format!(
            "unknown outcome source {other:?}"
        ))),
    }
}

/// Normalize whitespace and bound plain text cleanly to at most `max_chars`
/// Unicode scalar values, preferring a sentence boundary when truncating.
/// A heading a model put over its sentences is left out: on one line it ran
/// into the first of them ("What I found The spring readings are…"). A link
/// to a file is told by its words: the file itself is kept beside the line.
pub fn bound_outcome_text(raw: &str, max_chars: usize) -> Option<String> {
    let heading = |line: &str| line.trim_start().starts_with('#');
    let only_headings = raw
        .lines()
        .all(|line| line.trim().is_empty() || heading(line));
    let collapsed = raw
        .lines()
        .filter(|line| only_headings || !heading(line))
        .flat_map(str::split_whitespace)
        .collect::<Vec<_>>()
        .join(" ");
    let collapsed = files_by_name(&collapsed).trim().to_string();
    if collapsed.is_empty() || max_chars == 0 {
        return None;
    }
    let char_count = collapsed.chars().count();
    if char_count <= max_chars {
        return Some(collapsed);
    }
    let prefix: String = collapsed.chars().take(max_chars).collect();
    // Prefer ending on a sentence boundary within the second half of the budget.
    let min_sentence_pos = max_chars / 2;
    let ends = |at: usize| {
        // "4.2 GB" and "notes.md" go on after their dot.
        let after = collapsed.get(at..).unwrap_or_default();
        let after = after.trim_start_matches(['*', '"', '\'', ')', '\u{201d}', '\u{bb}']);
        // Nor is the "1." of a list an end: what it counts comes after it.
        let word = prefix
            .get(..at - 1)
            .and_then(|head| head.split(' ').next_back());
        let counts = word
            .is_some_and(|w| (1..=2).contains(&w.len()) && w.chars().all(|c| c.is_ascii_digit()));
        after.is_empty() || (!counts && after.starts_with(char::is_whitespace))
    };
    if let Some((byte_idx, ch)) = prefix.char_indices().rev().find(|(idx, c)| {
        matches!(c, '.' | '!' | '?')
            && ends(idx + 1)
            && prefix
                .get(..*idx)
                .is_some_and(|head| head.chars().count() >= min_sentence_pos)
    }) {
        let end = byte_idx + ch.len_utf8();
        if let Some(sentence) = prefix.get(..end) {
            return Some(sentence.trim_end().to_string());
        }
    }
    // Otherwise trim back to the last word boundary and append an ellipsis.
    let budget = max_chars.saturating_sub(1);
    let shortened: String = collapsed.chars().take(budget).collect();
    let trimmed = shortened
        .rfind(char::is_whitespace)
        .and_then(|pos| {
            shortened
                .get(..pos)
                .filter(|head| head.chars().count() >= budget / 2)
        })
        .unwrap_or(shortened.as_str());
    // Half a link is no word.
    let link = trimmed
        .rfind('[')
        .filter(|at| !trimmed[*at..].contains(')'));
    let trimmed = link
        .and_then(|at| trimmed.get(..at))
        .filter(|head| !head.trim().is_empty())
        .unwrap_or(trimmed)
        .trim_end()
        .trim_end_matches(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | ':'));
    Some(format!("{trimmed}…"))
}

/// `[words](where)` as its words, but for a page: that is opened from here.
fn files_by_name(text: &str) -> String {
    let (mut out, mut rest) = (String::with_capacity(text.len()), text);
    while let Some((before, link)) = rest.split_once('[') {
        out.push_str(before);
        let whole = link.split_once("](").and_then(|(words, after)| {
            let (to, after) = after.split_once(')')?;
            (!words.contains('[')).then_some((words, to, after))
        });
        match whole {
            Some((words, to, after)) if !to.contains("://") => {
                out.push_str(words);
                rest = after;
            }
            _ => {
                out.push('[');
                rest = link;
            }
        }
    }
    out.push_str(rest);
    out
}

fn read_outcome(r: &libsql::Row) -> Result<OutcomeRecord> {
    let mut c = Cols::new(r);
    Ok(OutcomeRecord {
        thread_id: ThreadId::new(c.text()?)?,
        run_id: c.text()?,
        text: c.text()?,
        source: parse_source(&c.text()?)?,
        created_at: c.int()?,
        made: match c.otext()? {
            Some(raw) => Some(serde_json::from_str(&raw).map_err(|error| {
                OrchestratorError::Corrupt(format!("orch_outcomes.made: {error}"))
            })?),
            None => None,
        },
        changed: match (c.oint()?, c.oint()?, c.oint()?, c.oint()?, c.oint()?) {
            (Some(files), Some(added), Some(removed), Some(mixed), undone_at) => Some(CodeChange {
                files: count(files),
                added: count(added),
                removed: count(removed),
                mixed: mixed != 0,
                undone: undone_at.is_some(),
            }),
            _ => None,
        },
        next: match c.otext()? {
            Some(raw) => serde_json::from_str(&raw).map_err(|error| {
                OrchestratorError::Corrupt(format!("orch_outcomes.next: {error}"))
            })?,
            None => Vec::new(),
        },
    })
}

fn count(stored: i64) -> u32 {
    u32::try_from(stored).unwrap_or(u32::MAX)
}

fn made_json(made: &[MadeFile]) -> Result<String> {
    serde_json::to_string(made)
        .map_err(|error| OrchestratorError::Store(format!("orch_outcomes.made: {error}")))
}

impl Store {
    /// Add what a table from before it was kept has no column for.
    pub(crate) async fn upgrade_outcomes_schema(&self) -> Result<()> {
        self.add_column_once("orch_outcomes", "made", "TEXT")
            .await?;
        self.add_column_once("orch_outcomes", "next", "TEXT").await
    }

    /// Persist one outcome for `(thread_id, run_id)`. Idempotent: if a row
    /// already exists for that run, keeps the first and returns `false`.
    pub async fn record_outcome(&self, record: &OutcomeRecord) -> Result<bool> {
        let Some(bounded) = bound_outcome_text(&record.text, MAX_OUTCOME_CHARS) else {
            return Ok(false);
        };
        let made = record.made.as_deref().map(made_json).transpose()?;
        let next = (!record.next.is_empty())
            .then(|| serde_json::to_string(&record.next))
            .transpose()
            .map_err(|error| OrchestratorError::Store(format!("orch_outcomes.next: {error}")))?;
        let written = self
            .exec(
                "INSERT OR IGNORE INTO orch_outcomes \
                 (thread_id, run_id, text, source, created_at, made, next) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                vec![
                    s(record.thread_id.as_str()),
                    s(&record.run_id),
                    s(&bounded),
                    s(source_str(record.source)),
                    Value::Integer(record.created_at),
                    opt(made),
                    opt(next),
                ],
            )
            .await?;
        Ok(written > 0)
    }

    /// Say which documents the outcome of `(thread_id, run_id)` hands over,
    /// when nobody has yet.
    pub async fn record_made(
        &self,
        thread: &ThreadId,
        run_id: &str,
        made: &[MadeFile],
    ) -> Result<bool> {
        let written = self
            .exec(
                "UPDATE orch_outcomes SET made = ?3 \
                 WHERE thread_id = ?1 AND run_id = ?2 AND made IS NULL",
                vec![s(thread.as_str()), s(run_id), s(&made_json(made)?)],
            )
            .await?;
        Ok(written > 0)
    }

    /// Every document `thread`'s results ever handed over.
    pub async fn made_by(&self, thread: &ThreadId) -> Result<Vec<MadeFile>> {
        let rows = self
            .rows(
                &format!("SELECT {COLUMNS} {FROM} WHERE o.thread_id = ?1 AND o.made IS NOT NULL"),
                vec![s(thread.as_str())],
                read_outcome,
            )
            .await?;
        Ok(rows.into_iter().flat_map(|o| o.made).flatten().collect())
    }

    /// Threads whose latest outcome nobody has looked for documents in, the
    /// latest first. What broke off handed nothing over.
    pub async fn outcomes_not_looked_into(&self, limit: u32) -> Result<Vec<(ThreadId, String)>> {
        self.rows(
            "SELECT o.thread_id, o.run_id FROM orch_outcomes o \
             WHERE o.made IS NULL AND o.source != 'error' \
               AND NOT EXISTS (SELECT 1 FROM orch_outcomes n WHERE n.thread_id = o.thread_id \
                 AND (n.created_at > o.created_at \
                   OR (n.created_at = o.created_at AND n.rowid > o.rowid))) \
             ORDER BY o.created_at DESC LIMIT ?1",
            vec![Value::Integer(i64::from(limit))],
            |r| {
                let mut c = Cols::new(r);
                Ok((ThreadId::new(c.text()?)?, c.text()?))
            },
        )
        .await
    }

    /// Latest recorded outcome for one thread.
    pub async fn latest_outcome(&self, thread: &ThreadId) -> Result<Option<OutcomeRecord>> {
        self.row(
            &format!(
                "SELECT {COLUMNS} {FROM} WHERE o.thread_id = ?1 \
                 ORDER BY o.created_at DESC, o.rowid DESC LIMIT 1"
            ),
            vec![s(thread.as_str())],
            read_outcome,
        )
        .await
    }

    /// Whether an outcome already exists for `(thread_id, run_id)`.
    pub async fn has_outcome(&self, thread: &ThreadId, run_id: &str) -> Result<bool> {
        let count: Option<i64> = self
            .row(
                "SELECT 1 FROM orch_outcomes WHERE thread_id = ?1 AND run_id = ?2 LIMIT 1",
                vec![s(thread.as_str()), s(run_id)],
                |r| Cols::new(r).int(),
            )
            .await?;
        Ok(count.is_some())
    }

    /// Threads that finished or broke off something and have no outcome at
    /// all, the latest first: what ended before outcomes were written.
    pub async fn threads_without_outcome(&self, limit: u32) -> Result<Vec<ThreadId>> {
        self.rows(
            "SELECT u.thread_id FROM orch_turns u \
             JOIN orch_threads t ON t.thread_id = u.thread_id \
             WHERE u.status IN ('completed', 'failed', 'interrupted') \
               AND NOT EXISTS (SELECT 1 FROM orch_outcomes o WHERE o.thread_id = u.thread_id) \
             GROUP BY u.thread_id ORDER BY MAX(u.ended_at) DESC LIMIT ?1",
            vec![Value::Integer(i64::from(limit))],
            |r| Ok(ThreadId::new(Cols::new(r).text()?)?),
        )
        .await
    }

    /// Batch read of the latest outcome for every thread owned by `owner`.
    pub async fn latest_outcomes_for_owner(
        &self,
        owner: &crate::profiles::ProfileOwner,
    ) -> Result<HashMap<String, OutcomeRecord>> {
        let rows = self.outcomes_since(owner, Millis::MAX).await?;
        Ok(rows
            .into_iter()
            .map(|row| (row.thread_id.as_str().to_string(), row))
            .collect())
    }

    /// What came of the turns of `owner`'s threads, the newest first: the
    /// last of every thread, and every one written after `since`.
    pub async fn outcomes_since(
        &self,
        owner: &crate::profiles::ProfileOwner,
        since: Millis,
    ) -> Result<Vec<OutcomeRecord>> {
        self.rows(
            &format!(
                "SELECT {COLUMNS} {FROM} \
                 JOIN orch_threads t ON t.thread_id = o.thread_id \
                 WHERE t.tenant_id = ?1 AND t.user_id = ?2 AND (o.created_at > ?3 \
                   OR NOT EXISTS (SELECT 1 FROM orch_outcomes n WHERE n.thread_id = o.thread_id \
                     AND (n.created_at > o.created_at \
                       OR (n.created_at = o.created_at AND n.rowid > o.rowid)))) \
                 ORDER BY o.created_at DESC, o.rowid DESC"
            ),
            vec![
                s(owner.tenant_id.as_str()),
                s(owner.user_id.as_str()),
                since.into(),
            ],
            read_outcome,
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{harness, tid};

    #[test]
    fn bound_outcome_text_respects_utf8_and_sentence_breaks() {
        assert_eq!(bound_outcome_text("   \n\t  ", 280), None);
        let short = "Trimmed boot latency by 640 ms. Ready to merge.";
        assert_eq!(bound_outcome_text(short, 280).as_deref(), Some(short));

        let headed = "## What I found\n\nThe readings are complete.\nMarch misses a day.";
        assert_eq!(
            bound_outcome_text(headed, 280).as_deref(),
            Some("The readings are complete. March misses a day.")
        );
        assert_eq!(bound_outcome_text("# Done", 280).as_deref(), Some("# Done"));

        let two_sentences = "First sentence finishes cleanly right here. Second sentence keeps going well past the limit with extra words.";
        let cut = bound_outcome_text(two_sentences, 60).unwrap();
        assert_eq!(cut, "First sentence finishes cleanly right here.");
        let list =
            "I could not ask, the tool is missing. **For you:** 1. Switch it on in the settings";
        assert_eq!(
            bound_outcome_text(list, 56).as_deref(),
            Some("I could not ask, the tool is missing.")
        );

        // A dot inside a number or a name ends nothing, and a link to a file
        // is told by its words: "All three are in [Three quiet flats."
        let flats = "Two are near the station. All three are in \
                     [Three quiet flats.md](/workspace/Three%20quiet%20flats.md), 4.2 pages.";
        assert_eq!(
            bound_outcome_text(flats, 280).as_deref(),
            Some("Two are near the station. All three are in Three quiet flats.md, 4.2 pages.")
        );
        assert_eq!(
            bound_outcome_text(flats, 48).as_deref(),
            Some("Two are near the station.")
        );
        assert_eq!(
            bound_outcome_text("It freed 4.2 GB on the disk", 12).as_deref(),
            Some("It freed\u{2026}")
        );
        let page = "The page is up, see [the preview](https://example.test/a/b) for it";
        assert_eq!(bound_outcome_text(page, 280).as_deref(), Some(page));
        assert_eq!(
            bound_outcome_text(page, 34).as_deref(),
            Some("The page is up, see\u{2026}")
        );

        // Emoji/CJK multi-byte safety: never panics or splits code points.
        let emoji = "🚀 ".repeat(120);
        let bounded = bound_outcome_text(&emoji, 20).unwrap();
        assert!(bounded.chars().count() <= 20);
    }

    #[test]
    fn a_result_brings_what_could_follow_and_a_plain_answer_is_the_result() {
        let answer = "Result: Rue du Lac 4 is the one to see first, at 1,840.\n\
            Next: Write to the owner for a visit on Saturday.\nNext: none\n\
            Date: 2027-01-31 | deadline | Notice for the old flat\n\
            Date: 2027-01-31|Deadline|notice for the old flat\n\
            Date: 2027-01-20 | step | Compare the last three\n\
            Date: next Friday | appointment | Visit\nDate: 2027-01-08 | Visit\nDate: none";
        let note = read_result(answer).unwrap();
        assert_eq!(note.text, "Rue du Lac 4 is the one to see first, at 1,840.");
        assert_eq!(note.next, ["Write to the owner for a visit on Saturday"]);
        let notice = Dated::new("2027-01-31", "Notice for the old flat");
        assert_eq!(note.dates, [notice.unwrap()]);
        let plain = "Three flats fit. The cheapest has no lift.";
        let said = Note {
            text: plain.into(),
            ..Note::default()
        };
        assert_eq!(read_result(plain), Some(said));
        assert_eq!(read_result("  "), None);
    }

    #[tokio::test]
    async fn outcomes_are_written_once_per_run_and_latest_wins() {
        let h = harness().await;
        let store = h.engine.store();
        let thread = tid("out-1");

        let first = OutcomeRecord {
            thread_id: thread.clone(),
            run_id: "run-1".into(),
            text: "First answer summarized.".into(),
            source: OutcomeSource::TaskModel,
            created_at: 1_000,
            made: None,
            changed: None,
            next: Vec::new(),
        };
        assert!(store.record_outcome(&first).await.unwrap());
        // Duplicate write for the same (thread_id, run_id) is ignored.
        let dup = OutcomeRecord {
            text: "Should not overwrite.".into(),
            ..first.clone()
        };
        assert!(!store.record_outcome(&dup).await.unwrap());
        assert_eq!(
            store.latest_outcome(&thread).await.unwrap().unwrap().text,
            "First answer summarized."
        );

        // A failed second run writes an error outcome and becomes latest.
        let failed = OutcomeRecord {
            thread_id: thread.clone(),
            run_id: "run-2".into(),
            text: "Turn failed: provider rate limit exceeded.".into(),
            source: OutcomeSource::Error,
            created_at: 2_000,
            made: None,
            changed: None,
            next: Vec::new(),
        };
        assert!(store.record_outcome(&failed).await.unwrap());
        let latest = store.latest_outcome(&thread).await.unwrap().unwrap();
        assert_eq!(latest.run_id, "run-2");
        assert_eq!(latest.source, OutcomeSource::Error);
    }

    #[tokio::test]
    async fn the_last_of_each_thread_comes_with_all_since_a_moment() {
        let h = harness().await;
        let store = h.engine.store();
        for thread in ["a", "b"] {
            let scope = crate::tests::scope();
            h.engine
                .ensure_thread(&tid(thread), &scope, None)
                .await
                .unwrap();
        }
        let row = |thread: &str, run: &str, at| OutcomeRecord {
            thread_id: tid(thread),
            run_id: run.into(),
            text: format!("{thread} {run}"),
            source: OutcomeSource::Excerpt,
            created_at: at,
            made: None,
            changed: None,
            next: Vec::new(),
        };
        for record in [
            row("a", "r1", 10),
            row("a", "r2", 20),
            row("b", "r1", 5),
            // Two of one moment: the later written is the last.
            row("a", "r3", 30),
            row("a", "r4", 30),
        ] {
            assert!(store.record_outcome(&record).await.unwrap());
        }
        let owner = crate::profiles::ProfileOwner::from(&crate::tests::scope());
        let since = async |at| -> Vec<String> {
            let rows = store.outcomes_since(&owner, at).await.unwrap();
            rows.into_iter().map(|o| o.text).collect()
        };
        assert_eq!(since(Millis::MAX).await, ["a r4", "b r1"]);
        assert_eq!(since(15).await, ["a r4", "a r3", "a r2", "b r1"]);
        let latest = store.latest_outcomes_for_owner(&owner).await.unwrap();
        assert_eq!(latest["a"].text, "a r4");
        assert_eq!(latest.len(), 2);
    }

    /// Rows from before documents were kept say so by having none at all: they
    /// are looked into once, the latest of a thread alone.
    #[tokio::test]
    async fn what_a_turn_handed_over_is_kept_and_old_rows_are_looked_into_once() {
        let h = harness().await;
        let store = h.engine.store();
        let row = |thread: &str, run: &str, at, source, made| OutcomeRecord {
            thread_id: tid(thread),
            run_id: run.into(),
            text: "Done.".into(),
            source,
            created_at: at,
            made,
            changed: None,
            next: Vec::new(),
        };
        let slides = vec![MadeFile {
            name: "Slides, final.pdf".into(),
            path: "/home/sam/Slides, final.pdf".into(),
        }];
        for record in [
            row("new", "r1", 5, OutcomeSource::Excerpt, Some(slides.clone())),
            row("old", "r1", 1, OutcomeSource::Excerpt, None),
            row("old", "r2", 2, OutcomeSource::TaskModel, None),
            row("fell", "r1", 3, OutcomeSource::Error, None),
        ] {
            assert!(store.record_outcome(&record).await.unwrap());
        }
        let latest = |thread| async move {
            let row = store.latest_outcome(&tid(thread)).await.unwrap();
            row.unwrap().made
        };
        assert_eq!(latest("new").await, Some(slides.clone()));
        let open = store.outcomes_not_looked_into(10).await.unwrap();
        assert_eq!(open, [(tid("old"), "r2".to_string())]);
        assert!(store.record_made(&tid("old"), "r2", &slides).await.unwrap());
        assert!(!store.record_made(&tid("old"), "r2", &[]).await.unwrap());
        assert_eq!(latest("old").await, Some(slides));
        assert_eq!(store.outcomes_not_looked_into(10).await.unwrap(), []);
    }
}
