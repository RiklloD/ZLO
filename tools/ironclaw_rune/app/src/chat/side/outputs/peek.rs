//! A card's peek: what is in the file, small. An image is its thumbnail, a
//! document its title and first lines, a table its first rows, code its
//! first lines in mono. Peeks are read for the shelf's cards only, capped
//! in size, and kept by path and modified time, so a file the agent
//! rewrites gets a new one and everything else is read once.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;

use rune::{Image, ImageCache};

use super::Node;
use super::shelf::Kind;
use crate::state::State;

/// Text read for a peek: its start is all a card shows.
const TEXT_HEAD: usize = 4 * 1024;
/// Files past these are not fetched for a peek.
const TEXT_LIMIT: u64 = 512 * 1024;
const IMAGE_LIMIT: u64 = 12 * 1024 * 1024;
/// A thumbnail's longest side, in points.
const THUMB: f32 = 360.;
/// Lines and table rows a card can hold.
const LINES: usize = 7;
const ROWS: usize = 5;
const COLS: usize = 4;

#[derive(Clone)]
pub(super) enum Peek {
    /// On its way.
    Loading,
    Image(Image),
    Text {
        title: Option<String>,
        lines: Vec<(Line, String)>,
        mono: bool,
    },
    Table(Vec<Vec<String>>),
    /// Nothing to show small: the card draws its kind.
    Plain,
}

/// What a peeked line is in its document, so a card can set a subheading
/// or a list item apart from running text.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Line {
    Body,
    Head,
    Bullet,
}

/// Every peek read, by file path, with the modified time it was read at.
#[derive(Default)]
pub(super) struct Peeks(HashMap<String, (Option<i64>, Peek)>);

impl Peeks {
    pub(super) fn get(&self, node: &Node) -> Option<&Peek> {
        self.0.get(&node.path).map(|(_, peek)| peek)
    }

    /// Whether `node` needs (re)reading: never read, or changed since. A
    /// rewritten file keeps its old peek on the card until the new lands.
    pub(super) fn stale(&self, node: &Node) -> bool {
        self.0
            .get(&node.path)
            .is_none_or(|(at, _)| *at != node.modified)
    }

    pub(super) fn begin(&mut self, node: &Node) {
        match self.0.get_mut(&node.path) {
            Some((at, _)) => *at = node.modified,
            None => {
                self.0
                    .insert(node.path.clone(), (node.modified, Peek::Loading));
            }
        }
    }

    pub(super) fn land(&mut self, path: &str, at: Option<i64>, peek: Peek) {
        // A newer read was begun meanwhile: this one is of the older file.
        if self.0.get(path).is_some_and(|(now, _)| *now == at) {
            self.0.insert(path.to_string(), (at, peek));
        }
    }

    /// Drop peeks of files that are gone.
    pub(super) fn keep(&mut self, live: &dyn Fn(&str) -> bool) {
        self.0.retain(|path, _| live(path));
    }
}

/// Whether a peek is worth a fetch: the kinds a card can show small,
/// within the size caps.
pub(super) fn wanted(node: &Node) -> bool {
    // Without a size (an older backend) nothing says it is small enough.
    let Some(size) = node.size else {
        return false;
    };
    match Kind::of(&node.name) {
        Kind::Image => size <= IMAGE_LIMIT && !node.name.to_ascii_lowercase().ends_with(".heic"),
        Kind::Doc | Kind::Data | Kind::Code | Kind::Web | Kind::Other => {
            size <= TEXT_LIMIT && !opaque(&node.name)
        }
        Kind::Media => false,
    }
}

/// Text-kind extensions whose bytes are not text.
pub(super) fn opaque(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    [
        ".pdf", ".doc", ".docx", ".rtf", ".pages", ".odt", ".ppt", ".pptx", ".key", ".odp", ".xls",
        ".xlsx", ".numbers", ".ods", ".parquet", ".sqlite", ".db", ".zip", ".gz", ".tar",
    ]
    .iter()
    .any(|end| lower.ends_with(end))
}

thread_local! {
    static CACHE: RefCell<Option<ImageCache>> = const { RefCell::new(None) };
}

/// Turn a file's bytes into its peek. Images decode off the UI thread
/// through one cache, which wakes the app when a thumbnail is ready.
pub(super) fn read(s: &State, node: &Node, bytes: Vec<u8>) -> Peek {
    match Kind::of(&node.name) {
        Kind::Image => {
            let handle = s.rt.handle.clone();
            CACHE.with(|c| {
                let mut c = c.borrow_mut();
                let cache =
                    c.get_or_insert_with(|| ImageCache::new(Arc::new(move || handle.wake())));
                let bytes: Arc<[u8]> = bytes.into();
                Peek::Image(if node.name.to_ascii_lowercase().ends_with(".svg") {
                    cache.svg(bytes, THUMB, 2.)
                } else {
                    cache.load_scaled(bytes, THUMB, 2.)
                })
            })
        }
        _ => {
            // NUL bytes: not text after all.
            if bytes.iter().take(TEXT_HEAD).any(|b| *b == 0) {
                return Peek::Plain;
            }
            let head = String::from_utf8_lossy(&bytes[..bytes.len().min(TEXT_HEAD)]).into_owned();
            text(&node.name, &head)
        }
    }
}

