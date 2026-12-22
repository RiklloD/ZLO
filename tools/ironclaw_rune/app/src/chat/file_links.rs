//! File paths in a finished reply become links. Agents often write the
//! document they made as `` `/workspace/report.pdf` `` or a bare path; here
//! such a path (inline code or plain text, outside fenced blocks and
//! existing links) turns into `[report.pdf](/workspace/report.pdf)`, which
//! `chat::actions::open_link` previews in the pane. Only known document and media
//! extensions count, and a path on this Mac must exist.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

const EXTENSIONS: &[&str] = &[
    "pdf", "doc", "docx", "rtf", "odt", "pages", "xls", "xlsx", "csv", "tsv", "ods", "numbers",
    "ppt", "pptx", "odp", "key", "md", "markdown", "txt", "html", "htm", "json", "png", "jpg",
    "jpeg", "gif", "webp", "svg", "heic", "mp3", "wav", "m4a", "mp4", "mov",
];

/// Bounded per-path existence cache, keyed by resolved filesystem path rather
/// than full reply bodies. Avoids repeated `stat()` calls across growing
/// prefixes and re-renders while letting newly created or deleted files
/// reflect within [`PATH_CACHE_TTL`].
const PATH_CACHE_LIMIT: usize = 1024;
const PATH_CACHE_TTL: Duration = Duration::from_secs(5);

struct PathEntry {
    exists: bool,
    checked_at: Instant,
    last_used: u64,
}

#[derive(Default)]
struct PathCache {
    entries: HashMap<String, PathEntry>,
    tick: u64,
}

impl PathCache {
    fn is_file_with(
        &mut self,
        path: &str,
        now: Instant,
        ttl: Duration,
        limit: usize,
        probe: impl FnOnce(&Path) -> bool,
    ) -> bool {
        self.tick = self.tick.wrapping_add(1);
        let tick = self.tick;
        if let Some(entry) = self.entries.get_mut(path)
            && now.saturating_duration_since(entry.checked_at) < ttl
        {
            entry.last_used = tick;
            return entry.exists;
        }
        let exists = probe(Path::new(path));
        if self.entries.len() >= limit && !self.entries.contains_key(path) {
            self.evict(now, ttl, limit);
        }
        self.entries.insert(
            path.to_string(),
            PathEntry {
                exists,
                checked_at: now,
                last_used: tick,
            },
        );
        exists
    }

    fn evict(&mut self, now: Instant, ttl: Duration, limit: usize) {
        self.entries
            .retain(|_, entry| now.saturating_duration_since(entry.checked_at) < ttl);
        if self.entries.len() < limit {
            return;
        }
        let target = limit.saturating_sub(limit / 4).max(1);
        let drop_count = self.entries.len().saturating_sub(target - 1);
        if drop_count == 0 {
            return;
        }
        let mut by_age: Vec<(u64, String)> = self
            .entries
            .iter()
            .map(|(k, v)| (v.last_used, k.clone()))
            .collect();
        by_age.sort_unstable_by_key(|(used, _)| *used);
        for (_, key) in by_age.into_iter().take(drop_count) {
            self.entries.remove(&key);
        }
    }
}

thread_local! {
    static PATH_CACHE: RefCell<PathCache> = RefCell::default();
}

fn home_dir() -> Option<&'static PathBuf> {
    static HOME: OnceLock<Option<PathBuf>> = OnceLock::new();
    HOME.get_or_init(dirs::home_dir).as_ref()
}

fn path_is_file(path: &str) -> bool {
    let now = Instant::now();
    PATH_CACHE.with(|cache| {
        cache
            .borrow_mut()
            .is_file_with(path, now, PATH_CACHE_TTL, PATH_CACHE_LIMIT, Path::is_file)
    })
}

pub(super) fn link_paths(text: &str) -> String {
    if !text.contains('/') {
        return text.to_string();
    }
    rewrite(text).unwrap_or_else(|| text.to_string())
}

