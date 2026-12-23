//! What agents made: a document a result hands over is opened from wherever
//! the result is shown, on the computer it is on, and nothing else is.

use rune::Key;
use zlo_client::mission::{MissionPresentAction, MissionPresentDirective, OutcomeSource};

use super::super::desk::{Place, scenes};
use super::super::{fixtures, live, made, sheet};
use super::*;
use crate::chat::viewer;

const CHAPTER: &str = "/home/sam/Documents/Chapter 3.docx";
const FIGURES: &str = "/home/sam/Documents/Figures 3.1 to 3.3.pdf";

/// Which thread was asked for which file, so far.
fn opened(rt: &Runtime<State>) -> Vec<(&str, &str)> {
    let asked = rt.state.mission.desk.asked.iter();
    asked
        .filter_map(|(thread, x)| Some((thread.as_str(), x.strip_prefix("open ")?)))
        .collect()
}

fn toast(rt: &Runtime<State>) -> String {
    let toast = rt.state.mission.toast.as_ref();
    toast.map(|t| t.text.clone()).unwrap_or_default()
}

#[test]
fn a_document_opens_from_the_list_the_sheet_and_the_way_through() {
    let from = Some(("thesis-ch3", CHAPTER));
    let mut rt = sized((1280., 1200.), |s| scenes::day(s, Place::Activity));
    let slip = "mc-now-project-thesis-ch3-made-0";
    let slip = rt
        .elements()
        .iter()
        .find(|e| e.path.ends_with("-made-0"))
        .map_or(slip.to_string(), |e| {
            e.path.rsplit('/').next().unwrap_or(slip).to_string()
        });
    rt.click(&slip);
    land(&mut rt);
    assert_eq!(opened(&rt).first().copied(), from);
    assert_eq!(toast(&rt), "Opening Chapter 3.docx");
    let chapter = rt.state.mission.store.project("thesis-ch3");
    let read = zlo_client::mission::MapProjectState::CompleteRead;
    assert_eq!(chapter.map(|p| p.state), Some(read), "it was taken in");
    let m = &rt.state.mission;
    assert!(
        m.sheet.is_none() && m.focus.is_none(),
        "only the file opened"
    );

    let mut rt = runtime(fixtures::sheet_result);
    land(&mut rt);
    // What was settled on the way stands under what was asked, once, also
    // when the answer began the last turn.
    let told = |rt: &Runtime<State>| {
        let tree = rt.elements();
        let of = |part: &str| tree.iter().any(|e| e.path.contains(part));
        (of("mc-sheet-asked"), of("mc-sheet-decided"))
    };
    assert_eq!(told(&rt), (true, true));
    let says = |rt: &Runtime<State>, part: &str| {
        let tree = rt.elements();
        let mut said = tree.iter().filter_map(|e| e.text.as_deref());
        said.any(|w| w.contains(part))
    };
    assert!(says(&rt, "Which style for the references? APA 7"));
    rt.update(|s, _| {
        let said = fixtures::said("msg:3", "Which style for the references?\nAPA 7");
        if let Some(chat) = s.chat.as_mut() {
            std::rc::Rc::make_mut(&mut chat.rows).push(std::rc::Rc::new(said));
        }
    });
    land(&mut rt);
    assert!(says(&rt, "Draft chapter 3 from the outline"));
    let mut rt = runtime(fixtures::sheet_result);
    land(&mut rt);
    rt.click("mc-sheet-made-1");
    land(&mut rt);
    assert_eq!(opened(&rt), [("thesis-ch3", FIGURES)]);
    assert!(
        rt.state.mission.sheet.is_some(),
        "the person still reads it"
    );

    let mut rt = runtime(super::super::chrome_scenes::round);
    land(&mut rt);
    while !shown(&rt, "mc-round-end") {
        if rt.state.mission.selected == Some(project("thesis-ch3")) {
            typed(&mut rt, "o");
        }
        typed(&mut rt, " ");
        land(&mut rt);
    }
    assert_eq!(opened(&rt), [("thesis-ch3", CHAPTER)]);
}

#[test]
fn work_put_away_still_hands_over_what_it_made() {
    let mut rt = runtime(|s| {
        calm(s);
        let mut row = fixtures::ledger_rows("zlo").remove(0);
        row.thread_id = "old".into();
        row.made = vec![fixtures::file("Notes.pdf")];
        sheet::open_past(s, row, &mut rune::Tx::default());
    });
    land(&mut rt);
    rt.click("mc-sheet-made-0");
    assert_eq!(opened(&rt), [("old", "/home/sam/Documents/Notes.pdf")]);
}

