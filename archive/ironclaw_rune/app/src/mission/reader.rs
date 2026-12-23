//! Reading what an agent wrote: a Markdown or text file it handed over, or a
//! table, set as a page on the pane, over whatever was open there. What it
//! wrote for a person to read is not handed to an editor that shows its marks.
//! What it changed in the code stands on the same page (`changes.rs`).

use std::path::{Path, PathBuf};

use rune::{El, TextStyle, Tx, col, el, memo, row, text};
use rune_kit::{Kit, Markdown};
use zlo_client::mission::{CodeChange, MadeFile};

use super::pane::{self, Face, GUTTER, WORD_PAD, word};
use super::{changes, made, optics, sheet, tables};
use crate::chat::flow;
use crate::state::State;

/// The most that is read of one: more is a book, and its own app has it.
const MOST: usize = 256 * 1024;

pub struct Reading {
    pub(super) thread: String,
    pub(super) subject: Subject,
    pub(super) page: Page,
    /// Its project's sheet was brought along for the field to answer in, and
    /// goes with it.
    brought: bool,
    /// Files of the change that is read are in no commit yet.
    pub(super) loose: bool,
}

/// What is being read.
#[derive(Clone, PartialEq)]
pub(super) enum Subject {
    File(MadeFile),
    /// What the thread's last turn changed in the code.
    Change(CodeChange),
}

impl Subject {
    fn name(&self) -> String {
        match self {
            Self::File(file) => file.name.clone(),
            Self::Change(change) => changes::title(*change),
        }
    }

    /// Stays with it, and so does what is built from it.
    fn key(&self, thread: &str) -> String {
        match self {
            Self::File(file) => file.path.clone(),
            Self::Change(_) => format!("change-{thread}"),
        }
    }
}

pub(super) enum Page {
    Loading,
    /// The words, and whether there are more than these.
    Read(String, bool),
    /// The change, and whether there is more of it.
    Change(Box<rune_kit::diff::DiffState>, bool),
    Failed(String),
}

impl Reading {
    /// It takes more room than prose does.
    pub(super) fn is_wide(&self) -> bool {
        match &self.subject {
            Subject::File(file) => is_table(&file.name),
            Subject::Change(_) => true,
        }
    }
}

fn is_one_of(name: &str, kinds: &[&str]) -> bool {
    let ext = name.rsplit_once('.').map_or("", |(_, ext)| ext);
    kinds.iter().any(|kind| kind.eq_ignore_ascii_case(ext))
}

fn is_table(name: &str) -> bool {
    is_one_of(name, &["csv", "tsv"])
}

/// Whether it is set as a page here.
pub(super) fn takes(file: &MadeFile) -> bool {
    is_table(&file.name) || is_one_of(&file.name, &["md", "markdown", "txt"])
}

/// Put `subject`, from `thread`, on the pane, over what it shows: [`land`]
/// brings the words of it.
pub(super) fn show(s: &mut State, thread: &str, subject: Subject, tx: &mut Tx) {
    tx.animated();
    s.mission.toast = None;
    s.mission.drawer = None;
    super::bar::rest(s);
    close(s);
    let brought = sheet::bring(s, thread);
    s.mission.reading = Some(Reading {
        thread: thread.to_string(),
        subject,
        page: Page::Loading,
        brought,
        loose: false,
    });
}

/// Open `file`, which `thread` made.
pub(super) fn open(s: &mut State, thread: &str, file: &MadeFile, tx: &mut Tx) {
    show(s, thread, Subject::File(file.clone()), tx);
    if s.fixture {
        return;
    }
    if let Some(path) = made::at(s, thread, file) {
        return read(s, thread, file.clone(), path);
    }
    let (from, of) = (thread.to_string(), file.clone());
    made::fetch(s, thread, file, move |s, got, tx| match got {
        Ok(path) => read(s, &from, of, path),
        Err(why) => land(s, &from, &Subject::File(of), Page::Failed(why), tx),
    });
}

fn read(s: &State, thread: &str, file: MadeFile, path: PathBuf) {
    let (thread, subject) = (thread.to_string(), Subject::File(file));
    crate::jobs::blocking(
        s,
        move || words_of(&path),
        move |s, words, tx| {
            let page = match words {
                Ok((words, more)) => Page::Read(words, more),
                Err(why) => Page::Failed(why),
            };
            land(s, &thread, &subject, page, tx);
        },
    );
}