/// `None` when nothing changed.
fn rewrite(text: &str) -> Option<String> {
    let mut out = String::with_capacity(text.len() + 64);
    let mut changed = false;
    let mut fence: Option<&str> = None;
    for line in text.split_inclusive('\n') {
        let head = line.trim_start();
        let marker = ["```", "~~~"].into_iter().find(|m| head.starts_with(m));
        match (fence, marker) {
            (None, Some(m)) => fence = Some(m),
            (Some(f), Some(m)) if f == m => fence = None,
            _ if fence.is_none() => {
                changed |= link_line(line, &mut out);
                continue;
            }
            _ => {}
        }
        out.push_str(line);
    }
    changed.then_some(out)
}

fn link_line(line: &str, out: &mut String) -> bool {
    let mut changed = false;
    let mut rest = line;
    while !rest.is_empty() {
        let c = rest.chars().next().unwrap_or(' ');
        // Inline code: link the whole span when it is a path.
        if c == '`' {
            let ticks = rest.len() - rest.trim_start_matches('`').len();
            let body = &rest[ticks..];
            if let Some(end) = body.find(&rest[..ticks]) {
                let inner = &body[..end];
                match href_for(inner.trim()) {
                    Some(href) => {
                        push_link(out, inner.trim(), &href);
                        changed = true;
                    }
                    None => out.push_str(&rest[..ticks * 2 + end]),
                }
                rest = &body[end + ticks..];
                continue;
            }
            out.push_str(&rest[..ticks]);
            rest = body;
            continue;
        }
        // An existing link `[..](..)` or autolink `<..>` stays as written.
        if c == '[' || c == '<' {
            let close = if c == '[' { "](" } else { ">" };
            if let Some(i) = rest.find(close) {
                let end = if c == '[' {
                    rest[i..].find(')').map(|j| i + j + 1)
                } else {
                    Some(i + 1)
                };
                if let Some(end) = end {
                    out.push_str(&rest[..end]);
                    rest = &rest[end..];
                    continue;
                }
            }
        }
        if c.is_whitespace() || c == '[' || c == '<' {
            out.push(c);
            rest = &rest[c.len_utf8()..];
            continue;
        }
        // A plain word: strip the punctuation around it, link the path.
        let end = rest
            .find(|ch: char| ch.is_whitespace() || ch == '`' || ch == '<')
            .unwrap_or(rest.len());
        let word = &rest[..end];
        let lead = word.len() - word.trim_start_matches(['(', '"', '\'', '*', '_']).len();
        let core =
            word[lead..].trim_end_matches(['.', ',', ';', ':', '!', '?', ')', '"', '\'', '*', '_']);
        match href_for(core) {
            Some(href) => {
                out.push_str(&word[..lead]);
                push_link(out, core, &href);
                out.push_str(&word[lead + core.len()..]);
                changed = true;
            }
            None => out.push_str(word),
        }
        rest = &rest[end..];
    }
    changed
}

/// The link target for a path an agent wrote, if it names a document.
fn href_for(path: &str) -> Option<String> {
    if path.is_empty() || path.contains("://") && !path.starts_with("file://") {
        return None;
    }
    let path = path.strip_prefix("file://").unwrap_or(path);
    if !path.contains('/') || path.contains(['\n', '[', ']', '*']) {
        return None;
    }
    let ext = Path::new(path).extension()?.to_str()?.to_ascii_lowercase();
    if !EXTENSIONS.contains(&ext.as_str()) {
        return None;
    }
    let full = match path.strip_prefix("~/") {
        Some(rest) => home_dir()?.join(rest).to_string_lossy().into_owned(),
        None => path.to_string(),
    };
    // An agent on ZLO's own loop writes its paths below these.
    let theirs = full.starts_with("/workspace/") || full.starts_with("/project/");
    if full.starts_with('/') && !theirs && !path_is_file(&full) {
        return None;
    }
    Some(
        full.replace('%', "%25")
            .replace(' ', "%20")
            .replace('(', "%28")
            .replace(')', "%29")
            .replace('<', "%3C")
            .replace('>', "%3E"),
    )
}

