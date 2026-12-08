//! The shelf: the conversation's files as the story of what it made.
//!
//! Three things turn a folder listing into that story, all from data the
//! app already holds:
//! - **Which message made it.** A file belongs to the last prompt sent
//!   before it changed, so the shelf reads turn by turn, newest first, each
//!   under the words that asked for it. A file has one place: where it last
//!   changed.
//! - **Whether it was handed over.** A file the agent named in a reply is a
//!   deliverable and gets a card; one it never mentioned is a working file
//!   and folds away. Extensions cannot tell (a `.py` is as often the
//!   deliverable as the scratch), so they only break ties: a turn that
//!   named nothing shows its likeliest few.
//! - **What the person kept.** Pinned files sit on top, whatever turn made
//!   them.

use std::collections::HashSet;

use zlo_client::transcript::Prompt;

use super::Node;

/// Cards a turn shows when its reply named none of its files.
const GUESSED: usize = 4;
/// Cards the whole shelf shows: older deliverables past it list as rows.
pub(super) const MAX_CARDS: usize = 36;

/// What a file is, for its glyph, its peek and the lens.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(super) enum Kind {
    Doc,
    Image,
    Data,
    Web,
    Code,
    Media,
    Other,
}

impl Kind {
    pub(super) const ALL: [Kind; 7] = [
        Kind::Doc,
        Kind::Image,
        Kind::Data,
        Kind::Web,
        Kind::Code,
        Kind::Media,
        Kind::Other,
    ];

    pub(super) fn of(name: &str) -> Kind {
        let ext = name
            .rsplit_once('.')
            .map(|(_, e)| e.to_ascii_lowercase())
            .unwrap_or_default();
        match ext.as_str() {
            "md" | "markdown" | "mdx" | "txt" | "pdf" | "doc" | "docx" | "rtf" | "pages"
            | "odt" | "ppt" | "pptx" | "key" | "odp" | "tex" => Kind::Doc,
            "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "svg" | "ico" | "tiff" | "heic" => {
                Kind::Image
            }
            "csv" | "tsv" | "xls" | "xlsx" | "numbers" | "ods" | "parquet" | "json" | "jsonl"
            | "ndjson" | "sqlite" | "db" => Kind::Data,
            "html" | "htm" => Kind::Web,
            "mp3" | "wav" | "m4a" | "ogg" | "flac" | "aac" | "mp4" | "mov" | "webm" | "mkv"
            | "avi" | "m4v" => Kind::Media,
            "rs" | "py" | "js" | "mjs" | "cjs" | "ts" | "tsx" | "jsx" | "sh" | "bash" | "zsh"
            | "go" | "rb" | "java" | "kt" | "swift" | "c" | "h" | "cc" | "cpp" | "cs" | "php"
            | "sql" | "lua" | "toml" | "yaml" | "yml" | "xml" | "css" | "scss" | "ipynb" => {
                Kind::Code
            }
            _ => Kind::Other,
        }
    }

    pub(super) fn label(self) -> &'static str {
        match self {
            Kind::Doc => "Docs",
            Kind::Image => "Images",
            Kind::Data => "Data",
            Kind::Web => "Pages",
            Kind::Code => "Code",
            Kind::Media => "Media",
            Kind::Other => "Other",
        }
    }

    pub(super) fn id(self) -> &'static str {
        match self {
            Kind::Doc => "doc",
            Kind::Image => "image",
            Kind::Data => "data",
            Kind::Web => "web",
            Kind::Code => "code",
            Kind::Media => "media",
            Kind::Other => "other",
        }
    }

    /// How likely a file of this kind is what was asked for, when the
    /// reply did not say: lower first.
    fn guess_rank(self) -> u8 {
        match self {
            Kind::Doc | Kind::Web => 0,
            Kind::Image | Kind::Media => 1,
            Kind::Data => 2,
            Kind::Code => 3,
            Kind::Other => 4,
        }
    }
}

