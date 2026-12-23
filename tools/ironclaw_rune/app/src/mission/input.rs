//! The map's deadlines and keys: `poll` (one-shot timers only) and `on_key`.

use std::time::{Duration, Instant};

use rune::{Key, KeyEvent, Tx};

use super::model::NodeId;
use super::{ask, asking, rest, round, stage, talk, undo};
use super::{
    back, bar, desk, finish_settle, focus_profile, index, ledger, live, moves, queue, sheet,
};
use crate::state::{Page, State};

/// Timers, all one-shot: finish a settle, settle what was read hours ago,
/// escalate what was left unseen, drop a passing line, and turn the working
/// times over each minute; and the garden's next frame while anything in it
/// moves. Never a standing timer: one wake at the next thing due, and none
/// when nothing is. Away from the page it asks for nothing at all.
pub fn poll(s: &mut State, clock: f64, tx: &mut Tx) -> bool {
    // The streams follow the page: open while it shows, closed when not.
    let mut changed = live::sync(s, tx);
    super::herald::poll(s);
    if s.page != Page::Mission {
        s.mission.wake = None;
        return changed;
    }
    let now = Instant::now();
    changed |= stage::frame(s, clock, tx);
    changed |= asking::settle(s, clock, tx);
    changed |= rest::watch(s);
    changed |= desk::poll(s, tx);
    super::pictures::fetch(s);
    let mut next: Option<Instant> = None;
    let mut soonest = |at: Instant| next = Some(next.map_or(at, |n: Instant| n.min(at)));
    if let Some((_, at)) = &s.mission.settling {
        if *at <= now {
            changed |= finish_settle(s);
        } else {
            soonest(*at);
        }
    }

    // Escalation needs no window focus: it is what brings the person back.
    // Quiet mode has no escalation time, so nothing is ever due there.
    let now_ms = s.mission.now_ms();
    let mode = s.prefs.mission_presence;
    let after =
        |at_ms: i64| now + Duration::from_millis(at_ms.saturating_sub(now_ms).max(0) as u64 + 20);
    if !s.fixture {
        let requests = s.mission.store.escalate(now_ms, mode);
        changed |= !requests.is_empty();
        for request in requests {
            live::send(s, live::Request::MarkAttention(request));
        }
        if let Some(at) = s.mission.store.next_escalation(mode) {
            soonest(after(at));
        }
        // Read work settles by itself once its hours are up. One wake at
        // the next project due; unread work is never in this list.
        while let Some((project_id, at)) = s
            .mission
            .store
            .next_auto_settle(s.prefs.mission_settle_hours)
        {
            if at > now_ms {
                soonest(after(at));
                break;
            }
            if !super::settle_due(s, &project_id) {
                break;
            }
            changed = true;
        }
    }
    // A toast leaves by itself.
    match s.mission.toast.as_ref().and_then(|t| t.until) {
        Some(until) if until <= now => {
            s.mission.toast = None;
            changed = true;
        }
        Some(until) => soonest(until),
        None => {}
    }

    // The times under the names of what works, while they can be read.
    if !s.fixture && super::lively(s) && (s.mission.focus.is_some() || desk::appears(s)) {
        let minute = now_ms.div_euclid(60_000);
        if minute != s.mission.minute {
            s.mission.minute = minute;
            desk::minute(s);
            changed = true;
        }
        let left = 60_000 - now_ms.rem_euclid(60_000);
        soonest(now + Duration::from_millis(left as u64 + 20));
    }

    // One wake at the next deadline; none when nothing is due.
    match next {
        Some(at) => {
            let due = s.mission.wake.is_none_or(|w| w <= now || at < w);
            if due {
                s.mission.wake = Some(at);
                tx.wake_after(at.saturating_duration_since(now));
            }
        }
        None => s.mission.wake = None,
    }
    changed
}

/// The project `e` settles: the open one, else the one under the cursor.
fn settle_target(s: &State) -> Option<String> {
    let m = &s.mission;
    let id = m.selected.as_ref().or(m.cursor.as_ref())?;
    let project_id = match id {
        NodeId::Project(project_id) => project_id.clone(),
        NodeId::Task(thread_id) => m.store.locate(thread_id)?.1.project_id.clone(),
        _ => return None,
    };
    m.store.can_settle(&project_id).then_some(project_id)
}

