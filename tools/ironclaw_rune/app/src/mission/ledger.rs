//! A planet's settled work, to look something up in or to leaf through:
//! newest first, by day, searched on the gateway and read a page at a time
//! (`mission.ledger`), drawn with `El::virtual_rows` so thousands of rows
//! cost what a screenful does. From a row: open its sheet, put it back in
//! the garden, or keep it there.

use rune::{Cursor, El, GrowthSpec, ScrollSpec, TextEdit, Tx, col, el, row, text};
use zlo_client::ClientError;
use zlo_client::mission::{
    MissionLedgerPage, MissionLedgerRequest, MissionLedgerRow, MissionSettleRequest,
};

use super::live::{self, Request};
use super::pane::{self, Face, GUTTER, WORD_PAD, word};
use super::{optics, words};
use crate::state::State;

/// Rows asked for at a time.
const PAGE: u32 = 40;
/// What the list reckons with before a row is measured.
const ROW_H: f32 = 74.;
const DAY_H: f32 = 44.;

pub struct Ledger {
    pub profile_id: String,
    pub query: TextEdit,
    pub rows: Vec<MissionLedgerRow>,
    pub next: Option<String>,
    pub total: u64,
    pub loading: bool,
    /// Queries, numbered: a reply to an older one is dropped.
    pub asked: u64,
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
    if ledger.next.is_some() {
        out.push(Line::More);
    }
    if !out.is_empty() {
        out.push(Line::End);
    }
    out
}

/// Open a profile's ledger (a press on its core, `l` at the profile).
pub fn open(s: &mut State, profile_id: &str, tx: &mut Tx) {
    tx.animated();
    if !s
        .mission
        .store
        .map
        .profiles
        .iter()
        .any(|p| p.profile_id == profile_id)
    {
        return;
    }
    super::sheet::close(s);
    s.mission.drawer = None;
    let mut query = TextEdit::new("");
    query.focused = false;
    s.mission.ledger = Some(Ledger {
        profile_id: profile_id.to_string(),
        query,
        rows: Vec::new(),
        next: None,
        total: 0,
        loading: true,
        asked: 0,
    });
    if s.mission.focus.as_deref() != Some(profile_id) {
        super::focus_profile(s, profile_id);
        // `focus_profile` closes panels; the ledger is the one just opened.
    }
    ask(s, false);
}

/// Ask for the first page of the current search, or the next one.
fn ask(s: &mut State, more: bool) {
    let Some(ledger) = s.mission.ledger.as_mut() else {
        return;
    };
    if more && (ledger.next.is_none() || ledger.loading) {
        return;
    }
    ledger.asked += 1;
    ledger.loading = true;
    let query = ledger.query.text.trim().to_string();
    // A fixture has no gateway: its ledger is read from the fixture, so a
    // walkthrough opens on real rows that search and scroll.
    if s.fixture {
        let (profile_id, asked) = (ledger.profile_id.clone(), ledger.asked);
        let page = super::demo::ledger_page(&profile_id, &query);
        #[cfg(test)]
        s.mission.live.sent.push(Request::Ledger {
            request: MissionLedgerRequest {
                profile_id: profile_id.clone(),
                query: (!query.is_empty()).then_some(query),
                cursor: None,
                limit: Some(PAGE),
            },
            asked,
        });
        landed(s, &profile_id, asked, false, Ok(page));
        return;
    }
    let request = MissionLedgerRequest {
        profile_id: ledger.profile_id.clone(),
        query: (!query.is_empty()).then_some(query),
        cursor: if more { ledger.next.clone() } else { None },
        limit: Some(PAGE),
    };
    let asked = ledger.asked;
    live::send(s, Request::Ledger { request, asked });
}

/// A page arrived. Dropped unless it answers the ledger's newest query.
pub fn landed(
    s: &mut State,
    profile_id: &str,
    asked: u64,
    more: bool,
    result: Result<MissionLedgerPage, ClientError>,
) {
    let Some(ledger) = s.mission.ledger.as_mut() else {
        return;
    };
    if ledger.profile_id != profile_id || ledger.asked != asked {
        return;
    }
    ledger.loading = false;
    match result {
        Ok(page) => {
            if more {
                ledger.rows.extend(page.rows);
            } else {
                ledger.rows = page.rows;
            }
            ledger.next = page.next_cursor;
            ledger.total = page.total_count;
        }
        Err(e) => tracing::debug!(error = %e, "ledger page not read"),
    }
}

/// Put a settled project back on the map.
fn reopen(s: &mut State, thread_id: &str, tx: &mut Tx) {
    tx.animated();
    if let Some(ledger) = s.mission.ledger.as_mut() {
        ledger.rows.retain(|r| r.thread_id != thread_id);
        ledger.total = ledger.total.saturating_sub(1);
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

fn ledger_row(s: &State, entry: &MissionLedgerRow) -> El {
    let p = &s.palette;
    let (open, back, keep) = (
        entry.clone(),
        entry.thread_id.clone(),
        entry.thread_id.clone(),
    );
    let key = format!("mc-ledger-{}", entry.thread_id);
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
    let line = col()
        .key(format!("{key}-open"))
        .w_full()
        .px(WORD_PAD)
        .py(9.)
        .gap(3.)
        .radius(optics::CONTROL_RADIUS + 2.)
        .hover_fill(optics::wash(p))
        .hover_group()
        .role("button")
        .cursor(Cursor::Pointer)
        .label(format!("Open {}", entry.title))
        .on_press(move |s: &mut State, tx: &mut Tx| {
            super::sheet::open(s, &open.thread_id, open.title.clone(), false, tx);
        })
        .child(
            row()
                .w_full()
                .child(
                    el().grow(1.).min_w(0.).child(
                        text(entry.title.clone())
                            .font(optics::name())
                            .color(p.text)
                            .wrap_anywhere()
                            .max_lines(2),
                    ),
                )
                .child(end),
        )
        .children(said.map(|said| {
            text(said)
                .font(optics::line())
                .color(p.text_muted)
                .w_full()
                .wrap_anywhere()
                .max_lines(2)
        }));
    el().key(key)
        .w_full()
        .px(GUTTER - WORD_PAD)
        .pb(2.)
        .child(line)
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
    let hint = match ledger.total {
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
                    .on_input_change(|s: &mut State, _: &mut Tx| ask(s, false)),
            ),
        )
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
    let readable = s.mission.store.settleable(&ledger.profile_id);
    let mut acts = row().center_y();
    if !readable.is_empty() {
        let profile_id = ledger.profile_id.clone();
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
    let head = col()
        .w_full()
        .pl(GUTTER)
        .pr(GUTTER - 8.)
        .pt(16.)
        .pb(8.)
        .gap(12.)
        .child(pane::head(pane::place(s, &ledger.profile_id, None), acts))
        .child(text("History").font(optics::title()).color(p.text))
        .child(el().w_full().pr(8.).child(search(s, ledger)));
    let body = if count == 0 {
        let said = if ledger.loading {
            "Reading\u{2026}"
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
        key: format!("ledger-{}", ledger.profile_id),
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
            Some(entry) => ledger_row(s, entry),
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
                    if ledger.loading {
                        "Reading\u{2026}"
                    } else {
                        "Show older"
                    },
                )
                .on_press(|s: &mut State| ask(s, true)),
            ),
        Some(Line::End) => el().w_full().h(END_H).inert(),
        None => el(),
    }
}
