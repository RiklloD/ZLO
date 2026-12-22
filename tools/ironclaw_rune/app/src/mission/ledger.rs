//! Settled work, to look something up in or to leaf through: one planet's, or
//! everybody's when the person is at none. Newest first, by day, read a page
//! at a time from every computer that holds some and searched there
//! (`mission.ledger`), drawn with `El::virtual_rows` so thousands of rows
//! cost what a screenful does. From a row: read it (closing it comes back to
//! the list), put it back in the garden, or keep it there.

use std::collections::{BTreeMap, HashSet};

use rune::{Cursor, El, GrowthSpec, ScrollSpec, TextEdit, Tx, col, el, row, text};
use zlo_client::ClientError;
use zlo_client::mission::{
    MissionLedgerPage, MissionLedgerRequest, MissionLedgerRow, MissionSettleRequest,
};

use super::live::{self, Request, Who};
use super::pane::{self, Face, GUTTER, WORD_PAD, word};
use super::{optics, words};
use crate::state::State;

/// Rows asked for at a time.
const PAGE: u32 = 40;
/// What the list reckons with before a row is measured.
const ROW_H: f32 = 74.;
const DAY_H: f32 = 44.;
/// How near its end the list asks for older rows by itself.
const NEAR_END: f32 = 600.;
/// The planet at a row's start, when the list is everybody's.
const BALL: f32 = 14.;

/// What one computer holds of the history asked for, as far as it is read.
#[derive(Default)]
struct Shelf {
    rows: Vec<MissionLedgerRow>,
    next: Option<String>,
    total: u64,
    loading: bool,
    failed: bool,
}

pub struct Ledger {
    /// Whose it is; none: every profile's.
    pub profile_id: Option<String>,
    pub query: TextEdit,
    /// Every computer's rows as one list, newest first.
    pub rows: Vec<MissionLedgerRow>,
    /// Queries, numbered: a reply to an older one is dropped.
    pub asked: u64,
    shelves: BTreeMap<Who, Shelf>,
    /// Opened for this one: it is read as soon as it is found.
    wanted: Option<String>,
}

impl Ledger {
    fn loading(&self) -> bool {
        self.shelves.values().any(|x| x.loading)
    }

    fn more(&self) -> bool {
        self.shelves.values().any(|x| x.next.is_some())
    }

    fn total(&self) -> u64 {
        self.shelves.values().map(|x| x.total).sum()
    }

    /// Put the computers' rows together. A computer with more to tell is
    /// known only down to its oldest row: past that nothing is listed yet,
    /// so an older page never lands above what the person is reading.
    fn gather(&mut self) {
        let known = self
            .shelves
            .values()
            .filter(|x| x.next.is_some())
            .filter_map(|x| x.rows.last())
            .map(|r| r.settled_at)
            .max()
            .unwrap_or(i64::MIN);
        let mut seen = HashSet::new();
        let mut rows: Vec<MissionLedgerRow> = self
            .shelves
            .values()
            .flat_map(|x| &x.rows)
            .filter(|r| r.settled_at >= known)
            // A thread moved between computers is listed once.
            .filter(|r| seen.insert(r.thread_id.clone()))
            .cloned()
            .collect();
        rows.sort_by(|a, b| {
            b.settled_at
                .cmp(&a.settled_at)
                .then_with(|| a.thread_id.cmp(&b.thread_id))
        });
        self.rows = rows;
    }
}

/// One line of the list: a day heading or a settled project.
#[derive(Clone, Debug, PartialEq)]
enum Line {
    Day(String),
    Row(usize),
    More,
    /// Clear room under the last row, so it never ends on the frame.
    End,
}

/// The clear room under the ledger's last row.
const END_H: f32 = 22.;

fn day_of(ms: i64, now_ms: i64) -> String {
    use chrono::{Local, TimeZone};
    let day = |ms: i64| {
        Local
            .timestamp_millis_opt(ms)
            .single()
            .map(|t| t.date_naive())
    };
    match (day(ms), day(now_ms)) {
        (Some(d), Some(today)) if d == today => "Today".into(),
        (Some(d), Some(today)) if today.pred_opt() == Some(d) => "Yesterday".into(),
        (Some(d), _) => d.format("%A, %-d %B").to_string(),
        _ => "Earlier".into(),
    }
}