#[test]
fn a_file_on_a_computer_that_is_away_says_where_it_is() {
    let mut rt = runtime(|s| {
        calm(s);
        let mut there = fixtures::empty();
        let mut one = fixtures::project(
            "afar",
            "Afar",
            zlo_client::mission::MapProjectState::CompleteUnread,
            vec![],
        );
        one.made = vec![fixtures::file("Talk.pptx")];
        there.profiles = vec![fixtures::profile("uni", "Uni", 0, vec![one])];
        live::take(s, None, "Mac", true, fixtures::day());
        live::stand_in(s, "studio", "Studio", true, there);
    });
    rt.update(|s, tx| {
        let file = fixtures::file("Talk.pptx");
        made::open(s, "afar", &file, tx);
    });
    assert_eq!(toast(&rt), "Talk.pptx is on Studio, which is away.");
    assert!(opened(&rt).is_empty());
}

/// Nova opens a document by asking the app: it opens what the garden says was
/// made there. Any other path, whoever sent it, only leads to the work.
#[test]
fn nova_opens_what_was_made_and_no_other_file() {
    let mut rt = runtime(calm);
    let mut ask = |thread: &str, file: &str| {
        let to = MissionPresentDirective {
            action: MissionPresentAction::OpenFile,
            profile_id: Some("thesis".into()),
            thread_id: Some(thread.into()),
            attention_ref: None,
            nova_suggestion: None,
            pending_start: None,
            message: None,
            place: None,
            file: Some(file.into()),
        };
        rt.update(move |s, tx| live::present(s, &to, tx));
        rt.frame(TICK);
        let history = rt.state.mission.ledger.is_some();
        let n = opened(&rt).len();
        key(&mut rt, Key::Escape);
        (n, history)
    };
    assert_eq!(ask("thesis-ch3", FIGURES), (1, false));
    assert_eq!(ask("thesis-ch3", "/etc/passwd.pdf"), (1, true));
    assert_eq!(ask("gone", CHAPTER), (1, true));
}

/// "Show me what the parser fix changed": Nova asks the app, and the change
/// is on the pane. Work whose result changed nothing shows its history.
#[test]
fn nova_opens_what_a_result_changed() {
    let changed = |rt: &mut Runtime<State>, thread: &str| {
        let to = MissionPresentDirective {
            action: MissionPresentAction::OpenChange,
            profile_id: Some("zlo".into()),
            thread_id: Some(thread.into()),
            attention_ref: None,
            nova_suggestion: None,
            pending_start: None,
            message: None,
            place: None,
            file: None,
        };
        rt.update(move |s, tx| live::present(s, &to, tx));
        rt.frame(TICK);
        let m = &rt.state.mission;
        (m.reading.is_some(), m.ledger.is_some())
    };
    let mut rt = runtime(|s| {
        calm(s);
        let store = &mut s.mission.store;
        let project = store.map.profiles.iter_mut().flat_map(|p| &mut p.projects);
        for p in project.filter(|p| p.project_id == "thesis-ch3") {
            p.changed = Some(zlo_client::mission::CodeChange {
                files: 1,
                added: 1,
                removed: 1,
                mixed: false,
                undone: false,
            });
        }
    });
    assert_eq!(changed(&mut rt, "thesis-ch3"), (true, false));
    let mut rt = runtime(calm);
    assert_eq!(changed(&mut rt, "thesis-ch3"), (false, true));
}

/// Read and not wanted: one press takes a change back, one puts it back, and
/// every place that tells of it says how it is.
#[test]
fn a_change_that_is_read_is_undone_and_put_back() {
    let says = |rt: &Runtime<State>, words: &str| {
        let all = rt.elements();
        all.iter()
            .any(|e| !e.exiting && e.text.as_deref().is_some_and(|t| t.contains(words)))
    };
    let mut rt = runtime(super::super::chrome_scenes::change);
    assert!(says(&rt, "Undo this change") && !says(&rt, "undone"));
    rt.click("mc-change-undo");
    land(&mut rt);
    assert!(says(&rt, "undone") && says(&rt, "You took this back."));
    assert!(says(&rt, "Put it back") && !says(&rt, "Undo this change"));
    let reading = rt.state.mission.reading.as_ref().expect("still read");
    let thread = reading.thread.clone();
    let told = |rt: &Runtime<State>| {
        let store = &rt.state.mission.store;
        let project = store.locate(&thread).map(|(_, project)| project.clone());
        let project = project.expect("on the map");
        let own = (project.lead_thread_id == thread).then_some(project.changed);
        let task = project.tasks.iter().find(|t| t.thread_id == thread);
        own.or(task.map(|t| t.changed)).flatten().expect("a change")
    };
    assert!(told(&rt).undone);
    rt.click("mc-change-undo");
    land(&mut rt);
    assert!(!told(&rt).undone && says(&rt, "Undo this change"));
}

