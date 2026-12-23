//! What agents made: the documents a result hands over, one press away
//! wherever the result is shown. What ZLO can show it shows itself: what is
//! written to be read as a page (`reader.rs`), a picture at its full size
//! (`pictures.rs`). Any other opens in the app the person has for it. One on
//! another computer is fetched from there first.

use std::path::{Path, PathBuf};

use rune::{Cursor, El, Icon, Tx, icon, row, text};
use zlo_client::ClientError;
use zlo_client::mission::{CodeChange, MadeFile, MapProject, MapProjectState};

use super::model::NodeId;
use super::{changes, live, notice, optics, phrase, pictures, reader};
use crate::chat::{downloads, viewer};
use crate::icons;
use crate::state::{Page, State};

/// How much of a name stands on a button.
const ON_A_BUTTON: usize = 26;

/// The documents `id`'s result hands over, and the thread that made them.
pub(super) fn of<'a>(s: &'a State, id: &NodeId) -> Option<(&'a str, &'a [MadeFile])> {
    let store = &s.mission.store;
    match id {
        NodeId::Task(id) => {
            let task = store.task(id)?;
            (!task.made.is_empty()).then_some((task.thread_id.as_str(), task.made.as_slice()))
        }
        NodeId::Project(id) => handed_over(store.project(id)?),
        _ => None,
    }
}

/// A project's own, else those of the newest of its tasks that has any.
fn handed_over(project: &MapProject) -> Option<(&str, &[MadeFile])> {
    if !project.made.is_empty() {
        return Some((&project.lead_thread_id, &project.made));
    }
    let tasks = project.tasks.iter().filter(|t| !t.made.is_empty());
    tasks
        .max_by_key(|t| t.last_activity_at)
        .map(|t| (t.thread_id.as_str(), t.made.as_slice()))
}

/// `name` for a button: a long one keeps its start and what kind it is.
pub(super) fn short(name: &str) -> String {
    if name.chars().count() <= ON_A_BUTTON {
        return name.to_string();
    }
    let (stem, ext) = name.rsplit_once('.').unwrap_or((name, ""));
    let room = ON_A_BUTTON.saturating_sub(ext.chars().count() + 1);
    let start: String = stem.chars().take(room).collect();
    format!("{}\u{2026}{ext}", start.trim_end())
}

fn glyph(name: &str) -> &'static Icon {
    let ext = name.rsplit_once('.').map_or("", |(_, ext)| ext);
    match ext.to_ascii_lowercase().as_str() {
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "heic" | "svg" => &icons::IMAGE,
        "html" | "htm" => &icons::GLOBE,
        _ => &icons::FILE_TEXT,
    }
}

/// What a result hands over, under what is said of it, each a press of its
/// own: what it changed in the code, by the thread that did, and its
/// documents.
pub(super) fn slips(
    s: &State,
    key: &str,
    thread: &str,
    made: &[MadeFile],
    changed: Option<(&str, CodeChange)>,
) -> Option<El> {
    if made.is_empty() && changed.is_none() {
        return None;
    }
    let p = &s.palette;
    let change = changed.map(|(by, change)| changes::slip(s, key, by, change));
    let slips = made.iter().enumerate().map(|(i, file)| {
        let (thread, file) = (thread.to_string(), file.clone());
        row()
            .key(format!("{key}-made-{i}"))
            .role("button")
            .cursor(Cursor::Pointer)
            .label(format!("Open {}", file.name))
            .h(24.)
            .pl(6.)
            .pr(9.)
            .gap(6.)
            .center_y()
            .radius(8.)
            .fill(optics::wash(p))
            .hover_fill(optics::wash_hover(p))
            .press_scale(crate::design::motion::press_card())
            .child(icon(glyph(&file.name), 13.).color(p.text_muted))
            .child(
                text(file.name.clone())
                    .font(optics::line())
                    .color(p.text)
                    .truncate(),
            )
            .on_press(move |s: &mut State, tx: &mut Tx| open(s, &thread, &file, tx))
    });
    // Each as wide as its name, and no wider than the room there is.
    let slips = change
        .into_iter()
        .chain(slips.map(|slip| slip.shrink().min_w(0.)));
    Some(row().w_full().flex_wrap().pt(6.).gap(4.).children(slips))
}

/// Whether ZLO shows `file` itself.
pub(super) fn shown_here(file: &MadeFile) -> bool {
    reader::takes(file) || viewer::shows(&file.name)
}

/// Where `file`, which `thread` made, lies on this computer; none when it is
/// on another one.
pub(super) fn at(s: &State, thread: &str, file: &MadeFile) -> Option<PathBuf> {
    let here = live::runs_on(s, thread).is_none() && !crate::remote::backend_is_remote(s);
    here.then(|| PathBuf::from(&file.path))
}

