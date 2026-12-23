# Known gaps and differences

What is missing or different and known to be, for the whole app. A feature's own gaps are in its row under
`inventory/`; `dev/inventory --open` lists every feature that is not done. State of 2026-12-23.

## Being built

- First day, the opening at launch, starting the engine by itself, "Restart ZLO backend" after a plugin;
  charts, notes, diagrams and formulas in a reply (until then their source in a code block); the picture
  viewer (`blood/app-welcome`).
- Voice: the settings page, the microphone, the HUD (`blood/app-voice`). The speech engine is macOS's, in the
  Rune app too.
- Feel (`blood/app-feel`): controls that shrink a little while held, hover that fades, blur behind menus and
  panes, more entrances and exits, momentum, pinch, dropping files on the window, input methods.

## Blood and its toolkit

- **Blood is pre-alpha** (0.0.19, pinned). Its authors advise against production use.
- **Screen readers:** Blood's Linux host exposes little to them. macOS has more, untested so far.
- **No see-through window on Linux.** Neither has the Rune app; there the setting is macOS only.
- A streamed line above 1 MiB is not readable; the app reads the timeline instead.
- Text painted over a plate that is not its parent takes its weight from the parent's brightness. Where that
  matters the text is a node of its own.

## macOS

- Everything that needs a hand at the Mac is untried: dragging the title bar, the Dock, full screen, input
  methods, VoiceOver. The list is in [inventory/macos.md](inventory/macos.md).
- **An answer over https that ends with the connection** and is cut off reads as whole. The gateway sends none.
- **Signed ad hoc**, so macOS asks again after every build before the app reads a token from the Keychain.
- **The see-through window** was never seen over a real desktop. Cards, rows and menus let the desktop through;
  smaller plates (buttons, fields, chips) are solid where the Rune app's are washes.
- **Never pressed:** Allow, "Add folder…" and "Allow all my files…" (they open a panel or System Settings on the
  person's screen), and both Shift keys for a SnapShot. What lies behind them is tested, up to macOS's own part.
- A SnapShot taken with no thread open waits for the next one that opens.
- **A page in the desk's Browser** was opened in a window nobody saw (`dev/host-check`), not yet in the running app:
  `dev/window-page` does that once the screen is unlocked. It appears at once where the Rune app's fades in.
- "Restart to apply" after a change to the folders shows only for an engine this app started.

## Deliberate differences from the Rune app

- Only the new interface (see [README.md](README.md)); "Open full thread" widens the right pane.
- **"Triage an issue"** in the command menu opens `zlo triage` in a terminal. In the Rune app it prepares a draft
  on Classic's screen for a new thread, which is not here.
- **The line under the composer** that says in which folder and branch a thread works belongs to Classic's chat
  and is not here.
- **A folder of wallpapers set to "New chat"** moves on when a project is started, since there is no screen for a
  new chat.
- A refused certificate is named instead of "isn't answering" ([security-review.md](security-review.md)).
- It installs under a name of its own, "ZLO (Blood)", until the user asks for the cutover.

## Not tested yet

- An open X11 window manager beside openbox, scaled displays, two monitors.
- arm64 Linux. A machine other than the one it was built on.
- A long day of real use: memory growth, thousands of messages in one thread.