fn lines(ledger: &Ledger, now_ms: i64) -> Vec<Line> {
    let mut out = Vec::with_capacity(ledger.rows.len() + 8);
    let mut last: Option<String> = None;
    for (i, row) in ledger.rows.iter().enumerate() {
        let day = day_of(row.settled_at, now_ms);
        if last.as_ref() != Some(&day) {
            out.push(Line::Day(day.clone()));
            last = Some(day);
        }
        out.push(Line::Row(i));
    }
    if ledger.more() {
        out.push(Line::More);
    }
    if !out.is_empty() {
        out.push(Line::End);
    }
    out
}

/// Open the history of `profile_id` (a press on its core, `l` at the
/// profile), or everybody's.
pub fn open(s: &mut State, profile_id: Option<&str>, tx: &mut Tx) {
    tx.animated();
    if let Some(id) = profile_id
        && !s
            .mission
            .store
            .map
            .profiles
            .iter()
            .any(|p| p.profile_id == id)
    {
        return;
    }
    super::sheet::close(s);
    s.mission.drawer = None;
    s.mission.selected = None;
    if let Some(id) = profile_id
        && s.mission.focus.as_deref() != Some(id)
    {
        super::focus_profile(s, id);
    }
    let mut query = TextEdit::new("");
    query.focused = false;
    s.mission.ledger = Some(Ledger {
        profile_id: profile_id.map(str::to_string),
        query,
        rows: Vec::new(),
        asked: 0,
        shelves: BTreeMap::new(),
        wanted: None,
    });
    ask(s);
}

/// Open the history on one project in it, and that project's sheet over it
/// ([`bring`]).
pub(super) fn open_on(s: &mut State, profile_id: Option<&str>, thread_id: &str, tx: &mut Tx) {
    open(s, profile_id, tx);
    if let Some(ledger) = s.mission.ledger.as_mut() {
        ledger.wanted = Some(thread_id.to_string());
    }
    bring(s, tx);
}

/// Rows came in: the one the history was opened on is opened, or let go
/// once every computer has answered without it.
pub(super) fn bring(s: &mut State, tx: &mut Tx) {
    let Some(ledger) = s.mission.ledger.as_mut() else {
        return;
    };
    let Some(wanted) = ledger.wanted.as_deref() else {
        return;
    };
    let found = ledger.rows.iter().find(|r| r.thread_id == wanted).cloned();
    if found.is_some() || !ledger.loading() {
        ledger.wanted = None;
    }
    if let Some(row) = found {
        super::sheet::open_past(s, row, tx);
    }
}

/// The same search, in everybody's history or in one profile's.
fn whose(s: &mut State, profile_id: Option<String>, tx: &mut Tx) {
    tx.animated();
    if let Some(ledger) = s.mission.ledger.as_mut() {
        ledger.profile_id = profile_id;
        ask(s);
    }
}

/// Ask every computer for the first page of the current search.
fn ask(s: &mut State) {
    let computers = live::answering(s);
    let Some(ledger) = s.mission.ledger.as_mut() else {
        return;
    };
    ledger.asked += 1;
    // What stood there stays until the answer lands.
    ledger.shelves.retain(|who, _| computers.contains(who));
    for who in &computers {
        ledger.shelves.entry(who.clone()).or_default().loading = true;
    }
    for who in computers {
        send(s, who, None);
    }
}

/// Ask for the next page, wherever there is one.
fn ask_older(s: &mut State) {
    let Some(ledger) = s.mission.ledger.as_mut() else {
        return;
    };
    let mut wanted = Vec::new();
    for (who, shelf) in &mut ledger.shelves {
        if let Some(cursor) = shelf.next.clone().filter(|_| !shelf.loading) {
            shelf.loading = true;
            wanted.push((who.clone(), cursor));
        }
    }
    for (who, cursor) in wanted {
        send(s, who, Some(cursor));
    }
}

fn send(s: &mut State, who: Who, cursor: Option<String>) {
    let Some(ledger) = s.mission.ledger.as_ref() else {
        return;
    };
    let asked = ledger.asked;
    let query = ledger.query.text.trim().to_string();
    let request = MissionLedgerRequest {
        profile_id: ledger.profile_id.clone(),
        query: (!query.is_empty()).then_some(query),
        cursor,
        limit: Some(PAGE),
    };
    // A fixture has no gateway: its ledger is read from the fixture, so a
    // walkthrough opens on real rows that search and scroll.
    let read = s.fixture.then(|| {
        let query = request.query.as_deref().unwrap_or_default();
        super::demo::ledger_page(request.profile_id.as_deref(), query)
    });
    let more = request.cursor.is_some();
    live::send(
        s,
        Request::Ledger {
            on: who.clone(),
            request,
            asked,
        },
    );
    if let Some(page) = read {
        landed(s, &who, asked, more, Ok(page));
    }
}

