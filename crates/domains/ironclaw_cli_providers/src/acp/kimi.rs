//! What Kimi Code hides behind a clean stop (T3 Code's `kimiAcp`): it
//! answers a failed turn with `end_turn` and no error, and only its own
//! session log says so. Read-only, from the log this prompt appended to.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncSeekExt};

/// Kimi writes the turn's end just after it answers the prompt.
const TRIES: usize = 20;
const PAUSE: Duration = Duration::from_millis(50);
/// Only the end of a long turn's log is read.
const MAX_READ: u64 = 4 * 1024 * 1024;

pub(super) struct TurnLog {
    sessions: PathBuf,
    session: String,
    file: Option<PathBuf>,
    from: u64,
}

impl TurnLog {
    /// Where the log ends now, before the prompt goes out. `None` for an id
    /// that is no plain name.
    pub(super) async fn mark(home: &Path, session: &str) -> Option<Self> {
        let plain = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
        if session.is_empty() || !session.chars().all(plain) {
            return None;
        }
        let sessions = home.join(".kimi-code").join("sessions");
        let file = find(&sessions, session).await;
        let from = match &file {
            Some(file) => tokio::fs::metadata(file).await.map_or(0, |m| m.len()),
            None => 0,
        };
        Some(Self {
            sessions,
            session: session.to_string(),
            file,
            from,
        })
    }

    /// The error a turn Kimi called done ended with, in Kimi's own words
    /// (its code first): to be classified, not shown.
    pub(super) async fn failure(&self) -> Option<String> {
        for _ in 0..TRIES {
            let file = match &self.file {
                Some(file) => Some(file.clone()),
                None => find(&self.sessions, &self.session).await,
            };
            if let Some(ended) = match file {
                Some(file) => ended(&file, self.from).await,
                None => None,
            } {
                let error = &ended["error"];
                let word = |key: &str| error[key].as_str().unwrap_or_default().to_string(); // silent-ok: an Option, not a Result
                return (ended["reason"] == "failed")
                    .then(|| format!("{} {}", word("code"), word("message")));
            }
            tokio::time::sleep(PAUSE).await;
        }
        tracing::debug!("acp: kimi's log has no end of this turn");
        None
    }
}

async fn find(sessions: &Path, session: &str) -> Option<PathBuf> {
    let mut workspaces = tokio::fs::read_dir(sessions).await.ok()?; // silent-ok: no sessions yet
    while let Ok(Some(workspace)) = workspaces.next_entry().await {
        let log = workspace
            .path()
            .join(session)
            .join("agents/main/wire.jsonl");
        if tokio::fs::metadata(&log).await.is_ok_and(|m| m.is_file()) {
            return Some(log);
        }
    }
    None
}

/// The last `turn.ended` of the main agent written after `from`.
async fn ended(log: &Path, from: u64) -> Option<Value> {
    let read = async {
        let mut file = tokio::fs::File::open(log).await?;
        let len = file.metadata().await?.len();
        let start = from.max(len.saturating_sub(MAX_READ));
        file.seek(std::io::SeekFrom::Start(start)).await?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).await?;
        Ok::<_, std::io::Error>(bytes)
    };
    let bytes = read
        .await
        .inspect_err(|error| tracing::debug!(%error, "acp: kimi's log not read"))
        .ok()?; // silent-ok: logged; the agent's own answer stands
    String::from_utf8_lossy(&bytes)
        .lines()
        .rev()
        .filter(|line| line.contains("\"turn.ended\""))
        .filter_map(|line| serde_json::from_str::<Value>(line).ok()) // silent-ok: a line still being written
        .find(|v| v["type"] == "turn.ended" && v["agentId"] == "main")
}
