# Inventory: the frame of the app and the inbox's data

What the Rust app (`tools/ironclaw_rune/app/src`) does in this area, and where it stands in Blood
(`tools/ironclaw_blood/app`). The app holds only the new interface, so everything that belonged to
"Classic" alone is left out on purpose; the last section names it.

**Status:** UNEXPLORED, INVENTORIED, IN_PROGRESS, IMPLEMENTED, TESTED (a test pins it),
PARITY_VERIFIED (compared with the Rust picture or driven live), BLOCKED.
**Platform:** "Linux" means run on X11 under openbox. macOS was only compiled for, never run.

## Window

| ID | Feature | Rune source | Dependencies | Blood implementation | Status | Tests | Visual verification | Platform | Remaining gaps |
|---|---|---|---|---|---|---|---|---|---|
| W1 | Frame drawn by the app: close, minimise, maximise, rounded corners, square when it fills the screen | `workspace/shell/frame.rs` | host patch 0001 | `frame/view.blood`, `core/loop.blood` | PARITY_VERIFIED | — | driven live: every button, corners looked at | Linux | macOS keeps its own buttons (`window.framed`), not run |
| W2 | Move by the title, double click fills the screen and back | `workspace/shell/frame.rs` | host patch | `frame.grab` | PARITY_VERIFIED | `frame_tests` | live: geometry read before and after | Linux | — |
| W3 | Resize by four sides and four corners, with the matching pointer | `workspace/shell/frame.rs` | host patch | `frame/view.blood` grips, `loop.pointer` | PARITY_VERIFIED | — | live: sides, both diagonal corners | Linux | — |
| W4 | Pointer shapes: hand on controls, bar in fields, arrows on edges | Rune itself | `ui.WindowHost.set_cursor` | `loop.pointer` | PARITY_VERIFIED | `frame_tests` | live in both apps: arrow, hand and bar over the same places | Linux | — |
| W5 | Opens as it was left; a first launch fills the screen | `window_state.rs` | — | `frame/window_state.blood` (`window-blood.json`) | PARITY_VERIFIED | `frame_tests` | live: reopened at size, reopened filled | Linux | the place on the screen is the window manager's, as in Rust |
| W6 | Clean end: ⌘Q/Ctrl+Q, close button; what waits to be written is written | `workspace/keys.rs` | — | `frame.leaving`, `loop.run` | PARITY_VERIFIED | `frame_tests` | live: exit 0, no process left, with and without an engine | Linux | — |
| W7 | Wayland: the same | Rune itself | host patch | `wayland_linux.c` | PARITY_VERIFIED | — | live on a headless mutter, see below | Linux | pictures were not taken there; minimise not checked |
| W8 | The window sleeps until something happens: a worker's message, a timer, input | Rune's runtime | — | `patches/0001-ui-linux-host.patch` (`watch_fd`), `app/core/loop.blood` | TESTED | — | live, processor time at rest over 4 s: 0.1 of a core on X11, 0.04 on Wayland (software rendering), before 6.5 cores | Linux | macOS has its own in Blood |

## Frame of the page

| ID | Feature | Rune source | Dependencies | Blood implementation | Status | Tests | Visual verification | Platform | Remaining gaps |
|---|---|---|---|---|---|---|---|---|---|
| F1 | The left bar: folds with a spring, its width dragged and kept (220 to 520) | `workspace/shell/sidebar.rs`, `sidebar_pane.rs` | prefs | `frame/frame.blood`, `frame/view.blood` | TESTED | `frame_tests` | `settings-nav` | Linux | — |
| F2 | Folded, it peeks from the window's left edge | `sidebar_pane.rs` | — | `view.peek` | PARITY_VERIFIED | `frame_tests` (three) | live in both apps, over the garden | Linux | without the 40 ms pause before it opens. Over its button neither app peeks: it says "Show sidebar" |
| F3 | Settings: their own bar, groups, search over every single setting, count of notices | `workspace/settings_nav.rs` | — | `nav/nav.blood` | PARITY_VERIFIED | `nav_tests` | `settings-nav`, `settings-search` within 2 px | Linux | — |
| F4 | A setting found by search opens its page at that row | `settings_nav.rs` `open`, `anchors` | rows keyed by name | `nav.open`, `loop.seek` | PARITY_VERIFIED | `nav_tests` | live: "reduce motion", "import terminal" | Linux | pages without setting rows open at their top, as in Rust |
| F5 | Back and Escape lead from the settings to the garden; Escape clears a search first | `settings_nav.rs` | — | `frame.on` | TESTED | `nav_tests` | live | Linux | — |
| F6 | Status bar: connection, computer, the busiest usage window and when it resets | `workspace/status.rs` | usage | `frame/status.blood` | PARITY_VERIFIED | `frame_tests` (countdown) | `settings-nav`, live | Linux | thread figures (context, speed) belong to the chat pane |
| F7 | Shortcuts that work everywhere: Ctrl+Q, B, K, Shift+S, Shift+Y | `workspace/keys.rs` | — | `frame/keys.blood` | PARITY_VERIFIED | `frame_tests` | live in both apps: all five | Linux | the garden, the desk and the pane declare their own; no native menu bar on macOS |
| F8 | Notices in the corner: icon, words, one or two actions, gone by themselves | rune-kit `Toast` | — | `core/pop.blood` | PARITY_VERIFIED | through `updates_tests`, `relaunch_tests` | `update-toast`, `update-all-outcome` | Linux | — |
| F9 | Questions before something is lost | rune-kit `Dialog` | — | `pop.ask`, `pop.dialog` | PARITY_VERIFIED | — | `update-confirm` | Linux | — |
| F10 | The app's own log beside the engine's | `logs.rs` | — | `link/log.blood` | TESTED | `log_tests` | live | Linux | fewer lines than Rust's tracing; no filter by environment |