/// The start of a text file, and whether there is more; else why not.
/// Blocking.
fn words_of(path: &Path) -> Result<(String, bool), String> {
    use std::io::Read as _;
    let mut bytes = Vec::new();
    let table = is_table(&path.to_string_lossy());
    let got = std::fs::File::open(path)
        .and_then(|f| f.take(MOST as u64 + 1).read_to_end(&mut bytes).map(|_| ()));
    match got {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            Err("It is not there any more.".into())
        }
        Err(e) => Err(format!("It could not be read: {e}.")),
        Ok(()) if bytes.contains(&0) => Err("It holds no text.".into()),
        Ok(()) => {
            let more = bytes.len() > MOST;
            bytes.truncate(MOST);
            let words = String::from_utf8_lossy(&bytes);
            // A letter cut in two at the end is not shown broken.
            let words = words.trim_end_matches('\u{fffd}');
            if table {
                // Nor is a row cut in two shown as a whole one.
                let whole = words.rfind('\n').filter(|_| more);
                let words = whole.map_or(words, |end| &words[..end]); // safety: at an ASCII mark
                let (table, left_out) = tables::markdown(words);
                return Ok((table, more || left_out));
            }
            Ok((words.to_string(), more))
        }
    }
}

/// `page` is what `subject` holds, if it is still what is read.
pub(super) fn land(s: &mut State, thread: &str, subject: &Subject, page: Page, tx: &mut Tx) {
    let here = |r: &&mut Reading| r.thread == thread && &r.subject == subject;
    if let Some(reading) = s.mission.reading.as_mut().filter(here) {
        tx.animated();
        reading.page = page;
    }
}

/// Scenes and tests: the words of what is open.
pub(super) fn say(s: &mut State, words: &str) {
    if let Some(reading) = &mut s.mission.reading {
        reading.page = Page::Read(words.to_string(), false);
    }
}

/// Put it away: what it lay over is there again.
pub(super) fn close(s: &mut State) -> bool {
    let Some(reading) = s.mission.reading.take() else {
        return false;
    };
    if reading.brought {
        // The garden stays where it was when this was opened.
        let selected = s.mission.selected.take();
        sheet::close(s);
        s.mission.selected = selected;
    }
    true
}

/// Words about it were sent: its project's sheet comes forward and shows
/// what is made of them.
pub(super) fn answered(s: &mut State) {
    s.mission.reading = None;
}

/// The type of a page: read at length, under headings that can be found
/// again.
fn setting(s: &State, k: &Kit) -> rune_kit::MarkdownStyle {
    let p = &s.palette;
    let size = |font: TextStyle| flow::type_at(s, font.size, font.line_height, font.weight);
    let reading = optics::reading();
    let (style, _) = crate::chat::reply_setting(s, false, k);
    let mut style = style
        .body_font(flow::reading_type(s, reading.size, reading.line_height))
        .text(p.text)
        .link(p.text)
        .link_underline(p.text.alpha(0.3))
        .strong_weight(650.)
        // A date or a name stays on its line; prose makes room for it.
        .table_shrink(rune_kit::TableShrink::WidestFirst)
        .text_width(pane::width(s) - 2. * GUTTER);
    for level in 1..=4 {
        let font = match level {
            1 => size(optics::title()),
            2 => size(optics::lead()),
            _ => TextStyle {
                weight: 600.,
                ..size(optics::reading())
            },
        };
        style = style.heading_font(level, font);
    }
    style
}

/// The words as a page. `key` stays with the file, so its blocks do too.
fn page(s: &State, reading: &Reading, k: &Kit) -> El {
    let p = &s.palette;
    let note = |words: String| {
        text(words)
            .font(optics::reading())
            .color(p.text_muted)
            .w_full()
            .wrap()
    };
    match &reading.page {
        Page::Loading => note("Opening it.".into()),
        Page::Failed(why) => note(why.clone()),
        Page::Read(words, _) if words.trim().is_empty() => note("Nothing is written in it.".into()),
        // Set by itself, as high as the pane.
        Page::Change(..) => el(),
        Page::Read(words, more) => {
            let plain = is_one_of(&reading.subject.name(), &["txt"]);
            let key = format!("mc-read-{}", reading.subject.key(&reading.thread));
            let width = pane::width(s).to_bits();
            let size = s.prefs.ui_font_size.to_bits();
            let version = (words.as_str(), s.palette_rev, size, width);
            let words = memo(key.clone(), version, || {
                if plain {
                    let font = optics::reading();
                    text(words.clone())
                        .font(font)
                        .color(p.text)
                        .w_full()
                        .wrap_anywhere()
                } else {
                    Markdown::new(words.as_str())
                        .style(setting(s, k))
                        .scroll_wide(true)
                        .wrap_code(true)
                        .selectable(true)
                        .build(k)
                        .key(format!("{key}-page"))
                }
            });
            let mut page = col().w_full().gap(16.).child(words);
            if *more {
                page = page.child(note(
                    "It goes on. Open it in its app to read the rest.".into(),
                ));
            }
            page
        }
    }
}

