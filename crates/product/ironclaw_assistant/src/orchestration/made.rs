//! What a finished turn hands over: the documents its answer names that are
//! there on this computer. A result says "the slides are done"; with these the
//! slides themselves are one press away, wherever the result is shown.
//!
//! A name counts when it is a document's (a report, a picture, a recording,
//! not a source file), when it leads to a file, and when that file was written
//! since the thread began: what an answer only read is not what it made.
//!
//! An answer is a model's words, so a name alone opens nothing: an agent that
//! is kept to its workspace hands over what is in there, whatever it writes,
//! and [`read`] gives out the kept documents of the caller's own threads and
//! no other file.

use std::io::Read as _;
use std::ops::Range;
use std::path::{Path, PathBuf};

use ironclaw_attachments::{DEFAULT_MAX_ATTACHMENT_BYTES, WORKSPACE_ALIAS};
use ironclaw_host_api::ids::ThreadId;
use ironclaw_host_api::path::PROJECT_ALIAS;
use ironclaw_orchestrator::engine::Engine;
use ironclaw_orchestrator::model::{Millis, ThreadScope};
use ironclaw_product_contracts::mission::{MAX_MADE_FILES, MadeFile, MapProject};
use ironclaw_product_contracts::surface::ProductSurfaceError;
use ironclaw_product_contracts::workspace_views::{ProjectFsFile, RebornProjectFsReadRequest};
use ironclaw_safety::sensitive_paths::is_sensitive_path_str;

use super::profile_icon::percent_decode;
use super::workspace::WorkspaceFolders;

/// What a person opens to look at, the finished kinds first.
const FINISHED: &[&str] = &[
    "pdf", "doc", "docx", "odt", "rtf", "pages", "ppt", "pptx", "odp", "key", "xls", "xlsx", "ods",
    "numbers", "html", "htm", "epub", "ics", "zip", "png", "jpg", "jpeg", "webp", "gif", "heic",
    "svg", "mp4", "mov", "webm", "mp3", "m4a", "wav",
];
const WRITTEN: &[&str] = &["md", "markdown", "txt", "csv", "tsv", "tex", "ipynb"];

/// Names looked up on disk at most: an answer that lists a hundred files
/// hands none of them over.
const LOOKED_UP_MAX: usize = 48;
/// A file's time may lie this far before the thread's (clocks, and what was
/// started in the moment the thread was made).
const LEEWAY_MS: Millis = 2_000;

/// Where the names in an answer lead.
pub(super) struct Places {
    /// The folder the agent works in, `/project` to IronClaw's loop.
    pub(super) folder: Option<PathBuf>,
    /// The folder `/workspace` stands for.
    pub(super) workspace: Option<PathBuf>,
    pub(super) home: Option<PathBuf>,
    /// The agent works on this computer as the person does. One that does
    /// not hands over only what lies in its folder or the workspace.
    pub(super) free: bool,
}

/// The documents a project's result hands over, and the thread that made
/// them: its own, else the newest of its tasks that has any.
pub(super) fn handed_over(project: &MapProject) -> Option<(&str, &[MadeFile])> {
    if !project.made.is_empty() {
        return Some((&project.lead_thread_id, &project.made));
    }
    let tasks = project.tasks.iter().filter(|t| !t.made.is_empty());
    tasks
        .max_by_key(|t| t.last_activity_at)
        .map(|t| (t.thread_id.as_str(), t.made.as_slice()))
}

fn rank(name: &str) -> Option<usize> {
    let ext = Path::new(name).extension()?.to_str()?.to_ascii_lowercase();
    let is = |kinds: &[&str]| kinds.contains(&ext.as_str());
    is(FINISHED).then_some(0).or(is(WRITTEN).then_some(1))
}

