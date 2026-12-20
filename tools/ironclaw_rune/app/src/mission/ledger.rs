//! Where the past lives: a profile's ledger of settled projects, and the
//! small drawers that list what a "Parked" or "+ n more" node stands for.
//!
//! The ledger is a list because history is looked up, not watched: newest
//! first, grouped by day, searched on the gateway and read a page at a time
//! (`mission.ledger`), drawn with `El::virtual_rows` so thousands of rows
//! cost what a screenful does. From a row: open its sheet, put it back on
//! the map, or keep it there.
//!
//! It is drawn out of the profile's core: it unrolls from the core's side
//! and a tether holds it to the core while it is open (`sheet::tether`).

use rune::{El, GrowthSpec, ScrollSpec, TextEdit, TextStyle, Tx, col, el, row, text};
use zlo_client::ClientError;
use zlo_client::mission::{
    MissionLedgerPage, MissionLedgerRequest, MissionLedgerRow, MissionSettleRequest,
};

use super::camera::HALF;
use super::live::{self, Request};
use super::model::NodeId;
use super::queue::{self, Weight};
use super::sheet::{GUTTER, HEAD_TOP, LEDGER_KEY, head_row, scale};
use crate::state::State;

/// Rows asked for at a time.
const PAGE: u32 = 40;
const ROW_H: f32 = 74.;
const DAY_H: f32 = 40.;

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
        super::focus_profile(s, profile_id, tx);
        // `focus_profile` closes panels; the ledger is the one just opened.
    }
    ask(s, false);
    super::refit(s, false);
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

fn ledger_row(s: &State, entry: &MissionLedgerRow) -> El {
    let p = &s.palette;
    let (open, back, keep) = (
        entry.clone(),
        entry.thread_id.clone(),
        entry.thread_id.clone(),
    );
    // A title and what came of it: read at a glance, the rest is a press.
    let words = col()
        .grow(1.)
        .min_w(0.)
        .gap(5.)
        .child(
            text(entry.title.clone())
                .font(TextStyle::new(14., 600.))
                .color(p.text)
                .truncate(),
        )
        .child(
            text(
                entry
                    .outcome
                    .as_deref()
                    .map(super::words::brief)
                    .filter(|found| !found.is_empty())
                    .unwrap_or_else(|| "Finished".into()),
            )
            .font(TextStyle::new(12., 400.).lh(16.))
            .color(p.text_muted)
            .w_full()
            .wrap_anywhere()
            .max_lines(2),
        );
    let key = format!("mc-ledger-{}", entry.thread_id);
    let line = row()
        .key(format!("{key}-open"))
        .w_full()
        .h(ROW_H - 4.)
        .pl(GUTTER - 10.)
        .pr(4.)
        .gap(10.)
        .center_y()
        .radius(10.)
        .continuous_corners()
        .hover_fill(super::optics::brass(p).alpha(0.07))
        .role("button")
        .cursor(rune::Cursor::Pointer)
        .label(format!("Open {}", entry.title))
        .help("Open its sheet")
        .on_press(move |s: &mut State, tx: &mut Tx| {
            super::sheet::open(s, &open.thread_id, open.title.clone(), false, tx);
            super::refit(s, false);
        })
        .child(words)
        .child(
            row()
                .gap(0.)
                .child(
                    queue::button(s, format!("{key}-reopen"), "Reopen", Weight::Quiet)
                        .help("Put it back on the map")
                        .on_press(move |s: &mut State, tx: &mut Tx| reopen(s, &back, tx)),
                )
                .child(
                    queue::button(s, format!("{key}-keep"), "Keep", Weight::Quiet)
                        .help("Put it back on the map and keep it there")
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
                ),
        );
    // Inset from the panel's edges, so the wash under the pointer is a
    // rounded row and not a band.
    el().key(key).w_full().h(ROW_H).px(10.).py(2.).child(line)
}

