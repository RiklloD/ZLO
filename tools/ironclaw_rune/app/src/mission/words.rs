//! How the garden says things: a state, a time, a profile's day, and a
//! result in one plain line.
//!
//! Agents write results as markdown: a heading, a paragraph, a table, a
//! list. A name has one line under it, so it says the first thing the result
//! states in plain words and leaves the document to the thread.

use rune::Color;
use zlo_client::mission::{
    MapEnvironment, MapProfile, MapProject, MapProjectState, MapTask, MapTaskState, MissionMap,
};

use super::optics;
use super::sky::{Sign, Tally};
use crate::design::Palette;

/// "4m", "2h 5m": how long something has run.
pub fn elapsed(since_ms: i64, now_ms: i64) -> String {
    let minutes = (now_ms.saturating_sub(since_ms) / 60_000).max(0);
    match minutes {
        0 => "under a minute".to_string(),
        m if m < 60 => format!("{m}m"),
        m if m % 60 == 0 => format!("{}h", m / 60),
        m => format!("{}h {}m", m / 60, m % 60),
    }
}

/// "14 min", "1 h 36 min", "3 days": how long something has gone on, said in
/// a sentence or at a row's end.
pub fn span(since_ms: i64, now_ms: i64) -> String {
    let minutes = (now_ms.saturating_sub(since_ms) / 60_000).max(0);
    match (minutes / 1440, minutes / 60, minutes % 60) {
        (0, 0, 0) => "under a minute".into(),
        (0, 0, m) => format!("{m} min"),
        (0, h, 0) => format!("{h} h"),
        (0, h, m) if h < 6 => format!("{h} h {m} min"),
        (0, h, _) => format!("{h} h"),
        (1, ..) => "a day".into(),
        (d, ..) => format!("{d} days"),
    }
}

/// The same at a row's end, where its name wants the room: "now", "14 min",
/// "5 h".
pub fn since(since_ms: i64, now_ms: i64) -> String {
    let minutes = now_ms.saturating_sub(since_ms) / 60_000;
    match minutes {
        ..=0 => "now".into(),
        60..1440 => format!("{} h", minutes / 60),
        _ => span(since_ms, now_ms),
    }
}

/// How long ago, inside a sentence: "a moment ago", "14 min ago", "yesterday".
pub fn while_ago(at: i64, now: i64) -> String {
    match now.saturating_sub(at) / 60_000 {
        ..=1 => "a moment ago".into(),
        minutes @ 2..360 => format!("{} ago", span(now - minutes * 60_000, now)),
        _ => since_day(at, now),
    }
}

/// How a task or project stands, in one plain line, and what that means.
/// `raised` is when it began to wait on the person.
pub struct Standing {
    pub said: String,
    pub sign: Sign,
}

/// How a task stands.
pub fn task_standing(task: &MapTask, raised: Option<i64>, now: i64) -> Standing {
    let sign = Sign::of_task(task.state);
    let last = task.last_activity_at;
    let said = match task.state {
        MapTaskState::Queued if away(&task.runs_on) => heard_of(last, now),
        MapTaskState::Queued => "Not started yet".to_string(),
        MapTaskState::Working => for_since("Working", task.working_since, now),
        MapTaskState::NeedsYou => for_since("Waiting on you", raised, now),
        MapTaskState::Limited => "Waiting for the provider".into(),
        MapTaskState::NewResult | MapTaskState::Done => format!("Finished {} ago", span(last, now)),
        MapTaskState::Broken => format!("Stopped on an error {} ago", span(last, now)),
    };
    Standing { said, sign }
}

/// How a project stands; `sign` is what its moon says.
pub fn project_standing(
    project: &MapProject,
    sign: Sign,
    raised: Option<i64>,
    now: i64,
) -> Standing {
    let last = project.last_activity_at;
    let since = project
        .working_since
        .or_else(|| project.tasks.iter().filter_map(|t| t.working_since).min());
    let said = match (sign, project.state) {
        (Sign::Asks, _) => for_since("Waiting on you", raised, now),
        (Sign::Broken, _) => format!("Stopped on an error {} ago", span(last, now)),
        (Sign::Working, _) => for_since("Working", since, now),
        (Sign::News, _) | (_, MapProjectState::CompleteRead | MapProjectState::CompleteUnread) => {
            format!("Finished {} ago", span(last, now))
        }
        (_, MapProjectState::Parked) => format!("Idle for {}", span(last, now)),
        _ if away(&project.runs_on) => heard_of(last, now),
        _ => "Nothing is running".into(),
    };
    Standing { said, sign }
}

