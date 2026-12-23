//! Routines: what runs by itself, in the order it will. Its time stands
//! before its name, how often it runs and how it last went under it. Under
//! the pointer that gives way to Run now and Pause.

use std::collections::{BTreeMap, HashMap};

use rune::{El, Tx, col, el, row, text};
use zlo_client::product_wire::RebornAutomationInfo;
use zlo_client::schedules::ScheduleInfo;
use zlo_client::{AutomationAction, Client, ClientError};

use super::parts::{self, APART, GUTTER, HANG};
use super::timetable::{self, Item, Kind, Part};
use crate::chat::side::machines;
use crate::design::motion;
use crate::icons;
use crate::mission::sky::Sign;
use crate::mission::{ahead, optics, pane, phrase, words};
use crate::remote::EnvState;
use crate::state::{Page, State};

/// The column the times stand in.
const TIME_W: f32 = 44.;

/// What one computer keeps.
#[derive(Default)]
pub struct List {
    pub schedules: Vec<ScheduleInfo>,
    pub automations: Vec<RebornAutomationInfo>,
    /// Its scheduler is switched off: nothing there runs by itself.
    pub off: bool,
    pub read: bool,
    pub trouble: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Act {
    Run,
    Pause,
    Resume,
}

#[derive(Default)]
pub struct Routines {
    /// By computer.
    pub lists: BTreeMap<String, List>,
    /// What was asked of one and is not answered yet.
    busy: HashMap<(String, String), Act>,
}

impl Routines {
    pub fn forget_asks(&mut self) {
        self.busy.clear();
    }
}

async fn read(c: Client) -> Result<List, ClientError> {
    let schedules = match c.list_schedules().await {
        Ok(list) => list,
        // silent-ok: a gateway without schedules keeps routines only.
        Err(e) if e.is_not_found() => Vec::new(),
        Err(e) => return Err(e),
    };
    let all = c.list_automations().await?;
    Ok(List {
        schedules,
        automations: all.automations,
        off: !all.scheduler_enabled,
        read: true,
        trouble: None,
    })
}

/// Read every connected computer's.
pub fn load(s: &mut State) {
    let fleet: Vec<(String, bool)> = machines::fleet(s)
        .iter()
        .map(|m| (m.key.clone(), matches!(m.state, EnvState::Connected)))
        .collect();
    let lists = &mut s.mission.desk.routines.lists;
    lists.retain(|key, _| fleet.iter().any(|(k, _)| k == key));
    for (key, connected) in fleet {
        if connected {
            load_one(s, key);
        }
    }
}

fn load_one(s: &mut State, key: String) {
    s.mission
        .desk
        .routines
        .lists
        .entry(key.clone())
        .or_default();
    let of = key.clone();
    super::ask(s, &key, read, move |s, result, _| {
        let list = s.mission.desk.routines.lists.entry(of).or_default();
        match result {
            Ok(new) => *list = new,
            // What was read before stays.
            Err(e) => list.trouble = Some(phrase::refusal(&e)),
        }
    });
}

/// Computers keep each other's schedules, switched off where they do not
/// run. Such a copy is no routine of its own: only the one that runs stands
/// for it, and one paused everywhere stands once, where it last ran.
fn without_copies(items: Vec<Item>) -> Vec<Item> {
    let mut paused: HashMap<(Kind, String), Item> = HashMap::new();
    let mut out: Vec<Item> = Vec::new();
    for item in items {
        if !item.paused {
            out.push(item);
            continue;
        }
        let kept = paused.entry((item.kind, item.id.clone()));
        kept.and_modify(|kept| {
            if kept.last.is_none() && item.last.is_some() {
                *kept = item.clone();
            }
        })
        .or_insert(item);
    }
    paused.retain(|(kind, id), _| !out.iter().any(|x| x.kind == *kind && x.id == *id));
    out.extend(paused.into_values());
    out
}

/// The other computers a schedule kept here, `id`, runs on.
pub fn runs_on(s: &State, id: &str) -> Vec<String> {
    let here = s.onboarding.computer.key();
    let lists = &s.mission.desk.routines.lists;
    machines::fleet(s)
        .into_iter()
        .filter(|m| m.key != here)
        .filter(|m| {
            lists.get(&m.key).is_some_and(|list| {
                !list.off && list.schedules.iter().any(|x| x.id == id && x.enabled)
            })
        })
        .map(|m| m.label)
        .collect()
}

/// Every routine there is, in the order they run.
pub fn items(s: &State) -> Vec<Item> {
    let now = s.mission.now_ms();
    let fleet = machines::fleet(s);
    let mut out = Vec::new();
    for (key, list) in &s.mission.desk.routines.lists {
        let machine = fleet.iter().find(|m| &m.key == key);
        let status = |thread: &str| machine.and_then(|m| m.status(thread));
        out.extend(
            list.schedules
                .iter()
                .map(|x| timetable::schedule(key, x, status, now)),
        );
        out.extend(
            list.automations
                .iter()
                .filter_map(|x| timetable::automation(key, x, now)),
        );
    }
    let mut out = without_copies(out);
    out.sort_by_cached_key(|x| {
        let next = x.next.unwrap_or(i64::MAX);
        (timetable::part(x, now), next, x.name.clone())
    });
    out
}

/// What runs by itself next, on any computer whose scheduler is on: its name
/// and when.
pub fn next(s: &State) -> Option<(String, i64)> {
    let now = s.mission.now_ms();
    let lists = &s.mission.desk.routines.lists;
    let on = |x: &Item| lists.get(&x.computer).is_some_and(|list| !list.off);
    let soon = items(s)
        .into_iter()
        .filter(|x| !x.paused && on(x))
        .filter_map(|x| Some((x.name, x.next.filter(|next| *next > now)?)));
    soon.min_by_key(|(_, next)| *next)
}

/// One that was to run by now has: its list is old.
pub fn due(s: &State) -> bool {
    let now = s.mission.now_ms();
    let lists = &s.mission.desk.routines.lists;
    let on = |x: &Item| lists.get(&x.computer).is_some_and(|list| !list.off);
    items(s)
        .iter()
        .any(|x| on(x) && x.next.is_some_and(|next| next < now))
}

fn act(s: &mut State, item: &Item, act: Act, tx: &mut Tx) {
    let who = (item.computer.clone(), item.id.clone());
    let routines = &mut s.mission.desk.routines;
    if routines.busy.contains_key(&who) {
        return;
    }
    tx.animated();
    routines.busy.insert(who.clone(), act);
    #[cfg(test)]
    let asked = format!("{act:?} {}", item.id).to_lowercase();
    #[cfg(test)]
    s.mission.desk.asked.push((item.computer.clone(), asked));
    let (kind, id) = (item.kind, item.id.clone());
    let (name, key) = (item.name.clone(), item.computer.clone());
    super::ask(
        s,
        &item.computer,
        move |c| async move {
            match (kind, act) {
                (Kind::Schedule, Act::Run) => c.run_schedule(&id).await.map(|_| ()),
                (Kind::Schedule, act) => c
                    .set_schedule_enabled(&id, act == Act::Resume)
                    .await
                    .map(|_| ()),
                (Kind::Automation, act) => {
                    let act = match act {
                        Act::Run => AutomationAction::RunNow,
                        Act::Pause => AutomationAction::Pause,
                        Act::Resume => AutomationAction::Resume,
                    };
                    c.automation_action(&id, act).await.map(|_| ())
                }
            }
        },
        move |s, result, tx| {
            tx.animated();
            s.mission.desk.routines.busy.remove(&who);
            if let Err(e) = result {
                let why = phrase::refusal(&e);
                let what = match act {
                    Act::Run => "did not start",
                    Act::Pause => "is not paused",
                    Act::Resume => "is still paused",
                };
                crate::mission::notice(s, format!("\u{201c}{name}\u{201d} {what}. {why}"), tx);
            }
            load_one(s, key);
        },
    );
}

/// Open what its last run did.
fn open(s: &mut State, item: &Item, tx: &mut Tx) {
    let Some(thread) = item.last.as_ref().and_then(|x| x.thread.clone()) else {
        crate::workspace::show(s, Page::Automations);
        return;
    };
    super::visit(s, &item.computer, &thread, &item.name, tx);
}

fn line(s: &State, item: Item, on: Option<String>) -> El {
    let p = &s.palette;
    let now = s.mission.now_ms();
    let busy = s
        .mission
        .desk
        .routines
        .busy
        .get(&(item.computer.clone(), item.id.clone()));
    let time = timetable::at(&item, now);
    let ink = if item.paused { p.text_muted } else { p.text };
    let mut said = vec![(item.often.clone(), p.text_muted)];
    if let Some(last) = &item.last {
        let ink = match last.sign {
            Sign::Still | Sign::Working => p.text_faint,
            sign => words::sign_ink(p, sign),
        };
        said.push((last.said.clone(), ink));
    }
    let spoken = std::iter::once(item.name.clone())
        .chain(said.iter().map(|(words, _)| words.clone()))
        .collect::<Vec<_>>()
        .join(", ");
    let word = |key: &str, label: &str, what: Act| {
        let of = item.clone();
        let id = format!("mc-routine-{key}-{}-{}", item.id, item.computer);
        pane::word(s, &id, label)
            .h(20.)
            .on_press(move |s: &mut State, tx: &mut Tx| act(s, &of, what, tx))
    };
    let under = match busy {
        Some(what) => el().w_full().child(parts::under(vec![(
            match what {
                Act::Run => "Starting",
                Act::Pause => "Pausing",
                Act::Resume => "Waking it",
            }
            .into(),
            p.text_muted,
        )])),
        None => {
            let acts = row()
                // At the end: the middle of a row opens it.
                .pin(None, Some(-1.), Some(-HANG), None)
                .group_opacity(0., 1.)
                .child(word("run", "Run now", Act::Run))
                .child(if item.paused {
                    word("resume", "Resume", Act::Resume)
                } else {
                    word("pause", "Pause", Act::Pause)
                });
            el().w_full()
                .child(
                    el().w_full()
                        .group_opacity(1., 0.)
                        .child(parts::under(said)),
                )
                .child(acts)
        }
    };
    let of = item.clone();
    let key = format!("mc-routine-{}-{}", item.id, item.computer);
    let mut out = parts::pressed(s, key, spoken)
        .motion(motion::row_resort())
        .on_press(move |s: &mut State, tx: &mut Tx| open(s, &of, tx));
    out = out.child(el().w(TIME_W).child(if time.is_empty() {
        let sign = if item.paused {
            &icons::PAUSE
        } else {
            &icons::ZAP
        };
        parts::sign(rune::icon(sign, 13.).color(p.text_faint), 13.)
    } else {
        text(time).font(optics::name()).color(p.text_muted)
    }));
    out.child(
        col()
            .grow(1.)
            .min_w(0.)
            .gap(1.)
            .child(
                row()
                    .w_full()
                    .gap(10.)
                    .child(parts::name(item.name.clone(), ink))
                    .children(on.map(|on| parts::time(s, on))),
            )
            .child(under),
    )
}

/// The computers whose routines are not here, and why nothing may run.
fn missing(s: &State) -> Vec<String> {
    let mut out = Vec::new();
    let mut away = Vec::new();
    for m in machines::fleet(s) {
        let list = s.mission.desk.routines.lists.get(&m.key);
        if !matches!(m.state, EnvState::Connected) {
            away.push(m.label.clone());
        } else if list.is_some_and(|l| l.off) {
            out.push(format!(
                "Scheduling is switched off on {}: nothing runs there by itself.",
                m.label
            ));
        } else if let Some(why) = list.and_then(|l| l.trouble.as_ref()) {
            out.push(format!("{} could not be read. {why}", m.label));
        }
    }
    match away.split_last() {
        None => {}
        Some((one, [])) => out.push(format!("{one} is away, so its routines are not here.")),
        Some((last, rest)) => out.push(format!(
            "{} and {last} are away, so their routines are not here.",
            rest.join(", ")
        )),
    }
    out
}

pub fn view(s: &State) -> El {
    let p = &s.palette;
    let now = s.mission.now_ms();
    let items = items(s);
    let lists = &s.mission.desk.routines.lists;
    let here = s.onboarding.computer.key();
    let fleet = machines::fleet(s);
    let label = |key: &str| fleet.iter().find(|m| m.key == key).map(|m| m.label.clone());
    let mut list = col().w_full().gap(APART);
    let dates = ahead::all(s);
    let near = dates.first().filter(|x| x.days < 7);
    if let Some(date) = near {
        list = list.child(parts::lead(s, format!("{} is {}", date.what, date.told())));
    } else if items.is_empty() && dates.is_empty() {
        let waits = lists.is_empty() || lists.values().any(|l| !l.read && l.trouble.is_none());
        list = list.child(if waits {
            parts::note(s, "Reading what is scheduled")
        } else {
            let then = "Tell Nova a day to keep, like \u{201c}the exam is on the 14th\u{201d}, or \
                        what to do and when: \u{201c}every morning at 8, sum up my mail\u{201d}.";
            parts::empty(s, "Nothing is planned yet", then)
        });
    } else {
        let next = items.iter().find_map(|x| x.next);
        list = list.child(parts::lead(
            s,
            match next {
                Some(next) => format!("Next one {}", timetable::until(next, now)),
                None if !dates.is_empty() => "Nothing this week".into(),
                None => "Nothing is due by itself".into(),
            },
        ));
    }
    // A day of the person's own stands before what runs on it.
    let mut groups: BTreeMap<Part, Vec<El>> = BTreeMap::new();
    for date in dates {
        let part = match date.days {
            days if days < 7 => Part::Day(days),
            _ => Part::Later,
        };
        let row = ahead::in_calendar(s, date, TIME_W);
        groups.entry(part).or_default().push(row);
    }
    for item in items {
        // Where it runs, when that is another computer.
        let on = label(&item.computer).filter(|_| item.computer != here);
        let part = timetable::part(&item, now);
        groups.entry(part).or_default().push(line(s, item, on));
    }
    for (part, group) in groups {
        let title = timetable::title(&part, now);
        list = list.child(
            col()
                .key(format!("mc-routines-{title}"))
                .w_full()
                .gap(3.)
                .role("group")
                .label(title.clone())
                .child(parts::heading(title, p.text_faint))
                .child(parts::rows(group)),
        );
    }
    for words in missing(s) {
        list = list.child(
            text(words)
                .font(optics::line())
                .color(p.text_faint)
                .px(GUTTER)
                .w_full()
                .wrap(),
        );
    }
    list = list.child(row().px(GUTTER - HANG).child(
        pane::word(s, "mc-routines-all", "All routines").on_press(|s: &mut State, tx: &mut Tx| {
            tx.animated();
            crate::workspace::show(s, Page::Automations);
        }),
    ));
    el().key("mc-routines")
        .w_full()
        .h_full()
        .child(parts::scroll("mc-routines-scroll", list).h_full())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(computer: &str, id: &str, paused: bool, ran: bool) -> Item {
        Item {
            computer: computer.into(),
            kind: Kind::Schedule,
            id: id.into(),
            name: id.into(),
            often: "Every day".into(),
            next: None,
            paused,
            last: ran.then(|| timetable::Last {
                said: "Ran just now".into(),
                sign: Sign::Still,
                thread: None,
            }),
        }
    }

    #[test]
    fn a_copy_kept_on_another_computer_is_no_second_routine() {
        let mut shown: Vec<(String, String)> = without_copies(vec![
            item("mac", "mail", true, false),
            item("fedora", "mail", false, true),
            // Paused everywhere: where it last ran.
            item("mac", "water", true, false),
            item("fedora", "water", true, true),
            // On both, by the person's own switch.
            item("mac", "backup", false, false),
            item("fedora", "backup", false, false),
        ])
        .into_iter()
        .map(|x| (x.id, x.computer))
        .collect();
        shown.sort();
        let want = [
            ("backup", "fedora"),
            ("backup", "mac"),
            ("mail", "fedora"),
            ("water", "fedora"),
        ];
        assert_eq!(shown, want.map(|(a, b)| (a.to_string(), b.to_string())));
    }
}