pub(super) fn view(s: &State, k: &Kit) -> Option<Face> {
    let reading = s.mission.reading.as_ref()?;
    let p = &s.palette;
    let store = &s.mission.store;
    let place = match store.locate(&reading.thread) {
        Some((profile, project)) => {
            let under = (project.project_id.clone(), project.title.clone());
            pane::place(s, &profile.profile_id, Some(under))
        }
        None => el(),
    };
    let tall = pane::covers(s) || matches!(reading.page, Page::Read(..) | Page::Change(..));
    let head = col()
        .key("mc-read-head")
        .w_full()
        .pl(GUTTER)
        .pr(GUTTER - 8.)
        .pt(16.)
        .pb(6.)
        .gap(12.)
        .child(pane::head(place, pane::close(s, "mc-read-close")))
        .child(
            text(reading.subject.name())
                .key("mc-read-name")
                .font(optics::line())
                .color(p.text_muted)
                .w_full()
                .truncate(),
        );
    let body = match (&reading.page, &reading.subject) {
        (Page::Change(diff, cut), Subject::Change(change)) => {
            changes::view(s, *change, diff, *cut, k)
        }
        _ => {
            let body = col()
                .key("mc-read-body")
                .w_full()
                .px(GUTTER)
                .pt(10.)
                .pb(28.)
                .child(page(s, reading, k));
            let body = pane::scroll("mc-read-scroll", body);
            if tall { body.grow(1.) } else { body }
        }
    };
    let foot = match &reading.subject {
        Subject::File(file) => {
            let (thread, file) = (reading.thread.clone(), file.clone());
            vec![word(s, "mc-read-app", "Open in its app").on_press(
                move |s: &mut State, tx: &mut Tx| made::open_in_app(s, &thread, &file, tx),
            )]
        }
        Subject::Change(change) => changes::acts(s, reading, *change),
    };
    // What is wrong with it is said where it is seen.
    let behind = s.mission.sheet.as_ref().and_then(|x| x.thread.as_deref());
    let field = (behind == Some(reading.thread.as_str()))
        .then(|| sheet::field(s, "What should be different?"))
        .flatten();
    let foot = (field.is_some() || !foot.is_empty()).then(|| {
        col()
            .key("mc-read-foot")
            .w_full()
            .px(GUTTER)
            .pt(10.)
            .pb(if foot.is_empty() { 16. } else { 12. })
            .gap(8.)
            .children(field)
            .children((!foot.is_empty()).then(|| row().mx(-WORD_PAD).children(foot)))
    });
    let content = col()
        .key("mc-read")
        .w_full()
        .shrink()
        .min_h(0.)
        .label(format!("Reading {}", reading.subject.name()))
        .child(head)
        .child(body)
        .children(foot);
    Some(Face {
        key: format!("read-{}", reading.subject.key(&reading.thread)),
        tall,
        body: if tall { content.h_full() } else { content },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_is_read_from_its_start_and_what_is_no_text_is_told() {
        let dir = tempfile::tempdir().expect("a folder");
        let put = |name: &str, bytes: &[u8]| {
            let path = dir.path().join(name);
            std::fs::write(&path, bytes).expect("written");
            words_of(&path)
        };
        assert!(matches!(put("a.md", b"# Beds"), Ok((w, false)) if w == "# Beds"));
        let long = "\u{e9}".repeat(MOST);
        let Ok((words, true)) = put("long.md", long.as_bytes()) else {
            panic!("the start of it");
        };
        assert!(words.len() <= MOST && words.chars().all(|c| c == '\u{e9}'));
        let row = "1234,5678\n".repeat(MOST / 8);
        let Ok((table, true)) = put("long.csv", row.as_bytes()) else {
            panic!("the start of it");
        };
        assert!(table.lines().skip(2).all(|l| l == "| 1234 | 5678 |"));
        assert!(put("b.txt", b"a\0b").is_err());
        assert!(words_of(&dir.path().join("gone.md")).is_err());
    }
}