fn away(on: &Option<MapEnvironment>) -> bool {
    on.as_ref().is_some_and(|e| !e.reachable)
}

/// What can be said of work that was going on where nobody answers.
fn heard_of(last: i64, now: i64) -> String {
    format!("Last heard of {} ago", span(last, now))
}

fn for_since(what: &str, since: Option<i64>, now: i64) -> String {
    match since {
        Some(since) => format!("{what} for {}", span(since, now)),
        None => what.to_string(),
    }
}

pub fn task_label(task: &MapTask) -> &'static str {
    match task.state {
        MapTaskState::Queued if away(&task.runs_on) => "Away",
        state => task_state_label(state),
    }
}

fn task_state_label(state: MapTaskState) -> &'static str {
    match state {
        MapTaskState::Queued => "Queued",
        MapTaskState::Working => "Working",
        MapTaskState::NeedsYou => "Waiting on you",
        MapTaskState::Limited => "Waiting for the provider",
        MapTaskState::NewResult => "New result",
        MapTaskState::Done => "Done",
        MapTaskState::Broken => "Stopped on an error",
    }
}

/// The ink a sign is written in: lime waits on the person, red is broken,
/// the rest is plain.
pub fn sign_ink(p: &Palette, sign: Sign) -> Color {
    match sign {
        Sign::Asks => optics::orange(p),
        Sign::Broken => optics::crimson(p),
        Sign::News => p.text,
        Sign::Working | Sign::Still => p.text_muted,
    }
}

/// What a profile's day comes to, strongest first: "2 wait on you",
/// "1 stopped", "3 working", "1 new", "2 idle".
pub fn status(tally: Tally, profile: &MapProfile) -> Vec<(String, Sign)> {
    let mut parts = Vec::new();
    match tally.asks {
        0 => {}
        1 => parts.push(("1 waits on you".to_string(), Sign::Asks)),
        n => parts.push((format!("{n} wait on you"), Sign::Asks)),
    }
    if tally.broken > 0 {
        parts.push((format!("{} stopped", tally.broken), Sign::Broken));
    }
    if tally.news > 0 {
        parts.push((format!("{} new", tally.news), Sign::News));
    }
    if tally.working > 0 {
        parts.push((format!("{} working", tally.working), Sign::Working));
    }
    if tally.idle > 0 {
        parts.push((format!("{} idle", tally.idle), Sign::Still));
    }
    if parts.is_empty() {
        let line = if !profile.projects.is_empty() {
            "All read".to_string()
        } else if profile.settled_count == 0 {
            "No goal yet".to_string()
        } else {
            "Quiet".to_string()
        };
        parts.push((line, Sign::Still));
    }
    parts
}

/// The line under a planet's name: at most two things it has to say, and
/// nothing at all when it is quiet.
pub fn under(tally: Tally, profile: &MapProfile) -> Vec<(String, Sign)> {
    let mut parts = status(tally, profile);
    parts.retain(|(_, sign)| tally.sign() != Sign::Still && *sign != Sign::Still);
    parts.truncate(2);
    parts
}

fn asked_of(map: &MissionMap, thread_id: &str) -> Option<String> {
    map.attention
        .iter()
        .find(|a| a.thread_id == thread_id)
        .map(|a| brief(&a.question))
        .filter(|q| !q.is_empty())
}

/// What an agent is doing right now, as it is said: a command keeps its
/// stars and quotes, which are no Markdown.
pub(super) fn doing(verb: &str) -> String {
    clip(verb.trim().to_string(), BRIEF_MAX)
}

