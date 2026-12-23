//! What is coming up: the days the person has to keep, from every profile on
//! every computer. An exam, a deadline, a booking that runs out: agents come
//! upon them in their work, so nobody has to enter them, and one that is
//! none is taken off with a press.

use chrono::{DateTime, Local, NaiveDate, TimeZone};
use rune::{El, Tx, col, el, row, text};
use zlo_client::mission::MissionDateRequest;

use super::desk::{Place, parts};
use super::live::{self, Request, Who};
use super::model::NodeId;
use super::{TOAST_TIME, Toast, optics, pane};
use crate::design::motion;
use crate::icons;
use crate::state::State;

/// How many are listed, and how far ahead.
const SHOWN: usize = 4;
const SOON_DAYS: i64 = 30;
/// The planet at a row's start.
const BALL: f32 = 14.;

/// One day ahead, as every computer that knows it has it.
#[derive(Clone, Debug, PartialEq)]
pub struct Ahead {
    pub ids: Vec<String>,
    pub profile_id: String,
    pub profile: String,
    pub what: String,
    pub day: NaiveDate,
    /// From today: 0 is today.
    pub days: i64,
    /// The work it came up in.
    pub thread: Option<String>,
}

/// The dates just taken off, to be kept again.
pub type Dropped = Vec<(Who, MissionDateRequest)>;

fn local(ms: i64) -> Option<DateTime<Local>> {
    Local.timestamp_millis_opt(ms).single()
}

/// Every day ahead, the soonest first.
pub fn all(s: &State) -> Vec<Ahead> {
    let Some(today) = local(s.mission.now_ms()).map(|now| now.date_naive()) else {
        return Vec::new();
    };
    let mut out: Vec<Ahead> = Vec::new();
    for profile in &s.mission.store.map.profiles {
        for date in &profile.dates {
            let Ok(day) = NaiveDate::parse_from_str(&date.day, "%Y-%m-%d") else {
                continue;
            };
            let days = (day - today).num_days();
            if days < 0 {
                continue;
            }
            let mut known = out.iter_mut();
            let known = known.find(|x| {
                x.profile_id == profile.profile_id && x.day == day && x.what == date.what
            });
            if let Some(known) = known {
                known.ids.push(date.date_id.clone());
                continue;
            }
            out.push(Ahead {
                ids: vec![date.date_id.clone()],
                profile_id: profile.profile_id.clone(),
                profile: profile.display_name.clone(),
                what: date.what.clone(),
                day,
                days,
                thread: date.thread_id.clone(),
            });
        }
    }
    out.sort_by(|a, b| (a.day, &a.profile).cmp(&(b.day, &b.profile)));
    out
}

/// The next one in `profile`.
pub fn next_of(s: &State, profile: &str) -> Option<Ahead> {
    all(s).into_iter().find(|x| x.profile_id == profile)
}

impl Ahead {
    /// "Today", "Tomorrow", "Thursday", "14 Jan".
    pub fn when(&self) -> String {
        match self.days {
            0 => "Today".into(),
            1 => "Tomorrow".into(),
            2..=6 => self.day.format("%A").to_string(),
            _ => self.day.format("%-d %b").to_string(),
        }
    }

    /// The same inside a sentence: "today", "on Thursday", "on 14 January".
    pub fn told(&self) -> String {
        match self.days {
            0 => "today".into(),
            1 => "tomorrow".into(),
            2..=6 => format!("on {}", self.day.format("%A")),
            _ => format!("on {}", self.day.format("%-d %B")),
        }
    }

    /// How far off it is, where [`Self::when`] does not say.
    fn away(&self) -> Option<String> {
        match self.days {
            0 | 1 => None,
            2..=13 => Some(format!("in {} days", self.days)),
            14..=60 => Some(format!("in {} weeks", self.days / 7)),
            _ => Some(format!("in {} months", self.days / 30)),
        }
    }

    fn key(&self) -> String {
        format!("mc-ahead-{}", self.ids[0])
    }
}

/// Where it came up, else its planet.
fn go(s: &mut State, of: &Ahead, tx: &mut Tx) {
    tx.animated();
    let store = &s.mission.store;
    let found = of.thread.as_ref().and_then(|thread| {
        if store.task(thread).is_some() {
            return Some(NodeId::Task(thread.clone()));
        }
        let known = store.locate(thread).is_some();
        known.then(|| NodeId::Project(thread.clone()))
    });
    match found {
        Some(id) => super::open_node(s, &id, tx),
        None => super::focus_profile(s, &of.profile_id),
    }
}

