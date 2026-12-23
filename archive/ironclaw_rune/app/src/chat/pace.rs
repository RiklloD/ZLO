//! Paced streaming, after MonoCode's `reveal.rs` `PacedText` (MIT, see
//! `THIRD_PARTY_NOTICES.md`). The gateway delivers a reply in bursts; the
//! reader sees it at a steady rate instead: at least 120 characters a
//! second, catching up on a backlog within about 120 ms, always ending on a
//! whole word. Markdown's word reveal then lights each word up as it lands,
//! so a burst reads as words arriving one after another.
//!
//! The answer and the thought being written are paced alike: a live
//! thought's words come in at the same rate instead of whenever the
//! gateway's next burst lands.

use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

use zlo_client::transcript::Row;

/// Commit steps are at least this far apart. The caller's due time
/// (`chat::pace_tick` less `chat::PACE_SLACK`, 12.7 ms) is the one gate
/// that times steps; this one sits below it and only keeps two steps out of
/// one frame. Were it above the caller's gate, a frame the caller lets
/// through would reveal nothing and push the next step a frame later.
const STEP: Duration = Duration::from_millis(10);
/// A word still being typed is held back this long before it shows.
const HOLD: Duration = Duration::from_millis(90);
const FLOOR_CHARS_PER_SEC: f64 = 120.;
const CATCH_UP_SECS: f64 = 0.12;

struct Paced {
    target: String,
    shown: usize,
    position: f64,
    last: Instant,
    burst: Instant,
    /// The row last shown for this text and how much of it it showed: a
    /// step that reveals nothing new hands back the same row, so the fold
    /// downstream sees an unchanged pointer rather than a fresh copy.
    emitted: Option<(usize, Rc<Row>)>,
}

impl Paced {
    fn new(now: Instant) -> Self {
        Self {
            target: String::new(),
            shown: 0,
            position: 0.,
            last: now,
            burst: now,
            emitted: None,
        }
    }

    fn update(&mut self, text: &str, now: Instant) {
        if self.target == text {
            return;
        }
        if !text.starts_with(&self.target) {
            // Replaced, not extended: show it whole.
            self.emitted = None;
            self.target = text.to_string();
            self.shown = text.len();
            self.position = text.len() as f64;
        } else {
            self.target.push_str(&text[self.target.len()..]);
        }
        self.burst = now;
    }

    /// Everything in `text` counts as shown (the reader saw it whole), and
    /// the step clock restarts so the next words pace in from `now`.
    fn show_all(&mut self, text: &str, now: Instant) {
        if self.target != text {
            self.emitted = None;
        }
        self.target = text.to_string();
        self.shown = text.len();
        self.position = text.len() as f64;
        self.last = now;
        self.burst = now;
    }

    fn behind(&self) -> bool {
        self.shown < self.target.len()
    }

    fn step(&mut self, now: Instant, streaming: bool) {
        if !self.behind() || now.duration_since(self.last) < STEP {
            return;
        }
        let dt = now.duration_since(self.last).as_secs_f64();
        self.last = now;
        let len = self.target.len() as f64;
        let backlog = len - self.position;
        let advance = (FLOOR_CHARS_PER_SEC * dt).max(backlog * (1. - (-dt / CATCH_UP_SECS).exp()));
        self.position = (self.position + advance).min(len);
        let mut at = (self.position.ceil() as usize).min(self.target.len());
        while at < self.target.len() && !self.target.is_char_boundary(at) {
            at += 1;
        }
        // End on a word boundary; a half-typed last word waits for its
        // space unless the stream paused or ended.
        let end = self.target[at..]
            .char_indices()
            .find(|(_, c)| c.is_whitespace())
            .map(|(i, _)| at + i)
            .unwrap_or_else(|| {
                if !streaming || now.duration_since(self.burst) >= HOLD {
                    self.target.len()
                } else {
                    self.target
                        .char_indices()
                        .rev()
                        .find(|(_, c)| c.is_whitespace())
                        .map_or(0, |(i, c)| i + c.len_utf8())
                }
            });
        self.shown = self.shown.max(end);
    }
}