/// The live words of a project: its own agent's, else its busiest task's.
pub(super) fn live_verb(project: &MapProject) -> Option<&String> {
    project.live_verb.as_ref().or_else(|| {
        let tasks = project.tasks.iter();
        let working = tasks.filter(|t| t.state == MapTaskState::Working);
        let busiest = working.max_by_key(|t| t.activity_seq)?;
        busiest.live_verb.as_ref()
    })
}

fn working(verb: Option<&String>, since: Option<i64>, now: i64) -> String {
    match (verb, since) {
        (Some(verb), _) => doing(verb),
        (None, Some(since)) => format!("Working, {}", elapsed(since, now)),
        (None, None) => "Working".into(),
    }
}

/// The line under a task's name: what it asks, does or found.
pub fn task_line(map: &MissionMap, task: &MapTask, now: i64) -> Option<String> {
    let line = match task.state {
        MapTaskState::Working => Some(working(task.live_verb.as_ref(), task.working_since, now)),
        MapTaskState::NeedsYou => {
            Some(asked_of(map, &task.thread_id).unwrap_or_else(|| "Waiting on you".into()))
        }
        MapTaskState::NewResult => task.outcome.as_deref().map(brief).filter(|x| !x.is_empty()),
        MapTaskState::Limited | MapTaskState::Broken => Some(task_state_label(task.state).into()),
        MapTaskState::Queued | MapTaskState::Done => None,
    };
    on(line, task.runs_on.as_ref())
}

/// The line under a project's name.
pub fn project_line(
    map: &MissionMap,
    project: &MapProject,
    sign: Sign,
    now: i64,
) -> Option<String> {
    let line = match sign {
        Sign::Asks => map
            .attention
            .iter()
            .find(|a| a.root_thread_id == project.project_id)
            .map(|a| brief(&a.question))
            .filter(|q| !q.is_empty())
            .or(Some("Waiting on you".into())),
        Sign::Broken => Some("Stopped on an error".into()),
        Sign::News => project
            .outcome
            .as_deref()
            .map(brief)
            .filter(|x| !x.is_empty())
            .or(Some("New result".into())),
        Sign::Working => {
            let verb = live_verb(project);
            let since = project
                .working_since
                .or_else(|| project.tasks.iter().filter_map(|t| t.working_since).min());
            Some(working(verb, since, now))
        }
        Sign::Still => match project.state {
            MapProjectState::Parked => Some("Idle".into()),
            _ => project
                .outcome
                .as_deref()
                .map(brief)
                .filter(|x| !x.is_empty()),
        },
    };
    on(line, project.runs_on.as_ref())
}

/// Work on a linked computer says where it runs, and before anything else
/// that the computer is away: what is known of it is from before.
fn on(line: Option<String>, computer: Option<&MapEnvironment>) -> Option<String> {
    match (line, computer) {
        (_, Some(c)) if !c.reachable => Some(format!("{} is away", c.label)),
        (Some(line), Some(c)) => Some(format!("{line} · on {}", c.label)),
        (None, Some(c)) => Some(format!("On {}", c.label)),
        (line, None) => line,
    }
}

/// The most characters a one-line result takes before it ends in "…".
const BRIEF_MAX: usize = 120;
/// The most characters the few lines under a hovered name take.
const GIST_MAX: usize = 220;

/// What a markdown line is to the map.
enum Line<'a> {
    /// Prose, or a list item's words.
    Words(&'a str),
    /// A heading's words: used only when the result states nothing else.
    Heading(&'a str),
    /// A table row, a rule, a code fence, or nothing.
    Skip,
}

fn classify(raw: &str) -> Line<'_> {
    let line = raw.trim();
    if line.is_empty() || line.starts_with("```") || line.starts_with('|') {
        return Line::Skip;
    }
    // A rule or a table's dashes: no letters or digits in it.
    if !line.chars().any(char::is_alphanumeric) {
        return Line::Skip;
    }
    let heading = line.trim_start_matches('#');
    if heading.len() < line.len() && heading.starts_with(' ') {
        return Line::Heading(heading.trim());
    }
    let line = line.trim_start_matches("> ");
    let item = line
        .strip_prefix("- ")
        .or_else(|| line.strip_prefix("* "))
        .or_else(|| line.strip_prefix("+ "))
        .unwrap_or(line);
    Line::Words(item.trim())
}

