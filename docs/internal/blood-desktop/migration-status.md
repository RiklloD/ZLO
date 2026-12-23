# Where the port stands

2026-12-23, early morning. **Not finished; not a replacement for the Rune app yet.** Statuses: *done* (built,
merged, tested, looked at), *in work* (a branch is being written), *open*. Feature by feature:
[feature-inventory.md](feature-inventory.md).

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
| First day, starting the engine, launch opening, charts, notes, diagrams, picture viewer | in work | `blood/app-welcome` |
| Voice: rules, controls, talk mode, the Voice page | done, tried live with a scripted engine | `blood/app-voice` |
| Voice: the speech engine for macOS | written, never compiled | `blood/app-voice` |
| Motion, blur, dropping files, input methods | in work | `blood/app-feel` |
| macOS: window, TLS, keychain, menus, shader, bundle | in work on the user's Mac, waiting for it to be awake | `blood/app-macos` |
| SnapShots, folders, permissions (macOS only in the Rune app) | open | |
| Whole days of work live, final comparison and review | open | |

Classic, the Rune app's older view, is out of scope by the user's decision (see [README.md](README.md)). What
had been built of it was removed on 2026-12-22 (commit `6204fee88`).
