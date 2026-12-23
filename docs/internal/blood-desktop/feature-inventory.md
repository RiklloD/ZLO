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
| Area | Features | PARITY_VERIFIED | TESTED | IMPLEMENTED |
|---|---|---|---|---|
| [agent-pages](inventory/agent-pages.md) | 45 | 15 | 23 | 7 |
| [chat](inventory/chat.md) | 39 | 18 | 10 | 11 |
| [compose](inventory/compose.md) | 39 | 14 | 23 | 2 |
| [computers](inventory/computers.md) | 36 | 6 | 26 | 4 |
| [feel](inventory/feel.md) | 23 | 19 | 4 |  |
| [first-day-engine-rich](inventory/first-day-engine-rich.md) | 53 | 16 | 28 | 9 |
| [inbox-and-frame](inventory/inbox-and-frame.md) | 40 | 20 | 13 | 7 |
| [macos](inventory/macos.md) | 29 | 3 | 19 | 7 |
| [mission-desk](inventory/mission-desk.md) | 48 | 28 | 17 | 3 |
| [mission-garden](inventory/mission-garden.md) | 34 | 8 | 23 | 3 |
| [mission-pane](inventory/mission-pane.md) | 65 | 35 | 25 | 5 |
| [settings](inventory/settings.md) | 46 | 19 | 25 | 2 |
| [voice](inventory/voice.md) | 23 | 5 | 18 |  |
| [work-pages](inventory/work-pages.md) | 45 | 14 | 26 | 5 |
| **All** | **565** | **220** | **280** | **65** |
<!-- end of sums -->

What concerns the whole app, instead of one feature, is in [known-gaps.md](known-gaps.md); pictures side by
side are in [visual-parity.md](visual-parity.md).