/// It is no date of the person's, or no longer: gone everywhere, with the
/// way back.
pub fn drop_date(s: &mut State, of: &Ahead, tx: &mut Tx) {
    tx.animated();
    let mut dropped = Dropped::new();
    for id in &of.ids {
        let on = live::of_date(s, id);
        let back = MissionDateRequest::Keep {
            profile_id: of.profile_id.clone(),
            day: of.day.format("%Y-%m-%d").to_string(),
            what: of.what.clone(),
            thread_id: of.thread.clone(),
            moves: None,
        };
        dropped.push((on.clone(), back));
        let change = MissionDateRequest::Drop {
            date_id: id.clone(),
        };
        live::send(s, Request::Date { on, change });
    }
    for profile in &mut s.mission.store.map.profiles {
        profile.dates.retain(|d| !of.ids.contains(&d.date_id));
    }
    s.mission.dropped = dropped;
    s.mission.toast = Some(Toast {
        text: format!("'{}' is no date any more", of.what),
        undo: true,
        retry: None,
        until: (!s.fixture).then(|| std::time::Instant::now() + TOAST_TIME),
    });
    tx.wake_after(TOAST_TIME);
}

/// Keep again what was just taken off.
pub fn undo(s: &mut State, tx: &mut Tx) -> bool {
    let dropped = std::mem::take(&mut s.mission.dropped);
    if dropped.is_empty() {
        return false;
    }
    tx.animated();
    s.mission.toast = None;
    for (on, change) in dropped {
        live::send(s, Request::Date { on, change });
    }
    true
}

/// One day: what is on it, whose it is, and the way to take it off, after
/// `sign`. `when` is said at its end.
fn row_of(s: &State, of: Ahead, sign: El, when: Option<String>) -> El {
    let p = &s.palette;
    let near = of.days <= 1;
    let mut under = vec![(of.profile.clone(), p.text_muted)];
    under.extend(of.away().map(|away| (away, p.text_faint)));
    let spoken = [of.what.as_str(), &of.when(), &of.profile].join(", ");
    let when = when.map(|when| {
        let when = parts::time(s, when);
        if near { when.color(p.text) } else { when }
    });
    let (press, off) = (of.clone(), of.clone());
    let off = pane::sign_button(
        s,
        &format!("{}-off", of.key()),
        &icons::CLOSE,
        "Take it off",
    )
    .on_press(move |s: &mut State, tx: &mut Tx| drop_date(s, &off, tx));
    let end = el()
        .h(19.)
        .min_w(20.)
        .child(el().group_opacity(1., 0.).children(when))
        .child(
            el().pin(None, Some(-4.), Some(-6.), None)
                .group_opacity(0., 1.)
                .child(off),
        );
    let what = text(of.what.clone())
        .font(optics::name())
        .color(p.text)
        .w_full()
        .wrap_anywhere()
        .max_lines(2);
    let words = col()
        .grow(1.)
        .min_w(0.)
        .gap(1.)
        .child(
            row()
                .w_full()
                .gap(10.)
                .child(el().grow(1.).min_w(0.).child(what))
                .child(end),
        )
        .child(parts::under(under));
    parts::pressed(s, of.key(), spoken)
        .motion(motion::row_resort())
        .transition(motion::reveal())
        .on_press(move |s: &mut State, tx: &mut Tx| go(s, &press, tx))
        .child(sign)
        .child(words)
}

fn ball(s: &State, of: &Ahead) -> El {
    parts::sign(pane::ball(s, &of.profile_id, BALL), BALL)
}

/// Its row in the calendar, where a heading says the day, but for one that
/// is further off. `wide` is the room the times have there.
pub(super) fn in_calendar(s: &State, of: Ahead, wide: f32) -> El {
    let sign = if of.days < 7 {
        ball(s, &of)
    } else {
        text(of.when())
            .font(optics::name())
            .color(s.palette.text_muted)
    };
    row_of(s, of, el().w(wide).child(sign), None)
}

/// The group among what goes on, when there is anything ahead: the next few
/// of the month, or the very next one. On a `busy` day today's and tomorrow's
/// alone are pressing, which is said first.
pub fn view(s: &State, busy: bool) -> Option<(bool, El)> {
    let mut all = all(s);
    let count = all.len();
    let within = |days: i64| all.iter().filter(|x| x.days <= days).count();
    let pressing = busy && within(1) > 0;
    let some = if pressing {
        within(1)
    } else {
        within(SOON_DAYS)
    };
    all.truncate(some.clamp(1, SHOWN));
    if all.is_empty() {
        return None;
    }
    let head = parts::heading("Coming up", s.palette.text_faint);
    let head = row()
        .w_full()
        .h(20.)
        .center_y()
        .child(el().grow(1.).child(head));
    let head = head.children((count > all.len()).then(|| {
        let all = pane::word(s, "mc-ahead-all", &format!("All {count}")).h(20.);
        let all = all.on_press(|s: &mut State, tx: &mut Tx| {
            super::desk::show(s, Place::Routines, tx);
        });
        el().pr(parts::GUTTER - parts::HANG).child(all)
    }));
    let rows = all.into_iter().map(|of| {
        let (sign, when) = (ball(s, &of), of.when());
        row_of(s, of, sign, Some(when))
    });
    let group = col()
        .key("mc-ahead")
        .w_full()
        .gap(3.)
        .role("group")
        .label("Coming up")
        .child(head)
        .child(parts::rows(rows));
    Some((pressing, group))
}
