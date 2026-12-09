//! The "Custom snooze" dialog, for a wake time the snooze popover's week
//! strip doesn't reach (`snooze_picker`; the right-click menu's "Custom…"
//! opens it too). Two modes on a segmented switch — "Date and time" (a date
//! from a calendar popover, days before today disabled, plus the popover's
//! drag-to-set time slider) and "Duration" (an amount with − / + steppers
//! and a Minutes / Hours / Days unit). It opens on the popover's pick, or
//! now + 1 hour, and "2 hours"; Snooze checks the pick (`resolve`) and
//! either snoozes the row or shows the error under the fields.
//!
//! Also the pick's arithmetic both share: quarter-hour slots, the first
//! slot still ahead today, and the labels.

use chrono::{DateTime, Datelike, Duration as Span, Local, NaiveDate, TimeZone, Timelike};
use rune::{El, col, el, row};
use rune_kit::{Kit, NumberFieldState, Placement};
use zlo_client::inbox::InboxAction;

use super::merged::{RowId, mark_row};
use crate::icons;
use crate::state::State;
use crate::workspace::ui;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(in crate::workspace) enum Mode {
    #[default]
    Date,
    Duration,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(in crate::workspace) enum Unit {
    Minutes,
    #[default]
    Hours,
    Days,
}

impl Unit {
    const ALL: [Unit; 3] = [Unit::Minutes, Unit::Hours, Unit::Days];

    fn label(self) -> &'static str {
        match self {
            Unit::Minutes => "Minutes",
            Unit::Hours => "Hours",
            Unit::Days => "Days",
        }
    }

    fn millis(self) -> f64 {
        match self {
            Unit::Minutes => 60_000.,
            Unit::Hours => 3_600_000.,
            Unit::Days => 86_400_000.,
        }
    }
}

/// A picked wake time: a day and a minute of that day (a multiple of `STEP`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(in crate::workspace) struct Pick {
    pub date: NaiveDate,
    pub minutes: u32,
}

/// The time slider's step, and the day's last slot (23:45).
pub(in crate::workspace) const STEP: u32 = 15;
pub(in crate::workspace) const LAST: u32 = 24 * 60 - STEP;

/// The first slot on `date` still ahead of `now`: midnight on a later day,
/// the next quarter hour today, None once today has none left (or the day
/// has passed).
pub(in crate::workspace) fn earliest(date: NaiveDate, now: DateTime<Local>) -> Option<u32> {
    let today = now.date_naive();
    if date > today {
        return Some(0);
    }
    let next = ((now.hour() * 60 + now.minute()) / STEP + 1) * STEP;
    (date == today && next <= LAST).then_some(next)
}

/// Where the pick starts: an hour from now, on the next quarter hour.
pub(in crate::workspace) fn default_pick(now: DateTime<Local>) -> Pick {
    let at = now + Span::hours(1);
    let minutes = (at.hour() * 60 + at.minute()).div_ceil(STEP) * STEP;
    if minutes > LAST {
        Pick {
            date: at.date_naive() + Span::days(1),
            minutes: 0,
        }
    } else {
        Pick {
            date: at.date_naive(),
            minutes,
        }
    }
}

/// `pick` kept ahead of `now`: a time already gone today moves to the first
/// slot left, a day with none left (or no pick yet) to the default.
pub(in crate::workspace) fn settle_pick(pick: Option<Pick>, now: DateTime<Local>) -> Pick {
    match pick.and_then(|p| Some((p, earliest(p.date, now)?))) {
        Some((p, first)) => Pick {
            date: p.date,
            minutes: p.minutes.clamp(first, LAST),
        },
        None => default_pick(now),
    }
}

/// When a pick wakes the thread (Unix ms); None for a local time a DST
/// jump skips or repeats.
pub(in crate::workspace) fn pick_until(pick: Pick) -> Option<i64> {
    let at = pick
        .date
        .and_hms_opt(pick.minutes / 60, pick.minutes % 60, 0)?;
    Some(Local.from_local_datetime(&at).single()?.timestamp_millis())
}

