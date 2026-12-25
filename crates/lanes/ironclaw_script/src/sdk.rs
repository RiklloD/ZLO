//! The `zlo` SDK in Blood, embedded: what every script is compiled with, and
//! the guide an agent reads before it writes one.

use std::sync::OnceLock;

use sha2::{Digest, Sha256};

/// One file of the workspace a script is compiled in.
pub(crate) struct SdkFile {
    /// Relative to the workspace, with `/`.
    pub(crate) path: &'static str,
    pub(crate) text: &'static str,
}

const fn file(path: &'static str, text: &'static str) -> SdkFile {
    SdkFile { path, text }
}

/// Everything but the script itself, which goes to [`SCRIPT_PATH`].
pub(crate) const FILES: &[SdkFile] = &[
    file("workspace.blood", include_str!("../sdk/workspace.blood")),
    file(
        "zlo/package.blood",
        include_str!("../sdk/zlo/package.blood"),
    ),
    file("zlo/host.blood", include_str!("../sdk/zlo/host.blood")),
    file("zlo/json.blood", include_str!("../sdk/zlo/json.blood")),
    file("zlo/api.blood", include_str!("../sdk/zlo/api.blood")),
    file("zlo/batch.blood", include_str!("../sdk/zlo/batch.blood")),
    file(
        "script/package.blood",
        include_str!("../sdk/script/package.blood"),
    ),
    file(
        "runner/package.blood",
        include_str!("../sdk/runner/package.blood"),
    ),
    file(
        "runner/main.blood",
        include_str!("../sdk/runner/main.blood"),
    ),
];

/// Where the program goes.
pub(crate) const SCRIPT_PATH: &str = "script/script.blood";
/// A program that does nothing: compiled ahead of the first real one.
pub(crate) const PLACEHOLDER: &str = include_str!("../sdk/script/script.blood");
/// What stands before and after a script that is only a body.
pub(crate) const WRAP_HEAD: &str = include_str!("../sdk/wrap_head.txt");
pub(crate) const WRAP_TAIL: &str = include_str!("../sdk/wrap_tail.txt");
/// The program entry the runner package holds.
pub(crate) const ENTRY: &str = "runner.main";

const GUIDES: [(&str, &str); 6] = [
    ("overview", include_str!("../sdk/guide/overview.md")),
    ("api", include_str!("../sdk/guide/api.md")),
    ("json", include_str!("../sdk/guide/json.md")),
    ("language", include_str!("../sdk/guide/language.md")),
    ("examples", include_str!("../sdk/guide/examples.md")),
    ("automations", include_str!("../sdk/guide/automations.md")),
];

/// Changes whenever anything a program is compiled from does.
pub(crate) fn digest() -> &'static str {
    static DIGEST: OnceLock<String> = OnceLock::new();
    DIGEST.get_or_init(|| {
        let mut hash = Sha256::new();
        let wrappers = [("wrap_head", WRAP_HEAD), ("wrap_tail", WRAP_TAIL)];
        for (path, text) in FILES
            .iter()
            .map(|file| (file.path, file.text))
            .chain(wrappers)
        {
            for part in [path, text] {
                hash.update((part.len() as u64).to_le_bytes());
                hash.update(part.as_bytes());
            }
        }
        hex::encode(hash.finalize())
    })
}

pub(crate) fn guide(topic: Option<&str>) -> Result<&'static str, String> {
    let wanted = topic.map_or("overview", str::trim);
    GUIDES
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(wanted))
        .map(|(_, text)| *text)
        .ok_or_else(|| {
            let topics: Vec<&str> = GUIDES.iter().map(|(name, _)| *name).collect();
            format!(
                "no guide topic `{wanted}`; there are: {}",
                topics.join(", ")
            )
        })
}