/// The stretches of `text` that may be a file's name, each once, with where
/// it begins: what a link leads to, what stands in backticks or quotes (which
/// may hold spaces), and every single word.
fn stretches(text: &str) -> Vec<(usize, &str)> {
    let mut found: Vec<(usize, &str)> = Vec::new();
    let mut taken: Vec<Range<usize>> = Vec::new();
    let mut take = |range: Range<usize>, taken: &mut Vec<Range<usize>>| {
        if let Some(part) = text.get(range.clone()) {
            found.push((range.start, part));
            taken.push(range);
        }
    };
    for (at, _) in text.match_indices("](") {
        let from = at + 2;
        let Some(rest) = text.get(from..) else {
            continue;
        };
        // `](<with spaces.pdf>)` may hold a bracket; a plain target may not.
        let (skip, end) = match rest.strip_prefix('<') {
            Some(inner) => (1, inner.find('>')),
            None => (0, rest.find([')', '\n'])),
        };
        if let Some(end) = end {
            take(from + skip..from + skip + end, &mut taken);
        }
    }
    for (open, close) in [('`', '`'), ('"', '"'), ('“', '”'), ('„', '“'), ('«', '»')] {
        let mut from = 0;
        while let Some(start) = text.get(from..).and_then(|rest| rest.find(open)) {
            let inside = from + start + open.len_utf8();
            let Some(rest) = text.get(inside..) else {
                break;
            };
            match rest.find([close, '\n']) {
                Some(len) if rest.get(len..).is_some_and(|r| r.starts_with(close)) => {
                    take(inside..inside + len, &mut taken);
                    from = inside + len + close.len_utf8();
                }
                Some(len) => from = inside + len,
                None => break,
            }
        }
    }
    let mut at = 0;
    for word in text.split(|c: char| c.is_whitespace() || matches!(c, '`' | '<' | '>' | '|')) {
        let range = at..at + word.len();
        // Every separator above is one byte, or white space of its own width.
        let next = text.get(range.end..).and_then(|rest| rest.chars().next());
        at = range.end + next.map_or(0, char::len_utf8);
        if !taken
            .iter()
            .any(|t| t.start < range.end && range.start < t.end)
        {
            found.push((range.start, word));
        }
    }
    found.sort_by_key(|(at, _)| *at);
    found
}

/// The documents `answer` names, as it writes them, in its order.
fn named(answer: &str) -> Vec<String> {
    let edges = |c: char| {
        matches!(
            c,
            '*' | '_'
                | '('
                | ')'
                | '['
                | ']'
                | '"'
                | '\''
                | '“'
                | '”'
                | '„'
                | ','
                | ';'
                | ':'
                | '!'
                | '?'
        )
    };
    let mut out: Vec<String> = Vec::new();
    for (_, part) in stretches(answer) {
        let part = part
            .trim()
            .trim_start_matches(edges)
            .trim_end_matches(|c| edges(c) || c == '.');
        let part = part.strip_prefix("file://").unwrap_or(part);
        // `file:///C:/x` names `C:/x`.
        let part = match part.strip_prefix('/') {
            Some(rest) if cfg!(windows) && rest.as_bytes().get(1) == Some(&b':') => rest,
            _ => part,
        };
        if part.contains("://") || part.contains('\n') || part.len() > 1_024 {
            continue;
        }
        let name = if part.contains('%') {
            percent_decode(part)
        } else {
            part.to_string()
        };
        if rank(&name).is_some() && !out.contains(&name) {
            out.push(name);
        }
    }
    out.truncate(LOOKED_UP_MAX);
    out
}

/// The rest of a name below `/project`, as an agent on IronClaw's loop
/// writes what lies in the folder it works in.
fn in_project(name: &str) -> Option<&str> {
    let rest = name.strip_prefix(PROJECT_ALIAS)?.strip_prefix('/')?;
    (!rest.is_empty()).then_some(rest)
}

impl Places {
    /// Where `name` leads, the likeliest place first: a bare one is in the
    /// agent's folder, or in its workspace.
    fn lead(&self, name: &str) -> Vec<PathBuf> {
        let within = |root: &Option<PathBuf>, rest: &str| root.as_ref().map(|r| r.join(rest));
        if let Some(rest) = name.strip_prefix("~/") {
            return within(&self.home, rest).into_iter().collect();
        }
        if let Some(rest) = name.strip_prefix(WORKSPACE_ALIAS)
            && let Some(rest) = rest.strip_prefix('/')
        {
            return within(&self.workspace, rest).into_iter().collect();
        }
        if let Some(rest) = in_project(name).filter(|_| !self.free) {
            return within(&self.folder, rest).into_iter().collect();
        }
        if Path::new(name).has_root() {
            return vec![PathBuf::from(name)];
        }
        let name = name.strip_prefix("./").unwrap_or(name);
        let roots = [&self.folder, &self.workspace].into_iter();
        roots.filter_map(|root| within(root, name)).collect()
    }

    /// Whether the agent may hand over `path`, a real one.
    fn holds(&self, path: &Path) -> bool {
        self.free
            || [&self.folder, &self.workspace]
                .into_iter()
                .flatten()
                .filter_map(|root| ironclaw_host_os::file::real_path(&root).ok()) // silent-ok: a folder that is gone holds nothing
                .any(|root| path.starts_with(root))
    }

