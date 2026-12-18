//! The map's deadlines and keys: `poll` (one-shot timers only) and `on_key`.

use std::time::{Duration, Instant};

use rune::{Key, KeyEvent, Tx};
use zlo_client::mission::MapProjectState;

use super::camera::Level;
use super::model::NodeId;
use super::{back, bar, finish_settle, focus_profile, index, ledger, live, lively, queue, sheet};
use super::{next_attention, undo_settle};
use crate::state::{Page, State};

/// Timers, all one-shot: let entered nodes spring, finish a settle, settle
/// what was read hours ago, escalate what was left unseen, drop a toast,
/// step the planning ring, and turn the working times over each minute.
/// Never a standing timer: one wake at the next thing due, and none when
/// nothing is. Away from the page it asks for nothing at all.
pub fn poll(s: &mut State, tx: &mut Tx) -> bool {
    // The streams follow the page: open while it shows, closed when not.
    let mut changed = live::sync(s, tx);
    if s.page != Page::Mission {
        s.mission.wake = None;
        s.mission.motion.rest_dash();
        s.mission.motion.rest_clock();
        return changed;
    }
    let now = Instant::now();
    if s.mission.motion.has_pending() {
        s.mission.motion.release();
    }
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

    let live = lively(s) && !s.fixture;
    let near_level = s.mission.camera.level >= Level::L2;
    let focused = s.mission.focus.as_ref().and_then(|id| {
        s.mission
            .store
            .map
            .profiles
            .iter()
            .find(|p| &p.profile_id == id)
    });
    let planning = focused.is_some_and(|p| {
        p.projects
            .iter()
            .any(|x| x.state == MapProjectState::Planning)
    });
    let working = focused.is_some_and(|p| {
        p.projects
            .iter()
            .any(|x| x.working_since.is_some() || x.tasks.iter().any(|t| t.working_since.is_some()))
    });
    if live && near_level && planning {
        let wait = s.mission.motion.step_dash(now);
        soonest(now + wait);
    } else {
        s.mission.motion.rest_dash();
    }
    // The map breathes while anything works or waits: Nova's optic turns
    // on a clock stepped here, thirty times a second, with no commit.
    if super::ambient(s) && bar::mood(s) != bar::Mood::Idle {
        let wait = s.mission.motion.step_clock(now);
        soonest(now + wait);
    } else {
        s.mission.motion.rest_clock();
    }
    if live && near_level && working {
        let minute = now_ms.div_euclid(60_000);
        if minute != s.mission.minute {
            s.mission.minute = minute;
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

/// The map's keys.
///
/// - Typing goes to Nova's command line; `/` opens it empty and `@` starts
///   picking who it is for. `Left` and `Right` turn Nova's spotlight.
/// - `1`–`9` fly to a profile, `0` and `Esc` back out one level.
/// - `Space` goes to the next thing that needs the person. `Enter` then
///   takes its recommended choice, where the rules allow one
///   (`queue::enter`); otherwise `Enter` opens what the index cursor is on.
/// - `Tab` and the arrows walk the index.
/// - `e` settles the open (or selected) read project, `l` opens the focused
///   profile's ledger, `mod+z` puts the last settled project back, `mod+n`
///   opens Nova.
pub fn on_key(s: &mut State, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if ev.is_command('z') && !ev.mods.shift {
        return undo_settle(s, tx);
    }
    if ev.is_command('n') && !ev.mods.shift {
        sheet::open_nova(s, tx);
        return true;
    }
    if ev.mods.cmd || ev.mods.ctrl || ev.mods.alt {
        return false;
    }
    // A field has the keys (the bar, the ledger's search, the chat inside
    // "Show the work"): only `Esc` is the map's.
    let m = &s.mission;
    let bar_has = m.bar.input.focused;
    let field_has = m.ledger.as_ref().is_some_and(|l| l.query.focused)
        || (m.sheet.as_ref().is_some_and(|x| x.work)
            && s.chat.as_ref().is_some_and(|c| c.composer.focused));
    if bar_has || field_has {
        if ev.key != Key::Escape {
            return false;
        }
        tx.animated();
        if bar_has {
            let bar = &mut s.mission.bar;
            bar.input.focused = false;
            if bar.input.text.is_empty() {
                bar.picked = None;
            }
            return true;
        }
        return back(s);
    }
    match &ev.key {
        Key::Escape => {
            tx.animated();
            back(s)
        }
        Key::Enter => queue::enter(s, tx) || index::activate(s, tx),
        Key::Tab | Key::Down => index::walk(s, !ev.mods.shift || ev.key == Key::Down),
        Key::Up => index::walk(s, false),
        // Nova turns its spotlight to the next thing that waits. It only
        // looks: nothing is answered and nothing opens.
        Key::Left => queue::step(s, false, tx),
        Key::Right => queue::step(s, true, tx),
        Key::Text(t) => match t.as_str() {
            " " => next_attention(s, tx),
            "0" => {
                tx.animated();
                back(s)
            }
            "@" => {
                bar::focus(s, "@");
                true
            }
            // `/` opens Nova's command line with nothing in it.
            "/" => {
                tx.animated();
                bar::focus(s, "");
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
                    ledger::open(s, &profile_id, tx);
                }
                true
            }
            digit if digit.parse::<usize>().is_ok_and(|n| (1..=9).contains(&n)) => {
                let n = digit.parse::<usize>().unwrap_or(1);
                let Some(id) = s
                    .mission
                    .placed
                    .profiles
                    .get(n - 1)
                    .map(|p| p.profile_id.clone())
                else {
                    return false;
                };
                tx.animated();
                super::close_panels(s);
                focus_profile(s, &id, tx);
                true
            }
            // Anything else printable starts a message in the bar.
            typed if !typed.is_empty() && typed.chars().all(|c| !c.is_control()) => {
                bar::focus(s, typed);
                true
            }
            _ => false,
        },
        _ => false,
    }
}

/// Keys taken before the focused field sees them. A text field swallows
/// Backspace even when it is empty, so the field's own key handler never
/// hears it: this is where Backspace in the bar's empty field lets a picked
/// `@profile` go, back to the open sheet's task or the camera's profile.
pub fn on_key_capture(s: &mut State, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let bar = &mut s.mission.bar;
    if s.page != Page::Mission
        || ev.key != Key::Backspace
        || !bar.input.focused
        || !bar.input.text.is_empty()
        || bar.picked.is_none()
    {
        return false;
    }
    tx.animated();
    bar.picked = None;
    true
}
