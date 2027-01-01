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
| Building the program from nothing | up to 10.3 GB of memory with Blood 0.0.29 (12.3 with 0.0.23), 1 to 4 minutes on a busy machine | |

Not measured: a whole day of use, the time from start to first picture on a real desktop, high refresh rates. Rune's own figures (`tools/ironclaw_rune/bench`) are taken with its
bench window and are not directly comparable.

## Under use (2026-12-23)

The whole app against an isolated engine, driven without a pause for 80 s: eight rounds of four settings pages, a
planet, Nova's line with something typed and taken back, and the history opened and closed. Resident memory went
from 201 MB to 209 MB in the first two rounds and stayed there to the end; threads (74) and open files (38) stayed
the same. So nothing grows with use over that time.

## Long use (2026-12-23)

`dev/long-use 6 --minutes 45`: the app on Wayland (GNOME Shell, headless), 1440x900, the Intel chip, against an isolated
engine with a scripted model. A scripted person never rests for more than two seconds: planets, turning and zooming the
garden, sheets, whole conversations scrolled and written in, the history searched, four settings pages, three places of the
bar, a question to Nova, the theme changed and changed back. 43 rounds of that. A line is written every
30 s; here the mean of each seventh of the run.

| Minutes | 0-7 | 7-14 | 14-20 | 20-26 | 26-33 | 33-39 | 39-45 | Most |
|---|---|---|---|---|---|---|---|---|
| Resident memory, MB | 183 | 178 | 179 | 180 | 180 | 181 | 181 | 186 |
| Of it the app's own, MB | 86.6 | 88.8 | 89.9 | 90.7 | 91.9 | 93.1 | 94.3 | 94.4 |
| Held on the graphics chip, MB | 115 | 121 | 115 | 121 | 118 | 118 | 121 | 127 |
| Open files | 58 | 55 | 54 | 54 | 54 | 54 | 54 | 61 |
| Threads | 35 | 35 | 35 | 35 | 35 | 35 | 35 | 35 |
| Processor, % of a core | 13 | 12 | 13 | 12 | 12 | 13 | 16 | 19 |

It did not crash or hang: every five minutes a picture is taken before and after a page is opened, and they differed to
the end. Resident memory, files, threads and the graphics chip level off. The app's own memory goes on by 0.2 MB a minute,
so each thing was done alone, over and over, and what it leaves was measured (the second half of the repeats, build of
2026-12-24):

| Again and again | Times | Left by each |
|---|---|---|
| Doing nothing, turning the garden, the history | 24 to 44 | under 0.5 KB |
| A sheet, a whole conversation, the command menu | 12 to 36 | 2 to 9 KB, falling |
| The places of the bar | 24 | 14 KB |
| A settings page | 156 | about 2 MB in the first 50, then 5 KB and falling |
| A prompt and its answer | 60 | 25 KB |

So nothing leaks that a person would meet: what stays is the conversation itself (3,000 messages take 40 MB) and what the
allocator and the glyph cache take until every page was seen once.

**Stalls.** The computer compiled for others during those 45 minutes (load 25 to 40 on 20 cores), so the window's thread
often waited for a processor: up to 3.3 s once. Its own work between two waits was never more than 154 ms. The same person again for eight minutes on
2026-12-24, with the computer at rest: 40 to 60 ms at the longest in most half minutes, 122 ms once, and never more than 26 ms of
its own work.

## One conversation of 3,000 messages (2026-12-24)

`dev/long-thread 5 "Answer 13:"`: 1,500 prompts and their answers, some with a list, a table or code. Opening it by a search
result reads all of it; opened by its name it shows the newest 200 and reads the others as the person scrolls back
([beyond-rune.md](beyond-rune.md)). The same window and chip as above. The computer was compiling for others now and then (load 7 to
20 on 20 cores). The time between frames is from the wire, the work is processor time of the window's thread.

| What | Frames | Between two of them, ms: middle, 95 %, most | Longest work, ms | The key shows after, ms |
|---|---|---|---|---|
| Opened by a search result, all 3,000 read | 126 | 16.7, 17.7, 249 | 21 | 17 |
| Wheel up and down, 4 s each | 244, 263 | 16.7, 17.3, 17.9 | 19 | |
| To its beginning | 22 | 16.7, 17.3, 17.8 | 2 | 4 |
| To its end, where the old messages are let go | 65 | 16.7, 19.2, 27.0 | 72 | 4 |
| Read back from there by the wheel, 600 notches, page by page | 1330 | 16.7, 18.0, 87.0 | 19 | |
| Home from there: the rest read, and the beginning shown | 104 | 16.7, 17.9, 52.6 | 19 | 5 |
| To its end again | 79 | 16.6, 17.4, 18.5 | 12 | 5 |
| "station 23" typed into the search | 91 | 16.7, 17.2, 18.9 | 21 | 6 |
| Ten matches on | 74 | 16.7, 17.9, 20.0 | 14 | 9 |

The one gap of 249 ms is the wait for the engine, with nothing to draw. Before pages were read one by one the same parts took the same
time (16.6 to 16.8 ms in the middle, 47 ms of work at the most). Resident memory goes from 156 MB with the garden alone to 195 MB with the
conversation and 209 MB at the end, after all of it was read twice.

These runs found three faults, now mended: Ctrl+F over the garden gave the keys to nobody the first time, so what was typed was sent as a
message; a slow pull away from the end was undone by the next frame; and the scripted person saw the tailnet of the one whose
computer it is ([testing.md](testing.md)).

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

