# Where the port stands

2026-12-22, evening. **Not finished; not a replacement for the Rune app yet.** Statuses: *done* (built,
tested, looked at), *in work* (a branch is being written), *open*.

| Area | Status | Branch |
|---|---|---|
| Toolchain, bootstrap, build from an empty folder | done | `blood-desktop` |
| Gateway client: every route the new interface needs, streams, transcript reducer | done, 426 tests | `blood-desktop` |
| https through the system's TLS library | done on Linux, 14 cases and a stress run | `blood-desktop` |
| Design system: palette, type, icons, controls, Markdown, editor, menus, long lists | first version done; grows with the areas | `blood-desktop` |
| Window, loop, workers, preferences | done on Linux/X11 for what is there | `blood-desktop` |
| Installer beside the Rune app (Linux) | done, tried in a throwaway home | `blood-desktop` |
| Frame, settings navigation, command menu, shortcuts, connection, updates | in work | `blood/app-inbox` |
| Mission Control: state, live data, garden, bar, title bar | in work | `blood/app-mission` |
| Mission Control: the desk (left bar) | in work | `blood/app-side` |
| Mission Control: right pane, Nova, questions, history, rounds | in work | `blood/app-mission-desk` |
| A thread's transcript, approvals, questions, sign-in | in work | `blood/app-chat` |
| Composer, model picker, queue and steering | in work | `blood/app-compose` |
| Settings: general, appearance, threads, permissions, traces, usage, notifications | in work | `blood/app-general` |
| Settings: providers, keys, hooks, memory, skills, plugins | in work | `blood/app-agent-pages` |
| Settings: profiles, automations, files, projects, operator | in work | `blood/app-work-pages` |
| Several computers: pairing, links, sync, moving work | in work | `blood/app-computers` |
| First day, starting the engine, charts, diagrams, images | in work | `blood/app-welcome` |
| macOS: window, TLS, keychain, menus, shader, bundle | in work, on the user's Mac | `blood/app-macos` |
| Voice, SnapShots (macOS only in the Rune app) | open | |
| Everything together: merge, live runs of whole days of work, performance, final comparison | open | |

Classic, the Rune app's older view, is out of scope by the user's decision (see [README.md](README.md)). What
had been built of it was removed on 2026-12-22 (commit `6204fee88`).