/// Folders the shelf never reads into: other tools' bulk, not outputs.
pub(super) fn bulk_dir(name: &str) -> bool {
    matches!(
        name,
        "node_modules" | "target" | "__pycache__" | "venv" | "dist" | "build" | "site-packages"
    ) || name.starts_with('.')
}

/// Files that are never a deliverable, whatever the reply says nothing of.
fn scrap(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    [".log", ".tmp", ".pyc", ".lock", ".bak", ".swp", ".part"]
        .iter()
        .any(|end| lower.ends_with(end))
}

/// The files among `files` the replies named: by path under the workspace
/// (`reports/q3.md`, with or without the workspace root) or, for a name no
/// other file shares, by name alone. `said` is every reply's text,
/// lowercased. One pass over the text and one over the files, so a long
/// conversation over a large workspace stays cheap.
pub(super) fn mentioned(files: &[Node], said: &str) -> HashSet<String> {
    // Every word of the replies that could be a file: it has a dot or a
    // slash. Kept whole, without the workspace root, and as its last part.
    let mut words: HashSet<&str> = HashSet::new();
    for word in said.split(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '(' | ')' | '[' | ']' | '<' | '>' | '"' | '\'' | '`' | ',' | ';' | '*'
            )
    }) {
        let word = word.trim_end_matches(['.', ':', '!', '?']);
        if !word.contains(['.', '/']) {
            continue;
        }
        let rel = word
            .strip_prefix(super::ROOT)
            .unwrap_or(word)
            .trim_start_matches("./")
            .trim_start_matches('/');
        words.insert(rel);
        if let Some((_, name)) = rel.rsplit_once('/') {
            words.insert(name);
        }
    }
    let mut names: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for f in files {
        *names.entry(f.name.to_lowercase()).or_default() += 1;
    }
    files
        .iter()
        .filter(|f| {
            let name = f.name.to_lowercase();
            let rel = f
                .path
                .strip_prefix(super::ROOT)
                .unwrap_or(&f.path)
                .trim_start_matches('/')
                .to_lowercase();
            // A name two files share needs its folder to tell which.
            let alone = names.get(&name) == Some(&1);
            words.contains(rel.as_str()) || (alone && words.contains(name.as_str()))
        })
        .map(|f| f.path.clone())
        .collect()
}

/// One turn's files.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Section {
    /// Stable per turn, for keys and the fold's memory.
    pub key: String,
    /// The prompt's first line, or what stands in for it.
    pub title: String,
    /// The prompt to jump to, when a turn made these.
    pub message_id: Option<String>,
    /// When the turn began.
    pub at: Option<i64>,
    /// Cards: handed over, or the turn's likeliest few.
    pub delivered: Vec<Node>,
    /// The rest, folded.
    pub working: Vec<Node>,
}

/// The whole shelf.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Shelf {
    pub pinned: Vec<Node>,
    /// Newest turn first.
    pub sections: Vec<Section>,
}

impl Shelf {
    /// The file a wide pane shows without being asked: the newest turn's
    /// first card.
    pub(super) fn lead(&self) -> Option<&Node> {
        self.sections
            .iter()
            .find_map(|s| s.delivered.first())
            .or_else(|| self.pinned.first())
    }

    /// Every card's file, in shelf order: what next and previous step over.
    pub(super) fn cards(&self) -> impl Iterator<Item = &Node> {
        self.pinned
            .iter()
            .chain(self.sections.iter().flat_map(|s| s.delivered.iter()))
    }
}

/// A prompt as a heading: its first line, without the attachment marks.
pub(super) fn heading(text: &str) -> String {
    let mut line = text.trim().lines().next().unwrap_or_default().to_string();
    while let Some(from) = line.find("{{attachment:") {
        match line[from..].find("}}") {
            Some(len) => line.replace_range(from..from + len + 2, ""),
            None => break,
        }
    }
    let line = line.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.is_empty() {
        "A message with attachments".into()
    } else {
        line
    }
}

fn newest_first(a: &Node, b: &Node) -> std::cmp::Ordering {
    b.modified
        .cmp(&a.modified)
        .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
}