/// `14:30`.
pub(in crate::workspace) fn clock(minutes: u32) -> String {
    format!("{:02}:{:02}", minutes / 60, minutes % 60)
}

/// How far off a wake time is: `in 45 min`, `in 2 h 30 min`, `in 1 d 3 h`.
pub(in crate::workspace) fn away(until: i64, now: i64) -> String {
    let mins = ((until - now).max(0) + 59_999) / 60_000;
    let (d, h, m) = (mins / 1440, mins % 1440 / 60, mins % 60);
    let parts = match (d, h, m) {
        (0, 0, m) => vec![(m, "min")],
        (0, h, m) => vec![(h, "h"), (m, "min")],
        (d, h, _) => vec![(d, "d"), (h, "h")],
    };
    let mut out = String::from("in");
    for (n, unit) in parts
        .into_iter()
        .enumerate()
        .filter(|(i, (n, _))| *i == 0 || *n > 0)
        .map(|(_, p)| p)
    {
        out.push_str(&format!(" {n} {unit}"));
    }
    out
}

/// The time of day as a slider, dragged in quarter hours from `first` (the
/// first slot still ahead on the picked day) to 23:45, over hour marks.
/// `set` takes the minute the knob lands on.
pub(in crate::workspace) fn time_slider(
    s: &State,
    k: &Kit,
    key: &str,
    minutes: u32,
    first: u32,
    width: f32,
    set: impl Fn(&mut State, u32) + 'static,
) -> El {
    let p = &s.palette;
    let slider = rune_kit::Slider::new(key, minutes as f32)
        .range(0.0..=LAST as f32)
        .step(STEP as f32)
        .label("Time")
        .hide_label()
        .value_text(clock(minutes))
        .width(width)
        .on_change(move |s: &mut State, v: f32, _| set(s, (v.round() as u32).clamp(first, LAST)))
        .build(k);
    let marks = ["00", "06", "12", "18", "24"]
        .into_iter()
        .fold(row().w(width).justify_between(), |r, m| {
            r.child(ui::t(m, 10., p.text_faint))
        });
    col().gap(2.).child(slider).child(marks)
}

/// The dialog's state; `row` is set while it is open, for that row.
#[derive(Default)]
pub(in crate::workspace) struct CustomSnooze {
    pub row: Option<RowId>,
    pub mode: Mode,
    pub date: NaiveDate,
    /// The calendar's shown month (its first day).
    pub month: NaiveDate,
    pub calendar_open: bool,
    /// The time of day, in minutes.
    pub minutes: u32,
    pub amount: NumberFieldState,
    pub unit: Unit,
    pub unit_open: bool,
    pub error: Option<&'static str>,
}

impl CustomSnooze {
    /// Opens on `pick` (the snooze popover's), else an hour from now; the
    /// duration on 2 hours.
    pub fn new(row: RowId, now: DateTime<Local>, pick: Option<Pick>) -> Self {
        let Pick { date, minutes } = settle_pick(pick, now);
        Self {
            row: Some(row),
            mode: Mode::Date,
            date,
            month: first_of_month(date),
            calendar_open: false,
            minutes,
            amount: NumberFieldState::new(Some(2.)),
            unit: Unit::Hours,
            unit_open: false,
            error: None,
        }
    }
}

/// Opens the dialog for `row`, closing the snooze popover it came from and
/// keeping that popover's pick.
pub(in crate::workspace) fn open(s: &mut State, row: RowId) {
    let inbox = &mut s.workspace.inbox;
    inbox.snooze_menu = None;
    inbox.custom_snooze = CustomSnooze::new(row, Local::now(), inbox.snooze_pick.take());
}

fn close(s: &mut State) {
    s.workspace.inbox.custom_snooze.row = None;
}