## Connection

| ID | Feature | Rune source | Dependencies | Blood implementation | Status | Tests | Visual verification | Platform | Remaining gaps |
|---|---|---|---|---|---|---|---|---|---|
| C1 | Launch: address and key found anew with every try, 25 s of loading while the engine starts | `workspace/connection.rs` | `client/connection` | `link/link.blood`, `Act.Discover` | PARITY_VERIFIED | `link_tests` | `loading`; live with the engine down, then up | Linux | — |
| C2 | "Can't connect to ZLO": why, the countdown, Try again | `connection.rs`, `workspace/shell.rs` | — | `frame/away.blood` | PARITY_VERIFIED | `link_tests` | `disconnected`; live | Linux | Rune's own picture lets the long line overflow; ours wraps |
| C3 | Triage in a terminal | `workspace/triage.rs` | a terminal | `link.triage`, `link/terminal.blood` | TESTED | `link_tests`, `terminal_tests` | live with a stand-in for the terminal | Linux | AppleScript not run |
| C4 | Logs | `logs.rs` | — | `link.open_logs` | PARITY_VERIFIED | `link_tests` | live with a stand-in for `xdg-open` | Linux | — |
| C5 | An engine that goes quiet: a doubt, a look, then words in the status bar; caught up once it is back | `remote/silence.rs`, `connection.rs` | — | `link.doubt`, `heard`, `catch_up` | PARITY_VERIFIED | `link_tests` | live: engine stopped and started under the app | Linux | — |
| C6 | Unread count: by the stream, else polled | `workspace/polling.rs` | notices | `link.poll_unread` | TESTED | `link_tests` | — | Linux | — |
| C7 | Terminal sessions brought in at launch and every 15 minutes | `workspace/polling.rs` | — | `link` `Import` | PARITY_VERIFIED | `link_tests` (when), `client/inbox_tests` (the call) | live: the engine ran its import at the launch | Linux | The quarter of an hour by test only |
| C9 | A conversation while the engine is away: one line under it in place of what failed because of it; read and followed anew once it answers | `remote/silence.rs`, `chat.rs` `back_in_touch`, `chat/view.rs` `shown_error` | chat | `link.heard`, `chat.back_in_touch`, `compose/card.blood` | TESTED | — | live: engine stopped and started under `--thread` | Linux | — |
| C8 | "Use this computer", "Run ZLO on this computer", the first computer of a light install | `workspace/shell.rs` `failed` | computers, engine service | `frame/away.blood`, `computers/focus.blood`, `computers/add_view.blood` | PARITY_VERIFIED | `computers_tests` | — | — | Live, `dev/tailnet`: Studio away at the launch, then back to this computer |

## Inbox data