/// Read and wanted: one press has the agent commit it, and its pane shows
/// how that goes. What is committed already, or undone, offers nothing.
#[test]
fn a_change_that_is_read_and_wanted_is_committed_by_its_agent() {
    let mut rt = runtime(super::super::chrome_scenes::change);
    assert!(rt.presented("mc-change-commit").is_some());
    rt.click("mc-change-commit");
    land(&mut rt);
    let sent = rt.state.mission.live.sent.last();
    let Some(live::Request::Message { text, .. }) = sent else {
        panic!("{sent:?}");
    };
    assert!(text.starts_with("Commit what you just changed"), "{text}");
    assert!(rt.state.mission.reading.is_none(), "its pane comes forward");

    let mut rt = runtime(super::super::chrome_scenes::change);
    rt.click("mc-change-undo");
    land(&mut rt);
    assert!(rt.presented("mc-change-commit").is_none());
    let mut rt = runtime(super::super::chrome_scenes::change);
    rt.update(|s, _| s.mission.reading.as_mut().expect("read").loose = false);
    land(&mut rt);
    assert!(rt.presented("mc-change-commit").is_none());
}

/// "Where is that report?": its name, typed in the command menu, opens it,
/// also when the work it came from is put away.
#[test]
fn a_document_is_found_by_its_name_in_the_command_menu() {
    use super::super::{command_entries, open_from_command};
    let mut rt = runtime(|s| {
        calm(s);
        let mut row = fixtures::ledger_rows("zlo").remove(0);
        row.made = vec![fixtures::file("Notes.pdf")];
        s.mission.found.rows = vec![row];
    });
    let files = |s: &State| {
        let all = command_entries(s).into_iter();
        all.filter(|(id, ..)| id.starts_with(super::super::FILE))
            .collect::<Vec<_>>()
    };
    assert!(files(&rt.state).is_empty(), "nothing is looked for yet");
    rt.state.mission.found.query = "cha".into();
    let found = files(&rt.state);
    let names: Vec<_> = found.iter().map(|(_, name, _)| name.as_str()).collect();
    let all = ["Chapter 3.docx", "Figures 3.1 to 3.3.pdf", "Notes.pdf"];
    assert_eq!(names, all);
    assert_eq!(found[0].2, "Open it · Thesis, Chapter 3 draft");
    for (id, ..) in found {
        rt.update(move |s, tx| open_from_command(s, &id, tx));
    }
    let paths: Vec<_> = opened(&rt).iter().map(|(_, path)| *path).collect();
    assert_eq!(paths, [CHAPTER, FIGURES, "/home/sam/Documents/Notes.pdf"]);
}

/// A chart is looked at, not read about: the picture itself stands with its
/// result, and a press opens it at its full size.
#[test]
fn a_picture_that_was_made_is_shown_with_its_result() {
    use super::super::chrome_scenes::{round_picture, sheet_picture};
    let picture = "/home/sam/Documents/Readings by month.png";
    let mut rt = sized((1280., 900.), round_picture);
    land(&mut rt);
    let key = "mc-round-picture-project-thesis-ch3";
    let key = rt
        .elements()
        .iter()
        .find_map(|e| {
            let last = e.path.rsplit('/').next()?;
            last.starts_with("mc-round-picture")
                .then(|| last.to_string())
        })
        .unwrap_or_else(|| panic!("no {key}"));
    let [_, y, w, h] = rect(&rt, &key);
    assert!(w > 200. && (h / w - 400. / 640.).abs() < 0.02, "{w} x {h}");
    let said = rect(&rt, "mc-round-acts");
    assert!(y > 0. && y + h < said[1], "it stands over the words");
    rt.click(&key);
    land(&mut rt);
    assert!(viewer::holds(&rt.state, picture) && shown(&rt, "viewer-image"));
    let [_, _, large, tall] = rect(&rt, "viewer-image");
    assert!(large > w && (tall / large - h / w).abs() < 0.02, "it grows");
    assert!(opened(&rt).is_empty(), "no other app has it");
    let there = rt.state.mission.selected.clone();
    typed(&mut rt, " ");
    land(&mut rt);
    assert!(!shown(&rt, "viewer") && rt.state.mission.selected != there);

    // A low window keeps its garden; the name still opens it.
    let mut rt = sized((1000., 640.), round_picture);
    land(&mut rt);
    let paths = rt.elements();
    assert!(paths.iter().all(|e| !e.path.contains("mc-round-picture")));
    assert!(shown(&rt, "mc-round-look"));

    let mut rt = sized((1280., 900.), sheet_picture);
    land(&mut rt);
    assert!(shown(&rt, "mc-sheet-picture") && shown(&rt, "mc-sheet-made-0"));
}

