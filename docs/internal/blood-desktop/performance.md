# Performance

Measured on the machine the port is built on: 20 cores, Intel integrated graphics, Fedora 45, 2026-12-23.
"Software" is Mesa's lavapipe, which draws without a graphics chip; it is what the off-screen tests use and is
many times slower than any real chip.

| What | Result | How |
|---|---|---|
| Idle, before the window learned to sleep | about 6.5 cores (software) | Blood's Linux host reported every watched descriptor as ready, so the app drew without pause |
| Idle, garden open | 0 to 2 % of one core (Intel); 7 to 10 % (software) | 20 s left alone, `/proc/PID/stat` |
| Turns of the loop while idle | about one a second, each for a message or a timer | traced copy of the loop, 15 s |
| Garden in motion, 1440x900 and 2560x1440 | within 60 frames a second, 1 to 2 ms of processor time per frame (Intel) | off-screen loop, itself paced at 16 ms, so the true cost of a frame is lower and not isolated |
| Garden, one frame | 59 ms (software) at 1440x900 | |
| Memory | 190 MB with the garden and nine threads, 74 threads of which 24 workers and the driver's own | `VmRSS` |
| Program | 6 MB at the first slice; see the installer for the present size | |
| Building the program from nothing | up to 6.6 GB of memory, 1 to 4 minutes on a busy machine | |

Not measured: a long day of use, threads with thousands of messages, the time from start to first picture on a
real desktop, macOS, high refresh rates. Rune's own figures (`tools/ironclaw_rune/bench`) are taken with its
bench window and are not directly comparable.

## Under use (2026-12-23)

The whole app against an isolated engine, driven without a pause for 80 s: eight rounds of four settings pages, a
planet, Nova's line with something typed and taken back, and the history opened and closed. Resident memory went
from 201 MB to 209 MB in the first two rounds and stayed there to the end; threads (74) and open files (38) stayed
the same. So nothing grows with use over that time. A whole day has not been measured.
