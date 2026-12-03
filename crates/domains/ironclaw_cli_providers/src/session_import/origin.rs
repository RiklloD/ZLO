//! Which app a session ran in ([`ImportedApp`]), from the top of its file:
//! Claude Code writes `entrypoint` on every line (`cli`, `claude-desktop`,
//! `claude-vscode`, `sdk-ts`, `t3-code`, ...), Codex writes `originator` in
//! the first line's `session_meta` (`codex_cli_rs`, `codex_vscode`,
//! `Codex Desktop`, `T3 Code`, ...). A session that ran under T3 Code's own
//! folder (`~/.t3/`, its worktrees and scratch folders) is T3 Code's even
//! when the file names only the SDK (older T3 Code builds said `sdk-ts`).

use std::path::Path;

use ironclaw_product_contracts::session_import::ImportedApp;
use serde_json::Value;

use super::lines::Lines;
use super::{CODEX, Candidate, ImportError, SessionImporter};

/// Bytes read from the top of a file, and lines looked at.
const HEAD_BYTES: u64 = 256 * 1024;
const HEAD_LINES: usize = 64;
/// Longer lines (an inlined image) are skipped, not buffered.
const MAX_LINE: usize = 64 * 1024;

impl SessionImporter {
    /// The app the candidate's session ran in.
    pub(super) async fn origin(
        &self,
        source: &str,
        c: &Candidate,
    ) -> Result<ImportedApp, ImportError> {
        let file = self.open(c).await?;
        let mut lines = Lines::from_file(file, 0, c.file.size.min(HEAD_BYTES), MAX_LINE).await?;
        let mut name = None;
        let mut cwd = None;
        for _ in 0..HEAD_LINES {
            let Some(line) = lines.next_line().await? else {
                break;
            };
            let Ok(v) = serde_json::from_slice::<Value>(&line) else {
                continue; // silent-ok: a torn or foreign line names no app
            };
            let (n, d) = if source == CODEX {
                let meta = &v["payload"];
                (&meta["originator"], &meta["cwd"])
            } else {
                (&v["entrypoint"], &v["cwd"])
            };
            if name.is_none() {
                name = n.as_str().map(str::to_string);
            }
            if cwd.is_none() {
                cwd = d.as_str().map(str::to_string);
            }
            if name.is_some() && cwd.is_some() {
                break;
            }
        }
        Ok(classify(
            source,
            name.as_deref(),
            cwd.as_deref().map(Path::new),
            &self.paths.t3_home,
        ))
    }
}

/// The app from the name the file gives it and the folder it ran in.
pub(super) fn classify(
    source: &str,
    name: Option<&str>,
    cwd: Option<&Path>,
    t3_home: &Path,
) -> ImportedApp {
    let named = name.map_or(ImportedApp::Unknown, |n| {
        if source == CODEX {
            codex_app(n)
        } else {
            claude_app(n)
        }
    });
    match named {
        ImportedApp::Sdk | ImportedApp::Unknown if cwd.is_some_and(|d| d.starts_with(t3_home)) => {
            ImportedApp::T3Code
        }
        app => app,
    }
}

fn claude_app(entrypoint: &str) -> ImportedApp {
    match entrypoint.trim().to_ascii_lowercase().as_str() {
        "t3-code" | "t3code" | "t3_code" => ImportedApp::T3Code,
        "cli" => ImportedApp::Terminal,
        "claude-desktop" | "desktop" => ImportedApp::Desktop,
        e if e.contains("vscode") || e.contains("jetbrains") || e.contains("ide") => {
            ImportedApp::Editor
        }
        e if e.starts_with("sdk") => ImportedApp::Sdk,
        _ => ImportedApp::Unknown,
    }
}

fn codex_app(originator: &str) -> ImportedApp {
    let o = originator.trim().to_ascii_lowercase();
    if o.replace([' ', '-', '_'], "") == "t3code" {
        ImportedApp::T3Code
    } else if o.contains("vscode") || o.contains("cursor") || o.contains("jetbrains") {
        ImportedApp::Editor
    } else if o.contains("desktop") || o.contains("chatgpt") {
        ImportedApp::Desktop
    } else if o.contains("cli") || o.contains("tui") || o.contains("exec") {
        ImportedApp::Terminal
    } else if o.contains("sdk") {
        ImportedApp::Sdk
    } else {
        ImportedApp::Unknown
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::super::CLAUDE_CODE;
    use super::*;

    #[test]
    fn names_and_folders_pick_the_app() {
        let t3 = PathBuf::from("/home/me/.t3");
        let wt = Path::new("/home/me/.t3/worktrees/app/t3-1");
        let work = Path::new("/home/me/work/app");
        let claude = |n, d| classify(CLAUDE_CODE, n, d, &t3);
        let codex = |n, d| classify(CODEX, n, d, &t3);
        assert_eq!(claude(Some("t3-code"), Some(work)), ImportedApp::T3Code);
        assert_eq!(claude(Some("cli"), Some(work)), ImportedApp::Terminal);
        assert_eq!(claude(Some("cli"), Some(wt)), ImportedApp::Terminal);
        assert_eq!(claude(Some("claude-desktop"), None), ImportedApp::Desktop);
        assert_eq!(claude(Some("claude-vscode"), None), ImportedApp::Editor);
        assert_eq!(claude(Some("sdk-ts"), Some(work)), ImportedApp::Sdk);
        assert_eq!(claude(Some("sdk-ts"), Some(wt)), ImportedApp::T3Code);
        assert_eq!(claude(None, Some(wt)), ImportedApp::T3Code);
        assert_eq!(claude(None, None), ImportedApp::Unknown);
        assert_eq!(codex(Some("T3 Code"), Some(work)), ImportedApp::T3Code);
        assert_eq!(codex(Some("codex_cli_rs"), None), ImportedApp::Terminal);
        assert_eq!(codex(Some("codex_vscode"), None), ImportedApp::Editor);
        assert_eq!(codex(Some("Codex Desktop"), None), ImportedApp::Desktop);
        assert_eq!(codex(Some("something-new"), None), ImportedApp::Unknown);
        assert_eq!(codex(Some("something-new"), Some(wt)), ImportedApp::T3Code);
    }
}