pub fn view(s: &State) -> Option<El> {
    let p = &s.palette;
    let ledger = s.mission.ledger.as_ref()?;
    let profile = s
        .mission
        .store
        .map
        .profiles
        .iter()
        .find(|x| x.profile_id == ledger.profile_id)?;
    let lines = lines(ledger, s.mission.now_ms());
    let count = lines.len();
    let heights: Vec<f32> = lines
        .iter()
        .map(|l| match l {
            Line::Day(_) => DAY_H,
            Line::Row(_) => ROW_H,
            Line::More => 52.,
            Line::End => END_H,
        })
        .collect();
    let keys = lines.clone();
    let ids: Vec<String> = ledger.rows.iter().map(|r| r.thread_id.clone()).collect();
    let search =
        crate::workspace::ui::plain_area(&ledger.query, scale::BODY, "Search settled work…", p)
            .key("mc-ledger-search")
            .label("Search settled work")
            .on_edit_opt(|s: &mut State| s.mission.ledger.as_mut().map(|l| &mut l.query))
            .on_input_change(|s: &mut State, _: &mut Tx| ask(s, false));
    let settle_all = s.mission.store.settleable(&ledger.profile_id);
    let mut head_actions = row().gap(2.).center_y();
    if !settle_all.is_empty() {
        let profile_id = ledger.profile_id.clone();
        head_actions = head_actions.child(
            queue::button(
                s,
                "mc-ledger-settle-all".into(),
                &format!("Settle {} read", settle_all.len()),
                Weight::Plain,
            )
            .on_press(move |s: &mut State, tx: &mut Tx| super::settle_all_read(s, &profile_id, tx)),
        );
    }
    head_actions = head_actions.child(
        queue::button(s, "mc-ledger-close".into(), "Close", Weight::Quiet)
            .help("Close  Esc")
            .on_press(|s: &mut State, tx: &mut Tx| {
                tx.animated();
                super::back(s);
            }),
    );
    let shown = if ledger.rows.is_empty() && ledger.loading {
        "Reading…".to_string()
    } else if ledger.query.text.trim().is_empty() {
        format!("{} settled", ledger.total.max(ledger.rows.len() as u64))
    } else {
        format!("{} found", ledger.total.max(ledger.rows.len() as u64))
    };
    let core = NodeId::Profile(ledger.profile_id.clone());
    let focused = ledger.query.focused;
    let ice = super::optics::ice(p);
    let head = col()
        .w_full()
        .pl(GUTTER)
        .pr(12.)
        .pt(HEAD_TOP)
        .pb(10.)
        .gap(8.)
        .child(head_row(
            s,
            Some(super::sheet::node_mark(s, &core, 12.).key("mc-ledger-mark")),
            "Ledger".to_string(),
            head_actions,
        ))
        .child(
            col()
                .w_full()
                .gap(4.)
                .child(
                    text(profile.display_name.clone())
                        .font(crate::design::display(scale::TITLE).tracking(-0.3))
                        .color(p.text)
                        .truncate(),
                )
                .child(
                    text(shown)
                        .key("mc-ledger-count")
                        .font(TextStyle::new(scale::SECONDARY, 400.).mono())
                        .color(p.text_faint),
                ),
        )
        .child(
            el().w_full().pr(GUTTER - 12.).pt(8.).child(
                row()
                    .w_full()
                    .h(38.)
                    .px(14.)
                    .center_y()
                    .radius(14.)
                    .continuous_corners()
                    // A quiet well; a fine ring of ice while it is typed in.
                    .fill(super::optics::ground(p).alpha(0.72))
                    .border(
                        1.,
                        if focused {
                            ice.alpha(0.5)
                        } else {
                            super::optics::brass(p).alpha(0.28)
                        },
                    )
                    .hover_border(if focused {
                        ice.alpha(0.5)
                    } else {
                        super::optics::brass(p).alpha(0.55)
                    })
                    .on_press(|s: &mut State| {
                        if let Some(l) = s.mission.ledger.as_mut() {
                            l.query.focused = true;
                        }
                    })
                    .child(search),
            ),
        );
    let body = if count == 0 && !ledger.loading {
        col().w_full().grow(1.).px(GUTTER).pt(12.).child(
            text(if ledger.query.text.trim().is_empty() {
                "Nothing settled yet. Finished work you have read folds in here."
            } else {
                "No settled work matches."
            })
            .font(TextStyle::new(scale::BODY, 400.))
            .color(p.text_muted)
            .wrap(),
        )
    } else {
        let estimate = heights.iter().sum::<f32>() / count.max(1) as f32;
        col()
            .key("mc-ledger-scroll")
            .w_full()
            .grow(1.)
            .min_h(0.)
            .scroll(ScrollSpec {
                stick_bottom: false,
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
                            match keys.get(i) {
                                Some(Line::Day(day)) => format!("mc-ledger-day-{day}"),
                                // A row is its thread: it keeps its element as
                                // pages land and rows leave.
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
            )
    };
    let content = col()
        .key("mc-ledger")
        .w_full()
        .h_full()
        .child(head)
        .child(body);
    Some(super::sheet::panel(s, LEDGER_KEY, content))
}

/// Line `i` of the open ledger.
fn line_view(s: &State, i: usize) -> El {
    let p = &s.palette;
    let Some(ledger) = s.mission.ledger.as_ref() else {
        return el();
    };
    match lines(ledger, s.mission.now_ms()).get(i) {
        Some(Line::Day(day)) => row()
            .w_full()
            .h(DAY_H)
            .px(GUTTER)
            .pt(8.)
            .gap(10.)
            .center_y()
            .child(
                text(day.clone())
                    .font(crate::design::display(16.))
                    .color(super::optics::brass(p)),
            )
            .child(
                el().grow(1.)
                    .h(1.)
                    .fill(super::optics::brass(p).alpha(0.23)),
            )
            .child(super::optics::lozenge(p)),
        Some(Line::Row(n)) => match ledger.rows.get(*n) {
            Some(entry) => ledger_row(s, entry),
            None => el(),
        },
        Some(Line::More) => row().w_full().h(52.).px(GUTTER).center_y().child(
            queue::button(
                s,
                "mc-ledger-more".into(),
                if ledger.loading {
                    "Reading…"
                } else {
                    "Show older"
                },
                Weight::Plain,
            )
            .on_press(|s: &mut State| ask(s, true)),
        ),
        Some(Line::End) => el().w_full().h(END_H).inert(),
        None => el(),
    }
}

/// The drawer under a "Parked" or "+ n more" node: what it stands for, each
/// with its actions. A real element in the world layer, at its node.
pub fn drawer(s: &State) -> Option<El> {
    let p = &s.palette;
    let id = s.mission.drawer.as_ref()?;
    let (profile_id, parked) = match id {
        NodeId::Parked(profile_id) => (profile_id, true),
        NodeId::More(profile_id) => (profile_id, false),
        _ => return None,
    };
    let pp = s
        .mission
        .placed
        .profiles
        .iter()
        .find(|x| &x.profile_id == profile_id)?;
    let profile = s.mission.store.map.profiles.get(pp.index)?;
    let group = if parked {
        pp.parked.as_ref()?
    } else {
        pp.more.as_ref()?
    };
    let rows = group.ids.len() as f32;
    let size = [
        DRAWER_W,
        2. * DRAWER_PAD + DRAWER_HEAD + rows * (DRAWER_ROW + DRAWER_GAP),
    ];
    let mut list = super::optics::glass(col(), p)
        .w(size[0])
        .h(size[1])
        .padding(DRAWER_PAD)
        .gap(DRAWER_GAP)
        .radius(14.)
        .child(
            row()
                .w_full()
                .h(DRAWER_HEAD - DRAWER_GAP)
                .px(8.)
                .center_y()
                .child(
                    text(if parked {
                        format!("Parked · {}", group.ids.len())
                    } else {
                        format!("More open projects · {}", group.ids.len())
                    })
                    .font(crate::design::display(14.))
                    .color(p.text_muted),
                ),
        );
    for project_id in &group.ids {
        let Some(project) = profile
            .projects
            .iter()
            .chain(&profile.parked_projects)
            .find(|x| &x.project_id == project_id)
        else {
            continue;
        };
        let key = format!("mc-drawer-{project_id}");
        let (open, resume, settle) = (project.clone(), project.clone(), project_id.clone());
        let mut actions = row().gap(2.);
        if parked {
            actions = actions.child(
                queue::button(s, format!("{key}-resume"), "Resume", Weight::Quiet)
                    .help("Tell it to go on; it returns to its slot")
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        tx.animated();
                        s.mission.drawer = None;
                        live::send(
                            s,
                            Request::Continue {
                                thread_id: resume.lead_thread_id.clone(),
                                run_id: None,
                            },
                        );
                    }),
            );
        }
        if s.mission.store.can_settle(project_id) {
            actions = actions.child(
                queue::button(s, format!("{key}-settle"), "Settle", Weight::Quiet).on_press(
                    move |s: &mut State, tx: &mut Tx| {
                        tx.animated();
                        super::settle(s, &settle, tx);
                    },
                ),
            );
        }
        // The row is the way in: a press on its name opens the project.
        // What else can be done with it sits at its end, quieter.
        list = list.child(
            row()
                .key(key.clone())
                .w_full()
                .h(DRAWER_ROW)
                .pl(8.)
                .pr(3.)
                .gap(8.)
                .center_y()
                .radius(9.)
                .continuous_corners()
                .hover_fill(p.hover)
                .child(
                    row()
                        .key(format!("{key}-open"))
                        .grow(1.)
                        .min_w(0.)
                        .h_full()
                        .center_y()
                        .cursor(rune::Cursor::Pointer)
                        .role("button")
                        .label(format!("Open {}", project.title))
                        .help(project.title.clone())
                        .on_press(move |s: &mut State, tx: &mut Tx| {
                            super::open_project(s, &open.project_id, tx);
                        })
                        .child(
                            text(project.title.clone())
                                .font(TextStyle::new(13., 500.))
                                .color(p.text)
                                .truncate(),
                        ),
                )
                .child(actions),
        );
    }
    // On the side of its node where it covers least of the profile.
    let [right, below] = drawer_side(s, pp, group.pos, size);
    let (x, y) = (HALF + group.pos[0], HALF + group.pos[1]);
    let outer = [size[0] + DRAWER_OFF, size[1] + DRAWER_OFF];
    let drawer = el()
        .key("mc-drawer")
        .pin(
            Some(if right { x } else { x - outer[0] }),
            Some(if below { y } else { y - outer[1] }),
            None,
            None,
        )
        .size(outer[0], outer[1])
        .origin(if right { 0. } else { 1. }, if below { 0. } else { 1. })
        .screen_box(true)
        .transition(crate::design::motion::pop(4.));
    let drawer = match (right, below) {
        (true, true) => drawer.pl(DRAWER_OFF).pt(DRAWER_OFF),
        (true, false) => drawer.pl(DRAWER_OFF),
        (false, true) => drawer.pt(DRAWER_OFF),
        (false, false) => drawer,
    };
    Some(drawer.child(list))
}