/// `line` without the marks markdown wraps words in, its spaces collapsed.
/// A link is said by its words or its site, and a file by its name.
fn plain(line: &str) -> String {
    // What the gateway takes out of a path of its own computer.
    let line = unlinked(&line.replace("[REDACTED_HOST_PATH]", "…"));
    let line = named(&line);
    let bare: String = line.chars().filter(|c| !matches!(c, '*' | '`')).collect();
    let words = bare.split_whitespace().map(below_roots).map(address);
    words.collect::<Vec<_>>().join(" ")
}

/// A path without the root an agent on ZLO's own loop has it under: its
/// workspace, or the folder its conversation works in.
fn below_roots(word: &str) -> &str {
    let roots = ["/workspace/", "/project/"];
    let mut rest = roots.iter().filter_map(|root| word.strip_prefix(root));
    rest.next().unwrap_or(word)
}

/// A path in backticks as the name it ends in, which may hold spaces.
fn named(line: &str) -> String {
    let parts = line.split('`').enumerate().map(|(i, part)| {
        let path = i % 2 == 1 && (part.starts_with('/') || part.starts_with("~/"));
        let name = part.rsplit('/').next().filter(|n| path && n.contains('.'));
        name.unwrap_or(part)
    });
    parts.collect::<Vec<_>>().join("`")
}

/// `[words](where)` as its words.
fn unlinked(line: &str) -> String {
    let (mut out, mut rest) = (String::with_capacity(line.len()), line);
    while let Some((before, link)) = rest.split_once('[') {
        let parts = link
            .split_once("](")
            .filter(|(words, _)| !words.contains(['[', ']']))
            .and_then(|(words, to)| Some((words, to.split_once(')')?.1)));
        // A picture is no words at all.
        out.push_str(match parts {
            Some(_) => before.strip_suffix('!').unwrap_or(before),
            None => before,
        });
        match parts {
            Some((_, after)) if before.ends_with('!') => rest = after,
            Some((words, after)) => {
                out.push_str(words);
                rest = after;
            }
            None => {
                out.push('[');
                rest = link;
            }
        }
    }
    out.push_str(rest);
    out
}

/// A web address as its site, a long path as the file it ends in; the marks
/// around it stay, and any other word is itself.
fn address(word: &str) -> String {
    let core = word.trim_matches(|c| "()<>\"'\u{201c}\u{201d},;:.!?".contains(c));
    let short = match core
        .strip_prefix("https://")
        .or_else(|| core.strip_prefix("http://"))
    {
        Some(site) => {
            let host = site.split(['/', '?', '#']).next().unwrap_or(site);
            host.strip_prefix("www.").unwrap_or(host)
        }
        None if (core.starts_with('/') || core.starts_with("~/"))
            && core.matches('/').count() > 2 =>
        {
            let named = core.trim_end_matches('/');
            named.rsplit('/').next().unwrap_or(named)
        }
        None => return word.to_string(),
    };
    word.replacen(core, short, 1)
}

/// `words` in at most `max` characters: the whole sentences that fit, or, when
/// not even one does, up to a word's end with "…" after the cut.
fn clip(words: String, max: usize) -> String {
    if words.chars().count() <= max {
        return words;
    }
    let cut: String = words.chars().take(max).collect();
    let ends = cut.match_indices(['.', '!', '?']).map(|(i, _)| i + 1);
    let whole = ends.rev().find(|i| {
        // Not the dot of "21.12.", of "e.g. two" or of "No. 3".
        let next = cut[*i..].strip_prefix(' ');
        *i > max / 4 && next.is_some_and(|n| n.starts_with(char::is_uppercase))
    });
    if let Some(end) = whole {
        return cut[..end].to_string(); // safety: `end` follows an ASCII mark
    }
    let end = cut.rfind(' ').filter(|i| *i > max / 2).unwrap_or(cut.len());
    format!("{}…", cut[..end].trim_end_matches([',', ';', ':', '.']))
}

