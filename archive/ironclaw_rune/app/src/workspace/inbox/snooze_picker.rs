//! The snooze popover under a card's alarm button: everything in one place,
//! nothing to type. The presets on top snooze in one press, each with the
//! time it wakes. Under them a wake time is picked by hand — a strip of the
//! week's days and a slider dragged along the day in quarter hours, with
//! the time and how far off it is read out live — and Snooze sets it. The
//! calendar at the strip's end opens the "Custom snooze" dialog
//! (`custom_snooze`) on the same pick, for a later date or a duration.

use chrono::{DateTime, Datelike, Duration as Span, Local, NaiveDate};
use rune::{Color, El, col, el, row};
use rune_kit::{ControlSize, Kit};
use zlo_client::inbox::InboxAction;

use super::custom_snooze::{self, LAST, Pick, away, clock, earliest, pick_until, settle_pick};
use super::merged::{RowId, mark_row};
use super::{snooze_presets, wake_label};
use crate::icons;
use crate::state::State;
use crate::workspace::ui::{self, SEMIBOLD, XS};

/// The popover's inner width; the slider spans it.
const WIDTH: f32 = 248.;
const PAD: f32 = 8.;

/// The popover's key; the card's alarm button is keyed `{key}-trigger`.
pub(in crate::workspace) fn key(id: &RowId) -> String {
    format!("snooze-{}", id.key())
}

/// Opens the popover on `row`, or closes it if it is that row's.
pub(in crate::workspace) fn toggle(s: &mut State, row: RowId) {
    let inbox = &mut s.workspace.inbox;
    inbox.snooze_pick = None;
    inbox.snooze_menu = match &inbox.snooze_menu {
        Some(open) if *open == row => None,
        _ => Some(row),
    };
}

/// The strip's days: a week from today, or from tomorrow once today has no
/// slot left.
pub(in crate::workspace) fn days(now: DateTime<Local>) -> Vec<NaiveDate> {
    let today = now.date_naive();
    let skip = i64::from(earliest(today, now).is_none());
    (skip..skip + 7).map(|d| today + Span::days(d)).collect()
}

fn pick(s: &mut State, f: impl FnOnce(&mut Pick)) {
    let now = Local::now();
    let mut pick = settle_pick(s.workspace.inbox.snooze_pick, now);
    f(&mut pick);
    s.workspace.inbox.snooze_pick = Some(settle_pick(Some(pick), now));
}

fn snooze_pick(s: &mut State, row: RowId) {
    let now = Local::now();
    let pick = settle_pick(s.workspace.inbox.snooze_pick, now);
    if let Some(until) = pick_until(pick).filter(|t| *t > now.timestamp_millis()) {
        mark_row(s, row, InboxAction::Snooze, Some(until));
    }
}

/// The open popover, hung under its card's alarm button. Built from the
/// inbox view (the rows are built lazily, without the overlay layer).
pub(super) fn view(s: &State, k: &Kit, layer: &mut Vec<El>) {
    let Some(id) = s.workspace.inbox.snooze_menu.clone() else {
        return;
    };
    let p = &s.palette;
    let now = Local::now();
    let picked = settle_pick(s.workspace.inbox.snooze_pick, now);
    let until = pick_until(picked);

    let mut presets = col().w_full();
    for (label, at) in snooze_presets() {
        let id = id.clone();
        // "Tomorrow, 09:00" → the name; the wake time sits at the row's end.
        let name = label.split(',').next().unwrap_or(&label).to_string();
        presets = presets.child(
            row()
                .key(format!("snooze-preset-{name}"))
                .label(label)
                .w_full()
                .h(30.)
                .px(PAD)
                .radius(6.)
                .center_y()
                .justify_between()
                .hover(ui::hover_wash(p))
                .child(ui::t(name, 13., p.text))
                .child(ui::t(wake_label(at), XS, p.text_muted))
                .on_press(move |s: &mut State| {
                    mark_row(s, id.clone(), InboxAction::Snooze, Some(at))
                }),
        );
    }

    let today = now.date_naive();
    let mut strip = row().w_full().gap(2.).center_y();
    for day in days(now) {
        let on = day == picked.date;
        let ink = if on { p.on_solid } else { p.text };
        let mut chip = col()
            .key(format!("snooze-day-{day}"))
            .label(day.format("%A %-d %B").to_string())
            .w(0.)
            .grow(1.)
            .py(4.)
            .radius(7.)
            .items_center()
            .child(ui::t(
                day.format("%a").to_string(),
                10.,
                if on { ink.alpha(0.8) } else { p.text_muted },
            ))
            .child(ui::tw(
                day.day().to_string(),
                13.,
                if day == today { 650. } else { 400. },
                ink,
            ))
            .on_press(move |s: &mut State| pick(s, |p| p.date = day));
        chip = if on {
            chip.fill(p.accent)
        } else {
            chip.hover(ui::hover_wash(p))
        };
        strip = strip.child(chip);
    }
    let other = id.clone();
    strip = strip.child(ui::ghost_icon(
        k,
        &icons::CALENDAR,
        "Another date or a duration…",
        ControlSize::Small,
        move |s| custom_snooze::open(s, other.clone()),
    ));

    let day_name = if picked.date == today {
        "Today".to_string()
    } else if picked.date == today + Span::days(1) {
        "Tomorrow".to_string()
    } else {
        picked.date.format("%a %-d %b").to_string()
    };
    let readout = row()
        .w_full()
        .items_end()
        .justify_between()
        .child(ui::tw(clock(picked.minutes), 22., SEMIBOLD, p.text))
        .child(el().pb(4.).child(ui::t(
            match until {
                Some(at) => format!("{day_name} · {}", away(at, now.timestamp_millis())),
                None => day_name,
            },
            XS,
            p.text_muted,
        )));
    let slider = custom_snooze::time_slider(
        s,
        k,
        "snooze-time",
        picked.minutes,
        earliest(picked.date, now).unwrap_or(0).min(LAST),
        WIDTH,
        |s: &mut State, m| pick(s, |p| p.minutes = m),
    );
    let go = id.clone();
    let snooze = rune_kit::Button::new("Snooze")
        .variant(rune_kit::ButtonVariant::Contrast)
        .disabled(until.is_none())
        .on_press(move |s: &mut State| snooze_pick(s, go.clone()))
        .build(k)
        .key("snooze-go")
        .w_full();

    let body = col()
        .w(WIDTH + 2. * PAD)
        .child(presets)
        .child(el().w_full().h(1.).my(5.).fill(p.border))
        .child(
            col()
                .w_full()
                .px(PAD)
                .pt(3.)
                .pb(PAD)
                .gap(8.)
                .child(strip)
                .child(readout)
                .child(slider)
                .child(el().pt(2.).w_full().child(snooze)),
        );

    // Dark liquid glass: a deep translucent tint over a strong blur, so the
    // sidebar shows through as a soft smear.
    let fill = if p.light {
        Color::WHITE.alpha(0.62)
    } else {
        Color::BLACK.mix(p.bg, 0.35).alpha(0.66)
    };
    // The trigger it returns is a stand-in; the card's button anchors it.
    let _ = rune_kit::Popover::new(key(&id))
        .label("Snooze")
        .open(true)
        .placement(rune_kit::Placement::BottomEnd)
        .padding(5.)
        .backdrop_blur(28.)
        .surface_fill(fill)
        .child(body)
        .on_close(|s: &mut State| s.workspace.inbox.snooze_menu = None)
        .build(k, layer);
}