fn push_link(out: &mut String, path: &str, href: &str) {
    let name = path.rsplit('/').next().unwrap_or(path);
    out.push('[');
    for ch in name.chars() {
        if matches!(ch, '[' | ']' | '*' | '_' | '\\' | '`') {
            out.push('\\');
        }
        out.push(ch);
    }
    out.push_str("](");
    out.push_str(href);
    out.push(')');
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::time::{Duration, Instant};

    use super::{PathCache, link_paths, rewrite};

    #[test]
    fn paths_become_links() {
        assert_eq!(
            rewrite("Saved to `/workspace/out/My deck.pptx`.").as_deref(),
            Some("Saved to [My deck.pptx](/workspace/out/My%20deck.pptx).")
        );
        assert_eq!(
            rewrite("See (/workspace/ten_words.pdf), done").as_deref(),
            Some("See ([ten\\_words.pdf](/workspace/ten_words.pdf)), done")
        );
        assert_eq!(
            rewrite("In `/project/docs/plan.md`.").as_deref(),
            Some("In [plan.md](/project/docs/plan.md).")
        );
        // Existing links, code fences, missing local files and code stay.
        assert_eq!(rewrite("[a](/workspace/a.pdf)"), None);
        assert_eq!(rewrite("```\n/workspace/a.pdf\n```\n"), None);
        assert_eq!(rewrite("`/nope/missing.pdf`"), None);
        assert_eq!(rewrite("edit `src/main.rs` and https://x.io/a.pdf"), None);
    }

    #[test]
    fn per_path_cache_reuses_result_within_ttl_and_refreshes_after_ttl() {
        let mut cache = PathCache::default();
        let probes = Cell::new(0usize);
        let t0 = Instant::now();
        let ttl = Duration::from_secs(5);

        let first = cache.is_file_with("/tmp/report.pdf", t0, ttl, 16, |_| {
            probes.set(probes.get() + 1);
            false
        });
        assert!(!first);
        assert_eq!(probes.get(), 1);

        // Same path queried again within TTL does not re-stat.
        let second = cache.is_file_with(
            "/tmp/report.pdf",
            t0 + Duration::from_secs(2),
            ttl,
            16,
            |_| {
                probes.set(probes.get() + 1);
                true
            },
        );
        assert!(!second);
        assert_eq!(probes.get(), 1);

        // After TTL expires, probe runs again and picks up the new file.
        let third = cache.is_file_with(
            "/tmp/report.pdf",
            t0 + Duration::from_secs(6),
            ttl,
            16,
            |_| {
                probes.set(probes.get() + 1);
                true
            },
        );
        assert!(third);
        assert_eq!(probes.get(), 2);
    }

    #[test]
    fn per_path_cache_evicts_least_recently_used_without_clearing_hot_entries() {
        let mut cache = PathCache::default();
        let t0 = Instant::now();
        let ttl = Duration::from_secs(60);

        for i in 0..4 {
            let p = format!("/tmp/file-{i}.pdf");
            assert!(cache.is_file_with(&p, t0, ttl, 4, |_| true));
        }
        // Touch file-0 so file-1 becomes the oldest.
        assert!(cache.is_file_with("/tmp/file-0.pdf", t0, ttl, 4, |_| false));
        // Inserting a 5th entry evicts the LRU entry (file-1) while keeping hot file-0.
        assert!(cache.is_file_with("/tmp/file-4.pdf", t0, ttl, 4, |_| true));

        let probes = Cell::new(0usize);
        assert!(cache.is_file_with("/tmp/file-0.pdf", t0, ttl, 4, |_| {
            probes.set(probes.get() + 1);
            false
        }));
        assert_eq!(probes.get(), 0, "hot entry must survive bounded eviction");
        assert!(cache.entries.len() <= 4);
    }

    #[test]
    fn growing_prefixes_link_existing_local_file_without_thrashing() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("summary.pdf");
        std::fs::write(&file, b"%PDF").unwrap();
        let path_str = file.to_string_lossy();
        let prefix = format!("See `{path_str}`");
        let longer = format!("See `{path_str}` for details");
        assert!(link_paths(&prefix).contains("[summary.pdf]("));
        assert!(link_paths(&longer).contains("[summary.pdf]("));
    }
}
