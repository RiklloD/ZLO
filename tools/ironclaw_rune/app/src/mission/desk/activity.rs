//! Activity: everything going on, strongest first. What waits on the person
//! is said as its question, what is new as what was found, what runs as what
//! it does this second. A press flies to where it is. At its foot, how the
//! person wants to hear of what waits.

use rune::{Cursor, El, Tx, col, el, row, text};
use zlo_client::mission::MissionPresenceMode;

use super::going::{self, Thing};
use super::lately;
use super::parts::{self, APART, GUTTER, HANG};
use crate::design::motion;
use crate::icons;
use crate::mission::model::NodeId;
use crate::mission::sky::Sign;
use crate::mission::{made, optics, pane, phrase, words};
use crate::state::State;

/// The planet at a row's start.
const BALL: f32 = 14.;

fn title(sign: Sign) -> &'static str {
    match sign {
        Sign::Asks => "Waiting on you",
        Sign::Broken => "Stopped",
        Sign::News => "New to read",
        Sign::Working | Sign::Still => "Working",
    }
}

/// Whether whose it is can stand whole after `title` in `room` points: the
/// title says more, and the ball before the row has its planet's face.
fn fits_beside(title: &str, whose: &str, room: f32) -> bool {
    let wide = |words: &str| phrase::width(words, &optics::line());
    wide(title) + 8. + wide(whose) <= room
}

/// The words of a row, by what kind of thing it is.
fn said(s: &State, sign: Sign, thing: &Thing) -> El {
    let p = &s.palette;
    let since = thing.since.map(|x| words::since(x, s.mission.now_ms()));
    let at = since.map(|x| parts::time(s, x));
    let muted = p.text_muted;
    let words = col().grow(1.).min_w(0.).gap(1.);
    // What is asked is what matters; of what, and whose it is, stands
    // under it.
    if sign == Sign::Asks {
        let asked = thing.said.clone().unwrap_or_else(|| thing.title.clone());
        let mut under = vec![(thing.title.clone(), muted)];
        if asked == thing.title {
            under.clear();
        }
        let room = super::width(s) - 2. * parts::GUTTER - BALL - parts::GAP;
        if under.is_empty() || fits_beside(&thing.title, &thing.profile, room) {
            under.push((thing.profile.clone(), p.text_faint));
        }
        return words
            .child(
                row()
                    .w_full()
                    .gap(10.)
                    .child(
                        el().grow(1.).min_w(0.).child(
                            text(asked)
                                .font(optics::name())
                                .color(p.text)
                                .w_full()
                                .wrap_anywhere()
                                .max_lines(3),
                        ),
                    )
                    .children(at),
            )
            .child(parts::under_to(under, room));
    }
    let ink = if sign == Sign::Working {
        p.text.mix(p.text_muted, 0.35)
    } else {
        p.text
    };
    let mut end = el().h(19.).children(at);
    if sign == Sign::News {
        // Read it without opening it.
        let project = thing.project_id.clone();
        end = el()
            .h(19.)
            .child(el().group_opacity(1., 0.).child(end))
            .child(
                el().pin(None, Some(-4.), Some(-6.), None)
                    .group_opacity(0., 1.)
                    .child(
                        pane::sign_button(
                            s,
                            &format!("mc-now-read-{}", thing.id.key()),
                            &icons::CHECK,
                            "Mark read",
                        )
                        .on_press(move |s: &mut State, tx: &mut Tx| {
                            tx.animated();
                            crate::mission::mark_read(s, &project);
                        }),
                    ),
            );
    }
    let words = words.child(
        row()
            .w_full()
            .gap(10.)
            .child(parts::name(thing.title.clone(), ink))
            .child(end),
    );
    match (sign, &thing.said) {
        // A finding is read here, or enough of it to know.
        (Sign::News | Sign::Broken, Some(found)) => words
            .child(
                text(found.clone())
                    .font(optics::line())
                    .color(muted)
                    .w_full()
                    .wrap_anywhere()
                    .max_lines(2),
            )
            .children(slips(s, thing)),
        (_, Some(doing)) => words.child(parts::under(vec![(doing.clone(), muted)])),
        (_, None) => words.child(parts::under(vec![(thing.profile.clone(), muted)])),
    }
}

/// What it made, to be opened from here.
fn slips(s: &State, thing: &Thing) -> Option<El> {
    let key = format!("mc-now-{}", thing.id.key());
    let changed = thing.changed.as_ref().map(|(by, c)| (by.as_str(), *c));
    match &thing.made {
        Some((thread, made)) => made::slips(s, &key, thread, made, changed),
        None => made::slips(s, &key, "", &[], changed),
    }
}

fn line(s: &State, sign: Sign, thing: Thing) -> El {
    let spoken = [
        Some(&thing.title),
        Some(&thing.profile),
        thing.said.as_ref(),
    ]
    .into_iter()
    .flatten()
    .cloned()
    .collect::<Vec<_>>()
    .join(", ");
    let words = said(s, sign, &thing);
    let planet = NodeId::Profile(thing.profile_id.clone());
    let (id, ask) = (thing.id.clone(), thing.ask);
    let thread = match &thing.id {
        NodeId::Task(id) | NodeId::Project(id) => id.as_str(),
        _ => "",
    };
    parts::thread_row(s, format!("mc-now-{}", thing.id.key()), spoken, thread)
        .motion(motion::row_resort())
        .transition(motion::reveal())
        .on_hover_change(move |s: &mut State, inside, _: &mut Tx| {
            // Its planet answers as if the pointer were over it there.
            let hover = &mut s.mission.hover;
            if inside {
                *hover = Some(planet.clone());
            } else if hover.as_ref() == Some(&planet) {
                *hover = None;
            }
        })
        .on_press(move |s: &mut State, tx: &mut Tx| match &ask {
            Some(item) => crate::mission::go_to_attention(s, item, tx),
            None => crate::mission::open_node(s, &id, tx),
        })
        .child(parts::sign(pane::ball(s, &thing.profile_id, BALL), BALL))
        .child(words)
}

