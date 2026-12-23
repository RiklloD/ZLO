# Architecture

## Packages

| Folder | Package | Holds | May use |
|---|---|---|---|
| `client/` | `zlo.client` | The gateway client: discovery, calls, streams, wire types, the transcript's reducer | `http`, `toml`, `std` |
| `tls/` | `zlo.tls` | `http.Tls` over the operating system's TLS library | `http` |
| `host/` | `zlo.host` | The few native calls the app makes itself | `ui` |
| `speech/` | `zlo.speech` | The machine that hears and speaks: Apple's on macOS, "there is none" elsewhere | `std` |
| `kit/` | `zlo.kit` | The design system: palette, type, icons, controls, rich text, Markdown, editor, menus, long lists | `ui` |
| `app/` | `zlo` | State, messages, screens, the window, the workers | all of the above |
| `gallery/`, `probe/` | | Every control in one window; a command-line check of the client | |
| `vendor/` | Blood's `ui` | Fetched at the pinned commit by `bootstrap.sh`, with `patches/` applied; git-ignored | |

The client knows nothing of windows and the kit nothing of ZLO's data, so each is tested alone.

## One state, one message type, one loop

`app/core/state.blood` names the parts; every area owns its own part, messages, jobs and menus in its own
folder and namespace:

```
window event ─► zlo.Msg ─► zlo.on(mut State, Msg) ─► State ─► zlo.frame.draw ─► picture
                    ▲               │
                    │               ├─ s.jobs  ─► worker ─► gateway or disk ─┐
                    └───────────────┴─ s.acts  ─► window or system           │
                    └─────────────── channel + wake pipe ◄───────────────────┘
```

- A handler changes state and may leave **jobs** (anything that takes time) and **acts** (things only the
  window or the system can do). The loop in `app/core/loop.blood` drains both after every message. Handlers do
  no input or output, so they are plain functions that tests can call.
- **24 workers** run the jobs. The number is fixed, so a burst of work cannot become a burst of threads. An
  answer is a message put on a channel; a byte in a pipe wakes the window.
- A job started with a name can be ended by it, and starting it again replaces it. That is how streams are
  stopped when their thread is closed.
- **Timers** are named messages with a due time. With nothing due and nothing moving, the loop sleeps: an idle
  window costs nothing.

## Streams

Each open thread, the inbox and Mission Control have one server-sent event stream, read by one worker. A
stream that breaks reconnects with growing pauses and then reads its subject again, because whatever changed
meanwhile was not seen. A frame that cannot be read (Blood's reader refuses lines above 1 MiB) is answered the
same way, by reading the timeline.

## Preferences and data

The app keeps no data of its own beside the Rune app's: conversations, runs, settings and credentials live in
the gateway. `prefs.json` is shared with the Rune app; a save patches only the keys that changed and keeps
every key it does not know.

## Changes to Blood's `ui`

Blood's Linux window host is young, so ZLO builds `ui` from source with the patches in `patches/`. Each is
made against the pinned commit and stated at its head. They are meant to be offered to Blood.