/// When the pick wakes the thread (Unix ms), or None if it isn't a valid
/// future time: a duration must be a positive number; a date and time must
/// name a real local time (not one a DST jump skips); either way it must
/// land after `now`.
pub(in crate::workspace) fn resolve(
    mode: Mode,
    date: NaiveDate,
    minutes: u32,
    amount: Option<f64>,
    unit: Unit,
    now: DateTime<Local>,
) -> Option<i64> {
    let now_ms = now.timestamp_millis();
    let until = match mode {
        Mode::Duration => {
            let amount = amount.filter(|a| a.is_finite() && *a > 0.)?;
            let ms = amount * unit.millis();
            if !ms.is_finite() || ms > (i64::MAX - now_ms) as f64 {
                return None;
            }
            now_ms + ms as i64
        }
        Mode::Date => pick_until(Pick { date, minutes })?,
    };
    (until > now_ms).then_some(until)
}

fn submit(s: &mut State) {
    let cs = &mut s.workspace.inbox.custom_snooze;
    let Some(row) = cs.row.clone() else {
        return;
    };
    match resolve(
        cs.mode,
        cs.date,
        cs.minutes,
        cs.amount.value(),
        cs.unit,
        Local::now(),
    ) {
        Some(until) => {
            close(s);
            mark_row(s, row, InboxAction::Snooze, Some(until));
        }
        None => {
            cs.error = Some(match cs.mode {
                Mode::Date => "Choose a valid date and time in the future.",
                Mode::Duration => "Enter a positive duration.",
            });
        }
    }
}

fn edit(s: &mut State, f: impl FnOnce(&mut CustomSnooze)) {
    let cs = &mut s.workspace.inbox.custom_snooze;
    f(cs);
    cs.error = None;
}

fn first_of_month(d: NaiveDate) -> NaiveDate {
    d.with_day(1).unwrap_or(d)
}

fn add_months(d: NaiveDate, by: i32) -> NaiveDate {
    let m = d.year() * 12 + d.month0() as i32 + by;
    NaiveDate::from_ymd_opt(m.div_euclid(12), m.rem_euclid(12) as u32 + 1, 1).unwrap_or(d)
}

/// The dialog's width, and one of its two side-by-side fields'.
const WIDTH: f32 = 448.;
const HALF: f32 = (WIDTH - 2. * 16. - 12.) / 2.;

