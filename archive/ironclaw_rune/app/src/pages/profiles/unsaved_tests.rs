//! Edits to a profile are never dropped without a word, and what became of
//! a save is said where the person is looking.

use std::time::Duration;

use super::unsaved::{Leave, Word};
use crate::jobs::harness::Pump;
use crate::pages::providers::motion_tests::{act, frames, rect, runtime};
use crate::state::{Conn, Page, State};
use crate::test_gateway::{Answer, Gateway};

const WAIT: Duration = Duration::from_secs(10);

fn editor(s: &mut State) {
    s.fixture = true;
    s.conn = Conn::Ready;
    s.page = Page::Profiles;
    super::fixture_editor(s);
}

fn click(rt: &mut rune::Runtime<State>, key: &str) {
    let r = rect(rt, key);
    let (x, y) = (r[0] + r[2] / 2., r[1] + r[3] / 2.);
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    frames(rt, 60);
}

/// "Profiles" and "Done" used to drop a rewritten SOUL.md silently.
#[test]
fn leaving_with_edits_asks_first_and_an_untouched_form_just_closes() {
    let mut rt = runtime(editor);
    frames(&mut rt, 60);
    click(&mut rt, "profiles-back");
    assert!(!rt.state.pages.profiles.open, "nothing to lose");

    act(&mut rt, |s| {
        super::select(s, Some("work".into()));
        s.pages.profiles.soul.replace_text("Be kind.");
        s.pages.profiles.about.replace_text("Books");
    });
    frames(&mut rt, 60);
    click(&mut rt, "profiles-back");
    let ps = &rt.state.pages.profiles;
    assert!(ps.open, "it asks");
    assert_eq!(ps.word(), Some(&Word::Leaving(Leave::List)));
    assert_eq!(ps.soul.text, "Be kind.");

    // Writing on is not leaving any more.
    act(&mut rt, |s| {
        s.pages.profiles.about.replace_text("Books and maps")
    });
    assert_eq!(rt.state.pages.profiles.word(), None);
    frames(&mut rt, 60);

    click(&mut rt, "profiles-back");
    click(&mut rt, "profile-cancel");
    let ps = &rt.state.pages.profiles;
    assert!(!ps.open, "discarded, and on to the list");
    super::select(&mut rt.state, Some("work".into()));
    assert_ne!(rt.state.pages.profiles.soul.text, "Be kind.");
}

/// A planet's Settings, pressed while another profile holds edits.
#[test]
fn another_profile_waits_for_the_answer_about_this_one() {
    let mut rt = runtime(editor);
    act(&mut rt, |s| {
        s.pages.profiles.about.replace_text("Books");
        super::edit(s, "work".into());
    });
    let ps = &rt.state.pages.profiles;
    assert_eq!((ps.word(), ps.about.text.as_str()), (None, "Books"));
    act(&mut rt, |s| super::edit(s, "research".into()));
    assert_eq!(
        rt.state.pages.profiles.selected.as_deref(),
        Some("work"),
        "still here"
    );
    frames(&mut rt, 60);
    click(&mut rt, "profile-cancel");
    assert_eq!(
        rt.state.pages.profiles.selected.as_deref(),
        Some("research")
    );
}

/// Back, Esc and another page of Settings used to hide the edits.
#[test]
fn leaving_settings_asks_too_and_esc_takes_the_question_back() {
    let mut s = crate::chat::fixtures::test_state();
    editor(&mut s);
    s.pages.profiles.about.replace_text("Books");
    crate::workspace::show(&mut s, Page::Skills);
    let asks = |s: &State, to: Leave| s.pages.profiles.word() == Some(&Word::Leaving(to));
    assert!(s.page == Page::Profiles && asks(&s, Leave::Page(Page::Skills)));

    let esc = rune::KeyEvent {
        key: rune::Key::Escape,
        mods: rune::Mods::default(),
    };
    assert!(crate::on_key(&mut s, &esc, &mut rune::Tx::default()));
    assert_eq!(s.pages.profiles.word(), None);
    assert!(s.page == Page::Profiles && s.pages.profiles.changed());

    crate::workspace::back_to_threads(&mut s);
    assert!(s.page == Page::Profiles && asks(&s, Leave::Settings));
    super::unsaved::go(&mut s, Leave::Page(Page::Skills));
    assert_eq!(s.page, Page::Skills);
    assert!(!s.pages.profiles.open, "the edits are gone, as asked");
}

/// The bar is in view however long the SOUL.md is, and takes no click from
/// the page's own last row.
#[test]
fn the_bar_stands_under_the_page_in_view() {
    let mut rt = runtime(|s| {
        editor(s);
        s.pages.profiles.about.replace_text("Books");
    });
    frames(&mut rt, 60);
    let (page, bar) = (rect(&rt, "profiles-page"), rect(&rt, "profile-bar-row"));
    assert!(
        (page[1] + page[3] - bar[1]).abs() < 1.,
        "{page:?} then {bar:?}"
    );
    assert!(bar[1] + bar[3] <= 820.5, "{bar:?}");
}