/// The pictures of one result are an arrow apart, over what was open, and one
/// that is gone says so instead of leaving a dark window.
#[test]
fn pictures_that_came_together_are_an_arrow_apart() {
    let at = |n: &str| format!("/home/sam/Documents/Readings by {n}.png");
    let (month, hour) = (at("month"), at("hour"));
    let mut rt = sized((1280., 1000.), super::super::chrome_scenes::look);
    land(&mut rt);
    assert!(shown(&rt, "viewer-image") && shown(&rt, "viewer-on"));
    key(&mut rt, Key::Left);
    assert!(viewer::holds(&rt.state, &month), "nothing is before it");
    key(&mut rt, Key::Right);
    assert!(viewer::holds(&rt.state, &hour));
    // The one before comes late: it does not take the place of this one.
    rt.update({
        let month = month.clone();
        move |s, _| viewer::has(s, &month, Err("It is not there any more.".into()))
    });
    rt.click("viewer-back");
    land(&mut rt);
    assert!(viewer::holds(&rt.state, &month) && shown(&rt, "viewer-image"));
    rt.click("viewer-app");
    land(&mut rt);
    assert_eq!(opened(&rt), [("thesis-ch3", month.as_str())]);
    assert!(!shown(&rt, "viewer") && shown(&rt, "mc-sheet"));

    rt.click("mc-sheet-picture");
    key(&mut rt, Key::Escape);
    land(&mut rt);
    assert!(!shown(&rt, "viewer") && shown(&rt, "mc-sheet"));
    rt.click("mc-sheet-made-1");
    rt.update(move |s, _| viewer::has(s, &hour, Err("It is not there any more.".into())));
    land(&mut rt);
    assert!(shown(&rt, "viewer-note") && !shown(&rt, "viewer-image"));
    key(&mut rt, Key::Left);
    land(&mut rt);
    assert!(shown(&rt, "viewer-image"), "the other one is still there");
    key(&mut rt, Key::Escape);
    land(&mut rt);
    assert!(!shown(&rt, "viewer") && shown(&rt, "mc-sheet"));
}

/// What an agent wrote to be read is read here, set as a page, over what was
/// open; closed, that is there again. An editor would show its marks.
#[test]
fn a_written_document_is_read_in_the_garden() {
    use super::super::chrome_scenes::{NOTES, with_notes};
    use super::super::reader;
    let mut rt = sized((1280., 900.), with_notes);
    land(&mut rt);
    rt.click("mc-sheet-made-0");
    rt.update(|s, _| reader::say(s, NOTES));
    land(&mut rt);
    assert!(shown(&rt, "mc-read") && !shown(&rt, "mc-sheet"));
    assert!(opened(&rt).is_empty(), "no other app has it");
    rt.click("mc-read-app");
    let notes = "/home/sam/Documents/Field notes.md";
    assert_eq!(opened(&rt), [("thesis-ch3", notes)], "unless asked to");
    key(&mut rt, Key::Escape);
    land(&mut rt);
    assert!(!shown(&rt, "mc-read") && shown(&rt, "mc-sheet"));

    // On the way through: read, and back to where the way was.
    let mut rt = sized((1280., 900.), |s| {
        with_notes(s);
        sheet::close(s);
        s.mission.store.map.attention.clear();
        let mut map = s.mission.store.map.clone();
        for project in map.profiles.iter_mut().flat_map(|p| &mut p.projects) {
            if project.project_id == "thesis-ch3" {
                project.state = zlo_client::mission::MapProjectState::CompleteUnread;
            }
        }
        super::super::set_map(s, map);
        super::super::round::next(s, &mut rune::Tx::default());
    });
    land(&mut rt);
    let there = Some(project("thesis-ch3"));
    while rt.state.mission.selected != there {
        assert!(!shown(&rt, "mc-round-end"), "it is on the way");
        typed(&mut rt, " ");
        land(&mut rt);
    }
    typed(&mut rt, "o");
    land(&mut rt);
    assert!(shown(&rt, "mc-read"));
    key(&mut rt, Key::Escape);
    land(&mut rt);
    assert!(!shown(&rt, "mc-read") && shown(&rt, "mc-round-acts"));
    assert_eq!(rt.state.mission.selected, there);
    typed(&mut rt, "o");
    typed(&mut rt, " ");
    land(&mut rt);
    assert!(!shown(&rt, "mc-read") && rt.state.mission.selected != there);
}