/// The dialog, when open. Its calendar and unit menu float above it.
pub(in crate::workspace) fn view(s: &State, k: &Kit, layer: &mut Vec<El>) {
    let cs = &s.workspace.inbox.custom_snooze;
    if cs.row.is_none() {
        return;
    }
    let p = &s.palette;
    let mut floating = Vec::new();

    let mode = rune_kit::SegmentedControl::new(
        &["Date and time", "Duration"],
        Some(if cs.mode == Mode::Date { 0 } else { 1 }),
    )
    .label("Schedule type")
    .width(None)
    .on_pick(|s: &mut State, i, _| {
        edit(s, |cs| {
            cs.mode = if i == 0 { Mode::Date } else { Mode::Duration };
            cs.calendar_open = false;
            cs.unit_open = false;
        })
    })
    .build(k);

    let field_label = |label: &str| ui::tw(label, 13., 500., p.text);
    let half = |label: &str, control: El| {
        col()
            .w(0.)
            .grow(1.)
            .min_w(0.)
            .gap(8.)
            .child(field_label(label))
            .child(control)
    };

    let fields = match cs.mode {
        Mode::Date => {
            let trigger = rune_kit::Button::new(cs.date.format("%b %-d, %Y").to_string())
                .variant(rune_kit::ButtonVariant::Outline)
                .icon(&icons::CALENDAR)
                .expanded(cs.calendar_open)
                .on_press(|s: &mut State| {
                    let cs = &mut s.workspace.inbox.custom_snooze;
                    cs.calendar_open = !cs.calendar_open;
                    cs.month = first_of_month(cs.date);
                })
                .build(k)
                .w_full();
            let date = rune_kit::Popover::new("custom-snooze-date")
                .label("Choose snooze date")
                .placement(Placement::BottomStart)
                .padding(10.)
                .trigger(trigger)
                .open(cs.calendar_open)
                .child(calendar(s, cs, k))
                .on_close(|s: &mut State| {
                    let cs = &mut s.workspace.inbox.custom_snooze;
                    cs.calendar_open = false;
                })
                .build(k, &mut floating);
            let first = earliest(cs.date, Local::now()).unwrap_or(0);
            let time = time_slider(
                s,
                k,
                "custom-snooze-time",
                cs.minutes,
                first,
                HALF,
                |s: &mut State, m| edit(s, |cs| cs.minutes = m),
            );
            row()
                .w_full()
                .gap(12.)
                .items_start()
                .child(half("Date", date))
                .child(half(&format!("Time · {}", clock(cs.minutes)), time))
        }
        Mode::Duration => {
            let amount = rune_kit::NumberField::new(&cs.amount)
                .min(0.)
                .step(1.)
                .stepper(true)
                .allow_empty(true)
                .width(None)
                .on_edit(|s: &mut State| &mut s.workspace.inbox.custom_snooze.amount)
                .on_change(|s: &mut State, _| edit(s, |_| {}))
                .build(k);
            let labels: Vec<&str> = Unit::ALL.iter().map(|u| u.label()).collect();
            let unit = rune_kit::Select::new("custom-snooze-unit", &labels)
                .appearance(rune_kit::SelectAppearance::Field)
                .fill()
                .label("Unit")
                .current(Some(cs.unit.label()))
                .open(cs.unit_open)
                .on_toggle(|s: &mut State| {
                    let cs = &mut s.workspace.inbox.custom_snooze;
                    cs.unit_open = !cs.unit_open;
                })
                .on_close(|s: &mut State| {
                    let cs = &mut s.workspace.inbox.custom_snooze;
                    cs.unit_open = false;
                })
                .on_choose(|s: &mut State, chosen: &str, _| {
                    let unit = Unit::ALL.into_iter().find(|u| u.label() == chosen);
                    edit(s, |cs| {
                        cs.unit_open = false;
                        if let Some(unit) = unit {
                            cs.unit = unit;
                        }
                    })
                })
                .build(k, &mut floating);
            row()
                .w_full()
                .gap(12.)
                .items_start()
                .child(half("Snooze for", amount))
                .child(half("Unit", unit))
        }
    };

    let mut body = col().w_full().gap(16.).child(mode).child(fields);
    if let Some(error) = cs.error {
        body = body.child(ui::t(error, 13., p.danger).role("alert"));
    }
    let footer = row()
        .w_full()
        .gap(8.)
        .justify_end()
        .child(
            rune_kit::Button::new("Cancel")
                .variant(rune_kit::ButtonVariant::Outline)
                .on_press(close)
                .build(k),
        )
        .child(
            rune_kit::Button::new("Snooze")
                .variant(rune_kit::ButtonVariant::Contrast)
                .on_press(submit)
                .build(k),
        );

    rune_kit::Dialog::new("custom-snooze", "Custom snooze")
        .open(true)
        .fit()
        .width(WIDTH)
        .description("Choose when snoozed threads return to your inbox.")
        .child(
            col()
                .w_full()
                .px(16.)
                .pb(16.)
                .gap(20.)
                .child(body)
                .child(footer),
        )
        .on_close(close)
        .build(k, layer);
    layer.extend(floating);
}