| ID | Feature | Rune source | Dependencies | Blood implementation | Status | Tests | Visual verification | Platform | Remaining gaps |
|---|---|---|---|---|---|---|---|---|---|
| I1 | The list and its stream, read again after a gap | `workspace/inbox.rs`, `remote/inbox_stream.rs` | client inbox | `inbox/inbox.blood` | TESTED | `inbox_tests` | live | Linux | — |
| I2 | Titles without the model they ran on; titles of threads in no list | `inbox.rs` | — | `inbox.title_of`, `titles.blood` | TESTED | `inbox_tests` | — | Linux | — |
| I3 | Profile marks: letters, colour, picture | `inbox/view/mark.rs`, `profile_icons.rs` | images | `mark.blood`, `logos.blood` | TESTED | `inbox_tests` | in the command menu | Linux | names fold only full-width letters, not all of NFKC |
| I4 | Several computers' threads, as far as the garden shows them | `inbox/merged.rs`, `remote/peers.rs` | computers | `inbox/peers.blood`, `computers/peers.blood` `publish` | TESTED | `inbox_tests`, `computers_tests` | live between two isolated engines | — | none |

## Command menu

| ID | Feature | Rune source | Dependencies | Blood implementation | Status | Tests | Visual verification | Platform | Remaining gaps |
|---|---|---|---|---|---|---|---|---|---|
| M1 | Ctrl+K: conversations, pages, settings, actions, what the map lists; how well a line answers | `workspace/command.rs`, `mission/command.rs` | mission | `command/command.blood`, `score.blood` | PARITY_VERIFIED | `command_tests` | `command-menu`; live | Linux | the highlight jumps instead of gliding; "New thread in…" and "Triage an issue" led to screens this app does not have |
| M2 | Words inside messages, with the place marked; asked again while the engine still indexes | `workspace/message_search.rs` | client history | `command/past.blood` | TESTED | `past_tests` | `command-menu`; live | Linux | — |

## Updates

| ID | Feature | Rune source | Dependencies | Blood implementation | Status | Tests | Visual verification | Platform | Remaining gaps |
|---|---|---|---|---|---|---|---|---|---|
| U1 | What each computer says about updates, read every minute | `remote/updates.rs` | client update | `updates/updates.blood` | TESTED | `updates_tests` (12) | — | Linux | computers that are not connected are "not reachable": no connection is made just to ask |
| U2 | The button in every state | `workspace/shell/update_button.rs` | — | `updates/foot.blood` | PARITY_VERIFIED | `foot_tests` | `update-available`, `-downloading`, `-downloaded`, `-failed`, `-running` | Linux | the refresh arrows turn as strokes, not as the icon itself |
| U3 | The card with what changed, on hover | `update_button.rs` | — | `foot.layer` | PARITY_VERIFIED | `foot_tests` | `update-preview`, `update-downloaded-preview` | Linux | — |
| U4 | Download, then restart and install; a build is held to the commit that was confirmed | `remote/updates.rs` | — | `updates.blood` | PARITY_VERIFIED | `updates_tests` | live against a scripted engine: gone while it restarts, back, done | Linux | not run against a real update |
| U5 | Update everything: plan, dialog, capsule, card, countdown, Later, Retry, Restart, Dismiss | `remote/everything.rs`, `shell/update_everything.rs` | client cli_update | `updates/everything*.blood` | PARITY_VERIFIED | `everything_tests` (13) | `update-all-*`; live: success, failure, retry | Linux | several computers only in tests |
| U6 | Reopening on the new version, after its own update or someone else's | `relaunch.rs` | systemd or setsid | `updates/relaunch.blood` | PARITY_VERIFIED | `relaunch_tests` | live: file replaced under the app, notice, new program started, old one gone | Linux | macOS leaves this to its installer, as in Rust |
| U7 | General's card: every computer and CLI, turn on and off, update and cancel one CLI | `pages/computers.rs` `updates_card` | — | `updates/card.blood` | PARITY_VERIFIED | `updates_tests`, `everything_tests` (each press) | `settings-updates` | Linux | No CLI and no engine was really updated |

## Wayland

Driven on a headless `mutter` in a D-Bus session of its own, with pointer and keys through its remote
desktop interface, and read back from the window's file: a double click on the title fills the screen
and restores it, a corner and an edge resize, Ctrl+Q ends with exit code 0.

That run found two faults of the host patch, both fixed in `patches/0001-ui-linux-host.patch`:

- A seat with a pointer and no keyboard yet has sent no keymap. The first pointer event then read
  a missing keyboard state and the app crashed.
- Setting the smallest size committed an empty surface before the first frame, which used up the
  acknowledged configure. The compositor worked around it and called the client buggy.

## Left out on purpose

Decided by the user on 2026-12-22: only the new interface. Not ported, and removed where it had been
started: the sidebar list with its shelves, cards and subagent rows, snoozing and its pickers, the
details card, row menus, dragging threads, the quick composer, the new-thread screen and the switch
between the two views (`mission_home`, Ctrl+Shift+U).
