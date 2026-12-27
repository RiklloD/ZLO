//! Paths as the agent's own folder has them. A coding agent names every file
//! by its whole path, which a display text withholds like any other: its rows
//! and approvals said "[redacted]" where the person has to know the file.
//! Inside the folder a turn works in, a path is told from there; of any other
//! only the file's own name is.

use std::path::Path;

use ironclaw_host_api::ids::ThreadId;
use ironclaw_safety::sanitize_display_text;

use super::CliBridge;

/// The folder a turn works in, by each name it goes by.
#[derive(Debug, Clone, Default)]
pub(super) struct Here(Vec<String>);

impl Here {
    pub(super) fn of(folder: &Path) -> Self {
        let named = Some(folder.to_path_buf());
        // Agents ask the system where they are, which knows no links.
        let real = ironclaw_host_os::file::real_path(folder).ok(); // silent-ok: a folder that is not there has one name
        let mut names: Vec<String> = Vec::new();
        for name in [named, real].into_iter().flatten() {
            let name = name.to_string_lossy();
            let name = name.trim_end_matches('/').to_string();
            // `/` itself is nobody's own folder.
            if name.len() > 1 && !names.contains(&name) {
                names.push(name);
            }
        }
        Self(names)
    }

    /// `text` with the paths inside the folder told from there.
    pub(super) fn told(&self, text: &str) -> String {
        let mut text = text.to_string();
        for folder in &self.0 {
            text = from_here(&text, folder);
        }
        text
    }

    /// The file at `path`, for display: from the folder, or `…/name` when it
    /// is outside.
    pub(super) fn file(&self, path: &str) -> String {
        let told = self.told(path);
        if !Path::new(&told).is_absolute() && !told.starts_with('~') {
            return sanitize_display_text(&told);
        }
        let name = told.trim_end_matches('/').rsplit('/').next();
        format!(
            "\u{2026}/{}",
            sanitize_display_text(name.unwrap_or_default())
        )
    }

    /// Whether `path` is known to lie outside.
    pub(super) fn is_left_by(&self, path: &str) -> bool {
        !self.0.is_empty() && self.file(path).starts_with('\u{2026}')
    }
}

fn from_here(text: &str, folder: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(folder) {
        let (before, found) = rest.split_at(at);
        let after = &found[folder.len()..];
        // Not the middle of a longer path, nor the start of a longer name.
        let begins = !before.ends_with(|c: char| c.is_alphanumeric() || "/._-~".contains(c));
        out.push_str(before);
        rest = match after.strip_prefix('/') {
            Some(inside) if begins && inside.starts_with(|c: char| !c.is_whitespace()) => inside,
            _ if begins
                && !after.starts_with(|c: char| c.is_alphanumeric() || "/._-".contains(c)) =>
            {
                out.push('.');
                after
            }
            _ => {
                out.push_str(folder);
                after
            }
        };
    }
    out.push_str(rest);
    out
}

impl CliBridge {
    /// The folder `run_id` works in, once its turn has started.
    pub fn turn_works_in(&self, thread: &ThreadId, run_id: &str, folder: &Path) {
        let here = Here::of(folder);
        if let Ok(mut live) = self.live.lock()
            && let Some(turn) = live.get_mut(thread).filter(|t| t.run_id == run_id)
        {
            turn.here = here;
        }
    }

    pub(super) fn here(&self, thread: &ThreadId, run_id: &str) -> Here {
        let live = self.live.lock().ok();
        let turn = live.as_ref().and_then(|live| live.get(thread));
        turn.filter(|t| t.run_id == run_id)
            .map(|t| t.here.clone())
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_is_told_from_the_folder_the_agent_works_in() {
        let here = Here::of(Path::new("/home/ana/garden/"));
        for (text, told) in [
            ("/home/ana/garden/src/water.py", "src/water.py"),
            (
                "rg litres /home/ana/garden/src && cd /home/ana/garden",
                "rg litres src && cd .",
            ),
            ("cat '/home/ana/garden/a b.md'", "cat 'a b.md'"),
            // Another folder that only starts the same.
            ("ls /home/ana/garden-old/x", "ls /home/ana/garden-old/x"),
            ("ls /mnt/home/ana/garden/x", "ls /mnt/home/ana/garden/x"),
        ] {
            assert_eq!(here.told(text), told);
        }
        assert_eq!(here.file("/home/ana/garden/src/water.py"), "src/water.py");
        assert_eq!(here.file("/etc/hosts"), "\u{2026}/hosts");
        assert!(here.is_left_by("/etc/hosts") && !here.is_left_by("src/a.rs"));
        // Unknown, or everything: nothing is said of where it is.
        for folder in [Here::default(), Here::of(Path::new("/"))] {
            assert_eq!(folder.file("/srv/garden/a.md"), "\u{2026}/a.md");
            assert!(!folder.is_left_by("/srv/garden/a.md"));
        }
    }
}
