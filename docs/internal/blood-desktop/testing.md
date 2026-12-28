# Testing

```sh
cd tools/ironclaw_blood && ./check.sh
```

checks every package, lints, runs all tests and proves the TLS layer, in two to five minutes. Its parts run
beside each other; when the lint refuses something, the others are stopped. While working, `./check.sh --changed` runs only the
parts that your change can break (`dev/parts-for` decides; a file it does not know asks for all of them), and before a
merge `./check.sh` runs them all. Run it once at a time in a folder: a second run cancels the first. Trust its exit code, not the last
lines of its output.

Blood's build cache grows quickly: two days of work made 106 GB. What
`blood build` keeps lies in the user's cache folder, what the tests keep in `.blood/check/`. To trim them:

```sh
blood cache prune --max-gb 10                          # what `blood build` keeps
blood cache prune --max-gb 5 --db .blood/check/app     # what the app's tests keep
```

| Tier | Where | What it shows |
|---|---|---|
| Unit | `*_tests.blood` beside the code | Reducers, wording, layout rules, wire types. Ported from the Rune app's tests with their names |
| Client against a scripted gateway | `client/*_tests.blood` (`scripted_tests`, `fake_gateway_tests`) | Real sockets on loopback: requests as sent, retries, streams that break |
| TLS | `dev/tls-check` | Real servers with good and bad certificates |
| Client against a real gateway | `build/zlo-probe` | Creates a thread, sends, follows the answer |
| Pictures | `dev/snap SCENE` | One screen with made-up data beside the Rune app's picture of the same scene |
| Engine on macOS | `dev/engine-check [APP]` | The bundle's own engine, off-screen, with a HOME, a ZLO_HOME and a port of its own: started, one window, replaced after a crash, stopped with the app and on SIGTERM, folders handed over. 20 s |
| The bundle on macOS | `dev/bundle-check [APP]` | What it says it is, its seal, icon and assets, that it draws from any folder, "Open at login", and `install_app.sh` between folders of its own. A minute |
| Taking over on macOS | `dev/takeover-check` | A token and a folder that one version of ZLO saved are read by the next without a question, and by no stranger. Needs the signing identity |
| First day on macOS | `dev/first-day [APP]` | Setup from the first launch to the garden with a stand-in installer, agent, Terminal and file dialog; pictures in `build/first-day`. A minute |
| By hand on macOS | `dev/by-hand` | The bundle in a real window with data of its own, for the list in [mac-by-hand.md](mac-by-hand.md); `--measure` runs the three window checks |
| Nothing reaches the person | `dev/apart CMD...` | A macOS sandbox: no app, link, script, permission question, microphone, Tailscale, nor the person's own ZLO data and ports. `dev/live` and `dev/engine-check` run in it |
| What a screen takes from the battery | `dev/power [--check] [SCENE...]` | On Apple silicon: the graphics chip's power and the processor's work for a scene in a real window that takes no focus; works on a locked screen too. `--check` holds every part of the garden that is painted against the whole |
| Speech on macOS | `dev/speech-check` (part of `./check.sh speech`) | Apple's engines with every call that asks, listens or sounds left out of the program. Never replace those calls at run time instead: macOS asked all the same |
| macOS | `dev/host-check`, `dev/keychain-check`, `dev/window-check`, `dev/garden-cost` | The window code in a hidden window; a throwaway token; the real window and what the garden costs in it, only when nobody is at the Mac |
| Live | `dev/live OUT.png N -- STEPS` | The real app against an isolated gateway, driven by mouse and keys in its own X server; on macOS off-screen (`zlo --drive`), with `dev/mac-backend start N` and its model that does as it is told (`dev/scripted-model`) |
| Live, on Wayland | `dev/waydesk LOG --scale 1.25 -- PROGRAM -- STEPS` | A desktop of its own (headless mutter) at any scale, driven by mouse and keys: tiling, full screen, moving, pointers, corners. `shot:` takes what the desktop shows, `wire:` prints what was said over the wire |
| Live, two computers | `dev/two OUT.png -- STEPS` | The same beside a second isolated gateway behind https, saved as "Studio": switching, starting work there, both in one garden. On macOS it pairs "Studio" on the Computers page each time, over plain http to this computer |
| Live, on a tailnet that is played | `dev/tailnet OUT.png [--both] [--fresh] -- STEPS` | Tailscale access on and off, computers found nearby, one-click pairing, a computer asleep, setup on a new engine, starting the engine beside the app. A stand-in answers for `tailscale`, and what it serves stands behind https with the login a tailnet names. Pages are written down instead of opened |
| Services that are played | `dev/alone CMD...`, `dev/plays` | A network of its own (Linux, no root) in which nothing reaches another machine. In it Supermemory, Trace Commons and the engine's plugin route are scripted: keys that work, are refused, a service that is down |
| Live, for long | `dev/long-use N --minutes 45` | A scripted person uses the app without a pause on Wayland; memory, files, threads, processor and stalls every 30 s, and it ends with 1 when the app hangs or goes. `--plot FILE.csv` sums it up |
| Live, one very long conversation | `dev/long-thread N "WORDS"` | Opens it by a search result, scrolls it, goes to both ends, reads it back page by page from its end, searches it; the time between the frames shown and the longest work of the window's thread for each |
| X11 under a window manager | `dev/waydesk LOG --x11 -- PROGRAM -- STEPS` | The same desktop, spoken to over Xwayland: the desktop's scale, corners at an edge, see-through ones |
| Pictures of somebody else | `dev/picture-check` (part of `./check.sh`) | What the picture process reads and refuses, under the address checker |
| Screen readers on Linux | `dev/reader-check` (part of `./check.sh`), `dev/xdrive OUT.png build/zlo --reader --env ZLO_HOME=.. --args "--scene NAME" -- heard` | The first asks the native half over a bus of its own. The second puts the accessibility service on the bus of an off-screen window: `heard` prints what a reader finds (role, name, state, text, caret), `press:NAME` presses it. Needs python3-gi. `dev/heard` refuses any other bus |
| Motion, by eye | `build/gallery --page changes --film 8 --snap OUT.png` | The frames after a press, five times slower, each a picture |
| The toolkit's own tests | `blood test pkg/ui` in a copy of Blood with `patches/` applied | On Linux all but five of about 1,620 (0.0.23, 2026-12-25). Two ask for Metal shaders rebuilt on a Mac (`build-metallib.sh`); three expect what the patches do otherwise: containers that are named buttons (0030, twice) and a list that does not give at its end (0025) |

The programs of `dev/xdrive` and `dev/waydesk` find a `tailscale` that is stopped before the person's own on the `PATH`:
an app that sees their tailnet offers to connect to their other computers, and a scripted click could take it up. In
`dev/tailnet` the one it plays stands there.

Tests and live runs never use a person's own data: `refback start N` makes a gateway with its own data folder,
its own port and a scripted model (see `AGENTS.md`). `refback` runs the engine named by `ENGINE`, and without it the one that is
installed: always name one from `~/.cache/zlo-ref`. A page test looks at the window with `zlo.hand`: `tap` presses what says a
word, `shows` asks whether a line stands there, `look` gives moving things a second.

The CI job is written and not in place yet: `tools/ironclaw_blood/ci/desktop-app.yml` runs the parts of `./check.sh` on Linux, all but `tls`,
and builds the app on macOS. Until then `./check.sh` is the gate, on a developer's machine.

`dev/window-page` drives the bundled app through the accessibility interface: the desk's Browser opens a page, goes on
and back, hides it under the command menu, closes it. `dev/garden-cost` measures the garden on the screen. Both wait
for the same ten minutes, and neither sees a window while the screen is locked: on 2026-12-23 it was at every try, so what they
show is still open.
