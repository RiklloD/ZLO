//! "What holds here": the person's words and answers every agent of the
//! profile is told, each to be taken back, and a line to add one.

use rune::text;

use super::*;
use crate::mission::holding::{self, Holding};
use crate::pages::common::controls::press_icon;

/// How long one may be, as the gateway has it.
const MOST: usize = 300;

/// Keep what the line says.
pub(super) fn add(s: &mut State) {
    let Some(profile) = s.pages.profiles.selected.clone() else {
        return;
    };
    let words = s.pages.profiles.word.text.split_whitespace();
    let words: String = words.collect::<Vec<_>>().join(" ");
    let words: String = words.chars().take(MOST).collect();
    if words.is_empty() {
        return;
    }
    s.pages.profiles.word.replace_text(String::new());
    holding::hold(s, &profile, &words);
}

fn line(s: &State, k: &Kit, of: Holding) -> El {
    let p = &s.palette;
    let now = s.mission.now_ms();
    let when = crate::mission::while_ago(of.at, now);
    let under = match (&of.question, of.everywhere) {
        (Some(question), _) => format!("{question} You answered {when}."),
        (None, true) => format!("Everywhere. Said {when}."),
        (None, false) => format!("Said {when}."),
    };
    let key = format!("holds-{}", of.key());
    let words = col()
        .grow(1.0)
        .min_w(0.0)
        .gap(1.0)
        .child(
            text(of.text.clone())
                .font(sm_medium())
                .color(p.text)
                .w_full()
                .wrap_anywhere(),
        )
        .child(
            text(under)
                .font(xs())
                .color(p.text_muted)
                .w_full()
                .wrap_anywhere(),
        );
    let off = press_icon(
        k,
        &format!("{key}-off"),
        &icons::CLOSE,
        "It holds no longer",
        move |s: &mut State| holding::drop_word(s, &of),
    );
    row()
        .key(key)
        .w_full()
        .px(16.0)
        .py(10.0)
        .gap(12.0)
        .items_start()
        .child(words)
        .child(off)
}

/// The group, once the garden knows the profile.
pub(super) fn view(s: &State, k: &Kit) -> Option<El> {
    let p = &s.palette;
    let profile = s.pages.profiles.selected.as_deref()?;
    let all = holding::all(s, profile)?;
    let input = TextInput::new(&s.pages.profiles.word)
        .width(None)
        .placeholder("The club's texts are in German")
        .label("Something that holds from now on")
        .on_edit(|s: &mut State| &mut s.pages.profiles.word)
        .on_submit(|s: &mut State, tx: &mut rune::Tx| {
            tx.animated();
            add(s);
        })
        .build(k)
        .key("holds-new");
    let input = el().w_full().px(12.0).py(10.0).child(input);
    // A new one stands with the words before it, over what was answered.
    let (words, answers): (Vec<_>, Vec<_>) = all.into_iter().partition(|of| of.question.is_none());
    let row = |of| line(s, k, of);
    let words = words.into_iter().map(row).chain([input]);
    let rows: Vec<El> = words.chain(answers.into_iter().map(row)).collect();
    let note = "What you said or decided once. Every agent here keeps to it.";
    Some(
        col()
            .key("profile-holds")
            .w_full()
            .child(group_header(p, "What holds here", Some(note)))
            .child(rows_card(p, rows)),
    )
}
