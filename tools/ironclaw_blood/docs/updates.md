# Keeping machines updated

ZLO is built from source, so updating a machine means pulling this repository and rebuilding. Every machine can do that itself, and ZLO can tell all of them to do it at once.

- [This Mac](#this-mac)
- [Turn on self-update for a machine](#turn-on-self-update-for-a-machine)
- [The everyday loop](#the-everyday-loop)
- [Update all machines from ZLO](#update-all-machines-from-zlo)
- [From a terminal](#from-a-terminal)
- [What an update refuses to do](#what-an-update-refuses-to-do)
- [Troubleshooting](#troubleshooting)

## This Mac

```sh
zlo update        # or: zlo upgrade
```

The installer turns self-update on for the source it downloads, so this works with no setup, and so does ZLO's **Update available**. Running the installer again also updates:

```sh
curl -fsSL https://raw.githubusercontent.com/RiklloD/ZLO/main/install.sh | sh
```

or, from your own checkout, `git pull && sh tools/ironclaw_blood/bundle.sh`. All three rebuild ZLO and its backend, reinstall the app, and reopen it.

`zlo` is `~/.zlo/bin/zlo`, a link the installer makes (and ZLO repairs when it opens after a move) to `~/Applications/ZLO.app/Contents/MacOS/zlo-backend`; if your terminal does not find it, open a new terminal or use that full path. For the app, `zlo update` hands off to the same background job as **Update available** (its log is `~/.zlo/update/update.log`), rebuilds the app where it is installed, and signs it ad-hoc again when it was signed that way.

## Turn on self-update for a machine

Each computer has its own update preference. Choose it in Settings on the computer you are using.

- **In ZLO:** Settings → General → Updates (or Settings → Computers). Click **Use prebuilt** on any computer to switch it to fast prebuilt GitHub Releases (with background auto-download), or **Turn on** / **Use source** to build from its local checkout.
- **In a terminal on that machine:** `zlo update enable --release` (prebuilt) or `zlo update enable` (from source).

The preference takes effect immediately. Changing it leaves the running app alone.

### When a prebuilt update is unavailable

With **Use prebuilt**, ZLO checks for a verified forward update and stages a ready download in the background. It never starts a fallback compile during a background check. **Restart to install** applies a staged build. Switching to **Use source** excludes prebuilt downloads and leaves automatic source builds off.

For the rolling release, ZLO can use a recorded local checkout of the same GitHub repository on `main` with the running commit in its history. While GitHub is building, wait or press **Build locally** on that computer. If publication fails, a platform is missing, or a download is unavailable, starting the update uses that checkout when eligible. It builds the fetched commit in a separate tree. The preference stays on prebuilt for the next check. Without an eligible checkout, retry when the release is available. A corrupt checksum, invalid manifest or untrusted redirect stops the update.

On macOS the updater checks both executables and their signing requirements before quitting. For an Apple Development installation it can sign the downloaded copy locally with the matching identity. If it cannot preserve the signing requirements, the existing app stays in place. A failed relaunch restores the previous bundle when the failed copy can be stopped. Linux keeps backup files during replacement and checks a supervised backend or service on restart. These checks cover startup, not later crashes or application data migrations.

To turn updates off again, click **Turn off** on that computer's row, or run `zlo update disable` there. The computer stops checking and is left out of updates. It remembers its checkout, so **Turn on** brings back the same one.

**Turn on** is only offered when it will work: the checkout ZLO was built from is still there, still holds the commit this build came from, belongs to you, and is on a branch with a remote. If not (ZLO came from a prebuilt binary, or the checkout moved or was replaced), it isn't offered. Clone the source there and name it:

```sh
zlo update enable --repo /home/you/src/zlo     # add --branch <name> to follow another branch
```

This writes the `[update]` section of `~/.zlo/config.toml`, which you can also edit by hand:

```toml
[update]
method = "source"              # "none" (the default) turns updates off
repo = "/home/you/src/zlo"     # absolute path to the checkout
# branch = "main"              # optional; defaults to the branch checked out
```

The checkout always comes from the machine itself. Nothing a client sends can change the command, path or branch an update uses: **Turn on** carries no path, and works only from the checkout the backend was built from.

## The everyday loop

1. Change the code and push it to the branch the machines follow.
2. Within ten minutes the update button at the bottom left of the sidebar reads **Get update**. Each backend checks its own source every ten minutes, and ZLO reads the answer once a minute. To see it at once, press the button (or **Check for updates** in Settings → General).
   A small notice says **Update available** only when ZLO is opened and an update for this computer already waits: once per opening, and never for one that comes out while ZLO runs. Its **Update** does what the button does. Opened offline, ZLO asks again for about five minutes and then stays quiet.
3. Click **Get update**. Each computer stages its update, either by downloading a prebuilt archive or by compiling locally. Nothing restarts and no thread is interrupted; the button reads **Downloading**.
4. When it reads **Update ready**, click it whenever it suits you. A dialog shows the range, which computers update and how many running threads will be interrupted. Nothing is installed until you press **Restart and install** there (Cancel or Escape leaves everything as it was). The computers then install, This Mac last, and ZLO reopens on the new version.

A machine only rebuilds when the new commits change something it runs:

| The commits touch | ZLO on a Mac | A backend on its own |
| --- | --- | --- |
| the backend (`crates/`) | rebuilds | rebuilds |
| the desktop app (`tools/ironclaw_blood/`) | rebuilds | nothing to do, keeps running |
| only docs, guidance files, CI or tests | nothing to do | nothing to do |

So an app-only change never restarts a remote backend or interrupts its chats, and its row stays **up to date**.

When nothing is waiting, the same button checks for updates. Settings → Computers always shows each computer's state.

## Update all machines from ZLO

**Settings → General → Updates** (Settings → Computers shows the same state under each computer):

- **Check for updates** asks every saved computer to fetch right now, instead of waiting for its next check. Each row shows **up to date**, **N commits behind**, or **Updates are off**.
- The main button there follows the update, the same two steps as the sidebar's button: **Download update**, then **Restart to install** (which opens the confirm dialog). The install runs the other computers in parallel, then This Mac last, because its update reinstalls and reopens ZLO. Each row shows the current step, then **Updated** or **Update failed:** with the reason.

While a machine rebuilds, its backend restarts and drops off for a while. ZLO keeps checking every few seconds, finds it again, and reads the result. It gives up only after 45 minutes with no answer and no sign of the job still running: a slow cold build that keeps reporting progress is followed to its end, and a computer whose protocol changed with the install is still found. On Linux, an install this window did not start (another computer's **Update all**, or `zlo update` in a terminal) shows **ZLO was updated · reopening in 5s** with **Reopen now** and **Later**, then reopens the window on the new build. The progress survives closing the window, but not quitting ZLO.

A computer reached only over SSH can be updated only while it's the computer in use, because its tunnel belongs to that connection.

## Update everything: every computer and its CLIs

When there is more to update than This Mac's own ZLO (another computer, or a coding-agent CLI on any computer), the sidebar's button reads **Update all**, and Settings → General shows the same button. Pressing it opens a dialog listing every computer: its ZLO step (changes to download, or a build already downloaded), the CLIs it updates (`Claude Code 2.1.344 → 2.1.346`), how many threads run there, and a folded list of what is skipped and why (updates off, unreachable, a CLI ZLO cannot update in one click). While the dialog is open, every computer looks up the newest CLI releases again. Nothing runs before **Update**.

A run, after t3code's update-everything:

1. On every computer at once, its CLIs update while ZLO's new build downloads there. A CLI is replaced only after the threads running on it finish: new turns on it wait in their queue, and the run shows **Waiting for N running threads**.
2. Each other computer installs its build as soon as its own CLIs and download are done (its backend restarts).
3. Once every other computer is done, the capsule counts down **Restart in 5s**. When one of them failed, nothing counts down: the capsule shows the failure with **Retry** (the failed computers, then This Mac) and **Restart** (This Mac anyway). **Later** keeps This Mac's download for the button's **Update ready**. Otherwise ZLO quits and reopens on the new build, and once it's back a toast says how the run went.

While it runs, the button is the run's capsule: **2 of 3 updated**, the slow computer's step after three minutes, **Studio failed** with **Retry** (which retries only the failed computers: the ZLO step that did not go through, and the CLIs they still offer) and **×** to put it away. A run with no failures closes by itself. Resting on the capsule lists every computer's step.

Under each computer in Settings → General, every CLI has its own line: its version, what is newer (or why ZLO can't update it, for example a copy bundled with an app), and **Update**. While an update waits for running threads, **Cancel** stops it; once the updater has started it runs to the end (stopped after 30 minutes if it hangs).

How each CLI is updated depends on how it was installed: the native installers' own `claude update`, `codex update` and `agy update`; `npm`, `pnpm` or `bun` global installs with their own package manager; Homebrew with `brew upgrade`. Copies bundled inside an app, Nix installs and unrecognised installs are shown with a reason and left alone. After every update the CLI's version is read again: **Updated to X**, or **still reports A (B is out)** when the updater didn't change it. Only an operator's token may update CLIs (`/api/webchat/v2/cli-updates`).

## From a terminal

On any machine:

```sh
zlo update enable      # turn self-update on (see above)
zlo update --check     # how far behind, with the newest commit subjects
zlo update             # pull and rebuild (see below for ZLO on a Mac)
zlo update --json      # machine-readable output
```

For ZLO on a Mac, `zlo update` hands the job to the same detached updater the app's **Update** button starts and returns at once: the rebuild quits ZLO, and a `zlo` started from inside `ZLO.app` would otherwise be waiting on itself. It says where to follow the log (`tail -f ~/.zlo/update/update.log`); `zlo update --json` right after already shows the run as **running**, and a second `zlo update` (or the button) is refused until it finishes. Only the ZLO installed at that path is quit and reopened; another copy of ZLO is left running. Elsewhere `zlo update` runs in the foreground.

What "rebuild" means depends on how the machine runs IronClaw:

| Installed as | An update runs |
| --- | --- |
| ZLO on a Mac (the backend inside `ZLO.app`) | `tools/ironclaw_blood/bundle.sh` from the checkout, which rebuilds, reinstalls and reopens ZLO |
| ZLO on a Linux desktop (`~/.local/share/zlo/app`) | `cargo build` for the backend and `tools/ironclaw_blood/install-linux.sh --stage` for the window, side by side; each file is then replaced atomically, and the window reopens itself |
| `zlo` on its own (`~/.zlo/bin/zlo`, a service) | `cargo build --release -p ironclaw --bin zlo`, replaces the binary atomically, then restarts `zlo service` if it's installed (otherwise it tells you to restart `zlo serve`) |

A remote update runs as a separate process that outlives the backend's restart. It keeps its progress in `~/.zlo/update/`, and only one update runs at a time.

**The first update after the rename, on a machine that runs the backend on its own.** A pre-rename `ironclaw update` builds the new code but then looks for `target/release/ironclaw`, which the build no longer produces. Update such a machine once by hand: `git pull && cargo build --release -p ironclaw`, `mkdir -p ~/.zlo/bin && cp target/release/zlo ~/.zlo/bin/`, then `~/.zlo/bin/zlo service install`. That installs the `zlo` service and retires the old `ironclaw` one; later updates work from ZLO again. ZLO on a Mac needs nothing: its update runs `bundle.sh`, which knows the new name.

**The first update to the app of December 2026.** Since then the desktop app is another program (`tools/ironclaw_blood`), and the updater of an older ZLO, on a Mac or a Linux desktop, looks for the old one: it stops with a message that `tools/ironclaw_rune` is missing from the source, and changes nothing. Install it once by hand: `git pull`, then `sh tools/ironclaw_blood/bundle.sh` on a Mac or `sh tools/ironclaw_blood/install-linux.sh` on Linux, then quit ZLO and open it again. A backend on its own goes over by itself.

## What an update refuses to do

A source update builds the commit it fetched from the remote, in a folder of its own (`~/.zlo/update/build-trees/tree`). The checkout is only where that commit is fetched into, so edits and commits of your own there never block an update, are never built into it and are never changed. A clean checkout that is simply behind is fast-forwarded along.

An update stops with a clear reason, and changes nothing, when:

- the configured branch isn't the one checked out, or the checkout isn't on a branch at all;
- the fetch times out or fails.

**A ZLO you built from your own commits is not offered an update.** When the running build has commits the remote doesn't have, installing the remote's version would take them away. The row reads **Built here with N changes of its own**, and updates resume once those commits are pushed (or you rebuild by hand with `bundle.sh`).

## Troubleshooting

**"Updates are off"**: click **Turn on**, or run `zlo update enable` on that machine (with `--repo` when it doesn't know its checkout).

**No update offered although you pushed**: the machine follows the branch its checkout is on, so check that you pushed to that branch, and press **Check for updates** (a backend checks by itself every ten minutes). A ZLO built from commits the remote lacks is offered nothing until they are pushed.

**A machine is stuck on "updating…"**: run `zlo update --check` there, and look at `~/.zlo/update/run.json`. A run whose process is gone is reported as failed after 30 seconds.

**A computer keeps saying "Update available" after it was updated**: its app was replaced but the backend that was serving kept running the old build (`zlo update --json` there shows the old commit under `current`). The update job is told which build is serving, so the next **Get update** says the new build *is already installed here*, and **Restart to install** only replaces that backend: nothing is rebuilt. A backend from before this fix gets there in two rounds from another computer (a download it does not offer is followed by a one-go update at the install step); quitting and reopening ZLO on that computer does the same at once.

**After updating, ZLO says a computer is older or newer than it**: the protocol versions differ until both sides run the same build. Update the other side too.
