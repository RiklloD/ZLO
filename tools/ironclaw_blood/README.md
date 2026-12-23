# ZLO desktop app

ZLO's window, for macOS and Linux: Mission Control, Nova and everything reached from them. It is written in
[Blood](https://github.com/anomalyco/blood) and talks to the backend (the `zlo` binary built from `crates/`) over
authenticated HTTP. It is not part of the Cargo workspace.

| I want to | |
|---|---|
| build and install ZLO on a Mac | `sh tools/ironclaw_blood/bundle.sh` |
| the same on Linux | `sh tools/ironclaw_blood/install-linux.sh` |
| only the window, for a backend on another computer | either script with `--light` |
| work on the code | [AGENTS.md](AGENTS.md), then [how it is built](../../docs/internal/blood-desktop/README.md) |
| use other computers, keep them updated | [remote-computers.md](docs/remote-computers.md), [updates.md](docs/updates.md) |

Both scripts download what they need of the Blood toolchain, pinned and checked against its hash, into
`~/.local/blood-<version>/`. Nothing needs `sudo`; on Linux `install-linux.sh` first says which of the system's
packages are missing.

The app before this one was written in Rust with Rune. It lies in [`archive/ironclaw_rune`](../../archive/ironclaw_rune),
for reference; nothing builds or updates it.

## Linux

`install-linux.sh` builds the backend and the window and installs them for this user: `~/.local/share/zlo/app`, an
entry in the app menu, and `zlo-desktop` on the PATH. What differs from macOS:

| Feature | On Linux |
|---|---|
| Shortcuts | Ctrl where macOS uses ⌘ |
| Device tokens of paired computers | `~/.config/ZLO/device-tokens.json`, mode 0600 (no Keychain) |
| Open at login | `~/.config/autostart/zlo.desktop` |
| Browser tab, web pages in the window | open in the system's browser |
| Voice, SnapShots, computer use in your own apps | not available (macOS frameworks) |
| Window | drawn by the app to its edges, with its own three buttons; it reopens at the size it was left |

It runs on Wayland and X11 and needs a Vulkan driver.