/// Fetch `file` from the computer it is on; `then` has the copy kept here,
/// or why there is none.
pub(super) fn fetch(
    s: &State,
    thread: &str,
    file: &MadeFile,
    then: impl FnOnce(&mut State, Result<PathBuf, String>, &mut Tx) + Send + 'static,
) {
    let dir = downloads::dir_for("made", &[thread, &file.path]);
    let to = downloads::file_name(&file.name);
    let (thread, path) = (thread.to_string(), file.path.clone());
    live::ask(
        s,
        &live::runs_on(s, &thread),
        move |c| async move {
            let bytes = c.thread_file_bytes(&thread, &path).await?;
            downloads::save_async(dir, to, bytes)
                .await
                .map_err(|e| ClientError::Decode(format!("it could not be kept here: {e}")))
        },
        move |s, got, tx| then(s, got.map_err(|e| e.to_string()), tx),
    );
}

/// The computer `thread`'s files are on, when it cannot be reached.
fn away(s: &State, thread: &str) -> Option<String> {
    let key = live::runs_on(s, thread).filter(|_| !live::reaches(s, thread))?;
    Some(live::label(s, &key).unwrap_or_else(|| "a computer".into()))
}

/// Open `file`, which `thread` made: here what ZLO can show, any other in the
/// app the person has for it. Who opens what a result made has taken the
/// result in, as who opens its sheet has.
pub(super) fn open(s: &mut State, thread: &str, file: &MadeFile, tx: &mut Tx) {
    let of_a_result = s.mission.store.locate(thread).filter(|(_, project)| {
        // The way through what is new reads each of its stops itself.
        s.mission.round.is_none() && project.state == MapProjectState::CompleteUnread
    });
    if let Some(project) = of_a_result.map(|(_, project)| project.project_id.clone()) {
        super::mark_read(s, &project);
    }
    if away(s, thread).is_some() {
        open_in_app(s, thread, file, tx);
    } else if viewer::shows(&file.name) {
        pictures::look(s, thread, file, tx);
    } else if reader::takes(file) && s.page == Page::Mission {
        reader::open(s, thread, file, tx);
    } else {
        open_in_app(s, thread, file, tx);
    }
}

/// Open `file` in the app the person has for it.
pub(crate) fn open_in_app(s: &mut State, thread: &str, file: &MadeFile, tx: &mut Tx) {
    let name = short(&file.name);
    if let Some(there) = away(s, thread) {
        let words = format!("{name} is on {there}, which is away.");
        super::herald::undone(s, &words);
        return notice(s, words, tx);
    }
    notice(s, format!("Opening {name}"), tx);
    #[cfg(test)]
    s.mission
        .desk
        .asked
        .push((thread.to_string(), format!("open {}", file.path)));
    if s.fixture {
        return;
    }
    let give = move |s: &mut State, path: PathBuf| {
        let hand = move || hand_over(&path);
        crate::jobs::blocking(s, hand, move |s, opened, tx| told(s, &name, opened, tx));
    };
    match at(s, thread, file) {
        Some(path) => give(s, path),
        None => {
            let name = short(&file.name);
            fetch(s, thread, file, move |s, got, tx| match got {
                Ok(path) => give(s, path),
                Err(why) => told(s, &name, Err(why), tx),
            });
        }
    }
}

/// Give the file to the app the person has for it. Blocking.
fn hand_over(path: &Path) -> Result<(), String> {
    if !path.is_file() {
        return Err("it is not there any more".into());
    }
    crate::system::open_told(path)
}

fn told(s: &mut State, name: &str, opened: Result<(), String>, tx: &mut Tx) {
    if let Err(why) = opened {
        let why = phrase::capital(why.trim_end_matches('.'));
        let words = format!("{name} did not open. {why}.");
        // Pressed on a notification, with ZLO in the back.
        super::herald::undone(s, &words);
        notice(s, words, tx);
    }
}

#[cfg(test)]
mod tests {
    use super::short;

    #[test]
    fn a_long_name_keeps_its_start_and_its_kind() {
        assert_eq!(short("Chapter 3.docx"), "Chapter 3.docx");
        let long = short("Neighbourhood allotment committee minutes.pdf");
        assert_eq!(long, "Neighbourhood allotmen\u{2026}pdf");
        assert!(long.chars().count() <= super::ON_A_BUTTON);
        assert_eq!(short(&"x".repeat(40)).chars().count(), super::ON_A_BUTTON);
    }
}