## Long code and long tables (2026-12-26)

One answer fills the window (1440x900, the Intel chip, nothing else running), the wheel turned up for 3 s at 30 notches a second.
Processor time of the window's thread for each frame shown, and its longest stall; the middle of five runs.

| Answer | Before | Now |
|---|---|---|
| Code, 420 lines | 326 ms, 824 ms | 28 ms, 59 ms |
| Code, 3,000 lines | 569 ms, 1,475 ms | 27 ms, 45 ms |
| Table, 300 rows of 7 | 302 ms, 950 ms | 32 ms, 74 ms |
| Table, 2,000 rows of 4 | 423 ms, 1,033 ms | 33 ms, 67 ms |

Of code with more than 60 lines and tables with more than 40 rows only what is near the window is drawn (`zlo.kit.Reader.near`); the
app notes after each layout where such blocks lie. What a lexer made of code stands in the document (`kit/lexed.blood`), and what a
table's cells measured is kept from draw to draw. A frame then costs the same at any length; most of what is left is the desk.

## Rings and embers (2026-12-24)

What tells how far work is and what may hang ([beyond-rune.md](beyond-rune.md)), against the build before it: the garden pulled round for
five seconds, off-screen on Wayland at 1440x900, the Intel chip, the computer compiling meanwhile.

| Scene | Graphics, ms a second, each run | Processor, ms a second, each run |
|---|---|---|
| `mission-overview`, before | 137, 130 | 40, 51 |
| `mission-overview`, now | 128, 141 | 48, 32 |
| `mission-far`, with rings | 93, 116 | 61, 54 |
| `mission-ember` | 128 | 42 |

So neither costs more than two runs of one build differ by. At rest all of them draw nothing: 4 ms of processor time a second.

## The garden under a conversation (2026-12-26)

While an agent works the garden moves sixty times a second. It did so too under a whole conversation, where nobody sees it.
Now what moves in it without end waits there (`zlo.mission.stage.covered`): under a whole conversation, any pane in a narrow
window and an opened picture, one second after that came. A flight still arrives, and the garden goes on at its pace, from where it
stood, with the first frame in which it is seen. Off-screen on Wayland at 1440x900, the Intel chip, the computer quiet, one agent at
work, median of five runs in turns:

| | Before | After |
|---|---|---|
| A finished conversation over it: frames a second | 60 | 0.7 |
| the same, processor | 513 ms a second | 8 |
| the same, graphics chip | 410 million cycles a second | under 1 |
| A conversation that is being answered over it: frames a second | 60 | 54 |
| the same, processor | 630 ms a second | 640 |
| the same, graphics chip | 407 million cycles a second | 81 |
| The garden in view: frames a second | 60 | 59 |

A conversation that is being answered asks for its own frames, so there only the chip is spared.

## What it takes from the battery (2026-12-28)

`dev/power`, on an M5 with the built-in 120 Hz screen: a real window of 1352x849 points in front, its scene alone, the graphics chip's
power beyond what the computer takes without it. Power, not time: the chip slows its clock when there is little to do, and
milliseconds then say the opposite of what the battery feels.

| Scene | Graphics before, mW | Now | Processor before, ms a second | Now |
|---|---|---|---|---|
| Mission Control at rest (`mission-overview`) | 1,846 | 0 | 260 | 0 |
| Agents at work in the garden (`mission-live`) | 4,903 | 524 | 182 | 101 |
| The same close to a planet (`mission-live-profile`) | 8,752 | 629 | 181 | 103 |
| Nova thinks (`mission-talk-busy`) | 4,850 | 1,456 | 194 | 114 |
| A conversation that is being answered (`chat-running`) | 1,013 | 155 | 250 | 38 |
| A conversation or a settings page at rest | 0 | 0 | 0 | 0 |

These are with the screen locked and nothing else drawing, which repeats to a few per cent. On an unlocked desktop in use, on mains, with
another ZLO and a browser drawing, the chip runs at a high clock and the same work takes more: the garden at work 10.8 W before and 1.1 to
2.7 W now, close to a planet 13.1 to 13.3 W before and 1.8 to 3.4 W now, once 6.9 W. At rest it is 0 there too.

- **At rest.** The pixels per point were put into the garden's numbers only as they were painted, so on any screen but one with a single
  pixel a point what had just been painted was taken for due: the window was drawn 120 times a second for as long as any of it was
  seen, also behind another app. The tests and the Linux screens have one pixel a point (`resting_tests.blood`).
- **What breathes or turns** held the screen's refresh. Each now asks for its next picture at a time of its own, 10 to 30 times a second,
  and for none where it cannot be seen (`patches/0041`).
- **A garden at work** is painted in the tiles where something moves (`orrery/part.blood`, `patches/0042`), about 7 % of it in
  `mission-live`, and where only light runs and planets turn, thirty times a second. The camera, the hand and lights on their way go at the pace they had.
  `dev/power --check` paints the whole beside each part: in 22 scenes, themes and sizes none of 3,700 parts differed by a pixel.
- **The keys** were asked for with every frame by a garden that a conversation had taken the place of.

What Nova's thinking takes is the rings of light over all of the floor: every tile changes. Drawing only what changed of the *window*
as well would save another 0.1 to 0.2 W in the middle rows, for a renderer that has to know what every shadow and pane of glass
reaches; it was left at that. On Linux (Wayland, headless) the running conversation shows 20 frames a second, the garden at work 30, and at rest none.