/// The planet `forward` of the one the person faces (or is at), as they
/// stand round Nova.
fn turn(s: &mut State, forward: bool, tx: &mut Tx) -> bool {
    let m = &s.mission;
    let mut ring: Vec<_> = m
        .sky
        .planets
        .iter()
        .filter(|p| super::in_section(s, p.index))
        .collect();
    ring.sort_by(|a, b| a.angle.total_cmp(&b.angle));
    let stands = |id: &str| ring.iter().position(|p| p.profile_id == id);
    let here = match (&m.focus, &m.cursor) {
        (Some(id), _) | (None, Some(NodeId::Profile(id))) => stands(id),
        _ => None,
    };
    // The cursor's planet may be gone, or out of the section shown.
    let Some(at) = here.or_else(|| m.rig.front().and_then(stands)) else {
        return false;
    };
    let n = ring.len();
    // The next one to the right as the person sees it: bearings grow to
    // the left.
    let next = ring[if forward {
        (at + n - 1) % n
    } else {
        (at + 1) % n
    }];
    let (id, angle) = (next.profile_id.clone(), next.angle);
    tx.animated();
    if s.mission.focus.is_some() {
        super::close_panels(s);
        focus_profile(s, &id);
    } else {
        s.mission.rig.face(angle);
        s.mission.cursor = Some(NodeId::Profile(id));
    }
    true
}

/// The page's keys.
///
/// - Typing goes to the open sheet's field, else to Nova (up close, to the
///   profile there); `/` opens the conversation and `@` picks who the words
///   are for.
/// - `Left` and `Right` go round the planets, `Enter` goes in, `Esc` and `0`
///   back out one place. `Tab` and the arrows walk the planets, and the
///   moons of the one the person is at. `mod+1`-`mod+5` bring the left
///   column out on one of its places.
/// - `Space` catches up: it goes to the next thing that waits, stopped or
///   came in (`round.rs`; there `Left` and `Right` step, `Enter` opens it
///   whole, `o` the page it points at, `/` replies, `e` puts it away). `1`-`9` take the
///   answer with that number while Nova asks, and go to a planet when it
///   does not. `Enter` takes the recommended answer of a decision the person
///   walked to, where the rules allow one (`queue::enter`).
/// - `r` reads the next result, `e` settles the open (or selected) read
///   project, `l` opens the planet's history, `mod+z` puts the last settled
///   project back, `mod+n` opens Nova.
/// - `?` lays all of these over the garden (`keys.rs`).
pub fn on_key(s: &mut State, ev: &KeyEvent, tx: &mut Tx) -> bool {
    sheet::beheld(s, tx);
    // Over the garden lies the sheet of keys: whatever is pressed puts it
    // down, and does what it says there.
    if s.mission.keys {
        tx.animated();
        s.mission.keys = false;
        if only_closes(&ev.key) {
            return true;
        }
    }
    if ev.is_command('z') && !ev.mods.shift {
        return undo(s, tx);
    }
    if ev.is_command('n') && !ev.mods.shift {
        talk::open(s, tx);
        return true;
    }
    if let Key::Command(c) = &ev.key
        && !ev.mods.shift
        && !ev.mods.alt
        && let Some(place) = c
            .to_digit(10)
            .and_then(|n| desk::Place::ALL.get((n as usize).wrapping_sub(1)))
    {
        desk::show(s, *place, tx);
        return true;
    }
    if ev.mods.cmd || ev.mods.ctrl || ev.mods.alt {
        return false;
    }
    // Setup's fields and buttons have theirs.
    if super::setup::in_front(s) && !s.mission.bar.input.focused {
        return false;
    }
    // A field has the keys (the bar, the ledger's search, the chat inside
    // "Show the work"): only `Esc` is the map's.
    let m = &s.mission;
    let bar_has = m.bar.input.focused;
    let sheet_has = sheet::writing(s);
    let field_has =
        sheet_has || m.ledger.as_ref().is_some_and(|l| l.query.focused) || desk::typing(s);
    if bar_has || field_has {
        if ev.key != Key::Escape {
            return false;
        }
        tx.animated();
        if bar_has {
            bar::dismiss(s);
            return true;
        }
        if sheet_has {
            sheet::rest(s);
            return true;
        }
        return desk::rest(s) || back(s, tx);
    }
    // Under the conversation there is one thing to type into.
    if talk::showing(s)
        && let Key::Text(typed) = &ev.key
        && typed.chars().all(|c| !c.is_control())
    {
        bar::focus(s, typed);
        return true;
    }
    if round::hears(s) {
        let took = match &ev.key {
            Key::Left => round::step(s, false, tx),
            Key::Right => round::step(s, true, tx),
            Key::Enter => round::open(s, tx),
            Key::Text(t) if t.as_str() == "/" => round::reply(s, tx),
            Key::Text(t) if t.as_str() == "e" => round::put_away(s, tx),
            Key::Text(t) if t.as_str() == "o" => round::look(s, tx),
            _ => false,
        };
        if took {
            return true;
        }
    }
    match &ev.key {
        Key::Escape => {
            tx.animated();
            // What the column's foot opened, then the garden, a step at a
            // time.
            desk::back(s) || back(s, tx)
        }
        Key::Enter => queue::enter(s, tx) || index::activate(s, tx),
        Key::Tab | Key::Down => index::walk(s, !ev.mods.shift || ev.key == Key::Down, tx),
        Key::Up => index::walk(s, false, tx),
        Key::Left => turn(s, false, tx),
        Key::Right => turn(s, true, tx),
        Key::Text(t) => match t.as_str() {
            " " => round::next(s, tx),
            "?" => {
                super::keys::toggle(s, tx);
                true
            }
            "0" => {
                tx.animated();
                back(s, tx)
            }
            "@" => {
                bar::focus(s, "@");
                true
            }
            // `/` puts the caret in the open sheet, else opens the
            // conversation, or up close the line to the profile there.
            "/" => {
                tx.animated();
                if sheet::write(s, "") {
                    return true;
                }
                if bar::address(s) == bar::Address::Nova {
                    talk::open(s, tx);
                } else {
                    bar::focus(s, "");
                }
                true
            }
            "e" if settle_target(s).is_some() => {
                tx.animated();
                if let Some(project_id) = settle_target(s) {
                    super::settle(s, &project_id, tx);
                }
                true
            }
            "l" if s.mission.focus.is_some() && s.mission.sheet.is_none() => {
                if let Some(profile_id) = s.mission.focus.clone() {
                    ledger::open(s, Some(&profile_id), tx);
                }
                true
            }
            "r" => rest::read_next(s, tx),
            digit if digit.parse::<usize>().is_ok_and(|n| (1..=9).contains(&n)) => {
                let n = digit.parse::<usize>().unwrap_or(1);
                if round::take_number(s, n, tx)
                    || ask::take_number(s, n, tx)
                    || queue::take_number(s, n, tx)
                    || moves::take_number(s, n, tx)
                {
                    return true;
                }
                let Some(id) = index::order(s).get(n - 1).map(|p| p.profile_id.clone()) else {
                    return false;
                };
                tx.animated();
                super::close_panels(s);
                focus_profile(s, &id);
                true
            }
            // Anything else printable starts a message.
            typed if !typed.is_empty() && typed.chars().all(|c| !c.is_control()) => {
                if !sheet::write(s, typed) {
                    bar::focus(s, typed);
                }
                true
            }
            _ => false,
        },
        _ => false,
    }
}

