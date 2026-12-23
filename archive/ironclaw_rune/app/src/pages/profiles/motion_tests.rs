//! Profiles motion: list ↔ detail plays in both directions, "Saved."
//! slides in, a picker's chevron turns and its menu pops in, a check box
//! morphs, and the page draws nothing at rest.

use super::pickers::Menu;
use crate::pages::providers::motion_tests::{
    act, assert_at_rest, frames, opacity, rect, runtime, runtime_sized,
};
use crate::state::{Conn, Page, State};

const LIST: &str = "profiles-drill-list";
const DETAIL: &str = "profiles-drill-detail";

fn on_page(s: &mut State) {
    s.fixture = true;
    s.conn = Conn::Ready;
    s.page = Page::Profiles;
}

fn list(s: &mut State) {
    on_page(s);
    super::fixture_list(s);
}

fn editor(s: &mut State) {
    on_page(s);
    super::fixture_editor(s);
}

#[test]
fn a_profile_opens_from_the_right_and_back_returns_from_the_left() {
    let mut rt = runtime(list);
    let at = rect(&rt, LIST);
    act(&mut rt, |s| super::select(s, Some("work".into())));
    frames(&mut rt, 2);
    assert!(
        rect(&rt, DETAIL)[0] > at[0] + 1.,
        "the detail comes in from the right"
    );
    assert!(
        rect(&rt, LIST)[0] < at[0] - 1.,
        "the list steps out to the left"
    );
    frames(&mut rt, 60);
    assert!(rt.presented(LIST).is_none());
    assert!((rect(&rt, DETAIL)[0] - at[0]).abs() < 0.5);

    act(&mut rt, super::back);
    frames(&mut rt, 2);
    assert!(
        rect(&rt, LIST)[0] < at[0] - 1.,
        "Back brings the list in from the left"
    );
    assert!(
        rect(&rt, DETAIL)[0] > at[0] + 1.,
        "the detail leaves to the right"
    );
    frames(&mut rt, 60);
    assert!(rt.presented(DETAIL).is_none());
    assert!((rect(&rt, LIST)[0] - at[0]).abs() < 0.5);
}

#[test]
fn the_save_bar_comes_in_with_the_first_edit() {
    let mut rt = runtime(editor);
    frames(&mut rt, 60);
    assert!(rt.presented("profile-bar-row").is_none(), "nothing to save");
    act(&mut rt, |s| s.pages.profiles.about.replace_text("Books"));
    frames(&mut rt, 2);
    let mid = opacity(&rt, "profile-bar-row");
    assert!(mid > 0. && mid < 1., "it fades in: {mid}");
    frames(&mut rt, 60);
    assert!((opacity(&rt, "profile-bar-row") - 1.).abs() < 1e-3);
    assert_at_rest(&mut rt, "the save bar");
}

#[test]
fn a_pickers_chevron_turns_and_its_menu_pops_in() {
    let mut rt = runtime(editor);
    frames(&mut rt, 60);
    let chev = format!("profile-menu-{}-chev", Menu::Tools as u8);
    let pop = format!("profile-menu-{}-pop", Menu::Tools as u8);
    act(&mut rt, |s| super::pickers::toggle_menu(s, Menu::Tools));
    frames(&mut rt, 3);
    let turn = rt.presented_pose(&chev).expect("chevron").rotation();
    assert!(turn > 0.1 && turn < 3.0, "it turns over: {turn}");
    let menu = opacity(&rt, &pop);
    assert!(menu > 0. && menu < 1., "the menu pops in: {menu}");
    frames(&mut rt, 60);
    let turn = rt.presented_pose(&chev).expect("chevron").rotation();
    assert!(
        (turn - std::f32::consts::PI).abs() < 1e-3,
        "it points up: {turn}"
    );
}

#[test]
fn ticking_a_check_box_pops_its_tick() {
    let mut rt = runtime(|s| {
        on_page(s);
        super::fixture_pickers(s);
    });
    frames(&mut rt, 60);
    let tick = format!("check-{}-shell.exec-tick", Menu::Tools as u8);
    assert!(rt.presented(&tick).is_none(), "shell.exec starts unticked");
    act(&mut rt, |s| {
        s.pages.profiles.picks.tools.insert("shell.exec".into());
    });
    frames(&mut rt, 2);
    let scale = rt.presented_pose(&tick).expect("the tick is drawn").scale();
    assert!(scale < 0.99, "it pops in: {scale}");
    frames(&mut rt, 60);
    let scale = rt.presented_pose(&tick).expect("still drawn").scale();
    assert!((scale - 1.).abs() < 1e-3);
    assert_at_rest(&mut rt, "the checklist");
}

