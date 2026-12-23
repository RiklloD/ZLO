# Archive

Code ZLO no longer builds, installs, tests or updates, kept to look things up. `zlo update` never rebuilds for a
change in here (`NEVER_BUILT` in `crates/app/ironclaw_cli/src/commands/update/git.rs`).

| Folder | What it was | Replaced by |
|---|---|---|
| `ironclaw_rune/` | the desktop app in Rust with Rune, until December 2026 | `tools/ironclaw_blood/` |

`ironclaw_rune` lies as deep in the tree as it did in `tools/`, so its links to `crates/` still hold and
`archive/ironclaw_rune/install-linux.sh` (Linux) or `bundle.sh` (macOS) builds and installs it over the present app,
should that ever be needed. The last commit at which it was the official app is `7c5f9287b`. Paths written in its own
files still say `tools/ironclaw_rune`.
