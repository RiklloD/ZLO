//! `?`: the sheet of keys. What it lists is what the garden hears.

use rune::Key;

use super::super::desk::Place;
use super::super::{fixtures, keys};
use super::*;

#[test]
fn a_question_mark_lays_every_key_over_the_garden_and_takes_them_away_again() {
    let mut rt = runtime(fixtures::overview);
    typed(&mut rt, "?");
    assert!(shown(&rt, "mc-keys"));
    typed(&mut rt, "?");
    land(&mut rt);
    assert!(!shown(&rt, "mc-keys"));

    rt.click("mc-keys-toggle");
    assert!(shown(&rt, "mc-keys"));
    key(&mut rt, Key::Escape);
    land(&mut rt);
    assert!(!shown(&rt, "mc-keys"));

    // Up close, one step back is still the sheet and not the planet.
    let mut rt = runtime(fixtures::focused);
    typed(&mut rt, "?");
    key(&mut rt, Key::Escape);
    assert_eq!(focus(&rt), Some("zlo"));
}

#[test]
fn a_key_tried_from_the_sheet_does_what_it_says_unless_it_acts_on_what_is_hidden() {
    let mut rt = runtime(fixtures::overview);
    typed(&mut rt, "?");
    key(&mut rt, Key::Right);
    assert!(!rt.state.mission.keys);
    assert!(rt.state.mission.cursor.is_some(), "the garden turned");

    // An answer under the sheet is not given by a key that was being read.
    let mut rt = runtime(waiting(vec![approval("run-1")]));
    typed(&mut rt, "?");
    let before = sent(&rt).to_vec();
    key(&mut rt, Key::Enter);
    typed(&mut rt, "?");
    typed(&mut rt, "1");
    typed(&mut rt, "?");
    typed(&mut rt, "e");
    assert_eq!(sent(&rt), before);
    assert!(!rt.state.mission.keys);
}

/// Each line of the sheet, pressed where it says it works. A line nobody
/// presses here fails, so the sheet cannot promise what the app does not do.
#[test]
fn every_key_on_the_sheet_does_what_the_sheet_says() {
    for line in keys::GROUPS.iter().flat_map(|g| g.lines) {
        let mut rt = runtime(fixtures::overview);
        let first = line.keys[0];
        let went = match first {
            "Space" => {
                typed(&mut rt, " ");
                rt.state.mission.walked.is_some() || focus(&rt).is_some()
            }
            "←" => {
                let mut rt = runtime(fixtures::focused);
                key(&mut rt, Key::Left);
                let left = focus(&rt).map(str::to_string);
                key(&mut rt, Key::Right);
                left.as_deref() != Some("zlo") && focus(&rt) == Some("zlo")
            }
            "Tab" => {
                key(&mut rt, Key::Tab);
                rt.state.mission.cursor.is_some()
            }
            "Enter" => {
                key(&mut rt, Key::Tab);
                key(&mut rt, Key::Enter);
                focus(&rt).is_some()
            }
            "1" => {
                let mut rt = runtime(calm);
                typed(&mut rt, "2");
                focus(&rt).is_some()
            }
            "Esc" => {
                let mut rt = runtime(fixtures::focused);
                key(&mut rt, Key::Escape);
                focus(&rt).is_none()
            }
            "/" => {
                typed(&mut rt, "/");
                rt.state.mission.bar.input.focused
            }
            "@" => {
                typed(&mut rt, "@");
                rt.state.mission.bar.input.text == "@"
            }
            "R" => {
                typed(&mut rt, "r");
                rt.state.mission.sheet.is_some() || rt.state.mission.selected.is_some()
            }
            // Pressed in `catching_up.rs`, on a result that points at a page.
            "O" => true,
            "E" => put_away().state.mission.settling.is_some(),
            _ if line.does == "Bring it back" => {
                let mut rt = put_away();
                command(&mut rt, 'z');
                rt.state.mission.settling.is_none()
            }
            _ if line.does == "The talk with Nova" => {
                command(&mut rt, 'n');
                rt.state.mission.bar.input.focused
            }
            _ if line.does == "The left column's places" => {
                command(&mut rt, '2');
                Place::of(&rt.state) == Place::ALL[1]
            }
            _ if line.does == "The left column" => {
                let was = rt.state.workspace.sidebar.is_open();
                command(&mut rt, 'b');
                rt.state.workspace.sidebar.is_open() != was
            }
            _ if line.does == "Anything, by its name" => {
                command(&mut rt, 'k');
                rt.state.workspace.command.is_some()
            }
            _ if line.does == "What was done before" => {
                command(&mut rt, 'j');
                rt.state.mission.ledger.is_some()
            }
            "?" => {
                typed(&mut rt, "?");
                rt.state.mission.keys
            }
            other => panic!("nothing here presses {other}"),
        };
        assert!(went, "{first}: {}", line.does);
    }
}

/// Read work under the cursor, and `E`.
fn put_away() -> Runtime<State> {
    let mut rt = runtime(|s| {
        calm(s);
        crate::mission::focus_profile(s, "thesis");
        crate::mission::mark_read(s, "thesis-ch3");
        s.mission.cursor = Some(project("thesis-ch3"));
    });
    typed(&mut rt, "e");
    rt
}