/// A page arrived from `who`. Dropped unless it answers the newest query.
pub fn landed(
    s: &mut State,
    who: &Who,
    asked: u64,
    more: bool,
    result: Result<MissionLedgerPage, ClientError>,
) {
    let Some(ledger) = s.mission.ledger.as_mut() else {
        return;
    };
    if ledger.asked != asked {
        return;
    }
    let Some(shelf) = ledger.shelves.get_mut(who) else {
        return;
    };
    shelf.loading = false;
    shelf.failed = result.is_err();
    match result {
        Ok(page) => {
            let news: Vec<String> = page.rows.iter().map(|r| r.thread_id.clone()).collect();
            if more {
                shelf.rows.extend(page.rows);
            } else {
                shelf.rows = page.rows;
            }
            shelf.next = page.next_cursor;
            shelf.total = page.total_count;
            ledger.gather();
            live::remember(s, who, news);
        }
        Err(e) => tracing::debug!(error = %e, "ledger page not read"),
    }
}

/// Put a settled project back on the map.
pub(super) fn reopen(s: &mut State, thread_id: &str, tx: &mut Tx) {
    tx.animated();
    s.mission.back.insert(thread_id.to_string());
    if let Some(ledger) = s.mission.ledger.as_mut() {
        for shelf in ledger.shelves.values_mut() {
            let before = shelf.rows.len();
            shelf.rows.retain(|r| r.thread_id != thread_id);
            shelf.total = shelf
                .total
                .saturating_sub((before - shelf.rows.len()) as u64);
        }
        ledger.gather();
    }
    live::send(
        s,
        Request::Settle(MissionSettleRequest {
            thread_ids: vec![thread_id.to_string()],
            settle: false,
        }),
    );
}

/// The time of day something settled.
fn clock(ms: i64) -> String {
    use chrono::{Local, TimeZone};
    Local
        .timestamp_millis_opt(ms)
        .single()
        .map(|t| t.format("%H:%M").to_string())
        .unwrap_or_default()
}

/// Room at the end of a row's first line: the time, or what can be done.
const END_W: f32 = 118.;

fn ledger_row(s: &State, entry: &MissionLedgerRow, everybody: bool) -> El {
    let p = &s.palette;
    let (open, back, keep) = (
        entry.clone(),
        entry.thread_id.clone(),
        entry.thread_id.clone(),
    );
    let key = format!("mc-ledger-{}", entry.thread_id);
    let profile = everybody.then(|| super::profile_name(s, &entry.profile_id));
    let profile = profile.flatten();
    let said = entry
        .outcome
        .as_deref()
        .map(words::gist)
        .filter(|found| !found.is_empty());
    let acts = row()
        .pin(None, Some(-5.), Some(-WORD_PAD), None)
        .group_opacity(0., 1.)
        .child(
            word(s, &format!("{key}-reopen"), "Reopen")
                .help("Put it back in the garden")
                .on_press(move |s: &mut State, tx: &mut Tx| reopen(s, &back, tx)),
        )
        .child(
            word(s, &format!("{key}-keep"), "Keep")
                .help("Put it back, and keep it there")
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    s.mission.keep_on_return.insert(keep.clone());
                    reopen(s, &keep, tx);
                    live::send(
                        s,
                        Request::Keep {
                            thread_id: keep.clone(),
                            keep: true,
                        },
                    );
                }),
        );
    let end = row()
        .key(format!("{key}-end"))
        .w(END_W)
        .h(19.)
        .justify_end()
        .center_y()
        .child(
            text(clock(entry.settled_at))
                .font(optics::small())
                .color(p.text_faint)
                .group_opacity(1., 0.),
        )
        .child(acts);
    let spoken = match &profile {
        Some(name) => format!("Open {}, {name}", entry.title),
        None => format!("Open {}", entry.title),
    };
    let mut words = col().grow(1.).min_w(0.).gap(3.).child(
        row()
            .w_full()
            .child(
                el().grow(1.).min_w(0.).child(
                    text(entry.title.clone())
                        .key(format!("{key}-title"))
                        .w_full()
                        .font(optics::name())
                        .color(p.text)
                        .wrap_anywhere()
                        .max_lines(2),
                ),
            )
            .child(end),
    );
    let told = |said: String| text(said).font(optics::line()).color(p.text_muted);
    words = match profile {
        // In everybody's list one line says whose it is and what came of it.
        Some(name) => words.child(
            row()
                .w_full()
                .gap(7.)
                .child(text(name).font(optics::word()).color(p.text_muted))
                .children(said.map(|said| el().shrink().min_w(0.).child(told(said).truncate()))),
        ),
        None => words.children(said.map(|said| told(said).w_full().wrap_anywhere().max_lines(2))),
    };
    let mut line = row()
        .key(format!("{key}-open"))
        .w_full()
        .px(WORD_PAD)
        .py(9.)
        .gap(12.)
        .items_start()
        .radius(optics::CONTROL_RADIUS + 2.)
        .hover_fill(optics::wash(p))
        .hover_group()
        .role("button")
        .cursor(Cursor::Pointer)
        .label(spoken)
        .on_press(move |s: &mut State, tx: &mut Tx| {
            super::sheet::open_past(s, open.clone(), tx);
        });
    if everybody {
        let ball = pane::ball(s, &entry.profile_id, BALL);
        line = line.child(el().pt((19. - BALL) / 2.).child(ball));
    }
    el().key(key)
        .w_full()
        .px(GUTTER - WORD_PAD)
        .pb(2.)
        .child(line.child(words))
}