/// Arrange `files` (no folders) into the shelf. `prompts` are oldest
/// first; `lens` keeps one kind.
pub(super) fn arrange(
    files: &[Node],
    prompts: &[Prompt],
    named: &HashSet<String>,
    pins: &[String],
    lens: Option<Kind>,
) -> Shelf {
    let keep = |f: &&Node| !f.dir && lens.is_none_or(|k| Kind::of(&f.name) == k);
    let mut pinned: Vec<Node> = files
        .iter()
        .filter(keep)
        .filter(|f| pins.contains(&f.path))
        .cloned()
        .collect();
    pinned.sort_by(newest_first);

    // One bucket per prompt, one before the first, one for files with no time.
    let mut buckets: Vec<Vec<&Node>> = vec![Vec::new(); prompts.len() + 2];
    let (before, undated) = (prompts.len(), prompts.len() + 1);
    for f in files
        .iter()
        .filter(keep)
        .filter(|f| !pins.contains(&f.path))
    {
        let at = match f.modified {
            None => undated,
            Some(changed) => prompts
                .iter()
                .rposition(|p| p.sent_ms <= changed)
                .unwrap_or(before),
        };
        buckets[at].push(f);
    }

    let mut cards_left = MAX_CARDS.saturating_sub(pinned.len());
    let mut sections = Vec::new();
    let order = (0..prompts.len()).rev().chain([before, undated]);
    for ix in order {
        let mut all = std::mem::take(&mut buckets[ix]);
        if all.is_empty() {
            continue;
        }
        all.sort_by(|a, b| newest_first(a, b));
        let (mut delivered, mut working): (Vec<&Node>, Vec<&Node>) =
            all.iter().partition(|f| named.contains(&f.path));
        if delivered.is_empty() {
            // The reply named nothing: the likeliest few stand in.
            let mut guesses: Vec<&Node> = working
                .iter()
                .copied()
                .filter(|f| !scrap(&f.name) && Kind::of(&f.name).guess_rank() <= 2)
                .collect();
            guesses.sort_by_key(|f| Kind::of(&f.name).guess_rank());
            guesses.truncate(GUESSED);
            working.retain(|f| !guesses.iter().any(|g| g.path == f.path));
            delivered = guesses;
            delivered.sort_by(|a, b| newest_first(a, b));
        }
        // Past the shelf's card budget the rest list as rows.
        if delivered.len() > cards_left {
            let over = delivered.split_off(cards_left);
            working.splice(0..0, over);
        }
        cards_left -= delivered.len();
        let prompt = prompts.get(ix);
        sections.push(Section {
            key: prompt.map_or_else(
                || if ix == before { "before" } else { "undated" }.to_string(),
                |p| p.message_id.clone(),
            ),
            title: match prompt {
                Some(p) => heading(&p.text),
                None if ix == before && !prompts.is_empty() => "Before this conversation".into(),
                None => "Files".into(),
            },
            message_id: prompt.map(|p| p.message_id.clone()),
            at: prompt.map(|p| p.sent_ms),
            delivered: delivered.into_iter().cloned().collect(),
            working: working.into_iter().cloned().collect(),
        });
    }
    Shelf { pinned, sections }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str, at: i64) -> Node {
        Node {
            name: path.rsplit('/').next().unwrap_or(path).into(),
            path: format!("{}/{path}", super::super::ROOT),
            dir: false,
            size: Some(10),
            modified: Some(at),
        }
    }

    fn prompt(id: &str, text: &str, at: i64) -> Prompt {
        Prompt {
            message_id: id.into(),
            text: text.into(),
            sent_ms: at,
        }
    }

    fn names(nodes: &[Node]) -> Vec<&str> {
        nodes.iter().map(|n| n.name.as_str()).collect()
    }

    #[test]
    fn files_sit_under_the_prompt_that_last_changed_them() {
        let files = [
            file("old.md", 50),
            file("report.md", 150),
            file("chart.png", 260),
            file("notes.md", 270),
        ];
        let prompts = [
            prompt("m1", "Write the report\nwith detail", 100),
            prompt("m2", "{{attachment:0}}  Now   chart it", 200),
        ];
        let shelf = arrange(&files, &prompts, &HashSet::new(), &[], None);
        let read: Vec<(&str, Vec<&str>)> = shelf
            .sections
            .iter()
            .map(|s| (s.title.as_str(), names(&s.delivered)))
            .collect();
        assert_eq!(
            read,
            [
                ("Now chart it", vec!["notes.md", "chart.png"]),
                ("Write the report", vec!["report.md"]),
                ("Before this conversation", vec!["old.md"]),
            ]
        );
        assert_eq!(shelf.sections[0].message_id.as_deref(), Some("m2"));
        assert_eq!(shelf.lead().map(|n| n.name.as_str()), Some("notes.md"));
    }

    #[test]
    fn what_the_reply_named_is_delivered_and_the_rest_folds() {
        let files = [
            file("report.md", 110),
            file("build.py", 120),
            file("scratch.txt", 130),
            file("out/final.csv", 140),
            file("other/final.csv", 141),
        ];
        let said = "the report is in report.md and the table in out/final.csv".to_lowercase();
        let named = mentioned(&files, &said);
        let shelf = arrange(&files, &[prompt("m1", "Go", 100)], &named, &[], None);
        let section = &shelf.sections[0];
        assert_eq!(names(&section.delivered), ["final.csv", "report.md"]);
        assert_eq!(section.delivered[0].path, "/workspace/out/final.csv");
        assert_eq!(
            names(&section.working),
            ["final.csv", "scratch.txt", "build.py"],
            "the other final.csv was never named: a shared name needs its folder"
        );
    }

    #[test]
    fn a_turn_that_named_nothing_shows_its_likeliest_few() {
        let files = [
            file("run.log", 110),
            file("helper.py", 120),
            file("page.html", 130),
            file("data.json", 140),
        ];
        let shelf = arrange(
            &files,
            &[prompt("m1", "Go", 100)],
            &HashSet::new(),
            &[],
            None,
        );
        let section = &shelf.sections[0];
        assert_eq!(names(&section.delivered), ["data.json", "page.html"]);
        assert_eq!(names(&section.working), ["helper.py", "run.log"]);
    }

    #[test]
    fn pins_sit_on_top_and_leave_their_turn() {
        let files = [file("a.md", 110), file("b.md", 120)];
        let pins = ["/workspace/a.md".to_string()];
        let shelf = arrange(
            &files,
            &[prompt("m1", "Go", 100)],
            &HashSet::new(),
            &pins,
            None,
        );
        assert_eq!(names(&shelf.pinned), ["a.md"]);
        assert_eq!(names(&shelf.sections[0].delivered), ["b.md"]);
        let order: Vec<&str> = shelf.cards().map(|n| n.name.as_str()).collect();
        assert_eq!(order, ["a.md", "b.md"]);
    }

    #[test]
    fn a_lens_keeps_one_kind_and_drops_emptied_turns() {
        let files = [file("a.md", 110), file("b.png", 220)];
        let prompts = [prompt("m1", "One", 100), prompt("m2", "Two", 200)];
        let shelf = arrange(&files, &prompts, &HashSet::new(), &[], Some(Kind::Image));
        assert_eq!(shelf.sections.len(), 1);
        assert_eq!(names(&shelf.sections[0].delivered), ["b.png"]);
    }

    #[test]
    fn files_without_times_still_show() {
        let mut f = file("a.md", 0);
        f.modified = None;
        let shelf = arrange(&[f], &[], &HashSet::new(), &[], None);
        assert_eq!(shelf.sections[0].title, "Files");
    }

    #[test]
    fn bulk_folders_are_not_read() {
        assert!(bulk_dir("node_modules") && bulk_dir(".cache"));
        assert!(!bulk_dir("reports"));
    }
}
