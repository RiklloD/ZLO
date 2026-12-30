//! Why agy died in the middle of a turn, when its own log says the disk was
//! full (t3code 901ad8c0c9): agy aborts once it cannot save the
//! conversation, and the turn would only say the connection closed.

use std::path::Path;

use ironclaw_orchestrator::runtime::{TurnEndStatus, TurnOutcome};
use tokio::io::{AsyncReadExt, AsyncSeekExt};

use super::fold;
use super::launch::APP_DATA_DIR;
use super::paths::{self, Kind};
use crate::rpc::RpcError;

/// How much of the log's end is read, and how much of it before the abort
/// counts (a stack dump follows it).
const TAIL_BYTES: u64 = 256 * 1024;
const LAST_LINES: usize = 40;

/// `outcome`, naming the full disk when it is a lost connection and the log
/// of agent `pid` (`acp-server-<time>-<pid>.log`) ends on one.
pub(super) async fn explained(profile: &Path, pid: i32, outcome: TurnOutcome) -> TurnOutcome {
    let lost = outcome.status == TurnEndStatus::Failed
        && outcome.error == fold::failed(&RpcError::Closed).error;
    if !lost || !log_says_full(profile, pid).await {
        return outcome;
    }
    TurnOutcome {
        error: Some(
            "antigravity could not save the turn because the disk is full; free some space, \
             then send the message again"
                .into(),
        ),
        ..outcome
    }
}

async fn log_says_full(profile: &Path, pid: i32) -> bool {
    let read = async {
        let logs = paths::managed(profile, &[APP_DATA_DIR, "log"], Kind::Dir)
            .await?
            .found()?;
        let mut entries = tokio::fs::read_dir(logs).await.ok()?; // silent-ok: no log explains nothing
        let ending = format!("-{pid}.log");
        let mut newest: Option<String> = None;
        while let Ok(Some(entry)) = entries.next_entry().await {
            let name = entry.file_name().to_string_lossy().into_owned();
            // The time leads the name: the last of a reused pid's is ours.
            if name.ends_with(&ending) && newest.as_ref().is_none_or(|n| *n < name) {
                newest = Some(name);
            }
        }
        let path = paths::managed(profile, &[APP_DATA_DIR, "log", &newest?], Kind::File)
            .await?
            .found()?;
        let mut file = tokio::fs::File::open(path).await.ok()?; // silent-ok: as above
        let size = file.metadata().await.ok()?.len(); // silent-ok: as above
        let start = std::io::SeekFrom::Start(size.saturating_sub(TAIL_BYTES));
        file.seek(start).await.ok()?; // silent-ok: as above
        let mut bytes = Vec::new();
        file.take(TAIL_BYTES).read_to_end(&mut bytes).await.ok()?; // silent-ok: as above
        Some(ends_on_full_disk(&String::from_utf8_lossy(&bytes)))
    };
    read.await.unwrap_or(false)
}

/// An error or warning line near the end (before a crash's stack dump) that
/// names a full disk or database.
fn ends_on_full_disk(log: &str) -> bool {
    let before = log
        .rsplit_once("\nSIGABRT: abort")
        .map_or(log, |(before, _)| before);
    before.lines().rev().take(LAST_LINES).any(|line| {
        line.starts_with(['E', 'W'])
            && [": no space left on device", ": database or disk is full"]
                .iter()
                .any(|why| line.trim_end().ends_with(why))
    })
}
