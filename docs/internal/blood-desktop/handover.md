# Handover

For whoever takes the Blood app over from here. State of 2026-12-23. Nothing was cut over: the Rune app is what is
installed, what starts and what ships. Nothing was pushed to GitHub.

## Revisions

| What | Commit |
|---|---|
| The Rune app and engine this is measured against: the last commit of the redesign, nothing uncommitted beside it | `7c5f9287b` |
| The Blood app | the tip of `blood-desktop`, which contains `7c5f9287b` unchanged |
| Blood | 0.0.19, `2d107f137191b2c89b36998034017627a48fbf34`, with `tools/ironclaw_blood/patches/` over its `ui` |

`git diff 7c5f9287b blood-desktop --stat -- . ':!tools/ironclaw_blood' ':!docs/internal/blood-desktop'` is empty: engine,
web interface and Rune app are byte for byte what they were.

## What it is

All of the new interface, as decided on 2026-12-22: Mission Control and what is reached from it. Not Classic. Which
features, where they live in both apps and how each was checked: [feature-inventory.md](feature-inventory.md).
What is missing or different: [known-gaps.md](known-gaps.md).

After the port was handed over, five readers compared how the two apps *behave*, file by file, and found about 95 differences the
pictures had not shown. They are listed with their places in both sources in [parity-audit.md](parity-audit.md); all are
mended or kept on purpose. Since then the app also has things the Rune app never had: [beyond-rune.md](beyond-rune.md).

## Try it

Beside the Rune app, under a name of its own, "ZLO (Blood)". It uses the same token, talks to the engine that is
running and shares the Rune app's preferences: a change made in one is there in the other. A save touches only the keys
that changed and keeps every key it does not know.

```sh
cd tools/ironclaw_blood
./bootstrap.sh --install      # once
./install-linux.sh            # or ./bundle.sh on a Mac
./install-linux.sh --remove   # takes away only what it installed
```

With data of its own, away from the real profile: `ZLO_HOME=/some/empty/folder build/zlo`.

On a Mac `bundle.sh` builds the engine of the same commit into the app, or takes `ZLO_BACKEND=/path/to/zlo`.
On Linux the app brings no engine and uses the installed one.

## Last checks, 2026-12-23

**macOS was checked again after the parity work and under the official names** on 2026-12-24: [macos.md](inventory/macos.md). What
had changed there since the last look compiled and passed as it was.

| | Linux, after the parity work | macOS, after it (2026-12-24) |
|---|---|---|
| `./check.sh`, whole | exit 0: client 430, app 1170, kit 43, speech 6, TLS cases, TLS stress, lint | exit 0: client 430, app 1173, kit 44, speech 6, with the keychain and window code |
| Pictures against the Rune app | 284 of 284, mean 0.047 | 284 of 285, mean 0.048 |
| In a real window | on Wayland (`dev/waydesk`): 100 % and 125 %, the scale changed while open, tiled, full screen, maximised, moved, the hands, the corners in both themes, the day, the quiet | behind the lock screen: its frame, its lights, 20 ms of processor time in 4 s at rest |
| Live | on an engine built from the reference, with a scripted model: the garden, Nova asked and answered, a result, settings; after the parity work Nova, the day and the quiet once more | engine 15 of 15, first day 10 of 10, Nova, a thread with a tool, Stop, a second computer paired and worked on, all on the engine of the same commit |
| Installing | installed, started and removed in a throwaway home | `dev/bundle-check` 23 of 23: signed as the installed app is, installed over older and running apps between throwaway folders; `dev/takeover-check` 4 of 4 |

## What a person has to look at

1. On a Mac: [mac-by-hand.md](mac-by-hand.md), ten minutes. Microphone, folder panel, notifications, a SnapShot, the
   see-through window, full screen and VoiceOver were never tried by anyone.
2. A day of real work on Linux beside the Rune app.

## The cutover, when it is wanted

It is not prepared as a switch on purpose. It would take: the installer's name and icon, "Open at login", the updater's
download (`app/updates/`) and the release workflow. Until then going back means starting the Rune app again; there is
nothing to convert either way.

## Found in the Rune app on the way

Three bugs, not touched there: the last section but one of [known-gaps.md](known-gaps.md).
