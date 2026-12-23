# Where the port stands

2026-12-23, midday. **Not finished; not a replacement for the Rune app yet.** Statuses: *done* (built,
merged, tested, looked at), *in work* (a branch is being written), *open*. Feature by feature:
[feature-inventory.md](feature-inventory.md).

**Reference: the Rune app and the engine at `7c5f9287b`** (2026-12-23 10:35, `t3/redesign-zlo-graph-nova`, also
`main` on GitHub), the last commit of the redesign before its author stopped. Its worktree held nothing uncommitted.
The parts that were written after an earlier version (`de2f4ccaf`) were brought up to it on the same day: the days
ahead and the Calendar, the words that hold, what could come next, many results told as one, the sheet's decisions
and short lines, results told by the titles' model, and a question that outlives its run.

| Area | Status | Branch |
|---|---|---|
| Toolchain, bootstrap, build from an empty folder | done | `blood-desktop` |
| Gateway client: every route the new interface needs, streams, transcript reducer | done | `blood-desktop` |
| https through the system's TLS library | done on Linux | `blood-desktop` |
| Design system: palette, type, icons, controls, Markdown, editor, menus, long lists, differences | done | `blood-desktop` |
| Window, loop, workers, preferences | done on Linux/X11 | `blood-desktop` |
| Frame, settings navigation, command menu, shortcuts, connection, updates | done | merged |
| Mission Control: garden, desk, right pane, Nova, questions, history, rounds | done | merged |
| A thread's transcript, approvals, questions, sign-in | done | merged |
| Composer, model picker, queue and steering | done | merged |
| Settings | done | merged |
| Several computers: pairing, links, sync, moving work | done on Linux | merged |
| Installer beside the Rune app (Linux) | done, tried in a throwaway home | `blood-desktop` |
| First day, starting and keeping the engine, charts, notes, diagrams, formulas, picture viewer | done on Linux | merged |
| Voice: rules, controls, talk mode, the Voice page | done, tried live with a scripted engine | merged |
| Voice: the speech engine for macOS | built and checked without a microphone | `blood/app-macos` |
| Motion, blur; dropping files, pinch and input methods on Linux | in work | `blood/app-feel` |
| macOS: window, TLS, keychain, menus, shader, bundle, the engine, the first day | done, but for [mac-by-hand.md](mac-by-hand.md) | `blood/app-macos` |
| SnapShots, folders, permissions (macOS only in the Rune app) | done, but for macOS's own questions and panels | `blood/app-macos` |
| Whole days of work live, final comparison and review | open | |

Classic, the Rune app's older view, is out of scope by the user's decision (see [README.md](README.md)). What
had been built of it was removed on 2026-12-22 (commit `6204fee88`).