/// Scenes: a thumbnail from raw RGBA pixels, ready at once.
pub(super) fn raw(s: &State, width: u32, height: u32, rgba: Vec<u8>) -> Image {
    let handle = s.rt.handle.clone();
    CACHE.with(|c| {
        let mut c = c.borrow_mut();
        let cache = c.get_or_insert_with(|| ImageCache::new(Arc::new(move || handle.wake())));
        cache.rgba(width, height, rgba)
    })
}

/// A text file's peek from its first few kilobytes.
pub(super) fn text(name: &str, head: &str) -> Peek {
    let ext = name
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    let short = |line: &str| -> String { line.chars().take(120).collect() };
    match ext.as_str() {
        "csv" | "tsv" => {
            let cut = if ext == "tsv" { '\t' } else { ',' };
            let rows: Vec<Vec<String>> = head
                .lines()
                .filter(|l| !l.trim().is_empty())
                .take(ROWS)
                .map(|l| {
                    l.split(cut)
                        .take(COLS)
                        .map(|cell| short(cell.trim().trim_matches('"')))
                        .collect()
                })
                .collect();
            if rows.is_empty() {
                Peek::Plain
            } else {
                Peek::Table(rows)
            }
        }
        "md" | "markdown" | "mdx" | "txt" | "" => {
            let mut title = None;
            let mut lines = Vec::new();
            for line in head.lines().map(str::trim).filter(|l| !l.is_empty()) {
                // Rules and fences carry no words.
                if line
                    .chars()
                    .all(|c| matches!(c, '-' | '=' | '*' | '`' | '_'))
                {
                    continue;
                }
                let kind = if line.starts_with('#') {
                    Line::Head
                } else if line.starts_with("- ") || line.starts_with("* ") || line.starts_with("+ ")
                {
                    Line::Bullet
                } else {
                    Line::Body
                };
                let plain = line
                    .trim_start_matches('#')
                    .trim_start_matches(['-', '*', '+', '>'])
                    .trim()
                    .replace("**", "")
                    .replace('`', "");
                if plain.is_empty() {
                    continue;
                }
                if title.is_none() && (kind == Line::Head || lines.is_empty()) {
                    title = Some(short(&plain));
                } else if lines.len() < LINES {
                    lines.push((kind, short(&plain)));
                }
            }
            if title.is_none() && lines.is_empty() {
                Peek::Plain
            } else {
                Peek::Text {
                    title,
                    lines,
                    mono: false,
                }
            }
        }
        "html" | "htm" => {
            // ASCII lowercasing keeps every byte where it was.
            let lower = head.to_ascii_lowercase();
            let title = lower.find("<title>").and_then(|from| {
                let from = from + "<title>".len();
                let len = lower[from..].find("</title>")?;
                head.get(from..from + len)
                    .map(|t| short(t.trim()))
                    .filter(|t| !t.is_empty())
            });
            match title {
                Some(title) => Peek::Text {
                    title: Some(title),
                    lines: Vec::new(),
                    mono: false,
                },
                None => Peek::Plain,
            }
        }
        _ => {
            let lines: Vec<(Line, String)> = head
                .lines()
                .filter(|l| !l.trim().is_empty())
                .take(LINES)
                .map(|l| (Line::Body, short(l.trim_end())))
                .collect();
            if lines.is_empty() {
                Peek::Plain
            } else {
                Peek::Text {
                    title: None,
                    lines,
                    mono: true,
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_document_peeks_as_its_title_and_first_lines() {
        let Peek::Text { title, lines, mono } = text(
            "report.md",
            "# Launch report\n\n---\nSign-ups rose **18%**.\n\n## What changed\n- The `annual` plan\n",
        ) else {
            panic!("a text peek");
        };
        assert_eq!(title.as_deref(), Some("Launch report"));
        assert_eq!(
            lines,
            [
                (Line::Body, "Sign-ups rose 18%.".to_string()),
                (Line::Head, "What changed".to_string()),
                (Line::Bullet, "The annual plan".to_string()),
            ]
        );
        assert!(!mono);
    }

    #[test]
    fn a_table_peeks_as_its_first_rows() {
        let Peek::Table(rows) = text(
            "data.csv",
            "week,\"sign ups\",paid,churn,extra\n1,40,3,1,x\n",
        ) else {
            panic!("a table peek");
        };
        assert_eq!(rows[0], ["week", "sign ups", "paid", "churn"]);
        assert_eq!(rows[1], ["1", "40", "3", "1"]);
    }

    #[test]
    fn code_peeks_in_mono_and_a_page_as_its_title() {
        assert!(matches!(
            text("build.py", "import os\n\nprint(1)\n"),
            Peek::Text { mono: true, title: None, ref lines } if lines.len() == 2
        ));
        assert!(matches!(
            text("page.html", "<html><head><TITLE> Pricing </TITLE></head>"),
            Peek::Text { title: Some(ref t), .. } if t == "Pricing"
        ));
        assert!(matches!(text("empty.md", "\n\n"), Peek::Plain));
    }

    #[test]
    fn only_small_showable_files_are_fetched() {
        let node = |name: &str, size: u64| Node {
            name: name.into(),
            path: format!("/workspace/{name}"),
            dir: false,
            size: Some(size),
            modified: None,
        };
        assert!(wanted(&node("a.md", 100)));
        assert!(wanted(&node("a.png", 1_000_000)));
        assert!(!wanted(&node("a.pdf", 100)), "not text, not an image");
        assert!(
            !wanted(&node("a.csv", 900_000)),
            "too large to fetch for a card"
        );
        assert!(!wanted(&node("a.mp4", 100)));
    }
}