    /// What `answer` hands over: at most [`MAX_MADE_FILES`], the finished
    /// kinds first, else in its order. Reads the disk.
    pub(super) fn made_in(&self, answer: &str, since: Millis) -> Vec<MadeFile> {
        let mut made: Vec<(usize, MadeFile)> = Vec::new();
        for name in named(answer) {
            let Some(rank) = rank(&name) else { continue };
            // One file under two names is one document, and a name that leads
            // nowhere is none.
            let mut leads = self.lead(&name).into_iter();
            let Some(path) = leads.find_map(|lead| ironclaw_host_os::file::real_path(&lead).ok())
            else {
                continue;
            };
            let Ok(meta) = path.metadata() else { continue }; // silent-ok: as above
            let written = meta.modified().ok().and_then(|at| {
                let at = at.duration_since(std::time::UNIX_EPOCH).ok()?;
                Millis::try_from(at.as_millis()).ok()
            });
            if !meta.is_file() || written.is_none_or(|at| at + LEEWAY_MS < since) {
                continue;
            }
            let (Some(name), Some(path)) =
                (path.file_name().and_then(|n| n.to_str()), path.to_str())
            else {
                continue;
            };
            let file = MadeFile {
                name: name.to_string(),
                path: path.to_string(),
            };
            if is_sensitive_path_str(&file.path) || !self.holds(Path::new(&file.path)) {
                continue;
            }
            if made.iter().all(|(_, m)| m.path != file.path) {
                made.push((rank, file));
            }
        }
        made.sort_by_key(|(rank, _)| *rank);
        made.truncate(MAX_MADE_FILES);
        made.into_iter().map(|(_, file)| file).collect()
    }
}

/// The bytes of a document one of the caller's threads handed over, for an
/// app on another computer. `None` when `request` asks for anything else: a
/// path in the workspace is read as it always was, and any other is refused
/// there.
pub(super) async fn read(
    engine: &Engine,
    folders: &dyn WorkspaceFolders,
    scope: &ThreadScope,
    request: &RebornProjectFsReadRequest,
) -> Result<Option<ProjectFsFile>, ProductSurfaceError> {
    let mut path = PathBuf::from(&request.path);
    // Not `is_absolute`: to Windows `/project/a` is not.
    if !path.has_root() || path.starts_with(WORKSPACE_ALIAS) {
        return Ok(None);
    }
    let Ok(thread) = ThreadId::new(&request.thread_id) else {
        return Ok(None);
    };
    let Ok(thread) = engine.owned_thread(&thread, scope).await else {
        return Ok(None); // silent-ok: the workspace read says it is not there
    };
    if let Some(rest) = in_project(&request.path)
        && let Some(folder) = folders.project_folder(&thread.thread_id).await
    {
        let named = folder.join(rest);
        // Kept under its real name; one that is gone is refused below.
        path = ironclaw_host_os::file::real_path_async(&named)
            .await
            .unwrap_or(named);
    }
    let kept = engine.store().made_by(&thread.thread_id).await;
    let kept = kept.map_err(ProductSurfaceError::internal_from)?;
    if !kept.iter().any(|file| Path::new(&file.path) == path) {
        return Ok(None);
    }
    let taken = tokio::task::spawn_blocking(move || take(&path)).await;
    let bytes = taken
        .map_err(ProductSurfaceError::internal_from)?
        .map_err(|error| {
            tracing::debug!(%error, "a kept document could not be read");
            ProductSurfaceError::not_found()
        })?;
    let filename = Path::new(&request.path).file_name();
    Ok(Some(ProjectFsFile {
        filename: filename.map(|name| name.to_string_lossy().into_owned()),
        mime_type: crate::mime_for_path(&request.path),
        path: request.path.clone(),
        size_bytes: bytes.len() as u64,
        bytes,
    }))
}

