# Testing

```sh
cd tools/ironclaw_blood && ./check.sh
```

checks every package, lints, runs all tests and proves the TLS layer, in two to five minutes. Its parts run
beside each other. Run it once at a time in a folder: a second run cancels the first. Trust its exit code, not the last
lines of its output.

Blood's build cache grows quickly: two days of work made 106 GB in `.blood/`. To trim it:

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
| First day on macOS | `dev/first-day [APP]` | Setup from the first launch to the garden with a stand-in installer, agent, Terminal and file dialog; pictures in `build/first-day`. A minute |
| By hand on macOS | `dev/by-hand` | The bundle in a real window with data of its own, for the list in [mac-by-hand.md](mac-by-hand.md); `--measure` runs the three window checks |
| Nothing reaches the person | `dev/apart CMD...` | A macOS sandbox: no app, link, script, permission question, microphone, Tailscale, nor the person's own ZLO data and ports. `dev/live` and `dev/engine-check` run in it |
| Speech on macOS | `dev/speech-check` (part of `./check.sh speech`) | Apple's engines with every call that asks, listens or sounds left out of the program. Never replace those calls at run time instead: macOS asked all the same |
| macOS | `dev/host-check`, `dev/keychain-check`, `dev/window-check`, `dev/garden-cost` | The window code in a hidden window; a throwaway token; the real window and what the garden costs in it, only when nobody is at the Mac |
| Live | `dev/live OUT.png N -- STEPS` | The real app against an isolated gateway, driven by mouse and keys in its own X server; on macOS off-screen (`zlo --drive`), with `dev/mac-backend start N` |
| Live, on Wayland | `dev/waydesk LOG --scale 1.25 -- PROGRAM -- STEPS` | A desktop of its own (headless mutter) at any scale, driven by mouse and keys: tiling, full screen, moving, pointers, corners. `shot:` takes what the desktop shows, `wire:` prints what was said over the wire |
| Live, for long | `dev/long-use N --minutes 45` | A scripted person uses the app without a pause on Wayland; memory, files, threads, processor and stalls every 30 s, and it ends with 1 when the app hangs or goes. `--plot FILE.csv` sums it up |
| Live, one very long conversation | `dev/long-thread N "WORDS"` | Opens it by a search result, scrolls it, goes to both ends, searches it; the time between the frames shown and the longest work of the window's thread for each |
| Live, two computers | `dev/two OUT.png -- STEPS` | The same beside a second isolated gateway behind https, saved as "Studio": switching, starting work there, both in one garden |

The programs of `dev/xdrive` and `dev/waydesk` find a `tailscale` that is stopped before the person's own on the `PATH`:
an app that sees their tailnet offers to connect to their other computers, and a scripted click could take it up.

Tests and live runs never use a person's own data: `refback start N` makes a gateway with its own data folder,
its own port and a scripted model (see `AGENTS.md`).

No CI job builds the Blood app yet. That is a deliberate omission until the app replaces something; the gate
is `./check.sh`.

`dev/window-page` drives the bundled app through the accessibility interface: the desk's Browser opens a page, goes on
and back, hides it under the command menu, closes it. `dev/garden-cost` measures the garden on the screen. Both wait
for the same ten minutes, and neither sees a window while the screen is locked: on 2026-12-23 it was at every try, so what they
show is still open.
