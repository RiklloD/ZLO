# Playing to find what is wrong

Three ways, used together:

| Way | With | Finds |
|---|---|---|
| By what a player sees | `shot`, `input` | what is unclear, ugly, hard to read |
| By the game's state | `entities`, `inspect`, `events`, `input` | dead ends, broken rules, things that never happen |
| By simulation | `simulate` | what is too strong, unused, too long |

Play like somebody who does not know the code: pause, look at the picture, decide, act. Try what nobody thought of: walk into corners, press two things at once, leave in the middle, sell what is worn, open a menu during a blow.

A finding is worth something when somebody else can see it:

1. `capture title="…" seconds=…` the moment it happens.
2. `finding_add title severity kind what steps=[…] evidence=[…] proposal moment by` with severity `blocker`, `serious`, `minor` or `idea`.

Say what a player would feel, then why it happens, then what could be done. Keep "frustrating" and "hard" apart: hard is fair and seen coming. Do not fix findings unless you were asked to.

A long playtest overnight: work through levels or systems one by one, keep findings as you go, stop at the time you were given, and end with the three that matter most.