/// All of `path`, which is still the file it was kept as and not a link put
/// in its place, up to what an attachment may be.
fn take(path: &Path) -> std::io::Result<Vec<u8>> {
    let other = |what: &str| std::io::Error::other(what.to_string());
    if ironclaw_host_os::file::real_path(&path)? != path {
        return Err(other("it leads elsewhere now"));
    }
    let file = std::fs::File::open(path)?;
    if !file.metadata()?.is_file() {
        return Err(other("it is no file any more"));
    }
    let most = DEFAULT_MAX_ATTACHMENT_BYTES as u64;
    let mut bytes = Vec::new();
    file.take(most + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > most {
        return Err(other("it is larger than an attachment may be"));
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(answer: &str) -> Vec<String> {
        named(answer)
    }

    #[test]
    fn a_document_is_found_however_the_answer_writes_it() {
        for (answer, name) in [
            (
                "The slides are in `/tmp/a b/Talk (final).pptx`.",
                "/tmp/a b/Talk (final).pptx",
            ),
            ("Saved as **report.pdf**.", "report.pdf"),
            (
                "See [the report](out/report%20v2.pdf).",
                "out/report v2.pdf",
            ),
            (
                "See [the report](<out/report v2.pdf>).",
                "out/report v2.pdf",
            ),
            ("It is “Offer Lisbon.docx” now.", "Offer Lisbon.docx"),
            (
                "Wrote ~/Documents/plan.md, then stopped.",
                "~/Documents/plan.md",
            ),
            ("| file | size |\n| chart.png | 2 MB |", "chart.png"),
            ("```\n/tmp/x/table.csv\n```", "/tmp/x/table.csv"),
            ("Écrit : «bilan été.xlsx».", "bilan été.xlsx"),
        ] {
            assert_eq!(names(answer), [name], "{answer}");
        }
        for none in [
            "Fixed `src/main.rs` and Cargo.toml.",
            "It is at https://example.org/report.pdf.",
            "Nothing was written.",
            "a `broken",
            "](",
        ] {
            assert_eq!(names(none), Vec::<String>::new(), "{none}");
        }
        assert_eq!(names("a.pdf, a.pdf and b.pdf"), ["a.pdf", "b.pdf"]);
    }

    #[test]
    fn only_what_is_there_and_new_counts_and_the_finished_kinds_go_first() {
        let dir = tempfile::tempdir().unwrap();
        let root = ironclaw_host_os::file::real_path(dir.path()).unwrap();
        for at in ["work/out", "space", "home"] {
            std::fs::create_dir_all(root.join(at)).unwrap();
        }
        for file in [
            "work/notes.md",
            "work/out/talk.pptx",
            "space/chart.png",
            "home/plan.pdf",
            "work/old.pdf",
        ] {
            std::fs::write(root.join(file), "x").unwrap();
        }
        let old = std::fs::File::options()
            .write(true)
            .open(root.join("work/old.pdf"))
            .unwrap();
        old.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000))
            .unwrap();
        let places = Places {
            folder: Some(root.join("work")),
            workspace: Some(root.join("space")),
            home: Some(root.join("home")),
            free: true,
        };
        let since = ironclaw_orchestrator::model::now_ms() - 60_000;
        let made = |answer: &str| -> Vec<String> {
            let made = places.made_in(answer, since);
            for file in &made {
                assert!(Path::new(&file.path).is_file(), "{file:?}");
                assert!(file.path.ends_with(&file.name), "{file:?}");
            }
            made.into_iter().map(|m| m.name).collect()
        };
        assert_eq!(
            made("Notes are in notes.md, the talk in ./out/talk.pptx (or out/../out/talk.pptx)."),
            ["talk.pptx", "notes.md"]
        );
        assert_eq!(made("From old.pdf and gone.pdf."), Vec::<String>::new());
        assert_eq!(
            made("notes.md, /workspace/chart.png, ~/plan.pdf and out/talk.pptx"),
            ["chart.png", "plan.pdf", "talk.pptx"],
            "no more than fit"
        );
        // A folder's name is not a document, whatever it is called.
        std::fs::create_dir(root.join("work/site.key")).unwrap();
        assert_eq!(made("site.key"), Vec::<String>::new());

        // An agent kept to its workspace names what it likes: only what is in
        // there is handed over, and nothing says whether the rest exists.
        #[cfg(unix)]
        std::os::unix::fs::symlink(root.join("home/plan.pdf"), root.join("space/way.pdf")).unwrap();
        let kept = Places {
            free: false,
            ..places
        };
        let answer = format!(
            "~/plan.pdf, {0}/home/plan.pdf, /workspace/way.pdf, /workspace/../home/plan.pdf, \
             /workspace/chart.png and notes.md",
            root.display()
        );
        let made = |answer: &str| -> Vec<String> {
            let made = kept.made_in(answer, since).into_iter();
            made.map(|m| m.name).collect()
        };
        assert_eq!(made(&answer), ["chart.png", "notes.md"]);
        // A bare name is one of its folder's, or of the workspace's.
        assert_eq!(made("It is in `chart.png`."), ["chart.png"]);
        // Its folder is `/project` to it, and no way out of there.
        assert_eq!(made("/project/out/talk.pptx"), ["talk.pptx"]);
        assert_eq!(made("/project/../home/plan.pdf"), Vec::<String>::new());
    }
}