/// A line up to a heading that was run into it. (A long answer comes with
/// its line breaks gone, and where such a heading ends nobody can tell.)
fn before_heading(line: &str) -> &str {
    let mut from = 0;
    while let Some(i) = line[from..].find(" #") {
        let at = from + i; // safety: `find` gives the start of an ASCII match
        let (before, mark) = line.split_at(at);
        let after = mark[1..].trim_start_matches('#');
        // One alone may be anything ("C # too"), unless a sentence ended.
        let sure = mark.starts_with(" ##") || before.ends_with(['.', '!', '?', ':']);
        if sure && after.starts_with(' ') && !before.trim().is_empty() {
            return before;
        }
        from = at + 2;
    }
    line
}

/// The lines of `text` that state something, headings only when nothing
/// else does.
fn stated(text: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut heading = None;
    for raw in text.lines().map(before_heading) {
        match classify(raw) {
            Line::Words(w) => words.push(plain(w)),
            Line::Heading(h) => {
                heading.get_or_insert_with(|| plain(h));
            }
            Line::Skip => {}
        }
    }
    words.retain(|w| !w.is_empty());
    if words.is_empty() {
        words.extend(heading.filter(|h| !h.is_empty()));
    }
    words
}

/// One line of plain words for `text`: the first thing it states.
pub(super) fn brief(text: &str) -> String {
    let first = stated(text).into_iter().next().unwrap_or_default();
    clip(first, BRIEF_MAX)
}

/// The day something happened, as it follows "last at work": "today",
/// "yesterday", "on Wednesday", "on 3 November".
pub(super) fn since_day(at: i64, now: i64) -> String {
    use chrono::{Datelike, Local, TimeZone};
    let local = |ms: i64| Local.timestamp_millis_opt(ms).single();
    let (Some(then), Some(today)) = (local(at), local(now)) else {
        return "some time ago".into();
    };
    match (today.date_naive() - then.date_naive()).num_days() {
        d if d <= 0 => "today".into(),
        1 => "yesterday".into(),
        d if d < 7 => then.format("on %A").to_string(),
        _ if then.year() == today.year() => then.format("on %-d %B").to_string(),
        _ => then.format("in %B %Y").to_string(),
    }
}

/// The most a sentence said in large type runs to.
const LEAD_MAX: usize = 190;

/// `text` told aloud: its first sentence, and what follows it.
pub(super) fn told(text: &str) -> (String, Option<String>) {
    let all = stated(text).join(" ");
    let ends = all.match_indices(['.', '!', '?']).map(|(i, _)| i + 1);
    let end = ends.into_iter().find(|i| {
        // Not the dot of "21.12.", of "e.g. two" or of "No. 3".
        let next = all[*i..].strip_prefix(' '); // safety: after an ASCII mark
        *i > 12 && next.is_some_and(|n| n.starts_with(char::is_uppercase))
    });
    let Some(end) = end else {
        return (clip(all, LEAD_MAX), None);
    };
    let (first, rest) = all.split_at(end); // safety: after an ASCII mark
    let rest = clip(rest.trim().to_string(), GIST_MAX);
    (
        clip(first.to_string(), LEAD_MAX),
        Some(rest).filter(|r| !r.is_empty()),
    )
}

