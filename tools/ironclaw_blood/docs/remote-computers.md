# Using another computer

ZLO is a window onto an IronClaw backend. By default that backend runs on the same Mac, but it doesn't have to: it can run on a Mac mini, a Linux server, or any machine you own, while ZLO on your laptop only shows the window. This page covers setting that up.

The window itself runs on macOS and Linux (on Linux install it with `sh tools/ironclaw_blood/install-linux.sh`; [what differs there](../README.md#linux)), so a Linux box can show its own backend's window too, and a Mac's ZLO can work on it.

- [How it fits together](#how-it-fits-together)
- [Before you start](#before-you-start)
- [Set up the backend computer](#set-up-the-backend-computer)
- [Move your setup to another computer](#move-your-setup-to-another-computer)
- [Connect from ZLO](#connect-from-zlo)
- [One Nova for all your computers](#one-nova-for-all-your-computers)
- [Pairing other devices](#pairing-other-devices)
- [Laptop only: turning off the local backend](#laptop-only-turning-off-the-local-backend)
- [What works on another computer](#what-works-on-another-computer)
- [Sending a thread to a linked computer](#sending-a-thread-to-a-linked-computer)
- [How it is secured](#how-it-is-secured)
- [Troubleshooting](#troubleshooting)
- [Command reference](#command-reference)

## How it fits together

```
 Your laptop                                   The backend computer
┌──────────────┐   HTTPS over your tailnet    ┌───────────────────────────────┐
│ ZLO (window) │ ───────────────────────────► │ tailscale serve (port 443)    │
│              │   (WireGuard, end to end)    │        │                      │
│ Keychain:    │                              │        ▼                      │
│ device token │                              │ zlo serve                │
└──────────────┘                              │   127.0.0.1:3000  main        │
                                              │   127.0.0.1:3001  tailnet     │
                                              │ threads, memory, keys, repos  │
                                              └───────────────────────────────┘
```

- **The backend never listens on the network.** It stays on `127.0.0.1`. `tailscale serve` publishes it to your tailnet only, at `https://<machine>.<tailnet>.ts.net`, with a real certificate. It is never published to the internet; ZLO refuses Tailscale Funnel.
- **Each device gets its own token.** Pairing turns a one-time code into a device token, stored in the macOS Keychain. Revoking one device doesn't affect the others.
- **All your computers are one ZLO.** The garden shows the work of every connected computer, and a conversation opens where you are, read straight from the computer it lives on. There is no computer to pick: the app works from the one it runs on. Settings, profiles, memory and keys are kept the same on all of them ([settings sync](#one-nova-for-all-your-computers)).
- **Nova runs on one of them.** You choose which under **Settings → Computers → Nova runs on**; her chat is the same wherever you sit.
- **Without Tailscale**, ZLO can reach a computer over SSH instead: it opens an SSH tunnel to the backend's loopback port when you use that computer.

This follows [T3 Code](https://github.com/pingdotgg/t3code)'s remote environments, with Tailscale doing the job of its paid relay.

## Before you start

- **Tailscale** on both machines, signed in to the same account. The free personal plan is enough. On a Mac, the App Store or standalone Tailscale app both work.
- **A build of this repository** on the backend computer. It needs the same version as your ZLO, because both check a protocol version on every connect.
- **Your repos on the backend computer.** The agent works on that machine's files, so the projects it should touch need to be there.
- **Codex or Claude Code**, if you use them, installed and logged in on the backend computer.

The backend you build is the same one ZLO bundles (`ZLO.app/Contents/MacOS/zlo-backend` is `target/release/zlo` from `cargo build --release -p ironclaw` in this repository). `zlo service` also runs it the same way ZLO does: from the same data folder (`~/.zlo`), with the same working folder (`~/.zlo/workspace`). The only piece missing outside `ZLO.app` is the computer-use engine.

A new backend computer starts empty. To start it with what your Mac already has (threads, memory, profiles, settings, provider keys), [move your setup](#move-your-setup-to-another-computer) after installing it.

## Set up the backend computer

### A Linux server

```sh
# 1. Tailscale
curl -fsSL https://tailscale.com/install.sh | sh
sudo tailscale up

# 2. Build the backend (needs Rust from rustup, Node.js and pnpm for the bundled web assets)
git clone https://github.com/RiklloD/ZLO.git ~/src/zlo
cd ~/src/zlo
cargo build --release -p ironclaw         # the package is still called ironclaw; the binary is zlo
mkdir -p ~/.zlo/bin
cp target/release/zlo ~/.zlo/bin/zlo
export PATH="$HOME/.zlo/bin:$PATH"        # add this to your shell profile

# 3. Set it up and run it at boot (systemd user service)
zlo onboard
zlo service install
loginctl enable-linger "$USER"            # keep it running after you log out

# 4. Publish it on your tailnet
zlo remote enable
zlo service restart
```

`zlo remote enable` prints the address, for example `https://studio.tail1234.ts.net`, and whether one-click pairing is on.

Computer use is macOS-only. On a Linux backend, ZLO shows it as unavailable.

### Another Mac

**With ZLO on it.** Open ZLO on that Mac, go to **Settings → Computers**, and turn on **Let my other devices use this Mac**. ZLO runs `zlo remote enable` and restarts its backend. The backend runs while ZLO is open there.

**Without ZLO**, as a service that runs at login:

```sh
brew install tailscale    # or the Tailscale app, signed in
git clone https://github.com/RiklloD/ZLO.git ~/src/zlo && cd ~/src/zlo
cargo build --release -p ironclaw
mkdir -p ~/.zlo/bin && cp target/release/zlo ~/.zlo/bin/
~/.zlo/bin/zlo onboard
~/.zlo/bin/zlo service install       # launchd
~/.zlo/bin/zlo remote enable
~/.zlo/bin/zlo service restart
```

Computer use needs the engine that ships inside `ZLO.app`, so a Mac running `zlo` on its own has none. If you want the agent to use that Mac's screen, run ZLO there instead (the "With ZLO on it" setup above) and grant it Accessibility and Screen Recording. Your laptop then shows whether that machine is ready.

### Check it from the server

```sh
zlo remote status
```

The output shows the tailnet address, the owner (your Tailscale login), whether `tailscale serve` is running, and how many devices are paired.

## Move your setup to another computer

A new backend computer starts empty. `zlo transfer` (or `zlo export` and `zlo import`) copies your setup from this computer to it, so the server starts with your threads, memory and keys.

**One step, over SSH** (needs the same SSH key setup as the [SSH route](#troubleshooting): `ssh user@host` must work without a password):

```sh
# On the server: install ZLO, then make sure its backend is stopped
zlo service stop          # if it was installed already

# On your Mac
zlo transfer you@server   # asks for a passphrase twice
```

`transfer` exports to a private temporary file, then runs `zlo import` on the server with the passphrase and the file sent through the SSH session (never on a command line, never left in a file there). Add `--replace` if the server already has a setup.

**Or by hand**, with any way of copying a file:

```sh
# On your Mac (the backend can keep running)
zlo export                                  # writes zlo-setup-<computer>-<date>.zlobundle
scp zlo-setup-*.zlobundle you@server:

# On the server, with its backend stopped
zlo import zlo-setup-<computer>-<date>.zlobundle
zlo service install                         # first time; afterwards: zlo service start
```

For scripts, `--passphrase-file <file>` reads the passphrase from that file's first line instead of asking.

**What moves:** threads and their history, memory, profiles, skills, automations, project records, settings (`config.toml`, `providers.json` and the other files in `~/.zlo`), and provider keys and other stored secrets — together with the key that encrypts them, so they keep working.

**What doesn't move:**

- this computer's identity and paired devices: the server keeps (or makes) its own, so pair ZLO with it as usual;
- the WebUI token, logs, update state, the installed `zlo` binary;
- Claude Code and Codex session files, and the agent folders under `~/.ironclaw` — they live outside the data folder;
- your project folders. `import` lists the folders the imported profiles and worktrees point to that aren't on the server ("Clone or copy them here"). Clone them to the paths it shows.

**The passphrase.** The file holds the key your provider keys are encrypted with, so the whole file is encrypted (AES-256-GCM, with a key made from your passphrase by PBKDF2-HMAC-SHA256). Without the passphrase nobody can read it, including ZLO: there is no recovery. Use a new passphrase, and delete the file when you're done.

**Paths.** Absolute paths that pointed into your Mac's home folder are moved to the server's: `/Users/you/src/app` becomes `/home/you/src/app`, and `/Users/you/.zlo/…` becomes the server's data folder. This covers profile working folders, worktree records and the paths in `config.toml`. Paths written as `~/…` stay as they are. Chat history is never changed.

**A profile's folder, when computers sync.** The first time a profile reaches a computer, ZLO sets its folder up there: it uses the repository if that computer already has it, clones it if not, and copies the files of a folder that is no repository (up to 2 GB). After that nothing is copied again, and each computer keeps its own folder for the profile. Change it in the profile's settings on that computer.

**Safety.**

- `export` is safe while the backend runs: the database is copied with SQLite's own consistent snapshot.
- `import` refuses while the server's backend is running (stop it with `zlo service stop`).
- `import` refuses if the server already has a setup, unless you pass `--replace`. Then the old setup moves to `~/.zlo.before-import-<time>`; nothing is deleted.
- `import` checks the passphrase, the format version (a file from a newer ZLO is refused: update first) and every item's checksum before anything is put in place. A wrong passphrase or a damaged file changes nothing.

On a Mac target the restored key is written to `~/.zlo/local-dev/.reborn-local-dev-secrets-master-key` (0600), which the backend reads before the Keychain; on Linux that file is where the backend keeps it anyway.

## Connect from ZLO

Open **Settings → Computers** on your laptop. There are three ways to add a computer.

**1. One click, over Tailscale.** Under **Add a computer → Found on your tailnet**, ZLO lists every online machine on your tailnet that runs IronClaw. Click **Connect**. The backend checks your Tailscale login against its owner and gives this Mac a device token. There's nothing to type.

**2. With a pairing code.** Use this when one-click is off on that machine, or the machine belongs to someone else on your tailnet. On the backend computer, run:

```sh
zlo pair
```

It prints a code like `7KQ2-M9XD-4TRA`, valid for 5 minutes and usable once, and a link like `https://studio.tail1234.ts.net/pair#code=7KQ2-M9XD-4TRA`. Paste either into **Pairing link or code** and click **Pair**. ZLO on that machine can do the same from **Settings → Computers → Pair a device**.

**3. Over SSH, without Tailscale.** Enter `user@host` (or `user@host:port`) in **Over SSH, without Tailscale**. ZLO runs `zlo pair --json` on that machine over SSH, opens a tunnel, and pairs through it. You need:

- an SSH key that logs in without a password (ZLO never asks for one);
- the host already known to SSH. Run `ssh user@host` once in Terminal first, because ZLO refuses unknown host keys;
- `zlo` on the remote machine's `PATH`, or in `~/.zlo/bin/`. A machine that has not updated since the rename still pairs through its `ironclaw` command (on `PATH` or in `~/.ironclaw/bin/`).

After pairing, the computer appears under **Computers** with its state: **Connected**, **Connecting…**, **Asleep** (offline on the tailnet) or **Not connected** with the reason. Its work shows in the garden by itself; **Connect** tries one again that doesn't answer. The settings pages that belong to one computer (Providers, Plugins, Keys and others) have a line at the top to look at another one's. **Remove** deletes only the local token and entry; the computer and its data are untouched.

ZLO tries routes in order: the tailnet address first, then any direct address, then SSH.

## One Nova for all your computers

Two choices under **Settings → Computers** say what each computer is for:

- **Nova runs on.** The one computer Nova works from. Her chat lives there and you talk to her from any of them. Best is one that stays on: she goes on while your laptop is closed. The first time all your computers are connected, ZLO picks the one without a battery and tells you; with several to choose from, or when your computers don't have full access to each other yet, Nova asks.
- **You work from.** The computer you sit at, usually the laptop. New work goes to the others, unless you pick it on the writing line, only it has the profile, or the others are full.

When Nova's computer doesn't answer, her pane says so. What you write waits and goes out once it is back. **Run Nova on ...** moves her to the computer you are at; she doesn't move by herself, because a laptop that lost its network can't tell which side is gone, and there would be two of her. Her chat follows once the old computer answers. What you talked about with a Nova on another computer before stays in that computer's history.

Choosing a computer for Nova gives it full access to your other computers and them to it, so she can work there. A computer you unlinked on purpose stays unlinked, and one that may only read stays that way.

## Pairing other devices

On the computer you're connected to, **Settings → Computers** has two more sections:

- **Pair a device.** Makes a one-time code and link to give to another device.
- **Paired devices.** Lists every device with its name, how it paired, and when it was last seen. **Revoke** cuts one off immediately and permanently, including after a restart.

From a terminal on the backend computer:

```sh
zlo devices                     # list
zlo devices revoke "MacBook Air"   # by name or id
zlo devices revoke --all
```

People on the same tailnet who aren't you can't use one-click pairing. They need a code from you, or their own IronClaw.

## Laptop only: turning off the local backend

Once your work lives on another computer, the laptop doesn't need its own backend:

- **Keep the full ZLO and turn it off.** In **Settings → Computers → This Mac**, turn off **Run IronClaw on this Mac**. ZLO then never starts a backend on this Mac and only connects to other computers. Turn it back on any time.
- **Or install ZLO Light**, a build with no backend and no computer-use engine inside:

  ```sh
  sh tools/ironclaw_blood/bundle.sh --light
  ```

  It installs `~/Applications/ZLO Light.app` next to ZLO (it never replaces it). On first launch it goes straight to **Add a computer**. On Linux, `sh tools/ironclaw_blood/install-linux.sh --light` does the same (installed as "ZLO Light" in the app menu).

## What works on another computer

When ZLO is connected to another computer, everything runs there:

| Feature | On another computer |
| --- | --- |
| Chats, profiles, models, tools, skills, memory, MCP | Yes. They live on that machine. |
| Attachments | Uploaded from your Mac as files (within the backend's size limit), never sent as a path |
| Files tab, previews, `@`-mentions of files and folders | Yes, read from the thread's folder on that machine |
| Changes, History: status, diff, stage, unstage, discard, undo the last turn | Yes, git runs there |
| Commit, push, pull | Not yet; disabled with a note |
| Console | Yes, on a single-user setup (the same condition under which the agent gets a shell). Otherwise it says it isn't available. |
| Computer use | Uses that machine's screen and permissions. ZLO shows nothing when it is ready, or what to grant there (Studio being that computer's name). |
| Open in editor | Opens VS Code over SSH (`vscode://vscode-remote/ssh-remote+<host>`) when ZLO knows the host |
| Updates | See [Keeping machines updated](updates.md) |

Nothing that belongs to the backend runs on your Mac: no local git, shell, file reads or permission prompts for a remote computer.

## Sending a thread to a linked computer

Connecting (above) shows another computer's work in your garden. Linking is different: it lets the agents of one computer work on another one. Link a computer under **Settings → Computers → Agent links** with its address and a code made there (`zlo environment link <address> --pairing-code <code>` does the same from a terminal). A cloud that speaks the same protocol links the same way; Verpin does it for you with `verpin connect zlo`.

Once a linked computer takes work (its access is Supervised or Full access), every thread's composer shows a cloud button:

- **Press it** to send the thread there as one task. The conversation goes along, and so does the thread's folder where the other side takes one: the last commit that is on your git remote plus everything local as a patch (unpushed commits, uncommitted and new files; `.env` and key files stay here).
- **What you typed is the instruction.** With nothing typed, the task is to continue the thread's work. Attached files do not travel yet.
- With several linked computers the button opens a menu to pick one.
- The task shows under the thread like any delegated task, with progress and Stop. Its report arrives as a turn.
- **Its changes come back into the folder.** When the task completes and the other side sends its changes back, they are applied to the thread's folder as uncommitted changes, all of them or none: if the folder changed in a way that conflicts, nothing is touched and the report says where the work is (the branch the other side pushed).

Agents do the same with `t3_delegate` and `environment` (a linked computer's name, or `auto` for the one with the most headroom).

## How it is secured

- **Only your tailnet can reach the backend.** It stays on loopback; `tailscale serve` is tailnet-only, and ZLO refuses Funnel.
- **Traffic is encrypted end to end.** Tailscale uses WireGuard, and on top of that ZLO uses HTTPS with normal certificate checks. Plain HTTP is only ever used to this Mac. ZLO follows redirects only within the same server, so a token or code can't be sent elsewhere.
- **Pairing codes** are random, valid for 5 minutes, usable once, and stored only as a hash. Wrong codes all get the same answer, and the pairing routes are rate-limited.
- **Device tokens** are stored only as a hash on the backend and in the Keychain on your Mac. Revoking one is permanent and survives restarts.
- **One-click pairing trusts your Tailscale login.** That login is read only on a second loopback port that `tailscale serve` targets. The normal port removes any `Tailscale-*` headers a client sends.
- **One-click pairing is off on shared machines.** If the backend machine has other login accounts, or user accounts from LDAP, SSSD or similar, one-click is off and a code is needed, because another local user could otherwise reach that port. `zlo remote enable --trust-local-users` turns it on anyway.
- **A paired device has full operator access**, the same as the backend's own token. Pair only your own devices, and revoke any you lose.

## Troubleshooting

**The computer doesn't show under "Found on your tailnet".**
Check that Tailscale is running on both machines and signed in to the same account (`tailscale status`). On the backend, run `zlo remote status`; serve should say "serving". If ZLO can't find Tailscale on your Mac, discovery is hidden, but codes and SSH still work.

**"belongs to someone else on your tailnet" or "One-click pairing is off".**
Run `zlo pair` on the backend and use the code.

**"has no secure address yet".**
Run `zlo remote enable` on that computer, then `zlo service restart`.

**"turned this Mac's token down (it may have been revoked)".**
Pair again with a code.

**"ZLO on … is older than this one" or "update ZLO".**
The two builds speak different protocol versions. Update the older one; see [updates.md](updates.md).

**SSH: "Set up an SSH key for user@host first".**
ZLO never types passwords. Set up a key with `ssh-copy-id user@host`, then run `ssh user@host` once to accept the host key.

**ZLO says it can't read its list of computers.**
`~/Library/Application Support/ZLO/environments.json` is damaged. Fix or delete it, or click **Use this Mac** on that screen. The file is set aside, not deleted.

**Turn remote access off.**
On the backend, run `zlo remote disable`, then `zlo service restart`. It removes only IronClaw's own `tailscale serve` entry.

## Command reference

| Command | What it does |
| --- | --- |
| `zlo remote enable [--https-port 443] [--trust-local-users] [--json]` | Publish the backend on your tailnet with `tailscale serve`, record you as its owner, write `[remote]` in `config.toml` |
| `zlo remote status [--json]` | Address, owner, serve state, paired devices |
| `zlo remote disable` | Stop publishing it (only IronClaw's own serve entry) |
| `zlo pair [--json]` | A one-time pairing code and link, valid 5 minutes |
| `zlo devices [--json]` | List paired devices |
| `zlo devices revoke <id-or-name>` / `--all` | Revoke devices |
| `zlo service install \| start \| stop \| restart \| status \| uninstall` | Run the backend as a launchd or systemd service |
| `zlo export [--out <file>] [--passphrase-file <file>]` | Write this computer's setup to one encrypted file |
| `zlo import <file> [--replace] [--passphrase-file <file>]` | Restore a setup here (backend stopped) |
| `zlo transfer <user@host> [--replace] [--passphrase-file <file>]` | Export and import on another computer over SSH |

The `[remote]` section `remote enable` writes to `~/.zlo/config.toml`:

```toml
[remote]
enabled = true
identity_port = 3001                  # loopback port tailscale serve targets
owner_logins = ["you@example.com"]    # Tailscale logins allowed one-click pairing
trust_local_users = false
tailnet_url = "https://studio.tail1234.ts.net"
https_port = 443
```

On your Mac, ZLO keeps its list of computers in `~/Library/Application Support/ZLO/environments.json` (no secrets) and device tokens in the Keychain under the service "ZLO".

The design and wire contract are in [`docs/internal/plans/2026-11-08-zlo-remote-environments.md`](../../../docs/internal/plans/2026-11-08-zlo-remote-environments.md).

## A plugin's computer

A plugin can offer a computer of its own (the Verpin plugin offers Verpin
cloud): its button sits in the composer next to the generic one, which then
no longer lists that computer. Before it is linked, the button opens the
plugin's sign-in page and Settings → Computers with the link form filled in;
paste the code the page shows and press Link. Under each agent link the
Computers page lists what that computer runs for this one (tasks under way,
machines it keeps between sends) with their cost, and Stop / End.
