# Features

Every feature of the Rune app's new interface, Mission Control and what is reached from it, has one row in
the tables under `inventory/`: where it is in the Rust source, what it depends on, where it is in Blood, its
status, its tests, how its look was checked, the platform, and what is still missing. Classic, the older view,
is out of scope (see [README.md](README.md)).

The statuses, from the least to the most:

| Status | Means |
|---|---|
| UNEXPLORED | known to exist, its source not read yet |
| INVENTORIED | read and described, not started |
| IN_PROGRESS | being written, or a part of it is missing |
| IMPLEMENTED | complete and wired to the real gateway, without a test of its own |
| TESTED | and covered by tests, or tried live against an isolated gateway |
| PARITY_VERIFIED | and compared with the Rune app: its behaviour from the source or tests, its look from pictures of the same scene |
| BLOCKED | cannot be done now; the row says what it waits for |

A row is only as good as the check behind it, so a status never rises because something looks finished.
`dev/inventory --open` in `tools/ironclaw_blood/` lists everything that is not done, and
`dev/inventory --write` counts the tables into this page.

<!-- sums: dev/inventory --write -->
| Area | Features | PARITY_VERIFIED | TESTED | IMPLEMENTED | IN_PROGRESS | UNEXPLORED | BLOCKED |
|---|---|---|---|---|---|---|---|
| [agent-pages](inventory/agent-pages.md) | 45 | 14 | 23 | 8 |  |  |  |
| [chat](inventory/chat.md) | 39 | 15 | 7 | 16 |  |  | 1 |
| [compose](inventory/compose.md) | 39 | 14 | 23 | 2 |  |  |  |
| [computers](inventory/computers.md) | 36 | 6 | 26 | 4 |  |  |  |
| [feel](inventory/feel.md) | 23 | 19 | 4 |  |  |  |  |
| [first-day-engine-rich](inventory/first-day-engine-rich.md) | 53 | 16 | 26 | 10 | 1 |  |  |
| [inbox-and-frame](inventory/inbox-and-frame.md) | 40 | 20 | 13 | 7 |  |  |  |
| [macos](inventory/macos.md) | 27 | 2 | 16 | 6 |  | 3 |  |
| [mission-desk](inventory/mission-desk.md) | 45 | 22 | 18 | 5 |  |  |  |
| [mission-garden](inventory/mission-garden.md) | 34 | 7 | 23 | 4 |  |  |  |
| [mission-pane](inventory/mission-pane.md) | 57 | 29 | 23 | 5 |  |  |  |
| [settings](inventory/settings.md) | 46 | 19 | 24 | 3 |  |  |  |
| [voice](inventory/voice.md) | 23 | 5 | 17 | 1 |  |  |  |
| [work-pages](inventory/work-pages.md) | 44 | 13 | 26 | 5 |  |  |  |
| **All** | **551** | **201** | **269** | **76** | **1** | **3** | **1** |
<!-- end of sums -->

What concerns the whole app, instead of one feature, is in [known-gaps.md](known-gaps.md); pictures side by
side are in [visual-parity.md](visual-parity.md).