/// A short paragraph of plain words for `text`: what it states, run
/// together, for the lines under a hovered name and a sheet's headline.
pub(crate) fn gist(text: &str) -> String {
    clip(stated(text).join(" "), GIST_MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    const RESULT: &str = "## Zurich flats\n\nThe search ran against **six** portals.\n\n\
        | Listing | Rent |\n|---|---|\n| Wiedikon | 3,480 |\n\n- Two were `new`";

    #[test]
    fn how_long_ago_leaves_room_for_the_name() {
        let ago = |minutes: i64| since(0, minutes * 60_000);
        assert_eq!([0, 14, 65, 300].map(ago), ["now", "14 min", "1 h", "5 h"]);
        assert_eq!(ago(3 * 24 * 60), span(0, 3 * 24 * 3_600_000));
        assert_eq!(since(60_000, 0), "now", "a clock that runs ahead");
    }

    #[test]
    fn a_result_is_said_in_one_plain_line() {
        assert_eq!(brief(RESULT), "The search ran against six portals.");
        assert_eq!(
            brief("FEDORA_LIVE_OK\n\n(Ran on fedora.)"),
            "FEDORA_LIVE_OK"
        );
        assert_eq!(brief("# Only a heading"), "Only a heading");
        assert_eq!(brief("| a | b |\n|---|---|"), "");
        assert!(!brief(RESULT).contains('\n'));
    }

    #[test]
    fn a_link_is_said_by_its_words_or_its_site_and_a_file_by_its_name() {
        for (written, said) in [
            (
                "Merged as [PR 41](https://github.com/x/y/pull/41), see [a](b) too.",
                "Merged as PR 41, see a too.",
            ),
            (
                "The preview is up at https://www.techclub.dev/preview?x=1.",
                "The preview is up at techclub.dev.",
            ),
            (
                "It is in `/home/me/work/site/notes.md`, and in ~/notes.",
                "It is in notes.md, and in ~/notes.",
            ),
            (
                "In `/workspace/Garden report.md` and `~/My talks/May.pdf`.",
                "In Garden report.md and May.pdf.",
            ),
            (
                "Saved to /workspace/plan.md and /project/src/a.rs, `a/b` and /me/project/b stay.",
                "Saved to plan.md and src/a.rs, a/b and b stay.",
            ),
            (
                "The path `[REDACTED_HOST_PATH]` is a folder.",
                "The path … is a folder.",
            ),
            ("Take a[0] and [x] ![shot](/a/b.png)", "Take a[0] and [x]"),
            ("Half a [link](https://a.b", "Half a [link](https://a.b"),
            ("Either/or, 3 / 4 / 5 / 6", "Either/or, 3 / 4 / 5 / 6"),
        ] {
            assert_eq!(brief(written), said);
        }
    }

    #[test]
    fn a_heading_run_into_a_line_ends_it() {
        let flat = "The run worked. ## New finds **Two people, whole 3 to 3.";
        assert_eq!(gist(flat), "The run worked.");
        assert_eq!(told(flat), ("The run worked.".into(), None));
        assert_eq!(
            brief("Issue #12 is closed, C # too"),
            "Issue #12 is closed, C # too"
        );
        assert_eq!(brief("## Only a heading"), "Only a heading");
        assert_eq!(brief("  # Indented"), "Indented");
        assert_eq!(brief("Fixed é #é and #7"), "Fixed é #é and #7");
    }

    #[test]
    fn a_long_line_ends_at_a_word_with_an_ellipsis() {
        let long = "word ".repeat(80);
        let said = brief(&long);
        assert!(said.chars().count() <= BRIEF_MAX + 1);
        assert!(said.ends_with("word…"), "{said}");
    }

    #[test]
    fn what_is_too_long_ends_with_its_last_whole_sentence() {
        let said = "The most recent thing to finish is the **Zurich flats run for 21.12.2026**, \
            in the Default profile. It found 179 new listings, and 12 of them start in February.";
        assert_eq!(
            brief(said),
            "The most recent thing to finish is the Zurich flats run for 21.12.2026, \
             in the Default profile."
        );
        // An abbreviation is no end, and three words are not worth stopping at.
        let one = format!("It ran. Then {}", "e.g. more ".repeat(20));
        assert!(brief(&one).ends_with('…'), "{}", brief(&one));
    }

    #[test]
    fn a_result_is_told_as_a_sentence_and_the_rest() {
        let (lead, more) = told(RESULT);
        assert_eq!(lead, "The search ran against six portals.");
        assert_eq!(more.as_deref(), Some("Two were new"));
        let (lead, more) = told("The run of 21.12. found 179 listings. 12 start in May. All good.");
        assert_eq!(
            lead,
            "The run of 21.12. found 179 listings. 12 start in May."
        );
        assert_eq!(more.as_deref(), Some("All good."));
        assert_eq!(told("One thing."), ("One thing.".into(), None));
        assert_eq!(told(""), (String::new(), None));
    }

    #[test]
    fn the_gist_runs_what_is_stated_together_and_skips_tables() {
        let said = gist(RESULT);
        assert_eq!(said, "The search ran against six portals. Two were new");
        assert!(!said.contains('|'));
    }
}
