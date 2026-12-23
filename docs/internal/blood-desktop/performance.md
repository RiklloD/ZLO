# Performance

Measured on the machine the port is built on: 20 cores, Intel integrated graphics, Fedora 45, 2026-12-23.
"Software" is Mesa's lavapipe, which draws without a graphics chip; it is what the off-screen tests use and is
many times slower than any real chip.

| What | Result | How |
|---|---|---|
| Idle, before the window learned to sleep | about 6.5 cores (software) | Blood's Linux host reported every watched descriptor as ready, so the app drew without pause |
| Idle, garden open | 0 to 3 % of one core (Intel); 7 to 10 % (software) | 20 to 30 s left alone, `/proc/PID/stat` |
| Turns of the loop while idle | about one a second, each for a message or a timer | traced copy of the loop, 15 s |
| Garden in motion, 1440x900 and 2560x1440 | within 60 frames a second, 1 to 2 ms of processor time per frame (Intel) | off-screen loop, itself paced at 16 ms, so the true cost of a frame is lower and not isolated |
| Garden, one frame | 59 ms (software) at 1440x900 | |
| Memory | 190 MB with the garden and nine threads, 74 threads of which 24 workers and the driver's own | `VmRSS` |
| Program | 6 MB at the first slice; see the installer for the present size | |
| Building the program from nothing | up to 6.6 GB of memory, 1 to 4 minutes on a busy machine | |

Not measured: a long day of use, threads with thousands of messages, the time from start to first picture on a
real desktop, high refresh rates. Rune's own figures (`tools/ironclaw_rune/bench`) are taken with its
bench window and are not directly comparable.

## Under use (2026-12-23)

The whole app against an isolated engine, driven without a pause for 80 s: eight rounds of four settings pages, a
planet, Nova's line with something typed and taken back, and the history opened and closed. Resident memory went
from 201 MB to 209 MB in the first two rounds and stayed there to the end; threads (74) and open files (38) stayed
the same. So nothing grows with use over that time. A whole day has not been measured.

## What the feel costs (2026-12-23)

Press shrink, fades, frosted glass, soft ends, soft words and gliding (`patches/0005` to `0009`) against the build
before them, taken in turns on the Intel chip, off-screen at 1440x900, 200 frames each, the middle of three to five
runs. The chip changes its clock by itself, so its work is given in cycles; the milliseconds are at the clock it
happened to run at. The same build against itself differs by up to 1.5 % in cycles.

| Scene | Graphics, million cycles a frame | In milliseconds | Processor, ms a frame |
|---|---|---|---|
| Garden (`mission-overview`) | 2.70 -> 2.86 | 3.0 -> 3.2 | 1.5 -> 1.8 |
| Garden with a frosted pane (`mission-broken`) | 3.79 -> 4.05 | 4.1 -> 4.1 | 1.6 -> 1.7 |
| The same, much text (`mission-work`) | 3.46 -> 4.01 | 5.0 -> 6.1 | 3.4 -> 3.2 |
| The keys over the garden (`mission-keys`) | 3.54 -> 4.17 | 3.4 -> 3.9 | 1.6 -> 1.8 |
| A picture over the blurred window (`mission-look`) | 4.75 -> 5.71 | 4.1 -> 5.1 | 1.8 -> 2.1 |
| Command menu | 3.57 -> 3.83 | 4.1 -> 4.5 | 1.4 -> 1.6 |
| A long conversation (`chat-long`) | 2.26 -> 2.24 | 4.2 -> 4.2 | 1.6 -> 1.6 |
| Settings | 2.08 -> 2.20 | 2.1 -> 2.6 | 1.3 -> 1.5 |

A frame has 16.7 ms at 60 a second and 6.9 ms at 144. Nothing here has been measured on another chip.

At rest, garden open, 25 to 30 s each:

| | Before | After |
|---|---|---|
| X11 (Xvfb), processor | 2.5 to 2.7 % of a core | 2.6 to 3.0 % |
| X11, graphics | 0.3 to 0.4 % | 0.5 to 0.7 % |
| X11, wake-ups of the main thread | 15 a second | 16 a second |
| Wayland (GNOME Shell 51, headless), processor | 0.6 to 1.0 % | 0.6 to 0.8 % |
| Wayland, graphics | 0 to 0.2 % | 0.1 to 0.5 % |
| Wayland, wake-ups of the main thread | 1.4 to 3.2 a second | 1.1 to 1.8 a second |

With type and boxes put on whole pixels (`0013` to `0015`), the same measurement on X11 gave 2.0 % of a core, 18
wake-ups a second and 115 MB (25 s, the Intel chip); with the software renderer 11 % and 211 MB.

The measuring found one thing that did keep the window awake there: the garden's pace of sixty steps a second set a
wake whenever a turn came early, also when nothing moved. On Wayland each frame shown is such a turn, so for half a
minute after every touch the app drew 75 to 100 times a second (8 % of a core, 14 % of the chip). Now only a garden
that moves is paced (`stage_tests`). On X11 the window of these measurements has no keyboard, so nothing moves in it
from the start; that hid it.

Both builds are the app against an isolated engine at 1280x800. In motion on Wayland the window presents by Mailbox
now: a frame that waits is replaced by a newer one instead of queueing. The app still paces itself, so it draws no
more frames than before.

## On macOS (2026-12-23)

Off-screen on Apple silicon at 2880 x 1800: the whole window drawn anew 300 times, what the command buffers say they took on the
graphics chip. The same build again differs by 0.1 ms. Painting the garden itself is not in it: that is 4.1 ms more, 60 times a second
while it moves ([macos.md](inventory/macos.md)). "Solid" is the same scene with "Frosted menus" off.

| Scene | Graphics, ms a frame |
|---|---|
| Garden (`mission-overview`) | 3.4 |
| Close to a planet, a solid pane (`mission-plain`) | 7.0 |
| The same, the pane of glass (`mission-sheet-decision`) | 7.3 |
| The keys over the garden (`mission-keys`) | 4.9 |
| A picture over the blurred window (`mission-look`) | 6.7 |
| Command menu | 7.0 |
| A long conversation (`chat-long`) | 1.5 |
| Settings (`appearance`), with a select open | 1.7, 1.9 |

So a pane of glass costs 0.3 ms. The processor takes about half a millisecond a frame, 0.1 ms more with glass, and the process
stays below 100 MB. At rest nothing is drawn: a window with the garden used 0 to 2 ms of processor time a second, the app with an
engine 30 ms in 4 s (with the screen asleep). What a window on a lit screen costs is for `dev/by-hand --measure`.