/// Paced text for every assistant reply and thought that is being written
/// or still catching up. History never enters it, so a reopened thread
/// shows at once.
#[derive(Default)]
pub(super) struct Pacer {
    replies: HashMap<String, Paced>,
    /// The rows handed out last, to tell the caller whether this step
    /// changed anything (by pointer: no text is compared).
    last: Option<Rc<Vec<Rc<Row>>>>,
}

/// What one pacer step shows.
pub(super) struct Shown {
    /// The rows as the reader should see them now. Rows the pacer leaves
    /// alone are the caller's own `Rc`s; when none is cut, this is the
    /// caller's list itself.
    pub rows: Rc<Vec<Rc<Row>>>,
    /// Text is still behind: the caller keeps frames coming.
    pub behind: bool,
    /// Something differs from the rows the last step showed.
    pub changed: bool,
}

/// Whether two row lists show the same rows, by pointer.
pub(super) fn same_rows(a: &[Rc<Row>], b: &[Rc<Row>]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| Rc::ptr_eq(x, y))
}

/// The text of a row the pacer reveals, and whether it is still being
/// written. A thought carries no flag of its own: the one being written is
/// the live run's last row.
fn paceable(row: &Row, tail_live: bool) -> Option<(&str, &str, bool)> {
    match row {
        Row::Assistant {
            key,
            text,
            streaming,
        } => Some((key, text, *streaming)),
        Row::Thinking { key, text } => Some((key, text, tail_live)),
        _ => None,
    }
}

/// `row` with its text cut to what the reader sees now.
fn with_text(row: &Rc<Row>, shown: String) -> Rc<Row> {
    match &**row {
        Row::Assistant { key, .. } => Rc::new(Row::Assistant {
            key: key.clone(),
            text: shown,
            streaming: true,
        }),
        Row::Thinking { key, .. } => Rc::new(Row::Thinking {
            key: key.clone(),
            text: shown,
        }),
        _ => Rc::clone(row),
    }
}

impl Pacer {
    /// Rows as the reader should see them now, whether any text is still
    /// behind (the caller keeps frames coming while it is) and whether
    /// anything changed since the last step. `live`: a run is in flight, so
    /// its last row may be a thought being written.
    pub(super) fn apply(
        &mut self,
        rows: &Rc<Vec<Rc<Row>>>,
        live: bool,
        now: Instant,
        reduced: bool,
    ) -> Shown {
        let (out, behind) = self.step(rows, live, now, reduced);
        let changed = self
            .last
            .as_ref()
            .is_none_or(|last| !Rc::ptr_eq(last, &out) && !same_rows(last, &out));
        self.last = Some(Rc::clone(&out));
        Shown {
            rows: out,
            behind,
            changed,
        }
    }