/// The drawer's width, its rows, and how far it stands off its node.
const DRAWER_W: f32 = 400.;
const DRAWER_PAD: f32 = 8.;
const DRAWER_HEAD: f32 = 28.;
const DRAWER_ROW: f32 = 36.;
const DRAWER_GAP: f32 = 2.;
const DRAWER_OFF: f32 = 14.;

/// Which corner of its node a drawer of `size` opens from (`[right,
/// below]`): the one where it covers the fewest of the profile's nodes and
/// stays on the stage, below and to the right when it is all the same.
fn drawer_side(
    s: &State,
    pp: &super::layout::PlacedProfile,
    pos: [f32; 2],
    size: [f32; 2],
) -> [bool; 2] {
    let camera = &s.mission.camera;
    let at = camera.screen_of(pos);
    let nodes: Vec<[f32; 2]> = std::iter::once(pp.center)
        .chain(
            pp.projects
                .iter()
                .flat_map(|pj| std::iter::once(pj.pos).chain(pj.tasks.iter().map(|t| t.pos))),
        )
        .map(|q| camera.screen_of(q))
        .collect();
    let [left, right_edge] = super::stage_edges(s);
    let [_, vh] = camera.viewport;
    let top = super::nova::room(s, super::panel_room(s));
    let cost = |right: bool, below: bool| {
        let x0 = if right {
            at[0] + DRAWER_OFF
        } else {
            at[0] - DRAWER_OFF - size[0]
        };
        let y0 = if below {
            at[1] + DRAWER_OFF
        } else {
            at[1] - DRAWER_OFF - size[1]
        };
        let (x1, y1) = (x0 + size[0], y0 + size[1]);
        let covered = nodes
            .iter()
            .filter(|n| n[0] > x0 - 12. && n[0] < x1 + 12. && n[1] > y0 - 12. && n[1] < y1 + 12.)
            .count();
        let off = x0 < left || x1 > right_edge || y0 < top || y1 > vh;
        covered + if off { 100 } else { 0 }
    };
    [(true, true), (false, true), (true, false), (false, false)]
        .into_iter()
        .min_by_key(|(right, below)| cost(*right, *below))
        .map_or([true, true], |(right, below)| [right, below])
}