/// A new profile is written name first, and asked for by name.
#[test]
fn a_new_profile_starts_at_its_name() {
    let mut rt = runtime(editor);
    act(&mut rt, super::new_profile);
    assert!(rt.state.pages.profiles.name.focused);
    act(&mut rt, |s| s.pages.profiles.name.focused = false);
    frames(&mut rt, 60);
    click(&mut rt, "profile-save");
    let ps = &rt.state.pages.profiles;
    assert!(matches!(ps.word(), Some(Word::Problem(_))) && ps.name.focused);
    // The reason stands level with the buttons beside it.
    let middle = |key: &str| {
        let r = rect(&rt, key);
        r[1] + r[3] / 2.
    };
    let (why, press) = (middle("profile-problem"), middle("profile-save"));
    assert!((why - press).abs() < 1., "{why} beside {press}");
    // A long one wraps before them.
    act(&mut rt, |s| {
        let why = "The computer did not take it. ".repeat(12);
        s.pages.profiles.say(Word::Problem(why));
    });
    frames(&mut rt, 60);
    let (why, press) = (rect(&rt, "profile-problem"), rect(&rt, "profile-cancel"));
    assert!(why[0] + why[2] <= press[0], "{why:?} before {press:?}");
}

fn live(answer: Answer) -> (State, Pump, Gateway) {
    let mut s = crate::chat::fixtures::test_state();
    editor(&mut s);
    s.fixture = false;
    let list = serde_json::json!({ "profiles": s.pages.profiles.items }).to_string();
    let gateway = Gateway::start(vec![Answer::ok("{}")]);
    gateway.route("/profiles", Answer::ok(list));
    gateway.route("/profiles/work", answer);
    s.rt.backend = Some(gateway.backend());
    let pump = Pump::install(&mut s);
    (s, pump, gateway)
}

/// The reason used to stand at the top of a long page, out of view.
#[test]
fn a_save_that_fails_says_so_in_the_bar_and_keeps_the_edits() {
    let (mut s, mut pump, _gateway) = live(Answer::fail());
    s.pages.profiles.about.replace_text("Books");
    super::back(&mut s);
    super::save(&mut s);
    assert!(pump.until(&mut s, WAIT, |s| !s.pages.profiles.saving));
    let ps = &s.pages.profiles;
    assert!(
        matches!(ps.word(), Some(Word::Problem(_))),
        "{:?}",
        ps.word()
    );
    assert!(ps.open && ps.changed());
    assert_eq!(ps.about.text, "Books");
}

#[test]
fn saving_on_the_way_out_goes_on_and_a_plain_save_stays() {
    let mut saved = {
        let mut s = crate::chat::fixtures::test_state();
        editor(&mut s);
        s.pages.profiles.selected_profile().cloned().expect("work")
    };
    saved.settings.about = Some("Books".into());
    let answer = serde_json::to_string(&saved).expect("json");
    let (mut s, mut pump, _gateway) = live(Answer::ok(answer.clone()));
    s.pages.profiles.about.replace_text("Books");
    let ctrl_s = rune::KeyEvent {
        key: rune::Key::Command('s'),
        mods: rune::Mods {
            cmd: true,
            ..rune::Mods::default()
        },
    };
    assert!(crate::on_key(&mut s, &ctrl_s, &mut rune::Tx::default()));
    assert!(pump.until(&mut s, WAIT, |s| !s.pages.profiles.saving));
    let ps = &s.pages.profiles;
    assert!(ps.open && !ps.changed());
    assert_eq!(ps.word(), Some(&Word::Saved));

    let (mut s, mut pump, _gateway) = live(Answer::ok(answer));
    s.pages.profiles.about.replace_text("Books");
    super::back(&mut s);
    super::save(&mut s);
    assert!(pump.until(&mut s, WAIT, |s| !s.pages.profiles.saving));
    assert!(!s.pages.profiles.open, "on to the list");
}

/// Words written while the save is on its way used to be replaced by what
/// was saved.
#[test]
fn what_is_written_during_a_save_stays() {
    let mut saved = {
        let mut s = crate::chat::fixtures::test_state();
        editor(&mut s);
        s.pages.profiles.selected_profile().cloned().expect("work")
    };
    saved.settings.about = Some("Books".into());
    let answer = Answer::ok(serde_json::to_string(&saved).expect("json"));
    let (mut s, mut pump, _gateway) = live(answer.after(Duration::from_millis(80)));
    s.pages.profiles.about.replace_text("Books");
    super::save(&mut s);
    s.pages.profiles.about.replace_text("Books and maps");
    assert!(pump.until(&mut s, WAIT, |s| !s.pages.profiles.saving));
    let ps = &s.pages.profiles;
    assert_eq!(ps.about.text, "Books and maps");
    assert!(ps.changed(), "and is still to be saved");
}