    fn step(
        &mut self,
        rows: &Rc<Vec<Rc<Row>>>,
        live: bool,
        now: Instant,
        reduced: bool,
    ) -> (Rc<Vec<Rc<Row>>>, bool) {
        let last = rows.len().saturating_sub(1);
        if reduced {
            // Nobody watches it type: the text lands whole. What is being
            // written is kept as shown in full, so coming back to the window
            // paces only the words that arrive after, instead of blanking
            // and re-typing everything.
            let mut writing = Vec::new();
            for (ix, row) in rows.iter().enumerate() {
                let Some((key, text, true)) = paceable(row, live && ix == last) else {
                    continue;
                };
                let paced = self
                    .replies
                    .entry(key.to_string())
                    .or_insert_with(|| Paced::new(now));
                paced.show_all(text, now);
                writing.push(key.to_string());
            }
            self.replies.retain(|key, _| writing.contains(key));
            return (Rc::clone(rows), false);
        }
        let mut out: Option<Vec<Rc<Row>>> = None;
        let mut behind = false;
        let mut seen = Vec::new();
        let mut writing = Vec::new();
        for (ix, row) in rows.iter().enumerate() {
            let Some((key, text, streaming)) = paceable(row, live && ix == last) else {
                continue;
            };
            if !streaming && !self.replies.contains_key(key) {
                continue;
            }
            let paced = self
                .replies
                .entry(key.to_string())
                .or_insert_with(|| Paced::new(now));
            paced.update(text, now);
            paced.step(now, streaming);
            seen.push(key.to_string());
            if streaming {
                writing.push(key.to_string());
            }
            if !streaming && !paced.behind() {
                continue;
            }
            behind |= paced.behind();
            // The same cut as last step: hand back the same row.
            let cut = match &paced.emitted {
                Some((shown, cut)) if *shown == paced.shown => Rc::clone(cut),
                _ => {
                    // `shown` lands on a char boundary (`Paced::step`).
                    let text = paced.target.get(..paced.shown).unwrap_or_default();
                    let cut = with_text(row, text.to_string());
                    paced.emitted = Some((paced.shown, Rc::clone(&cut)));
                    cut
                }
            };
            let out = out.get_or_insert_with(|| rows.to_vec());
            out[ix] = cut;
        }
        self.replies
            .retain(|key, paced| seen.contains(key) && (paced.behind() || writing.contains(key)));
        let out = out.map_or_else(|| Rc::clone(rows), Rc::new);
        (out, behind)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shared(rows: &[Row]) -> Rc<Vec<Rc<Row>>> {
        Rc::new(rows.iter().cloned().map(Rc::new).collect())
    }

    /// One step over plain rows: what shows, and whether text is behind.
    fn step(
        pacer: &mut Pacer,
        rows: &[Row],
        live: bool,
        now: Instant,
        reduced: bool,
    ) -> (Vec<Row>, bool) {
        let shown = pacer.apply(&shared(rows), live, now, reduced);
        (
            shown.rows.iter().map(|r| (**r).clone()).collect(),
            shown.behind,
        )
    }

    fn reply(text: &str, streaming: bool) -> Vec<Row> {
        vec![Row::Assistant {
            key: "a".into(),
            text: text.into(),
            streaming,
        }]
    }

    fn shown(rows: &[Row]) -> &str {
        match &rows[0] {
            Row::Assistant { text, .. } => text,
            _ => "",
        }
    }

    /// A row the pacer tracks steps whenever the caller's due time lets a
    /// frame through (a tick less `chat::PACE_SLACK`, 12.7 ms at 60 Hz): its
    /// own gate never turns that frame away. At 14 ms it did, and the frame
    /// revealed nothing while the caller still moved its deadline on.
    #[test]
    fn a_tracked_row_steps_at_the_callers_earliest_due_time() {
        let mut pacer = Pacer::default();
        let t0 = Instant::now();
        let rows = reply(&"word ".repeat(200), true);
        step(&mut pacer, &rows, true, t0, false);
        let at = t0 + Duration::from_millis(20);
        let (first, _) = step(&mut pacer, &rows, true, at, false);
        let due = crate::chat::pace_tick(false) - Duration::from_micros(4_000);
        let (next, behind) = step(&mut pacer, &rows, true, at + due, false);
        assert!(behind, "text still behind");
        assert!(
            shown(&next).len() > shown(&first).len(),
            "the step at the caller's due time showed more"
        );
    }

    #[test]
    fn a_burst_is_revealed_word_by_word_then_settles() {
        let mut pacer = Pacer::default();
        let t0 = Instant::now();
        let rows = reply("one two three four five six seven eight nine ten", true);
        let (first, behind) = step(&mut pacer, &rows, true, t0, false);
        assert!(behind);
        assert_eq!(shown(&first), "");
        let (mid, _) = step(
            &mut pacer,
            &rows,
            true,
            t0 + Duration::from_millis(60),
            false,
        );
        let mid = shown(&mid).to_string();
        assert!(!mid.is_empty() && mid.len() < 48, "{mid:?}");
        let full = "one two three four five six seven eight nine ten";
        assert!(
            full[mid.len()..].starts_with(' '),
            "ends on a word: {mid:?}"
        );
        let done = reply("one two three four five six seven eight nine ten", false);
        let mut t = t0 + Duration::from_millis(60);
        for _ in 0..100 {
            t += Duration::from_millis(33);
            if !step(&mut pacer, &done, false, t, false).1 {
                break;
            }
        }
        let done = shared(&done);
        let last = pacer.apply(&done, false, t + Duration::from_millis(33), false);
        assert!(!last.behind);
        assert!(
            Rc::ptr_eq(&last.rows, &done),
            "a settled reply renders as is"
        );
    }

    #[test]
    fn history_is_never_paced() {
        let mut pacer = Pacer::default();
        let rows = reply("an old answer", false);
        let (out, behind) = step(&mut pacer, &rows, false, Instant::now(), false);
        assert!(!behind);
        assert_eq!(shown(&out), "an old answer");
    }

    fn thought(text: &str) -> Row {
        Row::Thinking {
            key: "t".into(),
            text: text.into(),
        }
    }

    fn text_of(row: &Row) -> &str {
        match row {
            Row::Assistant { text, .. } | Row::Thinking { text, .. } => text,
            _ => "",
        }
    }

    /// Tokens of `chunk` bytes every `every`, stepped once per 60 Hz frame
    /// for `secs`: the worst time any byte waited between arriving and
    /// showing, for the row `pick` takes out of each frame's rows.
    fn worst_wait(
        rows_for: impl Fn(&str) -> Vec<Row>,
        live: bool,
        pick: usize,
        every: Duration,
        secs: f64,
    ) -> Duration {
        let mut pacer = Pacer::default();
        let t0 = Instant::now();
        let frame = Duration::from_micros(16_667);
        let mut target = String::new();
        let mut arrived: Vec<Instant> = Vec::new();
        let mut next_token = t0;
        let mut worst = Duration::ZERO;
        let mut shown_len = 0usize;
        let mut t = t0;
        while t.duration_since(t0).as_secs_f64() < secs {
            while next_token <= t {
                let word = format!("w{} ", arrived.len() % 10);
                for _ in 0..word.len() {
                    arrived.push(next_token);
                }
                target.push_str(&word);
                next_token += every;
            }
            let rows = rows_for(&target);
            let (out, _) = step(&mut pacer, &rows, live, t, false);
            let now_len = text_of(&out[pick]).len();
            for at in &arrived[shown_len..now_len] {
                worst = worst.max(t.duration_since(*at));
            }
            shown_len = shown_len.max(now_len);
            t += frame;
        }
        worst
    }

    #[test]
    fn a_steady_stream_shows_each_word_within_a_few_frames() {
        // ~100 tokens a second in 33 ms bursts (what the gateway now sends).
        let worst = worst_wait(
            |text| reply(text, true),
            true,
            0,
            Duration::from_millis(10),
            2.0,
        );
        eprintln!("steady stream: worst arrival-to-shown wait {worst:?}");
        assert!(
            worst <= Duration::from_millis(200),
            "a word waited {worst:?} between arriving and showing"
        );
    }

    #[test]
    fn the_thought_being_written_is_paced_like_the_answer() {
        let mut pacer = Pacer::default();
        let t0 = Instant::now();
        let rows = vec![thought("one two three four five six seven eight nine ten")];
        let (first, behind) = step(&mut pacer, &rows, true, t0, false);
        assert!(behind, "a live thought's burst is revealed, not dropped in");
        assert_eq!(text_of(&first[0]), "");
        let (mid, _) = step(
            &mut pacer,
            &rows,
            true,
            t0 + Duration::from_millis(40),
            false,
        );
        let mid = text_of(&mid[0]).to_string();
        assert!(!mid.is_empty() && mid.len() < 48, "{mid:?}");
        // The thought ends (a tool row follows): it finishes its reveal,
        // then renders as is.
        let mut after = rows.clone();
        after.push(Row::System {
            key: "s".into(),
            text: "next".into(),
        });
        let mut t = t0 + Duration::from_millis(40);
        for _ in 0..100 {
            t += Duration::from_millis(16);
            if !step(&mut pacer, &after, true, t, false).1 {
                break;
            }
        }
        let after = shared(&after);
        let last = pacer.apply(&after, true, t + Duration::from_millis(16), false);
        assert!(!last.behind);
        assert!(Rc::ptr_eq(&last.rows, &after));
    }

    #[test]
    fn a_finished_thought_is_never_revealed_again() {
        let mut pacer = Pacer::default();
        let rows = vec![
            thought("an old thought"),
            Row::System {
                key: "s".into(),
                text: "after".into(),
            },
        ];
        let (out, behind) = step(&mut pacer, &rows, true, Instant::now(), false);
        assert!(!behind);
        assert_eq!(text_of(&out[0]), "an old thought");
        // Nor when no run is live, even as the last row.
        let done = [thought("done")];
        let (out, behind) = step(&mut pacer, &done, false, Instant::now(), false);
        assert!(!behind);
        assert_eq!(text_of(&out[0]), "done");
    }

    #[test]
    fn coming_back_from_the_background_paces_only_what_is_new() {
        let mut pacer = Pacer::default();
        let t0 = Instant::now();
        let early = "one two three four five six seven eight nine ten";
        // Streaming starts in front, then the window goes to the background
        // (reduced): the text lands whole while nobody watches.
        let rows = reply(early, true);
        let _ = step(&mut pacer, &rows, true, t0, false);
        let (out, behind) = step(&mut pacer, &rows, true, t0, true);
        assert!(!behind);
        assert_eq!(shown(&out), early);
        // Back in front: what already showed stays; only new words pace in.
        let later = format!("{early} eleven twelve thirteen fourteen");
        let rows = reply(&later, true);
        let (out, behind) = step(
            &mut pacer,
            &rows,
            true,
            t0 + Duration::from_millis(16),
            false,
        );
        assert!(behind, "the new words are paced");
        assert!(
            shown(&out).starts_with(early),
            "refocus must not blank and re-type the reply: {:?}",
            shown(&out)
        );
        // The same for a thought being written.
        let mut pacer = Pacer::default();
        let thinking = vec![thought(early)];
        let _ = step(&mut pacer, &thinking, true, t0, true);
        let (out, _) = step(
            &mut pacer,
            &thinking,
            true,
            t0 + Duration::from_millis(16),
            false,
        );
        assert_eq!(text_of(&out[0]), early);
    }

    /// A step that reveals nothing new (a word held back while it is being
    /// typed) reports no change and hands back the very rows it showed, so
    /// the caller skips the fold and the view.
    #[test]
    fn a_step_that_reveals_nothing_reports_no_change() {
        let mut pacer = Pacer::default();
        let t0 = Instant::now();
        let history = Row::User {
            key: "u".into(),
            text: "question".into(),
            pending: false,
            attachments: Vec::new(),
            steer: None,
            scheduled: None,
        };
        let rows = shared(&[history, reply("one two thr", true).remove(0)]);
        let first = pacer.apply(&rows, true, t0, false);
        assert!(first.changed, "the first step is always news");
        assert!(Rc::ptr_eq(&first.rows[0], &rows[0]), "history is shared");
        let mut t = t0;
        let mut last = first.rows;
        // Step until the held-back word is all that is left.
        for _ in 0..20 {
            t += Duration::from_millis(16);
            let shown = pacer.apply(&rows, true, t, false);
            if !shown.changed {
                assert!(super::same_rows(&shown.rows, &last));
                assert!(Rc::ptr_eq(&shown.rows[1], &last[1]), "the same cut row");
                return;
            }
            last = shown.rows;
        }
        panic!("the word hold never produced an unchanged step");
    }
}