#[test]
fn the_profiles_pages_draw_nothing_at_rest() {
    for fill in [list as fn(&mut State), editor] {
        let mut rt = runtime(fill);
        assert_at_rest(&mut rt, "Profiles");
    }
}

/// "Copy from…" beside SOUL.md lists the other profiles with one (never
/// the open profile), and a pick puts that SOUL.md in the editor.
#[test]
fn copy_from_puts_another_profiles_soul_in_the_editor() {
    let mut rt = runtime_sized(editor, (1280., 2600.));
    frames(&mut rt, 60);
    let click = |rt: &mut rune::Runtime<State>, key: &str| {
        let r = rect(rt, key);
        let (x, y) = (r[0] + r[2] / 2., r[1] + r[3] / 2.);
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        frames(rt, 30);
    };
    click(&mut rt, "profile-soul-import");
    assert_eq!(rt.state.pages.profiles.menu, Some(Menu::Soul));
    assert!(rt.presented("soul-from-work").is_none(), "not its own");
    let source = rt
        .state
        .pages
        .profiles
        .items
        .iter()
        .find(|p| p.profile_id == "research")
        .map(|p| p.settings.soul.clone())
        .expect("research");
    click(&mut rt, "soul-from-research");
    let ps = &rt.state.pages.profiles;
    assert_eq!(ps.menu, None);
    assert_eq!(ps.soul.text, source);
}

/// With more profiles than the window is tall, the "Copy from…" menu
/// stays inside the window wherever its button was scrolled to, and the
/// wheel reaches its last profile.
#[test]
fn a_long_copy_from_menu_scrolls() {
    const TALL: f32 = 900.;
    let mut rt = runtime_sized(
        |s| {
            editor(s);
            let items = &mut s.pages.profiles.items;
            let like = items
                .iter()
                .find(|p| p.profile_id == "research")
                .cloned()
                .expect("research");
            for n in 0..30 {
                let mut more = like.clone();
                more.profile_id = format!("extra-{n}");
                items.push(more);
            }
            // Long enough that the page scrolls on past the button.
            let soul = &mut s.pages.profiles.soul;
            soul.replace_text("Be terse.\n".repeat(60));
        },
        (1280., TALL),
    );
    frames(&mut rt, 60);
    // The person scrolls until the button shows at the window's foot, then
    // on until it is well up: the menu opens above it, then under it.
    let button = "profile-soul-import";
    let mut opened = Vec::new();
    // (An edited SOUL.md: the save bar stands under the page.)
    for upto in [TALL - 110., 260.] {
        rt.pointer_move(640., 500.);
        for _ in 0..400 {
            let [_, y, _, h] = rect(&rt, button);
            if y + h <= upto {
                break;
            }
            rt.wheel(640., 500., -8.);
            frames(&mut rt, 4);
        }
        let [_, y, _, h] = rect(&rt, button);
        assert!(y >= 0. && y + h <= upto, "scrolled to: {y}");
        rt.click(button);
        frames(&mut rt, 60);
        let pop = rect(&rt, "profile-soul-import-pop");
        assert!(pop[1] >= 0. && pop[1] + pop[3] <= TALL, "inside: {pop:?}");
        opened.push(pop[1] < y);
        if opened.len() < 2 {
            // A press beside it puts it away.
            rt.click("profile-soul-import-scrim");
            frames(&mut rt, 60);
        }
    }
    assert_eq!(opened, [true, false], "above at the foot, else under it");
    let pop = rect(&rt, "profile-soul-import-pop");
    let last = "soul-from-extra-29";
    let before = rect(&rt, last)[1];
    assert!(before >= pop[1] + pop[3], "the last row starts out of view");
    let (x, y) = (pop[0] + pop[2] / 2., pop[1] + pop[3] / 2.);
    rt.pointer_move(x, y);
    for _ in 0..40 {
        rt.wheel(x, y, -120.);
        frames(&mut rt, 4);
    }
    let after = rect(&rt, last);
    assert!(
        after[1] + after[3] <= pop[1] + pop[3] + 1.,
        "reached: {after:?}"
    );
}
