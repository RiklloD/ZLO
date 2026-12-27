//! Fixtures several test files of this crate share.
#![allow(dead_code)] // each test binary uses its own subset

use super::ratchet_support::{nested_workspace_roots, owning_crate_name, workspace_root};
use serde_json::Value;
use std::path::Path;
use std::process::Command;
use std::sync::OnceLock;

/// Sanity floor for the production walk. Far below the real count (~1300) — it
/// is not a ratchet and is never expected to bind. It exists because this gate
/// used to resolve its scan root as `CARGO_MANIFEST_DIR.parent()`, i.e. one
/// level up, which under a family move lands on `crates/<family>` — a directory
/// that *exists*. The walk then quietly covered one family instead of the
/// workspace and the gate still passed: measured at 45 files instead of 1309 on
/// a partially-moved tree, with no error. A security gate that can pass having
/// scanned a fraction of the tree is the defect (CHECKLIST WS0, #6963).
pub(crate) const MIN_SCANNED_FILES: usize = 500;

pub(crate) fn cargo_metadata() -> Value {
    let manifest_path = workspace_root().join("Cargo.toml");
    let output = Command::new("cargo")
        .args([
            "metadata",
            "--format-version",
            "1",
            "--no-deps",
            "--manifest-path",
        ])
        .arg(&manifest_path)
        .output()
        .unwrap_or_else(|error| panic!("failed to run cargo metadata: {error}"));
    assert!(
        output.status.success(),
        "cargo metadata failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("cargo metadata output must be JSON")
}

/// Every `pub use` statement that names one of `names` *and* resolves outside
/// the current crate — i.e. names an `ironclaw_*` crate explicitly. An
/// intra-crate `pub use self::state::InstallationState` is module plumbing and
/// legal inside the owner; `pub use ironclaw_host_api::state::InstallationState`
/// from another crate is a second import path and is not.
pub(crate) fn cross_crate_re_exports(source: &str, names: &[&str]) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let mut statement = String::new();
    let mut statement_line = 0usize;
    for (index, raw) in source.lines().enumerate() {
        let line = raw.split("//").next().unwrap_or("").trim();
        if statement.is_empty() {
            if !line.starts_with("pub use ") {
                continue;
            }
            statement_line = index + 1;
        }
        statement.push(' ');
        statement.push_str(line);
        if !line.ends_with(';') {
            continue;
        }
        let finished = std::mem::take(&mut statement);
        if finished.contains("ironclaw_") {
            for name in names {
                if finished
                    .split(|ch: char| !ch.is_alphanumeric() && ch != '_')
                    .any(|token| token == *name)
                {
                    out.push((statement_line, (*name).to_string()));
                }
            }
        }
    }
    out
}

pub(crate) fn is_sanctioned(sanctioned: Option<&'static [&'static str]>, term: &str) -> bool {
    match sanctioned {
        None => false,
        Some([]) => true,
        Some(terms) => terms.contains(&term),
    }
}

/// The crate directory owning `path`, resolved through the crate inventory;
/// `None` for a file that no crate of THIS workspace owns.
///
/// Deliberately NOT "the first path component under `crates/`": that idiom
/// answers the FAMILY name once a crate sits in `crates/<family>/...`
/// (PROPOSAL section 5), so every ownership verdict below would compare a
/// type's owner against a directory name and silently attribute it to the
/// wrong crate. `owning_crate_name` is outermost-wins over the real inventory
/// (CHECKLIST WS10).
///
/// The only files legitimately owned by nothing are the ones inside a
/// directory that roots a SEPARATE workspace (the `wasm-src/` guest
/// components). This workspace never builds them, so they were never in scope
/// — the flat first-component idiom simply gave them a name that matched no
/// owner rule. Anything else under `crates/` with no owner means the walk left
/// the tree, and fails rather than being skipped.
pub(crate) fn owning_crate(root: &Path, path: &Path) -> Option<String> {
    let name = owning_crate_name(root, path);
    if !name.is_empty() {
        return Some(name);
    }
    let relative = path
        .strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/");
    assert!(
        nested_workspace_roots(root)
            .iter()
            .any(|guest| relative.starts_with(&format!("{guest}/"))),
        "{relative} sits under crates/ but is owned by no crate and by no nested workspace          root — the ownership walk left the tree (CHECKLIST WS10)"
    );
    None
}

pub(crate) fn read_failure(path: &Path, error: std::io::Error) -> String {
    format!(
        "failed to read {} — an unreadable path must fail this gate, not vanish from the \
         scan: {error}",
        path.display()
    )
}

pub(crate) fn render(path: &Path, root: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .display()
        .to_string()
}

/// Workspace package metadata, resolved once per test binary.
///
/// The move-order proof (CHECKLIST WS2's last row) turns on this: every path
/// this gate reads is derived from `cargo metadata`'s `manifest_path`, never
/// assembled as `crates/<name>`. WS7 moves these crates into family
/// directories, and a literal path would then resolve to nothing — which for
/// a scan means walking an empty tree, and for a manifest guard means an
/// `exists()` check that quietly stops guarding. Resolved through cargo, a
/// crate that is not a workspace member is a **panic**, and one that moved is
/// simply followed.
pub(crate) fn workspace_metadata() -> &'static Value {
    static METADATA: OnceLock<Value> = OnceLock::new();
    METADATA.get_or_init(|| {
        let manifest_path = workspace_root().join("Cargo.toml");
        let output = Command::new("cargo")
            .args([
                "metadata",
                "--format-version",
                "1",
                "--no-deps",
                "--manifest-path",
            ])
            .arg(&manifest_path)
            .output()
            .unwrap_or_else(|error| panic!("failed to run cargo metadata: {error}"));
        assert!(
            output.status.success(),
            "cargo metadata failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).expect("cargo metadata output must be JSON")
    })
}