/// The month grid: ‹ Month Year ›, Mo–Su, then six weeks. Days before today
/// are disabled; the picked day is filled, today is bold.
fn calendar(s: &State, cs: &CustomSnooze, k: &Kit) -> El {
    let p = &s.palette;
    let today = Local::now().date_naive();
    let month = cs.month;
    let step = |by: i32, glyph: &'static rune::Icon, help: &str| {
        ui::ghost_icon(
            k,
            glyph,
            help,
            rune_kit::ControlSize::Small,
            move |s: &mut State| {
                let cs = &mut s.workspace.inbox.custom_snooze;
                cs.month = add_months(cs.month, by);
            },
        )
    };
    let prev_disabled = add_months(month, -1) < first_of_month(today);
    let mut prev = step(-1, &icons::CHEVRON_LEFT, "Previous month");
    if prev_disabled {
        prev = prev.opacity(0.3).inert();
    }
    let header = row()
        .w_full()
        .center_y()
        .justify_between()
        .child(prev)
        .child(ui::tw(month.format("%B %Y").to_string(), 13., 500., p.text))
        .child(step(1, &icons::CHEVRON_RIGHT, "Next month"));

    const CELL: f32 = 32.;
    let weekdays = ["Mo", "Tu", "We", "Th", "Fr", "Sa", "Su"]
        .into_iter()
        .fold(row(), |r, d| {
            r.child(
                el().size(CELL, 24.)
                    .center()
                    .child(ui::t(d, 11., p.text_muted)),
            )
        });

    let lead = month.weekday().num_days_from_monday() as i64;
    let start = month - Span::days(lead);
    let mut weeks = col().gap(2.);
    for w in 0..6 {
        let mut week = row().gap(0.);
        for d in 0..7 {
            let day = start + Span::days(w * 7 + d);
            let outside = day.month() != month.month();
            let past = day < today;
            let picked = day == cs.date;
            let ink = if picked {
                p.on_solid
            } else if past || outside {
                p.text_faint
            } else {
                p.text
            };
            let weight = if day == today { 650. } else { 400. };
            let mut cell = el()
                .key(format!("cal-{day}"))
                .size(CELL, CELL)
                .radius(8.)
                .center()
                .child(ui::tw(day.day().to_string(), 13., weight, ink));
            if picked {
                cell = cell.fill(p.accent);
            } else if !past {
                cell = cell.hover(ui::hover_wash(p));
            }
            if !past {
                cell = cell.on_press(move |s: &mut State| {
                    edit(s, |cs| {
                        cs.date = day;
                        cs.month = first_of_month(day);
                        cs.calendar_open = false;
                    })
                });
            }
            week = week.child(cell);
        }
        weeks = weeks.child(week);
    }
    col().gap(6.).child(header).child(weekdays).child(weeks)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> DateTime<Local> {
        Local
            .from_local_datetime(
                &NaiveDate::from_ymd_opt(2026, 12, 1)
                    .and_then(|d| d.and_hms_opt(14, 30, 0))
                    .expect("valid"),
            )
            .single()
            .expect("unambiguous")
    }

    #[test]
    fn durations_must_be_positive() {
        let n = now();
        let d = n.date_naive();
        let ms = n.timestamp_millis();
        assert_eq!(
            resolve(Mode::Duration, d, 0, Some(2.), Unit::Hours, n),
            Some(ms + 7_200_000)
        );
        assert_eq!(
            resolve(Mode::Duration, d, 0, Some(1.5), Unit::Minutes, n),
            Some(ms + 90_000)
        );
        assert_eq!(
            resolve(Mode::Duration, d, 0, Some(1.), Unit::Days, n),
            Some(ms + 86_400_000)
        );
        assert_eq!(
            resolve(Mode::Duration, d, 0, Some(0.), Unit::Hours, n),
            None
        );
        assert_eq!(
            resolve(Mode::Duration, d, 0, Some(-1.), Unit::Hours, n),
            None
        );
        assert_eq!(resolve(Mode::Duration, d, 0, None, Unit::Hours, n), None);
    }

    #[test]
    fn dates_need_a_real_future_time() {
        let n = now();
        let today = n.date_naive();
        let tomorrow = today + Span::days(1);
        let date = |d, m| resolve(Mode::Date, d, m, None, Unit::Hours, n);
        assert!(date(today, 15 * 60).is_some());
        assert_eq!(date(today, 14 * 60), None);
        assert_eq!(date(today, 14 * 60 + 30), None);
        assert!(date(tomorrow, 9 * 60).is_some());
        assert_eq!(date(tomorrow, 24 * 60), None, "not a time of day");
    }

    #[test]
    fn opens_an_hour_out_and_two_hours() {
        let n = now();
        let cs = CustomSnooze::new(RowId::new("local", "t"), n, None);
        assert_eq!(cs.mode, Mode::Date);
        assert_eq!(cs.minutes, 15 * 60 + 30);
        assert_eq!(cs.date, n.date_naive());
        assert_eq!(cs.amount.value(), Some(2.));
        assert_eq!(cs.unit, Unit::Hours);
        // The popover's pick carries over.
        let pick = Pick {
            date: n.date_naive() + Span::days(3),
            minutes: 8 * 60,
        };
        let cs = CustomSnooze::new(RowId::new("local", "t"), n, Some(pick));
        assert_eq!((cs.date, cs.minutes), (pick.date, pick.minutes));
    }

    fn at(h: u32, m: u32) -> DateTime<Local> {
        now()
            .with_hour(h)
            .and_then(|t| t.with_minute(m))
            .expect("valid")
    }

    #[test]
    fn the_pick_stays_ahead_of_now() {
        let today = now().date_naive();
        let tomorrow = today + Span::days(1);
        // 14:30 → the next quarter hour, never the one it is on.
        assert_eq!(earliest(today, now()), Some(14 * 60 + 45));
        assert_eq!(earliest(today, at(14, 31)), Some(14 * 60 + 45));
        assert_eq!(earliest(tomorrow, now()), Some(0));
        assert_eq!(earliest(today - Span::days(1), now()), None);
        assert_eq!(earliest(today, at(23, 45)), None, "no slot left today");

        // An hour out, rounded up; over midnight it is tomorrow's first slot.
        assert_eq!(default_pick(at(14, 31)).minutes, 15 * 60 + 45);
        assert_eq!(
            default_pick(at(23, 10)),
            Pick {
                date: tomorrow,
                minutes: 15
            }
        );
        assert_eq!(
            default_pick(at(22, 50)),
            Pick {
                date: tomorrow,
                minutes: 0
            }
        );

        let pick = |date, minutes| Some(Pick { date, minutes });
        // A time already gone today moves up; a later one and other days stay.
        assert_eq!(
            settle_pick(pick(today, 9 * 60), now()).minutes,
            14 * 60 + 45
        );
        assert_eq!(settle_pick(pick(today, 20 * 60), now()).minutes, 20 * 60);
        assert_eq!(
            settle_pick(pick(tomorrow, 0), now()),
            Pick {
                date: tomorrow,
                minutes: 0
            }
        );
        // A day that has passed, or with nothing left, falls back.
        assert_eq!(
            settle_pick(pick(today - Span::days(1), 600), now()),
            default_pick(now())
        );
        assert_eq!(
            settle_pick(pick(today, 600), at(23, 50)),
            default_pick(at(23, 50))
        );
        assert_eq!(settle_pick(None, now()), default_pick(now()));
    }

    #[test]
    fn labels_read_short() {
        assert_eq!(clock(9 * 60 + 5), "09:05");
        let min = 60_000;
        assert_eq!(away(45 * min, 0), "in 45 min");
        assert_eq!(away(60 * min, 0), "in 1 h");
        assert_eq!(away(150 * min, 0), "in 2 h 30 min");
        assert_eq!(away(27 * 60 * min, 0), "in 1 d 3 h");
        assert_eq!(away(48 * 60 * min, 0), "in 2 d");
        // Part of a minute counts as one; a time gone by reads as none.
        assert_eq!(away(min + 1, 0), "in 2 min");
        assert_eq!(away(0, min), "in 0 min");
    }

    #[test]
    fn months_step_across_years() {
        let dec = NaiveDate::from_ymd_opt(2026, 12, 1).expect("valid");
        assert_eq!(
            add_months(dec, 1),
            NaiveDate::from_ymd_opt(2027, 1, 1).expect("valid")
        );
        assert_eq!(
            add_months(dec, -12),
            NaiveDate::from_ymd_opt(2025, 12, 1).expect("valid")
        );
    }
}