/// What only puts the sheet of keys down: its own two keys, and those that
/// answer or put away, for what they would act on lies hidden under it.
fn only_closes(key: &Key) -> bool {
    match key {
        Key::Escape | Key::Enter => true,
        Key::Text(t) => matches!(t.as_str(), "?" | "e") || t.chars().all(|c| c.is_ascii_digit()),
        _ => false,
    }
}

/// Capture Escape before Rune blurs the field, so even a non-empty draft
/// returns to the map. A text field also swallows
/// Backspace even when it is empty, so the field's own key handler never
/// hears it: this is where Backspace in the bar's empty field lets a picked
/// `@profile` go, back to the open sheet's task or the camera's profile.
pub fn on_key_capture(s: &mut State, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if s.page != Page::Mission {
        return false;
    }
    if ev.key == Key::Escape && sheet::writing(s) {
        tx.animated();
        sheet::rest(s);
        return true;
    }
    if !s.mission.bar.input.focused {
        return false;
    }
    if ev.key == Key::Escape {
        tx.animated();
        bar::dismiss(s);
        return true;
    }
    let bar = &mut s.mission.bar;
    if ev.key != Key::Backspace || !bar.input.text.is_empty() || bar.picked.is_none() {
        return false;
    }
    tx.animated();
    bar.picked = None;
    true
}
