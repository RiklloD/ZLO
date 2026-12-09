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

/// Bytes read from the top of a file at most, and lines looked at. Codex
/// writes its metadata on the first line, which can be long (it carries
/// the instructions); Claude Code names the app on every line.
const HEAD_BYTES: u64 = 4 * 1024 * 1024;
const HEAD_LINES: usize = 64;

impl SessionImporter {
    /// The app the candidate's session ran in, and the bytes read to tell.
    /// New imports take it from their own scan; this is for sessions
    /// imported before the app was recorded.
    pub(super) async fn origin(
        &self,
        source: &str,
        c: &Candidate,
    ) -> Result<(ImportedApp, u64), ImportError> {
        if source == super::ANTIGRAVITY {
            let cwd = self.antigravity_cwd(c).await?;
            return Ok((self.antigravity_app(cwd.as_deref()), 0));
        }
        let file = self.open(c).await?;
        let limit = c.file.size.min(HEAD_BYTES);
        let mut lines = Lines::from_file(file, 0, limit, HEAD_BYTES as usize).await?;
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
                match codex_meta(&v) {
                    Some(meta) => (&meta["originator"], &meta["cwd"]),
                    None => continue,
                }
            } else {
                (&v["entrypoint"], &v["cwd"])
            };
            if name.is_none() {
                name = n.as_str().filter(|n| !n.is_empty()).map(str::to_string);
            }
            if cwd.is_none() {
                cwd = d.as_str().filter(|d| !d.is_empty()).map(str::to_string);
            }
            if name.is_some() && cwd.is_some() {
                break;
            }
        }
        let app = classify(
            source,
            name.as_deref(),
            cwd.as_deref().map(Path::new),
            &self.paths.t3_home,
        );
        Ok((app, lines.end()))
    }
}

/// A Codex rollout's metadata line, in either layout the importer reads:
/// `session_meta` with a payload, or the older bare first line.
fn codex_meta(v: &Value) -> Option<&Value> {
    match v.get("type").and_then(Value::as_str) {
        Some("session_meta") => Some(&v["payload"]),
        None if v.get("id").is_some() && v.get("record_type").is_none() => Some(v),
        _ => None,
    }
}

/// The app from the name the file gives it and the folder it ran in. The
/// folder decides only when the file names no app or only the SDK.
pub(super) fn classify(
    source: &str,
    name: Option<&str>,
    cwd: Option<&Path>,
    t3_home: &Path,
) -> ImportedApp {
    let named = name.map(|n| {
        if source == CODEX {
            codex_app(n)
        } else {
            claude_app(n)
        }
    });
    match named {
        None | Some(ImportedApp::Sdk) if cwd.is_some_and(|d| d.starts_with(t3_home)) => {
            ImportedApp::T3Code
        }
        Some(app) => app,
        None => ImportedApp::Unknown,
    }
}

fn claude_app(entrypoint: &str) -> ImportedApp {
    match entrypoint.trim().to_ascii_lowercase().as_str() {
        "t3-code" | "t3code" | "t3_code" => ImportedApp::T3Code,
        "cli" => ImportedApp::Terminal,
        "claude-desktop" => ImportedApp::Desktop,
        "claude-vscode" | "claude-jetbrains" => ImportedApp::Editor,
        e if e == "sdk" || e.starts_with("sdk-") => ImportedApp::Sdk,
        _ => ImportedApp::Unknown,
    }
}

fn codex_app(originator: &str) -> ImportedApp {
    let o = originator
        .trim()
        .to_ascii_lowercase()
        .replace([' ', '-'], "_");
    match o.as_str() {
        "t3_code" | "t3code" => ImportedApp::T3Code,
        "codex_cli_rs" | "codex_exec" | "codex_tui" => ImportedApp::Terminal,
        "codex_desktop" | "codex_app" | "chatgpt_desktop" => ImportedApp::Desktop,
        "codex_vscode" | "codex_jetbrains" => ImportedApp::Editor,
        o if o.starts_with("codex_sdk") => ImportedApp::Sdk,
        _ => ImportedApp::Unknown,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn codex_metadata_reads_in_both_layouts() {
        let current =
            serde_json::json!({"type": "session_meta", "payload": {"originator": "T3 Code"}});
        let bare = serde_json::json!({"id": "x", "originator": "T3 Code", "cwd": "/w"});
        let item = serde_json::json!({"type": "response_item", "payload": {}});
        assert_eq!(codex_meta(&current).unwrap()["originator"], "T3 Code");
        assert_eq!(codex_meta(&bare).unwrap()["originator"], "T3 Code");
        assert!(codex_meta(&item).is_none());
    }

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
        assert_eq!(
            claude(Some("sdk-sidecar"), None),
            ImportedApp::Sdk,
            "no substring match"
        );
        assert_eq!(
            claude(Some("ironclaw"), Some(wt)),
            ImportedApp::Unknown,
            "a named app wins"
        );
        assert_eq!(claude(Some("sdk-ts"), Some(work)), ImportedApp::Sdk);
        assert_eq!(claude(Some("sdk-ts"), Some(wt)), ImportedApp::T3Code);
        assert_eq!(claude(None, Some(wt)), ImportedApp::T3Code);
        assert_eq!(claude(None, None), ImportedApp::Unknown);
        assert_eq!(codex(Some("T3 Code"), Some(work)), ImportedApp::T3Code);
        assert_eq!(codex(Some("codex_cli_rs"), None), ImportedApp::Terminal);
        assert_eq!(codex(Some("codex_vscode"), None), ImportedApp::Editor);
        assert_eq!(codex(Some("Codex Desktop"), None), ImportedApp::Desktop);
        assert_eq!(codex(Some("something-new"), None), ImportedApp::Unknown);
        assert_eq!(codex(Some("something-new"), Some(wt)), ImportedApp::Unknown);
        assert_eq!(codex(None, Some(wt)), ImportedApp::T3Code);
    }
}