/// What was done to the code is seen, not only told: how much of it stands
/// under the result, and a press or the key shows every line.
#[test]
fn what_changed_in_the_code_is_a_press_away() {
    use super::super::changes;
    use super::super::chrome_scenes::{CHANGE, with_change};
    let mut rt = sized((1280., 900.), with_change);
    land(&mut rt);
    rt.click("mc-sheet-changed");
    rt.update(|s, _| {
        if let Some(reading) = &mut s.mission.reading {
            reading.page = changes::page_of(CHANGE, false);
        }
    });
    land(&mut rt);
    assert!(shown(&rt, "mc-change-diff") && !shown(&rt, "mc-sheet"));
    assert!(shown(&rt, "mc-change-file-2"), "each file is named");
    rt.click("mc-change-file-2");
    land(&mut rt);
    // What is wrong with it is said right there, at the line it is about.
    rt.update(|s, tx| {
        use rune_kit::diff::{LineRange, LineRef, Side};
        let side = Side::New;
        let line = LineRange::line(2, LineRef { side, line: 5 });
        changes::point(s, line, tx);
    });
    typed(&mut rt, "name it.");
    land(&mut rt);
    assert!(shown(&rt, "mc-read") && shown(&rt, "mc-sheet-field"));
    let about =
        "In `tests/cold_start.rs`, line 5 (`let home = fixture::home_with(10_000);`): name it.";
    assert_eq!(rt.state.mission.reply.text.to_string(), about);
    rt.click("mc-sheet-send");
    let said = rt.state.mission.live.sent.iter().any(|r| {
        matches!(r, live::Request::Message { thread_id, text, .. } if thread_id == "thesis-ch3" && text == about)
    });
    assert!(said, "{:?}", rt.state.mission.live.sent);
    land(&mut rt);
    assert!(
        !shown(&rt, "mc-read") && shown(&rt, "mc-sheet"),
        "it is on it"
    );

    // On the way through what is new, where nothing else is handed over.
    let mut rt = sized((1280., 900.), |s| {
        with_change(s);
        sheet::close(s);
        s.mission.store.map.attention.clear();
        let mut map = s.mission.store.map.clone();
        for project in map.profiles.iter_mut().flat_map(|p| &mut p.projects) {
            if project.project_id == "thesis-ch3" {
                project.state = zlo_client::mission::MapProjectState::CompleteUnread;
            }
        }
        super::super::set_map(s, map);
        super::super::round::next(s, &mut rune::Tx::default());
    });
    land(&mut rt);
    let there = Some(project("thesis-ch3"));
    while rt.state.mission.selected != there {
        assert!(!shown(&rt, "mc-round-end"), "it is on the way");
        typed(&mut rt, " ");
        land(&mut rt);
    }
    assert!(shown(&rt, "mc-round-look"));
    typed(&mut rt, "o");
    land(&mut rt);
    assert!(shown(&rt, "mc-read") && opened(&rt).is_empty());
    typed(&mut rt, " ");
    land(&mut rt);
    assert!(!shown(&rt, "mc-read") && rt.state.mission.selected != there);
}

/// A long report begins with what it comes to; a short one says it itself,
/// and an excerpt of the answer would only say it twice.
#[test]
fn a_long_report_begins_with_what_it_comes_to() {
    let says = |rt: &Runtime<State>| {
        let all = rt.elements();
        all.iter().any(|e| e.path.ends_with("mc-sheet-short"))
    };
    let mut rt = runtime(fixtures::sheet_long);
    assert!(says(&rt));
    rt.update(|s, _| {
        for project in s
            .mission
            .store
            .map
            .profiles
            .iter_mut()
            .flat_map(|p| &mut p.projects)
        {
            project.outcome_source = Some(OutcomeSource::Excerpt);
        }
    });
    rt.frame(TICK);
    assert!(!says(&rt));
    assert!(!says(&runtime(fixtures::sheet_result)));
}