/// "1,612".
fn grouped(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// The search, which says how much there is to search.
fn search(s: &State, ledger: &Ledger) -> El {
    let p = &s.palette;
    let hint = match ledger.total() {
        0 | 1 => "Search settled work".to_string(),
        n => format!("Search {} settled projects", grouped(n)),
    };
    // Once something is searched for, the total is what was found.
    let hint = if ledger.query.text.is_empty() {
        hint
    } else {
        String::new()
    };
    row()
        .key("mc-ledger-field")
        .w_full()
        .h(40.)
        .px(12.)
        .gap(9.)
        .center_y()
        .radius(12.)
        .fill(optics::wash(p))
        .cursor(Cursor::Text)
        .on_press(|s: &mut State| {
            if let Some(l) = s.mission.ledger.as_mut() {
                l.query.focused = true;
            }
        })
        .child(rune::icon(&crate::icons::SEARCH, 15.).color(p.text_faint))
        .child(
            el().grow(1.).min_w(0.).child(
                crate::workspace::ui::plain_area(&ledger.query, 14., &hint, p)
                    .key("mc-ledger-search")
                    .label("Search settled work")
                    .on_edit_opt(|s: &mut State| s.mission.ledger.as_mut().map(|l| &mut l.query))
                    .on_input_change(|s: &mut State, _: &mut Tx| ask(s)),
            ),
        )
}

/// Whose history it is, and the way to the other: everybody's, or the
/// planet's the person is at.
fn scopes(s: &State, ledger: &Ledger) -> El {
    let p = &s.palette;
    let at = ledger
        .profile_id
        .clone()
        .or_else(|| s.mission.focus.clone());
    let scope = |key: &str, ball: Option<El>, name: String, id: Option<String>| {
        let on = ledger.profile_id == id;
        let line = row()
            .key(key.to_string())
            .h(28.)
            .min_w(0.)
            .gap(8.)
            .center_y()
            .hover_group()
            .children(ball)
            .child(
                text(name.clone())
                    .font(optics::word())
                    .color(if on { p.text } else { p.text_faint })
                    .group_color(p.text)
                    .truncate(),
            );
        if on {
            return line;
        }
        line.role("button")
            .cursor(Cursor::Pointer)
            .label(format!("Show the history of {name}"))
            .on_press(move |s: &mut State, tx: &mut Tx| whose(s, id.clone(), tx))
    };
    let mut line = row().min_w(0.).gap(18.).center_y();
    if let Some(id) = at {
        let name = super::profile_name(s, &id).unwrap_or_default();
        let ball = pane::ball(s, &id, 12.);
        line = line.child(scope("mc-ledger-one", Some(ball), name, Some(id)));
    }
    line.child(scope("mc-ledger-all", None, "All profiles".into(), None))
}

pub(super) fn view(s: &State) -> Option<Face> {
    let p = &s.palette;
    let ledger = s.mission.ledger.as_ref()?;
    let lines = lines(ledger, s.mission.now_ms());
    let count = lines.len();
    let estimate = lines
        .iter()
        .map(|l| match l {
            Line::Day(_) => DAY_H,
            Line::Row(_) => ROW_H,
            Line::More => 52.,
            Line::End => END_H,
        })
        .sum::<f32>()
        / count.max(1) as f32;
    let ids: Vec<String> = ledger.rows.iter().map(|r| r.thread_id.clone()).collect();
    let readable = match &ledger.profile_id {
        Some(id) => s.mission.store.settleable(id),
        None => Vec::new(),
    };
    let mut acts = row().center_y();
    if let Some(profile_id) = ledger.profile_id.clone().filter(|_| !readable.is_empty()) {
        acts = acts.child(
            word(
                s,
                "mc-ledger-settle-all",
                &format!("Settle {} read", readable.len()),
            )
            .on_press(move |s: &mut State, tx: &mut Tx| super::settle_all_read(s, &profile_id, tx)),
        );
    }
    let acts = acts.child(pane::close(s, "mc-ledger-close"));
    let missing = live::missing(s).filter(|_| !s.fixture).map(|names| {
        text(format!(
            "What was settled on {names} shows once it is back."
        ))
        .key("mc-ledger-missing")
        .font(optics::line())
        .color(p.text_faint)
        .wrap()
    });
    let head = col()
        .w_full()
        .pl(GUTTER)
        .pr(GUTTER - 8.)
        .pt(16.)
        .pb(8.)
        .gap(12.)
        .child(pane::head(scopes(s, ledger), acts))
        .child(text("History").font(optics::title()).color(p.text))
        .child(el().w_full().pr(8.).child(search(s, ledger)))
        .children(missing);
    let body = if count == 0 {
        let said = if ledger.loading() {
            "Reading\u{2026}"
        } else if ledger.shelves.values().all(|x| x.failed) {
            "The history could not be read. Open it again in a moment."
        } else if ledger.query.text.trim().is_empty() {
            "Nothing is settled yet. Work you have finished and read is put away here."
        } else {
            "Nothing settled matches that."
        };
        col().w_full().grow(1.).px(GUTTER).pt(12.).child(
            text(said)
                .font(optics::reading())
                .color(p.text_muted)
                .wrap(),
        )
    } else {
        crate::design::look::scroll_bar(
            col()
                .key("mc-ledger-scroll")
                .w_full()
                .grow(1.)
                .min_h(0.)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .scroll_edge_fade(28.)
                // Older rows are there before the person reaches the end.
                .on_far_from_bottom(NEAR_END, |s: &mut State, far| {
                    if !far {
                        ask_older(s);
                    }
                })
                .child(
                    col()
                        .key("mc-ledger-rows")
                        .w_full()
                        .growth(GrowthSpec::default())
                        .whole_rows()
                        .virtual_rows(
                            count,
                            estimate,
                            move |_: &State, i| {
                                match lines.get(i) {
                                    Some(Line::Day(day)) => format!("mc-ledger-day-{day}"),
                                    // A row is its thread: it keeps its element
                                    // as pages land and rows leave.
                                    Some(Line::Row(n)) => match ids.get(*n) {
                                        Some(id) => format!("mc-ledger-{id}"),
                                        None => format!("mc-ledger-line-{n}"),
                                    },
                                    Some(Line::End) => "mc-ledger-end".to_string(),
                                    _ => "mc-ledger-more-line".to_string(),
                                }
                                .into()
                            },
                            move |s: &State, i| line_view(s, i),
                        ),
                ),
        )
    };
    Some(Face {
        key: "ledger".into(),
        tall: true,
        body: col()
            .key("mc-ledger")
            .w_full()
            .h_full()
            .child(head)
            .child(body),
    })
}

/// Line `i` of the open ledger.
fn line_view(s: &State, i: usize) -> El {
    let p = &s.palette;
    let Some(ledger) = s.mission.ledger.as_ref() else {
        return el();
    };
    match lines(ledger, s.mission.now_ms()).get(i) {
        Some(Line::Day(day)) => col()
            .w_full()
            .h(DAY_H)
            .px(GUTTER)
            .pb(6.)
            .justify_end()
            .child(text(day.clone()).font(optics::word()).color(p.text_faint)),
        Some(Line::Row(n)) => match ledger.rows.get(*n) {
            Some(entry) => ledger_row(s, entry, ledger.profile_id.is_none()),
            None => el(),
        },
        Some(Line::More) => row()
            .w_full()
            .h(52.)
            .px(GUTTER - WORD_PAD)
            .center_y()
            .child(
                word(
                    s,
                    "mc-ledger-more",
                    if ledger.loading() {
                        "Reading\u{2026}"
                    } else {
                        "Show older"
                    },
                )
                .on_press(ask_older),
            ),
        Some(Line::End) => el().w_full().h(END_H).inert(),
        None => el(),
    }
}
