//! What a mention may cost and name, whichever system reads the disk.

use std::time::{Duration, Instant};

/// Roots one message may grant.
pub(super) const MAX_ROOTS: usize = 8;

/// Folders a listing never enters.
pub(super) const HEAVY_DIRS: [&str; 6] =
    ["node_modules", "target", ".git", "dist", "build", ".venv"];

/// What kind of object a mention expects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Want {
    File,
    Dir,
}

/// Bounds of one folder listing.
#[derive(Debug, Clone, Copy)]
pub(super) struct Limits {
    /// Folder levels entered below the listed one.
    pub(super) depth: usize,
    /// Directory entries read in all, listed or not.
    pub(super) max_visited: usize,
    /// Names returned.
    pub(super) max_files: usize,
    /// The walk stops here.
    pub(super) deadline: Instant,
}

impl Limits {
    pub(super) fn new(depth: usize, max_visited: usize, max_files: usize) -> Self {
        Self {
            depth,
            max_visited,
            max_files,
            deadline: Instant::now() + LIST_TIME,
        }
    }
}

/// What a listing found.
#[derive(Debug, Default)]
pub(super) struct Listing {
    /// Paths relative to the listed folder; folders end in `/` when the
    /// walk stopped at them.
    pub(super) files: Vec<String>,
    /// No bound cut the walk.
    pub(super) complete: bool,
    /// Most descriptors the walk held at once.
    #[cfg(unix)]
    pub(super) max_open: usize,
}

/// A listing stops after this long.
const LIST_TIME: Duration = Duration::from_secs(2);

/// A name the triage session writer makes (`ironclaw_cli`'s
/// `write_session`): an RFC 3339 millisecond UTC stamp with `:` and `.`
/// turned into `-`, then `-` and a v4 uuid as 32 lowercase hex digits
/// (`2026-11-24T09-30-05-000Z-0123…cdef`). Anything else under the sessions
/// folder was not written by it.
pub(super) fn is_session_name(name: &str) -> bool {
    const STAMP: &[u8] = b"dddd-dd-ddTdd-dd-dd-dddZ-";
    let bytes = name.as_bytes();
    if bytes.len() != STAMP.len() + 32 {
        return false;
    }
    let (stamp, id) = bytes.split_at(STAMP.len());
    stamp.iter().zip(STAMP).all(|(b, want)| match want {
        b'd' => b.is_ascii_digit(),
        _ => b == want,
    }) && id
        .iter()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b))
}
