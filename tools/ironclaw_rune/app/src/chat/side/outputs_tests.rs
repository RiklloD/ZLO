use chrono::Duration;

use super::view::age;
use super::*;

const HOUR: i64 = 3_600_000;

fn file(path: &str, ago_ms: Option<i64>) -> Node {
    node(path, false, ago_ms)
}

fn node(path: &str, dir: bool, ago_ms: Option<i64>) -> Node {
    Node {
        name: path.rsplit('/').next().unwrap_or(path).into(),
        path: format!("{ROOT}/{path}"),
        dir,
        size: (!dir).then_some(10),
        modified: ago_ms.map(|ago| noon().timestamp_millis() - ago),
    }
}

/// Midday, so "an hour ago" is the same day wherever the test runs.
fn noon() -> DateTime<Local> {
    Local::now()
        .date_naive()
        .and_hms_opt(12, 0, 0)
        .and_then(|t| t.and_local_timezone(Local).single())
        .expect("noon exists")
}

fn state(top: Vec<Node>) -> OutputsState {
    let mut o = OutputsState {
        loaded: true,
        ..OutputsState::default()
    };
    o.children.insert(TOP.into(), top);
    o
}

fn shown(o: &OutputsState) -> Vec<String> {
    rows(o, noon())
        .into_iter()
        .map(|r| match r {
            Row::Heading(label) => format!("# {label}"),
            Row::Entry { node, depth, .. } => format!("{}{}", "  ".repeat(depth), node.name),
        })
        .collect()
}

#[test]
fn files_list_newest_first_under_day_headings() {
    let o = state(vec![
        file("old.md", Some(40 * 24 * HOUR)),
        file("b.md", Some(HOUR)),
        file("a.md", Some(2 * HOUR)),
        file("yesterday.md", Some(26 * HOUR)),
    ]);
    assert_eq!(
        shown(&o),
        [
            "# Today",
            "b.md",
            "a.md",
            "# Yesterday",
            "yesterday.md",
            "# Earlier",
            "old.md"
        ]
    );
}

#[test]
fn an_older_backend_without_times_lists_by_name_with_no_headings() {
    let o = state(vec![
        file("b.md", None),
        node("zeta", true, None),
        file("A.md", None),
    ]);
    assert_eq!(shown(&o), ["zeta", "A.md", "b.md"]);
}

#[test]
fn an_open_folder_lists_its_files_under_it() {
    let mut o = state(vec![
        node("reports", true, Some(HOUR)),
        file("a.md", Some(2 * HOUR)),
    ]);
    o.expanded.insert(format!("{ROOT}/reports"));
    o.children.insert(
        format!("{ROOT}/reports"),
        vec![file("reports/q3.md", Some(3 * HOUR))],
    );
    assert_eq!(shown(&o), ["# Today", "reports", "  q3.md", "a.md"]);
    // Shut, its files leave the list.
    o.expanded.clear();
    assert_eq!(shown(&o), ["# Today", "reports", "a.md"]);
}

#[test]
fn the_filter_searches_every_folder_and_ranks_names_that_start_with_it() {
    let mut o = state(vec![file("summary.md", Some(HOUR))]);
    o.index = Some(vec![
        file("summary.md", None),
        file("reports/q3_summary.md", None),
        file("sum/notes.txt", None),
        file("other.txt", None),
    ]);
    o.filter = TextEdit::new("  SUM ");
    let rows = rows(&o, noon());
    let found: Vec<(&str, Option<&str>)> = rows
        .iter()
        .filter_map(|r| match r {
            Row::Entry { node, within, .. } => Some((node.name.as_str(), within.as_deref())),
            Row::Heading(_) => None,
        })
        .collect();
    assert_eq!(
        found,
        [
            ("summary.md", None),
            ("q3_summary.md", Some("reports")),
            ("notes.txt", Some("sum")),
        ]
    );
}

#[test]
fn the_filter_searches_what_is_listed_until_the_index_lands() {
    let mut o = state(vec![
        file("chart.png", Some(HOUR)),
        file("notes.md", Some(HOUR)),
    ]);
    o.filter = TextEdit::new("chart");
    assert_eq!(shown(&o), ["chart.png"]);
}

#[test]
fn next_and_previous_step_through_the_listed_files_only() {
    let s = crate::chat::fixtures::test_state();
    let mut o = state(vec![
        file("a.md", Some(HOUR)),
        node("dir", true, Some(2 * HOUR)),
        file("b.md", Some(3 * HOUR)),
    ]);
    // The folders' list: its rows' order.
    o.mode = Mode::Files;
    o.opened_path = Some(format!("{ROOT}/a.md"));
    assert_eq!(
        neighbours(&s, &o),
        (None, Some(format!("{ROOT}/b.md"))),
        "folders are skipped, and the first file has none before it"
    );
    // A file opened from a link, not in the list, has no neighbours.
    o.opened_path = Some(format!("{ROOT}/elsewhere.md"));
    assert_eq!(neighbours(&s, &o), (None, None));
    // The shelf: its cards' order, newest first.
    o.mode = Mode::Shelf;
    o.opened_path = Some(format!("{ROOT}/b.md"));
    assert_eq!(neighbours(&s, &o), (Some(format!("{ROOT}/a.md")), None));
}

#[test]
fn only_files_changed_since_the_latest_turn_began_are_fresh() {
    let mut o = state(Vec::new());
    let now = noon().timestamp_millis();
    o.turn_started = Some(now - HOUR / 2);
    assert!(o.fresh(&file("new.md", Some(0))));
    assert!(!o.fresh(&file("old.md", Some(HOUR))));
    assert!(!o.fresh(&file("undated.md", None)));
    o.turn_started = None;
    assert!(
        !o.fresh(&file("new.md", Some(0))),
        "no turn yet, nothing is new"
    );
}

#[test]
fn a_change_falls_under_its_own_day() {
    let now = noon();
    let at = |days: i64| Some((now - Duration::days(days)).timestamp_millis());
    assert_eq!(bucket(at(0), now), "Today");
    assert_eq!(bucket(at(1), now), "Yesterday");
    assert_eq!(bucket(at(3), now), "This week");
    assert_eq!(bucket(at(9), now), "Earlier");
    assert_eq!(bucket(None, now), "Earlier");
}

#[test]
fn ages_stay_short() {
    let now = noon();
    let at = |secs: i64| now.timestamp_millis() - secs * 1000;
    assert_eq!(age(at(5), now), "now");
    assert_eq!(age(at(120), now), "2m");
    assert_eq!(age(at(3 * 3600), now), "3h");
    assert_eq!(age(at(2 * 86_400), now), "2d");
}

#[test]
fn a_match_names_the_folder_it_is_in() {
    assert_eq!(within("/workspace/a.md"), None);
    assert_eq!(
        within("/workspace/reports/q3/a.md").as_deref(),
        Some("reports/q3")
    );
}