#[cfg(test)]
mod tests {
    use chrono::{TimeZone, Timelike};

    use super::*;

    fn at(h: u32, m: u32) -> DateTime<Local> {
        Local
            .with_ymd_and_hms(2026, 12, 1, h, m, 0)
            .single()
            .expect("unambiguous")
    }

    #[test]
    fn the_strip_is_a_week_of_days_with_a_slot_left() {
        let noon = at(12, 0);
        let today = noon.date_naive();
        let week = days(noon);
        assert_eq!(week.len(), 7);
        assert_eq!(week[0], today);
        // 23:50 has no quarter hour left: the week starts tomorrow.
        let late = days(at(23, 50));
        assert_eq!(late.len(), 7);
        assert_eq!(late[0], today + Span::days(1));
        assert_eq!(at(23, 50).hour(), 23);
    }

    /// A day chip picks its day, the slider drags to a time with nothing
    /// typed, and Snooze closes the popover.
    #[test]
    fn a_day_and_a_drag_pick_the_wake_time() {
        use rune::{Env, Runtime};
        let mut s = crate::chat::fixtures::test_state();
        crate::workspace::fixtures::fixture_inbox(&mut s);
        let mut rt = Runtime::new(s, crate::view, (1280., 820.), Env::new(true, 1.));
        let mut t = 0.;
        let mut step = |rt: &mut Runtime<State>| {
            for _ in 0..30 {
                t += 1. / 60.;
                rt.frame(t);
            }
        };
        step(&mut rt);
        let mid = |rt: &Runtime<State>, key: &str| {
            let (r, _) = rt.presented(key).unwrap_or_else(|| panic!("{key} drawn"));
            (r[0] + r[2] / 2., r[1] + r[3] / 2.)
        };
        // A day with every slot open, whatever the time is now.
        let day = Local::now().date_naive() + Span::days(2);
        let (x, y) = mid(&rt, &format!("snooze-day-{day}"));
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        step(&mut rt);
        let picked = |rt: &Runtime<State>| rt.state.workspace.inbox.snooze_pick.expect("picked");
        assert_eq!(picked(&rt).date, day);

        // Early in the day, or the knob may stand (by the time it is now)
        // just where the press lands, and is held instead.
        rt.state.workspace.inbox.snooze_pick = Some(Pick {
            date: day,
            minutes: 6 * 60,
        });
        rt.update(|_, tx| tx.animated());
        step(&mut rt);
        let (track, _) = rt.presented("snooze-time").expect("slider drawn");
        let y = track[1] + track[3] / 2.;
        rt.pointer_move(track[0] + track[2] / 2., y);
        rt.pointer_down(track[0] + track[2] / 2., y);
        step(&mut rt);
        assert_eq!(picked(&rt).minutes, 12 * 60, "a press on the track jumps");
        rt.pointer_move(track[0] + track[2] + 40., y);
        step(&mut rt);
        rt.pointer_up(track[0] + track[2] + 40., y);
        step(&mut rt);
        assert_eq!(
            picked(&rt),
            Pick {
                date: day,
                minutes: LAST
            }
        );
        assert!(rt.state.workspace.inbox.snooze_menu.is_some(), "stays open");

        let (x, y) = mid(&rt, "snooze-go");
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        step(&mut rt);
        assert!(rt.state.workspace.inbox.snooze_menu.is_none(), "snoozed");
    }
}
