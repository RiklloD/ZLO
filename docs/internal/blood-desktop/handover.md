# Handover

For whoever goes on with ZLO's desktop app. State of 2026-12-24.

The app in Rust with Rune was ZLO's desktop app until that day. Its person asked for the Blood app to take its place "as soon as
100 % parity is done", for the old one to be archived and its builds to be cleared away. This is how it was proven, what
changed hands, and the way back.

## Revisions

| What | Commit |
|---|---|
| The Rune app and engine this was measured against, and the last commit at which it was the official app | `7c5f9287b` |
| The Blood app | `main` since the commit "the Blood app is ZLO's desktop app; the Rune app is archived" |
| Blood | 0.0.23, `f3fc22cb0beab5bef698feaf274a7d472deb61af`, with `tools/ironclaw_blood/patches/` over its `ui` |

## What it is

All of the new interface, as decided on 2026-12-22: Mission Control and what is reached from it. Not Classic. Which
features, where they live in both apps and how each was checked: [feature-inventory.md](feature-inventory.md).
What is missing or different: [known-gaps.md](known-gaps.md). What is new and never was in the Rune app:
[beyond-rune.md](beyond-rune.md).

## How parity was proven

- 565 features, each either compared with the Rune app side by side or held by a test; none is left as only built.
- Five readers compared how the two apps behave, file by file ([parity-audit.md](parity-audit.md)); two more used every feature that
  had not been tried, live against an engine of the same commit.
- 284 pictures of the same scenes in both apps, mean difference 0.047 ([visual-parity.md](visual-parity.md)).
- 45 minutes of use without a pause, a conversation of 3,000 messages, engines killed and lines cut
  ([performance.md](performance.md)).
- All of it on Linux (Wayland and X11) and on macOS ([macos.md](inventory/macos.md)), and a build from nothing on Ubuntu 24.04.

## What changed hands

| | |
|---|---|
| Names | bundle id `com.numoh.desktop`, `ZLO.app`, `zlo.desktop`, the login item, the Keychain service `ZLO`, the socket and the log |
| Files of the person | `prefs.json`, `window.json`, `snapshots.json`, `folder-access.json`, `environments.json`, `device-tokens.json`, `drafts/` are read and written in the form they had. A save touches only the keys that changed and keeps every key it does not know |
| Installers | `bundle.sh` (with `install_app.sh`, `running.sh`) on macOS, `install-linux.sh` on Linux |
| Updates | `zlo update` builds and installs this app: `crates/app/ironclaw_cli/src/commands/update/job.rs` |
| CI | written, and waiting for its place: `tools/ironclaw_blood/ci/` |

Both of the person's computers went over that day, so the bridge for older updaters is gone too. A ZLO that is still the old
app cannot update itself: `bundle.sh` or `install-linux.sh` is run there once by hand
([updates.md](../../../tools/ironclaw_blood/docs/updates.md)).

## The way back

The Rune app left the repository on 2026-12-24. `git checkout 280ca12f8 -- archive/ironclaw_rune` brings its folder back into a
checkout; `archive/ironclaw_rune/install-linux.sh` (or `bundle.sh` on a Mac) then builds the old window and the present engine and
installs both over the app. Nothing has to be converted: both apps read the same files and the same engine. Then turn updates off (`zlo update
disable`), or the next one brings the Blood app back.

An engine never goes back over a newer database: `7c5f9287b` and everything after it use version 9 of the orchestrator's tables,
which engines before it refuse. Whoever wants an older engine needs the data folder as it was before.

## What only a person can look at

1. On a Mac: [mac-by-hand.md](mac-by-hand.md), ten minutes. Microphone, folder panel, notifications, a SnapShot, the
   see-through window, full screen and VoiceOver were never tried by anyone.
2. Real accounts, pressed once each: a provider's sign-in, Supermemory, Slack, Google; a real second computer over the tailnet.
3. Days of real work.