/// How the person hears of what waits on them, in words.
const WAYS: [(MissionPresenceMode, &str, &str); 3] = [
    (
        MissionPresenceMode::Here,
        "Tell me here",
        "Nova says it, then this computer notifies you",
    ),
    (
        MissionPresenceMode::Away,
        "My phone",
        "It goes to your phone",
    ),
    (
        MissionPresenceMode::Quiet,
        "Stay quiet",
        "It only shows in the garden",
    ),
];

fn presence(s: &State) -> El {
    const H: f32 = 30.;
    let p = &s.palette;
    let now = s.prefs.mission_presence;
    let wide = |label: &str| phrase::width(label, &optics::word()).ceil() + 1.;
    // A slim column keeps the words whole and draws them together.
    let all: f32 = WAYS.iter().map(|(_, label, _)| wide(label)).sum();
    let room = super::width(s) - 2. * (GUTTER - HANG);
    let beside = ((room - all) / 6.).clamp(1., HANG);
    let mut at = 0.;
    let mut wash = el();
    let mut line = row().w_full().h(H);
    for (mode, label, help) in WAYS {
        let on = mode == now;
        let w = wide(label) + 2. * beside;
        if on {
            wash = el()
                .key("mc-reach-wash")
                .pin(Some(at), Some(0.), None, None)
                .size(w, H)
                .radius(optics::CONTROL_RADIUS)
                .fill(optics::wash(p))
                .inert()
                .a11y_hidden()
                .motion(motion::pill());
        }
        at += w;
        line = line.child(
            row()
                .key(format!("mc-reach-{label}"))
                .w(w)
                .h(H)
                .center()
                .hover_group()
                .role("radio")
                .cursor(Cursor::Pointer)
                .label(format!("{label}: {help}"))
                .help(help)
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    tx.animated();
                    motion::tick(tx);
                    super::keep(s, |p| p.mission_presence = mode);
                })
                .child(
                    text(label)
                        .font(optics::word())
                        .color(if on { p.text } else { p.text_muted })
                        .group_color(p.text),
                ),
        );
    }
    col()
        .key("mc-reach")
        .w_full()
        .pt(10.)
        .pb(6.)
        .gap(4.)
        .role("radiogroup")
        .label("When something waits on you")
        .child(
            text("When something waits on you")
                .font(optics::small())
                .color(p.text_faint)
                .px(GUTTER),
        )
        .child(
            el().px(GUTTER - HANG)
                .child(el().w_full().h(H).child(wash).child(line)),
        )
}

pub fn view(s: &State) -> El {
    let p = &s.palette;
    let groups = going::groups(s);
    let mut list = col().key("mc-now-list").w_full().gap(APART);
    // What matters most is said first, in words.
    let waits = match groups.first() {
        Some((Sign::Asks, things)) => things.len(),
        _ => 0,
    };
    let lately = lately::view(s);
    let later = crate::mission::held::starts(s);
    let first = if groups.is_empty() && lately.is_none() && later.is_none() {
        let then = if crate::onboarding::mute(s) {
            "Nothing is running either. Your agents need an AI account first."
        } else {
            "Nothing is running either. Ask Nova for something."
        };
        parts::empty(s, "Nothing waits on you", then)
    } else {
        parts::lead(
            s,
            match waits {
                0 => "Nothing waits on you".to_string(),
                1 => "One thing waits on you".into(),
                n => format!("{} things wait on you", phrase::capital(&phrase::count(n))),
            },
        )
    };
    list = list.child(if waits > 0 {
        first.color(optics::orange(p))
    } else {
        first
    });
    for (sign, things) in groups {
        list = list.child(
            col()
                .key(format!("mc-now-{sign:?}"))
                .w_full()
                .gap(3.)
                .role("group")
                .label(title(sign))
                // The leading words are the first group's heading.
                .children((sign != Sign::Asks).then(|| {
                    parts::heading(
                        title(sign),
                        match sign {
                            Sign::Broken => optics::crimson(p),
                            _ => p.text_faint,
                        },
                    )
                }))
                .mt(if sign == Sign::Asks { 10. - APART } else { 0. })
                .child(parts::rows(things.into_iter().map(|x| line(s, sign, x)))),
        );
    }
    list = list.children(later).children(lately);
    col()
        .key("mc-now")
        .w_full()
        .h_full()
        .min_h(0.)
        .child(parts::scroll("mc-now-scroll", list))
        .child(presence(s))
}

#[cfg(test)]
mod tests {
    use super::fits_beside;

    /// "Neighbourhood Allotment…  Round t…": neither name could be read.
    #[test]
    fn whose_it_is_stands_beside_a_title_only_where_both_can_be_read() {
        assert!(fits_beside("Water bills", "Garden Notes", 235.));
        assert!(!fits_beside(
            "A poster for the spring sale",
            "Garden Notes",
            235.
        ));
        assert!(fits_beside(
            "A poster for the spring sale",
            "Garden Notes",
            420.
        ));
    }
}
