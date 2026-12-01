//! T3 Code's "Custom snooze" dialog, one for one: the last item of every
//! snooze menu ("Custom…") opens it. Two modes on a segmented switch —
//! "Date and time" (a date from a calendar popover, days before today
//! disabled, plus an HH:MM time) and "Duration" (an amount with − / +
//! steppers and a Minutes / Hours / Days unit). It opens on now + 1 hour and
//! "2 hours"; Snooze checks the pick (`resolve`, T3's rules) and either
//! snoozes the row or shows T3's error under the fields.

use chrono::{
    DateTime, Datelike, Duration as Span, Local, NaiveDate, NaiveTime, TimeZone, Timelike,
};
use rune::{El, TextEdit, col, el, row};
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

/// The dialog's state; `row` is set while it is open, for that row.
#[derive(Default)]
pub(in crate::workspace) struct CustomSnooze {
    pub row: Option<RowId>,
    pub mode: Mode,
    pub date: NaiveDate,
    /// The calendar's shown month (its first day).
    pub month: NaiveDate,
    pub calendar_open: bool,
    pub time: TextEdit,
    pub amount: NumberFieldState,
    pub unit: Unit,
    pub unit_open: bool,
    pub error: Option<&'static str>,
}

impl CustomSnooze {
    /// T3's defaults: an hour from now (date and HH:MM), or 2 hours.
    pub fn new(row: RowId, now: DateTime<Local>) -> Self {
        let at = now + Span::hours(1);
        let date = at.date_naive();
        Self {
            row: Some(row),
            mode: Mode::Date,
            date,
            month: first_of_month(date),
            calendar_open: false,
            time: TextEdit::new(format!("{:02}:{:02}", at.hour(), at.minute())),
            amount: NumberFieldState::new(Some(2.)),
            unit: Unit::Hours,
            unit_open: false,
            error: None,
        }
    }
}

/// Opens the dialog for `row` (closing the snooze menu it came from).
pub(in crate::workspace) fn open(s: &mut State, row: RowId) {
    s.workspace.inbox.snooze_menu = None;
    s.workspace.inbox.custom_snooze = CustomSnooze::new(row, Local::now());
}

fn close(s: &mut State) {
    s.workspace.inbox.custom_snooze.row = None;
}

/// When the pick wakes the thread (Unix ms), or None if it isn't a valid
/// future time. T3's `resolveSnooze`: a duration must be a positive number;
/// a date needs `YYYY-MM-DD` and `HH:MM` that name a real local time (not
/// one a DST jump skips); either way it must land after `now`.
pub(in crate::workspace) fn resolve(
    mode: Mode,
    date: NaiveDate,
    time: &str,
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
        Mode::Date => {
            let time = time.trim();
            let bytes = time.as_bytes();
            if bytes.len() != 5
                || bytes[2] != b':'
                || !time
                    .chars()
                    .filter(|c| *c != ':')
                    .all(|c| c.is_ascii_digit())
            {
                return None;
            }
            let t = NaiveTime::parse_from_str(time, "%H:%M").ok()?;
            Local
                .from_local_datetime(&date.and_time(t))
                .single()?
                .timestamp_millis()
        }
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
        &cs.time.text,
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
            let time = rune_kit::TextInput::new(&cs.time)
                .placeholder("HH:MM")
                .width(None)
                .on_edit(|s: &mut State| &mut s.workspace.inbox.custom_snooze.time)
                .on_change(|s: &mut State, _| edit(s, |_| {}))
                .on_submit(|s: &mut State, _| submit(s))
                .build(k);
            row()
                .w_full()
                .gap(12.)
                .items_start()
                .child(half("Date", date))
                .child(half("Time", time))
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
        .width(448.)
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
            resolve(Mode::Duration, d, "", Some(2.), Unit::Hours, n),
            Some(ms + 7_200_000)
        );
        assert_eq!(
            resolve(Mode::Duration, d, "", Some(1.5), Unit::Minutes, n),
            Some(ms + 90_000)
        );
        assert_eq!(
            resolve(Mode::Duration, d, "", Some(1.), Unit::Days, n),
            Some(ms + 86_400_000)
        );
        assert_eq!(
            resolve(Mode::Duration, d, "", Some(0.), Unit::Hours, n),
            None
        );
        assert_eq!(
            resolve(Mode::Duration, d, "", Some(-1.), Unit::Hours, n),
            None
        );
        assert_eq!(resolve(Mode::Duration, d, "", None, Unit::Hours, n), None);
    }

    #[test]
    fn dates_need_a_real_future_time() {
        let n = now();
        let today = n.date_naive();
        let tomorrow = today + Span::days(1);
        assert!(resolve(Mode::Date, today, "15:00", None, Unit::Hours, n).is_some());
        assert_eq!(
            resolve(Mode::Date, today, "14:00", None, Unit::Hours, n),
            None
        );
        assert_eq!(
            resolve(Mode::Date, today, "14:30", None, Unit::Hours, n),
            None
        );
        assert!(resolve(Mode::Date, tomorrow, "09:00", None, Unit::Hours, n).is_some());
        for bad in ["9:00", "25:00", "12:60", "", "ab:cd", "12:000"] {
            assert_eq!(
                resolve(Mode::Date, tomorrow, bad, None, Unit::Hours, n),
                None,
                "{bad}"
            );
        }
    }

    #[test]
    fn opens_an_hour_out_and_two_hours() {
        let n = now();
        let cs = CustomSnooze::new(RowId::new("local", "t"), n);
        assert_eq!(cs.mode, Mode::Date);
        assert_eq!(cs.time.text, "15:30");
        assert_eq!(cs.date, n.date_naive());
        assert_eq!(cs.amount.value(), Some(2.));
        assert_eq!(cs.unit, Unit::Hours);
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
