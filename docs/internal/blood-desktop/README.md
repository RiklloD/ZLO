# ZLO's desktop app in Blood

`tools/ironclaw_blood/` is ZLO's native desktop app written in the
[Blood](https://github.com/anomalyco/blood) language with Blood's own native UI. It talks to the existing
Rust gateway over HTTP and server-sent events; the backend is unchanged and stays the only authority.

**State: handed over on 2026-12-23, not cut over.** Start with [handover.md](handover.md);
[migration-status.md](migration-status.md) says what works and [known-gaps.md](known-gaps.md) what does not. The Rune app (`tools/ironclaw_rune/`) remains the shipped
app, the reference for behaviour and look, and the way back. It is neither changed nor removed by this work.

## Scope

Decided by the user on 2026-12-22: **the Blood app contains only the new ZLO interface**, Mission Control and
everything reached from it: the garden, its left bar (the desk), its right pane (a thread's sheet, the
history, Nova), questions and approvals, all settings pages, the command menu, the first day's setup, several
computers, notifications and updates.

The older view of the Rune app, Classic, is not ported: the sidebar with the list of conversations, the chat
page, the panes beside a chat, the new-thread screen, and the switch between the two views. "Open full
thread", which left for Classic, widens the right pane to the whole conversation instead.

## Documents

| File | Holds |
|---|---|
| [handover.md](handover.md) | Where to start: revisions, how to try it, what a person still has to look at |
| [architecture.md](architecture.md) | How the app is built: packages, the loop, workers, areas |
| [migration-status.md](migration-status.md) | What is finished, tested and missing, area by area |
| [feature-inventory.md](feature-inventory.md) | Index of the feature tables in `inventory/` |
| [component-inventory.md](component-inventory.md) | The design system's parts and their Rune sources |
| [gateway-contracts.md](gateway-contracts.md) | Which gateway routes the client uses and how |
| [visual-parity.md](visual-parity.md) | How pictures are compared, and the results |
| [platform-matrix.md](platform-matrix.md) | What works on which system |
| [dependency-mapping.md](dependency-mapping.md) | Rust crates and what stands in their place |
| [security-review.md](security-review.md) | Secrets, transport, untrusted text, native code |
| [performance.md](performance.md) | Measurements |
| [testing.md](testing.md) | How to check a change |
| [known-gaps.md](known-gaps.md) | Everything known to be missing or different |
| [beyond-rune.md](beyond-rune.md) | What is new here and never was in the Rune app |

Working rules for the code are in `tools/ironclaw_blood/AGENTS.md`.

## Build and run

```sh
cd tools/ironclaw_blood
./bootstrap.sh --install     # once: the pinned Blood compiler, and wgpu-native on Linux (asks for sudo)
export PATH="$HOME/.local/blood:$PATH"
blood build zlo.main -o build/zlo && ./build/zlo
./check.sh                   # everything that must hold before a change is handed on
./install-linux.sh           # installs beside the Rune app, never over it; --remove takes it away again
```
